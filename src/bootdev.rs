//! Where the firmware started us from, and the firmware boot entries for an install
//! on the internal SSD. Everything here runs BEFORE ExitBootServices (no heap: fixed
//! buffers only).
//!
//! - `early()` notes whether we were started from the SSD (an NVMe device path) and
//!   which partition (its GUID), for `fat::boot_volume()`.
//! - "Restart into Windows": the running OS leaves `\ZARUS\NEXTWIN.TXT` on the
//!   disk it started from; at the next start we delete it, set the firmware's
//!   BootNext to Windows Boot Manager and restart, so the FIRMWARE starts Windows
//!   (BitLocker sees a normal Windows start; it would ask for its recovery key if
//!   we started Windows' loader ourselves).
//! - Boot entry: when an SSD partition holds `\ZARUS\BOOTSET.TXT` (written by
//!   `install ssd`), a firmware entry "Zarus OS" pointing at that partition's
//!   `\EFI\BOOT\BOOTX64.EFI` is made (or fixed) and put first in BootOrder. Other
//!   entries (Windows Boot Manager, USB) keep their order behind it.
//!
//! Only firmware variables are written here (and the one marker file deleted);
//! never a disk block.

use core::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use uefi::boot::{self, OpenProtocolAttributes, OpenProtocolParams, SearchType};
use uefi::proto::device_path::DevicePath;
use uefi::proto::loaded_image::LoadedImage;
use uefi::proto::media::file::{File, FileAttribute, FileMode};
use uefi::proto::media::fs::SimpleFileSystem;
use uefi::runtime::{self, ResetType, VariableAttributes, VariableVendor};
use uefi::{CStr16, Handle, Identify, Status};

/// What the firmware calls our entry.
pub const DESCRIPTION: &str = "Zarus OS";
const LOADER: &str = "\\EFI\\BOOT\\BOOTX64.EFI";
pub const NEXTWIN: &str = "NEXTWIN.TXT";
pub const BOOTSET: &str = "BOOTSET.TXT";
/// On the stick: "an install was just made on the SSD, make its boot entry".
pub const SSDINST: &str = "SSDINST.TXT";

static FROM_NVME: AtomicBool = AtomicBool::new(false);
static HAVE_GUID: AtomicBool = AtomicBool::new(false);
static GUID: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];
/// What happened to the boot entry (see `report`).
static ENTRY: AtomicU8 = AtomicU8::new(0);
static ENTRY_NUM: AtomicU64 = AtomicU64::new(0);
/// BootOrder as the firmware left it (count in the low byte, then up to 3 entries).
static ORDER_SEEN: AtomicU64 = AtomicU64::new(0);

/// The firmware's boot order as it was at this start, e.g. "0002 0000 0001".
pub fn order_seen() -> alloc::string::String {
    let v = ORDER_SEEN.load(Ordering::Relaxed);
    let n = (v & 0xFF).min(3) as usize;
    (0..n).map(|i| alloc::format!("{:04X}", (v >> (8 + 16 * i)) & 0xFFFF)).collect::<alloc::vec::Vec<_>>().join(" ")
}

/// "Restart into Windows" found no Windows Boot Manager entry.
static NO_WINDOWS: AtomicBool = AtomicBool::new(false);

const E_NONE: u8 = 0;
const E_OK: u8 = 1;
const E_MADE: u8 = 2;
const E_FAILED: u8 = 3;

/// (started from an NVMe device, the partition's GUID)
pub fn booted() -> (bool, Option<[u8; 16]>) {
    let guid = HAVE_GUID.load(Ordering::Relaxed).then(|| {
        let mut g = [0u8; 16];
        g[..8].copy_from_slice(&GUID[0].load(Ordering::Relaxed).to_le_bytes());
        g[8..].copy_from_slice(&GUID[1].load(Ordering::Relaxed).to_le_bytes());
        g
    });
    (FROM_NVME.load(Ordering::Relaxed), guid)
}

/// Before a restart while running from the SSD: ask the firmware to start our entry
/// next time, whatever its boot order says (the Surface firmware puts Windows Boot
/// Manager back in front). Runtime services stay mapped 1:1, so this works after
/// ExitBootServices.
pub fn come_back_here() {
    let e = ENTRY.load(Ordering::Relaxed);
    if !FROM_NVME.load(Ordering::Relaxed) || (e != E_OK && e != E_MADE) {
        return;
    }
    let num = ENTRY_NUM.load(Ordering::Relaxed) as u16;
    if !set_u16s("BootNext", &[num]) {
        crate::println!("bootdev: could not set BootNext");
    }
}

