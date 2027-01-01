//! Smaller kernel32 / shlwapi functions real programs import (found running jq and
//! other open-source tools). Most answer the way Windows does for a simple program.

use super::win32::{arg, fail, Func};
use super::{read_cstr, with_process, write_u32, write_u64, write_user, Frame};

/// AreFileApisANSI: yes.
fn yes(_: &mut Frame) -> u64 {
    1
}

/// IsProcessorFeaturePresent: what a Kaby Lake (and QEMU's default CPU) has.
fn is_processor_feature_present(f: &mut Frame) -> u64 {
    // 2 MMX, 3 XMMI (SSE), 6 XMMI64 (SSE2), 10 SSE3, 12 NX, 13 SSE3, 17 XSAVE, 20 second-level address translation no, 23 fastfail
    matches!(arg(f, 0), 3 | 6 | 10 | 12 | 13 | 17 | 23) as u64
}

/// GetTimeZoneInformation(*information) -> 0 no summer time there, 1 winter, 2 summer
fn get_time_zone_information(f: &mut Frame) -> u64 {
    let z = crate::zones::windows();
    write_user(arg(f, 0), &z[..172]);
    let now = (crate::time::nt_now() / 10_000_000) as i64 - 11_644_473_600;
    let bias = i32::from_le_bytes(z[..4].try_into().unwrap());
    match z[0x46] {
        0 => 0, // (no month)
        _ => 1 + (crate::zones::ahead(crate::zones::chosen(), now) != -bias) as u64,
    }
}

/// DuplicateHandle(src process, handle, target process, &new, access, inherit, options):
/// the same handle (objects here aren't reference counted).
fn duplicate_handle(f: &mut Frame) -> u64 {
    let (h, out) = (arg(f, 1), arg(f, 3));
    if out != 0 {
        write_u64(out, h);
    }
    1
}

/// GetHandleInformation(handle, &flags): no flags.
fn get_handle_information(f: &mut Frame) -> u64 {
    write_u32(arg(f, 1), 0);
    1
}

/// GetProcessAffinityMask(process, &process mask, &system mask): 4 processors.
fn get_process_affinity_mask(f: &mut Frame) -> u64 {
    let n = crate::smp::online().clamp(1, 64) as u32;
    let mask = if n == 64 { u64::MAX } else { (1u64 << n) - 1 };
    write_u64(arg(f, 1), mask);
    write_u64(arg(f, 2), mask);
    1
}

/// OpenProcess(access, inherit, pid): only the program itself.
fn open_process(f: &mut Frame) -> u64 {
    let me = with_process(|p| p.pid).unwrap_or(0);
    if arg(f, 2) == me { u64::MAX } else { fail(5) } // ERROR_ACCESS_DENIED
}

/// SuspendThread / GetThreadContext / SetThreadContext: not offered (another thread's
/// registers stay private); callers fall back.
fn refuse_thread(_: &mut Frame) -> u64 {
    fail(5);
    u64::MAX
}
fn refuse_bool(_: &mut Frame) -> u64 {
    fail(5)
}

/// RaiseException(code, flags, count, args): no exception dispatch yet, so the program
/// ends with that code, as an unhandled exception would end it.
fn raise_exception(f: &mut Frame) -> u64 {
    let code = arg(f, 0) as u32;
    let prog = with_process(|p| p.name.clone()).unwrap_or_default();
    crate::term::program_note(&alloc::format!("{prog} raised exception {code:#x}, which nothing handled. The app was stopped.\n"));
    super::exit_current(code)
}

/// LzExceptionExit(code, address): our msvcrt's exception dispatcher found no handler.
fn exception_exit(f: &mut Frame) -> u64 {
    let (code, at) = (arg(f, 0) as u32, arg(f, 1));
    let prog = with_process(|p| p.name.clone()).unwrap_or_default();
    let what = match code {
        0xC000_0005 => "a bad memory access",
        0xC000_0094 => "a division by zero",
        0xC000_001D => "an invalid instruction",
        0xC000_00FD => "a stack overflow",
        0x2047_4343 => "a C++ exception",
        0xE06D_7363 => "a C++ exception",
        _ => "an exception",
    };
    crate::term::program_note(&alloc::format!("{prog}: {what} (code {code:#x} at {at:#x}) that nothing in the program handled. The app was stopped; the OS is fine.\n"));
    super::exit_current(code)
}

/// PathIsRelativeA (shlwapi).
fn path_is_relative_a(f: &mut Frame) -> u64 {
    let p = read_cstr(arg(f, 0), 1024).unwrap_or_default();
    let absolute = p.first().is_some_and(|&c| c == b'\\' || c == b'/') || (p.len() >= 2 && p[1] == b':');
    (!absolute) as u64
}

pub const FUNCS: &[(&str, Func)] = &[
    ("AreFileApisANSI", yes),
    ("IsProcessorFeaturePresent", is_processor_feature_present),
    ("GetTimeZoneInformation", get_time_zone_information),
    ("DuplicateHandle", duplicate_handle),
    ("GetHandleInformation", get_handle_information),
    ("GetProcessAffinityMask", get_process_affinity_mask),
    ("SetProcessAffinityMask", yes),
    ("OpenProcess", open_process),
    ("SuspendThread", refuse_thread),
    ("GetThreadContext", refuse_bool),
    ("SetThreadContext", refuse_bool),
    ("RaiseException", raise_exception),
    ("LzExceptionExit", exception_exit),
    ("PathIsRelativeA", path_is_relative_a),
];
