//! Our own page tables.
//!
//! UEFI hands over with its own page tables, which live in firmware memory we want to
//! reclaim and which map the framebuffer as uncached (slow). We build fresh tables:
//! an identity map of all physical memory using 2 MiB pages, with the right cache type
//! per region, plus 4 KiB mappings in the upper half for the heap and kernel stacks.

use super::PAGE_SIZE;
use super::frames::{self, GlobalFrames, MEMORY_MAP};
use core::sync::atomic::{AtomicU64, Ordering};
use spin::Mutex;
use x86_64::registers::control::{Cr3, Cr3Flags};
use x86_64::registers::model_specific::{Efer, EferFlags};
use x86_64::registers::model_specific::Msr;
use x86_64::structures::paging::{
    Mapper, OffsetPageTable, Page, PageTable, PageTableFlags as F, PhysFrame, Size4KiB,
};
use x86_64::{PhysAddr, VirtAddr};

const TWO_MIB: u64 = 2 * 1024 * 1024;
const ONE_GIB: u64 = 1024 * 1024 * 1024;

/// IA32_PAT: entry 1 becomes write-combining (was write-through), the rest are the
/// power-on defaults. Page flags PWT=1, PCD=0 then select write-combining.
const PAT_VALUE: u64 = 0x0007_0406_0007_0106;
const IA32_PAT: u32 = 0x277;

pub const STACKS_START: u64 = 0xFFFF_A000_0000_0000;

/// Registers of devices the firmware put above 1 TiB (`map_mmio`), and which physical
/// ranges are there; the number is the room used.
const DEVICES_START: u64 = 0xFFFF_B000_0000_0000;
static HIGH_DEVICES: Mutex<(alloc::vec::Vec<((u64, u64), u64)>, u64)> = Mutex::new((alloc::vec::Vec::new(), 0));

static PML4_PHYS: AtomicU64 = AtomicU64::new(0);
static NEXT_STACK: AtomicU64 = AtomicU64::new(STACKS_START);
static MAPPER: Mutex<Option<OffsetPageTable<'static>>> = Mutex::new(None);

/// Cache type for one 2 MiB identity-mapped page.
fn cache_flags(start: u64, framebuffer: (u64, u64)) -> F {
    let end = start + TWO_MIB;
    if start < framebuffer.1 && framebuffer.0 < end {
        return F::WRITE_THROUGH; // PAT entry 1 = write-combining
    }
    let map = MEMORY_MAP.lock();
    let is_ram = map.0[..map.1]
        .iter()
        .any(|e| frames::is_ram(e.ty) && e.start < end && start < e.end);
    if is_ram { F::empty() } else { F::NO_CACHE | F::WRITE_THROUGH } // write-back / uncached
}

/// Program the PAT on the calling CPU. Every CPU must use the same value.
/// Also turns on no-execute support, which our stack and heap mappings use.
pub fn init_pat() {
    // SAFETY: writing a valid PAT value; every CPU gets the same one. NXE is supported
    // by every x86_64 CPU we care about.
    unsafe {
        Msr::new(IA32_PAT).write(PAT_VALUE);
        Efer::update(|f| f.insert(EferFlags::NO_EXECUTE_ENABLE));
    }
}

/// Build the new tables and switch to them. Returns the size of the identity map.
pub fn init(framebuffer: (u64, u64)) -> u64 {
    init_pat();
    // Map all RAM. MMIO above 4 GiB (e.g. 64-bit PCI devices) gets mapped by its
    // driver later; firmware maps often list huge windows up there.
    let top = {
        let map = MEMORY_MAP.lock();
        map.0[..map.1].iter().filter(|e| frames::is_ram(e.ty)).map(|e| e.end).max().unwrap_or(0)
    };
    // Cover at least 4 GiB so the local APIC, IO APIC and PCI MMIO are reachable.
    let top = top.max(framebuffer.1).max(4 * ONE_GIB).next_multiple_of(ONE_GIB);

    let pml4_phys = frames::alloc_frame().expect("out of memory for the page tables");
    assert!(pml4_phys < 4 * ONE_GIB, "CPU start-up needs the PML4 below 4 GiB");
    let table = |phys: u64| unsafe { &mut *(phys as *mut PageTable) };
    let present = F::PRESENT | F::WRITABLE;

    let mut addr = 0;
    while addr < top {
        let pml4 = table(pml4_phys);
        let l4 = &mut pml4[(addr >> 39) as usize & 511];
        if l4.is_unused() {
            let f = frames::alloc_frame().expect("out of memory for the page tables");
            l4.set_addr(PhysAddr::new(f), present);
        }
        let pdpt = table(l4.addr().as_u64());
        let l3 = &mut pdpt[(addr >> 30) as usize & 511];
        let pd_phys = frames::alloc_frame().expect("out of memory for the page tables");
        l3.set_addr(PhysAddr::new(pd_phys), present);
        let pd = table(pd_phys);
        for i in 0..512 {
            let start = addr + i as u64 * TWO_MIB;
            pd[i].set_addr(PhysAddr::new(start), present | F::HUGE_PAGE | cache_flags(start, framebuffer));
        }
        addr += ONE_GIB;
    }

    // SAFETY: the new tables identity map everything the kernel is using right now.
    unsafe {
        Cr3::write(PhysFrame::containing_address(PhysAddr::new(pml4_phys)), Cr3Flags::empty());
        *MAPPER.lock() = Some(OffsetPageTable::new(table(pml4_phys), VirtAddr::new(0)));
    }
    PML4_PHYS.store(pml4_phys, Ordering::SeqCst);
    top
}

pub fn pml4_phys() -> u64 {
    PML4_PHYS.load(Ordering::SeqCst)
}

/// Physical address behind a kernel virtual address (None if not mapped), e.g. for
/// handing heap buffers to a device that reads memory itself (the GPU).
pub fn translate(virt: u64) -> Option<u64> {
    use x86_64::structures::paging::Translate;
    let mapper = MAPPER.lock();
    mapper.as_ref()?.translate_addr(VirtAddr::new(virt)).map(|p| p.as_u64())
}

/// Like `translate`, but gives up (None) instead of waiting when the page tables are
/// locked: for the crash path, where the lock holder may be the code that crashed.
pub fn translate_nowait(virt: u64) -> Option<u64> {
    use x86_64::structures::paging::Translate;
    let mapper = MAPPER.try_lock()?;
    mapper.as_ref()?.translate_addr(VirtAddr::new(virt)).map(|p| p.as_u64())
}

/// Map `size` bytes at `virt` to freshly allocated frames.
pub fn map_new(virt: u64, size: u64) {
    let mut mapper = MAPPER.lock();
    let mapper = mapper.as_mut().expect("paging not initialised");
    let flags = F::PRESENT | F::WRITABLE | F::NO_EXECUTE;
    for offset in (0..size).step_by(PAGE_SIZE as usize) {
        let page = Page::<Size4KiB>::containing_address(VirtAddr::new(virt + offset));
        let frame = frames::alloc_frame().expect("out of physical memory");
        let frame = PhysFrame::containing_address(PhysAddr::new(frame));
        // SAFETY: the page is in our private upper-half range and not mapped yet.
        unsafe { mapper.map_to(page, frame, flags, &mut GlobalFrames) }
            .expect("page already mapped")
            .flush();
    }
}

