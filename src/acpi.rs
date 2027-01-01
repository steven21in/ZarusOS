//! Just enough ACPI table parsing to find the CPUs and interrupt controllers.
//!
//! The firmware describes the hardware in ACPI tables. For now we only need the MADT
//! ("APIC" table), which lists every CPU core's local APIC and the IO APICs.

use alloc::string::String;
use alloc::vec::Vec;

#[derive(Debug, Clone, Copy)]
pub struct Cpu {
    pub apic_id: u32,
}

#[allow(dead_code)] // routing devices to interrupt lines uses these in step 3
#[derive(Debug, Clone, Copy)]
pub struct IoApic {
    pub id: u8,
    pub address: u64,
    pub gsi_base: u32,
}

#[allow(dead_code)] // used in step 3
#[derive(Debug, Clone, Copy)]
pub struct Override {
    pub source_irq: u8,
    pub gsi: u32,
    pub flags: u16,
}

#[derive(Debug, Default)]
pub struct Info {
    pub oem_id: [u8; 6],
    pub revision: u8,
    pub local_apic_address: u64,
    pub cpus: Vec<Cpu>,
    pub io_apics: Vec<IoApic>,
    pub overrides: Vec<Override>,
    /// (address, length) of the DSDT and every SSDT: the AML device descriptions.
    pub aml_tables: Vec<(u64, usize)>,
}

impl Info {
    pub fn oem(&self) -> &str {
        core::str::from_utf8(&self.oem_id).unwrap_or("?").trim()
    }
}

unsafe fn read<T: Copy>(addr: u64) -> T {
    // SAFETY: the caller passes an address inside a firmware ACPI table.
    unsafe { (addr as *const T).read_unaligned() }
}

fn checksum_ok(addr: u64, len: usize) -> bool {
    let bytes = unsafe { core::slice::from_raw_parts(addr as *const u8, len) };
    bytes.iter().fold(0u8, |a, b| a.wrapping_add(*b)) == 0
}

/// Parse the tables starting from the RSDP the firmware gave us.
pub fn parse(rsdp: u64) -> Result<Info, &'static str> {
    // SAFETY: all addresses below come from the firmware's own table pointers, and all
    // physical memory is identity mapped.
    unsafe {
        if read::<[u8; 8]>(rsdp) != *b"RSD PTR " || !checksum_ok(rsdp, 20) {
            return Err("bad RSDP");
        }
        let mut info = Info { oem_id: read(rsdp + 9), revision: read(rsdp + 15), ..Default::default() };

        // Prefer the XSDT (64-bit pointers, ACPI 2.0+) over the RSDT (32-bit pointers).
        let xsdt: u64 = if info.revision >= 2 { read(rsdp + 24) } else { 0 };
        let (root, entry_size) = if xsdt != 0 { (xsdt, 8) } else { (read::<u32>(rsdp + 16) as u64, 4) };
        let root_len = read::<u32>(root + 4) as u64;
        let count = (root_len - 36) / entry_size;

        for i in 0..count {
            let ptr = root + 36 + i * entry_size;
            let table = if entry_size == 8 { read::<u64>(ptr) } else { read::<u32>(ptr) as u64 };
            match &read::<[u8; 4]>(table) {
                b"APIC" => parse_madt(table, &mut info),
                b"SSDT" => info.aml_tables.push((table, read::<u32>(table + 4) as usize)),
                b"FACP" => {
                    let len = read::<u32>(table + 4);
                    *POWER.lock() = Some(parse_fadt_power(table, len));
                    let x_dsdt: u64 = if len >= 148 { read(table + 140) } else { 0 };
                    let dsdt = if x_dsdt != 0 { x_dsdt } else { read::<u32>(table + 40) as u64 };
                    if dsdt != 0 && read::<[u8; 4]>(dsdt) == *b"DSDT" {
                        info.aml_tables.insert(0, (dsdt, read::<u32>(dsdt + 4) as usize));
                    }
                }
                _ => {}
            }
        }
        // The sleep type for "soft off" lives in the DSDT's \_S5_ package.
        if let (Some(p), Some(&(dsdt, len))) = (POWER.lock().as_mut(), info.aml_tables.first()) {
            p.s5 = find_s5(core::slice::from_raw_parts(dsdt as *const u8, len));
        }
        // Which sleep states and button devices the firmware describes.
        if let Some(p) = POWER.lock().as_mut() {
            let mut found: Vec<&str> = Vec::new();
            let pats: [(&str, &[u8]); 10] = [
                ("_S3_ (sleep to RAM)", b"_S3_"),
                ("_S4_", b"_S4_"),
                ("_S0_", b"_S0_"),
                ("PNP0C0C power button", &[0x41, 0xD0, 0x0C, 0x0C]),
                ("PNP0C0E sleep button", &[0x41, 0xD0, 0x0C, 0x0E]),
                ("PNP0C40 button array", &[0x41, 0xD0, 0x0C, 0x40]),
                ("MSHW0040 Surface buttons", b"MSHW0040"),
                ("MSHW0028", b"MSHW0028"),
                ("ACPI0011 generic buttons", b"ACPI0011"),
                ("INT33D6 Intel virtual buttons", b"INT33D6"),
            ];
            for (name, pat) in pats {
                if info.aml_tables.iter().any(|&(a, l)| core::slice::from_raw_parts(a as *const u8, l).windows(pat.len()).any(|w| w == pat)) {
                    found.push(name);
                }
            }
            p.notes = found.join(", ");
        }
        *GPIO_MAP.lock() = find_gpio_users(&info);
        *AML.lock() = info.aml_tables.clone();
        if info.cpus.is_empty() {
            return Err("no MADT (CPU list) found");
        }
        Ok(info)
    }
}

