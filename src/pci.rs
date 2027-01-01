//! PCI configuration space access and bus enumeration (legacy 0xCF8/0xCFC ports,
//! which every Intel chipset still supports).

use alloc::vec::Vec;
use x86_64::instructions::port::Port;

#[derive(Clone, Copy, Debug)]
pub struct Device {
    pub bus: u8,
    pub dev: u8,
    pub func: u8,
    pub vendor: u16,
    pub device: u16,
    pub class: u8,
    pub subclass: u8,
}

fn address(bus: u8, dev: u8, func: u8, offset: u8) -> u32 {
    0x8000_0000 | (bus as u32) << 16 | (dev as u32) << 11 | (func as u32) << 8 | (offset as u32 & 0xFC)
}

/// The address port and the data port are used as a pair, by one processor at a time:
/// two at once would read (or write!) each other's registers.
static PORTS: spin::Mutex<()> = spin::Mutex::new(());

pub fn read32(bus: u8, dev: u8, func: u8, offset: u8) -> u32 {
    x86_64::instructions::interrupts::without_interrupts(|| unsafe {
        let _pair = PORTS.lock();
        Port::<u32>::new(0xCF8).write(address(bus, dev, func, offset));
        Port::<u32>::new(0xCFC).read()
    })
}

pub fn write32(bus: u8, dev: u8, func: u8, offset: u8, value: u32) {
    x86_64::instructions::interrupts::without_interrupts(|| unsafe {
        let _pair = PORTS.lock();
        Port::<u32>::new(0xCF8).write(address(bus, dev, func, offset));
        Port::<u32>::new(0xCFC).write(value)
    })
}

impl Device {
    pub fn read(&self, offset: u8) -> u32 {
        read32(self.bus, self.dev, self.func, offset)
    }

    pub fn write(&self, offset: u8, value: u32) {
        write32(self.bus, self.dev, self.func, offset, value)
    }

    /// Physical addresses of its memory BARs. Only looks (unlike `bar`, which switches
    /// the device's memory off for a moment to learn a size).
    pub fn memory_at(&self) -> alloc::vec::Vec<u64> {
        // Bridges have two BARs, bus numbers after them.
        let end = if self.read(0x0C) >> 16 & 0x7F == 0 { 0x28 } else { 0x18 };
        let (mut out, mut off) = (alloc::vec::Vec::new(), 0x10);
        while off < end {
            let low = self.read(off);
            let wide = low & 1 == 0 && (low >> 1) & 3 == 2 && off + 4 < end;
            let addr = (low & !0xF) as u64 | if wide { (self.read(off + 4) as u64) << 32 } else { 0 };
            if low & 1 == 0 && addr != 0 {
                out.push(addr);
            }
            off += if wide { 8 } else { 4 };
        }
        out
    }

    /// Where memory BAR `n` is mapped (handles 64-bit BARs): its physical address, unless
    /// that is above 1 TiB. None for I/O BARs.
    pub fn bar(&self, n: u8) -> Option<u64> {
        let (addr, size) = self.bar_range(n)?;
        Some(crate::memory::paging::map_mmio(addr, size))
    }

    /// Memory BAR `n`'s physical address and size.
    pub fn bar_range(&self, n: u8) -> Option<(u64, u64)> {
        let off = 0x10 + n * 4;
        let low = self.read(off);
        if low & 1 != 0 {
            return None;
        }
        let is64 = (low >> 1) & 3 == 2;
        let mut addr = (low & !0xF) as u64;
        if is64 {
            addr |= (self.read(off + 4) as u64) << 32;
        }
        if addr == 0 {
            return None;
        }
        // Size the BAR (write all ones, read back), with memory decoding off meanwhile.
        let cmd = self.read(0x04);
        self.write(0x04, cmd & 0xFFFF & !0x2);
        self.write(off, 0xFFFF_FFFF);
        let mask_low = self.read(off) & !0xF;
        self.write(off, low);
        let mut mask = 0xFFFF_FFFF_0000_0000 | mask_low as u64;
        if is64 {
            let high = self.read(off + 4);
            self.write(off + 4, 0xFFFF_FFFF);
            mask = (self.read(off + 4) as u64) << 32 | mask_low as u64;
            self.write(off + 4, high);
        }
        self.write(0x04, cmd & 0xFFFF);
        let size = (!mask).wrapping_add(1).clamp(4096, 16 << 20);
        Some((addr, size))
    }