/// Unmap `size` bytes at `virt` and give the frames back.
pub fn unmap_and_free(virt: u64, size: u64) {
    let mut mapper = MAPPER.lock();
    let mapper = mapper.as_mut().expect("paging not initialised");
    for offset in (0..size).step_by(PAGE_SIZE as usize) {
        let page = Page::<Size4KiB>::containing_address(VirtAddr::new(virt + offset));
        if let Ok((frame, flush)) = mapper.unmap(page) {
            flush.flush();
            frames::FRAMES.lock().free(frame.start_address().as_u64());
        }
    }
    // Other CPUs may have cached the old mappings, but the range is never reused
    // (stack addresses only grow), so a stale entry can only point at a guard area.
}

/// A kernel stack with an unmapped guard page below it, so an overflow page-faults
/// (and shows the crash screen) instead of corrupting memory.
#[derive(Clone, Copy, Debug)]
pub struct Stack {
    pub bottom: u64,
    pub size: u64,
}

impl Stack {
    pub fn top(&self) -> u64 {
        self.bottom + self.size
    }
}

pub fn alloc_stack(size: u64) -> Stack {
    let size = size.next_multiple_of(PAGE_SIZE);
    let bottom = NEXT_STACK.fetch_add(size + PAGE_SIZE, Ordering::SeqCst) + PAGE_SIZE;
    map_new(bottom, size);
    Stack { bottom, size }
}

pub fn free_stack(stack: Stack) {
    unmap_and_free(stack.bottom, stack.size);
}

/// Make a device's registers reachable: identity map `size` bytes at `phys` as uncached.
/// Addresses inside the boot-time identity map are already mapped and left alone; this
/// matters for 64-bit PCI devices placed above 4 GiB.
pub fn map_mmio(phys: u64, size: u64) -> u64 {
    use x86_64::structures::paging::mapper::MapToError;
    let mut mapper = MAPPER.lock();
    let mapper = mapper.as_mut().expect("paging not initialised");
    let flags = F::PRESENT | F::WRITABLE | F::NO_EXECUTE | F::NO_CACHE | F::WRITE_THROUGH;
    let start = phys & !(PAGE_SIZE - 1);
    let end = (phys + size).next_multiple_of(PAGE_SIZE);
    // Below 1 TiB at their own address. Higher up is the apps' part of the address
    // space: a program's thread using the device (saving to the stick) would find
    // nothing there, so those go into the kernel's upper half.
    let mut high = HIGH_DEVICES.lock();
    let virt = if end <= USER_START {
        start
    } else if let Some(&(_, v)) = high.0.iter().find(|&&(p, _)| p == (start, end)) {
        return v + (phys - start);
    } else {
        let v = DEVICES_START + high.1;
        high.1 += end - start + PAGE_SIZE;
        high.0.push(((start, end), v));
        v
    };
    for addr in (start..end).step_by(PAGE_SIZE as usize) {
        let page = Page::<Size4KiB>::containing_address(VirtAddr::new(virt + (addr - start)));
        let frame = PhysFrame::containing_address(PhysAddr::new(addr));
        // SAFETY: identity mapping device memory; nothing else lives at these addresses.
        match unsafe { mapper.map_to(page, frame, flags, &mut GlobalFrames) } {
            Ok(flush) => flush.flush(),
            Err(MapToError::ParentEntryHugePage) | Err(MapToError::PageAlreadyMapped(_)) => {}
            Err(MapToError::FrameAllocationFailed) => panic!("out of memory mapping device registers"),
        }
    }
    virt + (phys - start)
}

// ---------------------------------------------------------------------------------
// Address spaces for apps (user mode).
//
// Every app gets its own PML4. Its kernel half is shared with the kernel's tables: the
// identity map and device registers (PML4 entries 0 and 1, the first TiB, not reachable
// from user mode because their entries lack the USER bit; 64-bit PCI devices can sit up
// there, e.g. QEMU's xHCI at 768 GiB) and the upper half (heap, stacks, registers of
// devices above 1 TiB, e.g. QEMU's xHCI at 56 TiB with KVM). Apps live in
// PML4 entries 2..=255, i.e. 1 TiB .. 128 TiB, which the kernel never uses. So the
// kernel can read an app's memory and reach every device during a system call, and
// switching apps is just a CR3 write.

/// PML4 entries below this one belong to the kernel in every address space.
const KERNEL_LOW_ENTRIES: usize = 2;

/// First and last+1 address an app may use.
pub const USER_START: u64 = 0x0000_0100_0000_0000;
pub const USER_END: u64 = 0x0000_8000_0000_0000;

/// Give the kernel's upper half (and its low TiB) a page table for each of their PML4
/// entries now, so every app's PML4 can share them and sees later kernel mappings (new
/// stacks, device registers...) too.
pub fn prepare_shared_upper_half() {
    let pml4 = unsafe { &mut *(pml4_phys() as *mut PageTable) };
    for i in (0..KERNEL_LOW_ENTRIES).chain(256..512) {
        if pml4[i].is_unused() {
            let f = frames::alloc_frame().expect("out of memory for the page tables");
            unsafe { core::ptr::write_bytes(f as *mut u8, 0, PAGE_SIZE as usize) };
            pml4[i].set_addr(PhysAddr::new(f), F::PRESENT | F::WRITABLE);
        }
    }
    for i in KERNEL_LOW_ENTRIES..256 {
        assert!(pml4[i].is_unused(), "kernel mapping in the app range (PML4 entry {i})");
    }
}

fn zeroed_frame() -> Option<u64> {
    let f = frames::alloc_frame()?;
    // SAFETY: a free frame, identity mapped.
    unsafe { core::ptr::write_bytes(f as *mut u8, 0, PAGE_SIZE as usize) };
    Some(f)
}

/// Windows' KUSER_SHARED_DATA: a read-only page every Windows program (and Wine's
/// ntdll) reads at this fixed address (time, version, processor features). The page
/// after it holds where ntdll's system calls go. Both sit in the kernel's identity-mapped
/// low TiB, so a program that wants them gets private copies of the page tables down to
/// that 2 MiB block; the physical pages behind the two addresses are kept free
/// (frames::KERNEL_HOLE), so the kernel never misses anything of its own there.
pub const KUSER_SHARED_DATA: u64 = 0x7FFE_0000;

/// Private low-TiB tables of address spaces that have the Windows pages: freed with them.
static PRIVATE_LOW: Mutex<alloc::collections::BTreeMap<u64, [u64; 3]>> = Mutex::new(alloc::collections::BTreeMap::new());

