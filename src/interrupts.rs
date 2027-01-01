//! CPU exception handlers (the Interrupt Descriptor Table).
//!
//! CPU exceptions show the crash screen. The APIC timer and the yield vector go through
//! hand-written entry code that saves the full CPU state, so the scheduler can switch
//! threads by switching stacks.

use crate::crash::crash;
use crate::{apic, gdt, sched};
use x86_64::VirtAddr;
use spin::LazyLock;
use x86_64::registers::control::Cr2;
use core::fmt;
use x86_64::structures::idt::{InterruptDescriptorTable, InterruptStackFrame, PageFaultErrorCode};

static IDT: LazyLock<InterruptDescriptorTable> = LazyLock::new(|| {
    let mut idt = InterruptDescriptorTable::new();
    idt.breakpoint.set_handler_fn(breakpoint);
    // Faults: from a program, its own exception handlers get them (user/faults.rs);
    // from the kernel, the handlers below.
    // SAFETY: the entry stubs follow the interrupt calling convention by hand.
    unsafe {
        idt.divide_error.set_handler_addr(VirtAddr::new(divide_entry as *const () as u64));
        idt.invalid_opcode.set_handler_addr(VirtAddr::new(invalid_opcode_entry as *const () as u64));
        idt.general_protection_fault.set_handler_addr(VirtAddr::new(protection_entry as *const () as u64));
        idt.page_fault.set_handler_addr(VirtAddr::new(page_fault_entry as *const () as u64));
        // The rest a program can cause (without a handler here the processor would
        // report a double fault, which stops the whole system).
        idt.debug.set_handler_addr(VirtAddr::new(debug_entry as *const () as u64));
        idt.overflow.set_handler_addr(VirtAddr::new(overflow_entry as *const () as u64));
        idt.bound_range_exceeded.set_handler_addr(VirtAddr::new(bound_entry as *const () as u64));
        idt.device_not_available.set_handler_addr(VirtAddr::new(device_entry as *const () as u64));
        idt.segment_not_present.set_handler_addr(VirtAddr::new(segment_entry as *const () as u64));
        idt.stack_segment_fault.set_handler_addr(VirtAddr::new(stack_entry as *const () as u64));
        idt.x87_floating_point.set_handler_addr(VirtAddr::new(x87_entry as *const () as u64));
        idt.alignment_check.set_handler_addr(VirtAddr::new(alignment_entry as *const () as u64));
        idt.simd_floating_point.set_handler_addr(VirtAddr::new(simd_entry as *const () as u64));
    }
    // SAFETY: the IST index refers to the dedicated stack set up in gdt.rs.
    unsafe {
        idt.double_fault
            .set_handler_fn(double_fault)
            .set_stack_index(gdt::DOUBLE_FAULT_IST_INDEX);
        // Finds out where a frozen processor is.
        idt.non_maskable_interrupt.set_handler_fn(crate::freeze::nmi).set_stack_index(gdt::NMI_IST_INDEX);
        // A hardware error: shown on the crash screen instead of a silent restart.
        idt.machine_check
            .set_handler_fn(machine_check)
            .set_stack_index(gdt::DOUBLE_FAULT_IST_INDEX);
    }
    // SAFETY: the stubs below follow the interrupt calling convention by hand.
    unsafe {
        idt[apic::SPURIOUS_VECTOR].set_handler_addr(VirtAddr::new(spurious_entry as *const () as u64));
        idt[crate::smp::FLUSH_VECTOR].set_handler_addr(VirtAddr::new(flush_entry as *const () as u64));
        idt[apic::TIMER_VECTOR].set_handler_addr(VirtAddr::new(timer_entry as *const () as u64));
        idt[sched::YIELD_VECTOR].set_handler_addr(VirtAddr::new(yield_entry as *const () as u64));
        // Apps (ring 3) may use this one: it's how they make system calls.
        idt[crate::user::SYSCALL_VECTOR]
            .set_handler_addr(VirtAddr::new(crate::user::syscall_entry as *const () as u64))
            .set_privilege_level(x86_64::PrivilegeLevel::Ring3);
        // System calls of programs running on Wine's ntdll (nt/mod.rs).
        idt[crate::nt::NT_VECTOR]
            .set_handler_addr(VirtAddr::new(crate::nt::nt_entry as *const () as u64))
            .set_privilege_level(x86_64::PrivilegeLevel::Ring3);
    }
    idt
});