/// Right after an install: make the firmware's entry for our partition (number `part` in the
/// table, from 1) and ask for it at the next start. Works after ExitBootServices like
/// `come_back_here`. False: the start from the stick has to do it (SSDINST).
pub fn start_from(part: u32, f: &crate::nvme::Fence) -> bool {
    let mut hd = [0u8; 42];
    hd[..4].copy_from_slice(&[4, 1, 42, 0]);
    hd[4..8].copy_from_slice(&part.to_le_bytes());
    hd[8..16].copy_from_slice(&f.first.to_le_bytes());
    hd[16..24].copy_from_slice(&f.blocks().to_le_bytes());
    hd[24..40].copy_from_slice(&f.guid);
    hd[40..].copy_from_slice(&[2, 2]);
    ensure_entry(&hd);
    let made = matches!(ENTRY.load(Ordering::Relaxed), E_OK | E_MADE);
    made && set_u16s("BootNext", &[ENTRY_NUM.load(Ordering::Relaxed) as u16])
}

/// Our partition `f` is gone: take the firmware's entry for it out, and out of the order.
/// Only one with our name that points at this very partition. Without an entry for what isn't
/// there any more, the firmware goes on to the next one, Windows Boot Manager.
pub fn forget(f: &crate::nvme::Fence) {
    let mut order = [0u16; 128];
    let n = boot_order(&mut order);
    let mut opt = [0u8; 1024];
    for k in order[..n].iter().copied().chain(0..0x100) {
        let ours = get_option(k, &mut opt).is_some_and(|len| {
            let o = &opt[..len];
            (desc_is(o, DESCRIPTION) || crate::oldnames::entry().is_some_and(|old| desc_is(o, old))) && o.windows(16).any(|w| w == f.guid)
        });
        if !ours {
            continue;
        }
        let left: alloc::vec::Vec<u16> = order[..n].iter().copied().filter(|&x| x != k).collect();
        if left.len() < n && !left.is_empty() {
            set_u16s("BootOrder", &left);
        }
        let mut nb = [0u16; 12];
        let gone = var_name(k, &mut nb).is_some_and(|name| runtime::set_variable(name, &VariableVendor::GLOBAL_VARIABLE, ATTRS, &[]).is_ok());
        // (Asked for once after the install, and not started since.)
        set_u16s("BootNext", &[]);
        crate::println!("bootdev: firmware entry Boot{k:04X} {}", if gone { "removed" } else { "couldn't be removed" });
        return;
    }
}

/// A line for the start-up log about the boot entry, if anything was done.
pub fn report() -> Option<alloc::string::String> {
    if NO_WINDOWS.load(Ordering::Relaxed) {
        return Some(alloc::string::String::from("Restart into Windows: no Windows Boot Manager entry found"));
    }
    let n = ENTRY_NUM.load(Ordering::Relaxed);
    match ENTRY.load(Ordering::Relaxed) {
        E_OK => Some(alloc::format!("firmware entry Boot{n:04X} \"{DESCRIPTION}\" is there (order {})", order_seen())),
        E_MADE => Some(alloc::format!("firmware entry Boot{n:04X} \"{DESCRIPTION}\" made and put first (order was {})", order_seen())),
        E_FAILED => Some(alloc::string::String::from("could not set the firmware boot entry")),
        _ => None,
    }
}

/// What a device path says: NVMe or not, and the hard-drive node (raw bytes).
struct PathInfo {
    nvme: bool,
    hd: Option<[u8; 42]>,
}

fn path_info(handle: Handle) -> Option<PathInfo> {
    // SAFETY: GetProtocol doesn't take the device away from its drivers; we only read.
    let dp = unsafe {
        boot::open_protocol::<DevicePath>(
            OpenProtocolParams { handle, agent: boot::image_handle(), controller: None },
            OpenProtocolAttributes::GetProtocol,
        )
    }
    .ok()?;
    let b = dp.as_bytes();
    let mut info = PathInfo { nvme: false, hd: None };
    let mut at = 0;
    while at + 4 <= b.len() {
        let (t, s, len) = (b[at], b[at + 1], u16::from_le_bytes([b[at + 2], b[at + 3]]) as usize);
        if len < 4 || at + len > b.len() || t == 0x7F {
            break;
        }
        if t == 3 && s == 0x17 {
            info.nvme = true;
        }
        if t == 4 && s == 1 && len == 42 {
            let mut hd = [0u8; 42];
            hd.copy_from_slice(&b[at..at + 42]);
            info.hd = Some(hd);
        }
        at += len;
    }
    Some(info)
}