/// Map the frames `pages` (user, read-only; the second one executable) at
/// KUSER_SHARED_DATA in the address space `pml4`.
pub fn map_windows_pages(pml4: u64, pages: [u64; 2]) -> Result<(), &'static str> {
    // Firmware memory there (OVMF keeps some) is only hidden from this
    // program's view: the program sees its own two pages at that address, and the
    // kernel never touches firmware memory at those addresses while it runs.
    if !frames::hole_is_free() {
        static ONCE: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
        if !ONCE.swap(true, core::sync::atomic::Ordering::Relaxed) {
            crate::println!("[wine] firmware memory sits behind the shared page; covering it for Windows programs only");
        }
    }
    let low = |t: u64| unsafe { &mut *(t as *mut PageTable) };
    let up = F::PRESENT | F::WRITABLE | F::USER_ACCESSIBLE;
    let p = low(pml4);
    if PRIVATE_LOW.lock().contains_key(&pml4) {
        return Ok(());
    }
    let copy = |from: u64| -> Result<u64, &'static str> {
        let f = zeroed_frame().ok_or("out of memory")?;
        unsafe { core::ptr::copy_nonoverlapping(from as *const u8, f as *mut u8, PAGE_SIZE as usize) };
        Ok(f)
    };
    let v = KUSER_SHARED_DATA;
    let (i4, i3, i2) = ((v >> 39) as usize & 511, (v >> 30) as usize & 511, (v >> 21) as usize & 511);
    let pdpt = copy(p[i4].addr().as_u64())?;
    let pd_k = low(pdpt)[i3].addr().as_u64();
    if low(pdpt)[i3].flags().contains(F::HUGE_PAGE) || low(pdpt)[i3].is_unused() {
        return Err("unexpected kernel mapping at the shared page");
    }
    let pd = copy(pd_k)?;
    let huge = low(pd)[i2].clone();
    if !huge.flags().contains(F::HUGE_PAGE) {
        return Err("unexpected kernel mapping at the shared page");
    }
    let pt = zeroed_frame().ok_or("out of memory")?;
    let base = huge.addr().as_u64();
    let flags = huge.flags() - F::HUGE_PAGE;
    for (k, e) in low(pt).iter_mut().enumerate() {
        e.set_addr(PhysAddr::new(base + k as u64 * PAGE_SIZE), flags);
    }
    let k = ((v >> 12) & 511) as usize;
    low(pt)[k].set_addr(PhysAddr::new(pages[0]), F::PRESENT | F::USER_ACCESSIBLE | F::NO_EXECUTE);
    low(pt)[k + 1].set_addr(PhysAddr::new(pages[1]), F::PRESENT | F::USER_ACCESSIBLE);
    low(pd)[i2].set_addr(PhysAddr::new(pt), up);
    low(pdpt)[i3].set_addr(PhysAddr::new(pd), up);
    let pml4_flags = p[i4].flags() | F::USER_ACCESSIBLE;
    p[i4].set_addr(PhysAddr::new(pdpt), pml4_flags);
    PRIVATE_LOW.lock().insert(pml4, [pdpt, pd, pt]);
    let shadow = shadow_of(pml4);
    if shadow != 0 {
        shadow_page(shadow, v, pages[0], F::PRESENT | F::USER_ACCESSIBLE | F::NO_EXECUTE)?;
        shadow_page(shadow, v + PAGE_SIZE, pages[1], F::PRESENT | F::USER_ACCESSIBLE)?;
    }
    Ok(())
}

/// The shadow tables of locked programs (gates.rs), by their full ones.
static SHADOWS: Mutex<alloc::collections::BTreeMap<u64, u64>> = Mutex::new(alloc::collections::BTreeMap::new());

/// The shadow of address space `pml4` (0: it has none).
pub fn shadow_of(pml4: u64) -> u64 {
    x86_64::instructions::interrupts::without_interrupts(|| SHADOWS.lock().get(&pml4).copied()).unwrap_or(0)
}

/// Give the new address space `pml4` a shadow, before any thread runs in it.
pub fn make_shadow(pml4: u64) -> Result<(), &'static str> {
    if !crate::gates::ready() {
        return Ok(()); // this processor doesn't need it
    }
    let shadow = zeroed_frame().ok_or("out of memory")?;
    x86_64::instructions::interrupts::without_interrupts(|| SHADOWS.lock().insert(pml4, shadow));
    for (page, writable, executable) in crate::gates::pages() {
        let mut flags = F::PRESENT;
        if writable {
            flags |= F::WRITABLE;
        }
        if !executable {
            flags |= F::NO_EXECUTE;
        }
        shadow_page(shadow, page, page, flags)?; // (the kernel's memory is identity mapped)
    }
    Ok(())
}

/// Map one low page in a shadow's own tables.
fn shadow_page(shadow: u64, virt: u64, phys: u64, flags: F) -> Result<(), &'static str> {
    let mut table = shadow;
    for shift in [39u64, 30, 21] {
        // SAFETY: tables of this shadow, identity mapped, changed only while it is made.
        let e = unsafe { &mut (&mut *(table as *mut PageTable))[(virt >> shift) as usize & 511] };
        if e.is_unused() {
            e.set_addr(PhysAddr::new(zeroed_frame().ok_or("out of memory")?), F::PRESENT | F::WRITABLE | F::USER_ACCESSIBLE);
        }
        table = e.addr().as_u64();
    }
    // SAFETY: as above.
    unsafe { (&mut *(table as *mut PageTable))[(virt >> 12) as usize & 511].set_addr(PhysAddr::new(phys), flags) };
    Ok(())
}

/// Address space `pml4` got a new top-level entry, for `virt`: its shadow gets it too.
/// (Below that level both use the same tables.)
fn mirror(pml4: u64, virt: u64) {
    let shadow = shadow_of(pml4);
    let i = (virt >> 39) as usize & 511;
    if shadow != 0 && i >= KERNEL_LOW_ENTRIES {
        // SAFETY: both are top-level tables, identity mapped; under TABLES.
        unsafe { (&mut *(shadow as *mut PageTable))[i] = (&*(pml4 as *const PageTable))[i].clone() };
    }
}

/// Free a shadow: its own low tables and itself (the rest belongs to the full tables).
fn free_shadow(pml4: u64) {
    let Some(shadow) = x86_64::instructions::interrupts::without_interrupts(|| SHADOWS.lock().remove(&pml4)) else { return };
    fn free(table: u64, level: u32) {
        if level > 1 {
            // SAFETY: a table of this shadow, which no processor uses any more.
            for e in unsafe { &*(table as *const PageTable) }.iter().filter(|e| !e.is_unused()) {
                free(e.addr().as_u64(), level - 1);
            }
        }
        frames::FRAMES.lock().free(table);
    }
    // SAFETY: as above.
    for e in unsafe { &*(shadow as *const PageTable) }.iter().take(KERNEL_LOW_ENTRIES).filter(|e| !e.is_unused()) {
        free(e.addr().as_u64(), 3);
    }
    frames::FRAMES.lock().free(shadow);
}

/// Address spaces of 32-bit Windows programs (their PML4s; 0 = free slot) and the
/// private page directory each has for the first GiB, where their low memory lives.
static WOW_SPACES: [(AtomicU64, AtomicU64); 16] = [const { (AtomicU64::new(0), AtomicU64::new(0)) }; 16];

fn is_wow_space(pml4: u64) -> bool {
    pml4 != 0 && WOW_SPACES.iter().any(|(p, _)| p.load(Ordering::Relaxed) == pml4)
}

/// May the app of address space `pml4` use address `virt`? Its normal range, or, for a
/// 32-bit program, the low blocks kept for those (frames::WOW_BLOCKS).
pub fn user_va(pml4: u64, virt: u64) -> bool {
    (USER_START..USER_END).contains(&virt) || (frames::wow_block(virt) && is_wow_space(pml4))
}

