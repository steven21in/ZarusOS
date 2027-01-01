//! Starting the other CPU cores ("application processors").
//!
//! The Pentium Gold 4415Y has 2 cores with 2 hyper-threads each, so 4 logical CPUs.
//! Only the first one runs our code at boot. Each of the others is woken with the
//! INIT-SIPI-SIPI sequence and starts in 16-bit real mode at a page below 1 MiB, where
//! we copy a small trampoline that switches it straight to 64-bit long mode, loads our
//! page tables, sets up a stack and calls `ap_main`.

use crate::{apic, gdt, interrupts, memory::paging, sched, time};
use core::sync::atomic::{AtomicU8, AtomicUsize, Ordering};

pub const MAX_CPUS: usize = 16;

static APIC_TO_CPU: [AtomicU8; 256] = [const { AtomicU8::new(0) }; 256];
static ONLINE: AtomicUsize = AtomicUsize::new(1);
/// Each CPU's local APIC id, by index (for IPIs).
static CPU_APIC: [core::sync::atomic::AtomicU32; MAX_CPUS] = [const { core::sync::atomic::AtomicU32::new(0) }; MAX_CPUS];

/// Index (0, 1, 2, ...) of the CPU this code is running on.
///
/// Every heap allocation and scheduler step asks, so it must be cheap: each CPU keeps
/// its index in IA32_TSC_AUX (tagged), which RDTSCP reads in a few cycles. Reading the
/// local APIC's id register instead is a device access (in QEMU a trip through its
/// device model: a fifth of all processor time while Brave ran).
pub fn current() -> usize {
    if HAS_RDTSCP.load(Ordering::Relaxed) {
        let mut aux = 0u32;
        // SAFETY: RDTSCP exists (CPUID said so); it only reads the TSC and TSC_AUX.
        unsafe { core::arch::x86_64::__rdtscp(&mut aux) };
        if aux & 0xFFFF_0000 == AUX_TAG {
            return (aux & 0xFFFF) as usize;
        }
    }
    APIC_TO_CPU[apic::id() as usize & 0xFF].load(Ordering::Relaxed) as usize
}

static HAS_RDTSCP: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
const AUX_TAG: u32 = 0xC0DE_0000;

/// Put this CPU's index in IA32_TSC_AUX for current() (when RDTSCP exists).
fn set_tsc_aux(index: usize) {
    // SAFETY: CPUID is always there; TSC_AUX (0xC000_0103) exists where RDTSCP does
    // (CPUID 0x8000_0001 EDX bit 27).
    unsafe {
        if core::arch::x86_64::__cpuid(0x8000_0000).eax < 0x8000_0001 || core::arch::x86_64::__cpuid(0x8000_0001).edx & (1 << 27) == 0 {
            return;
        }
        x86_64::registers::model_specific::Msr::new(0xC000_0103).write(u64::from(AUX_TAG | index as u32));
    }
    HAS_RDTSCP.store(true, Ordering::Relaxed);
}

pub fn online() -> usize {
    ONLINE.load(Ordering::SeqCst)
}

pub fn register_boot_cpu() {
    APIC_TO_CPU[apic::id() as usize & 0xFF].store(0, Ordering::Relaxed);
    CPU_APIC[0].store(apic::id(), Ordering::SeqCst);
    set_tsc_aux(0);
}

