//! Big DLLs shared between programs: one copy in memory, however many load it, and of
//! that only the parts in use.
//!
//! Chromium's engine is one 290 MB DLL that each of its processes loads, and most of it
//! never runs. Loading it here takes no memory: the program's pages are only marked
//! (paging::IMAGE, not present). The first touch of a page reads the 64 KB around it
//! from the disk (page_in) and moves the addresses in it to where the DLL is; from then
//! on every program that touches it maps that same page. No program can write to it: a
//! page of a writable section, or one a program asks write access to, becomes that
//! program's own copy.
//!
//! Files that programs map only to read (the engine's pictures and texts, 39 MB for each
//! process) go the same way, with nothing to move.
//!
//! The file must not change under a running program. Before its space on the disk is
//! given to something else (an update, or deleting it), the rest of it is loaded
//! (before_reuse).
//!
//! The address is picked at random for each new image, so it can't be guessed from one
//! start to the next.

use super::files::{map_image_from, u16_at, u32_at, Section};
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use super::*;
use crate::memory::paging;
use alloc::sync::Arc;
use spin::Mutex;

/// Pages read at once.
const CHUNK: usize = 16;

/// A part of the image that comes from the file: `len` bytes at `rva` from `raw`.
struct Part {
    rva: u64,
    raw: u64,
    len: u64,
}

/// One DLL file at its place in memory, as it is before it first runs, or one file as
/// programs read it.
pub struct SharedImage {
    path: String,
    /// A file to read, not a DLL.
    plain: bool,
    size_on_disk: u64,
    /// The file's first bytes, or all of a small one.
    head: Arc<Vec<u8>>,
    pub base: u64,
    size: u64,
    /// How far it is from where it was built for.
    delta: u64,
    disk: usize,
    /// Where the file is: (place in the file, block on the disk, blocks), in order.
    extents: Vec<(u64, u64, u64)>,
    parts: Vec<Part>,
    /// The file's relocation table, and where the list for each page starts in it
    /// (none, or u32::MAX: no list).
    relocs: Vec<u8>,
    reloc_of: Vec<u32>,
    /// Ends of writable sections with nothing in the file: (start, size). Every program
    /// gets its own empty pages there.
    empty: Vec<(u64, u64)>,
    /// The page's memory, 0 while it isn't loaded.
    frames: Vec<AtomicU64>,
    /// Its file is gone or changed (all of this was loaded before): not for programs that
    /// come now.
    old: AtomicBool,
}

impl SharedImage {
    fn is(&self, s: &Section) -> bool {
        self.plain != s.image && self.size_on_disk == size_of(s) && !self.old.load(Ordering::Acquire) && self.path.eq_ignore_ascii_case(&s.path)
            && (Arc::ptr_eq(&self.head, &s.data) || self.head == s.data)
    }

    /// Get ready to load file `s` as it is.
    fn plain(s: &Section, base: u64, size: u64) -> Option<SharedImage> {
        let len = size_of(s);
        let (disk, extents) = if s.big != 0 { crate::user::files::extents(&s.path, len)? } else { (0, Vec::new()) };
        Some(SharedImage {
            path: s.path.clone(), plain: true, size_on_disk: len, head: s.data.clone(), base, size, delta: 0, disk, extents, parts: alloc::vec![Part { rva: 0, raw: 0, len }],
            relocs: Vec::new(), reloc_of: Vec::new(), empty: Vec::new(), frames: (0..size / 4096).map(|_| AtomicU64::new(0)).collect(), old: AtomicBool::new(false),
        })
    }

