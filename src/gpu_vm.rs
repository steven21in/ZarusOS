//! GPU address spaces and buffer objects for the 3D driver (Mesa's anv through our
//! i915-like device, /mnt/project-files/gpu3d/interface.md part A).
//!
//! `Vm`: one 48-bit GPU address space, Gen8+ 4-level tables (PML4 -> PDP -> PD -> PT,
//! 4 KiB pages), as i915's "full 48-bit PPGTT". The context image points at its PML4
//! (PDP0 register, with the context's addressing mode set to "legacy 64-bit"). As in
//! i915, every entry that maps nothing points at a scratch table, and at the bottom at
//! a scratch page, so a stray read or prefetch past a buffer lands there instead of
//! faulting the GPU (Gen9 has no recoverable page faults). One scratch set serves all
//! address spaces and is never freed.
//!
//! `Bo`: a buffer object, its own zeroed pages (shared with the program's mappings of
//! it, so neither frees them under the other), or a program's own memory (userptr,
//! pinned so swap and the program's unmapping leave it alone).
//!
//! Nothing here touches GPU registers. The caller must: invalidate the GPU's TLBs
//! (PIPE_CONTROL TLB invalidate, or a new context) after `Vm::take_changed` says so,
//! and only drop a `Bo` or unmap it from a `Vm` once the GPU is done with it.
//! Not yet tested on the GPU (QEMU has none).

#![allow(dead_code)] // the DRM device (gpu_drm) that uses all this comes next

use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use spin::Mutex;

#[path = "gpu_vm_math.rs"]
mod math;
pub use math::Cache;
use math::{pde, pte, PAGE};

/// Scratch page and tables: [page, PT, PD, PDP], made once.
static SCRATCH: Mutex<Option<[u64; 4]>> = Mutex::new(None);

/// What an entry that maps nothing holds, for the tables of each level: [in a PT, in a
/// PD, in a PDP, in the PML4].
fn empty_entries() -> Result<[u64; 4], String> {
    let s = x86_64::instructions::interrupts::without_interrupts(|| -> Result<[u64; 4], String> {
        let mut g = SCRATCH.lock();
        if let Some(s) = *g {
            return Ok(s);
        }
        let page = alloc_frame()?;
        let e0 = pte(page, Cache::Uncached); // i915 maps scratch uncached too
        let pt = match new_table(e0) {
            Ok(t) => t,
            Err(e) => {
                free_frame(page);
                return Err(e);
            }
        };
        let pd = new_table(pde(pt))?;
        let pdp = new_table(pde(pd))?;
        flush(page as *const u64, 512);
        let s = [page, pt, pd, pdp];
        *g = Some(s);
        Ok(s)
    })?;
    Ok([pte(s[0], Cache::Uncached), pde(s[1]), pde(s[2]), pde(s[3])])
}

fn alloc_frame() -> Result<u64, String> {
    // (Zeroed by the frame allocator.)
    crate::memory::frames::alloc_frame().ok_or_else(|| String::from("out of memory for GPU page tables"))
}

fn free_frame(f: u64) {
    x86_64::instructions::interrupts::without_interrupts(|| crate::memory::frames::FRAMES.lock().free(f));
}

/// A new table with all 512 entries `fill`, pushed out of the processor's caches.
fn new_table(fill: u64) -> Result<u64, String> {
    let t = alloc_frame()?;
    let p = t as *mut u64;
    for i in 0..512 {
        // SAFETY: our new frame, identity mapped.
        unsafe { p.add(i).write_volatile(fill) };
    }
    flush(p, 512);
    Ok(t)
}

/// Push `n` entries from `at` out of the processor's caches, so the GPU's page walker
/// sees them even if it doesn't snoop (Gen9 with an LLC does; this costs little and
/// doesn't depend on it). The caller ends with `fence`.
fn flush(at: *const u64, n: usize) {
    let end = at as u64 + n as u64 * 8;
    let mut l = at as u64 & !63;
    while l < end {
        // SAFETY: memory of ours, identity mapped.
        unsafe { core::arch::x86_64::_mm_clflush(l as *const u8) };
        l += 64;
    }
}

fn fence() {
    // SAFETY: just a barrier.
    unsafe { core::arch::x86_64::_mm_mfence() };
}

/// One GPU address space.
pub struct Vm {
    pml4: u64,
    empty: [u64; 4],
    /// Entries changed since `take_changed`: the GPU's TLBs may hold old ones.
    changed: bool,
}

impl Vm {
    pub fn new() -> Result<Vm, String> {
        let empty = empty_entries()?;
        let pml4 = new_table(empty[3])?;
        fence();
        Ok(Vm { pml4, empty, changed: false })
    }

    /// The PML4's physical address, for the context image (PDP0, 48-bit mode).
    pub fn pml4_phys(&self) -> u64 {
        self.pml4
    }

    /// True once after entries were changed or cleared: the GPU's TLBs need an
    /// invalidate before the next batch.
    pub fn take_changed(&mut self) -> bool {
        core::mem::take(&mut self.changed)
    }

