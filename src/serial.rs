//! Minimal 16550 UART driver on COM1 (I/O port 0x3F8).
//!
//! QEMU exposes COM1, which makes it our main debug channel during development.
//! The Surface Go has no legacy serial port: there the port reads back 0xFF, which
//! looks like "transmitter empty", so writes are silently dropped and never hang.

use core::fmt;
use spin::Mutex;
use x86_64::instructions::port::Port;

const COM1: u16 = 0x3F8;

pub struct Serial {
    data: Port<u8>,
    line_status: Port<u8>,
}

impl Serial {
    const fn new(base: u16) -> Self {
        Self { data: Port::new(base), line_status: Port::new(base + 5) }
    }

    fn init(&mut self) {
        let base = COM1;
        // SAFETY: standard 16550 programming sequence on the COM1 ports.
        unsafe {
            Port::<u8>::new(base + 1).write(0x00); // disable UART interrupts
            Port::<u8>::new(base + 3).write(0x80); // DLAB on to set the baud divisor
            Port::<u8>::new(base).write(0x01); // divisor 1 = 115200 baud
            Port::<u8>::new(base + 1).write(0x00);
            Port::<u8>::new(base + 3).write(0x03); // 8 data bits, no parity, 1 stop bit
            Port::<u8>::new(base + 2).write(0xC7); // enable and clear FIFOs
            Port::<u8>::new(base + 4).write(0x03); // DTR + RTS
        }
    }

    fn write_byte(&mut self, byte: u8) {
        // Wait (bounded) for the transmit holding register to be empty.
        for _ in 0..100_000 {
            // SAFETY: reading the line status register has no side effects.
            if unsafe { self.line_status.read() } & 0x20 != 0 {
                break;
            }
            core::hint::spin_loop();
        }
        // SAFETY: writing a byte to the data register transmits it.
        unsafe { self.data.write(byte) };
    }
}

impl fmt::Write for Serial {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        crate::net::log_text(s);
        for byte in s.bytes() {
            if byte == b'\n' {
                self.write_byte(b'\r');
            }
            self.write_byte(byte);
        }
        Ok(())
    }
}

pub static SERIAL: Mutex<Serial> = Mutex::new(Serial::new(COM1));

pub fn init() {
    SERIAL.lock().init();
}

/// Used by the crash screens, where the lock might be held by the code that crashed.
pub fn force_unlock() {
    // SAFETY: only called on the way to halting the machine; nothing else runs after us.
    unsafe { SERIAL.force_unlock() };
}