    /// Get ready to load `s` at `base`. None: not a DLL this can do (it is then loaded
    /// whole, for this program alone).
    fn new(s: &Section, base: u64, size: u64) -> Option<SharedImage> {
        let d = &s.data[..];
        let pe = u32_at(d, 0x3C) as usize;
        let opt = pe + 24;
        let preferred = u64_at(d, opt + 24);
        if u32_at(d, opt + 32) < 4096 || u16_at(d, pe + 22) & 1 != 0 || u32_at(d, opt + 108) < 6 {
            return None; // odd sections, or it can't be moved
        }
        let (disk, extents) = if s.big != 0 { crate::user::files::extents(&s.path, s.big)? } else { (0, Vec::new()) };
        let table = opt + u16_at(d, pe + 20) as usize;
        let sections = u16_at(d, pe + 6) as usize;
        if table + sections * 40 > d.len() {
            return None;
        }
        let mut parts = alloc::vec![Part { rva: 0, raw: 0, len: (u32_at(d, opt + 60) as u64).min(size) }];
        let mut empty = Vec::new();
        for at in (0..sections).map(|i| table + i * 40) {
            let (vsize, rva, raw, ptr) = (u32_at(d, at + 8) as u64, u32_at(d, at + 12) as u64, u32_at(d, at + 16) as u64, u32_at(d, at + 20) as u64);
            let len = if vsize == 0 { raw } else { raw.min(vsize) };
            if rva % 4096 != 0 || ptr % 512 != 0 || rva + vsize.max(raw) > size || ptr + len > size_of(s) {
                return None;
            }
            if len > 0 {
                parts.push(Part { rva, raw: ptr, len });
            }
            let (from, to) = ((rva + len).next_multiple_of(4096), (rva + vsize).next_multiple_of(4096));
            if u32_at(d, at + 36) & 0x8000_0000 != 0 && from < to {
                empty.push((from, to - from));
            }
        }
        let n = (size / 4096) as usize;
        let mut image = SharedImage {
            path: s.path.clone(), plain: false, size_on_disk: size_of(s), head: s.data.clone(), base, size, delta: base.wrapping_sub(preferred), disk, extents, parts,
            relocs: Vec::new(), reloc_of: alloc::vec![u32::MAX; n], empty, frames: (0..n).map(|_| AtomicU64::new(0)).collect(), old: AtomicBool::new(false),
        };
        let (reloc_rva, reloc_size) = (u32_at(d, opt + 152) as u64, u32_at(d, opt + 156) as u64);
        let part = image.parts.iter().find(|p| reloc_rva >= p.rva && reloc_rva + reloc_size <= p.rva + p.len)?;
        image.relocs = image.read_file(part.raw + reloc_rva - part.rva, reloc_size as usize)?;
        image.index_relocs()?;
        Some(image)
    }

    /// Find each page's list in the relocation table. None: it has something in it that
    /// can't be done page by page.
    fn index_relocs(&mut self) -> Option<()> {
        let mut at = 0;
        while at + 8 <= self.relocs.len() {
            let (rva, len) = (u32_at(&self.relocs, at) as usize, u32_at(&self.relocs, at + 4) as usize);
            if len < 8 {
                break;
            }
            let list = self.relocs.get(at + 8..at + len)?;
            // Only whole 64-bit addresses, each inside its page.
            if rva % 4096 != 0 || list.chunks_exact(2).any(|e| !matches!(e[1] >> 4, 0 | 10) || (e[1] >> 4 == 10 && u16_at(e, 0) & 0xFFF > 0xFF8)) {
                return None;
            }
            let slot = self.reloc_of.get_mut(rva / 4096)?;
            if *slot != u32::MAX {
                return None;
            }
            *slot = at as u32;
            at += len;
        }
        Some(())
    }

    /// `len` bytes of the file from `off`.
    fn read_file(&self, off: u64, len: usize) -> Option<Vec<u8>> {
        if self.head.len() as u64 == self.size_on_disk {
            return self.head.get(off as usize..off as usize + len).map(|d| d.to_vec());
        }
        let (mut at, end) = (off & !511, off + len as u64);
        let mut out = Vec::with_capacity(len + 1024);
        while at < end {
            let i = self.extents.partition_point(|e| e.0 <= at).checked_sub(1)?;
            let (start, lba, blocks) = self.extents[i];
            let skip = (at - start) / 512;
            let n = (end - at).div_ceil(512).min(blocks.checked_sub(skip)?).min(2048);
            if n == 0 {
                return None;
            }
            out.extend_from_slice(&crate::disks::read(self.disk, lba + skip, n as usize).ok()?);
            at += n * 512;
        }
        out.drain(..(off & 511) as usize);
        out.truncate(len);
        (out.len() == len).then_some(out)
    }

