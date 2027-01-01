//! The kernel's memory, out of sight of the browser engine's locked programs.
//!
//! Every program's page tables also map the kernel (and with it all of the computer's
//! memory), marked "not for programs". Processors up to about 2018, the Surface Go's
//! among them, can be tricked into reading such pages anyway (Meltdown). A locked
//! program (nt/lock.rs) therefore runs on a second set of tables, its *shadow*: its own
//! memory, and of the kernel only what the processor needs to get in and out: the code
//! and tables in this file, and one page per processor (Gate).
//!
//! While a locked program's thread is on a processor, that processor uses a second
//! interrupt table (LOCKED_IDT) and enters the kernel on the stack in its Gate page. The
//! code here then switches to the full tables, moves what the processor saved to the
//! thread's kernel stack and goes on to the usual handler, which notices nothing. Every
//! way back to a program goes through `leave`, which does the reverse when the thread
//! has a shadow. All other programs keep their one set of tables and pay nothing.

use crate::smp::MAX_CPUS;
use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, Ordering};
use x86_64::VirtAddr;
use x86_64::structures::DescriptorTablePointer;
use x86_64::structures::idt::InterruptDescriptorTable;
use x86_64::structures::tss::TaskStateSegment;

/// One page per processor, in every shadow. The offsets are used by the code below.
#[repr(C, align(4096))]
pub struct Gate {
    /// The GDT comes first: `sgdt` is how `leave` finds this page.
    pub gdt: [u64; 10], // 0x00
    /// The running locked program's full tables, its thread's kernel stack, and its
    /// shadow (0: the running thread has none).
    full: u64, // 0x50
    stack: u64, // 0x58
    shadow: u64, // 0x60
    _pad: [u64; 3],
    pub tss: TaskStateSegment, // 0x80
    /// The entry stack grows down from the end of the page.
    entry_stack: [u8; 4096 - 0x80 - size_of::<TaskStateSegment>()],
}
const _: () = assert!(size_of::<Gate>() == 4096 && core::mem::offset_of!(Gate, tss) == 0x80);
const _: () = assert!(core::mem::offset_of!(Gate, full) == 0x50 && core::mem::offset_of!(Gate, shadow) == 0x60);

impl Gate {
    pub const fn new() -> Gate {
        Gate { gdt: [0; 10], full: 0, stack: 0, shadow: 0, _pad: [0; 3], tss: TaskStateSegment::new(), entry_stack: [0; 4096 - 0x80 - size_of::<TaskStateSegment>()] }
    }
}

static GATES: [AtomicPtr<Gate>; MAX_CPUS] = [const { AtomicPtr::new(core::ptr::null_mut()) }; MAX_CPUS];

/// Processor `cpu` uses `gate` from now on (gdt.rs).
pub fn set(cpu: usize, gate: *mut Gate) {
    GATES[cpu].store(gate, Ordering::SeqCst);
}

#[repr(C, align(4096))]
struct Idt(InterruptDescriptorTable);
static mut LOCKED_IDT: Idt = Idt(InterruptDescriptorTable::new());
/// Which interrupt table each processor has loaded: true, the locked one.
static ON_LOCKED: [AtomicBool; MAX_CPUS] = [const { AtomicBool::new(false) }; MAX_CPUS];
/// Set once the tables are ready.
static READY: AtomicBool = AtomicBool::new(false);

// The first page holds an entry for each vector, the second the way in and the way out,
// the third where each vector's usual handler is.
core::arch::global_asm!(
    ".balign 4096",
    ".globl lz_gate_vectors",
    "lz_gate_vectors:",
    ".set lz_v, 0",
    ".rept 256",
    ".balign 16",
    "push lz_v",
    "jmp lz_gate_in",
    ".set lz_v, lz_v + 1",
    ".endr",
    ".balign 4096",
    // Stack: vector, (error code), rip, cs, rflags, rsp, ss.
    "lz_gate_in:",
    "push rax",
    "push rbx",
    "push rcx",
    "push rdx",
    "mov eax, dword ptr [rsp+32]",
    "lea rbx, [rip+lz_gate_targets]",
    "mov rdx, [rbx+rax*8]", // the usual handler; bit 63: the processor pushed an error code
    "xor ecx, ecx",
    "btr rdx, 63",
    "adc ecx, 0",
    "mov [rsp+32], rdx",
    "test byte ptr [rsp+rcx*8+48], 3",
    "jz 3f", // came from the kernel: already on the full tables and a kernel stack
    "mov rax, rsp",
    "and rax, -4096", // this processor's Gate
    "mov rbx, [rax+0x50]",
    "mov cr3, rbx",
    "mov rbx, [rax+0x58]",
    "add ecx, 10",
    "lea rdx, [rcx*8]",
    "sub rbx, rdx",
    "2:",
    "mov rdx, [rsp+rcx*8-8]",
    "mov [rbx+rcx*8-8], rdx",
    "dec ecx",
    "jnz 2b",
    "mov rsp, rbx",
    "3:",
    "pop rdx",
    "pop rcx",
    "pop rbx",
    "pop rax",
    "ret", // to the usual handler, its stack as the processor would have left it
    //
    // The way out: instead of iretq.
    ".balign 16",
    ".globl lz_gate_out",
    "lz_gate_out:",
    "test byte ptr [rsp+8], 3",
    "jz 6f",
    "push rax",
    "push rbx",
    "push rcx",
    "push rdx",
    // An address no program can run at would fault here, in the kernel, instead of in
    // the program: send it to 0, where it faults as it should.
    "mov rax, [rsp+32]",
    "shr rax, 47",
    "jz 7f",
    "mov qword ptr [rsp+32], 0",
    "7:",
    "sub rsp, 16",
    "sgdt [rsp+6]",
    "mov rax, [rsp+8]",
    "add rsp, 16",
    "mov rbx, [rax+0x60]",
    "test rbx, rbx",
    "jz 5f",
    "lea rdx, [rax+4096-72]",
    "mov ecx, 9",
    "4:",
    "mov rax, [rsp+rcx*8-8]",
    "mov [rdx+rcx*8-8], rax",
    "dec ecx",
    "jnz 4b",
    "mov rsp, rdx",
    "mov cr3, rbx",
    "5:",
    "pop rdx",
    "pop rcx",
    "pop rbx",
    "pop rax",
    "6:",
    "iretq",
    ".balign 4096",
    ".globl lz_gate_targets",
    "lz_gate_targets:",
    ".fill 512, 8, 0",
    // The kernel's own floating point settings (no exceptions), whatever the program's.
    ".globl lz_mxcsr",
    "lz_mxcsr:",
    ".long 0x1F80, 0",
);