/// GUID of a hard-drive node with a GPT signature.
fn hd_guid(hd: &[u8; 42]) -> Option<[u8; 16]> {
    (hd[41] == 2).then(|| hd[24..40].try_into().unwrap())
}

fn wide<'a>(s: &str, buf: &'a mut [u16]) -> Option<&'a CStr16> {
    CStr16::from_str_with_buf(s, buf).ok()
}

/// Open `\ZARUS\<name>` on a file system; delete it if `delete`. Did it exist?
fn marker(handle: Handle, name: &str, delete: bool) -> bool {
    // SAFETY: as in path_info.
    let Ok(mut fs) = (unsafe {
        boot::open_protocol::<SimpleFileSystem>(
            OpenProtocolParams { handle, agent: boot::image_handle(), controller: None },
            OpenProtocolAttributes::GetProtocol,
        )
    }) else {
        return false;
    };
    let Ok(mut root) = fs.open_volume() else { return false };
    let mut path = [0u8; 40];
    let mut n = 0;
    let folder = crate::oldnames::system_folder(&mut root);
    for b in ["\\", folder, "\\", name].iter().flat_map(|p| p.bytes()) {
        path[n] = b;
        n += 1;
    }
    let mut buf = [0u16; 40];
    let Some(p) = core::str::from_utf8(&path[..n]).ok().and_then(|p| wide(p, &mut buf)) else { return false };
    let mode = if delete { FileMode::ReadWrite } else { FileMode::Read };
    match root.open(p, mode, FileAttribute::empty()) {
        Ok(f) => {
            if delete {
                let _ = f.delete();
            }
            true
        }
        Err(_) => false,
    }
}

fn var_name(n: u16, buf: &mut [u16; 12]) -> Option<&CStr16> {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut s = [0u8; 8];
    s[..4].copy_from_slice(b"Boot");
    for i in 0..4 {
        s[4 + i] = HEX[(n >> (12 - 4 * i)) as usize & 0xF];
    }
    wide(core::str::from_utf8(&s).ok()?, buf)
}

/// Read Boot#### into `buf`; returns its length.
fn get_option(n: u16, buf: &mut [u8]) -> Option<usize> {
    let mut nb = [0u16; 12];
    let name = var_name(n, &mut nb)?;
    runtime::get_variable(name, &VariableVendor::GLOBAL_VARIABLE, buf).ok().map(|(d, _)| d.len())
}

/// Does a load option's description equal `want` (ASCII)?
fn desc_is(opt: &[u8], want: &str) -> bool {
    if opt.len() < 6 {
        return false;
    }
    let d = &opt[6..];
    let mut i = 0;
    for c in want.bytes() {
        if d.len() < i * 2 + 2 || u16::from_le_bytes([d[i * 2], d[i * 2 + 1]]) != c as u16 {
            return false;
        }
        i += 1;
    }
    d.len() >= i * 2 + 2 && d[i * 2] == 0 && d[i * 2 + 1] == 0
}

/// Does a load option's file path mention bootmgfw.efi (Windows Boot Manager)?
fn is_windows(opt: &[u8]) -> bool {
    if desc_is(opt, "Windows Boot Manager") {
        return true;
    }
    let want = b"bootmgfw.efi";
    opt.windows(want.len() * 2).any(|w| w.chunks(2).zip(want).all(|(c, &a)| c[1] == 0 && c[0].to_ascii_lowercase() == a))
}

const ATTRS: VariableAttributes = VariableAttributes::NON_VOLATILE.union(VariableAttributes::BOOTSERVICE_ACCESS).union(VariableAttributes::RUNTIME_ACCESS);

/// BootOrder into `buf`; returns how many entries.
fn boot_order(buf: &mut [u16; 128]) -> usize {
    let mut bytes = [0u8; 256];
    let mut nb = [0u16; 12];
    let Some(name) = wide("BootOrder", &mut nb) else { return 0 };
    match runtime::get_variable(name, &VariableVendor::GLOBAL_VARIABLE, &mut bytes) {
        Ok((d, _)) => {
            let n = d.len() / 2;
            for i in 0..n {
                buf[i] = u16::from_le_bytes([d[i * 2], d[i * 2 + 1]]);
            }
            n
        }
        Err(_) => 0,
    }
}

fn set_u16s(name: &str, vals: &[u16]) -> bool {
    let mut bytes = [0u8; 256];
    for (i, v) in vals.iter().enumerate() {
        bytes[i * 2..i * 2 + 2].copy_from_slice(&v.to_le_bytes());
    }
    let mut nb = [0u16; 12];
    let Some(name) = wide(name, &mut nb) else { return false };
    runtime::set_variable(name, &VariableVendor::GLOBAL_VARIABLE, ATTRS, &bytes[..vals.len() * 2]).is_ok()
}