    /// Load page `i` and those around it. (Two processors may do this at once: the first
    /// one done wins, page by page, so nobody waits for anybody.)
    fn fetch(&self, i: usize) -> bool {
        let first = i & !(CHUNK - 1);
        let last = (first + CHUNK).min(self.frames.len());
        let (from, to) = (first as u64 * 4096, last as u64 * 4096);
        let mut data = alloc::vec![0u8; (to - from) as usize];
        for p in &self.parts {
            let (a, b) = (p.rva.max(from), (p.rva + p.len).min(to));
            if a < b {
                let Some(d) = self.read_file(p.raw + a - p.rva, (b - a) as usize) else { return false };
                data[(a - from) as usize..(b - from) as usize].copy_from_slice(&d);
            }
        }
        if first == 0 && !self.plain {
            // The header says where it is, so ntdll doesn't move it a second time.
            let at = u32_at(&self.head, 0x3C) as usize + 48;
            data[at..at + 8].copy_from_slice(&self.base.to_le_bytes());
        }
        for (k, page) in data.chunks_exact_mut(4096).enumerate() {
            let slot = &self.frames[first + k];
            if slot.load(Ordering::Acquire) != 0 {
                continue;
            }
            let at = self.reloc_of.get(first + k).copied().unwrap_or(u32::MAX);
            if at != u32::MAX {
                let at = at as usize;
                let len = u32_at(&self.relocs, at + 4) as usize;
                for e in self.relocs[at + 8..at + len].chunks_exact(2).filter(|e| e[1] >> 4 == 10) {
                    let o = (u16_at(e, 0) & 0xFFF) as usize;
                    let v = u64_at(page, o).wrapping_add(self.delta);
                    page[o..o + 8].copy_from_slice(&v.to_le_bytes());
                }
            }
            let Some(frame) = paging::shared_frame() else { return false };
            // SAFETY: a fresh page of memory, identity mapped, nobody else's yet.
            unsafe { core::ptr::copy_nonoverlapping(page.as_ptr(), frame as *mut u8, 4096) };
            if slot.compare_exchange(0, frame, Ordering::AcqRel, Ordering::Acquire).is_err() {
                paging::free_pages(&[frame]);
            }
        }
        true
    }

    fn is_empty(&self, i: usize) -> bool {
        let at = i as u64 * 4096;
        self.empty.iter().any(|&(s, n)| (s..s + n).contains(&at))
    }

    /// Load what isn't yet.
    fn complete(&self) -> bool {
        let ok = (0..self.frames.len()).all(|i| self.frames[i].load(Ordering::Acquire) != 0 || self.is_empty(i) || self.fetch(i));
        self.old.store(ok, Ordering::Release);
        ok
    }

    fn loaded(&self) -> usize {
        self.frames.iter().filter(|f| f.load(Ordering::Relaxed) != 0).count()
    }
}

impl Drop for SharedImage {
    fn drop(&mut self) {
        let frames: Vec<u64> = self.frames.iter().map(|f| f.load(Ordering::Relaxed)).filter(|&f| f != 0).collect();
        paging::free_pages(&frames);
    }
}

fn size_of(s: &Section) -> u64 {
    if s.big != 0 { s.big } else { s.data.len() as u64 }
}

fn u64_at(d: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(d[at..at + 8].try_into().unwrap())
}

/// A program touched page `virt` of a shared image that isn't in its tables yet (from
/// swap::swap_in). True: it is there now.
pub fn page_in(pml4: u64, virt: u64) -> bool {
    let Some(image) = interrupts::without_interrupts(|| IMAGES.lock().iter().find(|k| (k.image.base..k.image.base + k.image.size).contains(&virt)).map(|k| k.image.clone())) else { return false };
    let i = ((virt - image.base) / 4096) as usize;
    if image.frames[i].load(Ordering::Acquire) == 0 && !image.fetch(i) {
        crate::println!("[wine] can't read a part of {}", image.path);
        return false;
    }
    if !paging::map_image_page(pml4, virt, image.frames[i].load(Ordering::Acquire)) {
        return false;
    }
    // Its loaded neighbours too, so that they don't each cost a fault.
    let first = i & !(CHUNK - 1);
    for k in first..(first + CHUNK).min(image.frames.len()) {
        let f = image.frames[k].load(Ordering::Acquire);
        if f != 0 {
            paging::map_image_neighbour(pml4, image.base + k as u64 * 4096, f);
        }
    }
    true
}

/// The blocks `lba .. lba + blocks` of `disk` are about to be used for something else.
/// If a loaded image's file is there, the rest of it comes into memory first.
pub fn before_reuse(disk: usize, lba: u64, blocks: u64) -> Result<(), String> {
    let hit = |i: &SharedImage| !i.old.load(Ordering::Acquire) && i.disk == disk && i.extents.iter().any(|e| lba < e.1 + e.2 && e.1 < lba + blocks);
    while let Some(i) = interrupts::without_interrupts(|| IMAGES.lock().iter().find(|k| hit(&k.image)).map(|k| k.image.clone())) {
        if !i.complete() {
            return Err(alloc::format!("{} is in use", i.path));
        }
    }
    Ok(())
}

/// How much of each shared image is loaded (`ntwhere`).
pub fn report() {
    let l: Vec<Arc<SharedImage>> = interrupts::without_interrupts(|| IMAGES.lock().iter().map(|k| k.image.clone()).collect());
    for i in l {
        crate::println!("  {}: {} of {} KB in memory", i.path, i.loaded() * 4, i.size >> 10);
    }
}

