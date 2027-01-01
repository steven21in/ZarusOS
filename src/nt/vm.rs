//! Virtual memory the Windows way: reserve, commit, protect, query, free
//! (NtAllocateVirtualMemory and friends), for programs running on Wine's ntdll.
//!
//! Each reservation is an Area; each of its pages is either only reserved (0) or
//! committed with a Windows protection value. Committed pages are real zeroed memory.

use super::{arg, read_u64, write_u32, write_u64, Status, NtFrame};
use crate::memory::paging;
use alloc::collections::BTreeMap;
use alloc::vec::Vec;

pub const MEM_COMMIT: u32 = 0x1000;
pub const MEM_RESERVE: u32 = 0x2000;
pub const MEM_DECOMMIT: u32 = 0x4000;
pub const MEM_RELEASE: u32 = 0x8000;
pub const MEM_FREE: u32 = 0x10000;
pub const MEM_PRIVATE: u32 = 0x20000;
pub const MEM_MAPPED: u32 = 0x40000;
pub const MEM_IMAGE: u32 = 0x100_0000;
const MEM_TOP_DOWN: u32 = 0x10_0000;
const MEM_RESERVE_PLACEHOLDER: u32 = 0x4_0000;
pub const MEM_REPLACE_PLACEHOLDER: u32 = 0x4000;
pub const MEM_PRESERVE_PLACEHOLDER: u32 = 0x2;
const MEM_COALESCE_PLACEHOLDERS: u32 = 0x1;
const MEM_RESET: u32 = 0x8_0000;

/// Where Windows-style allocations may go (below: the start-up area; above: ntdll).
pub const LOW: u64 = 0x100_1000_0000;
pub const HIGH: u64 = 0x7F00_0000_0000;
pub const GRANULARITY: u64 = 0x1_0000;

pub struct Area {
    pub base: u64,
    pub size: u64,
    pub alloc_protect: u32,
    pub kind: u32,
    /// A placeholder (VirtualAlloc2 MEM_RESERVE_PLACEHOLDER): reserved address space
    /// that is later split and replaced by allocations or views.
    pub placeholder: bool,
    /// Per page: 0 = reserved only, else the protection it was committed with.
    pub pages: Pages,
}

/// Each page's state, kept as runs (a reservation may be a terabyte: V8's sandbox).
pub struct Pages {
    n: usize,
    /// First page of each run -> its value (a run lasts until the next key).
    runs: BTreeMap<usize, u16>,
}

impl Pages {
    pub fn new(n: usize, v: u16) -> Self {
        let mut runs = BTreeMap::new();
        runs.insert(0, v);
        Pages { n, runs }
    }
    pub fn len(&self) -> usize {
        self.n
    }
    pub fn get(&self, i: usize) -> Option<u16> {
        (i < self.n).then(|| self.runs.range(..=i).next_back().map_or(0, |(_, &v)| v))
    }
    /// Pages i.. with the same value as page i (within the area).
    pub fn run_len(&self, i: usize) -> usize {
        let Some(v) = self.get(i) else { return 0 };
        let mut end = self.n;
        for (&k, &w) in self.runs.range(i + 1..) {
            if w != v {
                end = k;
                break;
            }
        }
        end - i
    }
    pub fn set(&mut self, first: usize, n: usize, v: u16) {
        let end = (first + n).min(self.n);
        if first >= end {
            return;
        }
        let after = self.get(end);
        let keys: Vec<usize> = self.runs.range(first..end).map(|(&k, _)| k).collect();
        for k in keys {
            self.runs.remove(&k);
        }
        self.runs.insert(first, v);
        if let Some(a) = after {
            self.runs.entry(end).or_insert(a);
        }
        // Merge with equal neighbours.
        if self.runs.get(&end) == Some(&v) {
            self.runs.remove(&end);
        }
        if first > 0 && self.get(first - 1) == Some(v) {
            self.runs.remove(&first);
        }
    }
    /// Is any page of first .. first + n only reserved?
    pub fn any_zero(&self, first: usize, n: usize) -> bool {
        let end = (first + n).min(self.n);
        let mut i = first;
        while i < end {
            if self.get(i) == Some(0) {
                return true;
            }
            i += self.run_len(i).max(1);
        }
        false
    }
    /// The runs of pages in first .. first + n that are only reserved: (first page, how
    /// many). (Page by page, committing a terabyte ran the kernel out of memory.)
    pub fn zeros(&self, first: usize, n: usize) -> Vec<(usize, usize)> {
        let end = (first + n).min(self.n);
        let mut out = Vec::new();
        let mut i = first;
        while i < end {
            let r = self.run_len(i).max(1);
            if self.get(i) == Some(0) {
                out.push((i, r.min(end - i)));
            }
            i += r;
        }
        out
    }
}

