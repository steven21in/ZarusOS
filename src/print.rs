//! `print!` / `println!`. Everything goes to the serial port (and so to the PC's log).
//! On the Surface itself, what a command typed in the Terminal prints shows there
//! (term.rs); everything else is a system message and goes to the System Log (syslog.rs).

use crate::framebuffer::{Color, colors};
use core::fmt::{self, Write};

/// Send text where it belongs. Interrupts are off: never take these locks with
/// interrupts enabled, or an interrupt handler that prints could deadlock against the
/// code it interrupted.
fn emit(color: Option<Color>, args: fmt::Arguments) {
    if crate::term::speaking() {
        // Output on its way into a pipe or a file isn't shown or logged anywhere.
        if !crate::term::capture(args) {
            let _ = crate::serial::SERIAL.lock().write_fmt(args);
            crate::term::write(color, &alloc::format!("{args}"));
        }
        return;
    }
    let _ = crate::serial::SERIAL.lock().write_fmt(args);
    if crate::term::is_open() {
        crate::syslog::add(color, &alloc::format!("{args}"));
        return;
    }
    // Still starting up: on the screen too (behind the start-up picture), and in the
    // log once there is a heap to keep it in.
    crate::framebuffer::with_console(|c| {
        c.set_color(color.unwrap_or(colors::TEXT));
        let _ = c.write_fmt(args);
        c.set_color(colors::TEXT);
    });
    if crate::syslog::ready() {
        crate::syslog::add(color, &alloc::format!("{args}"));
    }
}

#[doc(hidden)]
pub fn _print(args: fmt::Arguments) {
    x86_64::instructions::interrupts::without_interrupts(|| emit(None, args));
}

#[macro_export]
macro_rules! print {
    ($($arg:tt)*) => ($crate::print::_print(format_args!($($arg)*)));
}

#[macro_export]
macro_rules! println {
    () => ($crate::print!("\n"));
    ($($arg:tt)*) => ($crate::print!("{}\n", format_args!($($arg)*)));
}

/// Print `tag` in `tag_color` followed by `args` in the normal colour, as one unit,
/// so lines printed by different CPU cores at the same moment never get mixed up.
#[doc(hidden)]
pub fn _print_colored(tag_color: Color, tag: &str, args: fmt::Arguments) {
    x86_64::instructions::interrupts::without_interrupts(|| {
        emit(Some(tag_color), format_args!("{tag}"));
        emit(None, args);
    });
}

#[doc(hidden)]
pub fn _print_in(color: Color, args: fmt::Arguments) {
    x86_64::instructions::interrupts::without_interrupts(|| emit(Some(color), args));
}

/// Print in a colour, then switch back to the normal text colour.
#[macro_export]
macro_rules! cprint {
    ($color:expr, $($arg:tt)*) => {
        $crate::print::_print_in($color, format_args!($($arg)*))
    };
}

/// `tagged!(color, "[ ok ] ", "rest of line {}", x)` prints one whole line atomically.
#[macro_export]
macro_rules! tagged {
    ($color:expr, $tag:expr, $($arg:tt)*) => {
        $crate::print::_print_colored($color, $tag, format_args!("{}\n", format_args!($($arg)*)))
    };
}

/// Write a line to the serial port only (debug detail that would clutter the screen).
#[macro_export]
macro_rules! serial_log {
    ($($arg:tt)*) => {{
        use core::fmt::Write as _;
        x86_64::instructions::interrupts::without_interrupts(|| {
            let _ = writeln!($crate::serial::SERIAL.lock(), $($arg)*);
        });
    }};
}