unsafe fn parse_madt(table: u64, info: &mut Info) {
    // SAFETY: see `parse`.
    unsafe {
        let len = read::<u32>(table + 4) as u64;
        info.local_apic_address = read::<u32>(table + 36) as u64;
        let mut entry = table + 44;
        while entry + 2 <= table + len {
            let (kind, elen) = (read::<u8>(entry), read::<u8>(entry + 1) as u64);
            if elen < 2 {
                break;
            }
            match kind {
                // Processor local APIC: usable if enabled (bit 0) or online-capable (bit 1).
                0 if read::<u32>(entry + 4) & 3 != 0 => {
                    info.cpus.push(Cpu { apic_id: read::<u8>(entry + 3) as u32 });
                }
                1 => info.io_apics.push(IoApic {
                    id: read(entry + 2),
                    address: read::<u32>(entry + 4) as u64,
                    gsi_base: read(entry + 8),
                }),
                2 => info.overrides.push(Override {
                    source_irq: read(entry + 3),
                    gsi: read(entry + 4),
                    flags: read(entry + 8),
                }),
                5 => info.local_apic_address = read(entry + 4),
                // Processor local x2APIC.
                9 if read::<u32>(entry + 8) & 3 != 0 => {
                    let id = read::<u32>(entry + 4);
                    if !info.cpus.iter().any(|c| c.apic_id == id) {
                        info.cpus.push(Cpu { apic_id: id });
                    }
                }
                _ => {}
            }
            entry += elen;
        }
    }
}

/// An I2C device described in the ACPI tables.
#[derive(Debug, Clone)]
pub struct I2cDevice {
    /// ACPI path of the controller it hangs off, e.g. `\_SB.PCI0.I2C1`.
    pub controller: String,
    pub address: u16,
    pub speed_hz: u32,
    /// The device's _HID (e.g. "PNP0C50" for HID-over-I2C), if found nearby.
    pub hid: String,
}

impl I2cDevice {
    /// Controller number from a name like I2C1 / I2C5, if it follows the usual scheme.
    pub fn controller_index(&self) -> Option<usize> {
        let tail = self.controller.rsplit('.').next()?;
        let digit = tail.strip_prefix("I2C")?.chars().next()?;
        digit.to_digit(10).map(|d| d as usize)
    }
}

/// Find I2C devices without an AML interpreter: resource templates are stored in the
/// AML as plain byte buffers, so we look for I2C Serial Bus descriptors (0x8E, type 1)
/// and read the nearest preceding _HID.
pub fn find_i2c_devices(info: &Info) -> Vec<I2cDevice> {
    let mut out: Vec<I2cDevice> = Vec::new();
    for &(addr, len) in &info.aml_tables {
        // SAFETY: firmware tables are identity mapped and `len` comes from their header.
        let aml = unsafe { core::slice::from_raw_parts(addr as *const u8, len) };
        let mut i = 36;
        while i + 20 < aml.len() {
            if aml[i] != 0x8E {
                i += 1;
                continue;
            }
            let dlen = u16::from_le_bytes([aml[i + 1], aml[i + 2]]) as usize;
            let rev = aml[i + 3];
            let bus_type = aml[i + 5];
            let tlen = u16::from_le_bytes([aml[i + 10], aml[i + 11]]) as usize;
            let end = i + 3 + dlen;
            if !(1..=2).contains(&rev) || bus_type != 1 || tlen < 6 || dlen < 15 + 1 || end > aml.len() {
                i += 1;
                continue;
            }
            let speed = u32::from_le_bytes([aml[i + 12], aml[i + 13], aml[i + 14], aml[i + 15]]);
            let address = u16::from_le_bytes([aml[i + 16], aml[i + 17]]);
            let src_start = i + 12 + tlen;
            let controller: String = aml[src_start.min(end)..end]
                .iter()
                .take_while(|&&b| b != 0)
                .map(|&b| b as char)
                .collect();
            if controller.is_empty() || !controller.is_ascii() || speed == 0 || address > 0x3FF {
                i += 1;
                continue;
            }
            let hid = nearest_hid(&aml[i.saturating_sub(2048)..i]);
            if !out.iter().any(|d| d.controller == controller && d.address == address) {
                out.push(I2cDevice { controller, address, speed_hz: speed, hid });
            }
            i = end;
        }
    }
    out
}

pub fn nearest_hid(window: &[u8]) -> String {
    let Some(pos) = window.windows(4).rposition(|w| w == b"_HID") else { return String::new() };
    let rest = &window[pos + 4..];
    match rest.first() {
        Some(0x0D) => rest[1..].iter().take_while(|&&b| b != 0 && b.is_ascii_graphic()).map(|&b| b as char).collect(),
        Some(0x0C) if rest.len() >= 5 => {
            let v = u32::from_le_bytes([rest[1], rest[2], rest[3], rest[4]]);
            eisa_id(v)
        }
        _ => String::new(),
    }
}

fn eisa_id(v: u32) -> String {
    let v = v.swap_bytes();
    let c = |shift: u32| (((v >> shift) & 0x1F) as u8 + b'@') as char;
    let mut s = String::new();
    s.push(c(26));
    s.push(c(21));
    s.push(c(16));
    for shift in [12, 8, 4, 0] {
        let d = (v >> shift) & 0xF;
        s.push(core::char::from_digit(d, 16).unwrap_or('?').to_ascii_uppercase());
    }
    s
}

/// (address, length) of the DSDT and SSDTs, kept for later lookups (`hw`).
static AML: spin::Mutex<Vec<(u64, usize)>> = spin::Mutex::new(Vec::new());