#[derive(Default)]
pub struct Memory {
    pub areas: BTreeMap<u64, Area>,
    /// A 32-bit program's range (its low blocks); hi = 0 for the normal range.
    pub lo: u64,
    pub hi: u64,
    /// How far from the ends of the normal range the search for room begins.
    pub shift: (u64, u64),
}

/// A random multiple of the allocation granularity, below `span` (a power of two).
pub fn random_below(span: u64) -> u64 {
    u64::from_le_bytes(crate::crypto::random32()[..8].try_into().unwrap()) & (span - 1) & !(GRANULARITY - 1)
}

/// (writable, executable) for a Windows protection value; None = not a valid one.
pub fn rights(protect: u32) -> Option<(bool, bool)> {
    Some(match protect & 0xFF {
        0x01 | 0x02 => (false, false), // NOACCESS (approximated), READONLY
        0x04 | 0x08 => (true, false),  // READWRITE, WRITECOPY
        0x10 | 0x20 => (false, true),  // EXECUTE, EXECUTE_READ
        0x40 | 0x80 => (true, true),   // EXECUTE_READWRITE, EXECUTE_WRITECOPY
        _ => return None,
    })
}

impl Memory {
    pub fn area_of(&self, addr: u64) -> Option<&Area> {
        let (_, a) = self.areas.range(..=addr).next_back()?;
        (addr < a.base + a.size).then_some(a)
    }
    fn area_of_mut(&mut self, addr: u64) -> Option<&mut Area> {
        let (_, a) = self.areas.range_mut(..=addr).next_back()?;
        (addr < a.base + a.size).then_some(a)
    }

    /// Is `base .. base + size` free and inside the range allocations may use?
    pub fn is_free_range(&self, base: u64, size: u64) -> bool {
        base % GRANULARITY == 0 && self.is_free(base, size.next_multiple_of(4096))
    }

    /// Where allocations may go: the normal range, or a 32-bit program's low blocks.
    pub fn bounds(&self) -> (u64, u64) {
        if self.hi != 0 { (self.lo, self.hi) } else { (LOW, HIGH) }
    }

    fn is_free(&self, base: u64, size: u64) -> bool {
        let (lo, hi) = self.bounds();
        if base < lo || base + size > hi {
            return false;
        }
        if let Some((_, a)) = self.areas.range(..base + size).next_back() {
            if a.base + a.size > base {
                return false;
            }
        }
        true
    }

    /// From now on, look for room from random places: where a program's code, stacks and
    /// data are differs each time it starts, so an attack can't count on addresses.
    pub fn shuffle(&mut self) {
        // (The upper end stays clear of the shared images: image::REGION.)
        self.shift = (random_below(1 << 38), random_below(1 << 35));
    }

    /// A free range of `size` bytes, from the bottom or the top.
    pub fn find(&self, size: u64, top_down: bool) -> Option<u64> {
        let (lo, hi) = self.bounds();
        if self.hi != 0 || self.shift == (0, 0) {
            return self.find_in(size, top_down, lo, hi);
        }
        self.find_in(size, top_down, lo + self.shift.0, hi - self.shift.1).or_else(|| self.find_in(size, top_down, lo, hi))
    }