core::arch::global_asm!(
    r#"
    .section .text
    .global ap_trampoline_start
    .global ap_trampoline_end
    .global ap_gdt
    .global ap_gdt_ptr
    .global ap_ljmp_target
    .global ap_long_mode
    .global ap_pml4
    .global ap_stack
    .global ap_entry
    .global ap_cpu_index

    .code16
ap_trampoline_start:
    cli
    cld
    mov %cs, %ax
    mov %ax, %ds
    lgdtl ap_gdt_ptr - ap_trampoline_start
    mov %cr4, %eax
    or $0x620, %eax                 # PAE, OSFXSR, OSXMMEXCPT (SSE)
    mov %eax, %cr4
    movl ap_pml4 - ap_trampoline_start, %eax
    mov %eax, %cr3
    mov $0xC0000080, %ecx           # IA32_EFER
    rdmsr
    or $0x900, %eax                 # long mode enable + no-execute enable
    wrmsr
    mov %cr0, %eax
    and $0xFFFFFFFB, %eax           # clear EM (no x87 emulation)
    or $0x80010003, %eax            # paging, write protect, monitor co-processor, protected mode
    mov %eax, %cr0
    .byte 0x66, 0xEA                # ljmpl $0x08, $ap_long_mode (absolute address patched in)
ap_ljmp_target:
    .long 0
    .word 0x08

    .code64
ap_long_mode:
    mov $0x10, %ax
    mov %ax, %ds
    mov %ax, %es
    mov %ax, %ss
    xor %ax, %ax
    mov %ax, %fs
    mov %ax, %gs
    fninit
    mov ap_stack(%rip), %rsp
    mov ap_cpu_index(%rip), %rdi
    mov ap_entry(%rip), %rax
    call *%rax
1:  hlt
    jmp 1b

    .balign 8
ap_gdt:
    .quad 0
    .quad 0x00AF9A000000FFFF        # 64-bit code
    .quad 0x00CF92000000FFFF        # data
ap_gdt_ptr:
    .word 23
    .long 0                         # patched: physical address of ap_gdt
    .balign 8
ap_pml4:      .quad 0
ap_stack:     .quad 0
ap_entry:     .quad 0
ap_cpu_index: .quad 0
ap_trampoline_end:
    "#,
    options(att_syntax)
);

unsafe extern "C" {
    static ap_trampoline_start: u8;
    static ap_trampoline_end: u8;
    static ap_gdt: u8;
    static ap_gdt_ptr: u8;
    static ap_ljmp_target: u8;
    static ap_long_mode: u8;
    static ap_pml4: u8;
    static ap_stack: u8;
    static ap_entry: u8;
    static ap_cpu_index: u8;
}

fn offset(symbol: &u8) -> u64 {
    symbol as *const u8 as u64 - (&raw const ap_trampoline_start) as u64
}

/// Start every CPU listed in ACPI. Returns how many are online afterwards.
pub fn start_all(apic_ids: &[u32], page: u64) -> usize {
    let boot_apic = apic::id();
    // SAFETY: the symbols are defined in the assembly above; `page` is a free page
    // below 1 MiB reserved by the frame allocator and identity mapped.
    unsafe {
        let start = &raw const ap_trampoline_start;
        let len = (&raw const ap_trampoline_end) as usize - start as usize;
        assert!(len <= 4096);
        core::ptr::copy_nonoverlapping(start, page as *mut u8, len);

        let put32 = |sym: &u8, v: u64| ((page + offset(sym)) as *mut u32).write_unaligned(v as u32);
        let put64 = |sym: &u8, v: u64| ((page + offset(sym)) as *mut u64).write_unaligned(v);
        ((page + offset(&ap_gdt_ptr) + 2) as *mut u32).write_unaligned((page + offset(&ap_gdt)) as u32);
        put32(&ap_ljmp_target, page + offset(&ap_long_mode));
        put64(&ap_pml4, paging::pml4_phys());
        put64(&ap_entry, ap_main as *const () as u64);

        let mut next_index = 1;
        for &id in apic_ids.iter().filter(|&&id| id != boot_apic) {
            if next_index >= MAX_CPUS || id > 255 {
                break;
            }
            let stack = paging::alloc_stack(64 * 1024);
            put64(&ap_stack, stack.top());
            put64(&ap_cpu_index, next_index as u64);
            APIC_TO_CPU[id as usize].store(next_index as u8, Ordering::SeqCst);
            CPU_APIC[next_index].store(id, Ordering::SeqCst);

            let before = online();
            apic::send_ipi(id, 0x4500); // INIT
            time::busy_wait_us(10_000);
            for _ in 0..2 {
                apic::send_ipi(id, 0x4600 | (page >> 12) as u32); // STARTUP at `page`
                time::busy_wait_us(200);
            }
            let deadline = time::deadline(500);
            while online() == before && time::rdtsc() < deadline {
                core::hint::spin_loop();
            }
            if online() > before {
                next_index += 1;
            } else {
                crate::println!("  CPU with APIC id {id} did not start");
            }
        }
    }
    online()
}

