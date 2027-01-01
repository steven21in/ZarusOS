//! Processor faults in programs (bad memory access, divide by zero, invalid
//! instruction): handed to the program's own exception handlers, as Windows does.
//!
//! The fault's registers go onto the program's stack as a CONTEXT followed by an
//! EXCEPTION_RECORD and a machine frame, and the program continues in our msvcrt's
//! KiUserExceptionDispatcher (apps/msvcrt/src/seh.rs), which looks for a __try/__except,
//! a C++ catch or a vectored handler. Nothing handles it: the dispatcher asks the kernel
//! to stop the program (LzExceptionExit), as before. Programs without our msvcrt
//! loaded are stopped right away, as before.

use super::with_process;

/// What the fault entry code saved (see interrupts.rs `user_fault_common`), lowest first.
#[repr(C)]
pub struct Regs {
    pub fx: [u8; 512],
    pub r15: u64,
    pub r14: u64,
    pub r13: u64,
    pub r12: u64,
    pub r11: u64,
    pub r10: u64,
    pub r9: u64,
    pub r8: u64,
    pub rbp: u64,
    pub rdi: u64,
    pub rsi: u64,
    pub rdx: u64,
    pub rcx: u64,
    pub rbx: u64,
    pub rax: u64,
    pub vector: u64,
    pub error: u64,
    pub rip: u64,
    pub cs: u64,
    pub rflags: u64,
    pub rsp: u64,
    pub ss: u64,
}

const CONTEXT_SIZE: u64 = 0x4D0;
const RECORD_SIZE: u64 = 0x98;

/// A fault in user mode. Returns to resume the program (at its handler, or after a
/// page came back from swap); stops the program otherwise.
pub extern "sysv64" fn user_fault(r: &mut Regs) {
    let addr = x86_64::registers::control::Cr2::read_raw();
    if r.vector == 14 && r.error & 1 == 0 && super::is_app_address(addr) {
        // A page moved out to the swap file: bring it back and go on.
        let pml4 = x86_64::registers::control::Cr3::read().0.start_address().as_u64();
        if crate::memory::paging::fill_zero(pml4, addr) {
            return; // memory it has but never touched so far
        }
        x86_64::instructions::interrupts::enable();
        let ok = crate::swap::swap_in(pml4, addr);
        x86_64::instructions::interrupts::disable();
        if ok {
            return;
        }
    }
    if r.vector == 14 && !super::is_app_address(addr) && crate::nt::lock::mine() != crate::nt::lock::Lock::None {
        // (Bit 0: the processor found the page there and refused it.)
        crate::cprint!(crate::framebuffer::colors::DIM, "[lock] a locked program reached for memory that isn't its own at {addr:#x} ({})\n", if r.error & 1 == 0 { "hidden from it" } else { "in its tables" });
    }
    if r.vector == 1 {
        r.rflags &= !0x100; // one step, one exception
    }
    let (what, code, info): (&str, u32, [u64; 2]) = match r.vector {
        1 => ("single step", 0x8000_0004, [0, 0]),
        4 => ("overflow", 0xC000_0095, [0, 0]),
        5 => ("bounds exceeded", 0xC000_008C, [0, 0]),
        7 => ("processor feature not available", 0xC000_001D, [0, 0]),
        11 | 12 => ("stack or segment fault", 0xC000_0005, [0, u64::MAX]),
        16 | 19 => ("floating point error", 0xC000_0090, [0, 0]),
        17 => ("misaligned memory access", 0x8000_0002, [0, 0]),
        0 => ("divide by zero", 0xC000_0094, [0, 0]),
        6 => ("invalid instruction", 0xC000_001D, [0, 0]),
        13 => ("protection fault", 0xC000_0005, [0, u64::MAX]),
        _ => {
            let kind = if r.error & 0x10 != 0 { 8 } else if r.error & 2 != 0 { 1 } else { 0 };
            ("memory access violation", 0xC000_0005, [kind, addr])
        }
    };
    if !to_program(r, code, &info) {
        x86_64::instructions::interrupts::enable();
        let detail = if r.vector == 14 {
            let access = match info[0] {
                8 => "running code at",
                1 => "writing to",
                _ => "reading from",
            };
            alloc::format!(", {access} {addr:#x}")
        } else if r.vector == 13 {
            alloc::format!(" (code {:#x})", r.error)
        } else {
            alloc::string::String::new()
        };
        super::fault(what, r.rip, format_args!("{detail}"));
    }
}