/// Back to the usual table (gates.rs).
pub fn load_table() {
    IDT.load();
}

/// Load the shared IDT on the calling CPU.
pub fn load() {
    IDT.load();
    crate::gates::prepare(&IDT);
    // Machine checks raise #MC (our handler) instead of resetting the machine.
    // SAFETY: only adds CR4.MCE; the handler is in the IDT just loaded.
    unsafe {
        use x86_64::registers::control::{Cr4, Cr4Flags};
        Cr4::update(|f| f.insert(Cr4Flags::MACHINE_CHECK_EXCEPTION));
    }
    // Sandbox guard: the kernel can never run code from a program's pages (SMEP), so a
    // bug that makes it jump to a program address faults instead of running the
    // program's code with kernel rights. Program pages are the only user pages.
    // SAFETY: CPUID leaf 7 says the CPU has it; nothing in the kernel runs user pages.
    unsafe {
        use x86_64::registers::control::{Cr4, Cr4Flags};
        let leaf7 = core::arch::x86_64::__cpuid_count(7, 0);
        if leaf7.ebx & (1 << 7) != 0 {
            Cr4::update(|f| f.insert(Cr4Flags::SUPERVISOR_MODE_EXECUTION_PROTECTION));
            SMEP.store(true, core::sync::atomic::Ordering::Relaxed);
        }
    }
}

/// Whether the CPU guards against the kernel running program code (see `load`).
pub static SMEP: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// The machine-check banks that hold an error, as text ("bank 3: status ...").
pub fn machine_check_banks() -> alloc::string::String {
    use x86_64::registers::model_specific::Msr;
    let mut out = alloc::string::String::new();
    // SAFETY: architectural MCA MSRs, present on every x86_64 CPU with MCA.
    unsafe {
        let cap = Msr::new(0x179).read();
        for i in 0..(cap & 0xFF) as u32 {
            let st = Msr::new(0x401 + 4 * i).read();
            if st & (1 << 63) != 0 {
                let addr = if st & (1 << 58) != 0 { Msr::new(0x402 + 4 * i).read() } else { 0 };
                out.push_str(&alloc::format!("bank {i}: status {st:#018x} addr {addr:#x}{}; ", if st & (1 << 61) != 0 { " (uncorrected)" } else { "" }));
            }
        }
    }
    out
}

extern "sysv64" fn spurious() {}

/// Another CPU took pages out of the address space this one runs (smp::shootdown).
extern "sysv64" fn tlb_flush() {
    crate::smp::flush_pending();
    apic::eoi();
}

/// Entry for an interrupt that may arrive while a program runs and doesn't switch
/// threads: save what a call may change, call `$handler`, go back.
macro_rules! small_entry {
    ($name:ident, $handler:ident) => {
        #[unsafe(naked)]
        extern "sysv64" fn $name() {
            core::arch::naked_asm!(
                "push rax", "push rcx", "push rdx", "push rsi", "push rdi", "push rbp",
                "push r8", "push r9", "push r10", "push r11",
                "mov rbp, rsp",
                "and rsp, -16",
                "sub rsp, 512",
                "fxsave64 [rsp]",
                "ldmxcsr [rip+lz_mxcsr]",
                "cld",
                "call {handler}",
                "fxrstor64 [rsp]",
                "mov rsp, rbp",
                "pop r11", "pop r10", "pop r9", "pop r8",
                "pop rbp", "pop rdi", "pop rsi", "pop rdx", "pop rcx", "pop rax",
                "jmp {leave}",
                handler = sym $handler,
                leave = sym crate::gates::leave,
            )
        }
    };
}

small_entry!(spurious_entry, spurious);
small_entry!(flush_entry, tlb_flush);

