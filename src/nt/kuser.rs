//! KUSER_SHARED_DATA: the read-only page every Windows program finds at 0x7FFE0000
//! (clock, version, processor features), and the page after it, which tells Wine's
//! ntdll where system calls go. One copy for all programs, mapped into each.

use core::sync::atomic::{AtomicU64, Ordering};

static PAGES: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];

/// Where ntdll's system-call stubs jump (KUSER+0x1010) and where its unix calls go
/// (KUSER+0x1020): the second page holds these tiny pieces of code.
pub const SYSCALL_STUB: u64 = crate::memory::paging::KUSER_SHARED_DATA + 0x1010;
pub const UNIX_CALL_STUB: u64 = crate::memory::paging::KUSER_SHARED_DATA + 0x1020;
/// rax value our unix-call stub passes (ntdll's own system calls are numbered below).
pub const UNIX_CALL: u64 = 0xFFFF_0000;
/// Where the scheduler sends a thread of an NT program that is being ended
/// (user::before_resume): mov eax, KILLED; int 0x2e; ud2.
pub const KILL_STUB: u64 = crate::memory::paging::KUSER_SHARED_DATA + 0x1030;
/// NtQueryPerformanceCounter without a system call: Chromium's threads look at the clock
/// many thousand times a second. ntdll's own is made to jump here (process.rs).
pub const CLOCK_STUB: u64 = crate::memory::paging::KUSER_SHARED_DATA + 0x1040;
/// ... with these two (time::ticks_scale).
const CLOCK_SCALE: u64 = 0x80;
/// `mov eax, CLOCK_STUB; jmp rax`
pub const CLOCK_JUMP: [u8; 7] = {
    let a = (CLOCK_STUB as u32).to_le_bytes();
    [0xB8, a[0], a[1], a[2], a[3], 0xFF, 0xE0]
};
/// win32u.dll (our build of Wine's) tells us where NtCallbackReturn should land.
pub const SET_CALLBACK_LANDING: u64 = 0xFFFF_0003;
/// ... and where its in-process window server takes requests (wine_server_call).
pub const SET_SERVER_ENTRY: u64 = 0xFFFF_0004;
/// win32u.dll's wine_server_call32: server requests from a 32-bit user32 (WoW64).
pub const SET_SERVER_ENTRY32: u64 = 0xFFFF_0005;
/// win32u.dll's lz_unix_half(dll, code, args): the Linux halves of other Wine DLLs it carries.
pub const SET_UNIX_HALVES: u64 = 0xFFFF_0006;
/// LzGui* window calls for win32u.dll's display driver: this + index in gui::FUNCS.
pub const GUI_CALLS: u64 = 0xFFFF_0100;
pub const KILLED: u64 = 0xFFFF_0001;

/// 100 ns units since 1601 for 2026-01-01 (no battery clock read yet: as kernel32 does).

fn w32(page: u64, off: usize, v: u32) {
    // SAFETY: our own frame, identity mapped.
    unsafe { ((page + off as u64) as *mut u32).write_volatile(v) }
}

/// The two frames, made on first use.
pub fn frames() -> Option<[u64; 2]> {
    if PAGES[0].load(Ordering::Acquire) == 0 {
        let a = crate::memory::frames::alloc_frame()?;
        let b = crate::memory::frames::alloc_frame()?;
        for f in [a, b] {
            // SAFETY: fresh frames, identity mapped.
            unsafe { core::ptr::write_bytes(f as *mut u8, 0, 4096) };
        }
        fill(a);
        // Page 2: [0] = address of the system-call stub; code at +0x10 and +0x20.
        unsafe {
            (b as *mut u64).write(SYSCALL_STUB);
            let code: [u8; 3] = [0xCD, super::NT_VECTOR, 0xC3]; // int 0x2e; ret
            core::ptr::copy_nonoverlapping(code.as_ptr(), (b + 0x10) as *mut u8, 3);
            // mov r10, rcx; mov eax, UNIX_CALL; int 0x2e; ret
            let code: [u8; 13] = [0x4C, 0x8B, 0xD1, 0xB8, 0x00, 0x00, 0xFF, 0xFF, 0xCD, super::NT_VECTOR, 0xC3, 0x90, 0x90];
            core::ptr::copy_nonoverlapping(code.as_ptr(), (b + 0x20) as *mut u8, 13);
            let code: [u8; 9] = [0xB8, 0x01, 0x00, 0xFF, 0xFF, 0xCD, super::NT_VECTOR, 0x0F, 0x0B];
            core::ptr::copy_nonoverlapping(code.as_ptr(), (b + 0x30) as *mut u8, 9);
            let code: [u8; 50] = [
                0x49, 0x89, 0xD0, // mov r8, rdx
                0x0F, 0xAE, 0xE8, // lfence (not read ahead of time)
                0x0F, 0x31, // rdtsc
                0x48, 0xC1, 0xE2, 0x20, // shl rdx, 32
                0x48, 0x09, 0xD0, // or rax, rdx
                0x48, 0x2B, 0x04, 0x25, 0x80, 0x10, 0xFE, 0x7F, // sub rax, [the start]
                0x48, 0xF7, 0x24, 0x25, 0x88, 0x10, 0xFE, 0x7F, // mul qword [the scale]
                0x48, 0x89, 0x11, // mov [rcx], rdx
                0x31, 0xC0, // xor eax, eax
                0x4D, 0x85, 0xC0, // test r8, r8
                0x74, 0x07, // jz +7
                0x49, 0xC7, 0x00, 0x80, 0x96, 0x98, 0x00, // mov qword [r8], 10000000
                0xC3, 0x90, // ret
            ];
            core::ptr::copy_nonoverlapping(code.as_ptr(), (b + 0x40) as *mut u8, code.len());
            let (start, scale) = crate::time::ticks_scale();
            ((b + CLOCK_SCALE) as *mut [u64; 2]).write([start, scale]);
        }
        if PAGES[0].compare_exchange(0, a, Ordering::AcqRel, Ordering::Acquire).is_err() {
            crate::memory::frames::FRAMES.lock().free(a);
            crate::memory::frames::FRAMES.lock().free(b);
        } else {
            PAGES[1].store(b, Ordering::Release);
        }
    }
    while PAGES[1].load(Ordering::Acquire) == 0 {
        core::hint::spin_loop();
    }
    Some([PAGES[0].load(Ordering::Acquire), PAGES[1].load(Ordering::Acquire)])
}