/// Give address space `pml4` (with the Windows pages already mapped) the low blocks
/// for 32-bit code: a private copy of the first GiB's page directory, with the blocks'
/// entries emptied (map_user fills them with the program's own pages).
pub fn make_wow_space(pml4: u64) -> Result<(), &'static str> {
    if frames::wow_bytes() == 0 {
        return Err("no low memory was kept for 32-bit programs at start-up");
    }
    let pdpt = PRIVATE_LOW.lock().get(&pml4).map(|t| t[0]).ok_or("the Windows pages aren't mapped yet")?;
    let low = |t: u64| unsafe { &mut *(t as *mut PageTable) };
    let pd_k = low(pdpt)[0].addr().as_u64();
    let pd = zeroed_frame().ok_or("out of memory")?;
    // SAFETY: both are page tables, identity mapped.
    unsafe { core::ptr::copy_nonoverlapping(pd_k as *const u8, pd as *mut u8, PAGE_SIZE as usize) };
    for i in 0..512u64 {
        if frames::wow_block(i * frames::WOW_BLOCK) {
            low(pd)[i as usize].set_unused();
        }
    }
    let slot = WOW_SPACES.iter().find(|(p, _)| p.compare_exchange(0, pml4, Ordering::SeqCst, Ordering::SeqCst).is_ok()).ok_or("too many 32-bit programs at once")?;
    slot.1.store(pd, Ordering::SeqCst);
    low(pdpt)[0].set_addr(PhysAddr::new(pd), F::PRESENT | F::WRITABLE | F::USER_ACCESSIBLE);
    Ok(())
}

/// Free a 32-bit program's low pages and tables (from free_address_space).
fn free_wow_space(pml4: u64) {
    let Some((p, d)) = WOW_SPACES.iter().find(|(p, _)| p.load(Ordering::SeqCst) == pml4) else { return };
    let pd = d.load(Ordering::SeqCst);
    let t = unsafe { &*(pd as *const PageTable) };
    for i in 0..512u64 {
        let e = &t[i as usize];
        if !frames::wow_block(i * frames::WOW_BLOCK) || e.is_unused() {
            continue;
        }
        let pt = e.addr().as_u64();
        let leaves = unsafe { &*(pt as *const PageTable) };
        for l in leaves.iter() {
            if l.is_unused() {
                continue;
            }
            if l.flags().contains(F::BIT_10) {
                // a shared section's page: the section frees it
            } else if l.flags().contains(F::PRESENT) && pinned_let_go(l.addr().as_u64()) {
                // the GPU still uses it: `unpin` frees it
            } else if l.flags().contains(F::PRESENT) {
                frames::FRAMES.lock().free(l.addr().as_u64());
            } else if l.flags().bits() & ZERO != 0 {
                PROMISED.fetch_sub(1, Ordering::Relaxed);
            } else {
                crate::swap::forget(l.addr().as_u64() >> 12);
            }
        }
        frames::FRAMES.lock().free(pt);
    }
    frames::FRAMES.lock().free(pd);
    d.store(0, Ordering::SeqCst);
    p.store(0, Ordering::SeqCst);
}

/// A new, empty app address space. Returns the physical address of its PML4.
pub fn new_address_space() -> Option<u64> {
    let pml4 = zeroed_frame()?;
    let (new, kernel) = unsafe { (&mut *(pml4 as *mut PageTable), &*(pml4_phys() as *const PageTable)) };
    for i in (0..KERNEL_LOW_ENTRIES).chain(256..512) {
        new[i] = kernel[i].clone();
    }
    Some(pml4)
}

/// Map `size` bytes at `virt` (page aligned, inside the app range) in the address space
/// `pml4` to fresh zeroed frames. Pages already mapped are left alone.
pub fn map_user(pml4: u64, virt: u64, size: u64, writable: bool, executable: bool) -> Result<(), &'static str> {
    // One change to app page tables at a time: two threads of a program mapping at
    // once could each make a new page table for the same slot, and the one written
    // first (with the other's new pages in it) was lost.
    // (In 1 MiB steps, so a big image doesn't keep interrupts off for long.)
    if virt % PAGE_SIZE != 0 {
        return Err("address outside the app range");
    }
    let mut at = virt;
    let end = virt.saturating_add(size);
    while at < end {
        let n = (end - at).min(1 << 20);
        x86_64::instructions::interrupts::without_interrupts(|| {
            let _g = TABLES.lock();
            map_user_locked(pml4, at, n, writable, executable, true)
        })?;
        at += n;
    }
    Ok(())
}

/// Page-table bit 8 in an entry that isn't present: the program has this memory, but
/// never touched it. The first touch gives it a zeroed page (fill_zero). Programs ask
/// for much more than they use: Chromium's processes for hundreds of MB each.
const ZERO: u64 = 1 << 8;
/// Pages promised that way, of all programs together: never more than there is.
static PROMISED: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
/// Memory that promises leave alone, for the system itself.
const KEEP_FREE: u64 = 64 << 20;

/// Like map_user (writable), but each page only takes memory once it is touched.
pub fn reserve_user(pml4: u64, virt: u64, size: u64, executable: bool) -> Result<(), &'static str> {
    if virt % PAGE_SIZE != 0 {
        return Err("address outside the app range");
    }
    use core::sync::atomic::Ordering::Relaxed;
    if PROMISED.load(Relaxed) * PAGE_SIZE + size + KEEP_FREE > free_bytes() {
        return Err("out of memory");
    }
    let mut at = virt;
    let end = virt.saturating_add(size);
    while at < end {
        let n = (end - at).min(2 << 20);
        x86_64::instructions::interrupts::without_interrupts(|| {
            let _g = TABLES.lock();
            map_user_locked(pml4, at, n, true, executable, false)
        })?;
        at += n;
    }
    Ok(())
}

/// The first touch of page `virt`: if it was promised (ZERO), give it its memory. True:
/// the page is there now, try again.
pub fn fill_zero(pml4: u64, virt: u64) -> bool {
    x86_64::instructions::interrupts::without_interrupts(|| {
        let _g = TABLES.lock();
        let Some(e) = leaf(pml4, virt) else { return false };
        // SAFETY: a leaf entry of this address space's own tables.
        let v = unsafe { e.read_volatile() };
        if v & 1 != 0 {
            return v & 4 != 0; // another thread was first
        }
        if v & ZERO == 0 {
            return false;
        }
        let Some(frame) = zeroed_frame() else { return false };
        unsafe { e.write_volatile(frame | (v & !ZERO) | 1) };
        PROMISED.fetch_sub(1, core::sync::atomic::Ordering::Relaxed);
        true
    })
}

/// Page-table bit 10 (free for the OS): the page belongs to a shared section (a
/// Windows file mapping), not to this address space: unmapping and ending the
/// program leave it alone, swap never moves it. The section frees it.
pub const SHARED: u64 = 1 << 10;

/// Page-table bit 11, together with SHARED: a page of a DLL that several programs have
/// loaded (nt::image). Never writable: when a program asks for that (protect_user) it
/// first gets a copy of its own.
pub const IMAGE: u64 = 1 << 11;

/// Map the given physical pages (a shared section's) at `virt`, marked SHARED.
pub fn map_user_frames(pml4: u64, virt: u64, pages: &[u64], writable: bool, executable: bool) -> Result<(), &'static str> {
    map_frames(pml4, virt, pages, writable, executable, 0)
}

/// As map_user_frames, writable, and write-combining if `wc` (PAT entry 1, see
/// PAT_VALUE): a GPU buffer's pages (gpu::vm::Bo), which the buffer frees.
pub fn map_user_frames_cached(pml4: u64, virt: u64, pages: &[u64], wc: bool) -> Result<(), &'static str> {
    map_frames(pml4, virt, pages, true, false, if wc { F::WRITE_THROUGH.bits() } else { 0 })
}