/// First Rust code on each extra CPU.
extern "sysv64" fn ap_main(cpu_index: u64) -> ! {
    set_tsc_aux(cpu_index as usize);
    paging::init_pat();
    gdt::init_ap(cpu_index as usize);
    interrupts::load();
    apic::init_local(0);
    sched::init_cpu(cpu_index as usize);
    crate::power::full_speed(cpu_index as usize);
    ONLINE.fetch_add(1, Ordering::SeqCst);
    crate::freeze::init_cpu(cpu_index as usize);
    apic::start_timer();
    sched::idle_loop()
}

/// TLB shootdown. Taking a page out of an address space flushes it from this CPU's TLB
/// only; another CPU running a thread of the same program can go on using its cached
/// translation, so a freed frame would still be written through it after the kernel
/// reused it (page tables, heap: random kernel crashes). Before such frames are freed,
/// every other CPU with that address space loaded is told to flush, and acknowledges.
pub const FLUSH_VECTOR: u8 = 0x42;
static FLUSH_GEN: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
static FLUSH_WANT: [core::sync::atomic::AtomicU64; MAX_CPUS] = [const { core::sync::atomic::AtomicU64::new(0) }; MAX_CPUS];
static FLUSH_DONE: [core::sync::atomic::AtomicU64; MAX_CPUS] = [const { core::sync::atomic::AtomicU64::new(0) }; MAX_CPUS];

/// Do a flush asked of this CPU, if one is pending (from the IPI, or while waiting on
/// another CPU's flush, so two CPUs asking each other never wait forever).
pub fn flush_pending() {
    let me = current();
    let want = FLUSH_WANT[me].load(Ordering::Acquire);
    if FLUSH_DONE[me].load(Ordering::Relaxed) < want {
        // Reloading CR3 drops every non-global translation (app pages are never global).
        let (frame, flags) = x86_64::registers::control::Cr3::read();
        // SAFETY: the same tables again.
        unsafe { x86_64::registers::control::Cr3::write(frame, flags) };
        FLUSH_DONE[me].store(want, Ordering::Release);
    }
}

/// Send CPU `c` a non-maskable interrupt (freeze.rs).
pub fn nmi(c: usize) {
    apic::send_ipi(CPU_APIC[c].load(Ordering::SeqCst), 0x4400);
}

/// Wake CPU `c` from its idle halt (interrupts must be off). The flush interrupt does it:
/// with no flush pending it only ends the halt.
pub fn kick(c: usize) {
    apic::send_ipi(CPU_APIC[c].load(Ordering::SeqCst), FLUSH_VECTOR as u32);
}

/// Make every other CPU that has address space `cr3` loaded forget its translations.
/// False if one didn't answer in time (its interrupts stayed off): the caller must then
/// not reuse the frames it took out.
pub fn shootdown(cr3: u64) -> bool {
    let me = current();
    let n = online();
    let targets: [bool; MAX_CPUS] = core::array::from_fn(|c| c < n && c != me && sched::loaded_on(c) == cr3);
    if !targets.iter().any(|&t| t) {
        return true;
    }
    let round = FLUSH_GEN.fetch_add(1, Ordering::SeqCst) + 1;
    x86_64::instructions::interrupts::without_interrupts(|| {
        for c in (0..n).filter(|&c| targets[c]) {
            FLUSH_WANT[c].fetch_max(round, Ordering::SeqCst);
            apic::send_ipi(CPU_APIC[c].load(Ordering::SeqCst), FLUSH_VECTOR as u32);
        }
    });
    let until = time::deadline(200);
    for c in (0..n).filter(|&c| targets[c]) {
        while FLUSH_DONE[c].load(Ordering::Acquire) < round {
            flush_pending();
            if time::rdtsc() > until {
                return false;
            }
            core::hint::spin_loop();
        }
    }
    true
}
