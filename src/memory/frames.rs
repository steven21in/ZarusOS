//! Physical frame allocator.
//!
//! Built from the UEFI memory map. Hands out 4 KiB frames by bumping through the free
//! regions, and reuses freed frames through a free list threaded through the frames
//! themselves (all RAM is identity mapped, so a frame's address is also a pointer).

use super::PAGE_SIZE;
use spin::Mutex;
use uefi::boot::MemoryType;
use uefi::mem::memory_map::MemoryMap;
use x86_64::PhysAddr;
use x86_64::structures::paging::{FrameAllocator, PhysFrame, Size4KiB};

const MAX_REGIONS: usize = 256;
const LOW_MEMORY_END: u64 = 0x10_0000; // 1 MiB

#[derive(Clone, Copy, Default)]
struct Region {
    start: u64,
    end: u64,
}

/// A summary of the firmware memory map, copied out so it survives our reclaiming of
/// the firmware's memory.
#[derive(Clone, Copy)]
pub struct MapEntry {
    pub start: u64,
    pub end: u64,
    pub ty: MemoryType,
}

pub struct Frames {
    regions: [Region; MAX_REGIONS],
    region_count: usize,
    current: usize,
    next: u64,
    free_list: u64,
    pub total_ram: u64,
    pub managed: u64,
    pub allocated: u64,
}

pub static FRAMES: FrameLock = FrameLock(Mutex::new(Frames {
    regions: [Region { start: 0, end: 0 }; MAX_REGIONS],
    region_count: 0,
    current: 0,
    next: 0,
    free_list: 0,
    total_ram: 0,
    managed: 0,
    allocated: 0,
}));

/// The lock around the free memory. Interrupts stay off while it is held: page tables
/// are changed with interrupts off, and a thread that was switched away from while
/// holding this lock would leave every processor waiting for it for ever.
pub struct FrameLock(Mutex<Frames>);

pub struct FrameGuard {
    frames: core::mem::ManuallyDrop<spin::MutexGuard<'static, Frames>>,
    on: bool,
}

impl FrameLock {
    pub fn lock(&'static self) -> FrameGuard {
        let on = x86_64::instructions::interrupts::are_enabled();
        x86_64::instructions::interrupts::disable();
        FrameGuard { frames: core::mem::ManuallyDrop::new(self.0.lock()), on }
    }
}

impl core::ops::Deref for FrameGuard {
    type Target = Frames;
    fn deref(&self) -> &Frames {
        &self.frames
    }
}

impl core::ops::DerefMut for FrameGuard {
    fn deref_mut(&mut self) -> &mut Frames {
        &mut self.frames
    }
}

impl Drop for FrameGuard {
    fn drop(&mut self) {
        // SAFETY: dropped here and never used again.
        unsafe { core::mem::ManuallyDrop::drop(&mut self.frames) };
        if self.on {
            x86_64::instructions::interrupts::enable();
        }
    }
}

/// Firmware memory map entries we keep for later (cache types, reclaiming).
pub static MEMORY_MAP: Mutex<([MapEntry; 512], usize)> =
    Mutex::new(([MapEntry { start: 0, end: 0, ty: MemoryType::RESERVED }; 512], 0));

pub fn is_ram(ty: MemoryType) -> bool {
    matches!(
        ty,
        MemoryType::CONVENTIONAL
            | MemoryType::LOADER_CODE
            | MemoryType::LOADER_DATA
            | MemoryType::BOOT_SERVICES_CODE
            | MemoryType::BOOT_SERVICES_DATA
            | MemoryType::RUNTIME_SERVICES_CODE
            | MemoryType::RUNTIME_SERVICES_DATA
            | MemoryType::ACPI_RECLAIM
            | MemoryType::ACPI_NON_VOLATILE
            | MemoryType::PERSISTENT_MEMORY
    )
}

/// 32-bit Windows programs (WoW64) need their memory below 4 GiB, where the kernel's
/// identity map of physical memory lives. So the 2 MiB blocks of low RAM (below 1 GiB)
/// that only free (or firmware boot-time) memory covers are kept away from the kernel
/// altogether: 32-bit programs get private pages at those addresses
/// (paging::map_user). One bit per block; none set = 32-bit programs can't run.
pub static WOW_BLOCKS: [core::sync::atomic::AtomicU64; 8] = [const { core::sync::atomic::AtomicU64::new(0) }; 8];
pub const WOW_BLOCK: u64 = 0x20_0000;
const WOW_FIRST: u64 = 1; // block 0 (below 2 MiB): the CPU start-up page, BIOS areas
/// Up to 512 MiB (of the Surface's 8 GiB) set aside: plenty for setup programs.
const WOW_LAST: u64 = 256;

/// Is the 2 MiB block holding `addr` one of the 32-bit programs' blocks?
pub fn wow_block(addr: u64) -> bool {
    let b = addr / WOW_BLOCK;
    b < 512 && WOW_BLOCKS[b as usize / 64].load(core::sync::atomic::Ordering::Relaxed) >> (b % 64) & 1 != 0
}