/// As map_user_frames, writable: a device's registers (never cached, as map_mmio's), for a
/// driver that is a program (user::camprog).
pub fn map_user_device(pml4: u64, virt: u64, pages: &[u64]) -> Result<(), &'static str> {
    map_frames(pml4, virt, pages, true, false, (F::NO_CACHE | F::WRITE_THROUGH).bits())
}

/// Mark `n` pages at `virt` as a shared DLL image's: they come in at their first touch
/// (nt::image). Read-only and not executable; the caller then sets each part's rights
/// with protect_user. Pages the program has there already are left alone.
pub fn map_image(pml4: u64, virt: u64, n: usize) -> Result<(), &'static str> {
    for at in (0..n).step_by(256) {
        map_frames(pml4, virt + at as u64 * PAGE_SIZE, &[0; 256][..(n - at).min(256)], false, false, IMAGE)?;
    }
    Ok(())
}

/// The first touch of page `virt` of a shared image, which is in `frame`: map it, or if
/// the program may write there, a copy of its own. False: no memory for that.
pub fn map_image_page(pml4: u64, virt: u64, frame: u64) -> bool {
    x86_64::instructions::interrupts::without_interrupts(|| {
        let _g = TABLES.lock();
        let Some(e) = leaf(pml4, virt) else { return false };
        // SAFETY: a leaf entry of this address space's own tables.
        let v = unsafe { e.read_volatile() };
        if v & 1 != 0 {
            return true; // another thread was first
        }
        if v & IMAGE == 0 {
            return false;
        }
        if v & 2 != 0 {
            return own_copy(pml4, e, v, frame);
        }
        unsafe { e.write_volatile(frame | v | 1) };
        true
    })
}

/// Map page `virt` of a shared image too if the program hasn't touched it yet and can
/// only read it.
pub fn map_image_neighbour(pml4: u64, virt: u64, frame: u64) {
    x86_64::instructions::interrupts::without_interrupts(|| {
        let _g = TABLES.lock();
        let Some(e) = leaf(pml4, virt) else { return };
        // SAFETY: as above.
        unsafe {
            let v = e.read_volatile();
            if v & (IMAGE | 3) == IMAGE {
                e.write_volatile(frame | v | 1);
            }
        }
    });
}

fn map_frames(pml4: u64, virt: u64, pages: &[u64], writable: bool, executable: bool, mark: u64) -> Result<(), &'static str> {
    let size = pages.len() as u64 * PAGE_SIZE;
    let normal = virt >= USER_START && virt.checked_add(size).is_some_and(|end| end <= USER_END);
    if virt % PAGE_SIZE != 0 || !normal {
        return Err("address outside the app range");
    }
    let table_flags = F::PRESENT | F::WRITABLE | F::USER_ACCESSIBLE;
    let mut leaf = F::PRESENT | F::USER_ACCESSIBLE | F::BIT_10 | F::from_bits_truncate(mark);
    if writable {
        leaf |= F::WRITABLE;
    }
    if !executable {
        leaf |= F::NO_EXECUTE;
    }
    for chunk in pages.chunks(256).enumerate() {
        x86_64::instructions::interrupts::without_interrupts(|| {
            let _g = TABLES.lock();
            for (i, &frame) in chunk.1.iter().enumerate() {
                let page = virt + ((chunk.0 * 256 + i) as u64) * PAGE_SIZE;
                let mut table = pml4;
                for shift in [39u64, 30, 21] {
                    let t = unsafe { &mut *(table as *mut PageTable) };
                    let e = &mut t[(page >> shift) as usize & 511];
                    if e.is_unused() {
                        let f = zeroed_frame().ok_or("out of memory")?;
                        e.set_addr(PhysAddr::new(f), table_flags);
                        if shift == 39 {
                            mirror(pml4, page);
                        }
                    }
                    table = e.addr().as_u64();
                }
                let t = unsafe { &mut *(table as *mut PageTable) };
                let e = &mut t[(page >> 12) as usize & 511];
                if e.is_unused() && frame == 0 {
                    // SAFETY: as above; not present, so the processor doesn't look at it.
                    unsafe { (e as *mut _ as *mut u64).write_volatile((leaf & !F::PRESENT).bits()) };
                } else if e.is_unused() {
                    e.set_addr(PhysAddr::new(frame), leaf);
                }
            }
            Ok::<(), &'static str>(())
        })?;
    }
    Ok(())
}

/// A free, zeroed page for a shared section.
pub fn shared_frame() -> Option<u64> {
    zeroed_frame()
}

/// Held while app page tables gain or lose entries (map_user, unmap_user).
static TABLES: spin::Mutex<()> = spin::Mutex::new(());

/// `now` false: promise the pages (ZERO) instead of giving them memory.
fn map_user_locked(pml4: u64, virt: u64, size: u64, writable: bool, executable: bool, now: bool) -> Result<(), &'static str> {
    let normal = virt >= USER_START && virt.checked_add(size).is_some_and(|end| end <= USER_END);
    if virt % PAGE_SIZE != 0 || !(normal || (virt..virt.saturating_add(size)).step_by(PAGE_SIZE as usize).all(|p| user_va(pml4, p))) {
        return Err("address outside the app range");
    }
    let table_flags = F::PRESENT | F::WRITABLE | F::USER_ACCESSIBLE;
    let mut leaf = F::PRESENT | F::USER_ACCESSIBLE;
    // The sandbox's memory limit: count the new pages first.
    {
        let mut new = 0;
        each_table(pml4, virt, virt + size, |_, n, e| {
            // SAFETY: `n` entries of one of this address space's page tables.
            new += e.map_or(n as u64, |e| (0..n).filter(|&i| unsafe { *e.add(i) } == 0).count() as u64);
        });
        let mut q = USER_PAGES.lock();
        let used = q.entry(pml4).or_insert(0);
        if (*used + new) * PAGE_SIZE > APP_MEMORY_LIMIT {
            return Err("over the program memory limit");
        }
        *used += new;
    }
    if writable {
        leaf |= F::WRITABLE;
    }
    if !executable {
        leaf |= F::NO_EXECUTE;
    }
    let end = virt + size;
    let mut page = virt;
    while page < end {
        let stop = ((page | (TABLE_SPAN - 1)) + 1).min(end);
        let mut table = pml4;
        for shift in [39u64, 30, 21] {
            let t = unsafe { &mut *(table as *mut PageTable) };
            let e = &mut t[(page >> shift) as usize & 511];
            if e.is_unused() {
                let f = zeroed_frame().ok_or("out of memory")?;
                e.set_addr(PhysAddr::new(f), table_flags);
                if shift == 39 {
                    mirror(pml4, page);
                }
            }
            table = e.addr().as_u64();
        }
        let t = unsafe { &mut *(table as *mut PageTable) };
        while page < stop {
            let e = &mut t[(page >> 12) as usize & 511];
            if e.is_unused() && now {
                let f = zeroed_frame().ok_or("out of memory")?;
                e.set_addr(PhysAddr::new(f), leaf);
            } else if e.is_unused() {
                // SAFETY: as above; an entry that isn't present holds nothing for the processor.
                unsafe { (e as *mut _ as *mut u64).write_volatile((leaf & !F::PRESENT).bits() | ZERO) };
                PROMISED.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
            }
            page += PAGE_SIZE;
        }
    }
    Ok(())
}

