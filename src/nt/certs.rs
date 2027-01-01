//! crypt32's Unix half: the trusted root certificate authorities.
//!
//! Wine's crypt32 asks its Unix half for the host's root certificates (enum_root_certs,
//! one DER certificate per call) to fill the Windows "Root" store. Ours come from
//! \ZARUS\CACERTS.PEM (Mozilla's list, assets/cacerts.pem). Chromium browsers carry
//! their own root list and get only the owner's extra authorities (LOCALCA.PEM); other
//! programs that check certificates through CryptoAPI get both.
//!
//! Calls (Wine 9.0 dlls/crypt32/unixlib.c): 0 process_attach, 1 process_detach,
//! 2-5 PFX import (open/import key/import cert/close: not here), 6 enum_root_certs.

use alloc::collections::BTreeMap;
use alloc::sync::Arc;
use alloc::vec::Vec;
use spin::Mutex;
use x86_64::instructions::interrupts;

use super::{write_u32, Status, STATUS_NOT_IMPLEMENTED, STATUS_NO_MORE_ENTRIES};

/// The certificates (DER), read once.
static CERTS: Mutex<Option<Arc<Vec<Vec<u8>>>>> = Mutex::new(None);
/// Per process: how many it has had (Wine asks until NO_MORE_ENTRIES), since when.
static NEXT: Mutex<BTreeMap<u64, (usize, u64)>> = Mutex::new(BTreeMap::new());

pub fn unix_call(code: u32, args: u64) -> Option<Status> {
    match code {
        0 | 1 => Some(0),
        6 => Some(enum_root_certs(args)),
        2..=5 => Some(STATUS_NOT_IMPLEMENTED),
        _ => None,
    }
}

/// The owner's own extra authorities (sysfiles LOCALCA), read once.
static LOCAL: Mutex<Option<Arc<Vec<Vec<u8>>>>> = Mutex::new(None);

fn local() -> Arc<Vec<Vec<u8>>> {
    if let Some(c) = interrupts::without_interrupts(|| LOCAL.lock().clone()) {
        return c;
    }
    let list = Arc::new(parse_pem(crate::sysfiles::bytes(crate::sysfiles::LOCALCA)));
    interrupts::without_interrupts(|| *LOCAL.lock() = Some(list.clone()));
    list
}

fn certs() -> Arc<Vec<Vec<u8>>> {
    if let Some(c) = interrupts::without_interrupts(|| CERTS.lock().clone()) {
        return c;
    }
    let pem = crate::sysfiles::bytes(crate::sysfiles::CACERTS);
    let mut all = parse_pem(pem);
    all.extend(local().iter().cloned());
    let list = Arc::new(all);
    interrupts::without_interrupts(|| *CERTS.lock() = Some(list.clone()));
    list
}

/// struct enum_root_certs_params { void *buffer; DWORD size; DWORD *needed; }
fn enum_root_certs(args: u64) -> Status {
    let (Some(buf), Some(size), Some(needed)) = (super::read_u64(args), super::read_u32(args + 8), super::read_u64(args + 16)) else {
        return super::STATUS_ACCESS_VIOLATION;
    };
    let pid = crate::user::current_pid();
    // Chromium browsers check certificates against their own root list (Chrome Root
    // Store) and only add what the owner trusts locally. Wine's import hashes each
    // certificate through CryptoAPI, which loads and unloads rsaenh.dll ~20 times a
    // certificate: minutes for Mozilla's 113, stalling the browser's first https page.
    // They get only the owner's own authorities (\ZARUS\LOCALCA.PEM).
    let own = crate::user::with_process(|p| p.name.clone()).is_some_and(|n| super::profiles::own_roots(&n));
    let list = if own { local() } else { certs() };
    let (k, t0) = interrupts::without_interrupts(|| NEXT.lock().get(&pid).copied()).unwrap_or((0, crate::time::uptime_ms()));
    if k % 16 == 0 {
        use core::fmt::Write;
        interrupts::without_interrupts(|| {
            let _ = writeln!(crate::serial::SERIAL.lock(), "  [wine] trusted root certificate {k} asked for at {} ms", crate::time::uptime_ms());
        });
    }
    let Some(der) = list.get(k) else {
        interrupts::without_interrupts(|| NEXT.lock().remove(&pid));
        crate::cprint!(crate::framebuffer::colors::DIM, "  [wine] {} trusted root certificates given in {} ms\n", list.len(), crate::time::uptime_ms() - t0);
        return STATUS_NO_MORE_ENTRIES;
    };
    if !write_u32(needed, der.len() as u32) {
        return super::STATUS_ACCESS_VIOLATION;
    }
    // Too small: Wine grows its buffer and asks again for the same one.
    if der.len() <= size as usize {
        if !crate::user::write_user(buf, der) {
            return super::STATUS_ACCESS_VIOLATION;
        }
        interrupts::without_interrupts(|| NEXT.lock().insert(pid, (k + 1, t0)));
    }
    0
}

/// The certificates in a PEM file, as DER.
fn parse_pem(text: &[u8]) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    let mut body: Option<Vec<u8>> = None;
    for line in text.split(|&b| b == b'\n') {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if line == b"-----BEGIN CERTIFICATE-----" {
            body = Some(Vec::new());
        } else if line == b"-----END CERTIFICATE-----" {
            if let Some(der) = body.take().and_then(|b| base64(&b)) {
                out.push(der);
            }
        } else if let Some(b) = body.as_mut() {
            b.extend_from_slice(line);
        }
    }
    out
}

fn base64(text: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0);
    for &c in text {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' | b' ' | b'\t' => continue,
            _ => return None,
        };
        acc = acc << 6 | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}
