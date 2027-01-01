//! Intel Integrated Sensor Hub (ISH, PCI 8086:9D35 on the Surface Go): a small processor
//! inside the chipset that runs the accelerometer, gyroscope, light sensor and friends,
//! and offers them to us as HID devices.
//!
//! Layers, all polled:
//! * IPC: 32-bit doorbells plus 128-byte message windows in BAR0 (host->ISH at 0xE0,
//!   ISH->host at 0x60). Protocol 3 = management (reset handshake, clock sync),
//!   protocol 1 = ISHTP.
//! * ISHTP: a 4-byte header (fw client, host client, length, last fragment) and the
//!   bus manager ("HBM", client 0/0): start, list the firmware's clients, read their
//!   properties, connect, flow-control credits (one message per credit, both ways).
//! * HID client (GUID 33AECD58-B679-4E54-9BD9-A04D34F0C226): list HID devices, read
//!   their HID and report descriptors, then sensors publish input reports.
//!
//! Firmware already runs from the chipset's flash on this generation (no loading).

#![allow(dead_code)] // the feature/input commands are used by the sensor drivers next

use crate::{pci, println, sched, time};
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use spin::Mutex;

const PISR: u64 = 0x0C;
const PIMR: u64 = 0x08;
const FWSTS: u64 = 0x34;
const HOST_COMM: u64 = 0x38;
const HOST2ISH_DRBL: u64 = 0x48;
const ISH2HOST_DRBL: u64 = 0x54;
const ISH2HOST_MSG: u64 = 0x60;
const HOST2ISH_MSG: u64 = 0xE0;
const RMP2: u64 = 0x368;

const BUSY: u32 = 1 << 31;
const PROTO_ISHTP: u32 = 1;
const PROTO_MNG: u32 = 3;
const MNG_RX_CMPL_INDICATION: u32 = 2;
const MNG_RESET_NOTIFY: u32 = 3;
const MNG_RESET_NOTIFY_ACK: u32 = 4;
const MNG_SYNC_FW_CLOCK: u32 = 5;

// Bus manager commands.
const HOST_START_REQ: u8 = 0x01;
const HOST_ENUM_REQ: u8 = 0x04;
const HOST_CLIENT_PROPERTIES_REQ: u8 = 0x05;
const CLIENT_CONNECT_REQ: u8 = 0x06;
const FLOW_CONTROL: u8 = 0x08;

// HID client commands.
const GET_HID_DESCRIPTOR: u8 = 0;
const GET_REPORT_DESCRIPTOR: u8 = 1;
pub const GET_FEATURE_REPORT: u8 = 2;
pub const SET_FEATURE_REPORT: u8 = 3;
pub const GET_INPUT_REPORT: u8 = 4;
pub const PUBLISH_INPUT_REPORT: u8 = 5;
pub const PUBLISH_INPUT_REPORT_LIST: u8 = 6;
const DM_ENUM_DEVICES: u8 = 33;

/// The HID client's protocol GUID as it appears in memory (little-endian first fields).
const HID_GUID: [u8; 16] = [
    0x58, 0xCD, 0xAE, 0x33, 0x79, 0xB6, 0x54, 0x4E, 0x9B, 0xD9, 0xA0, 0x4D, 0x34, 0xF0, 0xC2, 0x26,
];
const HOST_CLIENT: u8 = 1;

/// One HID device behind the sensor hub (usually one "sensor collection" device).
#[derive(Clone)]
pub struct HidDev {
    pub id: u8,
    pub vid: u16,
    pub pid: u16,
    pub hid_desc: Vec<u8>,
    pub report_desc: Vec<u8>,
}

pub struct Ish {
    base: u64,
    fw_client: u8,
    /// We may send one message to the HID client per credit the firmware gives us.
    tx_credits: u32,
    /// Fragments of the client message being received.
    rx: Vec<u8>,
    /// Complete client messages not yet handled.
    inbox: Vec<Vec<u8>>,
    pub devices: Vec<HidDev>,
    pub log: Vec<String>,
}

pub static ISH: Mutex<Option<Ish>> = Mutex::new(None);
/// What bring-up said, kept even if it failed.
static START_LOG: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// A message from the hub.
enum Msg {
    None,
    Mng(u32, u32),
    Hbm(Vec<u8>),
    Client,
}

impl Ish {
    fn r(&self, reg: u64) -> u32 {
        unsafe { ((self.base + reg) as *const u32).read_volatile() }
    }
    fn w(&self, reg: u64, v: u32) {
        unsafe { ((self.base + reg) as *mut u32).write_volatile(v) }
    }