/// Is every page of `virt .. virt + len` mapped for the app (and writable, if asked)?
/// System calls check this before touching memory an app hands them.
pub fn user_range_ok(pml4: u64, virt: u64, len: u64, write: bool) -> bool {
    let Some(end) = virt.checked_add(len) else { return false };
    if (virt < USER_START || end > USER_END) && !(user_va(pml4, virt) && (end == virt || user_va(pml4, end - 1))) {
        return false;
    }
    if len == 0 {
        return true;
    }
    let mut page = virt & !(PAGE_SIZE - 1);
    'pages: while page < end {
        let mut table = pml4;
        for shift in [39u64, 30, 21, 12] {
            let t = unsafe { &*(table as *const PageTable) };
            let e = &t[(page >> shift) as usize & 511];
            if shift == 12 && !e.is_unused() && !e.flags().contains(F::PRESENT) {
                if fill_zero(pml4, page) {
                    continue 'pages; // its first touch
                }
                // Moved out to the swap file: bring it back, then look again.
                if !crate::swap::swap_in(pml4, page) {
                    return false;
                }
                continue 'pages;
            }
            if e.is_unused() || !e.flags().contains(F::PRESENT | F::USER_ACCESSIBLE) || (write && !e.flags().contains(F::WRITABLE)) {
                return false;
            }
            table = e.addr().as_u64();
        }
        page += PAGE_SIZE;
    }
    true
}

/// Free an app's address space: every frame and page table in its user half, then the
/// PML4. The caller must have switched away from it (CR3) on every CPU.
/// The most memory one program may have (its sandbox limit): 3 GiB of the Surface's 8.
pub const APP_MEMORY_LIMIT: u64 = 3 << 30;
/// Pages mapped for each program address space (by PML4), for the limit.
static USER_PAGES: spin::Mutex<alloc::collections::BTreeMap<u64, u64>> = spin::Mutex::new(alloc::collections::BTreeMap::new());

pub fn free_address_space(pml4: u64) {
    x86_64::instructions::interrupts::without_interrupts(|| USER_PAGES.lock().remove(&pml4));
    free_wow_space(pml4);
    free_shadow(pml4);
    if let Some(tables) = x86_64::instructions::interrupts::without_interrupts(|| PRIVATE_LOW.lock().remove(&pml4)) {
        for t in tables {
            frames::FRAMES.lock().free(t);
        }
    }
    fn free_level(table: u64, level: u32) {
        let t = unsafe { &*(table as *const PageTable) };
        for e in t.iter() {
            if e.is_unused() {
                continue;
            }
            if level > 1 {
                free_level(e.addr().as_u64(), level - 1);
            } else if e.flags().contains(F::BIT_10) {
                // a shared section's page: the section frees it
            } else if e.flags().contains(F::PRESENT) && pinned_let_go(e.addr().as_u64()) {
                // the GPU still uses it (userptr): freed by `unpin` when it is done
            } else if e.flags().contains(F::PRESENT) {
                frames::FRAMES.lock().free(e.addr().as_u64());
            } else if e.flags().bits() & ZERO != 0 {
                PROMISED.fetch_sub(1, core::sync::atomic::Ordering::Relaxed);
            } else {
                crate::swap::forget(e.addr().as_u64() >> 12);
            }
        }
        frames::FRAMES.lock().free(table);
    }
    let t = unsafe { &*(pml4 as *const PageTable) };
    for i in KERNEL_LOW_ENTRIES..256 {
        if !t[i].is_unused() {
            free_level(t[i].addr().as_u64(), 3);
        }
    }
    frames::FRAMES.lock().free(pml4);
}

/// Bytes of memory an app address space uses: its pages plus the tables that map
/// them (the kernel's shared part, DLL pages shared with other programs and pages it
/// never touched are not counted).
pub fn user_bytes(pml4: u64) -> u64 {
    fn count(table: u64, level: u32) -> u64 {
        let t = unsafe { &*(table as *const PageTable) };
        let mut n = 1; // the table itself
        for e in t.iter() {
            let b = e.flags().bits();
            if e.is_unused() || (level == 1 && (b & IMAGE != 0 || (b & 1 == 0 && b & ZERO != 0))) {
                continue;
            }
            n += if level > 1 { count(e.addr().as_u64(), level - 1) } else { 1 };
        }
        n
    }
    let t = unsafe { &*(pml4 as *const PageTable) };
    let mut pages = 1;
    for i in KERNEL_LOW_ENTRIES..256 {
        if !t[i].is_unused() {
            pages += count(t[i].addr().as_u64(), 3);
        }
    }
    pages * PAGE_SIZE
}

/// How many pages of `virt .. virt + size` are in memory for this program alone.
pub fn own_pages(pml4: u64, virt: u64, size: u64) -> u64 {
    let mut own = 0;
    x86_64::instructions::interrupts::without_interrupts(|| {
        let _g = TABLES.lock();
        each_table(pml4, virt, virt + size, |_, n, e| {
            // SAFETY: `n` entries of one of this address space's page tables.
            own += e.map_or(0, |e| (0..n).filter(|&i| unsafe { *e.add(i) } & (1 | SHARED) == 1).count() as u64);
        });
    });
    own
}

/// Change the access rights of mapped app pages in the address space that is loaded
/// right now (the loader uses it after copying code in: code becomes read-only).
/// False: a page shared with other programs should have become writable, but there was
/// no memory for a copy of it (it stays read-only).
pub fn protect_user(pml4: u64, virt: u64, size: u64, writable: bool, executable: bool) -> bool {
    let mut all = true;
    let mut copied = false;
    let start = virt & !(PAGE_SIZE - 1);
    let end = (virt + size).next_multiple_of(PAGE_SIZE);
    let mut next = start;
    while next < end {
        let page = next;
        next += PAGE_SIZE;
        if !user_va(pml4, page) {
            continue;
        }
        let mut table = pml4;
        let mut ok = true;
        for shift in [39u64, 30, 21] {
            let t = unsafe { &*(table as *const PageTable) };
            let e = &t[(page >> shift) as usize & 511];
            if e.is_unused() {
                next = (page | ((1 << shift) - 1)) + 1; // nothing is mapped until there
                ok = false;
                break;
            }
            table = e.addr().as_u64();
        }
        if !ok {
            continue;
        }
        let t = unsafe { &mut *(table as *mut PageTable) };
        let e = &mut t[(page >> 12) as usize & 511];
        if e.is_unused() {
            continue;
        }
        if !e.flags().contains(F::PRESENT) && protect_promised(pml4, page, writable, executable) {
            continue;
        }
        if !e.flags().contains(F::PRESENT) && !crate::swap::swap_in(pml4, page) {
            continue;
        }
        let mut writable = writable;
        if writable && e.flags().contains(F::BIT_11) {
            if own_image_page(pml4, page) {
                copied = true;
            } else {
                writable = false;
                all = false;
            }
        }
        let mut flags = F::PRESENT | F::USER_ACCESSIBLE;
        if writable {
            flags |= F::WRITABLE;
        }
        if !executable {
            flags |= F::NO_EXECUTE;
        }
        flags |= e.flags() & (F::BIT_10 | F::BIT_11 | F::WRITE_THROUGH | F::NO_CACHE); // (and its cache type)
        let addr = e.addr();
        e.set_addr(addr, flags);
        x86_64::instructions::tlb::flush(VirtAddr::new(page));
    }
    if copied {
        // The program's threads on other processors must see the copy, not the old page.
        crate::smp::shootdown(pml4);
    }
    all
}