/// Bytes set aside for 32-bit programs.
pub fn wow_bytes() -> u64 {
    WOW_BLOCKS.iter().map(|w| w.load(core::sync::atomic::Ordering::Relaxed).count_ones() as u64).sum::<u64>() * WOW_BLOCK
}

fn find_wow_blocks(map: &impl MemoryMap) -> [u64; 8] {
    let mut bits = [0u64; 8];
    for b in WOW_FIRST..WOW_LAST {
        let (a, z) = (b * WOW_BLOCK, (b + 1) * WOW_BLOCK);
        let mut free = 0;
        let mut ok = true;
        for d in map.entries() {
            let (s, e) = (d.phys_start, d.phys_start + d.page_count * PAGE_SIZE);
            if s < z && a < e {
                if matches!(d.ty, MemoryType::CONVENTIONAL | MemoryType::BOOT_SERVICES_CODE | MemoryType::BOOT_SERVICES_DATA) {
                    free += e.min(z) - s.max(a);
                } else {
                    ok = false;
                }
            }
        }
        if ok && free == WOW_BLOCK {
            bits[b as usize / 64] |= 1 << (b % 64);
        }
    }
    bits
}

/// Physical pages the allocator never hands out (see paging::KUSER_SHARED_DATA).
pub const KERNEL_HOLE: (u64, u64) = (0x7FFE_0000, 0x7FFE_2000);

/// Is the hole free RAM, unused by the firmware and the loader (so programs may have
/// their own pages at that address)?
pub fn hole_is_free() -> bool {
    let saved = MEMORY_MAP.lock();
    let (a, b) = KERNEL_HOLE;
    let mut covered = 0;
    for e in &saved.0[..saved.1] {
        if e.start < b && a < e.end {
            if !matches!(e.ty, MemoryType::CONVENTIONAL | MemoryType::BOOT_SERVICES_CODE | MemoryType::BOOT_SERVICES_DATA) {
                return false;
            }
            covered += e.end.min(b) - e.start.max(a);
        }
    }
    covered == b - a
}

/// Take over free memory from the firmware memory map. Returns one page below 1 MiB
/// reserved for starting the other CPU cores (they begin in 16-bit real mode).
pub fn init(map: &impl MemoryMap) -> Option<u64> {
    let mut frames = FRAMES.lock();
    let mut saved = MEMORY_MAP.lock();
    let mut low_page = None;
    let wow = find_wow_blocks(map);
    for (k, w) in wow.iter().enumerate() {
        WOW_BLOCKS[k].store(*w, core::sync::atomic::Ordering::Relaxed);
    }
    let boxed = crate::blackbox::choose(map.entries().filter(|d| d.ty == MemoryType::CONVENTIONAL).map(|d| (d.phys_start, d.phys_start + d.page_count * PAGE_SIZE)));
    // (Also around the freeze recorder's block, which must outlive a restart.)
    let add = |f: &mut Frames, a: u64, b: u64| {
        if a < boxed.1 && boxed.0 < b {
            f.add_region(a, boxed.0);
            f.add_region(boxed.1, b);
        } else {
            f.add_region(a, b);
        }
    };
    let in_wow = |p: u64| p < 512 * WOW_BLOCK && wow[(p / WOW_BLOCK) as usize / 64] >> ((p / WOW_BLOCK) % 64) & 1 != 0;

    for desc in map.entries() {
        let start = desc.phys_start;
        let end = start + desc.page_count * PAGE_SIZE;
        if saved.1 < saved.0.len() {
            let i = saved.1;
            saved.0[i] = MapEntry { start, end, ty: desc.ty };
            saved.1 += 1;
        }
        if is_ram(desc.ty) {
            frames.total_ram += end - start;
        }
        if desc.ty != MemoryType::CONVENTIONAL {
            continue;
        }
        // Keep one page below 1 MiB (but not page 0) for the CPU start-up trampoline.
        if low_page.is_none() && start < LOW_MEMORY_END {
            let page = start.max(PAGE_SIZE);
            if page + PAGE_SIZE <= end.min(LOW_MEMORY_END) {
                low_page = Some(page);
            }
        }
        // Windows' fixed shared page (paging::KUSER_SHARED_DATA): programs see their own
        // page there, so the kernel must never keep anything at that physical address.
        let (hole, hole_end) = (KERNEL_HOLE.0, KERNEL_HOLE.1);
        let mut parts = [(start, end), (0, 0), (0, 0)];
        if start < hole_end && hole < end {
            parts = [(start, hole), (hole_end, end), (0, 0)];
        }
        // ...nor in the 32-bit programs' blocks.
        for (a, b) in parts {
            let mut run = a;
            let mut p = a;
            while p < b {
                let next = ((p / WOW_BLOCK) + 1) * WOW_BLOCK;
                let next = next.min(b);
                if in_wow(p) {
                    add(&mut frames, run, p);
                    run = next;
                }
                p = next;
            }
            add(&mut frames, run, b);
        }
    }
    sort_regions(&mut frames);
    low_page
}