/// A shared image, and since when no program has used it (0 = in use).
struct Kept {
    image: Arc<SharedImage>,
    unused_since: u64,
}

static IMAGES: Mutex<Vec<Kept>> = Mutex::new(Vec::new());
/// Files being got ready right now: another program that wants one waits for it.
static LOADING: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// How long an image nobody uses is kept (ms): Chromium maps its DLL once only to read
/// it ahead and unmaps it before the real load; and closed browsers are often reopened.
const KEEP_MS: u64 = 60_000;
/// The longest wait for another program that gets the same file ready (ms).
const WAIT_MS: u64 = 120_000;

/// Where shared images go: the last TiB below ntdll. Other allocations start at one of
/// the ends of the range far away from most of it (Memory::find).
const REGION: (u64, u64) = (vm::HIGH - (1 << 40), vm::HIGH - (1 << 36));

/// Forget images unused for a while, or (`all`, when memory is low) every unused one.
pub fn expire(all: bool) {
    let now = crate::time::uptime_ms();
    let mut old = Vec::new();
    interrupts::without_interrupts(|| {
        let mut l = IMAGES.lock();
        let mut i = 0;
        while i < l.len() {
            let k = &mut l[i];
            if Arc::strong_count(&k.image) > 1 {
                k.unused_since = 0;
            } else if k.unused_since == 0 && !all {
                k.unused_since = now.max(1);
            } else if all || now.saturating_sub(k.unused_since) > KEEP_MS {
                old.push(l.swap_remove(i));
                continue;
            }
            i += 1;
        }
    });
    drop(old); // frees the pages, outside the lock
}

fn find(s: &Section) -> Option<Arc<SharedImage>> {
    interrupts::without_interrupts(|| IMAGES.lock().iter().find(|k| k.image.is(s)).map(|k| k.image.clone()))
}

/// A random free address for an image of `size` bytes, clear of the other shared ones.
fn pick_base(size: u64) -> Option<u64> {
    let slots = (REGION.1 - REGION.0 - size) / vm::GRANULARITY;
    for _ in 0..16 {
        let r = u64::from_le_bytes(crate::crypto::random32()[..8].try_into().unwrap());
        let base = REGION.0 + (r % slots) * vm::GRANULARITY;
        let clear = interrupts::without_interrupts(|| IMAGES.lock().iter().all(|k| base + size <= k.image.base || base >= k.image.base + k.image.size));
        if clear {
            return Some(base);
        }
    }
    None
}

/// Map a DLL or program: shared, or if it can't be, loaded for this program alone.
/// Returns (base, size, not at its own base).
pub fn map(s: &Section) -> Result<(u64, u64, bool), Status> {
    let t0 = crate::time::uptime_ms();
    let name = s.nt_name.rsplit('\\').next().unwrap_or("");
    let pe = u32_at(&s.data, 0x3C) as usize;
    // (Not 32-bit programs: theirs must lie in the low blocks. Nor DLLs that extras.rs
    // adds to.)
    if pe + 88 <= s.data.len() && u16_at(&s.data, pe + 24) == 0x20B && !super::extras::wants(&s.nt_name) {
        let size = (u32_at(&s.data, pe + 24 + 56) as u64).next_multiple_of(4096);
        if let Some(image) = shared(s, size) {
            if let Some(r) = map_shared(&image, s)? {
                noted(s, name, t0, ", read as it is used");
                return Ok(r);
            }
        }
    }
    if s.big == 0 {
        return super::files::map_image(&s.data, &s.nt_name, true);
    }
    let path = s.path.clone();
    let mut read_at = |off: u64, dst: &mut [u8]| -> Result<(), String> {
        match crate::user::files::read_range(&path, off, dst) {
            Ok(n) if n == dst.len() => Ok(()),
            Ok(_) => Err(String::from("cut short")),
            Err(e) => Err(alloc::format!("stick read error {e}")),
        }
    };
    let r = map_image_from(&s.data, &mut read_at, &s.nt_name, true, None)?;
    noted(s, name, t0, "");
    if s.no_exec {
        paging::protect_user(pml4(), r.0, r.1, false, false);
    }
    Ok(r)
}

fn noted(s: &Section, name: &str, t0: u64, how: &str) {
    if s.big != 0 {
        let ms = crate::time::uptime_ms() - t0;
        crate::cprint!(crate::framebuffer::colors::DIM, "  [wine] mapped {name} ({} MB{how}) in {ms} ms\n", s.big >> 20);
        super::prof::mark(&alloc::format!("{name} mapped ({} MB, {ms} ms)", s.big >> 20));
    }
}