    /// The page table for `va`, made (with the tables above it) if missing.
    fn table_for(&mut self, va: u64) -> Result<*mut u64, String> {
        let mut t = self.pml4;
        for level in (1..4).rev() {
            // SAFETY: one of our tables, identity mapped; the index is below 512.
            let e = unsafe { (t as *mut u64).add(math::index(va, level)) };
            let mut v = unsafe { e.read_volatile() };
            if v == self.empty[level as usize] || v & 1 == 0 {
                let new = new_table(self.empty[level as usize - 1])?;
                v = pde(new);
                unsafe { e.write_volatile(v) };
                flush(e, 1);
            }
            t = v & math::ADDR;
        }
        Ok(t as *mut u64)
    }

    /// The page table for `va` if there is one (None: scratch).
    fn table_of(&self, va: u64) -> Option<*mut u64> {
        let mut t = self.pml4;
        for level in (1..4).rev() {
            // SAFETY: as in table_for.
            let v = unsafe { (t as *const u64).add(math::index(va, level)).read_volatile() };
            if v == self.empty[level as usize] || v & 1 == 0 {
                return None;
            }
            t = v & math::ADDR;
        }
        Some(t as *mut u64)
    }

    /// Map `pages` (physical address of each 4 KiB page) at `gpu_va` (page aligned,
    /// below 1 << 48: the caller strips the sign extension of a "canonical" address).
    /// What was mapped there before is replaced. On failure (out of memory for tables)
    /// nothing of the range stays mapped.
    pub fn map(&mut self, gpu_va: u64, pages: &[u64], cache: Cache) -> Result<(), String> {
        math::range_ok(gpu_va, pages.len()).map_err(String::from)?;
        let end = gpu_va + pages.len() as u64 * PAGE;
        let mut va = gpu_va;
        while va < end {
            let stop = math::next_table(va, 0, end);
            let pt = match self.table_for(va) {
                Ok(pt) => pt,
                Err(e) => {
                    self.unmap(gpu_va, ((va - gpu_va) / PAGE) as usize);
                    fence();
                    return Err(e);
                }
            };
            let first = math::index(va, 0);
            let n = ((stop - va) / PAGE) as usize;
            for k in 0..n {
                let phys = pages[((va - gpu_va) / PAGE) as usize + k];
                // SAFETY: entries first .. first + n of our page table (n stays inside it).
                unsafe { pt.add(first + k).write_volatile(pte(phys, cache)) };
            }
            // SAFETY: inside the same table.
            flush(unsafe { pt.add(first) }, n);
            va = stop;
        }
        fence();
        self.changed = true;
        Ok(())
    }

    /// Unmap `n_pages` from `gpu_va` (they point at the scratch page again). The tables
    /// stay until the address space goes.
    pub fn unmap(&mut self, gpu_va: u64, n_pages: usize) {
        if math::range_ok(gpu_va, n_pages).is_err() {
            return;
        }
        let end = gpu_va + n_pages as u64 * PAGE;
        let mut va = gpu_va;
        while va < end {
            let stop = math::next_table(va, 0, end);
            if let Some(pt) = self.table_of(va) {
                let first = math::index(va, 0);
                let n = ((stop - va) / PAGE) as usize;
                for k in 0..n {
                    // SAFETY: as in map.
                    unsafe { pt.add(first + k).write_volatile(self.empty[0]) };
                }
                flush(unsafe { pt.add(first) }, n);
            }
            va = stop;
        }
        fence();
        self.changed = true;
    }
}

impl Drop for Vm {
    fn drop(&mut self) {
        // The tables only; the pages they map belong to their buffer objects.
        fn free_level(t: u64, level: usize, empty: &[u64; 4]) {
            if level > 0 {
                for i in 0..512 {
                    // SAFETY: one of our tables.
                    let v = unsafe { (t as *const u64).add(i).read_volatile() };
                    if v != empty[level] && v & 1 != 0 {
                        free_level(v & math::ADDR, level - 1, empty);
                    }
                }
            }
            free_frame(t);
        }
        free_level(self.pml4, 3, &self.empty);
    }
}

/// Memory left alone when making buffers, for the rest of the system.
const KEEP_FREE: u64 = 64 << 20;

/// A buffer object.
pub struct Bo {
    /// Physical address of each 4 KiB page.
    pub pages: Vec<u64>,
    /// Bytes (a whole number of pages).
    pub size: u64,
    /// How the GPU caches it (GEM_SET_CACHING). Changing it away from WriteBack: call
    /// `flush_cpu_caches` first.
    pub cache: Cache,
    /// GEM_SET_TILING's values, only kept for GEM_GET_TILING.
    pub tiling: u32,
    pub stride: u32,
    /// A program's own memory (userptr), pinned; not ours to free or to map.
    pub user: bool,
    /// Our pages, shared with the program's mappings of them (views).
    keep: Option<Arc<crate::nt::files::SharedPages>>,
}

