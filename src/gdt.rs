//! Our own Global Descriptor Table and Task State Segment.
//!
//! UEFI leaves its own GDT loaded, but that memory is "boot services data" and can be
//! reused once we start allocating, so we install ours. The TSS gives the double-fault
//! handler a separate, known-good stack, so a stack overflow shows a crash screen
//! instead of silently resetting the machine (a triple fault). It also holds `rsp0`, the
//! kernel stack the CPU switches to when an app running in user mode (ring 3) is
//! interrupted or makes a system call; the scheduler updates it for every app thread.
//!
//! Layout (same on every CPU): 0x08 kernel code, 0x10 kernel data, 0x18 user data,
//! 0x20 user code, 0x28 TSS. User data right below user code is the order `sysret`
//! expects, should we switch from `int 0x80` to `syscall` later.

use crate::gates::Gate;
use core::sync::atomic::{AtomicPtr, Ordering};
use x86_64::VirtAddr;
use x86_64::instructions::segmentation::{CS, DS, ES, FS, GS, SS, Segment};
use x86_64::instructions::tables::{lgdt, load_tss};
use x86_64::structures::DescriptorTablePointer;
use x86_64::structures::gdt::{Descriptor, GlobalDescriptorTable, SegmentSelector};
use x86_64::structures::tss::TaskStateSegment;

pub const DOUBLE_FAULT_IST_INDEX: u16 = 0;
/// Non-maskable interrupts (freeze.rs) can come at any point: a stack of their own.
pub const NMI_IST_INDEX: u16 = 1;
const IST_STACK_SIZE: usize = 5 * 4096;

#[repr(C, align(16))]
struct Stack([u8; IST_STACK_SIZE]);

static mut DOUBLE_FAULT_STACK: Stack = Stack([0; IST_STACK_SIZE]);
static mut NMI_STACK: Stack = Stack([0; IST_STACK_SIZE]);

/// Selectors for code running in user mode (requested privilege level 3).
pub const USER_DATA: u16 = 0x18 | 3;
pub const USER_CODE: u16 = 0x20 | 3;
/// 32-bit code for 32-bit Windows programs (WoW64), after the TSS (0x28, two slots).
pub const USER_CODE32: u16 = 0x38 | 3;
/// FS for 32-bit code: a data segment whose base is the running thread's 32-bit TEB
/// (rewritten on every switch to a 32-bit program's thread; see `set_fs32_base`).
pub const USER_FS32: u16 = 0x40 | 3;
const CODE32: u64 = 0x00CF_FA00_0000_FFFF;

/// A flat 32-bit ring-3 data segment starting at `base`.
const fn data32(base: u32) -> u64 {
    let b = base as u64;
    0xFFFF | ((b & 0xFF_FFFF) << 16) | (0xF2 << 40) | (0xF << 48) | (0xC << 52) | ((b >> 24) << 56)
}

/// Point this CPU's 32-bit FS segment at `base` and load FS with it (or load a null
/// FS when `base` is None). Called by the scheduler with interrupts off.
pub fn set_fs32_base(base: Option<u32>) {
    let gdt = x86_64::instructions::tables::sgdt();
    // SAFETY: every CPU's GDT has the FS32 slot (index 8); this CPU's GDT is only
    // changed by this CPU, with interrupts off. FS isn't used by the kernel.
    unsafe {
        match base {
            Some(b) => {
                let slot = (gdt.base.as_u64() + 0x40) as *mut u64;
                slot.write_volatile(data32(b));
                core::arch::asm!("mov fs, {0:x}", in(reg) USER_FS32, options(nostack, preserves_flags));
            }
            None => core::arch::asm!("mov fs, {0:x}", in(reg) 0u16, options(nostack, preserves_flags)),
        }
    }
}

/// Each CPU's GDT and TSS are in its gate page (gates.rs). The boot CPU's is static,
/// because the heap doesn't exist yet when it's loaded. Written through raw pointers
/// only (`rsp0` changes while the CPU uses it).
static mut BOOT_GATE: Gate = Gate::new();

/// Each CPU's TSS, so the scheduler can set `rsp0` on the CPU it runs on.
static TSS_OF_CPU: [AtomicPtr<TaskStateSegment>; crate::smp::MAX_CPUS] =
    [const { AtomicPtr::new(core::ptr::null_mut()) }; crate::smp::MAX_CPUS];