/// Save all registers and SSE state, call `schedule(rsp, from_timer)`, then restore
/// whichever thread's state the returned stack pointer (rax) points at. rdx: the mark to
/// clear once the old stack is no longer in use.
macro_rules! switch_entry {
    ($name:ident, $from_timer:literal) => {
        #[unsafe(naked)]
        extern "sysv64" fn $name() {
            core::arch::naked_asm!(
                "push rax", "push rbx", "push rcx", "push rdx", "push rsi", "push rdi", "push rbp",
                "push r8", "push r9", "push r10", "push r11", "push r12", "push r13", "push r14", "push r15",
                "sub rsp, 512",
                "fxsave64 [rsp]",
                "ldmxcsr [rip+lz_mxcsr]",
                "mov rdi, rsp",
                concat!("mov esi, ", $from_timer),
                "cld",
                "call {schedule}",
                "mov rsp, rax",
                // Off the old thread's stack: other CPUs may run it now (sched::LEAVING).
                "mov qword ptr [rdx], 0",
                "fxrstor64 [rsp]",
                "add rsp, 512",
                "pop r15", "pop r14", "pop r13", "pop r12", "pop r11", "pop r10", "pop r9", "pop r8",
                "pop rbp", "pop rdi", "pop rsi", "pop rdx", "pop rcx", "pop rbx", "pop rax",
                "jmp {leave}",
                leave = sym crate::gates::leave,
                schedule = sym sched::schedule,
            )
        }
    };
}

switch_entry!(timer_entry, 1);
switch_entry!(yield_entry, 0);

/// Entry for a fault: from the kernel (CS ring 0), go to the kernel handler as if the CPU
/// had called it; from a program, save every register and go to user::faults.
macro_rules! fault_entry {
    ($name:ident, $vector:literal, $has_code:literal, $kernel:ident) => {
        #[unsafe(naked)]
        extern "sysv64" fn $name() {
            core::arch::naked_asm!(
                concat!("test byte ptr [rsp+", $has_code, "*8+8], 3"),
                "jz {kernel}",
                concat!(".if ", $has_code, " == 0"),
                "push 0",
                ".endif",
                concat!("push ", $vector),
                "jmp {common}",
                kernel = sym $kernel,
                common = sym user_fault_common,
            )
        }
    };
}

fault_entry!(divide_entry, 0, 0, divide_error);
fault_entry!(invalid_opcode_entry, 6, 0, invalid_opcode);
fault_entry!(protection_entry, 13, 1, general_protection_fault);
fault_entry!(page_fault_entry, 14, 1, page_fault);
fault_entry!(debug_entry, 1, 0, other_exception);
fault_entry!(overflow_entry, 4, 0, other_exception);
fault_entry!(bound_entry, 5, 0, other_exception);
fault_entry!(device_entry, 7, 0, other_exception);
fault_entry!(segment_entry, 11, 1, other_exception_code);
fault_entry!(stack_entry, 12, 1, other_exception_code);
fault_entry!(x87_entry, 16, 0, other_exception);
fault_entry!(alignment_entry, 17, 1, other_exception_code);
fault_entry!(simd_entry, 19, 0, other_exception);

/// Stack: vector, error code, then the CPU's frame. Saves the registers and SSE state as
/// user::faults::Regs, calls user_fault (which may change rip/rsp), restores, returns.
#[unsafe(naked)]
extern "sysv64" fn user_fault_common() {
    core::arch::naked_asm!(
        "push rax", "push rbx", "push rcx", "push rdx", "push rsi", "push rdi", "push rbp",
        "push r8", "push r9", "push r10", "push r11", "push r12", "push r13", "push r14", "push r15",
        "sub rsp, 512",
        "fxsave64 [rsp]",
        "ldmxcsr [rip+lz_mxcsr]",
        "mov rdi, rsp",
        "cld",
        "call {handler}",
        "fxrstor64 [rsp]",
        "add rsp, 512",
        "pop r15", "pop r14", "pop r13", "pop r12", "pop r11", "pop r10", "pop r9", "pop r8",
        "pop rbp", "pop rdi", "pop rsi", "pop rdx", "pop rcx", "pop rbx", "pop rax",
        "add rsp, 16",
        "jmp {leave}",
        leave = sym crate::gates::leave,
        handler = sym crate::user::faults::user_fault,
    )
}

/// Did the exception happen in an app (user mode)? Then stop just the app.
fn app_fault(frame: &InterruptStackFrame, what: &str, detail: fmt::Arguments) {
    if frame.code_segment.rpl() == x86_64::PrivilegeLevel::Ring3 {
        crate::user::fault(what, frame.instruction_pointer.as_u64(), detail);
    }
}