    fn find_in(&self, size: u64, top_down: bool, lo: u64, hi: u64) -> Option<u64> {
        let size = size.next_multiple_of(GRANULARITY);
        // (Areas outside the range, e.g. a 32-bit program's 64-bit ntdll up high, are skipped.)
        let inside = |a: &&Area| a.base < hi && a.base + a.size > lo;
        if top_down {
            let mut end = hi;
            for a in self.areas.values().rev().filter(inside) {
                let gap_start = (a.base + a.size).next_multiple_of(GRANULARITY).max(lo);
                if end >= gap_start + size {
                    return Some((end - size) & !(GRANULARITY - 1));
                }
                end = end.min(a.base & !(GRANULARITY - 1));
            }
            (end >= lo + size).then(|| (end - size) & !(GRANULARITY - 1))
        } else {
            let mut start = lo;
            for a in self.areas.values().filter(inside) {
                if a.base >= start + size {
                    return Some(start);
                }
                start = start.max((a.base + a.size).next_multiple_of(GRANULARITY));
            }
            (start + size <= hi).then_some(start)
        }
    }

    /// A free range of `size` bytes at a multiple of `align`, between lo and hi.
    pub fn find_aligned(&self, size: u64, align: u64, lo: u64, hi: u64, top_down: bool) -> Option<u64> {
        let size = size.next_multiple_of(GRANULARITY);
        let align = align.max(GRANULARITY);
        let (blo, bhi) = self.bounds();
        let (lo, hi) = (lo.max(blo).next_multiple_of(align), hi.min(bhi));
        // The gaps between areas, each tried at its aligned start (or end).
        let mut gaps = Vec::new();
        let mut start = lo;
        for a in self.areas.values() {
            if a.base + a.size <= start {
                continue;
            }
            if a.base >= hi {
                break;
            }
            if a.base > start {
                gaps.push((start, a.base));
            }
            start = start.max(a.base + a.size);
        }
        if start < hi {
            gaps.push((start, hi));
        }
        let fit = |&(g0, g1): &(u64, u64)| -> Option<u64> {
            if top_down {
                let b = g1.checked_sub(size)? & !(align - 1);
                (b >= g0).then_some(b)
            } else {
                let b = g0.next_multiple_of(align);
                (b + size <= g1).then_some(b)
            }
        };
        if top_down { gaps.iter().rev().find_map(fit) } else { gaps.iter().find_map(fit) }
    }

    /// Find a free range and record it in the same step, so another thread looking
    /// for room at the same time can't be given it too.
    pub fn claim(&mut self, size: u64, top_down: bool, protect: u32, kind: u32, commit: u16) -> Option<u64> {
        let size = size.next_multiple_of(4096);
        let base = self.find(size, top_down)?;
        self.add(base, size, protect, kind, commit);
        Some(base)
    }

    /// As claim, at `base` if that range is free.
    pub fn claim_at(&mut self, base: u64, size: u64, protect: u32, kind: u32, commit: u16) -> bool {
        let size = size.next_multiple_of(4096);
        if !self.is_free(base, size) {
            return false;
        }
        self.add(base, size, protect, kind, commit);
        true
    }