/// Set the program up to run its exception dispatcher. False if it has none (or its
/// stack can't take the records).
fn to_program(r: &mut Regs, code: u32, info: &[u64; 2]) -> bool {
    // Wine programs (NT system calls): the 64-bit ntdll's dispatcher, in Wine's layout.
    // For a fault in 32-bit code wow64 moves it to the program's own 32-bit handlers.
    if r.cs == u64::from(crate::gdt::USER_CODE32) {
        // A fault in 32-bit code: straight to the program's 32-bit dispatcher, as
        // wow64's Wow64PassExceptionToGuest would do. (Going through the 64-bit one
        // fails in Wine 9: unwinding wow64's cpu_simulate uses rbp, which holds the
        // 32-bit program's ebp at this point.)
        let at = crate::nt::with_nt(|p| p.wow.map(|w| w.exc_dispatcher32)).flatten().unwrap_or(0);
        return at != 0 && !(at..at + 0x40).contains(&r.rip) && to_wow_program(r, code, info, at);
    }
    if let Some(at) = crate::nt::with_nt(|p| p.exc_dispatcher) {
        return at != 0 && !(at..at + 0x40).contains(&r.rip) && to_nt_program(r, code, info, at);
    }
    let Some(Some(dispatcher)) = with_process(|p| {
        let m = p.modules.iter().find(|m| m.name == "msvcrt.dll")?;
        let at = *m.exports.get("KiUserExceptionDispatcher")?;
        // A fault inside the dispatcher itself would only loop.
        if (at..at + 0x40).contains(&r.rip) {
            return None;
        }
        Some(at)
    }) else {
        return false;
    };
    let mut buf = context_bytes(r);
    let frame_size = CONTEXT_SIZE + RECORD_SIZE + 40;
    buf.resize(frame_size as usize, 0);
    let new_rsp = (r.rsp.wrapping_sub(128 + frame_size)) & !15;
    if !super::is_app_address(new_rsp) {
        return false;
    }
    fn put_at(buf: &mut [u8], off: usize, v: u64) {
        buf[off..off + 8].copy_from_slice(&v.to_le_bytes());
    }
    macro_rules! put {
        ($o:expr, $v:expr) => {
            put_at(&mut buf, $o, $v)
        };
    }
    // EXCEPTION_RECORD
    let rec = CONTEXT_SIZE as usize;
    put!(rec, code as u64); // code, flags 0
    put!(rec + 0x10, r.rip);
    put!(rec + 0x18, 2);
    put!(rec + 0x20, info[0]);
    put!(rec + 0x28, info[1]);
    // Machine frame for unwinding back out of the dispatcher: rip cs rflags rsp ss.
    let mf = (CONTEXT_SIZE + RECORD_SIZE) as usize;
    put!(mf, r.rip);
    put!(mf + 8, r.cs);
    put!(mf + 16, r.rflags);
    put!(mf + 24, r.rsp);
    put!(mf + 32, r.ss);
    if !super::write_user(new_rsp, &buf) {
        return false;
    }
    r.rsp = new_rsp;
    r.rip = dispatcher;
    true
}

/// The fault's registers as a CONTEXT (0x4D0 bytes).
fn context_bytes(r: &Regs) -> alloc::vec::Vec<u8> {
    let mut buf = alloc::vec![0u8; CONTEXT_SIZE as usize];
    let mut put = |o: usize, v: u64| buf[o..o + 8].copy_from_slice(&v.to_le_bytes());
    put(0x30, 0x10_000F | (u64::from(u32::from_le_bytes(r.fx[24..28].try_into().unwrap())) << 32)); // flags, MxCsr
    let fs = if r.cs == u64::from(crate::gdt::USER_CODE32) { u64::from(crate::gdt::USER_FS32) } else { 0x53 };
    put(0x38, r.cs | r.ss << 16 | r.ss << 32 | fs << 48); // cs ds es fs
    put(0x40, r.ss | r.ss << 16 | (r.rflags & 0xFFFF_FFFF) << 32); // gs ss eflags
    let gprs = [r.rax, r.rcx, r.rdx, r.rbx, r.rsp, r.rbp, r.rsi, r.rdi, r.r8, r.r9, r.r10, r.r11, r.r12, r.r13, r.r14, r.r15, r.rip];
    for (i, v) in gprs.iter().enumerate() {
        put(0x78 + 8 * i, *v);
    }
    buf[0x100..0x300].copy_from_slice(&r.fx);
    buf
}