/// Map all of a file for reading. None: not shared, the caller makes a copy.
pub fn map_file(s: &Section) -> Option<u64> {
    let len = size_of(s);
    // (A 32-bit program needs it in its low memory.)
    if len < 64 << 10 || with_nt(|p| p.wow.is_some()).unwrap_or(true) {
        return None;
    }
    let image = shared(s, len.next_multiple_of(4096))?;
    map_shared(&image, s).ok()?.map(|r| r.0)
}

/// The shared image of `s`, made now if there is none. None: it can't be shared.
fn shared(s: &Section, size: u64) -> Option<Arc<SharedImage>> {
    let key = s.path.to_ascii_lowercase();
    let t0 = crate::time::uptime_ms();
    if size == 0 || size > (REGION.1 - REGION.0) >> 8 || key.is_empty() {
        return None;
    }
    loop {
        if let Some(image) = find(s) {
            return Some(image);
        }
        let mine = interrupts::without_interrupts(|| {
            let mut l = LOADING.lock();
            let free = !l.contains(&key);
            if free {
                l.push(key.clone());
            }
            free
        });
        if mine {
            let image = pick_base(size).and_then(|base| if s.image { SharedImage::new(s, base, size) } else { SharedImage::plain(s, base, size) }).map(Arc::new);
            if let Some(i) = &image {
                interrupts::without_interrupts(|| IMAGES.lock().push(Kept { image: i.clone(), unused_since: 0 }));
            }
            interrupts::without_interrupts(|| LOADING.lock().retain(|k| *k != key));
            return image;
        }
        if crate::time::uptime_ms() - t0 > WAIT_MS {
            return None;
        }
        crate::sched::sleep_ms(5);
    }
}

/// Map a shared image into this program. Ok(None): its place isn't free here.
fn map_shared(image: &Arc<SharedImage>, s: &Section) -> Result<Option<(u64, u64, bool)>, Status> {
    let (base, size) = (image.base, image.size);
    let (protect, kind) = if image.plain { (2, vm::MEM_MAPPED) } else { (0x80, vm::MEM_IMAGE) };
    if !with_nt(|p| p.mem.claim_at(base, size, protect, kind, protect as u16)).unwrap_or(false) {
        return Ok(None);
    }
    if let Err(e) = map_pages(image, s) {
        forget_view(base, size);
        return Err(e);
    }
    if !image.plain {
        with_nt(|p| {
            p.mem.add_image(base, size, &s.data);
            p.images.insert(base, s.nt_name.clone());
        });
    }
    Ok(Some((base, size, image.delta != 0)))
}

fn map_pages(image: &Arc<SharedImage>, s: &Section) -> Result<(), Status> {
    // Held by the program before its first page is mapped.
    with_nt(|p| p.shared_images.insert(image.base, image.clone()));
    for &(rva, n) in &image.empty {
        paging::reserve_user(pml4(), image.base + rva, n, false).map_err(|_| STATUS_NO_MEMORY)?;
    }
    paging::map_image(pml4(), image.base, image.frames.len()).map_err(|_| STATUS_NO_MEMORY)?;
    // (A look-only view stays as it is: nothing writes to it or runs in it.)
    if !image.plain && !s.no_exec && !protect(image.base, &s.data) {
        return Err(STATUS_NO_MEMORY);
    }
    Ok(())
}

fn forget_view(base: u64, size: u64) {
    paging::unmap_user(pml4(), base, size);
    crate::smp::shootdown(pml4());
    with_nt(|p| {
        p.mem.areas.remove(&base);
        p.images.remove(&base);
        p.shared_images.remove(&base)
    });
}

/// Rights of an image's parts, as pe::load_from sets them: headers read-only, each
/// section as it asks (a page of a writable one becomes the program's own at its first use).
fn protect(base: u64, head: &[u8]) -> bool {
    let pml4 = pml4();
    let pe = u32_at(head, 0x3C) as usize;
    let table = pe + 24 + u16_at(head, pe + 20) as usize;
    let mut ok = true;
    for i in 0..u16_at(head, pe + 6) as usize {
        let at = table + i * 40;
        if at + 40 > head.len() {
            break;
        }
        let (vsize, rva, raw, flags) = (u32_at(head, at + 8) as u64, u32_at(head, at + 12) as u64, u32_at(head, at + 16) as u64, u32_at(head, at + 36));
        let span = vsize.max(raw);
        if span > 0 {
            ok &= paging::protect_user(pml4, base + rva, span, flags & 0x8000_0000 != 0, flags & 0x2000_0000 != 0);
        }
    }
    ok
}
