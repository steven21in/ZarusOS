//! Driver for the Intel LPSS I2C controllers (Synopsys DesignWare I2C inside), which
//! connect the Surface Go's touchscreen and other small devices. Polled, no interrupts.

use crate::time;
use core::fmt;

const IC_CON: u64 = 0x00;
const IC_TAR: u64 = 0x04;
const IC_DATA_CMD: u64 = 0x10;
const IC_SS_SCL_HCNT: u64 = 0x14;
const IC_SS_SCL_LCNT: u64 = 0x18;
const IC_FS_SCL_HCNT: u64 = 0x1C;
const IC_FS_SCL_LCNT: u64 = 0x20;
const IC_INTR_MASK: u64 = 0x30;
const IC_RAW_INTR_STAT: u64 = 0x34;
const IC_RX_TL: u64 = 0x38;
const IC_TX_TL: u64 = 0x3C;
const IC_CLR_INTR: u64 = 0x40;
const IC_ENABLE: u64 = 0x6C;
const IC_STATUS: u64 = 0x70;
const IC_TXFLR: u64 = 0x74;
const IC_RXFLR: u64 = 0x78;
const IC_SDA_HOLD: u64 = 0x7C;
const IC_TX_ABRT_SOURCE: u64 = 0x80;
const IC_ENABLE_STATUS: u64 = 0x9C;
const IC_COMP_PARAM_1: u64 = 0xF4;
const IC_COMP_TYPE: u64 = 0xFC;
/// LPSS private register block: writing 7 here takes the controller out of reset.
const LPSS_RESETS: u64 = 0x204;

const DW_COMP_TYPE: u32 = 0x4457_0140;
const RAW_TX_ABRT: u32 = 1 << 6;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// The device did not answer (NACK), or the transfer was aborted.
    NoAck(u32),
    Timeout,
    TooLong,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Error::NoAck(src) => write!(f, "no answer (abort {src:#x})"),
            Error::Timeout => write!(f, "timeout"),
            Error::TooLong => write!(f, "transfer too long"),
        }
    }
}

pub struct Bus {
    base: u64,
    fifo: usize,
    pub index: usize,
}

impl Bus {
    /// The controller's registers (BAR0), to bring it up again with `init`.
    pub fn base(&self) -> u64 {
        self.base
    }
    fn r(&self, reg: u64) -> u32 {
        unsafe { ((self.base + reg) as *const u32).read_volatile() }
    }
    fn w(&self, reg: u64, v: u32) {
        unsafe { ((self.base + reg) as *mut u32).write_volatile(v) }
    }

    /// Bring a controller out of reset and configure it for 400 kHz. `base` is BAR0.
    /// Returns None if it doesn't look like a DesignWare I2C block.
    pub fn init(base: u64, index: usize) -> Option<Bus> {
        let mut bus = Bus { base, fifo: 16, index };
        bus.w(LPSS_RESETS, 0);
        time::busy_wait_us(100);
        bus.w(LPSS_RESETS, 7);
        time::busy_wait_us(1000);
        if bus.r(IC_COMP_TYPE) != DW_COMP_TYPE {
            return None;
        }
        let param = bus.r(IC_COMP_PARAM_1);
        if param != 0 && param != u32::MAX {
            bus.fifo = (((param >> 16) & 0xFF) + 1).min(((param >> 8) & 0xFF) + 1) as usize;
        }
        bus.disable();
        // Master, fast mode (400 kHz), restart enabled, slave disabled.
        bus.w(IC_CON, 1 | (2 << 1) | (1 << 5) | (1 << 6));
        // Input clock on Sunrise Point LPSS is 120 MHz.
        bus.w(IC_SS_SCL_HCNT, 500); // ~4.2 us high
        bus.w(IC_SS_SCL_LCNT, 580); // ~4.8 us low
        bus.w(IC_FS_SCL_HCNT, 100); // ~0.8 us high
        bus.w(IC_FS_SCL_LCNT, 200); // ~1.7 us low  -> about 400 kHz
        bus.w(IC_SDA_HOLD, 36); // 300 ns
        bus.w(IC_INTR_MASK, 0);
        bus.w(IC_RX_TL, 0);
        bus.w(IC_TX_TL, 0);
        Some(bus)
    }

    fn disable(&self) {
        self.w(IC_ENABLE, 0);
        for _ in 0..1000 {
            if self.r(IC_ENABLE_STATUS) & 1 == 0 {
                return;
            }
            time::busy_wait_us(25);
        }
    }

    /// Write `wr` to device `addr`, then (with a repeated start) read `rd.len()` bytes.
    pub fn transfer(&self, addr: u8, wr: &[u8], rd: &mut [u8]) -> Result<(), Error> {
        if wr.is_empty() && rd.is_empty() {
            return Ok(());
        }
        if wr.len() + rd.len() > 4096 {
            return Err(Error::TooLong);
        }
        self.disable();
        self.w(IC_TAR, addr as u32);
        self.r(IC_CLR_INTR);
        self.w(IC_ENABLE, 1);

        let total = wr.len() + rd.len();
        let (mut sent, mut received) = (0usize, 0usize);
        let deadline = time::deadline(100);
        let result = loop {
            if self.r(IC_RAW_INTR_STAT) & RAW_TX_ABRT != 0 {
                let src = self.r(IC_TX_ABRT_SOURCE);
                self.r(IC_CLR_INTR);
                break Err(Error::NoAck(src));
            }
            // Queue commands while there is room in both FIFOs.
            while sent < total
                && (self.r(IC_TXFLR) as usize) < self.fifo
                && (sent < wr.len() || sent - wr.len() - received < self.fifo - 1)
            {
                let mut cmd = if sent < wr.len() { wr[sent] as u32 } else { 1 << 8 };
                if sent == wr.len() && !wr.is_empty() {
                    cmd |= 1 << 10; // repeated start before the read
                }
                if sent == total - 1 {
                    cmd |= 1 << 9; // stop after the last byte
                }
                self.w(IC_DATA_CMD, cmd);
                sent += 1;
            }
            while received < rd.len() && self.r(IC_RXFLR) > 0 {
                rd[received] = self.r(IC_DATA_CMD) as u8;
                received += 1;
            }
            if sent == total && received == rd.len() {
                // Wait for the stop condition to finish (master activity bit).
                if self.r(IC_STATUS) & (1 << 5) == 0 && self.r(IC_TXFLR) == 0 {
                    if self.r(IC_RAW_INTR_STAT) & RAW_TX_ABRT != 0 {
                        continue;
                    }
                    break Ok(());
                }
            }
            if time::rdtsc() > deadline {
                break Err(Error::Timeout);
            }
            core::hint::spin_loop();
        };
        self.disable();
        result
    }

    pub fn read(&self, addr: u8, rd: &mut [u8]) -> Result<(), Error> {
        self.transfer(addr, &[], rd)
    }

    pub fn write(&self, addr: u8, wr: &[u8]) -> Result<(), Error> {
        self.transfer(addr, wr, &mut [])
    }
}