    fn note(&mut self, s: String) {
        crate::serial_log!("ish: {s}");
        START_LOG.lock().push(s.clone());
        self.log.push(s);
    }

    /// Put one IPC message in the host->ISH window and ring the doorbell.
    fn send_ipc(&mut self, doorbell: u32, payload: &[u8]) -> Result<(), String> {
        let deadline = time::deadline(500);
        while self.r(HOST2ISH_DRBL) & BUSY != 0 {
            // The hub may be waiting for us to take a message first.
            self.poll_once();
            if time::rdtsc() > deadline {
                return Err(format!("hub didn't take our message (doorbell {:#x})", self.r(HOST2ISH_DRBL)));
            }
            core::hint::spin_loop();
        }
        for (k, c) in payload.chunks(4).enumerate() {
            let mut d = [0u8; 4];
            d[..c.len()].copy_from_slice(c);
            self.w(HOST2ISH_MSG + 4 * k as u64, u32::from_le_bytes(d));
        }
        self.w(HOST2ISH_DRBL, doorbell);
        self.r(FWSTS);
        Ok(())
    }

    fn send_mng(&mut self, cmd: u32, payload: &[u8]) -> Result<(), String> {
        self.send_ipc(BUSY | PROTO_MNG << 10 | cmd << 16 | payload.len() as u32, payload)
    }

    /// Send an ISHTP message (fragmenting into 124-byte pieces if needed).
    fn send_ishtp(&mut self, fw: u8, host: u8, data: &[u8]) -> Result<(), String> {
        let pieces: Vec<&[u8]> = if data.is_empty() { alloc::vec![&data[..]] } else { data.chunks(124).collect() };
        let n = pieces.len();
        for (k, p) in pieces.into_iter().enumerate() {
            let hdr = fw as u32 | (host as u32) << 8 | (p.len() as u32) << 16 | if k == n - 1 { 1 << 31 } else { 0 };
            let mut m = Vec::with_capacity(4 + p.len());
            m.extend_from_slice(&hdr.to_le_bytes());
            m.extend_from_slice(p);
            self.send_ipc(BUSY | PROTO_ISHTP << 10 | m.len() as u32, &m)?;
        }
        Ok(())
    }

    fn send_hbm(&mut self, msg: &[u8]) -> Result<(), String> {
        self.send_ishtp(0, 0, msg)
    }

