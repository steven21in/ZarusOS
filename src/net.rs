//! A very small network stack (Ethernet, ARP, IPv4, UDP, DHCP client) and the
//! network console used for development:
//!
//! * Everything printed on screen is also sent as UDP to port 6666, to whichever PC
//!   last said hello (or broadcast until one does). Packets are `LZ` + 4-byte
//!   little-endian offset into the boot log + text, so the PC can spot gaps.
//! * The PC sends commands as UDP to port 6667: `hello` (resend the log from the
//!   start), `from N` (resend from offset N), `run <line>` (type a shell command;
//!   answers `ok run N`), `done` (answers `done M`: line N has finished once M >= N),
//!   `state ID` (the desktop's `uistate` JSON in parts, `ST ID k/n text`), `reboot`.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use spin::Mutex;

use crate::{println, sched, tagged, time, usbnet};

/// Is the network console built in (Cargo.toml, feature `dev-console`)? It has no password:
/// whoever is on the cable can type commands and replace the kernel. Without it nothing is
/// sent or answered, and no updates or lists are fetched from a PC.
const DEV: bool = cfg!(feature = "dev-console");
/// tools/mkimage.py makes no image for others of a kernel that has this in it.
#[cfg(feature = "dev-console")]
#[used]
static MARK: [u8; 14] = *b"LZ-DEV-CONSOLE";
pub const LOG_PORT: u16 = 6666;
pub const CMD_PORT: u16 = 6667;
const LOG_LIMIT: usize = 1 << 20;

static LOG_READY: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// Start keeping console text (needs the heap).
pub fn enable_log() {
    if !DEV {
        return;
    }
    LOG.lock().reserve(LOG_LIMIT);
    LOG_READY.store(true, core::sync::atomic::Ordering::Relaxed);
}

/// Console text not yet dropped (up to 1 MiB). Text the PC already has is dropped
/// when the log fills, so it never stops (it used to stop for good at 1 MiB).
static LOG: Mutex<Vec<u8>> = Mutex::new(Vec::new());
/// Offset since boot of LOG[0] (what was dropped before it).
static LOG_BASE: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

#[derive(Clone, Copy)]
struct Peer {
    ip: [u8; 4],
    mac: [u8; 6],
    port: u16,
}