/// Change the rights a page never touched so far (ZERO, IMAGE) will have. False: it
/// isn't one.
fn protect_promised(pml4: u64, page: u64, writable: bool, executable: bool) -> bool {
    x86_64::instructions::interrupts::without_interrupts(|| {
        let _g = TABLES.lock();
        let Some(e) = leaf(pml4, page) else { return false };
        // SAFETY: a leaf entry of this address space's own tables.
        let v = unsafe { e.read_volatile() };
        if v & 1 != 0 || v & (ZERO | IMAGE) == 0 {
            return false;
        }
        let rights = F::USER_ACCESSIBLE | if writable { F::WRITABLE } else { F::empty() } | if executable { F::empty() } else { F::NO_EXECUTE };
        unsafe { e.write_volatile(rights.bits() | v & (ZERO | IMAGE | SHARED)) };
        true
    })
}

/// Give the program its own copy of a shared DLL page (IMAGE), still read-only. False:
/// no memory for it, or over the program's limit.
fn own_image_page(pml4: u64, page: u64) -> bool {
    x86_64::instructions::interrupts::without_interrupts(|| {
        let _g = TABLES.lock();
        let Some(e) = leaf(pml4, page) else { return false };
        // SAFETY: a leaf entry of this address space's own tables.
        let v = unsafe { e.read_volatile() };
        if v & IMAGE == 0 {
            return v & 1 != 0; // another thread was first
        }
        if !own_copy(pml4, e, v, v & ADDR) {
            return false;
        }
        x86_64::instructions::tlb::flush(VirtAddr::new(page));
        true
    })
}

const ADDR: u64 = 0x000F_FFFF_FFFF_F000;

/// Point leaf entry `e` (now `v`) at a copy of shared page `from`, the program's own.
/// False: no memory for it, or over the program's limit. Under TABLES.
fn own_copy(pml4: u64, e: *mut u64, v: u64, from: u64) -> bool {
    {
        let mut q = USER_PAGES.lock();
        let used = q.entry(pml4).or_insert(0);
        if (*used + 1) * PAGE_SIZE > APP_MEMORY_LIMIT {
            return false;
        }
        *used += 1;
    }
    let Some(frame) = zeroed_frame() else {
        if let Some(used) = USER_PAGES.lock().get_mut(&pml4) {
            *used -= 1;
        }
        return false;
    };
    // SAFETY: a whole page each, identity mapped; the new one is nobody else's yet; `e`
    // is a leaf entry of this address space's own tables.
    unsafe {
        core::ptr::copy_nonoverlapping(from as *const u8, frame as *mut u8, PAGE_SIZE as usize);
        e.write_volatile(frame | (v & !ADDR & !(SHARED | IMAGE)) | 1);
    }
    true
}

/// Unmap the app pages of `virt .. virt + size` in `pml4` and free their memory
/// (Windows' decommit / release). Pages not mapped are skipped.
pub fn unmap_user(pml4: u64, virt: u64, size: u64) {
    let (frames, pinned) = x86_64::instructions::interrupts::without_interrupts(|| {
        let _g = TABLES.lock();
        unmap_user_locked(pml4, virt, size)
    });
    if pinned && frames.is_empty() {
        // Pages the GPU keeps (freed later by `unpin`): still, no processor may reach them
        // through this address space any more.
        crate::smp::shootdown(pml4);
    }
    free_after_shootdown(pml4, frames);
}

/// Free frames just taken out of address space `pml4`, once no other CPU can still
/// reach them through its TLB (smp::shootdown). If one didn't answer, they are kept
/// (lost) rather than reused while possibly still written.
fn free_after_shootdown(pml4: u64, frames: alloc::vec::Vec<u64>) {
    if frames.is_empty() {
        return;
    }
    if !crate::smp::shootdown(pml4) {
        static WARNED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
        if !WARNED.swap(true, core::sync::atomic::Ordering::Relaxed) {
            crate::println!("  [memory] a processor didn't confirm a TLB flush: {} pages kept unused", frames.len());
        }
        return;
    }
    x86_64::instructions::interrupts::without_interrupts(|| {
        let mut f = frames::FRAMES.lock();
        for fr in frames {
            f.free(fr);
        }
    });
}

/// What one page table maps.
const TABLE_SPAN: u64 = 2 << 20;

/// Call `f` for each part of `start .. end` that one page table maps: its first page, how
/// many pages, and their entries (None: no such table, so nothing is mapped there; such
/// parts can be up to 512 GiB). Programs reserve far more than they map: Chromium's
/// script engine takes 1 TiB, and going through that page by page took a second.
fn each_table(pml4: u64, start: u64, end: u64, mut f: impl FnMut(u64, usize, Option<*mut u64>)) {
    let mut page = start;
    while page < end {
        let mut table = pml4;
        let mut span = TABLE_SPAN;
        let mut there = true;
        for shift in [39u64, 30, 21] {
            // SAFETY: a table of this address space, identity mapped.
            let e = unsafe { &(&*(table as *const PageTable))[(page >> shift) as usize & 511] };
            if e.is_unused() || e.flags().contains(F::HUGE_PAGE) {
                span = 1 << shift;
                there = false;
                break;
            }
            table = e.addr().as_u64();
        }
        let stop = ((page | (span - 1)) + 1).min(end);
        let n = ((stop - page) / PAGE_SIZE) as usize;
        // SAFETY: inside that table.
        f(page, n, there.then(|| unsafe { (table as *mut u64).add((page >> 12) as usize & 511) }));
        page = stop;
    }
}

/// Clears the entries; returns the frames to free once other CPUs have flushed, and
/// whether some pages were left to the GPU (pinned, see `pin_user_page`).
fn unmap_user_locked(pml4: u64, virt: u64, size: u64) -> (alloc::vec::Vec<u64>, bool) {
    let start = virt & !(PAGE_SIZE - 1);
    let end = (virt + size).next_multiple_of(PAGE_SIZE);
    let mut freed = 0;
    let mut pinned = false;
    let mut out = alloc::vec::Vec::new();
    each_table(pml4, start, end, |first, n, table| {
        let Some(table) = table else { return };
        for i in 0..n {
            let page = first + i as u64 * PAGE_SIZE;
            // SAFETY: a leaf entry of this address space's own tables.
            let e = unsafe { table.add(i) };
            let v = unsafe { *e };
            if v == 0 || !user_va(pml4, page) {
                continue;
            }
            unsafe { *e = 0 };
            if v & 1 != 0 {
                x86_64::instructions::tlb::flush(VirtAddr::new(page));
            }
            if v & SHARED != 0 {
                continue; // the section's page
            }
            if v & 1 != 0 && pinned_let_go(v & 0x000F_FFFF_FFFF_F000) {
                pinned = true; // the GPU still uses it: `unpin` frees it
            } else if v & 1 != 0 {
                out.push(v & 0x000F_FFFF_FFFF_F000);
            } else if v & ZERO != 0 {
                PROMISED.fetch_sub(1, core::sync::atomic::Ordering::Relaxed);
            } else {
                crate::swap::forget((v & 0x000F_FFFF_FFFF_F000) >> 12);
            }
            freed += 1;
        }
    });
    let mut q = USER_PAGES.lock();
    if let Some(used) = q.get_mut(&pml4) {
        *used = used.saturating_sub(freed);
    }
    (out, pinned)
}

