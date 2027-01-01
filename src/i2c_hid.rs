//! HID over I2C: the protocol the Surface Go's touchscreen speaks (Microsoft's
//! "PNP0C50" standard). Polled for now; the GPIO interrupt line comes later.

use crate::hid::{self, Descriptor};
use crate::i2c::{Bus, Error};
use crate::time;
use alloc::vec;
use alloc::vec::Vec;

const OP_RESET: u8 = 0x01;
/// Reports that came one byte late and were put right (shown by `touch`).
pub static REALIGNED: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
/// Whether late reports are realigned (shell: touch late on|off). Off by default:
/// with it on, the owner saw taps land wrong and the finger jump, so those reports
/// may not be whole reports after all; they are counted and dropped instead.
pub static REALIGN: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
/// Late reports seen (realigned or not).
pub static LATE_SEEN: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
const OP_GET_REPORT: u8 = 0x02;
const OP_SET_REPORT: u8 = 0x03;
const OP_SET_POWER: u8 = 0x08;
const REPORT_TYPE_FEATURE: u8 = 0x03;
/// Digitizer usages for the device's mode (Microsoft's touchscreen protocol).
const USAGE_INPUT_MODE: u16 = 0x52;
/// Input Mode value "multi-touch touchscreen" (what Windows and Linux's
/// hid-multitouch set; the panel otherwise may stay in a simpler mode).
pub const INPUT_MODE_TOUCHSCREEN: i32 = 2;

pub struct Device {
    pub addr: u8,
    pub desc_register: u16,
    pub vendor: u16,
    pub product: u16,
    report_desc_len: u16,
    report_desc_reg: u16,
    pub max_input: usize,
    command_reg: u16,
    data_reg: u16,
    pub report: Descriptor,
    pub report_desc_bytes: usize,
}

/// Registers where the HID descriptor is usually found. The real value comes from an
/// ACPI _DSM method, which needs an AML interpreter we don't have yet.
const DESCRIPTOR_REGISTERS: [u16; 4] = [0x0001, 0x0020, 0x0000, 0x0030];

fn u16_at(b: &[u8], i: usize) -> u16 {
    u16::from_le_bytes([b[i], b[i + 1]])
}

pub fn probe(bus: &Bus, addr: u8) -> Result<Device, Error> {
    let mut last = Error::Timeout;
    for reg in DESCRIPTOR_REGISTERS {
        let mut d = [0u8; 30];
        match bus.transfer(addr, &reg.to_le_bytes(), &mut d) {
            Err(e @ Error::NoAck(_)) if reg == DESCRIPTOR_REGISTERS[0] => return Err(e),
            Err(e) => last = e,
            Ok(()) if u16_at(&d, 0) == 30 && u16_at(&d, 2) == 0x0100 => {
                let mut dev = Device {
                    addr,
                    desc_register: reg,
                    report_desc_len: u16_at(&d, 4),
                    report_desc_reg: u16_at(&d, 6),
                    max_input: (u16_at(&d, 10) as usize).clamp(4, 1024),
                    command_reg: u16_at(&d, 16),
                    data_reg: u16_at(&d, 18),
                    vendor: u16_at(&d, 20),
                    product: u16_at(&d, 22),
                    report: Descriptor::default(),
                    report_desc_bytes: 0,
                };
                let mut rd = vec![0u8; dev.report_desc_len as usize];
                bus.transfer(addr, &dev.report_desc_reg.to_le_bytes(), &mut rd)?;
                dev.report = hid::parse(&rd);
                dev.report_desc_bytes = rd.len();
                return Ok(dev);
            }
            Ok(()) => {}
        }
    }
    Err(last)
}

impl Device {
    fn command(&self, bus: &Bus, opcode: u8, low: u8) -> Result<(), Error> {
        let r = self.command_reg.to_le_bytes();
        bus.write(self.addr, &[r[0], r[1], low, opcode])
    }

    /// Power the device on and reset it, so it starts sending input reports.
    pub fn start(&self, bus: &Bus) -> Result<(), Error> {
        // Sleep first: a panel left half-started by an earlier boot (a warm restart)
        // then starts from a known state.
        let _ = self.command(bus, OP_SET_POWER, 1);
        time::busy_wait_us(30_000);
        self.command(bus, OP_SET_POWER, 0)?; // power state ON
        time::busy_wait_us(60_000);
        self.command(bus, OP_RESET, 0)?;
        time::busy_wait_us(150_000);
        // Read away the reset response (a zero-length report).
        let mut buf = vec![0u8; self.max_input];
        let _ = bus.read(self.addr, &mut buf);
        Ok(())
    }

