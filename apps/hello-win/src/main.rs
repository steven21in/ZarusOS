//! hello.exe: a small Windows console program, built from source with Rust (no Visual
//! Studio, no Microsoft libraries), used to test Zarus OS's Windows support.
//!
//! It only uses kernel32: console output, the command line, the process heap, the clock
//! and ExitProcess. `hello crash` / `kernel` / `code` / `missing` misbehave on purpose
//! (write to memory it doesn't own, read the kernel, overwrite its own code, call a
//! function the OS doesn't have) to check that only the program is stopped.
//!
//! Build: cargo build --release   (in this folder), then copy
//! target/x86_64-pc-windows-msvc/release/hello.exe to apps/bin/hello.exe

#![no_std]
#![no_main]

use core::ffi::c_void;

type Handle = *mut c_void;

#[link(name = "kernel32", kind = "raw-dylib")]
unsafe extern "system" {
    fn GetStdHandle(which: u32) -> Handle;
    fn WriteFile(h: Handle, buf: *const u8, len: u32, written: *mut u32, overlapped: *mut c_void) -> i32;
    fn GetCommandLineA() -> *const u8;
    fn GetProcessHeap() -> Handle;
    fn HeapAlloc(heap: Handle, flags: u32, size: usize) -> *mut u8;
    fn HeapFree(heap: Handle, flags: u32, mem: *mut u8) -> i32;
    fn GetTickCount64() -> u64;
    fn GetCurrentProcessId() -> u32;
    fn ExitProcess(code: u32) -> !;
    fn Beep(freq: u32, ms: u32) -> i32; // not in Zarus OS yet: tests the "missing function" path
}

const STD_OUTPUT_HANDLE: u32 = -11i32 as u32;

fn out(s: &[u8]) {
    let mut written = 0;
    unsafe { WriteFile(GetStdHandle(STD_OUTPUT_HANDLE), s.as_ptr(), s.len() as u32, &mut written, core::ptr::null_mut()) };
}

fn out_num(mut n: u64) {
    let mut buf = [0u8; 20];
    let mut i = buf.len();
    loop {
        i -= 1;
        buf[i] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    out(&buf[i..]);
}

fn cstr<'a>(p: *const u8) -> &'a [u8] {
    let mut n = 0;
    unsafe {
        while p.add(n).read_volatile() != 0 {
            n += 1;
        }
        core::slice::from_raw_parts(p, n)
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn start() -> ! {
    out(b"Hello from a Windows program!\r\n");
    let cmd = cstr(unsafe { GetCommandLineA() });
    out(b"  command line: ");
    out(cmd);
    out(b"\r\n  process id:   ");
    out_num(unsafe { GetCurrentProcessId() } as u64);
    out(b"\r\n  uptime:       ");
    out_num(unsafe { GetTickCount64() });
    out(b" ms\r\n");

    // The heap: fill 64 KiB, add it up, give it back.
    let heap = unsafe { GetProcessHeap() };
    let size = 64 * 1024;
    let mem = unsafe { HeapAlloc(heap, 0, size) };
    if mem.is_null() {
        out(b"  heap:         HeapAlloc failed\r\n");
        unsafe { ExitProcess(2) };
    }
    let mut sum: u64 = 0;
    for i in 0..size {
        unsafe { mem.add(i).write_volatile(i as u8) };
    }
    for i in 0..size {
        sum += unsafe { mem.add(i).read_volatile() } as u64;
    }
    unsafe { HeapFree(heap, 0, mem) };
    out(b"  heap:         64 KiB written and read back, sum ");
    out_num(sum);
    out(if sum == 8_355_840 { b" (correct)\r\n" } else { b" (WRONG)\r\n" });

    let args = cmd.split(|&b| b == b' ').skip(1).find(|w| !w.is_empty());
    match args {
        Some(b"crash") => {
            out(b"  now writing to memory this program doesn't own...\r\n");
            unsafe { (0x1000 as *mut u64).write_volatile(42) };
        }
        Some(b"kernel") => {
            out(b"  now trying to read the OS kernel's memory...\r\n");
            let v = unsafe { (0xFFFF_9000_0000_0000u64 as *const u64).read_volatile() };
            out_num(v);
        }
        Some(b"code") => {
            out(b"  now trying to overwrite this program's own code...\r\n");
            unsafe { (start as *const () as *mut u8).write_volatile(0xC3) };
        }
        Some(b"missing") => {
            out(b"  now calling Beep, which Zarus OS doesn't have yet...\r\n");
            unsafe { Beep(440, 100) };
        }
        Some(b"spin") => {
            // Busy for 2 s in user mode: the OS must keep running (timer interrupts
            // arrive while the program runs, and switch threads).
            let until = unsafe { GetTickCount64() } + 2000;
            let mut rounds: u64 = 0;
            while unsafe { GetTickCount64() } < until {
                for _ in 0..100_000 {
                    rounds = core::hint::black_box(rounds + 1);
                }
            }
            out(b"  spun for 2 s in user mode, rounds: ");
            out_num(rounds);
            out(b"\r\n");
        }
        _ => {}
    }
    if args.is_some_and(|a| a == b"crash" || a == b"kernel" || a == b"code" || a == b"missing") {
        out(b"  still alive?! (that should have been stopped)\r\n");
        unsafe { ExitProcess(1) };
    }
    unsafe { ExitProcess(0) }
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    out(b"hello.exe panicked\r\n");
    unsafe { ExitProcess(3) }
}
