//! `hw`: a read-only look at where the cameras and sensors sit. It lists the ACPI devices
//! (names and hardware IDs), every hardware-ID-like string in the AML, the I2C devices the
//! firmware describes with the device that owns them, which addresses answer on the I2C
//! controllers the touchscreen doesn't use, and the camera / sensor hub PCI functions.
//! Nothing is written to any device; I2C probing is a one-byte read.

use crate::{acpi, pci, println};
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

fn tables() -> Vec<&'static [u8]> {
    acpi::aml_tables()
        .into_iter()
        // SAFETY: firmware tables are identity mapped and the length comes from their header.
        .map(|(a, l)| unsafe { core::slice::from_raw_parts(a as *const u8, l) })
        .collect()
}

/// Decode an AML PkgLength at `at`: (length, bytes used).
fn pkg_len(aml: &[u8], at: usize) -> Option<(usize, usize)> {
    let lead = *aml.get(at)? as usize;
    let extra = lead >> 6;
    let mut len = if extra == 0 { lead & 0x3F } else { lead & 0x0F };
    for k in 0..extra {
        len |= (*aml.get(at + 1 + k)? as usize) << (4 + 8 * k);
    }
    Some((len, 1 + extra))
}

fn is_name_char(b: u8) -> bool {
    b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_'
}

/// The value right after a `_HID`/`_CID`/`_ADR` name: string, EISA id, integer or method.
fn value_after(aml: &[u8], at: usize) -> String {
    let rest = &aml[at..aml.len().min(at + 40)];
    match rest.first() {
        Some(0x0D) => rest[1..].iter().take_while(|&&b| b != 0 && b.is_ascii_graphic()).map(|&b| b as char).collect(),
        Some(0x0C) if rest.len() >= 5 => {
            let v = u32::from_le_bytes([rest[1], rest[2], rest[3], rest[4]]);
            // EISA ids look like "PNP0C50"; otherwise it's a plain number.
            let id = acpi::nearest_hid(&[b'_', b'H', b'I', b'D', 0x0C, rest[1], rest[2], rest[3], rest[4]]);
            if id.chars().take(3).all(|c| c.is_ascii_uppercase()) { id } else { format!("{v:#x}") }
        }
        Some(0x0B) if rest.len() >= 3 => format!("{:#x}", u16::from_le_bytes([rest[1], rest[2]])),
        Some(0x0A) if rest.len() >= 2 => format!("{:#x}", rest[1]),
        Some(0x00) => String::from("0"),
        Some(0x01) => String::from("1"),
        _ => String::from("(computed)"),
    }
}

/// Every `Device()` in the AML that has a _HID (or _CID), as "NAME hid [cid]".
fn devices(aml: &[u8]) -> Vec<String> {
    let mut out = Vec::new();
    let mut i = 36;
    while i + 8 < aml.len() {
        if aml[i] != 0x5B || aml[i + 1] != 0x82 {
            i += 1;
            continue;
        }
        let Some((plen, used)) = pkg_len(aml, i + 2) else { break };
        let end = (i + 2 + plen).min(aml.len());
        let mut n = i + 2 + used;
        while n < aml.len() && (aml[n] == b'\\' || aml[n] == b'^') {
            n += 1;
        }
        let seg = match aml.get(n) {
            Some(0x2E) => n + 5,
            Some(0x2F) => n + 2 + 4 * (aml.get(n + 1).copied().unwrap_or(1) as usize).saturating_sub(1),
            _ => n,
        };
        let Some(name) = aml.get(seg..seg + 4) else { break };
        if !name.iter().all(|&b| is_name_char(b)) || plen < 6 {
            i += 2;
            continue;
        }
        let name: String = name.iter().map(|&b| b as char).collect();
        // Look only at the device's own head (before any nested Device()).
        let body_start = seg + 4;
        let mut head_end = end.min(body_start + 400);
        if let Some(p) = aml[body_start..head_end].windows(2).position(|w| w == [0x5B, 0x82]) {
            head_end = body_start + p;
        }
        let head = &aml[body_start..head_end];
        let find = |key: &[u8]| -> Option<String> {
            let p = head.windows(4).position(|w| w == key)?;
            // `Method (_HID ...)`: opcode 0x14 then PkgLength right before the name.
            let method = (1..=4).any(|k| p >= k && head[p - k] == 0x14);
            Some(if method && head.get(p + 4).is_some_and(|&b| b < 0x0A || b > 0x0D) {
                String::from("(method)")
            } else {
                value_after(aml, body_start + p + 4)
            })
        };
        let hid = find(b"_HID");
        let cid = find(b"_CID");
        let adr = find(b"_ADR");
        if hid.is_some() || cid.is_some() {
            let mut s = format!("{name} {}", hid.unwrap_or_default());
            if let Some(c) = cid {
                s.push_str(&format!(" cid {c}"));
            }
            if let Some(a) = adr {
                s.push_str(&format!(" adr {a}"));
            }
            out.push(s);
        }
        i += 2;
    }
    out
}

/// Strings that look like hardware ids (INT3472, OVTI5693, MSHW0091, ...), anywhere in the AML.
fn id_strings(aml: &[u8], into: &mut Vec<String>) {
    let mut i = 0;
    while i + 10 < aml.len() {
        if aml[i] != 0x0D {
            i += 1;
            continue;
        }
        let s: Vec<u8> = aml[i + 1..].iter().take(12).take_while(|&&b| b != 0).copied().collect();
        let ok_len = (7..=8).contains(&s.len()) && aml.get(i + 1 + s.len()) == Some(&0);
        let letters = s.iter().take_while(|b| b.is_ascii_uppercase()).count();
        let digits_ok = s[letters.min(s.len())..].iter().all(|b| b.is_ascii_digit() || (b'A'..=b'F').contains(b));
        if ok_len && (3..=4).contains(&letters) && s.len() - letters == 4 && digits_ok {
            let id: String = s.iter().map(|&b| b as char).collect();
            if !into.contains(&id) {
                into.push(id);
            }
        }
        i += 1;
    }
}