    /// Record an area (reserved; `commit` = protection for every page, or 0).
    /// An image mapped at `base` from file `data`: one area, each page with the
    /// protection Windows reports for it (header READONLY, code EXECUTE_READ, data
    /// WRITECOPY...), as the loader set the pages. Programs read these back (Inno
    /// Setup makes its read-only pages writable before touching them).
    pub fn add_image(&mut self, base: u64, size: u64, data: &[u8]) {
        self.add(base, size, 0x80, MEM_IMAGE, 0x80);
        let u16_at = |o: usize| data.get(o..o + 2).map_or(0, |b| u16::from_le_bytes([b[0], b[1]])) as usize;
        let u32_at = |o: usize| data.get(o..o + 4).map_or(0, |b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
        let pe = u32_at(0x3C) as usize;
        if data.get(pe..pe + 4) != Some(b"PE\0\0") {
            return;
        }
        let Some(a) = self.areas.get_mut(&base) else { return };
        let set = |a: &mut Area, from: u64, len: u64, prot: u16| {
            let first = (from / 4096) as usize;
            let n = (len.next_multiple_of(4096) / 4096) as usize;
            a.pages.set(first, n, prot);
        };
        let opt = pe + 24;
        set(a, 0, u32_at(opt + 60).max(1) as u64, 0x02);
        let (count, table) = (u16_at(pe + 6), opt + u16_at(pe + 20));
        for k in 0..count.min(96) {
            let sec = table + k * 40;
            let (vsize, rva, raw, flags) = (u32_at(sec + 8) as u64, u32_at(sec + 12) as u64, u32_at(sec + 16) as u64, u32_at(sec + 36));
            let (w, x) = (flags & 0x8000_0000 != 0, flags & 0x2000_0000 != 0);
            let prot = match (w, x) {
                (true, true) => 0x80,
                (false, true) => 0x20,
                (true, false) => 0x08,
                (false, false) => 0x02,
            };
            set(a, rva, vsize.max(raw), prot);
        }
    }

    pub fn add(&mut self, base: u64, size: u64, protect: u32, kind: u32, commit: u16) {
        let n = (size / 4096) as usize;
        self.areas.insert(base, Area { base, size, alloc_protect: protect, kind, placeholder: false, pages: Pages::new(n, commit) });
    }
}

fn with_mem<R>(f: impl FnOnce(&mut Memory) -> R) -> Option<R> {
    super::with_nt(|p| f(&mut p.mem))
}

fn commit(pml4: u64, base: u64, size: u64, protect: u32) -> Status {
    let Some((w, x)) = rights(protect) else { return super::STATUS_INVALID_PAGE_PROTECTION };
    // Which pages are new (map them) and which change protection.
    let plan = with_mem(|m| {
        let a = m.area_of_mut(base)?;
        if base + size > a.base + a.size || a.placeholder {
            return None;
        }
        let first = ((base - a.base) / 4096) as usize;
        let n = (size / 4096) as usize;
        let new: Vec<(u64, u64)> = a.pages.zeros(first, n).into_iter().map(|(i, n)| (a.base + i as u64 * 4096, n as u64 * 4096)).collect();
        a.pages.set(first, n, protect as u16);
        Some(new)
    })
    .flatten();
    let Some(new) = plan else {
        if super::with_nt(|p| p.trace).unwrap_or(false) {
            let near = with_mem(|m| m.areas.range(..=base).next_back().map(|(_, a)| (a.base, a.size)));
            crate::println!("  [nt] commit {base:#x}+{size:#x}: not inside a reservation (nearest below: {near:x?})");
        }
        return super::STATUS_CONFLICTING_ADDRESSES;
    };
    for &(at, len) in &new {
        if paging::reserve_user(pml4, at, len, x).is_err() {
            // None of it is committed, then: a smaller piece may be, later.
            for &(at, len) in &new {
                paging::unmap_user(pml4, at, len);
            }
            with_mem(|m| {
                if let Some(a) = m.area_of_mut(base) {
                    for &(at, len) in &new {
                        a.pages.set(((at - a.base) / 4096) as usize, (len / 4096) as usize, 0);
                    }
                }
            });
            return super::STATUS_NO_MEMORY;
        }
    }
    if !w || new.iter().map(|r| r.1).sum::<u64>() != size {
        paging::protect_user(pml4, base, size, w, x);
    }
    0
}

/// NtAllocateVirtualMemory(process, *base, zero_bits, *size, type, protect)
pub fn allocate(f: &mut NtFrame) -> Status {
    let (pbase, psize, kind, protect) = (arg(f, 1), arg(f, 3), arg(f, 4) as u32, arg(f, 5) as u32);
    if !super::is_current_process(arg(f, 0)) {
        return super::STATUS_NOT_IMPLEMENTED;
    }
    allocate_with(pbase, psize, kind, protect)
}

/// NtAllocateVirtualMemoryEx(process, *base, *size, type, protect, params, count):
/// VirtualAlloc2, with address requirements (range, alignment) and placeholders.
pub fn allocate_ex(f: &mut NtFrame) -> Status {
    let (pbase, psize, kind, protect, params, count) = (arg(f, 1), arg(f, 2), arg(f, 3) as u32, arg(f, 4) as u32, arg(f, 5), arg(f, 6) & 0xFFFF_FFFF);
    if !super::is_current_process(arg(f, 0)) {
        return super::STATUS_NOT_IMPLEMENTED;
    }
    let (Some(want), Some(size)) = (read_u64(pbase), read_u64(psize)) else { return super::STATUS_ACCESS_VIOLATION };
    // MEM_EXTENDED_PARAMETER { type (low 8 bits); value }: 1 = MEM_ADDRESS_REQUIREMENTS
    // { lowest, highest, alignment }.
    let (mut lo, mut hi, mut align) = (0u64, u64::MAX, 0u64);
    for i in 0..count.min(16) {
        let (t, v) = (read_u64(params + i * 16).unwrap_or(0) & 0xFF, read_u64(params + i * 16 + 8).unwrap_or(0));
        if t == 1 && v != 0 {
            lo = read_u64(v).unwrap_or(0);
            hi = read_u64(v + 8).unwrap_or(0).saturating_add(1).max(1);
            if hi == 1 {
                hi = u64::MAX;
            }
            align = read_u64(v + 16).unwrap_or(0);
        }
    }
    if kind & MEM_REPLACE_PLACEHOLDER != 0 {
        // Turn exactly one placeholder into an ordinary allocation.
        let size = size.next_multiple_of(4096);
        let ok = with_mem(|m| match m.areas.get_mut(&want) {
            Some(a) if a.placeholder && a.size == size => {
                a.placeholder = false;
                a.alloc_protect = protect;
                true
            }
            _ => false,
        })
        .unwrap_or(false);
        if !ok {
            return super::STATUS_CONFLICTING_ADDRESSES;
        }
        if kind & MEM_COMMIT != 0 {
            let s = commit(super::pml4(), want, size, protect);
            if s != 0 {
                return s;
            }
        }
        write_u64(psize, size);
        return 0;
    }
    if kind & MEM_RESERVE_PLACEHOLDER != 0 || align > GRANULARITY || lo != 0 || hi != u64::MAX {
        if want != 0 && kind & MEM_RESERVE_PLACEHOLDER == 0 {
            return allocate_with(pbase, psize, kind, protect);
        }
        let size = size.next_multiple_of(4096);
        let placeholder = kind & MEM_RESERVE_PLACEHOLDER != 0;
        let base = with_mem(|m| {
            let b = if want != 0 {
                m.is_free_range(want, size).then_some(want)?
            } else {
                m.find_aligned(size, align, lo, hi, kind & MEM_TOP_DOWN != 0)?
            };
            m.add(b, size, if placeholder { 1 } else { protect }, MEM_PRIVATE, 0);
            if let Some(a) = m.areas.get_mut(&b) {
                a.placeholder = placeholder;
            }
            Some(b)
        })
        .flatten();
        let Some(base) = base else { return super::STATUS_NO_MEMORY };
        if !placeholder && kind & MEM_COMMIT != 0 {
            let s = commit(super::pml4(), base, size, protect);
            if s != 0 {
                with_mem(|m| m.areas.remove(&base));
                return s;
            }
        }
        write_u64(pbase, base);
        write_u64(psize, size);
        return 0;
    }
    allocate_with(pbase, psize, kind, protect)
}

/// Split the placeholder holding `base .. base + size` so that range is one of its own.
pub fn split_placeholder(m: &mut Memory, base: u64, size: u64) -> bool {
    let Some(a) = m.area_of(base) else { return false };
    let (abase, aend) = (a.base, a.base + a.size);
    if !a.placeholder || base + size > aend {
        return false;
    }
    m.areas.remove(&abase);
    for (b, e) in [(abase, base), (base, base + size), (base + size, aend)] {
        if e > b {
            m.add(b, e - b, 1, MEM_PRIVATE, 0);
            if let Some(x) = m.areas.get_mut(&b) {
                x.placeholder = true;
            }
        }
    }
    true
}

fn allocate_with(pbase: u64, psize: u64, kind: u32, protect: u32) -> Status {
    let (Some(want), Some(size)) = (read_u64(pbase), read_u64(psize)) else { return super::STATUS_ACCESS_VIOLATION };
    if size == 0 || rights(protect).is_none() {
        return if size == 0 { super::STATUS_INVALID_PARAMETER } else { super::STATUS_INVALID_PAGE_PROTECTION };
    }
    let pml4 = super::pml4();
    if kind & MEM_RESET != 0 {
        return 0; // contents may be thrown away: keeping them is allowed
    }
    // Committing with no address means reserve-and-commit.
    let kind = if kind & MEM_COMMIT != 0 && want == 0 { kind | MEM_RESERVE } else { kind };
    let (base, size) = if kind & MEM_RESERVE != 0 {
        let base = want & !(GRANULARITY - 1);
        let size = (size + (want - base)).next_multiple_of(4096);
        let base = match with_mem(|m| {
            if base != 0 {
                m.claim_at(base, size, protect, MEM_PRIVATE, 0).then_some(base)
            } else {
                m.claim(size, kind & MEM_TOP_DOWN != 0, protect, MEM_PRIVATE, 0)
            }
        })
        .flatten()
        {
            Some(b) => b,
            None => return if want != 0 { super::STATUS_CONFLICTING_ADDRESSES } else { super::STATUS_NO_MEMORY },
        };
        (base, size)
    } else {
        let base = want & !4095;
        (base, (want + size).next_multiple_of(4096) - base)
    };
    if kind & MEM_COMMIT != 0 {
        let s = commit(pml4, base, size, protect);
        if s != 0 {
            if kind & MEM_RESERVE != 0 {
                paging::unmap_user(pml4, base, size);
                with_mem(|m| m.areas.remove(&base));
            }
            return s;
        }
    }
    write_u64(pbase, base);
    write_u64(psize, size);
    0
}

/// NtFreeVirtualMemory(process, *base, *size, type)
pub fn free(f: &mut NtFrame) -> Status {
    let (pbase, psize, kind) = (arg(f, 1), arg(f, 2), arg(f, 3) as u32);
    let (Some(want), Some(size)) = (read_u64(pbase), read_u64(psize)) else { return super::STATUS_ACCESS_VIOLATION };
    let pml4 = super::pml4();
    if kind & MEM_RELEASE != 0 && kind & MEM_PRESERVE_PLACEHOLDER != 0 {
        // Split a placeholder, or turn an allocation made from one back into one.
        let size = size.next_multiple_of(4096);
        let back = with_mem(|m| {
            let a = m.area_of(want)?;
            Some((a.base, a.size, a.placeholder))
        })
        .flatten();
        let Some((abase, asize, ph)) = back else { return super::STATUS_MEMORY_NOT_ALLOCATED };
        if ph {
            return if with_mem(|m| split_placeholder(m, want, size)).unwrap_or(false) { 0 } else { super::STATUS_CONFLICTING_ADDRESSES };
        }
        if abase != want || (size != 0 && size != asize) {
            return super::STATUS_CONFLICTING_ADDRESSES;
        }
        paging::unmap_user(pml4, abase, asize);
        with_mem(|m| {
            m.areas.remove(&abase);
            m.add(abase, asize, 1, MEM_PRIVATE, 0);
            if let Some(x) = m.areas.get_mut(&abase) {
                x.placeholder = true;
            }
        });
        return 0;
    }
    if kind & MEM_RELEASE != 0 && kind & MEM_COALESCE_PLACEHOLDERS != 0 {
        // Join the placeholders that make up exactly base .. base + size.
        let end = want + size;
        let ok = with_mem(|m| {
            let parts: Vec<(u64, u64, bool)> = m.areas.range(want..end).map(|(_, a)| (a.base, a.size, a.placeholder)).collect();
            let mut at = want;
            for &(b, sz, ph) in &parts {
                if b != at || !ph {
                    return false;
                }
                at = b + sz;
            }
            if at != end || parts.is_empty() {
                return false;
            }
            for &(b, _, _) in &parts {
                m.areas.remove(&b);
            }
            m.add(want, size, 1, MEM_PRIVATE, 0);
            if let Some(x) = m.areas.get_mut(&want) {
                x.placeholder = true;
            }
            true
        })
        .unwrap_or(false);
        return if ok { 0 } else { super::STATUS_CONFLICTING_ADDRESSES };
    }
    if kind & MEM_RELEASE != 0 {
        let Some(Some((base, len))) = with_mem(|m| {
            let a = m.area_of(want)?;
            if a.base != want & !4095 || a.kind != MEM_PRIVATE {
                return None;
            }
            Some((a.base, a.size))
        }) else {
            return super::STATUS_MEMORY_NOT_ALLOCATED;
        };
        let _ = size;
        // Unmapped while the range is still taken in the books, and only then let
        // go: once it is free there another thread may claim and map it, and a late
        // unmap would take its pages (a new thread's TEB vanished that way).
        paging::unmap_user(pml4, base, len);
        with_mem(|m| {
            if m.areas.get(&base).is_some_and(|a| a.size == len) {
                m.areas.remove(&base);
            }
        });
        write_u64(pbase, base);
        write_u64(psize, len);
        return 0;
    }
    if kind & MEM_DECOMMIT != 0 {
        let base = want & !4095;
        let ok = with_mem(|m| {
            let a = m.area_of_mut(base)?;
            Some(if size == 0 { a.base + a.size } else { (want + size).next_multiple_of(4096).min(a.base + a.size) })
        })
        .flatten();
        let Some(end) = ok else { return super::STATUS_MEMORY_NOT_ALLOCATED };
        // Unmapped first, then marked free (see MEM_RELEASE above).
        paging::unmap_user(pml4, base, end - base);
        with_mem(|m| {
            if let Some(a) = m.area_of_mut(base) {
                let first = ((base - a.base) / 4096) as usize;
                a.pages.set(first, ((end.min(a.base + a.size) - base) / 4096) as usize, 0);
            }
        });
        write_u64(pbase, base);
        write_u64(psize, end - base);
        return 0;
    }
    super::STATUS_INVALID_PARAMETER
}

/// NtProtectVirtualMemory(process, *base, *size, new, *old)
pub fn protect(f: &mut NtFrame) -> Status {
    let (pbase, psize, new, pold) = (arg(f, 1), arg(f, 2), arg(f, 3) as u32, arg(f, 4));
    let (Some(want), Some(size)) = (read_u64(pbase), read_u64(psize)) else { return super::STATUS_ACCESS_VIOLATION };
    let Some((w, x)) = rights(new) else { return super::STATUS_INVALID_PAGE_PROTECTION };
    let base = want & !4095;
    let end = (want + size.max(1)).next_multiple_of(4096);
    // A view of shared memory (or a file) opened for reading stays that way.
    if w && super::with_nt(|p| p.mem.area_of(base).is_some_and(|a| a.alloc_protect == 2 && p.views.contains_key(&a.base))).unwrap_or(false) {
        return 0xC000_004E; // STATUS_SECTION_PROTECTION
    }
    let old = with_mem(|m| {
        let a = m.area_of_mut(base)?;
        if end > a.base + a.size {
            return None;
        }
        let first = ((base - a.base) / 4096) as usize;
        let n = ((end - base) / 4096) as usize;
        let old = a.pages.get(first).unwrap_or(0);
        if a.pages.any_zero(first, n) {
            return Some(None);
        }
        a.pages.set(first, n, new as u16);
        Some(Some(old))
    })
    .flatten();
    let old = match old {
        Some(Some(o)) => o,
        Some(None) => return 0xC000_002D, // STATUS_NOT_COMMITTED
        None => return super::STATUS_CONFLICTING_ADDRESSES,
    };
    if !paging::protect_user(super::pml4(), base, end - base, w, x) {
        return super::STATUS_NO_MEMORY;
    }
    write_u64(pbase, base);
    write_u64(psize, end - base);
    if pold != 0 {
        write_u32(pold, old as u32);
    }
    0
}

/// NtQueryVirtualMemory(process, addr, class, buffer, length, *returned)
pub fn query(f: &mut NtFrame) -> Status {
    let (addr, class, buf, len, pret) = (arg(f, 1), arg(f, 2) as u32, arg(f, 3), arg(f, 4), arg(f, 5));
    match class {
        0 => {
            // MEMORY_BASIC_INFORMATION
            if len < 0x30 {
                return super::STATUS_INFO_LENGTH_MISMATCH;
            }
            let page = addr & !4095;
            let info = with_mem(|m| match m.area_of(page) {
                Some(a) => {
                    let i = ((page - a.base) / 4096) as usize;
                    let p = a.pages.get(i).unwrap_or(0);
                    let run = a.pages.run_len(i) as u64;
                    (page, a.base, a.alloc_protect, run * 4096, if p == 0 { MEM_RESERVE } else { MEM_COMMIT }, p as u32, a.kind)
                }
                None => {
                    let prev = m.areas.range(..page).next_back().map_or(0, |(_, a)| a.base + a.size);
                    let next = m.areas.range(page..).next().map_or(super::USER_TOP, |(_, a)| a.base);
                    let _ = prev;
                    (page, 0, 0, next.saturating_sub(page), MEM_FREE, 1, 0)
                }
            });
            let Some((base, alloc_base, alloc_protect, size, state, protect, kind)) = info else { return super::STATUS_INVALID_PARAMETER };
            let mut b = [0u8; 0x30];
            b[0..8].copy_from_slice(&base.to_le_bytes());
            b[8..16].copy_from_slice(&alloc_base.to_le_bytes());
            b[16..20].copy_from_slice(&alloc_protect.to_le_bytes());
            b[24..32].copy_from_slice(&size.to_le_bytes());
            b[32..36].copy_from_slice(&state.to_le_bytes());
            b[36..40].copy_from_slice(&(if state == MEM_COMMIT { protect } else { 0 }).to_le_bytes());
            b[40..44].copy_from_slice(&kind.to_le_bytes());
            if !crate::user::write_user(buf, &b) {
                return super::STATUS_ACCESS_VIOLATION;
            }
            if pret != 0 {
                write_u64(pret, 0x30);
            }
            0
        }
        2 => super::files::section_name(addr, buf, len, pret),
        1000 | 1001 => {
            // MemoryWineUnixFuncs / MemoryWineUnixWow64Funcs: the handle a Wine DLL
            // passes back with each call into its Linux half. We hand out the image's
            // base; super::calls::unix_call serves the halves we have written.
            let base = with_mem(|m| m.area_of(addr).filter(|a| a.kind == MEM_IMAGE).map(|a| a.base)).flatten();
            let Some(base) = base else { return super::STATUS_INVALID_ADDRESS };
            if len < 8 || !crate::user::write_user(buf, &base.to_le_bytes()) {
                return super::STATUS_INFO_LENGTH_MISMATCH;
            }
            0
        }
        _ => super::STATUS_INVALID_INFO_CLASS,
    }
}

/// Read-write memory of `size` bytes for the calling program, made by the kernel on its
/// behalf (a Linux half's buffer, as Wine's would get from NtAllocateVirtualMemory).
pub fn alloc_private(size: u64) -> Option<u64> {
    let size = size.max(1).next_multiple_of(4096);
    let base = with_mem(|m| m.claim(size, false, 4, MEM_PRIVATE, 0)).flatten()?;
    if commit(super::pml4(), base, size, 4) != 0 {
        with_mem(|m| m.areas.remove(&base));
        return None;
    }
    Some(base)
}

/// Gives back memory from `alloc_private`.
pub fn release_private(base: u64) {
    let len = with_mem(|m| m.areas.get(&base).filter(|a| a.kind == MEM_PRIVATE).map(|a| a.size)).flatten();
    if let Some(len) = len {
        paging::unmap_user(super::pml4(), base, len);
        with_mem(|m| m.areas.remove(&base));
    }
}