/// Set the stack this CPU switches to when user-mode code is interrupted.
pub fn set_kernel_stack(cpu: usize, top: u64) {
    let tss = TSS_OF_CPU[cpu].load(Ordering::Relaxed);
    if !tss.is_null() {
        // SAFETY: the CPU only reads rsp0 when entering the kernel from ring 3, which
        // can't happen on this CPU while we're running kernel code on it.
        unsafe { (&raw mut (*tss).privilege_stack_table[0]).write_volatile(VirtAddr::new(top)) };
    }
}

/// Fill CPU `cpu`'s gate page and use the GDT and TSS in it. `fault_stack`: the top of
/// its double-fault stack, `nmi_stack`: that of its non-maskable interrupt.
///
/// # Safety
/// `gate` stays that CPU's for good, and this runs on that CPU, once.
unsafe fn load(cpu: usize, gate: *mut Gate, fault_stack: VirtAddr, nmi_stack: VirtAddr) {
    // SAFETY: nothing else uses the page yet; the selectors are those of the GDT loaded.
    unsafe {
        let tss = &raw mut (*gate).tss;
        // Stacks grow down, so the IST entry points at the end.
        (*tss).interrupt_stack_table[DOUBLE_FAULT_IST_INDEX as usize] = fault_stack;
        (*tss).interrupt_stack_table[NMI_IST_INDEX as usize] = nmi_stack;
        TSS_OF_CPU[cpu].store(tss, Ordering::SeqCst);
        let mut gdt = GlobalDescriptorTable::<10>::empty();
        let code = gdt.append(Descriptor::kernel_code_segment());
        let data = gdt.append(Descriptor::kernel_data_segment());
        gdt.append(Descriptor::user_data_segment());
        gdt.append(Descriptor::user_code_segment());
        let tss_sel = gdt.append(Descriptor::tss_segment(&*tss));
        gdt.append(Descriptor::UserSegment(CODE32));
        gdt.append(Descriptor::UserSegment(data32(0)));
        let table = &raw mut (*gate).gdt;
        for (i, e) in gdt.entries().iter().enumerate() {
            (*table)[i] = e.raw();
        }
        lgdt(&DescriptorTablePointer { limit: 79, base: VirtAddr::new(table as u64) });
        crate::gates::set(cpu, gate);
        CS::set_reg(code);
        SS::set_reg(data);
        // DS/ES hold the user data selector on every CPU (64-bit code ignores them). A
        // kernel selector there would be nulled by iretq to ring 3, and 32-bit programs
        // (WoW64) then fault (#GP) on their first memory access on that CPU.
        DS::set_reg(SegmentSelector(USER_DATA));
        ES::set_reg(SegmentSelector(USER_DATA));
        // Null FS/GS: returning to an app (iretq) then leaves them alone, so the GS base
        // we set for Windows apps (their thread block) survives.
        FS::set_reg(SegmentSelector(0));
        GS::set_reg(SegmentSelector(0));
        load_tss(tss_sel);
    }
}

pub fn init() {
    let stack = VirtAddr::from_ptr(&raw const DOUBLE_FAULT_STACK) + IST_STACK_SIZE as u64;
    let nmi = VirtAddr::from_ptr(&raw const NMI_STACK) + IST_STACK_SIZE as u64;
    // SAFETY: the boot CPU, once, at start.
    unsafe { load(0, &raw mut BOOT_GATE, stack, nmi) };
}

/// Every CPU needs its own TSS (and so its own GDT entry for it) with its own
/// double-fault stack. Called on each extra CPU as it starts.
pub fn init_ap(cpu: usize) {
    let stack = crate::memory::paging::alloc_stack(IST_STACK_SIZE as u64);
    let nmi = crate::memory::paging::alloc_stack(IST_STACK_SIZE as u64);
    let gate = crate::memory::paging::shared_frame().expect("no memory for a processor's gate page") as *mut Gate;
    // SAFETY: a zeroed page of its own, identity mapped; a zeroed TSS is a valid one but
    // for the I/O map, which `new` puts out of reach.
    unsafe {
        gate.write(Gate::new());
        load(cpu, gate, VirtAddr::new(stack.top()), VirtAddr::new(nmi.top()));
    }
}