extern "x86-interrupt" fn breakpoint(frame: InterruptStackFrame) {
    crate::cprint!(
        crate::framebuffer::colors::DIM,
        "  breakpoint exception caught at {:#x}, resuming\n",
        frame.instruction_pointer.as_u64()
    );
}

extern "x86-interrupt" fn divide_error(frame: InterruptStackFrame) {
    app_fault(&frame, "divide by zero", format_args!(""));
    crash("Divide by zero", format_args!("{}", Where(&frame)));
}

extern "x86-interrupt" fn other_exception(frame: InterruptStackFrame) {
    crash("Unexpected processor exception", format_args!("{}", Where(&frame)));
}

extern "x86-interrupt" fn other_exception_code(frame: InterruptStackFrame, code: u64) {
    crash("Unexpected processor exception", format_args!("error code: {code:#x}\n{}", Where(&frame)));
}

extern "x86-interrupt" fn invalid_opcode(frame: InterruptStackFrame) {
    app_fault(&frame, "invalid instruction", format_args!(""));
    crash("Invalid instruction", format_args!("{}", Where(&frame)));
}

extern "x86-interrupt" fn general_protection_fault(frame: InterruptStackFrame, code: u64) {
    app_fault(&frame, "protection fault", format_args!(" (code {code:#x})"));
    crash("General protection fault", format_args!("error code: {code:#x}\n{}", Where(&frame)));
}

extern "x86-interrupt" fn page_fault(frame: InterruptStackFrame, code: PageFaultErrorCode) {
    let addr = Cr2::read_raw();
    // A program page that was moved out to the swap file: bring it back and go on.
    if !code.contains(PageFaultErrorCode::PROTECTION_VIOLATION) && crate::user::is_app_address(addr) {
        let pml4 = x86_64::registers::control::Cr3::read().0.start_address().as_u64();
        // Memory it has but never touched so far: here it is.
        if crate::memory::paging::fill_zero(pml4, addr) {
            return;
        }
        // From a program (or kernel code that had interrupts on): wait with interrupts
        // on, like a system call; else (a lock held) the stick is polled with them off.
        let enable = frame.code_segment.0 & 3 == 3 || frame.cpu_flags.contains(x86_64::registers::rflags::RFlags::INTERRUPT_FLAG);
        if enable {
            x86_64::instructions::interrupts::enable();
        }
        let t0 = crate::time::rdtsc();
        let ok = crate::swap::swap_in(pml4, addr);
        crate::nt::prof::SWAP_INS.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        crate::nt::prof::SWAP_TSC.fetch_add(crate::time::rdtsc() - t0, core::sync::atomic::Ordering::Relaxed);
        x86_64::instructions::interrupts::disable();
        if ok {
            return;
        }
    }
    let access = if code.contains(PageFaultErrorCode::INSTRUCTION_FETCH) {
        "running code at"
    } else if code.contains(PageFaultErrorCode::CAUSED_BY_WRITE) {
        "writing to"
    } else {
        "reading from"
    };
    app_fault(&frame, "memory access violation", format_args!(", {access} {addr:#x}"));
    crash(
        "Page fault",
        format_args!("address:     {:#x}\nerror:       {code:?}\n{}", Cr2::read_raw(), Where(&frame)),
    );
}

extern "x86-interrupt" fn machine_check(frame: InterruptStackFrame) -> ! {
    crash("Machine check (hardware error)", format_args!("{}\n{}", machine_check_banks(), Where(&frame)));
}

extern "x86-interrupt" fn double_fault(frame: InterruptStackFrame, code: u64) -> ! {
    crash("Double fault", format_args!("error code: {code:#x}\n{}", Where(&frame)));
}

/// Short "where did it happen" summary of an exception frame.
struct Where<'a>(&'a InterruptStackFrame);

impl fmt::Display for Where<'_> {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(
            f,
            "instruction: {:#x}\nstack:       {:#x}\nflags:       {:?}",
            self.0.instruction_pointer.as_u64(),
            self.0.stack_pointer.as_u64(),
            self.0.cpu_flags
        )
    }
}