    /// Take one message from the hub if there is one.
    fn poll_once(&mut self) -> Msg {
        let pisr = self.r(PISR);
        if pisr != 0 {
            self.w(PISR, pisr);
        }
        let drbl = self.r(ISH2HOST_DRBL);
        if drbl & BUSY == 0 {
            return Msg::None;
        }
        let len = (drbl & 0x3FF) as usize;
        let proto = (drbl >> 10) & 0xF;
        let mut buf = Vec::with_capacity(len.min(128) + 3);
        for k in 0..(len.min(128) + 3) / 4 {
            buf.extend_from_slice(&self.r(ISH2HOST_MSG + 4 * k as u64).to_le_bytes());
        }
        buf.truncate(len.min(128));
        let msg = match proto {
            PROTO_MNG => Msg::Mng((drbl >> 16) & 0xF, u32::from_le_bytes([buf.first().copied().unwrap_or(0), buf.get(1).copied().unwrap_or(0), 0, 0])),
            PROTO_ISHTP if buf.len() >= 4 => {
                let hdr = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]);
                let (fw, host, n, last) = (hdr as u8, (hdr >> 8) as u8, ((hdr >> 16) & 0x1FF) as usize, hdr >> 31 != 0);
                let body = buf[4..(4 + n).min(buf.len())].to_vec();
                if fw == 0 && host == 0 {
                    Msg::Hbm(body)
                } else if host == HOST_CLIENT && fw == self.fw_client {
                    self.rx.extend_from_slice(&body);
                    if last {
                        let m = core::mem::take(&mut self.rx);
                        self.inbox.push(m);
                    }
                    Msg::Client
                } else {
                    self.note(format!("message for client {fw}/{host} ignored ({n} bytes)"));
                    Msg::None
                }
            }
            _ => Msg::None,
        };
        self.w(ISH2HOST_DRBL, 0);
        self.r(FWSTS);
        // Flow-control credits from the firmware are bus-manager messages; count them here
        // so every waiting loop sees them.
        if let Msg::Hbm(ref b) = msg {
            if b.first() == Some(&FLOW_CONTROL) && b.get(1) == Some(&self.fw_client) {
                self.tx_credits += 1;
                return Msg::None;
            }
        }
        // The hub restarted its side: acknowledge, like Linux does.
        if let Msg::Mng(MNG_RESET_NOTIFY, id) = msg {
            self.w(HOST_COMM, self.r(HOST_COMM) | 0x80);
            let _ = self.send_mng(MNG_RESET_NOTIFY_ACK, &id.to_le_bytes());
        }
        msg
    }

    /// Wait for a bus-manager message whose command is `cmd` (responses have bit 7 set).
    fn wait_hbm(&mut self, cmd: u8, ms: u64) -> Result<Vec<u8>, String> {
        let deadline = time::deadline(ms);
        loop {
            match self.poll_once() {
                Msg::Hbm(b) if b.first() == Some(&cmd) => return Ok(b),
                Msg::Hbm(b) => self.note(format!("bus message {:#04x} while waiting for {cmd:#04x}", b.first().copied().unwrap_or(0))),
                _ => {}
            }
            if time::rdtsc() > deadline {
                return Err(format!("no answer {cmd:#04x} from the hub (status {:#x})", self.r(FWSTS)));
            }
            sched::sleep_ms(1);
        }
    }

    fn give_credit(&mut self) -> Result<(), String> {
        self.send_hbm(&[FLOW_CONTROL, self.fw_client, HOST_CLIENT, 0, 0, 0, 0, 0])
    }

    /// Send a message to the HID client (waits for a credit).
    pub fn send_client(&mut self, data: &[u8]) -> Result<(), String> {
        let deadline = time::deadline(2000);
        while self.tx_credits == 0 {
            self.poll_once();
            if time::rdtsc() > deadline {
                return Err(String::from("hub gave no credit to send"));
            }
            sched::sleep_ms(1);
        }
        self.tx_credits -= 1;
        let fw = self.fw_client;
        self.send_ishtp(fw, HOST_CLIENT, data)
    }

    /// Next complete message from the HID client, giving the firmware a credit for it.
    pub fn recv_client(&mut self, ms: u64) -> Option<Vec<u8>> {
        let deadline = time::deadline(ms);
        loop {
            if !self.inbox.is_empty() {
                let m = self.inbox.remove(0);
                let _ = self.give_credit();
                return Some(m);
            }
            if let Msg::None = self.poll_once() {
                if time::rdtsc() > deadline {
                    return None;
                }
                sched::sleep_ms(1);
            }
        }
    }

    /// A HID-client request and its response (command with bit 7 set).
    fn request(&mut self, cmd: u8, dev: u8, extra: &[u8]) -> Result<Vec<u8>, String> {
        // Like Linux, requests leave the header's size at 0; the message length says it all.
        let mut m = alloc::vec![cmd, dev, 0, 0, 0, 0];
        m.extend_from_slice(extra);
        self.send_client(&m)?;
        let deadline = time::deadline(3000);
        loop {
            let left = (deadline.saturating_sub(time::rdtsc())) / time::tsc_per_ms().max(1);
            let Some(r) = self.recv_client(left.max(1)) else {
                return Err(format!("no answer to HID command {cmd}"));
            };
            if r.len() >= 6 && r[0] == cmd | 0x80 {
                let size = u16::from_le_bytes([r[4], r[5]]) as usize;
                return Ok(r[6..(6 + size).min(r.len())].to_vec());
            }
            self.note(format!("HID message {:#04x} while waiting for {cmd}", r.first().copied().unwrap_or(0)));
        }
    }
}