unsafe extern "C" {
    static lz_gate_vectors: u8;
    static lz_gate_targets: u8;
}
unsafe extern "sysv64" {
    /// Return to where the interrupt frame on the stack says. Interrupts must be off, and
    /// every register as the program is to find it.
    #[link_name = "lz_gate_out"]
    pub fn leave();
}

/// Can programs be tricked past the kernel's pages on this processor? Yes unless it says
/// no. (AMD's never could, but don't all say so; they take the safe way too, as QEMU
/// does, so that this code is what the tests run.)
fn needed() -> bool {
    // SAFETY: CPUID is always there; the MSR when leaf 7 says so (EDX bit 29).
    unsafe {
        let leaf7 = core::arch::x86_64::__cpuid_count(7, 0);
        !(leaf7.edx & (1 << 29) != 0 && x86_64::registers::model_specific::Msr::new(0x10A).read() & 1 != 0) // RDCL_NO
    }
}

/// Fill the second interrupt table from the usual one (interrupts::load, at start).
pub fn prepare(idt: &InterruptDescriptorTable) {
    if READY.load(Ordering::SeqCst) || !needed() {
        return;
    }
    // Vectors for which the processor pushes an error code.
    const WITH_CODE: [usize; 10] = [8, 10, 11, 12, 13, 14, 17, 21, 29, 30];
    // SAFETY: at start, on one processor, before the table is loaded anywhere. The
    // targets' page is in the kernel's image, whose pages the kernel may write.
    unsafe {
        let from = &raw const *idt as *const [u64; 2];
        let to = &raw mut LOCKED_IDT as *mut [u64; 2];
        let targets = &raw const lz_gate_targets as *mut u64;
        for v in 0..256usize {
            let [a, b] = from.add(v).read();
            if a >> 47 & 1 == 0 {
                continue; // nothing there
            }
            let handler = a & 0xFFFF | a >> 32 & 0xFFFF_0000 | b << 32;
            let entry = &raw const lz_gate_vectors as u64 + v as u64 * 16;
            // Same kind of gate and rights. Those with a stack of their own (double
            // faults and machine checks) keep their handler: they work for the kernel.
            if a >> 32 & 7 != 0 {
                to.add(v).write([a, b]);
                continue;
            }
            targets.add(v).write_volatile(handler | if WITH_CODE.contains(&v) { 1 << 63 } else { 0 });
            to.add(v).write([a & !(0xFFFF | 0xFFFF << 48) | entry & 0xFFFF | (entry & 0xFFFF_0000) << 32, entry >> 32]);
        }
    }
    READY.store(true, Ordering::SeqCst);
}

/// The kernel's pages every shadow has: (address, writable, executable).
pub fn pages() -> impl Iterator<Item = (u64, bool, bool)> {
    let code = &raw const lz_gate_vectors as u64;
    let idt = &raw const LOCKED_IDT as u64;
    [(code, false, true), (code + 4096, false, true), (code + 8192, false, false), (idt, false, false)]
        .into_iter()
        .chain(GATES.iter().map(|g| (g.load(Ordering::SeqCst) as u64, true, false)).filter(|g| g.0 != 0))
}

/// Can programs be given a shadow?
pub fn ready() -> bool {
    READY.load(Ordering::SeqCst)
}

/// Processor `cpu` goes on with a thread of a program whose tables are `full` and whose
/// shadow is `shadow` (0: none). Returns the stack the processor must enter the kernel
/// on. Called by the scheduler with interrupts off.
pub fn switch(cpu: usize, full: u64, shadow: u64, kernel_stack: u64) -> u64 {
    static SHADOWS: AtomicU64 = AtomicU64::new(0); // (any so far? The rest is skipped until then)
    let gate = GATES[cpu].load(Ordering::Relaxed);
    if gate.is_null() || (shadow == 0 && SHADOWS.load(Ordering::Relaxed) == 0) {
        return kernel_stack;
    }
    SHADOWS.store(1, Ordering::Relaxed);
    let locked = shadow != 0;
    // SAFETY: this processor's own page, used by the code above only on the way to and
    // from a program, which can't happen here with interrupts off.
    unsafe {
        (&raw mut (*gate).full).write_volatile(full);
        (&raw mut (*gate).stack).write_volatile(kernel_stack);
        (&raw mut (*gate).shadow).write_volatile(shadow);
        if ON_LOCKED[cpu].swap(locked, Ordering::Relaxed) != locked {
            if locked {
                x86_64::instructions::tables::lidt(&DescriptorTablePointer { limit: 4095, base: VirtAddr::new(&raw const LOCKED_IDT as u64) });
            } else {
                crate::interrupts::load_table();
            }
        }
    }
    if locked { gate as u64 + 4096 } else { kernel_stack }
}
