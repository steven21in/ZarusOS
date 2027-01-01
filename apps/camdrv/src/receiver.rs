// SPDX-License-Identifier: GPL-2.0-only
//
// The registers, values and the order of the steps in this file come from Linux's driver
// drivers/media/pci/intel/ipu3/ipu3-cio2.[ch] (GPL-2.0; https://kernel.org), changed into
// Rust and to what the Surface Go needs, 2026. Its authors' lines:
//
//   Copyright (C) 2017, 2020 Intel Corporation
//   Based partially on Intel IPU4 driver written by
//     Sakari Ailus <sakari.ailus@linux.intel.com>
//     Samu Onkalo
//     Jouni Högander <jouni.hogander@intel.com>
//     Jouni Ukkonen
//     Antti Laakso <antti.laakso@intel.com>
//   Authors: Tuukka Toivonen, Tianshu Qiu, Jian Xu Zheng, Yuning Pu, Yong Zhi

//! CIO2, the chipset's CSI-2 camera receiver (PCI 8086:9D32): it puts the sensors'
//! pictures into memory.

use crate::chips::{LINK_FREQ, REAR_H, REAR_W};
use crate::sys::{Piece, Text, memory, now_us, registers, rest, text};

/// Entries in the receiver's table of pictures to fill.
pub const FBPT_ENTRIES: usize = 32;
const LOPS_PER_ENTRY: usize = 8;
const NBUF: usize = 4;
/// Each buffer holds the biggest picture of any camera (the back one's).
const BUF_BYTES: usize = line_bytes(REAR_W) * REAR_H;
/// The registers used here end at 0x17ec.
const REGISTERS: usize = 0x2000;

/// The receiver packs 25 10-bit pixels in 32 bytes; lines are padded to 64 bytes.
pub const fn line_bytes(w: usize) -> usize {
    (w + 49) / 50 * 64
}

/// The memory the pictures go to.
pub fn buffer(b: usize) -> Result<Piece, Text> {
    memory(FIRST_BUFFER + b, BUF_BYTES)
}

// Which piece of the system's memory is what.
const TABLE: usize = 0;
const DUMMY_PAGE: usize = 1;
const DUMMY_LIST: usize = 2;
const FIRST_BUFFER: usize = 3;
const FIRST_LIST: usize = FIRST_BUFFER + NBUF;

pub struct Cio2 {
    /// Its registers.
    base: u64,
    pub port: usize,
    /// CSI-2 link frequency of the sensor now attached (for the receiver timing).
    pub link_freq: i64,
    fbpt: Piece,
    /// Where the receiver finds each buffer's list of pages, and one that leads nowhere.
    lops: [u64; NBUF],
    dummy_lop: u64,
}

impl Cio2 {
    fn w(&self, reg: u64, v: u32) {
        // SAFETY: `REGISTERS` bytes are mapped there.
        unsafe { ((self.base + reg) as *mut u32).write_volatile(v) }
    }
    fn r(&self, reg: u64) -> u32 {
        // SAFETY: as in `w`.
        unsafe { ((self.base + reg) as *const u32).read_volatile() }
    }
    fn rx(&self) -> u64 {
        0x400 * self.port as u64
    }
    fn wrx(&self, reg: u64, v: u32) {
        self.w(self.rx() + reg, v)
    }
    fn rrx(&self, reg: u64) -> u32 {
        self.r(self.rx() + reg)
    }

    fn fbpt_u32(&self, entry: usize, sub: usize, word: usize) -> *mut u32 {
        (self.fbpt.at + ((entry * LOPS_PER_ENTRY + sub) * 16 + word * 4) as u64) as *mut u32
    }