/// Bring up the hub and read its sensor descriptions. Returns lines for the screen.
pub fn start() -> Result<(), String> {
    if ISH.lock().is_some() {
        return Ok(());
    }
    let dev = pci::scan()
        .into_iter()
        .find(|d| d.vendor == 0x8086 && d.device == 0x9D35)
        .ok_or_else(|| String::from("no Intel sensor hub on PCI"))?;
    dev.enable();
    let base = dev.bar(0).ok_or_else(|| String::from("sensor hub has no memory address"))?;
    let mut ish = Ish { base, fw_client: 0, tx_credits: 0, rx: Vec::new(), inbox: Vec::new(), devices: Vec::new(), log: Vec::new() };
    let fw = ish.r(FWSTS);
    ish.note(format!("PCI 00:{:02x}.{} BAR0 {base:#x}, firmware status {fw:#010x}", dev.dev, dev.func));
    if fw == u32::MAX {
        return Err(String::from("sensor hub registers read all ones (powered off?)"));
    }

    // 1. Handshake: host ready, interrupts "enabled" (we poll), DMA allowed, reset notify.
    ish.w(HOST_COMM, ish.r(HOST_COMM) | 0x80);
    ish.w(PIMR, (ish.r(PIMR) | 1) & !(1 << 8));
    ish.w(RMP2, 1);
    ish.w(ISH2HOST_DRBL, 0);
    ish.send_mng(MNG_RESET_NOTIFY, &[1, 0, 0, 0])?;
    let deadline = time::deadline(3000);
    loop {
        match ish.poll_once() {
            Msg::Mng(MNG_RESET_NOTIFY_ACK, _) | Msg::Mng(MNG_RESET_NOTIFY, _) => break,
            Msg::Mng(c, v) => ish.note(format!("management message {c} ({v:#x})")),
            _ => {}
        }
        if time::rdtsc() > deadline {
            return Err(format!("hub didn't answer the reset handshake (status {:#x})", ish.r(FWSTS)));
        }
        sched::sleep_ms(1);
    }
    // Firmware up (bit 0) and ISHTP ready (bit 1).
    let deadline = time::deadline(2000);
    while ish.r(FWSTS) & 3 != 3 {
        ish.poll_once();
        if time::rdtsc() > deadline {
            return Err(format!("hub firmware not ready (status {:#x})", ish.r(FWSTS)));
        }
        sched::sleep_ms(5);
    }
    ish.note(format!("handshake done, status {:#010x}", ish.r(FWSTS)));
    // Tell it the time (microseconds since boot; no wall clock yet).
    let us = time::uptime_ms() * 1000;
    let mut t = Vec::new();
    t.extend_from_slice(&us.to_le_bytes());
    t.extend_from_slice(&[1, 0, 0, 0]);
    t.extend_from_slice(&0u64.to_le_bytes());
    ish.send_mng(MNG_SYNC_FW_CLOCK, &t)?;

    // 2. Bus manager: start, list clients, find the HID client.
    ish.send_hbm(&[HOST_START_REQ, 0, 0, 1])?;
    let r = ish.wait_hbm(HOST_START_REQ | 0x80, 2000)?;
    ish.note(format!("bus started: supported {}, firmware version {}.{}", r.get(1).copied().unwrap_or(0), r.get(3).copied().unwrap_or(0), r.get(2).copied().unwrap_or(0)));
    if r.get(1).copied().unwrap_or(0) == 0 {
        return Err(String::from("hub doesn't support our bus protocol version"));
    }
    ish.send_hbm(&[HOST_ENUM_REQ, 0, 0, 0])?;
    let r = ish.wait_hbm(HOST_ENUM_REQ | 0x80, 2000)?;
    let map = &r[4.min(r.len())..];
    let clients: Vec<u8> = (0..256usize).filter(|&b| map.get(b / 8).is_some_and(|m| m & (1 << (b % 8)) != 0)).map(|b| b as u8).collect();
    for &c in &clients {
        ish.send_hbm(&[HOST_CLIENT_PROPERTIES_REQ, c, 0, 0])?;
        let p = ish.wait_hbm(HOST_CLIENT_PROPERTIES_REQ | 0x80, 2000)?;
        if p.len() < 4 + 24 || p[2] != 0 {
            ish.note(format!("client {c}: no properties (status {})", p.get(2).copied().unwrap_or(0xFF)));
            continue;
        }
        let g = &p[4..20];
        let max_len = u32::from_le_bytes([p[24], p[25], p[26], p[27]]);
        let guid = format!(
            "{:02X}{:02X}{:02X}{:02X}-{:02X}{:02X}-{:02X}{:02X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}",
            g[3], g[2], g[1], g[0], g[5], g[4], g[7], g[6], g[8], g[9], g[10], g[11], g[12], g[13], g[14], g[15]
        );
        let is_hid = g == HID_GUID;
        ish.note(format!("client {c}: {guid} v{} max {max_len} bytes{}", p[20], if is_hid { " (HID)" } else { "" }));
        if is_hid && ish.fw_client == 0 {
            ish.fw_client = c;
        }
    }
    if ish.fw_client == 0 {
        return Err(String::from("hub offers no HID client"));
    }

    // 3. Connect to the HID client and give it a credit to talk to us.
    let fwc = ish.fw_client;
    ish.send_hbm(&[CLIENT_CONNECT_REQ, fwc, HOST_CLIENT, 0])?;
    let r = ish.wait_hbm(CLIENT_CONNECT_REQ | 0x80, 3000)?;
    if r.get(3).copied().unwrap_or(1) != 0 {
        return Err(format!("HID client refused the connection (status {})", r.get(3).copied().unwrap_or(0xFF)));
    }
    ish.give_credit()?;

    // 4. HID devices and their descriptors.
    let list = ish.request(DM_ENUM_DEVICES, 0, &[])?;
    let count = list.first().copied().unwrap_or(0) as usize;
    for k in 0..count {
        let o = 1 + 9 * k;
        let Some(d) = list.get(o..o + 9) else { break };
        let id = d[0];
        let vid = u16::from_le_bytes([d[7], d[8]]);
        let pid = u16::from_le_bytes([d[5], d[6]]);
        let hid_desc = ish.request(GET_HID_DESCRIPTOR, id, &[])?;
        let report_desc = ish.request(GET_REPORT_DESCRIPTOR, id, &[])?;
        ish.note(format!("HID device {id}: {vid:04X}:{pid:04X}, report descriptor {} bytes", report_desc.len()));
        ish.devices.push(HidDev { id, vid, pid, hid_desc, report_desc });
    }
    *ISH.lock() = Some(ish);
    Ok(())
}