    /// No more reading or writing of memory by the device itself.
    pub fn stop_dma(&self) {
        self.write(0x04, self.read(0x04) & 0xFFFF & !0x4);
    }

    /// Turn on memory decoding and bus mastering, and put the device in power state D0.
    pub fn enable(&self) {
        let cmd = self.read(0x04);
        self.write(0x04, (cmd & 0xFFFF) | 0x6);
        // Walk the capability list to find power management (id 1).
        if self.read(0x04) >> 16 & 0x10 != 0 {
            let mut cap = (self.read(0x34) & 0xFC) as u8;
            while cap != 0 {
                let header = self.read(cap);
                if header & 0xFF == 1 {
                    let pmcsr = self.read(cap + 4);
                    if pmcsr & 3 != 0 {
                        self.write(cap + 4, pmcsr & !3);
                        crate::time::busy_wait_us(10_000);
                    }
                    break;
                }
                cap = ((header >> 8) & 0xFC) as u8;
            }
        }
    }

    pub fn description(&self) -> &'static str {
        match (self.vendor, self.device) {
            (0x8086, 0x9D60..=0x9D63) => "Intel LPSS I2C controller",
            (0x8086, 0x9D64..=0x9D65) => "Intel LPSS I2C controller",
            (0x8086, 0x9D2F) => "Intel USB 3.0 xHCI controller",
            (0x8086, 0x591E) | (0x8086, 0x5916) => "Intel HD Graphics 615",
            (0x8086, 0x9D27) | (0x8086, 0x9D66) | (0x8086, 0x9D28) => "Intel LPSS UART",
            (0x8086, 0x9D29) | (0x8086, 0x9D2A) | (0x8086, 0x9D2B) => "Intel LPSS SPI",
            (0x168C, 0x003E) => "Qualcomm Atheros QCA6174 WiFi + Bluetooth",
            _ => match (self.class, self.subclass) {
                (0x01, 0x08) => "NVMe SSD controller",
                (0x01, 0x06) => "SATA controller",
                (0x02, _) => "Network controller",
                (0x03, _) => "Display controller",
                (0x04, _) => "Multimedia (audio/camera)",
                (0x06, 0x00) => "Host bridge",
                (0x06, 0x01) => "ISA/LPC bridge",
                (0x06, 0x04) => "PCI bridge",
                (0x0C, 0x03) => "USB controller",
                (0x0C, 0x05) => "SMBus controller",
                (0x0C, 0x80) => "Serial bus controller",
                (0x07, _) => "Communication controller",
                (0x08, _) => "System peripheral",
                (0x11, _) => "Signal processing",
                (0x0D, _) => "Wireless controller",
                (0x01, 0x80) | (0x01, _) => "Storage controller",
                _ => "Other device",
            },
        }
    }
}

/// Scan every bus/device/function. Brute force is fine: it takes a few milliseconds.
pub fn scan() -> Vec<Device> {
    let mut found = Vec::new();
    for bus in 0..=255u8 {
        for dev in 0..32u8 {
            for func in 0..8u8 {
                let id = read32(bus, dev, func, 0);
                if id & 0xFFFF == 0xFFFF {
                    if func == 0 {
                        break;
                    }
                    continue;
                }
                let class = read32(bus, dev, func, 8);
                found.push(Device {
                    bus,
                    dev,
                    func,
                    vendor: id as u16,
                    device: (id >> 16) as u16,
                    class: (class >> 24) as u8,
                    subclass: (class >> 16) as u8,
                });
                let header = read32(bus, dev, func, 0x0C) >> 16 & 0xFF;
                if func == 0 && header & 0x80 == 0 {
                    break; // single-function device
                }
            }
        }
    }
    found
}