impl Bo {
    /// `size` bytes (rounded up to pages, at most 1 GiB) of zeroed memory. The pages
    /// need not be next to each other.
    pub fn new(size: u64) -> Result<Bo, String> {
        let n = math::bo_pages(size).map_err(String::from)?;
        let bytes = n as u64 * PAGE;
        if crate::memory::paging::free_bytes() < bytes + KEEP_FREE {
            return Err(String::from("out of memory for a GPU buffer"));
        }
        let mut pages = Vec::new();
        pages.try_reserve_exact(n).map_err(|_| String::from("out of memory for a GPU buffer"))?;
        for _ in 0..n {
            match crate::memory::frames::alloc_frame() {
                Some(f) => pages.push(f), // (zeroed by the frame allocator)
                None => {
                    crate::memory::paging::free_pages(&pages);
                    return Err(String::from("out of memory for a GPU buffer"));
                }
            }
        }
        let keep = crate::nt::files::SharedPages::new(n);
        keep.with(|p| p.copy_from_slice(&pages));
        Ok(Bo { pages, size: bytes, cache: Cache::WriteBack, tiling: 0, stride: 0, user: false, keep: Some(Arc::new(keep)) })
    }

    /// GEM_USERPTR: `size` bytes of program memory at `va` in address space `pml4`
    /// (both page aligned). Each page is brought in and pinned (paging::pin_user_page):
    /// swap doesn't move it, and if the program frees it or ends while we still have it,
    /// it is freed only when this buffer goes. Only the program's own writable memory:
    /// not shared sections, file views or DLL pages (refused).
    pub fn from_user(pml4: u64, va: u64, size: u64) -> Result<Bo, String> {
        if va % PAGE != 0 || size % PAGE != 0 {
            return Err(String::from("userptr range not page aligned"));
        }
        let n = math::bo_pages(size).map_err(String::from)?;
        let mut pages = Vec::new();
        pages.try_reserve_exact(n).map_err(|_| String::from("out of memory"))?;
        for k in 0..n as u64 {
            match crate::memory::paging::pin_user_page(pml4, va + k * PAGE) {
                Some(f) => pages.push(f),
                None => {
                    for &f in &pages {
                        crate::memory::paging::unpin(f);
                    }
                    return Err(format!("userptr page {:#x} not usable", va + k * PAGE));
                }
            }
        }
        Ok(Bo { pages, size, cache: Cache::WriteBack, tiling: 0, stride: 0, user: true, keep: None })
    }

    /// Push the buffer out of the processor's caches (before the GPU uses it uncached
    /// or write-combined, which doesn't snoop them).
    pub fn flush_cpu_caches(&self) {
        for &p in &self.pages {
            flush(p as *const u64, 512);
        }
        fence();
    }

    /// Map the buffer into the calling program at a free address (write-combined if `wc`,
    /// else write-back) and return the address. The mapping keeps the pages alive, also
    /// past this buffer, until `unmap_from_process`, NtUnmapViewOfSection or the program's
    /// end; neither frees them twice (they are a shared section's, which only the last
    /// holder frees).
    pub fn map_into_process(&self, wc: bool) -> Result<u64, String> {
        let Some(keep) = self.keep.clone() else { return Err(String::from("a userptr buffer can't be mapped")) };
        let pml4 = crate::nt::pml4();
        if pml4 == 0 {
            return Err(String::from("not a Windows program"));
        }
        let size = self.size;
        let vm = crate::nt::vm::MEM_MAPPED;
        let base = crate::nt::with_nt(|p| p.mem.claim(size, true, 4, vm, 4)).flatten().ok_or_else(|| String::from("no room for the buffer"))?;
        if let Err(e) = crate::memory::paging::map_user_frames_cached(pml4, base, &self.pages, wc) {
            crate::memory::paging::unmap_user(pml4, base, size);
            crate::nt::with_nt(|p| p.mem.areas.remove(&base));
            return Err(String::from(e));
        }
        crate::nt::with_nt(|p| p.views.insert(base, keep));
        Ok(base)
    }

    /// Undo `map_into_process` at `addr` (`size`: the buffer's size, or 0). Only such
    /// mappings (shared-memory views) are taken.
    pub fn unmap_from_process(addr: u64, size: u64) -> Result<(), String> {
        let pml4 = crate::nt::pml4();
        let area = crate::nt::with_nt(|p| {
            let a = p.mem.area_of(addr)?;
            let ok = a.base == addr && a.kind == crate::nt::vm::MEM_MAPPED && p.views.contains_key(&addr) && (size == 0 || size.next_multiple_of(PAGE) == a.size);
            ok.then_some(a.size)
        })
        .flatten();
        let Some(len) = area else { return Err(String::from("not a GPU buffer mapping")) };
        // Unmapped while still taken in the books, then let go (see nt::vm::free).
        crate::memory::paging::unmap_user(pml4, addr, len);
        // The pages may be freed below: no processor may still reach them.
        crate::smp::shootdown(pml4);
        let keep = crate::nt::with_nt(|p| {
            p.mem.areas.remove(&addr);
            p.views.remove(&addr)
        });
        drop(keep); // (out of the program's lock: may free many pages)
        Ok(())
    }
}

impl Drop for Bo {
    fn drop(&mut self) {
        if self.user {
            for &f in &self.pages {
                crate::memory::paging::unpin(f);
            }
        }
        // Our own pages: freed with the last of `keep` (here, or the program's last view).
    }
}