/// Hand the firmware's boot-time memory to the allocator. Only safe once nothing we
/// still use lives there: we must have moved off the firmware's stack first.
pub fn reclaim_boot_services_memory() -> u64 {
    let saved_wow: [u64; 8] = core::array::from_fn(|k| WOW_BLOCKS[k].load(core::sync::atomic::Ordering::Relaxed));
    let saved = MEMORY_MAP.lock();
    let mut frames = FRAMES.lock();
    let mut reclaimed = 0;
    for entry in &saved.0[..saved.1] {
        if matches!(entry.ty, MemoryType::BOOT_SERVICES_CODE | MemoryType::BOOT_SERVICES_DATA) {
            let mut page = entry.start.max(LOW_MEMORY_END);
            while page + PAGE_SIZE <= entry.end {
                let b = page / WOW_BLOCK;
                let wow = b < 512 && saved_wow[b as usize / 64] >> (b % 64) & 1 != 0;
                if (KERNEL_HOLE.0..KERNEL_HOLE.1).contains(&page) || wow {
                    page += PAGE_SIZE;
                    continue;
                }
                // SAFETY: firmware boot memory is now unused RAM, identity mapped.
                unsafe { (page as *mut u64).write(frames.free_list) };
                frames.free_list = page;
                page += PAGE_SIZE;
                reclaimed += PAGE_SIZE;
            }
        }
    }
    frames.managed += reclaimed;
    reclaimed
}

fn sort_regions(frames: &mut Frames) {
    // Keep regions sorted by address so the first allocations come from low memory,
    // which the CPU start-up code needs (it can only load a 32-bit page table address).
    let count = frames.region_count;
    frames.regions[..count].sort_unstable_by_key(|r| r.start);
    frames.current = 0;
    frames.next = frames.regions[0].start;
}

impl Frames {
    fn add_region(&mut self, start: u64, end: u64) {
        let start = start.max(LOW_MEMORY_END);
        if end <= start || self.region_count == MAX_REGIONS {
            return;
        }
        self.regions[self.region_count] = Region { start, end };
        self.region_count += 1;
        self.managed += end - start;
    }

    pub fn alloc(&mut self) -> Option<u64> {
        let frame = if self.free_list != 0 {
            let frame = self.free_list;
            // SAFETY: freed frames store the address of the next free frame.
            self.free_list = unsafe { (frame as *const u64).read() };
            frame
        } else {
            loop {
                let region = *self.regions[..self.region_count].get(self.current)?;
                if self.next < region.start {
                    self.next = region.start;
                }
                if self.next + PAGE_SIZE <= region.end {
                    let frame = self.next;
                    self.next += PAGE_SIZE;
                    break frame;
                }
                self.current += 1;
            }
        };
        self.allocated += PAGE_SIZE;
        // SAFETY: the frame is free RAM, identity mapped.
        unsafe { core::ptr::write_bytes(frame as *mut u8, 0, PAGE_SIZE as usize) };
        Some(frame)
    }

    pub fn free(&mut self, frame: u64) {
        // SAFETY: the caller gives back a frame it owns; we reuse it to store the list.
        unsafe { (frame as *mut u64).write(self.free_list) };
        self.free_list = frame;
        self.allocated -= PAGE_SIZE;
    }
}

/// Adapter so the `x86_64` crate's page table code can allocate frames.
pub struct GlobalFrames;

unsafe impl FrameAllocator<Size4KiB> for GlobalFrames {
    fn allocate_frame(&mut self) -> Option<PhysFrame<Size4KiB>> {
        FRAMES.lock().alloc().map(|a| PhysFrame::containing_address(PhysAddr::new(a)))
    }
}

/// All RAM the firmware reported, in bytes.
pub fn total_ram() -> u64 {
    FRAMES.lock().total_ram
}

pub fn alloc_frame() -> Option<u64> {
    FRAMES.lock().alloc()
}


/// `pages` physically contiguous, zeroed frames that end below `limit`, for devices
/// that need one large DMA buffer. Taken from the not-yet-used part of a region.
pub fn alloc_contiguous(pages: u64, limit: u64) -> Option<u64> {
    let mut f = FRAMES.lock();
    let size = pages * PAGE_SIZE;
    for i in f.current..f.region_count {
        let region = f.regions[i];
        let start = if i == f.current { f.next.max(region.start) } else { region.start };
        if start + size <= region.end && start + size <= limit {
            // Frames skipped in earlier regions stay unused; that is fine for rare, large requests.
            if i == f.current {
                f.next = start + size;
            } else {
                // Keep allocating from the current region; carve this block off the front.
                f.regions[i].start = start + size;
            }
            f.allocated += size;
            // SAFETY: the block is free RAM, identity mapped.
            unsafe { core::ptr::write_bytes(start as *mut u8, 0, size as usize) };
            return Some(start);
        }
    }
    None
}