pub fn aml_tables() -> Vec<(u64, usize)> {
    AML.lock().clone()
}

/// Lines describing every GpioInt / GpioIo resource in the AML and the device it belongs to.
static GPIO_MAP: spin::Mutex<Vec<String>> = spin::Mutex::new(Vec::new());

/// The device (4-letter name) whose `Device()` body contains offset `at`, and its _HID.
pub fn owning_device(aml: &[u8], at: usize) -> (String, String) {
    let mut i = at;
    while i > 36 {
        i -= 1;
        if aml[i] != 0x5B || aml[i + 1] != 0x82 {
            continue;
        }
        // PkgLength: lead byte bits 6-7 = number of extra bytes.
        let lead = aml[i + 2] as usize;
        let extra = lead >> 6;
        let mut plen = if extra == 0 { lead & 0x3F } else { lead & 0x0F };
        for k in 0..extra {
            plen |= (aml[i + 3 + k] as usize) << (4 + 8 * k);
        }
        let end = i + 2 + plen;
        if end <= at || end > aml.len() {
            continue;
        }
        let mut n = i + 3 + extra;
        while n < aml.len() && (aml[n] == b'\\' || aml[n] == b'^') {
            n += 1;
        }
        let seg = match aml.get(n) {
            Some(0x2E) => n + 5,
            Some(0x2F) => n + 2 + 4 * (aml.get(n + 1).copied().unwrap_or(1) as usize - 1),
            _ => n,
        };
        let name: String = aml.get(seg..seg + 4).unwrap_or(b"????").iter().map(|&b| b as char).collect();
        // _HID inside this device, before the resource (nested devices come later usually).
        let body = &aml[i..at];
        let hid = match body.windows(4).position(|w| w == b"_HID") {
            Some(p) => nearest_hid(&body[..(p + 30).min(body.len())]),
            None => String::new(),
        };
        return (name, hid);
    }
    (String::from("?"), String::new())
}

/// Find GpioInt (type 0) and GpioIo (type 1) descriptors (large resource 0x8C) in the AML.
fn find_gpio_users(info: &Info) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for &(addr, len) in &info.aml_tables {
        // SAFETY: firmware tables are identity mapped and `len` comes from their header.
        let aml = unsafe { core::slice::from_raw_parts(addr as *const u8, len) };
        let mut i = 36;
        while i + 23 < aml.len() {
            if aml[i] != 0x8C {
                i += 1;
                continue;
            }
            let u16at = |o: usize| u16::from_le_bytes([aml[i + o], aml[i + o + 1]]) as usize;
            let dlen = u16at(1);
            let end = i + 3 + dlen;
            let (kind, pin_off, name_off) = (aml[i + 4], u16at(14), u16at(17));
            if aml[i + 3] != 1 || kind > 1 || pin_off != 23 || name_off <= pin_off || dlen > 200 || end > aml.len() || i + name_off >= end {
                i += 1;
                continue;
            }
            let pins: Vec<String> = (0..(name_off - pin_off) / 2).map(|k| alloc::format!("{}", u16at(pin_off + 2 * k))).collect();
            let src: String = aml[i + name_off..end].iter().take_while(|&&b| b != 0).map(|&b| b as char).collect();
            if !src.is_ascii() || src.is_empty() {
                i += 1;
                continue;
            }
            let flags = u16at(7);
            let (dev, hid) = owning_device(aml, i);
            // Intel reference firmware keeps pin 0 in the template and patches the real pin at
            // run time (CreateWordField + GNUM(pad id)). Find the template's name and the
            // pad ids near where it's used.
            let mut extra = String::new();
            if kind == 0 && pins.iter().all(|p| p == "0") {
                if let Some(name) = buffer_name(aml, i) {
                    extra = alloc::format!(" [buffer {}{}]", name.iter().map(|&b| b as char).collect::<String>(), pin_hints(aml, name, i));
                }
                if flags & 6 == 4 || u16at(12) != 0 {
                    let from = i.saturating_sub(24);
                    let to = (end + 72).min(aml.len());
                    let hex: Vec<String> = aml[from..to].iter().map(|b| alloc::format!("{b:02x}")).collect();
                    out.push(alloc::format!("gpio map: hex around next line (from -{}): {}", i - from, hex.join("")));
                }
            }
            let what = if kind == 0 {
                alloc::format!("GpioInt {} {}", if flags & 1 != 0 { "edge" } else { "level" }, match (flags >> 1) & 3 { 0 => "high", 1 => "low", _ => "both" })
            } else {
                String::from("GpioIo")
            };
            out.push(alloc::format!("gpio map: {dev} ({hid}) {what} pin {} via {src}, debounce {}{extra}", pins.join(","), u16at(12)));
            i = end;
        }
    }
    out
}

/// `Name(XXXX, ResourceTemplate() {...})`: the 4-letter name of the buffer holding offset `at`.
fn buffer_name(aml: &[u8], at: usize) -> Option<[u8; 4]> {
    let ok = |b: u8| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_';
    (at.saturating_sub(16)..at.saturating_sub(5)).rev().find_map(|j| {
        (aml[j] == 0x08 && aml[j + 5] == 0x11 && aml[j + 1..j + 5].iter().all(|&b| ok(b))).then(|| [aml[j + 1], aml[j + 2], aml[j + 3], aml[j + 4]])
    })
}