/// Wine's exc_stack_layout (CONTEXT, CONTEXT_EX, record, machine frame; 0x700 bytes,
/// 64-byte aligned) below the faulting stack, then on into KiUserExceptionDispatcher.
fn to_nt_program(r: &mut Regs, code: u32, info: &[u64; 2], dispatcher: u64) -> bool {
    crate::nt::note_exception(code, r.rip, &alloc::format!(", address {:#x}, rsp {:#x}, rcx {:#x}, rsi {:#x}, rdi {:#x}, tid {}", info[1], r.rsp, r.rcx, r.rsi, r.rdi, crate::sched::current_id()));
    let rsp = r.rsp & !15;
    let Some(stack) = rsp.checked_sub(0x700).map(|s| s & !63) else { return false };
    if !super::is_app_address(stack) {
        return false;
    }
    let mut b = context_bytes(r);
    b.resize(0x5C0, 0);
    let put32 = |b: &mut [u8], o: usize, v: u32| b[o..o + 4].copy_from_slice(&v.to_le_bytes());
    let put64 = |b: &mut [u8], o: usize, v: u64| b[o..o + 8].copy_from_slice(&v.to_le_bytes());
    // CONTEXT_EX: All and Legacy = {-0x4d0, length}, no XSTATE.
    put32(&mut b, 0x4D0, (-0x4D0i32) as u32);
    put32(&mut b, 0x4D4, 0x4D0 + 24);
    put32(&mut b, 0x4D8, (-0x4D0i32) as u32);
    put32(&mut b, 0x4DC, 0x4D0);
    put32(&mut b, 0x4E4, 25);
    let rec = 0x4F0;
    put64(&mut b, rec, code as u64);
    put64(&mut b, rec + 0x10, r.rip);
    put64(&mut b, rec + 0x18, 2);
    put64(&mut b, rec + 0x20, info[0]);
    put64(&mut b, rec + 0x28, info[1]);
    put64(&mut b, 0x590, r.rip);
    put64(&mut b, 0x598, u64::from(crate::gdt::USER_CODE));
    put64(&mut b, 0x5A0, r.rflags);
    put64(&mut b, 0x5A8, r.rsp);
    put64(&mut b, 0x5B0, r.ss);
    if !super::write_user(stack, &b) {
        return false;
    }
    r.rsp = stack;
    r.rip = dispatcher;
    // The dispatcher is 64-bit code, even when the fault was in 32-bit code.
    r.cs = u64::from(crate::gdt::USER_CODE);
    r.rflags &= !0x100 & !0x400; // no single step, direction up
    true
}

/// Wow64's exc_stack_layout32 on the 32-bit stack: rec_ptr, context_ptr, EXCEPTION_RECORD32
/// (0x08), I386_CONTEXT (0x58), CONTEXT_EX32 (0x324); 0x4C0 bytes. Then on in 32-bit mode
/// at the 32-bit ntdll's KiUserExceptionDispatcher.
fn to_wow_program(r: &mut Regs, code: u32, info: &[u64; 2], dispatcher: u64) -> bool {
    let esp = r.rsp & 0xFFFF_FFFC;
    let Some(stack) = esp.checked_sub(0x4C0) else { return false };
    if !super::is_app_address(stack) {
        return false;
    }
    let mut b = alloc::vec![0u8; 0x4C0];
    let put = |b: &mut [u8], o: usize, v: u32| b[o..o + 4].copy_from_slice(&v.to_le_bytes());
    put(&mut b, 0, (stack + 8) as u32);
    put(&mut b, 4, (stack + 0x58) as u32);
    // EXCEPTION_RECORD32
    put(&mut b, 8, code);
    put(&mut b, 8 + 0xC, r.rip as u32);
    put(&mut b, 8 + 0x10, 2);
    put(&mut b, 8 + 0x14, info[0] as u32);
    put(&mut b, 8 + 0x18, info[1] as u32);
    // I386_CONTEXT (CONTEXT_I386_ALL)
    let c = 0x58;
    put(&mut b, c, 0x1_003F);
    // FloatSave from the FXSAVE area: control, status, tag (abridged), error offsets.
    let fx = &r.fx;
    put(&mut b, c + 0x1C, u32::from(u16::from_le_bytes([fx[0], fx[1]])) | 0xFFFF_0000);
    put(&mut b, c + 0x20, u32::from(u16::from_le_bytes([fx[2], fx[3]])) | 0xFFFF_0000);
    put(&mut b, c + 0x24, if fx[4] == 0 { 0xFFFF_FFFF } else { 0xFFFF_0000 });
    let data = u32::from(crate::gdt::USER_DATA);
    put(&mut b, c + 0x8C, data); // gs
    put(&mut b, c + 0x90, u32::from(crate::gdt::USER_FS32));
    put(&mut b, c + 0x94, data);
    put(&mut b, c + 0x98, data);
    let regs = [r.rdi, r.rsi, r.rbx, r.rdx, r.rcx, r.rax, r.rbp, r.rip];
    for (i, v) in regs.iter().enumerate() {
        put(&mut b, c + 0x9C + 4 * i, *v as u32);
    }
    put(&mut b, c + 0xBC, r.cs as u32);
    put(&mut b, c + 0xC0, r.rflags as u32);
    put(&mut b, c + 0xC4, r.rsp as u32);
    put(&mut b, c + 0xC8, data);
    b[c + 0xCC..c + 0xCC + 512].copy_from_slice(&r.fx);
    // CONTEXT_EX32: All, Legacy = {-0x2cc, length}; no XState.
    let x = 0x324;
    put(&mut b, x, (-0x2CCi32) as u32);
    put(&mut b, x + 4, 0x2CC + 24);
    put(&mut b, x + 8, (-0x2CCi32) as u32);
    put(&mut b, x + 12, 0x2CC);
    put(&mut b, x + 16, 25);
    if !super::write_user(stack, &b) {
        return false;
    }
    r.rsp = stack;
    r.rip = dispatcher;
    r.rflags &= !(0x100 | 0x400 | 0x40000);
    true
}