/// Names for the HID sensor usages (page 0x20) we're likely to meet.
pub fn sensor_name(usage: u16) -> &'static str {
    match usage {
        0x01 => "sensor collection",
        0x41 => "ambient light",
        0x73 => "accelerometer 3D",
        0x76 => "gyroscope 3D",
        0x83 => "compass 3D",
        0x86 => "inclinometer 3D",
        0x8A => "device orientation",
        0x7B => "gravity",
        0x7C => "linear acceleration",
        0x8F => "relative orientation",
        0xE1 => "custom",
        0xE2 => "proximity? (generic)",
        0x11 => "human presence",
        0x08 => "collection (other)",
        _ => "?",
    }
}

/// `sensors`: start the hub (first time) and describe what it offers.
pub fn info() {
    if let Err(e) = start() {
        for l in START_LOG.lock().drain(..) {
            println!("  {l}");
        }
        println!("sensor hub: {e}");
        return;
    }
    let guard = ISH.lock();
    let Some(ish) = guard.as_ref() else { return };
    for l in &ish.log {
        println!("  {l}");
    }
    START_LOG.lock().clear();
    for d in &ish.devices {
        let desc = crate::hid::parse(&d.report_desc);
        let mut apps: Vec<(u16, u16)> = Vec::new();
        for f in &desc.fields {
            if !apps.contains(&f.app) {
                apps.push(f.app);
            }
        }
        let names: Vec<String> = apps
            .iter()
            .map(|&(p, u)| if p == 0x20 { format!("{} ({u:#x})", sensor_name(u)) } else { format!("{p:#x}:{u:#x}") })
            .collect();
        println!("sensor device {}: {}", d.id, if names.is_empty() { String::from("(no input fields)") } else { names.join(", ") });
        // Whole descriptor to the PC for offline decoding (not on screen).
        let hex: String = d.report_desc.iter().map(|b| format!("{b:02x}")).collect();
        for (k, c) in hex.as_bytes().chunks(256).enumerate() {
            crate::net::log_raw(&format!("@@HID {} {} {}\n", d.id, k * 128, core::str::from_utf8(c).unwrap_or("")));
        }
    }
}

/// `sensors watch [seconds]`: show raw input reports the hub publishes.
pub fn watch(seconds: u64) {
    if let Err(e) = start() {
        println!("sensor hub: {e}");
        return;
    }
    let end = time::uptime_ms() + seconds * 1000;
    let mut shown = 0;
    while time::uptime_ms() < end && !crate::term::interrupted() {
        let msg = ISH.lock().as_mut().and_then(|i| i.recv_client(50));
        if let Some(m) = msg {
            if shown < 40 {
                let hex: Vec<String> = m.iter().take(40).map(|b| format!("{b:02x}")).collect();
                println!("  {} bytes: {}", m.len(), hex.join(" "));
            }
            shown += 1;
        }
    }
    println!("{shown} messages in {} s", (time::uptime_ms() + seconds * 1000 - end) / 1000);
}

/// Send a HID request (e.g. SET_FEATURE_REPORT) to sensor device `dev`.
#[allow(dead_code)]
pub fn command(cmd: u8, dev: u8, payload: &[u8]) -> Result<(), String> {
    let mut g = ISH.lock();
    let ish = g.as_mut().ok_or_else(|| String::from("sensor hub not started"))?;
    let mut m = alloc::vec![cmd, dev, 0, 0];
    m.extend_from_slice(&(payload.len() as u16).to_le_bytes());
    m.extend_from_slice(payload);
    ish.send_client(&m)
}

// ---------------------------------------------------------------------------
// HID sensors (usage page 0x20) on top of the HID client
// ---------------------------------------------------------------------------