    fn arm(&self, entry: usize) {
        // SAFETY: our own DMA table page.
        unsafe {
            let b = entry % NBUF;
            let pages = BUF_BYTES.div_ceil(4096) as u32;
            let last = match BUF_BYTES % 4096 {
                0 => 4095,
                r => r as u32 - 1,
            };
            self.fbpt_u32(entry, 0, 1).write_volatile(0);
            self.fbpt_u32(entry, 0, 2).write_volatile(0); // first page offset
            self.fbpt_u32(entry, 0, 3).write_volatile((self.lops[b] >> 12) as u32);
            self.fbpt_u32(entry, 1, 0).write_volatile(0);
            self.fbpt_u32(entry, 1, 1).write_volatile(0);
            self.fbpt_u32(entry, 1, 2).write_volatile(last | pages << 16);
            for sub in 1..LOPS_PER_ENTRY {
                self.fbpt_u32(entry, sub, 3).write_volatile((self.dummy_lop >> 12) as u32);
            }
            core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
            // VALID | interrupt on completion | interrupt on start.
            self.fbpt_u32(entry, 0, 0).write_volatile(0b111);
        }
    }

    /// Set up the memory; the receiver itself starts with `start`.
    pub fn new() -> Result<Cio2, Text> {
        let base = registers(REGISTERS)?;
        let fbpt = memory(TABLE, 4096)?;
        let dummy_page = memory(DUMMY_PAGE, 4096)?.physical;
        let dummy_lop = memory(DUMMY_LIST, 4096)?;
        // SAFETY: a page of our own.
        unsafe {
            for k in 0..1024 {
                ((dummy_lop.at + 4 * k) as *mut u32).write_volatile((dummy_page >> 12) as u32);
            }
        }
        let pages = BUF_BYTES.div_ceil(4096) as u64;
        let mut lops = [0u64; NBUF];
        for (b, lop) in lops.iter_mut().enumerate() {
            let buf = buffer(b)?.physical;
            let list = memory(FIRST_LIST + b, 4096)?;
            *lop = list.physical;
            // SAFETY: as above.
            unsafe {
                for k in 0..pages {
                    ((list.at + 4 * k) as *mut u32).write_volatile(((buf >> 12) + k) as u32);
                }
                ((list.at + 4 * pages) as *mut u32).write_volatile((dummy_page >> 12) as u32);
            }
        }
        let c = Cio2 { base, port: 0, link_freq: LINK_FREQ, fbpt, lops, dummy_lop: dummy_lop.physical };
        c.w(0x1408, 1 << 3); // leave D0i3 ("restore")
        Ok(c)
    }

    /// CSI-2 receiver timing counters for the link frequency (Linux cio2_rx_timing).
    fn timing(&self, a: i64, b: i64) -> u32 {
        let freq = self.link_freq >> 8;
        let r = 16 * b * (500_000_000 >> 8) / freq + 16 * a;
        r as u32
    }

