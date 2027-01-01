//! The crash screen shown for kernel panics and fatal CPU exceptions.

use crate::framebuffer::{self, colors};
use core::fmt::{self, Write};

/// The system has crashed (one processor shows the crash screen).
pub static CRASHED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// Paint the crash screen, print `title` and `details`, and halt forever.
pub fn crash(title: &str, details: fmt::Arguments) -> ! {
    x86_64::instructions::interrupts::disable();
    CRASHED.store(true, core::sync::atomic::Ordering::SeqCst);
    // Whatever crashed may have been holding these locks.
    crate::serial::force_unlock();
    framebuffer::force_unlock();

    let _ = writeln!(crate::serial::SERIAL.lock(), "\n*** {title} ***\n{details}");
    // First where the next start finds it: painting may hang, if the graphics chip has.
    crate::blackbox::keep_text(format_args!("{title}\n{details}\n"));
    let trial = crate::safeupdate::on_trial();
    let watched = crate::blackbox::watching();
    framebuffer::with_console(|c| {
        c.crash_screen();
        c.clear(colors::CRASH_BG);
        c.set_color(colors::TEXT);
        c.set_bold(true);
        let _ = writeln!(c, ":(  {title}\n");
        c.set_bold(false);
        let _ = writeln!(c, "{details}\n");
        c.set_color(colors::WARN);
        let _ = writeln!(c, "{}", if trial { "This new version didn't start properly. Restarting..." } else if watched { "The system has stopped. It restarts by itself in about half a minute." } else { "The system has stopped. Hold the power button for 10 seconds to restart." });
    });
    // Tell the PC too (its log keeps it), if the network isn't what crashed.
    crate::net::crash_report(&alloc::format!("\n*** {title} ***\n{details}\n"));
    if trial {
        // Not proven to work yet: the starter tries again or goes back to the old version.
        crate::time::busy_wait_us(4_000_000);
        crate::power::reset_now();
    }
    halt_forever()
}

pub fn halt_forever() -> ! {
    loop {
        x86_64::instructions::interrupts::disable();
        x86_64::instructions::hlt();
    }
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    // The message first: if anything below fails, the reason is still in the log.
    crate::serial::force_unlock();
    let _ = writeln!(crate::serial::SERIAL.lock(), "\n*** Kernel panic ***\n{info}");
    lz_stack_hints();
    crate::drivers::contain(info);
    crash("Kernel panic", format_args!("{info}"))
}

/// Code addresses found on the stack (likely return addresses), for finding where a
/// panic came from with the build's kernel.pdb: `llvm-symbolizer --obj=kernel.pdb`
/// with address - anchor + the anchor's address in the .pdb (`lz_stack_hints`).
#[inline(never)]
#[unsafe(no_mangle)]
pub extern "C" fn lz_stack_hints() {
    let anchor = lz_stack_hints as *const () as usize;
    let rsp: usize;
    // SAFETY: reading the stack pointer.
    unsafe { core::arch::asm!("mov {}, rsp", out(reg) rsp) };
    let mut line = alloc::string::String::new();
    let mut n = 0;
    return_addresses(rsp, |v| {
        let _ = write!(line, " {:+x}", v as isize - anchor as isize);
        n += 1;
        n < 24
    });
    let _ = writeln!(crate::serial::SERIAL.lock(), "stack (relative to lz_stack_hints):{line}");
}

/// Where the kernel's image starts in memory, and where its code starts and ends.
pub fn code() -> (usize, usize, usize) {
    unsafe extern "C" {
        /// The linker's name for the start of the image (its PE header).
        #[link_name = "__ImageBase"]
        static BASE: u8;
    }
    let base = &raw const BASE as usize;
    // SAFETY: the image's own header: its offset at 0x3C, then the code's size and place.
    unsafe {
        let opt = base + ((base + 0x3C) as *const u32).read_unaligned() as usize + 24;
        let from = base + ((opt + 20) as *const u32).read_unaligned() as usize;
        (base, from, from + ((opt + 4) as *const u32).read_unaligned() as usize)
    }
}

/// Hand `f` what looks like return addresses into the kernel on the stack at `rsp`, from
/// the innermost on, until it says false.
pub fn return_addresses(rsp: usize, mut f: impl FnMut(usize) -> bool) {
    let (_, from, to) = code();
    // Up to 8 KiB, but never past the end of the mapped stack: the page above a
    // stack's top can be the next stack's guard page (reading it faulted on 2026-12-22,
    // which hid the real panic behind a Page Fault screen).
    let mut mapped_to = (rsp & !0xfff) + 0x1000;
    for i in 0..1024 {
        let at = rsp + i * 8;
        if at >= mapped_to {
            if crate::memory::paging::translate_nowait(at as u64).is_none() {
                break;
            }
            mapped_to += 0x1000;
        }
        // SAFETY: `at` is on a mapped page of a stack in use.
        let v = unsafe { core::ptr::read_volatile(at as *const usize) };
        if v > from && v < to && !f(v) {
            break;
        }
    }
}