fn fill(p: u64) {
    w32(p, 0x004, 0x0FA0_0000); // TickCountMultiplier
    w32(p, 0x02C, 0x8664_8664); // ImageNumberLow / High
    // NtSystemRoot "C:\windows"
    for (i, c) in "C:\\windows".encode_utf16().enumerate() {
        unsafe { ((p + 0x30 + 2 * i as u64) as *mut u16).write(c) };
    }
    w32(p, 0x240, 2); // TimeZoneId: unknown
    w32(p, 0x260, 19045); // NtBuildNumber
    w32(p, 0x264, 1); // NtProductType: workstation
    unsafe { ((p + 0x268) as *mut u8).write(1) }; // ProductTypeIsValid
    w32(p, 0x26C, 10); // NtMajorVersion
    w32(p, 0x270, 0); // NtMinorVersion
    // ProcessorFeatures[]: what the CPU has (PF_* indexes).
    let l1 = core::arch::x86_64::__cpuid(1);
    let l7 = core::arch::x86_64::__cpuid_count(7, 0);
    let set = |i: usize, on: bool| unsafe { ((p + 0x274 + i as u64) as *mut u8).write(on as u8) };
    set(2, true); // COMPARE_EXCHANGE_DOUBLE
    set(3, true); // MMX
    set(6, l1.edx & (1 << 25) != 0); // XMMI (SSE)
    set(8, true); // RDTSC
    set(9, true); // PAE
    set(10, l1.edx & (1 << 26) != 0); // XMMI64 (SSE2)
    set(12, true); // NX
    set(13, l1.ecx & 1 != 0); // SSE3
    set(14, l1.ecx & (1 << 13) != 0); // COMPARE_EXCHANGE128
    set(17, l1.ecx & (1 << 27) != 0); // XSAVE_ENABLED
    set(20, true); // SECOND_LEVEL_ADDRESS_TRANSLATION
    set(23, true); // FASTFAIL_AVAILABLE
    set(28, l1.ecx & (1 << 30) != 0); // RDRAND
    set(36, l1.ecx & (1 << 9) != 0); // SSSE3
    set(37, l1.ecx & (1 << 19) != 0); // SSE4_1
    set(38, l1.ecx & (1 << 20) != 0); // SSE4_2
    set(39, false); // AVX: we don't save AVX state on thread switches
    set(40, false); // AVX2
    let _ = l7;
    w32(p, 0x2D0, 0); // KdDebuggerEnabled etc.
    w32(p, 0x2E8, (crate::memory::frames::total_ram() / 4096) as u32); // NumberOfPhysicalPages
    w32(p, 0x308, 1); // SystemCall: use the call through 0x7FFE1000
    w32(p, 0x3C0, crate::smp::online() as u32); // ActiveProcessorCount
    w32(p, 0x3C4, 1); // ActiveGroupCount
    tick_page(p);
}

/// Write a KSYSTEM_TIME (Low, High1, High2) the way readers expect (High2 first).
fn ksystem_time(p: u64, off: usize, v: u64) {
    w32(p, off + 8, (v >> 32) as u32);
    w32(p, off, v as u32);
    w32(p, off + 4, (v >> 32) as u32);
}

fn tick_page(p: u64) {
    let ms = crate::time::uptime_ms();
    ksystem_time(p, 0x008, ms * 10_000); // InterruptTime
    ksystem_time(p, 0x014, crate::time::nt_now()); // SystemTime
    // TickCount: Wine's GetTickCount(64) reads it as milliseconds (ignoring the multiplier).
    ksystem_time(p, 0x320, ms);
    w32(p, 0x000, ms as u32); // TickCountLowDeprecated
}

/// Timer tick (processor 0, or one running a program while that one rests): keep the
/// clock fields current.
pub fn tick() {
    static BUSY: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
    let p = PAGES[0].load(Ordering::Relaxed);
    if p != 0 && !BUSY.swap(true, Ordering::Acquire) {
        tick_page(p);
        BUSY.store(false, Ordering::Release);
    }
}