/// Skylake/Kaby Lake GPIO pad id (as passed to GNUM etc.): 0x02GG00PP -> "GPP_C16" and (community, pad).
fn decode_pad_id(v: u32) -> Option<(String, &'static str, usize)> {
    let (top, group, pad) = (v >> 24, (v >> 16) & 0xFF, (v & 0xFFFF) as usize);
    if top != 0x02 || group > 7 || pad >= 24 || (v >> 8) & 0xFF != 0 {
        return None;
    }
    const G: [(&str, &str, usize); 8] = [("GPP_A", "A/B", 0), ("GPP_B", "A/B", 24), ("GPP_C", "C/D/E", 0), ("GPP_D", "C/D/E", 24), ("GPP_E", "C/D/E", 48), ("GPP_F", "F/G", 0), ("GPP_G", "F/G", 24), ("GPD", "GPD", 0)];
    let (gname, comm, base) = G[group as usize];
    Some((alloc::format!("{gname}{pad}"), comm, base + pad))
}

/// Uses of buffer `name` elsewhere in the table: owning device and any pad ids nearby.
fn pin_hints(aml: &[u8], name: [u8; 4], def_at: usize) -> String {
    let mut out = String::new();
    let mut i = 36;
    let mut n = 0;
    while let Some(off) = aml[i..].windows(4).position(|w| w == name) {
        let at = i + off;
        i = at + 4;
        if at + 64 > def_at && at < def_at {
            continue; // the definition itself
        }
        let win = &aml[at..(at + 96).min(aml.len())];
        let ids: Vec<String> = (0..win.len().saturating_sub(4))
            .filter(|&k| win[k] == 0x0C)
            .filter_map(|k| decode_pad_id(u32::from_le_bytes([win[k + 1], win[k + 2], win[k + 3], win[k + 4]])))
            .map(|(g, c, p)| alloc::format!("{g}={c} pad {p}"))
            .collect();
        let (dev, hid) = owning_device(aml, at);
        out += &alloc::format!("; used in {dev} ({hid}) {}", if ids.is_empty() { String::from("no pad id") } else { ids.join(" ") });
        n += 1;
        if n == 4 {
            break;
        }
    }
    out
}

/// The touchscreen's interrupt pad: (sideband port, pad index), from the firmware's
/// GpioInt for TPL1 when it names a real pin; else the pad `gpio watch` saw pulse with
/// every touch report (community 0xAE pad 64 = GPP_E16).
pub fn touch_irq_pad() -> (u64, usize) {
    let map = GPIO_MAP.lock();
    for line in map.iter().filter(|l| l.contains("TPL1") && l.contains("GpioInt")) {
        let pin = line.split(" pin ").nth(1).and_then(|r| r.split([' ', ',']).next()).and_then(|p| p.parse::<usize>().ok());
        match pin.and_then(|p| if p == 0 { None } else { pin_to_pad(p) }) {
            Some(("A/B", pad)) => return (0xAF, pad),
            Some(("C/D/E", pad)) => return (0xAE, pad),
            Some(("F/G", pad)) => return (0xAC, pad),
            _ => {}
        }
    }
    (0xAE, 64)
}