pub fn hw() {
    // 1. PCI: the camera unit (IPU3) and any sensor hub.
    println!("PCI camera and sensor functions:");
    for d in pci::scan() {
        let what = match (d.vendor, d.device) {
            (0x8086, 0x1919) => "Intel IPU3 (camera imaging unit)",
            (0x8086, 0x9D32) => "Intel CIO2 (camera CSI-2 receiver)",
            (0x8086, 0x9D35) => "Intel ISH (integrated sensor hub)",
            (0x8086, 0x9D60..=0x9D65) => continue,
            _ if d.class == 0x11 || d.class == 0x04 || d.class == 0x0C && d.subclass == 0x80 => "",
            _ => continue,
        };
        println!(
            "  {:02x}:{:02x}.{} {:04x}:{:04x} class {:02x}.{:02x} {} {what}",
            d.bus, d.dev, d.func, d.vendor, d.device, d.class, d.subclass, d.description()
        );
    }

    let aml = tables();

    // 2. ACPI devices with ids.
    let mut all: Vec<String> = Vec::new();
    for t in &aml {
        all.extend(devices(t));
    }
    println!("ACPI devices with ids ({}):", all.len());
    for chunk in all.chunks(4) {
        println!("  {}", chunk.join("  |  "));
    }

    // 3. Id-like strings (camera sensors and PMICs are often picked at run time from these).
    let mut ids: Vec<String> = Vec::new();
    for t in &aml {
        id_strings(t, &mut ids);
    }
    ids.sort();
    println!("Hardware id strings in the AML ({}):", ids.len());
    for chunk in ids.chunks(10) {
        println!("  {}", chunk.join(" "));
    }

    // 4. I2C devices in ACPI, with the device that owns each.
    println!("I2C devices in ACPI:");
    for t in &aml {
        let mut i = 36;
        while i + 20 < t.len() {
            if t[i] != 0x8E || !(1..=2).contains(&t[i + 3]) || t[i + 5] != 1 {
                i += 1;
                continue;
            }
            let dlen = u16::from_le_bytes([t[i + 1], t[i + 2]]) as usize;
            let tlen = u16::from_le_bytes([t[i + 10], t[i + 11]]) as usize;
            let end = i + 3 + dlen;
            if tlen < 6 || dlen < 16 || end > t.len() {
                i += 1;
                continue;
            }
            let speed = u32::from_le_bytes([t[i + 12], t[i + 13], t[i + 14], t[i + 15]]);
            let addr = u16::from_le_bytes([t[i + 16], t[i + 17]]);
            let ctrl: String = t[(i + 12 + tlen).min(end)..end].iter().take_while(|&&b| b != 0).map(|&b| b as char).collect();
            if ctrl.is_empty() || !ctrl.is_ascii() || speed == 0 || addr > 0x3FF {
                i += 1;
                continue;
            }
            let (dev, hid) = acpi::owning_device(t, i);
            println!("  {dev:4} {:10} {ctrl} addr {addr:#04x} {} kHz", if hid.is_empty() { "?" } else { &hid }, speed / 1000);
            i = end;
        }
    }

    // 5. Which addresses answer on the I2C controllers the touchscreen doesn't use.
    let buses = crate::touch::SPARE_BUSES.lock();
    if buses.is_empty() {
        println!("I2C scan: no spare I2C controllers");
    }
    for bus in buses.iter() {
        let mut found: Vec<String> = Vec::new();
        for addr in 0x08..0x78u8 {
            let mut b = [0u8; 1];
            if bus.read(addr, &mut b).is_ok() {
                found.push(format!("{addr:#04x}"));
            }
        }
        println!("I2C{} answers at: {}", bus.index, if found.is_empty() { String::from("nothing") } else { found.join(" ") });
    }
}

pub fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len() * 4 / 3 + 4);
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for k in 0..4 {
            if k <= c.len() {
                out.push(T[(n >> (18 - 6 * k)) as usize & 63] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// `acpi dump`: send the DSDT and SSDTs to the PC (network console only, not the screen)
/// as `@@AML name offset total base64` lines, for `zarus.py acpidump` to save as files.
/// Lets us read the firmware's camera and sensor descriptions with a real AML disassembler.
pub fn dump_aml() {
    let aml = tables();
    let total: usize = aml.iter().map(|t| t.len()).sum();
    let need = total * 4 / 3 + total / 192 * 40 + 4096;
    let room = crate::net::log_room();
    if room < need {
        println!("acpi dump: needs {} KiB of network log, only {} KiB left; reboot and dump first", need >> 10, room >> 10);
        return;
    }
    println!("acpi dump: sending {} tables, {} KiB, to the PC", aml.len(), total >> 10);
    for (n, t) in aml.iter().enumerate() {
        let sig: String = t[..4].iter().map(|&b| b as char).collect();
        let oem: String = t[16..24].iter().map(|&b| if b.is_ascii_alphanumeric() { b as char } else { '_' }).collect();
        let name = format!("{n:02}-{sig}-{oem}");
        for (k, c) in t.chunks(192).enumerate() {
            let line = format!("@@AML {name} {} {} {}\n", k * 192, t.len(), base64(c));
            if !crate::net::log_raw(&line) {
                println!("acpi dump: network log full, stopped");
                return;
            }
            if k % 32 == 31 {
                crate::sched::sleep_ms(5);
            }
        }
    }
    crate::net::log_raw("@@AML END\n");
    println!("acpi dump: done");
}