    /// The command bytes that address a report: type + id (ids from 15 take an extra byte).
    fn report_command(&self, opcode: u8, report_id: u8) -> Vec<u8> {
        let r = self.command_reg.to_le_bytes();
        let mut c = vec![r[0], r[1]];
        if report_id < 15 {
            c.push(REPORT_TYPE_FEATURE << 4 | report_id);
            c.push(opcode);
        } else {
            c.push(REPORT_TYPE_FEATURE << 4 | 0x0F);
            c.push(opcode);
            c.push(report_id);
        }
        c.extend_from_slice(&self.data_reg.to_le_bytes());
        c
    }

    /// Size in bytes of feature report `report_id` (without the id byte).
    pub fn feature_len(&self, report_id: u8) -> usize {
        self.report.feature_bits.iter().find(|(r, _)| *r == report_id).map_or(0, |(_, b)| b.div_ceil(8))
    }

    /// GET_REPORT for a feature report: its body (without the length and id bytes).
    pub fn get_feature(&self, bus: &Bus, report_id: u8) -> Result<Vec<u8>, Error> {
        let len = self.feature_len(report_id);
        let id_byte = usize::from(report_id != 0);
        let mut buf = vec![0u8; 2 + id_byte + len];
        bus.transfer(self.addr, &self.report_command(OP_GET_REPORT, report_id), &mut buf)?;
        let got = (u16_at(&buf, 0) as usize).min(buf.len());
        let start = 2 + id_byte;
        Ok(buf[start.min(got)..got.max(start)].to_vec())
    }

    /// SET_REPORT for a feature report.
    pub fn set_feature(&self, bus: &Bus, report_id: u8, body: &[u8]) -> Result<(), Error> {
        let mut c = self.report_command(OP_SET_REPORT, report_id);
        let id_byte = usize::from(report_id != 0);
        let len = (2 + id_byte + body.len()) as u16;
        c.extend_from_slice(&len.to_le_bytes());
        if report_id != 0 {
            c.push(report_id);
        }
        c.extend_from_slice(body);
        bus.write(self.addr, &c)
    }

    /// Put the panel in multi-touch touchscreen mode, if its descriptor has an Input
    /// Mode setting. Returns what happened, for the touch log. Read first so other
    /// settings in the same report keep their values (as Linux does).
    pub fn set_input_mode(&self, bus: &Bus) -> alloc::string::String {
        use alloc::format;
        let Some(f) = self.report.features.iter().find(|f| f.page == hid::PAGE_DIGITIZER && f.usage == USAGE_INPUT_MODE).copied() else {
            return alloc::string::String::from("no Input Mode setting in the panel's descriptor");
        };
        let len = self.feature_len(f.report_id);
        let (mut body, before) = match self.get_feature(bus, f.report_id) {
            Ok(b) if b.len() == len => {
                let v = hid::extract(&b, &f);
                (b, format!("{v}"))
            }
            Ok(b) => (vec![0u8; len], format!("? ({} of {len} bytes)", b.len())),
            Err(e) => (vec![0u8; len], format!("? (read: {e})")),
        };
        hid::insert(&mut body, &f, INPUT_MODE_TOUCHSCREEN);
        match self.set_feature(bus, f.report_id, &body) {
            Ok(()) => {
                time::busy_wait_us(5_000);
                let after = self.get_feature(bus, f.report_id).map(|b| format!("{}", hid::extract(&b, &f))).unwrap_or_else(|e| format!("? ({e})"));
                format!("input mode (report {:#x}): was {before}, set {INPUT_MODE_TOUCHSCREEN}, now {after}", f.report_id)
            }
            Err(e) => format!("input mode (report {:#x}): was {before}, set failed: {e}", f.report_id),
        }
    }