/// Where one value sits in a feature or input report (offsets in bits, after the id byte).
#[derive(Clone, Copy, Debug)]
pub struct Item {
    pub feature: bool,
    pub report_id: u8,
    pub usage: u16,
    pub bit_offset: usize,
    pub bit_size: usize,
    pub count: usize,
    pub logical_min: i64,
    pub unit_exp: i8,
}

/// The sensor collections of a descriptor: (report id, sensor usage, items).
pub fn sensor_layout(desc: &[u8]) -> Vec<(u8, u16, Vec<Item>)> {
    let mut out: Vec<(u8, u16, Vec<Item>)> = Vec::new();
    let (mut size, mut count, mut lmin, mut exp, mut rid) = (0usize, 0usize, 0i64, 0i8, 0u8);
    let mut locals: Vec<u16> = Vec::new();
    // (usage, kind) per open collection.
    let mut stack: Vec<(u16, u8)> = Vec::new();
    let mut offsets: Vec<(u8, bool, usize)> = Vec::new();
    let mut i = 0;
    while i < desc.len() {
        let p = desc[i];
        let n = [0, 1, 2, 4][(p & 3) as usize];
        let mut v = 0u32;
        for k in 0..n {
            v |= (*desc.get(i + 1 + k).unwrap_or(&0) as u32) << (8 * k);
        }
        i += 1 + n;
        let (kind, tag) = ((p >> 2) & 3, p >> 4);
        match (kind, tag) {
            (0, 0xA) => {
                let u = locals.first().copied().unwrap_or(0);
                // A physical collection at depth 1 is one sensor.
                if stack.len() == 1 && v == 0 {
                    out.push((rid, u, Vec::new()));
                }
                stack.push((u, v as u8));
                locals.clear();
            }
            (0, 0xC) => {
                stack.pop();
            }
            (0, 0x8) | (0, 0xB) => {
                let feature = tag == 0xB;
                // Inside a logical (selector) collection the value is named by the collection.
                let usage = match stack.last() {
                    Some(&(u, 2)) => u,
                    _ => locals.first().copied().unwrap_or(0),
                };
                let idx = match offsets.iter().position(|&(r, f, _)| r == rid && f == feature) {
                    Some(x) => x,
                    None => {
                        offsets.push((rid, feature, 0));
                        offsets.len() - 1
                    }
                };
                let at = offsets[idx].2;
                offsets[idx].2 += size * count;
                if v & 1 == 0 {
                    if let Some(s) = out.last_mut() {
                        s.2.push(Item { feature, report_id: rid, usage, bit_offset: at, bit_size: size, count, logical_min: lmin, unit_exp: exp });
                    }
                }
                locals.clear();
            }
            (0, 0x9) => locals.clear(),
            (1, 0x1) => {
                lmin = match n {
                    1 => v as u8 as i8 as i64,
                    2 => v as u16 as i16 as i64,
                    _ => v as i32 as i64,
                }
            }
            (1, 0x5) => exp = if v & 8 != 0 { (v as i8) | !0xF } else { (v & 0xF) as i8 },
            (1, 0x7) => size = v as usize,
            (1, 0x8) => rid = v as u8,
            (1, 0x9) => count = v as usize,
            (2, 0x0) => locals.push(v as u16),
            _ => {}
        }
    }
    out
}

fn read_bits(data: &[u8], bit: usize, size: usize, signed: bool) -> i64 {
    let mut v: u64 = 0;
    for k in 0..size.min(64) {
        let b = bit + k;
        if data.get(b / 8).is_some_and(|x| x >> (b % 8) & 1 != 0) {
            v |= 1 << k;
        }
    }
    if signed && size < 64 && v >> (size - 1) & 1 != 0 {
        (v | !0u64 << size) as i64
    } else {
        v as i64
    }
}

fn write_bits(data: &mut [u8], bit: usize, size: usize, value: u64) {
    for k in 0..size {
        let b = bit + k;
        if let Some(x) = data.get_mut(b / 8) {
            if value >> k & 1 != 0 {
                *x |= 1 << (b % 8);
            } else {
                *x &= !(1 << (b % 8));
            }
        }
    }
}

const USAGE_REPORT_STATE: u16 = 0x316;
const USAGE_POWER_STATE: u16 = 0x319;
const USAGE_REPORT_INTERVAL: u16 = 0x30E;

/// Latest decoded value of each sensor: (sensor usage, text).
static READINGS: Mutex<Vec<(u16, String)>> = Mutex::new(Vec::new());