    pub fn start(&self, lanes: u32) {
        let rx = |reg: u64, v: u32| self.wrx(reg, v);
        rx(0x24, self.timing(0, 0)); // clock lane termination enable
        rx(0x28, self.timing(95, -8)); // clock lane settle
        for l in 0..lanes as u64 {
            rx(0x2c + 8 * l, self.timing(0, 0));
            rx(0x30 + 8 * l, self.timing(85, -2));
        }
        self.w(0x1464, 4 | 16 << 8 | 21 << 16);
        self.w(0x1468, 40 | 22 << 8 | 2 << 16 | 1 << 24 | 1 << 29);
        self.w(0x1460, 1 << 7 | 2 << 8 | 480 << 16);
        rx(0x1c, 0xff);
        rx(0x20, 0xff_ffff);
        self.w(0x1008, 0x2); // FB_HPLL_FREQ
        self.w(0x100c, 0xc); // ISCLK_RATIO
        for vc in 0..4 {
            rx(0x174 + 4 * vc, 1);
        }
        for m in 0..16 {
            rx(0x184 + 4 * m, 1);
        }
        rx(0x168, 1);
        self.w(0x17e8, 0xffff_ffff);
        rx(0x304, 0x3ffff);
        rx(0x310, 0x3ffff);
        rx(0x300, 0);
        rx(0x314, 0);
        self.w(0x1424, 0x8f0f_ffff);
        self.w(0x1420, 1 << 24 | 1 | 1 << 12);
        self.w(0x1700 + 0x30 * self.port as u64, 1 << 2); // 10 bits per pixel, 64-byte packing
        rx(0x184, 0x2b << 7); // long packet LUT 0: RAW10, VC 0, stream 0
        rx(0x108, 0);
        rx(0x120, 0);
        self.w(0x1724 + 0x30 * self.port as u64, 0);
        rx(0x04, lanes);
        self.w(0x1400, 1 << 1 | 1 << 2 | 1 << 3 | 1 << 5 | 1 << 6 | 1 << 8 | 1 << 10 | 1 << 11 | 1 << 12 | 1 << 13 | 3 << 20 | 5 << 24);
        self.w(0x1480, 1 << 16);
        self.w(0x1488, 175 | 2 << 10 | 90 << 16 | 2 << 26);
        self.w(0x1484, 90 | 2 << 10 | 90 << 16 | 2 << 26);
        for ch in 0..20u64 {
            self.w(0x1500 + 0x10 * ch, 0);
            self.w(0x1508 + 0x10 * ch, 0);
            self.w(0x150c + 0x10 * ch, 0);
        }
        for e in 0..FBPT_ENTRIES {
            self.arm(e);
        }
        self.w(0x1500, (self.fbpt.physical >> 12) as u32);
        let width = LOPS_PER_ENTRY.div_ceil(4) as u32;
        self.w(0x1508, (FBPT_ENTRIES as u32 - 1) | width << 8 | 1 << 27 | 1 << 28 | 1 << 30 | 1 << 26 | 1 << 31);
        self.w(0x150c, 1 << 16);
        self.w(0x1474, 0);
        self.w(0x1720 + 0x30 * self.port as u64, 16 << 3 | 1 << 8 | 1 << 9 | 1 << 10);
        rx(0x30c, 0x3ffff);
        self.w(0x1418, !0);
        self.w(0x17e4, !0);
        self.w(0x1414, !0);
        rx(0x100, 1); // MIPI backend on
        rx(0x000, 1); // CSI receiver on
    }

    pub fn stop(&self) {
        self.wrx(0x304, 0);
        self.wrx(0x310, 0);
        self.wrx(0x000, 0);
        self.wrx(0x100, 0);
        self.w(0x1508, 0);
        let deadline = now_us() + 200_000;
        while self.r(0x1508) & (1 << 31) == 0 && now_us() < deadline {}
        for p in 0..4u64 {
            self.w(0x1720 + 0x30 * p, self.r(0x1720 + 0x30 * p) | 1 << 2);
            self.w(0x1474, self.r(0x1474) | 1 << (8 * p));
        }
    }

    pub fn status(&self) -> Text {
        text!(
            "CSI status {:#x} lanes HS {:#x} LP {:#x}, backend {:#x}, irq {:#x}, int {:#x} ext-ie {:#x} ext-oe {:#x}, dma {:#x} read index {}",
            self.rrx(0x18),
            self.rrx(0x1c),
            self.rrx(0x20),
            self.rrx(0x104),
            self.rrx(0x308),
            self.r(0x1414),
            self.r(0x17e4),
            self.r(0x1418),
            self.r(0x1508),
            self.r(0x1504) & 0xff
        )
    }
}

/// A finished frame: the piece of memory it is in, bytes written, frame number.
pub fn take_frame(c: &Cio2, ms: u64) -> Option<(usize, u32, u16)> {
    let deadline = now_us() + ms * 1000;
    loop {
        for e in 0..FBPT_ENTRIES {
            // SAFETY: our DMA table.
            let ctrl = unsafe { c.fbpt_u32(e, 0, 0).read_volatile() };
            if ctrl & 1 == 0 {
                let bytes = unsafe { c.fbpt_u32(e, 1, 1).read_volatile() };
                let frame = (unsafe { c.fbpt_u32(e, 0, 1).read_volatile() } >> 16) as u16;
                c.arm(e);
                return Some((FIRST_BUFFER + e % NBUF, bytes, frame));
            }
        }
        if now_us() > deadline {
            return None;
        }
        rest(2);
    }
}