struct State {
    mac: [u8; 6],
    ip: [u8; 4],
    mask: [u8; 4],
    dhcp_server: [u8; 4],
    router: [u8; 4],
    dns: [u8; 4],
    peer: Option<Peer>,
    sent: usize,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

pub fn mac_str(m: &[u8; 6]) -> String {
    format!("{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}", m[0], m[1], m[2], m[3], m[4], m[5])
}

pub(crate) fn ip_str(ip: &[u8; 4]) -> String {
    format!("{}.{}.{}.{}", ip[0], ip[1], ip[2], ip[3])
}

/// Called for all console output (with the serial lock held, interrupts off).
/// Never blocks: if the log is busy, the text is dropped from the network copy.
pub fn log_text(s: &str) {
    if !LOG_READY.load(core::sync::atomic::Ordering::Relaxed) {
        return;
    }
    if let Some(mut log) = LOG.try_lock() {
        if log.len() + s.len() <= LOG_LIMIT {
            log.extend_from_slice(s.as_bytes());
        }
    }
}

/// Add text to the network copy of the console only (not the screen). Waits for the log
/// lock instead of dropping. False if the log is full or not running.
pub fn log_raw(s: &str) -> bool {
    if !LOG_READY.load(core::sync::atomic::Ordering::Relaxed) {
        return false;
    }
    let mut log = LOG.lock();
    if log.len() + s.len() > LOG_LIMIT {
        return false;
    }
    log.extend_from_slice(s.as_bytes());
    true
}

/// Bytes of room left in the network log.
pub fn log_room() -> usize {
    LOG_LIMIT.saturating_sub(LOG.lock().len())
}

pub fn start(mac: [u8; 6]) {
    *STATE.lock() = Some(State { mac, ip: [0; 4], mask: [255, 255, 255, 0], dhcp_server: [0; 4], router: [0; 4], dns: [0; 4], peer: None, sent: 0 });
    sched::spawn_named("Network", net_loop);
}

/// `net` shell command.
pub fn info() {
    let Some((mac, ip, peer)) = STATE.lock().as_ref().map(|s| (s.mac, s.ip, s.peer)) else {
        println!("No network adapter. Type usb to see what USB setup found.");
        return;
    };
    println!("MAC {}, IP {}", mac_str(&mac), if ip == [0; 4] { String::from("(none yet)") } else { ip_str(&ip) });
    match peer {
        Some(p) => println!("Console goes to {}:{}", ip_str(&p.ip), p.port),
        None => println!("Console is broadcast on UDP port {LOG_PORT} until a PC says hello"),
    }
    if let Some((rx, tx, err)) = usbnet::stats() {
        println!("frames received {rx}, sent {tx}, receive errors {err}");
    }
}

// ---------------------------------------------------------------------------
// Packet building
// ---------------------------------------------------------------------------

pub(crate) fn checksum(data: &[u8]) -> u16 {
    let mut sum = 0u32;
    for c in data.chunks(2) {
        sum += u16::from_be_bytes([c[0], *c.get(1).unwrap_or(&0)]) as u32;
    }
    while sum > 0xFFFF {
        sum = (sum & 0xFFFF) + (sum >> 16);
    }
    !(sum as u16)
}

pub(crate) fn udp_frame(src_mac: [u8; 6], dst_mac: [u8; 6], src: [u8; 4], dst: [u8; 4], sport: u16, dport: u16, payload: &[u8]) -> Vec<u8> {
    let mut f = Vec::with_capacity(42 + payload.len());
    f.extend_from_slice(&dst_mac);
    f.extend_from_slice(&src_mac);
    f.extend_from_slice(&[0x08, 0x00]);
    let total = (20 + 8 + payload.len()) as u16;
    let mut ip = [0u8; 20];
    ip[0] = 0x45;
    ip[2..4].copy_from_slice(&total.to_be_bytes());
    ip[8] = 64; // TTL
    ip[9] = 17; // UDP
    ip[12..16].copy_from_slice(&src);
    ip[16..20].copy_from_slice(&dst);
    let c = checksum(&ip);
    ip[10..12].copy_from_slice(&c.to_be_bytes());
    f.extend_from_slice(&ip);
    f.extend_from_slice(&sport.to_be_bytes());
    f.extend_from_slice(&dport.to_be_bytes());
    f.extend_from_slice(&((8 + payload.len()) as u16).to_be_bytes());
    f.extend_from_slice(&[0, 0]); // no UDP checksum (allowed for IPv4)
    f.extend_from_slice(payload);
    f
}

fn send_udp(dst: Option<Peer>, sport: u16, dport: u16, payload: &[u8]) {
    let Some((mac, ip)) = STATE.lock().as_ref().map(|s| (s.mac, s.ip)) else { return };
    let (dmac, dip) = match dst {
        Some(p) => (p.mac, p.ip),
        None => ([0xFF; 6], [255; 4]),
    };
    let _ = usbnet::send(&udp_frame(mac, dmac, ip, dip, sport, dport, payload));
}

// ---------------------------------------------------------------------------
// DHCP
// ---------------------------------------------------------------------------

const DHCP_MAGIC: [u8; 4] = [99, 130, 83, 99];

pub(crate) fn dhcp_packet(mac: [u8; 6], xid: u32, kind: u8, extra: &[u8]) -> Vec<u8> {
    let mut p = alloc::vec![0u8; 236];
    p[0] = 1; // request
    p[1] = 1; // Ethernet
    p[2] = 6;
    p[4..8].copy_from_slice(&xid.to_be_bytes());
    p[10] = 0x80; // please broadcast the reply: we have no address yet
    p[28..34].copy_from_slice(&mac);
    p.extend_from_slice(&DHCP_MAGIC);
    p.extend_from_slice(&[53, 1, kind]);
    p.extend_from_slice(&[55, 4, 1, 3, 6, 54]); // ask for mask, router, DNS, server id
    p.extend_from_slice(&[60, 10]);
    p.extend_from_slice(b"SurfaceOS1");
    p.extend_from_slice(extra);
    p.push(255);
    p
}

/// (message type, offered address, server id, mask) from a DHCP reply for us.
pub(crate) fn parse_dhcp(p: &[u8], xid: u32) -> Option<(u8, [u8; 4], [u8; 4], [u8; 4])> {
    if p.len() < 240 || p[0] != 2 || p[4..8] != xid.to_be_bytes() || p[236..240] != DHCP_MAGIC {
        return None;
    }
    let yiaddr: [u8; 4] = p[16..20].try_into().unwrap();
    let (mut kind, mut server, mut mask) = (0, [0u8; 4], [255, 255, 255, 0]);
    let mut i = 240;
    while i < p.len() && p[i] != 255 {
        if p[i] == 0 {
            i += 1;
            continue;
        }
        if i + 1 >= p.len() {
            break;
        }
        let (code, len) = (p[i], p[i + 1] as usize);
        let v = &p[(i + 2).min(p.len())..(i + 2 + len).min(p.len())];
        match code {
            53 if !v.is_empty() => kind = v[0],
            54 if v.len() >= 4 => server.copy_from_slice(&v[..4]),
            1 if v.len() >= 4 => mask.copy_from_slice(&v[..4]),
            _ => {}
        }
        i += 2 + len;
    }
    Some((kind, yiaddr, server, mask))
}

/// Option `code` from a DHCP reply, if present.
pub(crate) fn dhcp_option(p: &[u8], code: u8) -> Option<[u8; 4]> {
    let mut i = 240;
    while i + 1 < p.len() && p[i] != 255 {
        if p[i] == 0 {
            i += 1;
            continue;
        }
        let len = p[i + 1] as usize;
        let v = p.get(i + 2..i + 2 + len)?;
        if p[i] == code {
            return v.get(..4).map(|v| [v[0], v[1], v[2], v[3]]);
        }
        i += 2 + len;
    }
    None
}

/// What a received frame turned out to be, for the code waiting on it.
enum Got {
    Dhcp(Vec<u8>),
    Tftp(Peer, Vec<u8>),
    Nothing,
}

const TFTP_CLIENT_PORT: u16 = 50069;

/// Set by the `update` command; the network thread does the work.
/// A file the PC offered (`zarus.py putfile`): fetched as PUT/NAME into \Downloads.
static PUT: Mutex<Option<String>> = Mutex::new(None);
/// A program the PC sent unpacked (`zarus.py putapp`): PUT/NAME/LIST.TXT and its files,
/// installed into \Apps\NAME (with an install record) piece by piece.
static PUTAPP: Mutex<Option<String>> = Mutex::new(None);
static UPDATE: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
/// Settings > Firewall "Update Now": the network thread asks the PC for fresh threat
/// lists (see do_lists_update).
static LISTS: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
/// What "Update Now" is doing: (still going, text shown under THREAT LISTS, failed).
static LISTS_STATUS: Mutex<(bool, String, bool)> = Mutex::new((false, String::new(), false));

/// "Update Now" for the threat lists. Err: why it can't start (shown as is).
pub fn request_lists_update() -> Result<(), String> {
    if LISTS_STATUS.lock().0 {
        return Ok(()); // already going
    }
    // (Where this is made, the PC may be connected and has them too. Everybody else gets them
    // over the internet.)
    if STATE.lock().is_none() || tftp_server().is_none() {
        crate::listsync::begin();
        return Ok(());
    }
    set_lists_status(true, "Asking the PC for the newest lists...", false);
    LISTS.store(true, core::sync::atomic::Ordering::Relaxed);
    Ok(())
}

/// (still going, text, failed) of the last "Update Now"; text empty = never pressed.
pub fn lists_status() -> (bool, String, bool) {
    LISTS_STATUS.lock().clone()
}

pub fn set_lists_status(going: bool, text: &str, failed: bool) {
    if !going {
        crate::avscan::note_update(!failed, text);
    }
    *LISTS_STATUS.lock() = (going, String::from(text), failed);
    crate::firewall::GENERATION.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
}

/// The threat lists "Update Now" brings, by their names in \ZARUS\.
const LIST_FILES: [usize; 4] = [crate::sysfiles::THREATIP, crate::sysfiles::THREATDN, crate::sysfiles::MALHASH, crate::sysfiles::RULES];

/// Keep the network going while waiting for the PC (the log, other programs' packets).
fn idle_for(ms: u64) {
    let until = time::uptime_ms() + ms;
    while time::uptime_ms() < until {
        poll_frames();
        for f in crate::inet::outgoing(crate::inet::Iface::Usb) {
            let _ = usbnet::send(&f);
        }
        flush_log();
        sched::sleep_ms(crate::inet::rest(crate::inet::Iface::Usb, 20));
    }
}

/// Use the lists that changed (sysfiles.rs numbers) from now on.
pub fn lists_in_use(changed: &[usize]) {
    if changed.iter().any(|k| matches!(*k, crate::sysfiles::THREATIP | crate::sysfiles::THREATDN)) {
        crate::firewall::reload_lists();
    }
    if changed.iter().any(|k| matches!(*k, crate::sysfiles::MALHASH | crate::sysfiles::RULES)) {
        crate::malscan::lists_changed();
    }
}

/// Ask the PC's `zarus.py serve` to download the threat lists and the malware
/// fingerprints and rules (it runs `feeds` and `rules`), wait for it, then copy the ones
/// that changed into \ZARUS\ and use them at once (no restart).
fn do_lists_update() {
    const TAG: &str = "[lists] ";
    let Some(server) = tftp_server() else {
        crate::listsync::begin();
        return;
    };
    match tftp_get_as(server, "LZFEEDS/START", TAG) {
        Ok(_) => {}
        Err(e) if e.contains("not found") => {
            return set_lists_status(false, "The PC's Zarus OS window is an older version that can't fetch lists. Close the `serve` window on the PC and start `python tools/zarus.py serve --direct` again, then tap Update Now.", true);
        }
        Err(e) => {
            tagged!(crate::framebuffer::colors::WARN, TAG, "couldn't reach the PC ({e}): they come over the internet");
            crate::listsync::begin();
            return;
        }
    }
    tagged!(crate::framebuffer::colors::OK, TAG, "the PC is downloading the threat lists");
    // The PC answers "running" / "done" / "failed", then what it is doing.
    let started = time::uptime_ms();
    let mut misses = 0;
    let report = loop {
        idle_for(2000);
        // A busy PC (compiling rules) can answer late or garble one status read: only
        // give up after several in a row.
        let text = match tftp_get_as(server, "LZFEEDS/STATUS", TAG) {
            Ok(t) => {
                misses = 0;
                String::from_utf8_lossy(&t).into_owned()
            }
            Err(e) => {
                misses += 1;
                tagged!(crate::framebuffer::colors::WARN, TAG, "status read failed ({misses}): {e}");
                if misses >= 10 {
                    return set_lists_status(false, &format!("Lost the PC while it was downloading: {e}"), true);
                }
                continue;
            }
        };
        let mut lines = text.lines();
        let state = lines.next().unwrap_or("");
        let rest: Vec<&str> = lines.filter(|l| !l.trim().is_empty()).collect();
        match state {
            "running" => {
                let last = rest.last().map_or("", |l| l.trim());
                set_lists_status(true, &format!("The PC is downloading: {last}"), false);
            }
            "done" => break rest.iter().map(|l| String::from(l.trim())).collect::<Vec<_>>(),
            _ => {
                let why = rest.iter().rev().take(3).rev().map(|l| l.trim()).collect::<Vec<_>>().join(" ");
                return set_lists_status(false, &format!("The PC couldn't download the lists: {why}"), true);
            }
        }
        if time::uptime_ms() - started > 30 * 60_000 {
            return set_lists_status(false, "The PC took over 30 minutes; stopped waiting. Tap Update Now to look again.", true);
        }
    };
    for l in &report {
        tagged!(crate::framebuffer::colors::DIM, TAG, "PC: {l}");
    }
    // Copy the lists that changed.
    set_lists_status(true, "Copying the new lists from the PC...", false);
    let list = match tftp_get_as(server, "SYSFILES.TXT", TAG) {
        Ok(l) => String::from_utf8_lossy(&l).into_owned(),
        Err(e) => return set_lists_status(false, &format!("Couldn't get the list of files from the PC: {e}"), true),
    };
    let vol = match crate::fat::boot_volume() {
        Ok((v, _)) => v,
        Err(e) => return set_lists_status(false, &format!("Can't write to the disk: {e}"), true),
    };
    let mut changed = Vec::new();
    for line in list.lines() {
        let f: Vec<&str> = line.split_whitespace().collect();
        let [name, size, crc] = f[..] else { continue };
        let Some(k) = crate::sysfiles::NAMES.iter().position(|n| n.eq_ignore_ascii_case(name)) else { continue };
        if !LIST_FILES.contains(&k) {
            continue;
        }
        let (size, crc) = (size.parse::<usize>().unwrap_or(0), u32::from_str_radix(crc, 16).unwrap_or(0));
        if crate::sysfiles::get(k).is_some_and(|d| d.len() == size && crate::sysfiles::crc32(d) == crc) {
            continue;
        }
        set_lists_status(true, &format!("Copying {name} ({} KB)...", size / 1024), false);
        let data = match tftp_get_as(server, name, TAG) {
            Ok(d) if d.len() == size && crate::sysfiles::crc32(&d) == crc => d,
            Ok(_) => return set_lists_status(false, &format!("{name} arrived damaged; tap Update Now to try again"), true),
            Err(e) => return set_lists_status(false, &format!("Copying {name} failed: {e}"), true),
        };
        if let Err(e) = vol.write_path(&format!("{}\\{name}", crate::sysfiles::DIR), &data) {
            return set_lists_status(false, &format!("Writing {name} failed: {e}"), true);
        }
        crate::sysfiles::replace(k, data);
        changed.push(k);
    }
    lists_in_use(&changed);
    // What the PC couldn't get (e.g. MalwareBazaar without a key) still matters.
    let mut notes: Vec<&str> = Vec::new();
    for l in &report {
        let n = if l.contains("ABUSECH_AUTH_KEY") {
            "Known-malware fingerprints and URLhaus need your free abuse.ch key on the PC: set ABUSECH_AUTH_KEY, restart the serve window, then tap Update Now."
        } else if l.contains("yara-x") || l.contains("YARA-X for Python") {
            "Pattern rules need YARA-X on the PC: run `pip install yara-x` there."
        } else if l.contains("failed") && !l.contains("some lists failed") {
            l.as_str()
        } else {
            continue;
        };
        if !notes.contains(&n) {
            notes.push(n);
        }
    }
    let mut msg = if changed.is_empty() { String::from("Already up to date.") } else { format!("Updated {} list{}.", changed.len(), if changed.len() == 1 { "" } else { "s" }) };
    for n in notes.iter().take(3) {
        msg.push(' ');
        msg.push_str(n);
    }
    tagged!(crate::framebuffer::colors::OK, TAG, "{msg}");
    set_lists_status(false, &msg, false);
}

/// `update` shell command / network command: fetch BOOTX64.EFI from the PC over TFTP,
/// write it to the boot stick, restart.
pub fn request_update() {
    if STATE.lock().is_none() {
        println!("No network adapter. Type usb to see what USB setup found.");
        return;
    }
    // Asleep, the screen and some devices are off: wake first so the update card
    // shows and the stick is written with everything running normally.
    if crate::power::asleep() {
        crate::power::wake();
    }
    crate::idle::activity();
    UPDATE.store(true, core::sync::atomic::Ordering::Relaxed);
}

// ---------------------------------------------------------------------------
// Receive path
// ---------------------------------------------------------------------------

/// Frames that came over the USB cable so far.
pub static FRAMES_IN: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

fn handle_frame(f: &[u8]) -> Got {
    FRAMES_IN.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
    let Some((mac, ip)) = STATE.lock().as_ref().map(|s| (s.mac, s.ip)) else { return Got::Nothing };
    let kind = u16::from_be_bytes([f[12], f[13]]);
    match kind {
        0x0806 if f.len() >= 42 => {
            // ARP request for our address: answer it.
            let a = &f[14..];
            if a[6..8] == [0, 1] && a[24..28] == ip && ip != [0; 4] {
                let mut r = Vec::with_capacity(42);
                r.extend_from_slice(&a[8..14]);
                r.extend_from_slice(&mac);
                r.extend_from_slice(&[0x08, 0x06, 0, 1, 0x08, 0, 6, 4, 0, 2]);
                r.extend_from_slice(&mac);
                r.extend_from_slice(&ip);
                r.extend_from_slice(&a[8..18]);
                let _ = usbnet::send(&r);
            }
            crate::inet::input(crate::inet::Iface::Usb, 0x0806, &f[14..]);
            Got::Nothing
        }
        0x0800 if f.len() >= 42 => {
            let h = &f[14..];
            let ihl = (h[0] & 0xF) as usize * 4;
            if h[9] != 17 || h.len() < ihl + 8 {
                crate::inet::input(crate::inet::Iface::Usb, 0x0800, h);
                return Got::Nothing;
            }
            let dst: [u8; 4] = h[16..20].try_into().unwrap();
            let src: [u8; 4] = h[12..16].try_into().unwrap();
            let u = &h[ihl..];
            let sport = u16::from_be_bytes([u[0], u[1]]);
            let dport = u16::from_be_bytes([u[2], u[3]]);
            let ulen = (u16::from_be_bytes([u[4], u[5]]) as usize).clamp(8, u.len());
            let payload = &u[8..ulen];
            let for_us = dst == ip || dst == [255; 4] || dst[3] == 255 || ip == [0; 4];
            if !for_us {
                return Got::Nothing;
            }
            match dport {
                68 => Got::Dhcp(payload.to_vec()),
                TFTP_CLIENT_PORT => Got::Tftp(Peer { ip: src, mac: f[6..12].try_into().unwrap(), port: sport }, payload.to_vec()),
                CMD_PORT if DEV => {
                    let peer = Peer { ip: src, mac: f[6..12].try_into().unwrap(), port: sport };
                    command(peer, payload);
                    Got::Nothing
                }
                _ => {
                    crate::inet::input(crate::inet::Iface::Usb, 0x0800, h);
                    Got::Nothing
                }
            }
        }
        _ => Got::Nothing,
    }
}

/// No DHCP server answered, but a PC is talking to us: take an address in its network
/// (the PC's /24, host 200-249) so it can reach us directly.
fn adopt_address(pc: [u8; 4]) {
    let mut st = STATE.lock();
    let Some(s) = st.as_mut() else { return };
    let ours_ok = s.ip != [0; 4] && !(s.ip[0] == 169 && s.ip[1] == 254);
    if ours_ok || pc == [0; 4] || pc[0] == 169 || pc[3] == 255 || pc[3] == 0 {
        return;
    }
    let mut host = 200 + s.mac[5] % 50;
    if host == pc[3] {
        host += 1;
    }
    s.ip = [pc[0], pc[1], pc[2], host];
    s.mask = [255, 255, 255, 0];
    let ip = s.ip;
    drop(st);
    tagged!(crate::framebuffer::colors::OK, "[net] ", "no DHCP server; using {} next to the PC {}", ip_str(&ip), ip_str(&pc));
    tell_inet();
}

/// Give the internet layer (apps' sockets) our current address.
fn tell_inet() {
    let Some((mac, ip, mask, router, dns)) = STATE.lock().as_ref().map(|s| (s.mac, s.ip, s.mask, s.router, s.dns)) else { return };
    crate::inet::configure(crate::inet::Iface::Usb, mac, ip, mask, router, dns);
}

fn command(peer: Peer, payload: &[u8]) {
    adopt_address(peer.ip);
    let text = String::from_utf8_lossy(payload);
    let text = text.trim();
    let reply = |s: &str| send_udp(Some(peer), CMD_PORT, peer.port, s.as_bytes());
    if text == "hello" {
        if let Some(s) = STATE.lock().as_mut() {
            s.peer = Some(Peer { port: LOG_PORT, ..peer });
            s.sent = 0;
        }
        reply("ok hello");
    } else if let Some(n) = text.strip_prefix("from ") {
        let n = n.trim().parse().unwrap_or(0);
        if let Some(s) = STATE.lock().as_mut() {
            s.peer = Some(Peer { port: LOG_PORT, ..peer });
            s.sent = n;
        }
        reply("ok from");
    } else if let Some(line) = text.strip_prefix("run ") {
        // The line's number: `done` tells when the shell has finished it (UI tests).
        let n = crate::input::line(line);
        reply(&format!("ok run {n}"));
    } else if text == "done" {
        reply(&format!("done {}", crate::input::lines_done()));
    } else if let Some(id) = text.strip_prefix("state") {
        // The desktop's state (`uistate`) straight back, in numbered parts that fit a
        // frame: `ST id part/parts text`. Made on its own thread: this one must never
        // wait for the desktop.
        let id = String::from(id.trim());
        crate::sched::spawn(move || {
            let s = crate::input::ui_state();
            let body = s.strip_prefix("UISTATE ").unwrap_or(&s).as_bytes();
            let parts = body.chunks(1000).collect::<Vec<_>>();
            for (k, part) in parts.iter().enumerate() {
                let mut p = format!("ST {id} {}/{} ", k + 1, parts.len()).into_bytes();
                p.extend_from_slice(part);
                send_udp(Some(peer), CMD_PORT, peer.port, &p);
            }
        });
    } else if let Some(name) = text.strip_prefix("putapp ") {
        let name = name.trim();
        if crate::fat::dirs_valid_name(name) && !name.contains(['\\', '/', ':']) && name != "." && name != ".." {
            *PUTAPP.lock() = Some(String::from(name));
            reply("ok putapp");
        } else {
            reply("bad name");
        }
    } else if let Some(name) = text.strip_prefix("put ") {
        let name = name.trim();
        if crate::fat::dirs_valid_name(name) && !name.contains(['\\', '/', ':']) && name != "." && name != ".." {
            *PUT.lock() = Some(String::from(name));
            reply("ok put");
        } else {
            reply("bad name");
        }
    } else if text == "update" {
        reply("ok update");
        request_update();
    } else if text == "reboot" {
        reply("ok reboot");
        println!("Restarting (asked over the network)...");
        crate::desktop::remember_open_apps();
        flush_log();
        time::busy_wait_us(200_000);
        crate::power::reboot();
    } else {
        reply("unknown command");
    }
}

// ---------------------------------------------------------------------------
// Console sending
// ---------------------------------------------------------------------------

/// From the crash screen: add `text` to the console log and send what the PC hasn't
/// had. Only tries locks, so a crash inside the network code can't hang here.
pub fn crash_report(text: &str) {
    if !DEV {
        return;
    }
    match LOG.try_lock() {
        Some(mut log) => log.extend_from_slice(text.as_bytes()),
        None => return,
    }
    if STATE.try_lock().is_none() {
        return;
    }
    flush_log();
}

/// Send any console text the PC hasn't had yet.
fn flush_log() {
    if !DEV {
        return;
    }
    use core::sync::atomic::Ordering::Relaxed;
    // Over three quarters full: drop what the PC already has.
    if let Some(sent) = STATE.lock().as_ref().filter(|s| s.peer.is_some()).map(|s| s.sent) {
        let mut log = LOG.lock();
        let base = LOG_BASE.load(Relaxed);
        if log.len() > LOG_LIMIT * 3 / 4 && sent > base {
            let n = (sent - base).min(log.len());
            log.drain(..n);
            LOG_BASE.store(base + n, Relaxed);
        }
    }
    for _ in 0..64 {
        let Some((sent, peer)) = STATE.lock().as_ref().map(|s| (s.sent, s.peer)) else { return };
        let chunk = {
            let log = LOG.lock();
            let base = LOG_BASE.load(Relaxed);
            // Asked for text already dropped: start from what is left.
            let sent = sent.max(base);
            let i = sent - base;
            if i >= log.len() {
                return;
            }
            let end = (i + 1200).min(log.len());
            let mut p = Vec::with_capacity(6 + end - i);
            p.extend_from_slice(b"LZ");
            p.extend_from_slice(&(sent as u32).to_le_bytes());
            p.extend_from_slice(&log[i..end]);
            p
        };
        let sent = sent.max(LOG_BASE.load(Relaxed));
        send_udp(peer, LOG_PORT, LOG_PORT, &chunk);
        if let Some(s) = STATE.lock().as_mut() {
            s.sent = sent + chunk.len() - 6;
        }
    }
}

fn poll_frames() -> Option<Vec<u8>> {
    let mut dhcp = None;
    while let Some(f) = usbnet::recv() {
        if let Got::Dhcp(p) = handle_frame(&f) {
            dhcp = Some(p);
        }
    }
    dhcp
}

/// Like `poll_frames`, but returns the first TFTP packet for our client port.
fn poll_tftp() -> Option<(Peer, Vec<u8>)> {
    while let Some(f) = usbnet::recv() {
        if let Got::Tftp(p, d) = handle_frame(&f) {
            return Some((p, d));
        }
    }
    None
}

/// Download a file from a TFTP server.
/// The largest file a TFTP fetch may bring: it is held whole in the kernel heap
/// (256 MiB, shared with everything else) until it is written, so a bigger one would
/// run the heap dry and stop the system (a 268 MB browser zip did, 2026-12-22).
const TFTP_MAX: usize = 64 * 1024 * 1024;

fn tftp_get(server: Peer, name: &str) -> Result<Vec<u8>, String> {
    tftp_get_as(server, name, "[update] ")
}

/// `tftp_get` logging under `tag` (only "[update] " moves the update card's bar).
fn tftp_get_as(server: Peer, name: &str, tag: &str) -> Result<Vec<u8>, String> {
    let mut data = Vec::new();
    tftp_fetch(server, name, tag, |piece| {
        match piece {
            Piece::Size(t) => {
                if t > TFTP_MAX {
                    return Err(format!("{} MiB is too big to copy in one piece (at most {} MiB)", t >> 20, TFTP_MAX >> 20));
                }
                data.try_reserve_exact(t).map_err(|_| format!("not enough memory for {} KiB at once", t / 1024))?;
            }
            Piece::Data(d) => {
                if data.len() + d.len() > TFTP_MAX {
                    return Err(format!("more than {} MiB: too big to copy in one piece", TFTP_MAX >> 20));
                }
                data.extend_from_slice(d);
            }
        }
        Ok(())
    })?;
    Ok(data)
}

/// What a TFTP fetch hands on: the size the server announced (before any data), then
/// the file's bytes in order.
enum Piece<'a> {
    Size(usize),
    Data(&'a [u8]),
}

/// Fetch `name` from the PC, handing each piece to `sink` as it arrives (an Err from
/// it stops the transfer and tells the server). Returns the byte count.
fn tftp_fetch(server: Peer, name: &str, tag: &str, mut sink: impl FnMut(Piece) -> Result<(), String>) -> Result<usize, String> {
    let blksize = 1408usize;
    let mut rrq = alloc::vec![0, 1];
    rrq.extend_from_slice(name.as_bytes());
    rrq.push(0);
    rrq.extend_from_slice(b"octet\0blksize\01408\0tsize\00\0");
    let mut got = 0usize;
    let mut expected = 1u16;
    let mut size: Option<usize> = None;
    let mut last_sent = rrq.clone();
    let mut to = Peer { port: 69, ..server };
    let mut tries = 0;
    send_udp(Some(to), TFTP_CLIENT_PORT, 69, &rrq);
    let mut deadline = time::deadline(1000);
    let mut last_report = 0usize;
    loop {
        let Some((from, p)) = poll_tftp() else {
            if time::rdtsc() > deadline {
                tries += 1;
                if tries > 8 {
                    return Err(format!("no answer from {} (is the PC's server running?)", ip_str(&server.ip)));
                }
                send_udp(Some(to), TFTP_CLIENT_PORT, to.port, &last_sent);
                deadline = time::deadline(1000);
            }
            sched::sleep_ms(1);
            continue;
        };
        if p.len() < 4 {
            continue;
        }
        let op = u16::from_be_bytes([p[0], p[1]]);
        match op {
            _ if to.port != 69 && from.port != to.port => {
                // A second transfer the server started because our request was resent
                // while it was busy: stay with the first one (RFC 1350).
                let mut err = alloc::vec![0, 5, 0, 5];
                err.extend_from_slice(b"unknown transfer\0");
                send_udp(Some(from), TFTP_CLIENT_PORT, from.port, &err);
                continue;
            }
            5 => {
                let msg: String = String::from_utf8_lossy(&p[4..]).trim_end_matches('\0').into();
                return Err(format!("server error: {msg}"));
            }
            6 => {
                // Option acknowledgement: the server's transfer port is its source port.
                to = from;
                let text = String::from_utf8_lossy(&p[2..]).into_owned();
                let parts: Vec<&str> = text.split('\0').collect();
                for w in parts.windows(2) {
                    if w[0].eq_ignore_ascii_case("tsize") {
                        size = w[1].parse().ok();
                    }
                }
                if let Some(t) = size {
                    if let Err(e) = sink(Piece::Size(t)) {
                        // Tell the server to stop (error 3 = disk full or allocation exceeded).
                        let mut err = alloc::vec![0, 5, 0, 3];
                        err.extend_from_slice(b"stopped\0");
                        send_udp(Some(to), TFTP_CLIENT_PORT, to.port, &err);
                        return Err(e);
                    }
                }
                last_sent = alloc::vec![0, 4, 0, 0];
                send_udp(Some(to), TFTP_CLIENT_PORT, to.port, &last_sent);
            }
            3 => {
                to = from;
                let block = u16::from_be_bytes([p[2], p[3]]);
                if block == expected {
                    if let Err(e) = sink(Piece::Data(&p[4..])) {
                        let mut err = alloc::vec![0, 5, 0, 3];
                        err.extend_from_slice(b"stopped\0");
                        send_udp(Some(to), TFTP_CLIENT_PORT, to.port, &err);
                        return Err(e);
                    }
                    got += p.len() - 4;
                    expected = expected.wrapping_add(1);
                    if got - last_report >= (size.unwrap_or(0) / 50).max(128 * 1024) {
                        last_report = got;
                        // A long copy with nobody there: no going to sleep halfway.
                        crate::idle::activity();
                        match size {
                            Some(t) => {
                                tagged!(crate::framebuffer::colors::DIM, tag, "{} / {} KiB", got / 1024, t / 1024);
                                // Download is the first 80% of the bar.
                                let pct = (5 + got * 75 / t.max(1)).min(80) as u8;
                                if tag == "[update] " {
                                    crate::desktop::update_status(&format!("Downloading the new build: {} of {} KiB", got / 1024, t / 1024), Some(pct));
                                }
                            }
                            None => tagged!(crate::framebuffer::colors::DIM, tag, "{} KiB", got / 1024),
                        }
                    }
                }
                last_sent = alloc::vec![0, 4, p[2], p[3]];
                send_udp(Some(to), TFTP_CLIENT_PORT, to.port, &last_sent);
                if block == expected.wrapping_sub(1) && p.len() - 4 < blksize {
                    if let Some(t) = size.filter(|&t| t != got) {
                        return Err(format!("got {} bytes, expected {t}", got));
                    }
                    return Ok(got);
                }
            }
            _ => {}
        }
        tries = 0;
        deadline = time::deadline(1000);
    }
}

/// The PC's TFTP server: the one talking to us, else the DHCP server.
fn tftp_server() -> Option<Peer> {
    if !DEV {
        return None;
    }
    STATE.lock().as_ref().and_then(|s| {
        s.peer.map(|p| Peer { port: 69, ..p }).or_else(|| {
            (s.dhcp_server != [0; 4]).then_some(Peer { ip: s.dhcp_server, mac: [0xFF; 6], port: 69 })
        })
    })
}

/// Fetch `remote` from the PC into stick path `path` (its folder must exist), written
/// piece by piece as it arrives: any size the disk has room for, without holding it in
/// memory. The file is hashed on the way for the malware scanner. Returns its size and
/// SHA-256. On failure nothing is left behind (a file it created is deleted again).
fn fetch_to_file(server: Peer, remote: &str, path: &str, tag: &str) -> Result<(usize, [u8; 32]), String> {
    let (vol, _) = crate::fat::boot_volume()?;
    let (dir, found) = vol.lookup(path)?;
    let (entry, made) = match found {
        Some(e) if e.is_dir => return Err(String::from("that's a folder")),
        Some(e) => (e, false),
        None => {
            let name = path.rsplit(['\\', '/']).find(|p| !p.is_empty()).ok_or("no name")?;
            (vol.create_file_in(dir, name)?, true)
        }
    };
    let mut stream: Option<crate::fat::Stream> = None;
    let mut hash = crate::crypto::Sha256::new();
    let mut empty = false;
    let result = tftp_fetch(server, remote, tag, |piece| {
        match piece {
            Piece::Size(0) => empty = true,
            Piece::Size(t) => stream = Some(vol.stream_start(t)?),
            Piece::Data([]) => {}
            Piece::Data(d) => {
                let s = stream.as_mut().ok_or("the PC didn't say the file's size")?;
                hash.update(d);
                vol.stream_push(s, d)?;
            }
        }
        Ok(())
    });
    let finished = match (result, stream) {
        (Ok(n), Some(s)) => vol.stream_finish(s, &entry.entry()).map(|_| n),
        (Ok(0), None) if empty => vol.write_path(path, &[]).map(|_| 0),
        (Ok(_), None) => Err(String::from("the PC didn't say the file's size")),
        (Err(e), Some(s)) => {
            let _ = vol.stream_abort(s);
            Err(e)
        }
        (Err(e), None) => Err(e),
    };
    match finished {
        Ok(n) => Ok((n, hash.finish())),
        Err(e) => {
            if made {
                if let Ok((_, Some(e2))) = vol.lookup(path) {
                    let _ = vol.delete_entry(&e2);
                }
            }
            Err(e)
        }
    }
}

/// Copy a file the PC offers (its PUT/NAME) to \Downloads\NAME on the stick, e.g. a
/// program's installer to try from Files.
fn do_put(name: &str) {
    let Some(server) = tftp_server() else {
        tagged!(crate::framebuffer::colors::WARN, "[put] ", "no PC known yet");
        return;
    };
    tagged!(crate::framebuffer::colors::OK, "[put] ", "downloading {name}");
    flush_log();
    let result = (|| {
        let (vol, _) = crate::fat::boot_volume()?;
        let top = vol.folder(0);
        if vol.find_name(top, "Downloads")?.is_none() {
            vol.create_dir_in(top, "Downloads")?;
        }
        let path = format!("Downloads\\{name}");
        let (n, h) = fetch_to_file(server, &format!("PUT/{name}"), &path, "[put] ")?;
        crate::malscan::guard_hash(&path, h, n)?;
        Ok::<usize, String>(n)
    })();
    match result {
        Ok(n) => tagged!(crate::framebuffer::colors::OK, "[put] ", "saved Downloads\\{name} ({} KiB)", n / 1024),
        Err(e) => tagged!(crate::framebuffer::colors::WARN, "[put] ", "{name}: {e}"),
    }
}

/// Install a program the PC sent unpacked: PUT/NAME/LIST.TXT says which program to
/// start and lists its folders and files ("exe REL", "dir REL", "file REL", `\` between
/// levels); each file is then fetched as PUT/NAME/REL straight into \Apps\NAME.
fn do_putapp(name: &str) {
    let Some(server) = tftp_server() else {
        tagged!(crate::framebuffer::colors::WARN, "[putapp] ", "no PC known yet");
        return;
    };
    tagged!(crate::framebuffer::colors::OK, "[putapp] ", "installing {name}");
    flush_log();
    let result = (|| {
        let list = tftp_get(server, &format!("PUT/{name}/LIST.TXT"))?;
        let list = String::from_utf8(list).map_err(|_| "LIST.TXT isn't text")?;
        let (mut exe, mut dirs, mut files) = (String::new(), Vec::new(), Vec::new());
        for line in list.lines() {
            match line.trim_end().split_once(' ') {
                Some(("exe", r)) => exe = String::from(r),
                Some(("dir", r)) => dirs.push(String::from(r)),
                Some(("file", r)) => files.push(String::from(r)),
                _ => {}
            }
        }
        let fetch = |rel: &str, full: &str| -> Result<(), String> {
            let (n, h) = fetch_to_file(server, &format!("PUT/{name}/{}", rel.replace('\\', "/")), full, "[putapp] ")?;
            crate::malscan::guard_hash(full, h, n)
        };
        let say = |t: &str| tagged!(crate::framebuffer::colors::DIM, "[putapp] ", "{t}");
        crate::install::install_fetched(name, &format!("PC: {name}"), &exe, &dirs, &files, &fetch, &say)
    })();
    match result {
        Ok(app) => tagged!(crate::framebuffer::colors::OK, "[putapp] ", "installed {} in \\{} ({} files)", app.name, app.dir, app.count(crate::install::Rec::File)),
        Err(e) => tagged!(crate::framebuffer::colors::WARN, "[putapp] ", "{name}: {e}"),
    }
}

fn do_update() {
    let server = tftp_server();
    let Some(server) = server else {
        tagged!(crate::framebuffer::colors::WARN, "[update] ", "no PC known yet: start zarus.py on the PC first");
        return;
    };
    tagged!(crate::framebuffer::colors::OK, "[update] ", "looking for the boot stick");
    let freed = crate::nt::files::forget_system_files();
    if freed != 0 {
        tagged!(crate::framebuffer::colors::DIM, "[update] ", "let go of {} KiB of unused Windows system files", freed / 1024);
    }
    crate::desktop::update_status("Getting ready...", Some(0));
    // The last update first has to show that it works, or be undone.
    for _ in 0..100 {
        if !crate::safeupdate::busy() {
            break;
        }
        crate::sched::sleep_ms(1000);
    }
    let vol = match crate::fat::boot_volume() {
        Ok((v, _)) => v,
        Err(e) => {
            tagged!(crate::framebuffer::colors::WARN, "[update] ", "can't update: {e}");
            crate::desktop::update_status(&format!("Update failed: {e}"), None);
            return;
        }
    };
    tagged!(crate::framebuffer::colors::OK, "[update] ", "downloading BOOTX64.EFI from {}", ip_str(&server.ip));
    crate::desktop::update_status("Downloading the new build...", Some(5));
    flush_log();
    let data = match tftp_get(server, "BOOTX64.EFI") {
        Ok(d) => d,
        Err(e) => {
            tagged!(crate::framebuffer::colors::WARN, "[update] ", "download failed: {e}");
            crate::desktop::update_status(&format!("Download failed: {e}"), None);
            return;
        }
    };
    if data.len() < 64 * 1024 || &data[0..2] != b"MZ" {
        tagged!(crate::framebuffer::colors::WARN, "[update] ", "that doesn't look like a kernel ({} bytes); not writing it", data.len());
        return;
    }
    // The same kernel as the running one (only system files changed): no restart.
    let same_kernel = crate::safeupdate::running_kernel(&vol).is_ok_and(|b| b == data);
    // From here on the old version is kept until the new one works (safeupdate.rs).
    if let Err(e) = crate::safeupdate::begin(&vol) {
        tagged!(crate::framebuffer::colors::WARN, "[update] ", "can't keep the old version: {e}; not installing the new build");
        crate::desktop::update_status(&format!("Update failed: {e}"), None);
        return;
    }
    // The system files beside the kernel (firmware, animation, test apps): new or
    // changed ones first, so the new kernel finds them when it starts.
    crate::desktop::update_status("Updating system files...", Some(60));
    let changed = match update_sysfiles(server, &vol) {
        Ok(c) => c,
        Err(e) => {
            tagged!(crate::framebuffer::colors::WARN, "[update] ", "system files: {e}; not installing the new build");
            crate::safeupdate::undo(&vol);
            crate::desktop::update_status(&format!("Update failed: {e}"), None);
            return;
        }
    };
    // The browser's engine isn't needed to start: trouble with it doesn't stop the update.
    let mut said = String::from("Updated. No restart needed.");
    match update_bigfiles(server, &vol) {
        Ok(0) => {}
        Ok(n) => tagged!(crate::framebuffer::colors::OK, "[engine] ", "{n} files copied"),
        Err(e) => {
            tagged!(crate::framebuffer::colors::WARN, "[engine] ", "not updated: {e}");
            said = format!("The browser's engine wasn't updated: {e}");
        }
    }
    if same_kernel && !changed.iter().any(|(k, _)| crate::sysfiles::needs_restart(*k)) {
        let lists = changed.iter().any(|(k, _)| matches!(*k, crate::sysfiles::TRACKERS | crate::sysfiles::THREATIP | crate::sysfiles::THREATDN));
        for (k, d) in changed {
            crate::sysfiles::replace(k, d);
        }
        if lists {
            crate::firewall::reload_lists();
        }
        crate::safeupdate::applied(&vol);
        tagged!(crate::framebuffer::colors::OK, "[update] ", "the kernel is the same: system files applied without restarting");
        crate::desktop::update_done(&said);
        flush_log();
        return;
    }
    if same_kernel {
        tagged!(crate::framebuffer::colors::OK, "[update] ", "the kernel is the same, but new chip firmware only loads at start-up: restarting");
    }
    tagged!(crate::framebuffer::colors::OK, "[update] ", "got {} KiB; writing it to the {}", data.len() / 1024, if crate::disks::booted_from_ssd() { "SSD" } else { "stick" });
    crate::desktop::update_status("Installing on the boot stick...", Some(85));
    flush_log();
    // Written and read back, beside the running one.
    match crate::safeupdate::install(&vol, &data) {
        Ok(kept) => {
            if !kept {
                tagged!(crate::framebuffer::colors::WARN, "[update] ", "no STARTER.EFI from the PC: this update can't undo itself");
            }
            tagged!(crate::framebuffer::colors::OK, "[update] ", "written and checked. Restarting into the new build...");
            crate::desktop::update_status("Restarting...", Some(100));
            crate::desktop::remember_open_apps();
            flush_log();
            time::busy_wait_us(800_000);
            crate::power::reboot();
        }
        Err(e) => {
            tagged!(crate::framebuffer::colors::WARN, "[update] ", "writing failed: {e}. Not restarting.");
            crate::safeupdate::undo(&vol);
            crate::desktop::update_status(&format!("Install failed: {e}"), None);
        }
    }
}

/// Fetch the PC's list of system files (SYSFILES.TXT: `NAME size crc32` lines) and
/// copy those that differ from what we started with into \ZARUS\ on the stick.
/// No list on the PC (an older zarus.py): nothing to do.
/// Returns the files this kernel keeps in memory that changed, with their new data.
/// Is `name` from the PC's list safe to use under \ZARUS (folders with `/`)?
fn plain_name(name: &str) -> bool {
    !name.contains(['\\', ':']) && name.split('/').all(|p| p != "." && p != ".." && crate::fat::dirs_valid_name(p))
}

/// Make \ZARUS and the folders under it that system file `name` sits in.
pub fn make_folders(vol: &crate::fat::Volume, name: &str) -> Result<(), String> {
    let mut here = vol.folder(0);
    let folders = name.rsplit_once('/').map_or("", |(d, _)| d).split('/').filter(|p| !p.is_empty());
    for sub in core::iter::once(crate::sysfiles::DIR).chain(folders) {
        if vol.find_name(here, sub)?.is_none() {
            vol.create_dir_in(here, sub)?;
        }
        here = vol.folder(vol.find_name(here, sub)?.ok_or("couldn't make a folder")?.first);
    }
    Ok(())
}

/// The browser's engine: files too big to hold in memory (libcef.dll: 290 MB), listed in
/// the PC's BIGFILES.TXT ("name size sha256") and written as they arrive. The list of what
/// arrived whole is kept in \ZARUS\BIGFILES.TXT, so an update doesn't have to read them.
fn update_bigfiles(server: Peer, vol: &crate::fat::Volume) -> Result<usize, String> {
    use crate::sysfiles::DIR;
    let Ok(list) = tftp_get(server, "BIGFILES.TXT") else { return Ok(0) };
    let list = String::from_utf8_lossy(&list).into_owned();
    let kept = format!("{DIR}\\BIGFILES.TXT");
    let have = vol.read_path(&kept).ok().flatten().unwrap_or_default();
    let mut have: Vec<String> = String::from_utf8_lossy(&have).lines().map(String::from).collect();
    let mut copied = 0;
    for line in list.lines() {
        let f: Vec<&str> = line.split_whitespace().collect();
        let [name, size, sha] = f[..] else { continue };
        let Ok(size) = size.parse::<usize>() else { continue };
        if !plain_name(name) {
            continue;
        }
        let path = format!("{DIR}\\{}", name.replace('/', "\\"));
        let there = matches!(vol.lookup(&path), Ok((_, Some(e))) if e.size as usize == size);
        if there && have.iter().any(|h| h == line) {
            continue;
        }
        if crate::user::web::engine_runs() {
            return Err(format!("{} is open: close it and update again", crate::desktop::BROWSER_NAME));
        }
        tagged!(crate::framebuffer::colors::OK, "[engine] ", "downloading {name} ({} KiB)", size / 1024);
        crate::desktop::update_status(&format!("Getting the browser's engine: {name}"), Some(80));
        flush_log();
        make_folders(vol, name)?;
        // Beside the old one until it has arrived and been checked.
        let coming = format!("{DIR}\\NEW.TMP");
        let (n, h) = fetch_to_file(server, name, &coming, "[engine] ")?;
        let (_, Some(new)) = vol.lookup(&coming)? else { return Err(format!("{name} went missing")) };
        let got: String = h.iter().map(|b| format!("{b:02x}")).collect();
        if n != size || got != sha {
            let _ = vol.delete_entry(&new);
            return Err(format!("{name} arrived damaged"));
        }
        crate::safeupdate::keep(vol, "BIGFILES.TXT")?;
        crate::safeupdate::keep(vol, name)?;
        let (dir, there) = vol.lookup(&path)?;
        if let Some(e) = there {
            vol.delete_entry(&e)?;
        }
        vol.rename_entry(&new, dir, name.rsplit('/').next().unwrap_or(name))?;
        have.retain(|h| h.split(' ').next() != Some(name));
        have.push(String::from(line));
        vol.write_path(&kept, (have.join("\n") + "\n").as_bytes())?;
        copied += 1;
    }
    Ok(copied)
}

fn update_sysfiles(server: Peer, vol: &crate::fat::Volume) -> Result<alloc::vec::Vec<(usize, alloc::vec::Vec<u8>)>, String> {
    use crate::sysfiles;
    let Ok(list) = tftp_get(server, "SYSFILES.TXT") else {
        tagged!(crate::framebuffer::colors::DIM, "[update] ", "no SYSFILES.TXT on the PC: system files left as they are");
        return Ok(alloc::vec::Vec::new());
    };
    let list = String::from_utf8_lossy(&list).into_owned();
    let mut copied = 0;
    let mut known = alloc::vec::Vec::new();
    for line in list.lines() {
        let f: Vec<&str> = line.split_whitespace().collect();
        let [name, size, crc] = f[..] else { continue };
        let (size, crc) = (size.parse::<usize>().unwrap_or(0), u32::from_str_radix(crc, 16).unwrap_or(0));
        let path = format!("{}\\{}", sysfiles::DIR, name.replace('/', "\\"));
        let known_as = sysfiles::NAMES.iter().position(|n| n.eq_ignore_ascii_case(name));
        match known_as {
            Some(k) => {
                if sysfiles::same(vol, k, size, crc) {
                    continue;
                }
            }
            // A file this kernel doesn't know yet (the new kernel being installed
            // will): copied too, so a new system file needs one update, not two.
            // Names may sit in folders under \ZARUS (WINE/NLS/locale.nls).
            None => {
                if !plain_name(name) {
                    continue;
                }
                if sysfiles::same_on_disk(vol, &path, size, crc) {
                    continue;
                }
            }
        }
        tagged!(crate::framebuffer::colors::OK, "[update] ", "downloading {name} ({} KiB)", size / 1024);
        flush_log();
        // A big one that isn't kept in memory goes straight to the disk, beside the old one
        // until it has arrived and been checked.
        if known_as.is_none() && size > 1 << 20 {
            make_folders(vol, name)?;
            let coming = format!("{}\\NEW.TMP", sysfiles::DIR);
            fetch_to_file(server, name, &coming, "[update] ")?;
            let good = sysfiles::same_on_disk(vol, &coming, size, crc);
            let (_, Some(new)) = vol.lookup(&coming)? else { return Err(format!("{name} went missing")) };
            if !good {
                let _ = vol.delete_entry(&new);
                return Err(format!("{name} arrived damaged"));
            }
            crate::safeupdate::keep(vol, name)?;
            let (dir, there) = vol.lookup(&path)?;
            if let Some(e) = there {
                vol.delete_entry(&e)?;
            }
            vol.rename_entry(&new, dir, name.rsplit('/').next().unwrap_or(name))?;
            copied += 1;
            continue;
        }
        let data = tftp_get(server, name)?;
        if data.len() != size || sysfiles::crc32(&data) != crc {
            return Err(format!("{name} arrived damaged"));
        }
        make_folders(vol, name)?;
        crate::safeupdate::keep(vol, name)?;
        vol.write_path(&path, &data)?;
        copied += 1;
        if let Some(k) = known_as {
            known.push((k, data));
        }
    }
    tagged!(crate::framebuffer::colors::OK, "[update] ", "system files: {copied} copied, the rest unchanged");
    Ok(known)
}

/// Get an address with DHCP; fall back to a link-local one.
fn dhcp(attempts: u32) -> bool {
    let Some(mac) = STATE.lock().as_ref().map(|s| s.mac) else { return false };
    let xid = u32::from_be_bytes([mac[2], mac[3], mac[4], mac[5]]) ^ time::rdtsc() as u32;
    for _attempt in 0..attempts {
        send_udp(None, 68, 67, &dhcp_packet(mac, xid, 1, &[]));
        let deadline = time::deadline(2500);
        let mut offer = None;
        while time::rdtsc() < deadline && offer.is_none() {
            if let Some(p) = poll_frames() {
                if let Some((2, yi, server, _)) = parse_dhcp(&p, xid) {
                    offer = Some((yi, server));
                }
            }
            flush_log();
            sched::sleep_ms(5);
        }
        let Some((yi, server)) = offer else { continue };
        let mut extra = Vec::new();
        extra.extend_from_slice(&[50, 4]);
        extra.extend_from_slice(&yi);
        extra.extend_from_slice(&[54, 4]);
        extra.extend_from_slice(&server);
        send_udp(None, 68, 67, &dhcp_packet(mac, xid, 3, &extra));
        let deadline = time::deadline(2500);
        while time::rdtsc() < deadline {
            if let Some(p) = poll_frames() {
                match parse_dhcp(&p, xid) {
                    Some((5, yi, server, mask)) => {
                        if let Some(s) = STATE.lock().as_mut() {
                            s.ip = yi;
                            s.mask = mask;
                            s.dhcp_server = server;
                            s.router = dhcp_option(&p, 3).unwrap_or([0; 4]);
                            s.dns = dhcp_option(&p, 6).unwrap_or([0; 4]);
                        }
                        tell_inet();
                        tagged!(crate::framebuffer::colors::OK, "[net] ", "address {} from DHCP server {}", ip_str(&yi), ip_str(&server));
                        return true;
                    }
                    Some((6, ..)) => break, // NAK: start over
                    _ => {}
                }
            }
            flush_log();
            sched::sleep_ms(5);
        }
    }
    let mut st = STATE.lock();
    if let Some(s) = st.as_mut().filter(|s| s.ip == [0; 4]) {
        let ip = [169, 254, mac[4].max(1), mac[5].max(1)];
        s.ip = ip;
        s.mask = [255, 255, 0, 0];
        drop(st);
        tell_inet();
        tagged!(crate::framebuffer::colors::WARN, "[net] ", "no DHCP answer yet, using {} (still asking)", ip_str(&ip));
    }
    false
}

fn net_loop() {
    crate::inet::carry(crate::inet::Iface::Usb);
    let mut have_dhcp = dhcp(4);
    let mut last_beacon = 0u64;
    let mut last_dhcp = time::uptime_ms();
    loop {
        // Keep asking for an address now and then (the PC's server may start later),
        // unless a PC already gave us one by talking to us.
        let linklocal = STATE.lock().as_ref().is_some_and(|s| s.ip[0] == 169 && s.ip[1] == 254);
        if !have_dhcp && linklocal && time::uptime_ms() - last_dhcp > 15_000 {
            have_dhcp = dhcp(1);
            last_dhcp = time::uptime_ms();
        }
        poll_frames();
        for f in crate::inet::outgoing(crate::inet::Iface::Usb) {
            let _ = usbnet::send(&f);
        }
        flush_log();
        if UPDATE.swap(false, core::sync::atomic::Ordering::Relaxed) {
            do_update();
        }
        if LISTS.swap(false, core::sync::atomic::Ordering::Relaxed) {
            do_lists_update();
        }
        let put = PUT.lock().take();
        if let Some(name) = put {
            do_put(&name);
        }
        let putapp = PUTAPP.lock().take();
        if let Some(name) = putapp {
            do_putapp(&name);
        }
        // Announce ourselves now and then: every 2 s until a PC says hello, then every
        // 5 s (the PC's tool finds the Surface by hearing from it; a quiet Surface with
        // nothing to log looked gone).
        let no_peer = STATE.lock().as_ref().is_some_and(|s| s.peer.is_none());
        if DEV && time::uptime_ms() - last_beacon > if no_peer { 2000 } else { 5000 } {
            last_beacon = time::uptime_ms();
            send_udp(None, LOG_PORT, LOG_PORT, b"LZHI surface-os");
        }
        crate::inet::take_rest(crate::inet::Iface::Usb, 5);
    }
}