    /// Read the panel's Windows 8 certificate blob (vendor usage 0xFF00:0xC5) and its
    /// maximum contact count, as Windows and Linux's hid-multitouch do at start ("some
    /// devices only enable themselves fully once the blob was read"). Without it this
    /// panel seems to fall back to coarse Y steps after a reset.
    pub fn read_win8_features(&self, bus: &Bus) -> alloc::string::String {
        use alloc::format;
        let mut out = alloc::vec::Vec::new();
        let mut done: alloc::vec::Vec<u8> = alloc::vec::Vec::new();
        for f in &self.report.features {
            let wanted = (f.page == 0xFF00 && f.usage == 0xC5) || (f.page == hid::PAGE_DIGITIZER && f.usage == 0x55);
            if !wanted || done.contains(&f.report_id) {
                continue;
            }
            done.push(f.report_id);
            match self.get_feature(bus, f.report_id) {
                Ok(b) if f.usage == 0x55 => out.push(format!("contact max {}", hid::extract(&b, f))),
                Ok(b) => out.push(format!("win8 blob {} bytes", b.len())),
                Err(e) => out.push(format!("feature {:#x}: {e}", f.report_id)),
            }
        }
        if out.is_empty() {
            return alloc::string::String::from("no win8 features");
        }
        out.join(", ")
    }

    /// Every feature setting the panel's descriptor lists (shell: touch mode).
    pub fn feature_summary(&self) -> alloc::string::String {
        use core::fmt::Write;
        let mut s = alloc::string::String::new();
        // Runs of the same setting (e.g. a 256-byte vendor blob) as one entry.
        let fs = &self.report.features;
        let mut i = 0;
        while i < fs.len() {
            let f = fs[i];
            let mut n = 1;
            while i + n < fs.len() && (fs[i + n].report_id, fs[i + n].page, fs[i + n].usage) == (f.report_id, f.page, f.usage) {
                n += 1;
            }
            let _ = write!(s, "[report {:#x} app {:02x}:{:02x} usage {:02x}:{:02x} @{}:{}{}] ", f.report_id, f.app.0, f.app.1, f.page, f.usage, f.bit_offset, f.bit_size, if n > 1 { alloc::format!(" x{n}") } else { alloc::string::String::new() });
            i += n;
        }
        if s.is_empty() {
            s.push_str("no feature settings");
        }
        s
    }

    /// Put the device to sleep (before a restart, so the next boot finds it idle).
    pub fn sleep(&self, bus: &Bus) -> Result<(), Error> {
        self.command(bus, OP_SET_POWER, 1)
    }

    /// Read one input report. Returns (report id, body) or None if the device had none.
    pub fn read_report<'a>(&self, bus: &Bus, buf: &'a mut Vec<u8>) -> Result<Option<(u8, &'a [u8])>, Error> {
        buf.resize(self.max_input, 0);
        bus.read(self.addr, buf)?;
        let len = (u16_at(buf, 0) as usize).min(buf.len());
        if len <= 2 || u16_at(buf, 0) == 0xFFFF {
            return Ok(None);
        }
        if self.report.uses_report_ids {
            if len < 3 {
                return Ok(None);
            }
            // Seen on the Surface: some reads come with one extra byte before the
            // report id (id 00, then a whole id-01 report one byte late). Report id 0
            // doesn't exist in a descriptor with ids, so skip that byte: those reports
            // were dropped before, leaving gaps of up to ~100 ms in a stroke.
            if buf[2] == 0 && len > 4 && self.report.fields.iter().any(|f| f.report_id == buf[3]) {
                LATE_SEEN.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
                if !REALIGN.load(core::sync::atomic::Ordering::Relaxed) {
                    return Ok(None);
                }
                REALIGNED.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
                let end = (len + 1).min(buf.len());
                return Ok(Some((buf[3], &buf[4..end])));
            }
            Ok(Some((buf[2], &buf[3..len])))
        } else {
            Ok(Some((0, &buf[2..len])))
        }
    }

    pub fn kind(&self) -> &'static str {
        use hid::*;
        if self.report.has_app((PAGE_DIGITIZER, USAGE_TOUCH_SCREEN)) {
            "touchscreen"
        } else if self.report.has_app((PAGE_DIGITIZER, USAGE_PEN)) {
            "pen digitizer"
        } else if self.report.has_app((PAGE_DIGITIZER, 0x05)) {
            "touchpad"
        } else if self.report.has_app((PAGE_DESKTOP, 0x06)) {
            "keyboard"
        } else if self.report.has_app((PAGE_DESKTOP, 0x02)) {
            "mouse"
        } else {
            "other HID device"
        }
    }
}