/// Sunrise Point-LP: ACPI GPIO pin number -> (community, pad) as used by `watch_gpio_pads`.
/// Groups are numbered in 24s: A 0, B 24, C 48, D 72, E 96, F 120, G 144.
fn pin_to_pad(pin: usize) -> Option<(&'static str, usize)> {
    match pin {
        0..=47 => Some(("A/B", pin)),
        48..=119 => Some(("C/D/E", pin - 48)),
        120..=151 => Some(("F/G", pin - 120)),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Power off (ACPI sleep state S5).
// ---------------------------------------------------------------------------

/// A register the FADT points at: I/O port or memory address.
#[derive(Debug, Clone, Copy, Default)]
struct Reg {
    memory: bool,
    address: u64,
}

#[derive(Debug, Default)]
pub struct Power {
    hw_reduced: bool,
    smi_cmd: u32,
    acpi_enable: u8,
    pm1a: Reg,
    pm1b: Reg,
    sleep_control: Reg,
    /// SLP_TYPa / SLP_TYPb for S5, from the DSDT.
    s5: Option<(u8, u8)>,
    flags: u32,
    /// PM1 event blocks: status register, then enable register at +len/2.
    pm1a_evt: Reg,
    pm1b_evt: Reg,
    pm1_evt_len: u8,
    sleep_status: Reg,
    /// General-purpose event block 0: status bytes, then enable bytes.
    gpe0: Reg,
    gpe0_len: u8,
    /// What the AML says about sleep and buttons (for `power`).
    notes: String,
}

static POWER: spin::Mutex<Option<Power>> = spin::Mutex::new(None);

unsafe fn gas(at: u64) -> Reg {
    // Generic Address Structure: space id, bit width, bit offset, access size, address.
    // SAFETY: inside the FADT (the caller checked its length).
    unsafe { Reg { memory: read::<u8>(at) == 0, address: read::<u64>(at + 4) } }
}

unsafe fn parse_fadt_power(t: u64, len: u32) -> Power {
    // SAFETY: offsets below are checked against the table length.
    unsafe {
        let mut p = Power {
            smi_cmd: read(t + 48),
            acpi_enable: read(t + 52),
            pm1a: Reg { memory: false, address: read::<u32>(t + 64) as u64 },
            pm1b: Reg { memory: false, address: read::<u32>(t + 68) as u64 },
            ..Default::default()
        };
        p.pm1a_evt = Reg { memory: false, address: read::<u32>(t + 56) as u64 };
        p.pm1b_evt = Reg { memory: false, address: read::<u32>(t + 60) as u64 };
        p.pm1_evt_len = read(t + 88);
        p.gpe0 = Reg { memory: false, address: read::<u32>(t + 80) as u64 };
        p.gpe0_len = read(t + 92);
        if len >= 232 {
            let g = gas(t + 220);
            if g.address != 0 {
                p.gpe0 = g;
            }
        }
        if len >= 116 {
            p.flags = read::<u32>(t + 112);
            p.hw_reduced = p.flags & (1 << 20) != 0;
        }
        if len >= 172 {
            let (a, b) = (gas(t + 148), gas(t + 160));
            if a.address != 0 {
                p.pm1a_evt = a;
            }
            if b.address != 0 {
                p.pm1b_evt = b;
            }
        }
        if len >= 268 {
            p.sleep_status = gas(t + 256);
        }
        if len >= 196 {
            let (a, b) = (gas(t + 172), gas(t + 184));
            if a.address != 0 {
                p.pm1a = a;
            }
            if b.address != 0 {
                p.pm1b = b;
            }
        }
        if len >= 256 {
            p.sleep_control = gas(t + 244);
        }
        p
    }
}

/// Find `Name(\_S5_, Package() { a, b, ... })` and return (a, b).
fn find_s5(aml: &[u8]) -> Option<(u8, u8)> {
    let at = aml.windows(4).position(|w| w == b"_S5_")?;
    let mut i = at + 4;
    if *aml.get(i)? != 0x12 {
        return None; // not a package
    }
    i += 1;
    i += ((aml[i] >> 6) + 1) as usize; // PkgLength
    i += 1; // NumElements
    let mut value = || -> Option<u8> {
        let v = match *aml.get(i)? {
            0x0A => {
                i += 1;
                *aml.get(i)?
            }
            0x00 => 0,
            0x01 => 1,
            b => b,
        };
        i += 1;
        Some(v)
    };
    let a = value()?;
    let b = value().unwrap_or(0);
    Some((a, b))
}

unsafe fn write_reg(r: Reg, bits16: bool, v: u16) {
    // SAFETY: the firmware told us this is the power-management register.
    unsafe {
        if r.memory {
            if bits16 {
                (r.address as *mut u16).write_volatile(v);
            } else {
                (r.address as *mut u8).write_volatile(v as u8);
            }
        } else if bits16 {
            x86_64::instructions::port::Port::<u16>::new(r.address as u16).write(v);
        } else {
            x86_64::instructions::port::Port::<u8>::new(r.address as u16).write(v as u8);
        }
    }
}

unsafe fn read_reg16(r: Reg) -> u16 {
    // SAFETY: see write_reg.
    unsafe {
        if r.memory {
            (r.address as *const u16).read_volatile()
        } else {
            x86_64::instructions::port::Port::<u16>::new(r.address as u16).read()
        }
    }
}

/// Switch off every wake-up source the firmware left armed (general-purpose events and
/// the RTC alarm) and clear pending ones, keeping only the power button. These registers
/// live in the always-on part of the chipset, so an armed event that keeps firing (GPE
/// 0x50 does, all the time) can turn the Surface straight back on after it switches off.
/// Returns which events were armed.
unsafe fn disarm_wake(p: &Power) -> String {
    use x86_64::instructions::port::Port;
    let mut armed: Vec<String> = Vec::new();
    // SAFETY: GPE0 / PM1 event registers from the FADT (I/O ports on this chipset).
    unsafe {
        if p.gpe0.address != 0 && !p.gpe0.memory && p.gpe0_len >= 2 {
            let half = p.gpe0_len as u16 / 2;
            let base = p.gpe0.address as u16;
            for i in 0..half {
                let mut en = Port::<u8>::new(base + half + i);
                let v = en.read();
                for b in 0..8 {
                    if v & (1 << b) != 0 {
                        armed.push(alloc::format!("GPE {:#x}", i * 8 + b));
                    }
                }
                en.write(0);
                Port::<u8>::new(base + i).write(0xFF);
            }
        }
        if p.pm1a_evt.address != 0 && p.pm1_evt_len >= 4 {
            let half = (p.pm1_evt_len / 2) as u64;
            let en = Reg { memory: p.pm1a_evt.memory, address: p.pm1a_evt.address + half };
            let v = read_reg16(en);
            if v & (1 << 10) != 0 {
                armed.push(String::from("RTC alarm"));
            }
            if v & (1 << 14) == 0 {
                armed.push(String::from("PCIe wake"));
            }
            // Keep only the power button (bit 8); bit 14 set = PCIe wake disabled.
            write_reg(en, true, (1 << 8) | (1 << 14));
            write_reg(p.pm1a_evt, true, 0xFFFF);
        }
    }
    if armed.is_empty() { String::from("none") } else { armed.join(", ") }
}

/// Pending wake/event status bits (read before anything clears them).
pub fn wake_reason() -> String {
    use x86_64::instructions::port::Port;
    let g = POWER.lock();
    let Some(p) = g.as_ref() else { return String::from("no FADT") };
    let mut out: Vec<String> = Vec::new();
    // SAFETY: PM1 / GPE0 status registers from the FADT; reads only.
    unsafe {
        if p.pm1a_evt.address != 0 {
            let sts = read_reg16(p.pm1a_evt);
            out.push(alloc::format!("PM1 status {sts:#06x}"));
            for (bit, name) in [(15, "wake"), (14, "PCIe wake"), (10, "RTC alarm"), (8, "power button"), (11, "power button override")] {
                if sts & (1 << bit) != 0 {
                    out.push(String::from(name));
                }
            }
        }
        if p.gpe0.address != 0 && !p.gpe0.memory {
            for i in 0..p.gpe0_len as u16 / 2 {
                let v = Port::<u8>::new(p.gpe0.address as u16 + i).read();
                for b in 0..8 {
                    if v & (1 << b) != 0 {
                        out.push(alloc::format!("GPE {:#x}", i * 8 + b));
                    }
                }
            }
        }
    }
    out.join(", ")
}

/// Why the Surface last restarted, from the chipset's reset status bits (PMC
/// GEN_PMCON_A/B at 00:1F.2, Sunrise Point layout) and the TCO watchdog status
/// (TCOBASE from SMBus 00:1F.4). Clears the sticky bits it reports, so the next
/// boot shows only what happened since. Returns a readable summary.
pub fn reset_cause() -> String {
    use crate::pci::{read32, write32};
    let mut out: Vec<String> = Vec::new();
    if read32(0, 0x1F, 2, 0) & 0xFFFF == 0x8086 && read32(0, 0x1F, 2, 8) >> 16 == 0x0580 {
        let a = read32(0, 0x1F, 2, 0xA0);
        let b = read32(0, 0x1F, 2, 0xA4);
        out.push(alloc::format!("PMCON_A {a:#010x} B {b:#010x}"));
        if a & (1 << 24) != 0 {
            out.push(String::from("global reset"));
        }
        if b & (1 << 9) != 0 {
            out.push(String::from("host reset (warm restart, or the CPU shut down: triple fault)"));
        }
        if b & (1 << 1) != 0 {
            out.push(String::from("power failure"));
        }
        if b & (1 << 14) != 0 {
            out.push(String::from("standby power failure"));
        }
        if b & (1 << 2) != 0 {
            out.push(String::from("RTC battery was dead"));
        }
        // Write-1-to-clear: write back what was read, which clears exactly these.
        write32(0, 0x1F, 2, 0xA0, a & !(1 << 18) | (a & (1 << 24)));
        write32(0, 0x1F, 2, 0xA4, b);
    } else {
        out.push(String::from("no PMC at 00:1F.2"));
    }
    let (id4, class4) = (read32(0, 0x1F, 4, 0), read32(0, 0x1F, 4, 8));
    let hidden = id4 & 0xFFFF != 0x8086 || class4 >> 16 != 0x0C05;
    // Firmware may hide the SMBus device; its TCO block then usually stays at the
    // chipset's default 0x400 (reading it changes nothing).
    let is_pmc = read32(0, 0x1F, 2, 0) & 0xFFFF == 0x8086 && read32(0, 0x1F, 2, 8) >> 16 == 0x0580;
    if hidden && !is_pmc {
        out.push(alloc::format!("no SMBus at 00:1F.4 (id {id4:#010x} class {class4:#010x})"));
    } else {
        let (raw, ctl) = if hidden { (0x400, 0) } else { (read32(0, 0x1F, 4, 0x50), read32(0, 0x1F, 4, 0x54)) };
        if hidden {
            out.push(String::from("SMBus hidden, TCO assumed at 0x400"));
        }
        let base = (raw & 0xFFE0) as u16;
        if base == 0 {
            out.push(alloc::format!("TCO base 0 (raw {raw:#x}, ctl {ctl:#x})"));
        } else {
            // SAFETY: TCO registers in the chipset's I/O space, from TCOBASE.
            use x86_64::instructions::port::Port;
            let (sts1, sts2, cnt) = unsafe {
                (Port::<u16>::new(base + 4).read(), Port::<u16>::new(base + 6).read(), Port::<u16>::new(base + 8).read())
            };
            out.push(alloc::format!("TCO {base:#x}: sts1 {sts1:#06x} sts2 {sts2:#06x} cnt {cnt:#06x}"));
            if sts2 & (1 << 1) != 0 {
                out.push(String::from("WATCHDOG (TCO second timeout) reset the Surface"));
            }
            out.push(String::from(if cnt & (1 << 11) != 0 { "watchdog halted" } else { "WATCHDOG RUNNING" }));
            // SAFETY: as above; SECOND_TO_STS is write-1-to-clear.
            unsafe { Port::<u16>::new(base + 6).write(sts2 & (1 << 1)) };
        }
    }
    // Machine-check banks can survive a warm reset: a hardware error before it shows here.
    let mc = crate::interrupts::machine_check_banks();
    if !mc.is_empty() {
        out.push(alloc::format!("MACHINE CHECK left over: {mc}"));
    }
    out.join(", ")
}

/// At boot: we don't handle firmware events, so nothing should be able to wake the
/// Surface from off except the power button.
pub fn disarm_wake_at_boot() -> String {
    crate::println!("power: what woke the Surface (pending at boot): {}", wake_reason());
    match POWER.lock().as_ref() {
        // SAFETY: see disarm_wake.
        Some(p) => unsafe { disarm_wake(p) },
        None => String::from("no FADT"),
    }
}

/// Describe how we would power off (for the `shutdown` message).
pub fn power_summary() -> String {
    match POWER.lock().as_ref() {
        None => String::from("no FADT"),
        Some(p) => power_summary_locked(p),
    }
}

/// Try to switch the machine off with ACPI S5. Returns if that didn't work.
pub fn power_off() {
    let Some(p) = POWER.lock().take() else { return };
    let Some((a, b)) = p.s5 else { return };
    x86_64::instructions::interrupts::disable();
    // SAFETY: registers from the FADT; this is the documented S5 entry sequence.
    unsafe {
        disarm_wake(&p);
        if p.sleep_control.address != 0 && (p.hw_reduced || p.pm1a.address == 0) {
            // Hardware-reduced ACPI: SLP_TYP in bits 2-4, SLP_EN bit 5.
            write_reg(p.sleep_control, false, (((a & 7) as u16) << 2) | 1 << 5);
        }
        if p.pm1a.address != 0 {
            // Make sure ACPI mode is on (SCI_EN), or the write may be ignored.
            if read_reg16(p.pm1a) & 1 == 0 && p.smi_cmd != 0 && p.acpi_enable != 0 {
                x86_64::instructions::port::Port::<u8>::new(p.smi_cmd as u16).write(p.acpi_enable);
                crate::time::busy_wait_us(100_000);
            }
            let keep = read_reg16(p.pm1a) & !(0x1C00 | 0x2000);
            if p.pm1b.address != 0 {
                let keep_b = read_reg16(p.pm1b) & !(0x1C00 | 0x2000);
                write_reg(p.pm1b, true, keep_b | ((b as u16 & 7) << 10) | 1 << 13);
            }
            write_reg(p.pm1a, true, keep | ((a as u16 & 7) << 10) | 1 << 13);
        }
    }
    crate::time::busy_wait_us(1_000_000);
}

/// Whether the firmware has handed its events to the OS ("ACPI mode"). Until then the
/// firmware takes the embedded controller's events itself. `enable`: ask for the handover,
/// as every OS does at its start.
pub fn acpi_mode(enable: bool) -> Option<bool> {
    let g = POWER.lock();
    let p = g.as_ref().filter(|p| p.pm1a.address != 0)?;
    // SAFETY: registers from the FADT; the write is the documented handover request.
    unsafe {
        if enable && read_reg16(p.pm1a) & 1 == 0 && p.smi_cmd != 0 && p.acpi_enable != 0 {
            x86_64::instructions::port::Port::<u8>::new(p.smi_cmd as u16).write(p.acpi_enable);
            for _ in 0..300 {
                if read_reg16(p.pm1a) & 1 != 0 {
                    break;
                }
                crate::time::busy_wait_us(1000);
            }
        }
        Some(read_reg16(p.pm1a) & 1 != 0)
    }
}

unsafe fn read_reg_at(r: Reg, offset: u64) -> u16 {
    // SAFETY: see write_reg.
    unsafe { read_reg16(Reg { memory: r.memory, address: r.address + offset }) }
}

/// `power`: what the firmware says about power states and buttons.
pub fn power_info() -> String {
    let g = POWER.lock();
    let Some(p) = g.as_ref() else { return String::from("no FADT") };
    let half = (p.pm1_evt_len / 2) as u64;
    // SAFETY: PM1 event registers from the FADT; reading has no side effects.
    let (sts, en) = unsafe {
        if p.pm1a_evt.address != 0 { (read_reg_at(p.pm1a_evt, 0), read_reg_at(p.pm1a_evt, half)) } else { (0, 0) }
    };
    alloc::format!(
        "{}\nGPE0 block {:#x} (len {})\nFADT flags {:#x}: power button {}, sleep button {}, low-power S0 idle {}\nPM1a event {:#x} (len {}): status {:#06x}, enable {:#06x}; sleep status reg {:#x}\nfirmware describes: {}",
        power_summary_locked(p),
        p.gpe0.address,
        p.gpe0_len,
        p.flags,
        if p.flags & (1 << 4) != 0 { "is a device (not fixed)" } else { "fixed (PM1 status bit 8)" },
        if p.flags & (1 << 5) != 0 { "is a device or none" } else { "fixed" },
        if p.flags & (1 << 21) != 0 { "yes (Modern Standby)" } else { "no" },
        p.pm1a_evt.address,
        p.pm1_evt_len,
        sts,
        en,
        p.sleep_status.address,
        if p.notes.is_empty() { "none of the known ones" } else { &p.notes }
    ) + "\n" + &GPIO_MAP.lock().join("\n")
}

fn power_summary_locked(p: &Power) -> String {
    alloc::format!(
        "{} ACPI, S5 type {:?}, PM1a {:#x}, sleep control {:#x}",
        if p.hw_reduced { "hardware-reduced" } else { "full" },
        p.s5,
        p.pm1a.address,
        p.sleep_control.address
    )
}

/// `power pins SECONDS`: log every change of a GPIO input, reading only (`watch_gpio_pads`
/// also clears status bits other drivers wait for). To find what a button is wired to.
pub fn watch_pins(seconds: u64) {
    for line in GPIO_MAP.lock().clone() {
        crate::println!("{line}");
    }
    const COMMUNITIES: [(u64, usize, &str); 4] = [(0xAF, 48, "A/B"), (0xAE, 72, "C/D/E"), (0xAD, 12, "GPD"), (0xAC, 32, "F/G")];
    // SAFETY: PCH sideband (PCR) registers, below 4 GiB so identity mapped; reads only.
    let read = |pid: u64, pad: usize| unsafe { ((0xFD00_0000 + (pid << 16) + 0x400 + pad as u64 * 8) as *const u32).read_volatile() };
    let look = || -> Vec<Vec<u32>> { COMMUNITIES.iter().map(|&(pid, n, _)| (0..n).map(|p| read(pid, p)).collect()).collect() };
    let mut last = look();
    let mut count: Vec<Vec<u32>> = last.iter().map(|c| alloc::vec![0; c.len()]).collect();
    let t0 = crate::time::uptime_ms();
    crate::println!("power pins: watching for {seconds} s");
    while crate::time::uptime_ms() < t0 + seconds * 1000 {
        crate::sched::sleep_ms(5);
        if crate::term::interrupted() {
            return;
        }
        let now = look();
        for (c, &(pid, _, name)) in COMMUNITIES.iter().enumerate() {
            for (pad, (&a, &b)) in last[c].iter().zip(&now[c]).enumerate() {
                // Bit 1: the input. Lines that never rest (touch, buses) are dropped soon.
                if (a ^ b) & 2 == 0 || count[c][pad] >= 12 {
                    continue;
                }
                count[c][pad] += 1;
                crate::println!("power pins: {} ms, {name} pad {pad} (port {pid:#x}) is {} (DW0 {b:08x})", crate::time::uptime_ms() - t0, b >> 1 & 1);
            }
        }
        last = now;
    }
    crate::println!("power pins: done");
}

/// Watch every chipset GPIO pad (Sunrise Point-LP, the Surface Go's PCH) and log each
/// change of its input state: finds which pin the power button is wired to.
/// Pads are read through the sideband register window at 0xFD00_0000.
pub fn watch_gpio_pads() {
    const SBREG: u64 = 0xFD00_0000;
    // (sideband port id, pad count, first group name)
    const COMMUNITIES: [(u64, usize, &str); 4] = [(0xAF, 48, "A/B"), (0xAE, 72, "C/D/E"), (0xAD, 12, "GPD"), (0xAC, 32, "F/G")];
    let read = |pid: u64, pad: usize| -> u32 {
        // SAFETY: PCH sideband (PCR) registers, below 4 GiB so identity mapped; reads only.
        unsafe { ((SBREG + (pid << 16) + 0x400 + pad as u64 * 8) as *const u32).read_volatile() }
    };
    let snapshot = || -> Vec<Vec<u32>> { COMMUNITIES.iter().map(|&(pid, n, _)| (0..n).map(|p| read(pid, p)).collect()).collect() };
    let mut last = snapshot();
    // Which pads the firmware's devices use, so a changing pad can be named.
    let map = GPIO_MAP.lock().clone();
    for line in &map {
        crate::println!("{line}");
    }
    let owner = |name: &str, pad: usize| -> String {
        for line in &map {
            let Some(pins) = line.split(" pin ").nth(1).and_then(|r| r.split(' ').next()) else { continue };
            if pins.split(',').filter_map(|p| p.parse::<usize>().ok()).filter(|&p| p != 0).any(|p| pin_to_pad(p) == Some((name, pad))) {
                return String::from(line.trim_start_matches("gpio map: ").split(" GpioInt").next().unwrap_or("").split(" GpioIo").next().unwrap_or(""));
            }
        }
        String::new()
    };
    // GPIO-mode input pads (PMODE 0, RX enabled), per community.
    for (ci, &(pid, _, name)) in COMMUNITIES.iter().enumerate() {
        let inputs: Vec<String> = last[ci]
            .iter()
            .enumerate()
            .filter(|&(_, &v)| v & 0x1C00 == 0 && v & 0x200 == 0)
            .map(|(p, &v)| alloc::format!("{p}={}", (v >> 1) & 1))
            .collect();
        crate::println!("gpio watch: community {pid:#x} ({name}) GPIO inputs: {}", inputs.join(" "));
    }
    let mut since: Vec<Vec<u64>> = COMMUNITIES.iter().map(|&(_, n, _)| alloc::vec![0u64; n]).collect();
    let mut count: Vec<Vec<u32>> = COMMUNITIES.iter().map(|&(_, n, _)| alloc::vec![0u32; n]).collect();
    // Interrupt status (GPI_IS, 0x100) and ACPI event status (GPI_GPE_STS, 0x140), one dword
    // per group of 24 pads. They latch an edge even when it's too short for polling to see.
    let reg = |pid: u64, off: u64| (SBREG + (pid << 16) + off) as *mut u32;
    let groups = |n: usize| (n + 23) / 24;
    let mut seen: Vec<[u32; 2]> = COMMUNITIES.iter().map(|_| [0u32; 2]).collect::<Vec<_>>().into_iter().flat_map(|x| [x, x, x]).collect();
    while !crate::term::interrupted() {
        crate::sched::sleep_ms(5);
        let now = snapshot();
        let t = crate::time::uptime_ms();
        for (ci, &(pid, n, name)) in COMMUNITIES.iter().enumerate() {
            for (pad, (&a, &b)) in last[ci].iter().zip(now[ci].iter()).enumerate() {
                if (a ^ b) & 2 == 0 {
                    continue;
                }
                count[ci][pad] += 1;
                let c = count[ci][pad];
                if ci == 1 && pad == 64 && c > 4 {
                    continue; // touch controller's interrupt line, pulses all the time
                }
                // Bus lines (I2C etc.) toggle constantly: stop after 6 changes.
                if c > 6 && b & 0x1C00 != 0 {
                    if c == 7 {
                        crate::println!("gpio watch: community {pid:#x} ({name}) pad {pad} native function, toggles a lot, muted");
                    }
                    continue;
                }
                let held = t - since[ci][pad];
                since[ci][pad] = t;
                crate::println!(
                    "gpio watch: t={t} ms community {pid:#x} ({name}) pad {pad} input {} after {held} ms (DW0 {b:08x}) {}",
                    (b >> 1) & 1,
                    owner(name, pad)
                );
            }
            for g in 0..groups(n) as u64 {
                for (off, what) in [(0x100u64, "interrupt"), (0x140, "ACPI event")] {
                    // SAFETY: PCH GPIO community status registers (write 1 to clear).
                    let v = unsafe { reg(pid, off + g * 4).read_volatile() };
                    if v == 0 || v == u32::MAX {
                        continue;
                    }
                    unsafe { reg(pid, off + g * 4).write_volatile(v) };
                    // Report each pad once: some (touch, sensors) fire all the time.
                    let k = if off == 0x100 { 0 } else { 1 };
                    let slot = &mut seen[ci * 3 + g as usize][k];
                    let v = v & !*slot;
                    *slot |= v;
                    if v == 0 {
                        continue;
                    }
                    let pads: Vec<String> = (0..24).filter(|b| v & (1 << b) != 0).map(|b| alloc::format!("{}", g as usize * 24 + b)).collect();
                    crate::println!("gpio watch: t={t} ms community {pid:#x} ({name}) {what} status pads [{}]", pads.join(","));
                }
            }
        }
        last = now;
    }
}