/// Turn on every sensor of every HID device: report state "all events", power D0,
/// report every `interval_ms`. Returns a line per sensor.
pub fn enable_all(interval_ms: u32) -> Vec<String> {
    let mut lines = Vec::new();
    let mut g = ISH.lock();
    let Some(ish) = g.as_mut() else { return lines };
    let devs = ish.devices.clone();
    for d in &devs {
        for (rid, usage, items) in sensor_layout(&d.report_desc) {
            let name = sensor_name(usage);
            let feat = match ish.request(GET_FEATURE_REPORT, d.id, &[rid]) {
                Ok(f) => f,
                Err(e) => {
                    lines.push(format!("{name}: can't read settings ({e})"));
                    continue;
                }
            };
            // The report comes back with its id byte first.
            let mut buf = feat.clone();
            if buf.first() != Some(&rid) {
                buf.insert(0, rid);
            }
            let set = |u: u16, val: u64, buf: &mut Vec<u8>| {
                if let Some(it) = items.iter().find(|it| it.feature && it.usage == u) {
                    write_bits(&mut buf[1..], it.bit_offset, it.bit_size, val);
                }
            };
            // Selector values are 1-based when the logical minimum is 1:
            // report state 2 = all events, power state 2 = D0 full power.
            let base = |u: u16| items.iter().find(|it| it.feature && it.usage == u).map_or(0, |it| it.logical_min as u64);
            set(USAGE_REPORT_STATE, base(USAGE_REPORT_STATE) + 1, &mut buf);
            set(USAGE_POWER_STATE, base(USAGE_POWER_STATE) + 1, &mut buf);
            set(USAGE_REPORT_INTERVAL, interval_ms as u64, &mut buf);
            let r = ish.request(SET_FEATURE_REPORT, d.id, &buf);
            lines.push(format!(
                "{name} (device {} report {rid}): {} bytes of settings, {}",
                d.id,
                feat.len(),
                match r {
                    Ok(_) => String::from("switched on"),
                    Err(e) => format!("switch on failed: {e}"),
                }
            ));
        }
    }
    lines
}

/// The same reading as a whole number of thousandths (milli-g, milli-lux...).
fn milli(v: i64, exp: i8) -> i64 {
    let mut x = v as i128 * 1000;
    for _ in 0..(-exp).max(0) {
        x /= 10;
    }
    for _ in 0..exp.max(0) {
        x *= 10;
    }
    x as i64
}

/// Latest numeric values (in thousandths) per sensor usage, for the desktop.
static VALUES: Mutex<Vec<(u16, Vec<i64>)>> = Mutex::new(Vec::new());
/// Set once `sensors on` has started the background reader.
static RUNNING: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// Latest values of one sensor (usage 0x41 light in milli-lux, 0x73 accelerometer in milli-g).
pub fn values(usage: u16) -> Option<Vec<i64>> {
    VALUES.lock().iter().find(|(u, _)| *u == usage).map(|(_, v)| v.clone())
}

/// `sensors light LUX`: as if the light sensor saw that much.
pub fn pretend_light(lux: i64) {
    let mut v = VALUES.lock();
    v.retain(|(u, _)| *u != 0x41);
    v.push((0x41, alloc::vec![lux * 1000]));
    println!("light sensor: {lux} lux");
}

/// All latest readings as (sensor name, text), for the Sensors app.
pub fn readings() -> Vec<(&'static str, String)> {
    READINGS.lock().iter().map(|(u, t)| (sensor_name(*u), t.clone())).collect()
}

/// Whether the sensors have been switched on.
pub fn running() -> bool {
    RUNNING.load(core::sync::atomic::Ordering::Relaxed)
}

fn scaled(v: i64, exp: i8) -> String {
    // Fixed point with up to 3 decimals.
    let mut x = v as f64;
    let mut e = exp;
    while e < 0 {
        x /= 10.0;
        e += 1;
    }
    while e > 0 {
        x *= 10.0;
        e -= 1;
    }
    let neg = x < 0.0;
    let m = (if neg { -x } else { x } * 1000.0 + 0.5) as u64;
    format!("{}{}.{:03}", if neg { "-" } else { "" }, m / 1000, m % 1000)
}