/// Program pages a device uses straight from the program's memory (the GPU's userptr
/// buffers): frame -> (pins, whether the program has let go of it meanwhile). A pinned
/// page stays where it is: swap doesn't move it, and when the program unmaps it or
/// ends, it isn't freed but left to `unpin`. Lock order: swap's IO, TABLES, PINS, FRAMES.
static PINS: spin::Mutex<alloc::collections::BTreeMap<u64, (u32, bool)>> = spin::Mutex::new(alloc::collections::BTreeMap::new());
/// How many frames are in PINS (so the free paths skip the lock when none are).
static PINNED: AtomicU64 = AtomicU64::new(0);

/// Give app page `virt` of `pml4` the entry `new` if it still has `old` (swap.rs). False:
/// the program changed it meanwhile.
pub fn exchange(pml4: u64, virt: u64, old: u64, new: u64) -> bool {
    x86_64::instructions::interrupts::without_interrupts(|| {
        let _g = TABLES.lock();
        let Some(e) = leaf(pml4, virt) else { return false };
        // SAFETY: a leaf entry of this address space's own tables.
        let same = unsafe { e.read_volatile() } == old;
        if same {
            unsafe { e.write_volatile(new) };
        }
        same
    })
}

/// Pin app page `virt` of `pml4` (brought in first if it was never touched or is in the
/// swap file) and return its frame. Only the program's own writable memory: not shared
/// sections or DLL pages (their owner frees them, and doesn't know about pins).
pub fn pin_user_page(pml4: u64, virt: u64) -> Option<u64> {
    let page = virt & !(PAGE_SIZE - 1);
    for _ in 0..4 {
        if !user_range_ok(pml4, page, PAGE_SIZE, true) {
            return None;
        }
        // Under swap's lock, so the page can't be on its way out right now.
        let got = crate::swap::hold(|| {
            x86_64::instructions::interrupts::without_interrupts(|| {
                let _g = TABLES.lock();
                let e = leaf(pml4, page)?;
                // SAFETY: a leaf entry of this address space's own tables.
                let v = unsafe { e.read_volatile() };
                if v & 1 == 0 {
                    return Some(None); // moved out again meanwhile: once more
                }
                if v & (SHARED | IMAGE) != 0 || v & 0b110 != 0b110 {
                    return None;
                }
                let frame = v & ADDR;
                let mut p = PINS.lock();
                let n = p.entry(frame).or_insert_with(|| {
                    PINNED.fetch_add(1, Ordering::Relaxed);
                    (0, false)
                });
                n.0 += 1;
                Some(Some(frame))
            })
        });
        match got {
            Some(Some(frame)) => return Some(frame),
            Some(None) => continue,
            None => return None,
        }
    }
    None
}

/// Undo one `pin_user_page`. If the program let go of the page meanwhile and this was
/// the last pin, the page is freed now.
pub fn unpin(frame: u64) {
    let free = x86_64::instructions::interrupts::without_interrupts(|| {
        let mut p = PINS.lock();
        let Some(n) = p.get_mut(&frame) else { return false };
        n.0 -= 1;
        if n.0 > 0 {
            return false;
        }
        let gone = n.1;
        p.remove(&frame);
        PINNED.fetch_sub(1, Ordering::Relaxed);
        gone
    });
    if free {
        x86_64::instructions::interrupts::without_interrupts(|| frames::FRAMES.lock().free(frame));
    }
}

/// Is `frame` pinned (swap leaves it alone)?
pub fn is_pinned(frame: u64) -> bool {
    PINNED.load(Ordering::Relaxed) != 0 && x86_64::instructions::interrupts::without_interrupts(|| PINS.lock().contains_key(&frame))
}

/// The program lets go of `frame`: true if it is pinned, which then frees it later
/// (the caller must not).
fn pinned_let_go(frame: u64) -> bool {
    if PINNED.load(Ordering::Relaxed) == 0 {
        return false;
    }
    x86_64::instructions::interrupts::without_interrupts(|| match PINS.lock().get_mut(&frame) {
        Some(n) => {
            n.1 = true;
            true
        }
        None => false,
    })
}

/// Give pages from shared_frame back.
pub fn free_pages(pages: &[u64]) {
    for chunk in pages.chunks(1024) {
        x86_64::instructions::interrupts::without_interrupts(|| {
            let mut f = frames::FRAMES.lock();
            for &p in chunk {
                f.free(p);
            }
        });
    }
}

/// Physical address behind app address `virt` in address space `pml4`, if mapped.
/// (Physical memory is identity-mapped, so the kernel can then read it from any
/// address space: the desktop shows app windows this way.)
pub fn user_phys(pml4: u64, virt: u64) -> Option<u64> {
    if !user_va(pml4, virt) {
        return None;
    }
    let mut table = pml4;
    for shift in [39u64, 30, 21, 12] {
        let t = unsafe { &*(table as *const PageTable) };
        let e = &t[(virt >> shift) as usize & 511];
        if shift == 12 && !e.is_unused() && !e.flags().contains(F::PRESENT) {
            // Its first touch.
            let there = fill_zero(pml4, virt) || (e.flags().contains(F::BIT_11) && crate::nt::image::page_in(pml4, virt & !(PAGE_SIZE - 1)));
            return if there { user_phys(pml4, virt) } else { None };
        }
        if e.is_unused() || !e.flags().contains(F::PRESENT) {
            return None;
        }
        table = e.addr().as_u64();
    }
    Some(table + (virt & (PAGE_SIZE - 1)))
}

/// The page-table entry for app page `virt`, if its tables exist (for the swap code).
pub fn leaf(pml4: u64, virt: u64) -> Option<*mut u64> {
    if !user_va(pml4, virt) {
        return None;
    }
    let mut table = pml4;
    for shift in [39u64, 30, 21] {
        let t = unsafe { &*(table as *const PageTable) };
        let e = &t[(virt >> shift) as usize & 511];
        if e.is_unused() {
            return None;
        }
        table = e.addr().as_u64();
    }
    Some(unsafe { (table as *mut u64).add((virt >> 12) as usize & 511) })
}

/// Every app page of `pml4` with its entry, present or swapped (for the swap code).
pub fn user_leaves(pml4: u64) -> alloc::vec::Vec<(u64, *mut u64)> {
    let mut out = alloc::vec::Vec::new();
    fn walk(table: u64, level: u32, base: u64, out: &mut alloc::vec::Vec<(u64, *mut u64)>) {
        for i in 0..512u64 {
            let p = unsafe { (table as *mut u64).add(i as usize) };
            let raw = unsafe { *p };
            if raw == 0 {
                continue;
            }
            let va = base | i << (12 + 9 * (level - 1));
            if level == 1 {
                out.push((va, p));
            } else {
                walk(raw & 0x000F_FFFF_FFFF_F000, level - 1, va, out);
            }
        }
    }
    let t = pml4 as *const u64;
    for i in KERNEL_LOW_ENTRIES..256 {
        let raw = unsafe { *t.add(i) };
        if raw != 0 {
            walk(raw & 0x000F_FFFF_FFFF_F000, 3, (i as u64) << 39, &mut out);
        }
    }
    out
}

/// Frames free right now, in bytes (for the swap code).
pub fn free_bytes() -> u64 {
    let f = frames::FRAMES.lock();
    f.managed.saturating_sub(f.allocated)
}