/// Restart into Windows: BootNext = Windows Boot Manager, then reset.
fn restart_into_windows() {
    let mut order = [0u16; 128];
    let n = boot_order(&mut order);
    let mut opt = [0u8; 1024];
    let mut win = order[..n].iter().copied().find(|&k| get_option(k, &mut opt).is_some_and(|len| is_windows(&opt[..len])));
    if win.is_none() {
        win = (0u16..0x100).find(|&k| get_option(k, &mut opt).is_some_and(|len| is_windows(&opt[..len])));
    }
    let Some(win) = win else {
        NO_WINDOWS.store(true, Ordering::Relaxed);
        return;
    };
    crate::println!("bootdev: restarting into Windows (Boot{win:04X})");
    if set_u16s("BootNext", &[win]) {
        runtime::reset(ResetType::COLD, Status::SUCCESS, None);
    }
    NO_WINDOWS.store(true, Ordering::Relaxed);
}

/// Make sure Boot#### "Zarus OS" points at partition `hd` and is first. Returns
/// its number if the entry didn't exist before.
fn ensure_entry(hd: &[u8; 42]) -> Option<u16> {
    // The load option: attributes, path length, description, device path.
    let mut opt = [0u8; 256];
    opt[0..4].copy_from_slice(&1u32.to_le_bytes()); // LOAD_OPTION_ACTIVE
    let mut at = 6;
    for c in DESCRIPTION.encode_utf16().chain(core::iter::once(0)) {
        opt[at..at + 2].copy_from_slice(&c.to_le_bytes());
        at += 2;
    }
    let path_start = at;
    opt[at..at + 42].copy_from_slice(hd);
    at += 42;
    let file_len = 4 + (LOADER.len() + 1) * 2;
    opt[at..at + 4].copy_from_slice(&[4, 4, file_len as u8, (file_len >> 8) as u8]);
    at += 4;
    for c in LOADER.encode_utf16().chain(core::iter::once(0)) {
        opt[at..at + 2].copy_from_slice(&c.to_le_bytes());
        at += 2;
    }
    opt[at..at + 4].copy_from_slice(&[0x7F, 0xFF, 4, 0]);
    at += 4;
    let path_len = (at - path_start) as u16;
    opt[4..6].copy_from_slice(&path_len.to_le_bytes());
    let opt = &opt[..at];

    let mut order = [0u16; 128];
    let n = boot_order(&mut order);
    let mut cur = [0u8; 1024];
    // Ours already? (by description, anywhere in Boot0000..Boot00FF or the order)
    let ours = |opt: &[u8]| desc_is(opt, DESCRIPTION) || crate::oldnames::entry().is_some_and(|old| desc_is(opt, old));
    let mut num = order[..n].iter().copied().find(|&k| get_option(k, &mut cur).is_some_and(|len| ours(&cur[..len])));
    if num.is_none() {
        num = (0u16..0x100).find(|&k| get_option(k, &mut cur).is_some_and(|len| ours(&cur[..len])));
    }
    let mut made = false;
    let mut created = false;
    let num = match num {
        Some(k) => k,
        None => {
            let Some(free) = (0u16..0x1000).find(|&k| get_option(k, &mut cur).is_none() && !order[..n].contains(&k)) else {
                ENTRY.store(E_FAILED, Ordering::Relaxed);
                return None;
            };
            created = true;
            made = true;
            free
        }
    };
    // (A new kernel on trial leaves the old description, for the kernel that may come back.)
    let same = get_option(num, &mut cur).is_some_and(|len| &cur[..len] == opt || crate::safeupdate::on_trial() && !desc_is(&cur[..len], DESCRIPTION));
    if !same {
        let mut nb = [0u16; 12];
        let ok = var_name(num, &mut nb).is_some_and(|name| runtime::set_variable(name, &VariableVendor::GLOBAL_VARIABLE, ATTRS, opt).is_ok());
        if !ok {
            ENTRY.store(E_FAILED, Ordering::Relaxed);
            return None;
        }
        made = true;
    }
    // Only when the entry is new or changed: the Surface firmware rebuilds BootOrder
    // from its own list at every start, so writing it each time only wears the
    // firmware's flash (restarts come back to us through BootNext instead).
    if made && (n == 0 || order[0] != num) {
        let mut new = [0u16; 128];
        new[0] = num;
        let mut m = 1;
        for &k in &order[..n] {
            if k != num && m < 128 {
                new[m] = k;
                m += 1;
            }
        }
        if !set_u16s("BootOrder", &new[..m]) {
            ENTRY.store(E_FAILED, Ordering::Relaxed);
            return None;
        }
        made = true;
    }
    ENTRY_NUM.store(num as u64, Ordering::Relaxed);
    ENTRY.store(if made { E_MADE } else { E_OK }, Ordering::Relaxed);
    created.then_some(num)
}