/// Decode one input report from sensor device `dev`, remembering the reading.
fn decode_input(dev: &HidDev, report: &[u8]) {
    let Some(&rid) = report.first() else { return };
    let Some((_, usage, items)) = sensor_layout(&dev.report_desc).into_iter().find(|s| s.0 == rid) else { return };
    let vals: Vec<String> = items
        .iter()
        .filter(|it| !it.feature && (0x400..0x500).contains(&it.usage))
        .flat_map(|it| {
            (0..it.count).map(move |k| {
                let raw = read_bits(&report[1..], it.bit_offset + k * it.bit_size, it.bit_size, it.logical_min < 0);
                scaled(raw, it.unit_exp)
            })
        })
        .collect();
    let unit = match usage {
        0x73 => " g",
        0x76 => " deg/s",
        0x41 => " lux",
        _ => "",
    };
    let text = format!("{}{unit}", vals.join(" "));
    let nums: Vec<i64> = items
        .iter()
        .filter(|it| !it.feature && (0x400..0x500).contains(&it.usage))
        .flat_map(|it| {
            (0..it.count).map(move |k| {
                let raw = read_bits(&report[1..], it.bit_offset + k * it.bit_size, it.bit_size, it.logical_min < 0);
                milli(raw, it.unit_exp)
            })
        })
        .collect();
    {
        let mut v = VALUES.lock();
        match v.iter_mut().find(|(u, _)| *u == usage) {
            Some(e) => e.1 = nums,
            None => v.push((usage, nums)),
        }
    }
    let mut r = READINGS.lock();
    match r.iter_mut().find(|(u, _)| *u == usage) {
        Some(e) => e.1 = text,
        None => r.push((usage, text)),
    }
}

/// Handle a HID client message: input reports update the readings.
fn handle_client_msg(m: &[u8]) {
    if m.len() < 6 {
        return;
    }
    let (cmd, dev_id) = (m[0] & 0x7F, m[1]);
    let size = u16::from_le_bytes([m[4], m[5]]) as usize;
    let devs = match ISH.try_lock() {
        Some(g) => g.as_ref().map(|i| i.devices.clone()).unwrap_or_default(),
        None => return,
    };
    let Some(dev) = devs.iter().find(|d| d.id == dev_id) else { return };
    match cmd {
        PUBLISH_INPUT_REPORT | GET_INPUT_REPORT => decode_input(dev, &m[6..(6 + size).min(m.len())]),
        PUBLISH_INPUT_REPORT_LIST => {
            // u16 total, u8 count, u8 flags, then {u16 size, header, payload}...
            let p = &m[6..(6 + size).min(m.len())];
            let n = p.get(2).copied().unwrap_or(0) as usize;
            let mut at = 4;
            for _ in 0..n {
                let Some(s) = p.get(at..at + 2).map(|b| u16::from_le_bytes([b[0], b[1]]) as usize) else { break };
                let start = at + 2 + 6;
                let end = (at + 2 + s).min(p.len());
                if start <= end {
                    let d = devs.iter().find(|d| Some(&d.id) == p.get(at + 3)).unwrap_or(dev);
                    decode_input(d, &p[start..end]);
                }
                at += 2 + s;
            }
        }
        _ => {}
    }
}

/// `sensors on`: switch the sensors on and keep reading them in the background.
pub fn switch_on() {
    if let Err(e) = start() {
        println!("sensor hub: {e}");
        return;
    }
    for l in enable_all(100) {
        println!("  {l}");
    }
    if !RUNNING.swap(true, core::sync::atomic::Ordering::SeqCst) {
        sched::spawn(|| {
            // Some sensors only publish on change; ask each one every half second too.
            let mut next_poll = 0u64;
            loop {
                let msg = ISH.lock().as_mut().and_then(|i| i.recv_client(0));
                match msg {
                    Some(m) => handle_client_msg(&m),
                    None => sched::sleep_ms(10),
                }
                if time::uptime_ms() >= next_poll {
                    next_poll = time::uptime_ms() + 500;
                    let targets: Vec<(u8, u8)> = ISH
                        .lock()
                        .as_ref()
                        .map(|i| i.devices.iter().flat_map(|d| sensor_layout(&d.report_desc).into_iter().map(move |s| (d.id, s.0))).collect())
                        .unwrap_or_default();
                    for (dev, rid) in targets {
                        if let Some(i) = ISH.lock().as_mut() {
                            let _ = i.send_client(&[GET_INPUT_REPORT, dev, 0, 0, 0, 0, rid]);
                        }
                        // Take the answer before the next request (one credit at a time).
                        let msg = ISH.lock().as_mut().and_then(|i| i.recv_client(200));
                        if let Some(m) = msg {
                            handle_client_msg(&m);
                        }
                    }
                }
            }
        });
    }
    println!("sensors on: `sensors show` prints the latest readings");
}

pub fn show() {
    let r = READINGS.lock();
    if r.is_empty() {
        println!("no readings yet (sensors on first)");
    }
    for (u, t) in r.iter() {
        println!("  {:18} {t}", sensor_name(*u));
    }
}

/// Latest accelerometer reading in g (x, y, z), for screen rotation later.
#[allow(dead_code)]
pub fn accel() -> Option<String> {
    READINGS.lock().iter().find(|(u, _)| *u == 0x73).map(|(_, t)| t.clone())
}