/// Ask the firmware to start its drivers on every PCI device (so the SSD and its
/// partitions show up even when the firmware only looked at the boot stick).
fn connect_pci() {
    let Ok(handles) = boot::locate_handle_buffer(SearchType::ByProtocol(&DevicePath::GUID)) else { return };
    for &h in handles.iter() {
        // SAFETY: as in path_info.
        let is_pci = unsafe {
            boot::open_protocol::<DevicePath>(
                OpenProtocolParams { handle: h, agent: boot::image_handle(), controller: None },
                OpenProtocolAttributes::GetProtocol,
            )
        }
        .is_ok_and(|dp| {
            let b = dp.as_bytes();
            // ACPI PciRoot, then Pci() nodes only, then the end.
            let mut at = 0;
            let mut pci = 0;
            while at + 4 <= b.len() {
                let (t, st, len) = (b[at], b[at + 1], u16::from_le_bytes([b[at + 2], b[at + 3]]) as usize);
                if t == 0x7F || len < 4 {
                    break;
                }
                if t == 1 && st == 1 {
                    pci += 1;
                } else if t != 2 {
                    return false;
                }
                at += len;
            }
            pci > 0
        });
        if is_pci {
            let _ = boot::connect_controller(h, &[], None, true);
        }
    }
}

/// Before ExitBootServices: note where we started from; handle "Restart into
/// Windows"; keep the SSD's boot entry first when an install asks for it.
pub fn early() {
    // What the firmware had before we touch anything (for the start-up log).
    let mut order = [0u16; 128];
    let n = boot_order(&mut order);
    ORDER_SEEN.store(order[..n.min(4)].iter().enumerate().fold(n.min(4) as u64, |acc, (i, &k)| acc | (k as u64) << (8 + 16 * i)) , Ordering::Relaxed);
    let device = boot::open_protocol_exclusive::<LoadedImage>(boot::image_handle()).ok().and_then(|li| li.device());
    if let Some(dev) = device {
        if let Some(info) = path_info(dev) {
            FROM_NVME.store(info.nvme, Ordering::Relaxed);
            if let Some(g) = info.hd.as_ref().and_then(hd_guid) {
                GUID[0].store(u64::from_le_bytes(g[..8].try_into().unwrap()), Ordering::Relaxed);
                GUID[1].store(u64::from_le_bytes(g[8..].try_into().unwrap()), Ordering::Relaxed);
                HAVE_GUID.store(true, Ordering::Relaxed);
            }
        }
        if marker(dev, NEXTWIN, true) {
            restart_into_windows();
        }
    }
    // Started from the SSD with an install that wants to be the default: keep our
    // entry first (big Windows updates sometimes put Windows Boot Manager first).
    if let Some(dev) = device {
        if let Some(PathInfo { nvme: true, hd: Some(hd) }) = path_info(dev) {
            if hd_guid(&hd).is_some() && marker(dev, BOOTSET, false) {
                ensure_entry(&hd);
            }
            return;
        }
        // Started from the stick just after `ssd install`: find the SSD's partition
        // (the firmware may not have looked at the SSD at all), make the entry, then
        // go straight on to the SSD once.
        if marker(dev, SSDINST, false) {
            connect_pci();
            let Ok(handles) = boot::locate_handle_buffer(SearchType::ByProtocol(&SimpleFileSystem::GUID)) else { return };
            for &h in handles.iter() {
                let Some(PathInfo { nvme: true, hd: Some(hd) }) = path_info(h) else { continue };
                if hd_guid(&hd).is_none() || !marker(h, BOOTSET, false) {
                    continue;
                }
                ensure_entry(&hd);
                if ENTRY.load(Ordering::Relaxed) != E_FAILED {
                    marker(dev, SSDINST, true);
                    let num = ENTRY_NUM.load(Ordering::Relaxed) as u16;
                    if set_u16s("BootNext", &[num]) {
                        crate::println!("bootdev: new entry Boot{num:04X}, restarting from the SSD");
                        runtime::reset(ResetType::COLD, Status::SUCCESS, None);
                    }
                }
                break;
            }
        }
    }
    let _ = E_NONE;
}
