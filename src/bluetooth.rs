//! Bluetooth, part 1: talking to the Surface Go's Bluetooth chip (Qualcomm QCA6174,
//! which sits on an internal USB port) with HCI commands, and scanning for keyboards.
//!
//! HCI over USB: commands go out as class control transfers on endpoint 0, events come
//! back on an interrupt IN endpoint, possibly split across several USB packets.

use crate::xhci::{self, Device, IntIn};
use crate::{println, sched, time};
use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};
use spin::Mutex;

mod remote;
mod sbc;
mod sdp;
pub mod speaker;

pub struct Link {
    pub controller: usize,
    dev: Device,
    pub events: IntIn,
    partial: Vec<u8>,
    /// Events for whoever scans, pairs or reconnects the keyboard (one at a time).
    queue: VecDeque<Vec<u8>>,
    /// Answers to commands, apart from the events: a scan emptying the queue can't take them.
    answers: VecDeque<Vec<u8>>,
    /// The classic link (a speaker), beside the keyboard's.
    classic: speaker::Classic,
    /// Bulk endpoints for ACL data (connections), opened when first needed.
    pub acl_in: Option<IntIn>,
    acl_out: Option<IntIn>,
    acl_partial: Vec<u8>,
    l2cap_partial: Vec<u8>,
    /// Complete L2CAP packets: (channel id, payload).
    l2cap: VecDeque<(u16, Vec<u8>)>,
    /// Packets to send from the polling thread (replies the peer expects quickly).
    out_acl: VecDeque<Vec<u8>>,
    out_hci: VecDeque<Vec<u8>>,
    conn: Option<u16>,
    acl_mtu: usize,
    /// Attribute handles whose notifications are keyboard reports, and how to read them.
    kb_handles: Vec<(u16, KbLayout)>,
    /// Attribute handles of mouse/touchpad reports, and how to read them.
    ptr_handles: Vec<(u16, crate::hid::PointerLayout)>,
    /// Attribute handles of reports with media keys (what the Fn keys send).
    media_handles: Vec<(u16, crate::hid::MediaLayout)>,
    pub pointer_reports: u64,
    last_report: [u8; 8],
    pub reports: u64,
    /// Notifications that weren't keyboard reports, and the last one seen (for `bt`).
    other_notes: u64,
    last_note: Vec<u8>,
    last_log_ms: u64,
    /// Short log of Bluetooth traffic during pairing, shown when it fails.
    trace: Vec<String>,
    /// Packets the chip can still take (ACL flow control), and its total.
    credits: usize,
    max_credits: usize,
}

/// Where the keys are in one HID input report, from the keyboard's report map.
#[derive(Clone, Default)]
struct KbLayout {
    /// Bit offsets of modifier bits (usage 0xE0..0xE7).
    mods: Vec<(usize, u8)>,
    /// Bit offsets and sizes of key array slots.
    slots: Vec<(usize, usize)>,
    /// Bit offsets of 1-bit key fields (NKRO keyboards), with their key code.
    bits: Vec<(usize, u8)>,
}

impl KbLayout {
    /// The fixed 8-byte boot keyboard report.
    fn boot() -> KbLayout {
        KbLayout {
            mods: (0..8).map(|i| (i, 0xE0 + i as u8)).collect(),
            slots: (2..8).map(|i| (i * 8, 8)).collect(),
            bits: Vec::new(),
        }
    }

    fn from_map(d: &crate::hid::Descriptor, report_id: u8) -> KbLayout {
        let mut k = KbLayout::default();
        for f in d.fields.iter().filter(|f| f.report_id == report_id && f.page == 0x07) {
            match (f.usage, f.bit_size) {
                (0xE0..=0xE7, 1) => k.mods.push((f.bit_offset, f.usage as u8)),
                (u, 1) if u < 0xE0 => k.bits.push((f.bit_offset, u as u8)),
                (_, n) if n >= 8 => k.slots.push((f.bit_offset, n.min(16))),
                _ => {}
            }
        }
        k
    }

    fn is_keyboard(&self) -> bool {
        !self.slots.is_empty() || !self.bits.is_empty()
    }

    /// Turn a report into the boot format the key decoder understands.
    fn to_boot(&self, body: &[u8]) -> [u8; 8] {
        let bit = |o: usize| o / 8 < body.len() && body[o / 8] >> (o % 8) & 1 != 0;
        let mut out = [0u8; 8];
        for &(o, u) in &self.mods {
            if bit(o) {
                out[0] |= 1 << (u - 0xE0);
            }
        }
        let mut n = 2;
        let mut push = |code: u8| {
            if code >= 4 && n < 8 && !out[2..n].contains(&code) {
                out[n] = code;
                n += 1;
            }
        };
        for &(o, size) in &self.slots {
            let mut v = 0u32;
            for b in 0..size {
                if bit(o + b) {
                    v |= 1 << b;
                }
            }
            if v < 256 {
                push(v as u8);
            }
        }
        for &(o, code) in &self.bits {
            if bit(o) {
                push(code);
            }
        }
        out
    }
}

impl Link {
    /// One USB packet of event data arrived.
    pub fn receive(&mut self, chunk: &[u8]) {
        self.partial.extend_from_slice(chunk);
        while self.partial.len() >= 2 && self.partial.len() >= 2 + self.partial[1] as usize {
            let total = 2 + self.partial[1] as usize;
            let event: Vec<u8> = self.partial.drain(..total).collect();
            if self.conn.is_some() && !matches!(event[0], 0x0E | 0x0F | 0x13) {
                let sub = if event[0] == 0x3E && event.len() > 2 { format!("/{:02x}", event[2]) } else { String::new() };
                self.log(format!("E{:02x}{sub}", event[0]));
            }
            match event[0] {
                // Number Of Completed Packets: the chip has room for more of our data.
                0x13 if event.len() >= 3 => {
                    let n = event[2] as usize;
                    for i in 0..n {
                        let at = 3 + i * 4;
                        if event.len() >= at + 4 {
                            let handle = u16::from_le_bytes([event[at], event[at + 1]]) & 0x0FFF;
                            let done = u16::from_le_bytes([event[at + 2], event[at + 3]]) as usize;
                            if !self.classic.completed(handle, done) {
                                self.credits = (self.credits + done).min(self.max_credits);
                            }
                        }
                    }
                }
                0x13 => {}
                0x0E | 0x0F => {
                    if self.answers.len() >= 32 {
                        self.answers.pop_front();
                    }
                    self.answers.push_back(event);
                }
                _ if self.classic.wants(&event) => self.credits = (self.credits + self.classic.event(event)).min(self.max_credits),
                // LE Remote Connection Parameter Request: the keyboard wants other timing.
                // Accept it, or the link layer stalls (no encryption, no data).
                0x3E if event.len() >= 13 && event[2] == 0x06 => {
                    let mut cmd = Vec::new();
                    cmd.extend_from_slice(&0x2020u16.to_le_bytes());
                    cmd.push(14);
                    cmd.extend_from_slice(&event[3..13]);
                    cmd.extend_from_slice(&[0, 0, 0, 0]);
                    self.out_hci.push_back(cmd);
                }
                0x05 if event.len() >= 6 => {
                    let handle = u16::from_le_bytes([event[3], event[4]]);
                    if self.conn == Some(handle) {
                        self.conn = None;
                        self.kb_handles.clear();
                        self.ptr_handles.clear();
                        self.media_handles.clear();
                        crate::xhci::release_keys();
                        // Who ended it, and when: 0x13 the keyboard itself (its own sleep),
                        // 0x08 the radio lost it, 0x16 this Surface.
                        let up_s = time::uptime_ms().saturating_sub(CONN_INFO.lock().since_ms) / 1000;
                        let state = if crate::power::asleep() { "Surface asleep" } else { "Surface awake" };
                        println!("bt: link lost, reason {:#04x} ({}), {state}, up {} min {} s", event[5], disconnect_reason(event[5]), up_s / 60, up_s % 60);
                        if BONDED.load(Ordering::SeqCst) {
                            println!("Bluetooth keyboard disconnected (reason {:#04x}). It reconnects when it wakes up.", event[5]);
                        } else {
                            println!("Bluetooth keyboard disconnected (reason {:#04x}). Type bt pair to connect again.", event[5]);
                        }
                    }
                    self.queue.push_back(event);
                }
                _ => {
                    if self.queue.len() >= 256 {
                        self.queue.pop_front();
                    }
                    self.queue.push_back(event);
                }
            }
        }
    }

    /// One USB packet of ACL data arrived: reassemble HCI ACL packets, then L2CAP.
    pub fn receive_acl(&mut self, chunk: &[u8], keys: &mut Vec<xhci::Key>) {
        self.acl_partial.extend_from_slice(chunk);
        while self.acl_partial.len() >= 4 {
            let len = u16::from_le_bytes([self.acl_partial[2], self.acl_partial[3]]) as usize;
            if self.acl_partial.len() < 4 + len {
                break;
            }
            let packet: Vec<u8> = self.acl_partial.drain(..4 + len).collect();
            let pb = (packet[1] >> 4) & 3;
            if self.classic.receive(u16::from_le_bytes([packet[0], packet[1]]) & 0x0FFF, pb == 1, &packet[4..]) {
                continue;
            }
            if pb == 1 {
                self.log(format!("<+{len}"));
            }
            if pb == 1 {
                self.l2cap_partial.extend_from_slice(&packet[4..]);
            } else {
                self.l2cap_partial = packet[4..].to_vec();
            }
            let l = &self.l2cap_partial;
            if l.len() >= 4 && l.len() >= 4 + u16::from_le_bytes([l[0], l[1]]) as usize {
                let total = 4 + u16::from_le_bytes([l[0], l[1]]) as usize;
                let cid = u16::from_le_bytes([l[2], l[3]]);
                let payload = l[4..total].to_vec();
                self.l2cap_partial.clear();
                self.log(format!("<{cid}:{:02x}", payload.first().copied().unwrap_or(0)));
                self.dispatch(cid, payload, keys);
            }
        }
    }

    fn dispatch(&mut self, cid: u16, p: Vec<u8>, keys: &mut Vec<xhci::Key>) {
        let Some(handle) = self.conn else { return };
        match (cid, p.first().copied()) {
            // ATT notification: maybe a key report.
            (4, Some(0x1B)) if p.len() >= 3 => {
                let h = u16::from_le_bytes([p[1], p[2]]);
                let body = &p[3..];
                if let Some(l) = self.kb_handles.iter().find(|k| k.0 == h).map(|k| &k.1) {
                    self.reports += 1;
                    LAST_KEY_MS.store(time::uptime_ms(), Ordering::Relaxed);
                    let report = l.to_boot(body);
                    xhci::decode(&self.last_report, &report, keys);
                    self.last_report = report;
                } else if let Some(l) = self.ptr_handles.iter_mut().find(|k| k.0 == h).map(|k| &mut k.1) {
                    self.pointer_reports += 1;
                    crate::input::pointer(l.decode(body, time::uptime_ms()));
                } else {
                    self.other_notes += 1;
                    let hex: Vec<String> = body.iter().take(12).map(|x| format!("{x:02x}")).collect();
                    xhci::note_special(format!("report at {h}: {}", hex.join(" ")));
                }
                // Media keys usually have a report of their own; some share one.
                if let Some(l) = self.media_handles.iter_mut().find(|k| k.0 == h).map(|k| &mut k.1) {
                    let (pressed, any) = l.decode(body);
                    if !pressed.is_empty() {
                        LAST_KEY_MS.store(time::uptime_ms(), Ordering::Relaxed);
                    }
                    xhci::media(&pressed, any, keys);
                }
                self.last_note = p[1..].to_vec();
                self.last_note.truncate(12);
            }
            // ATT indication: must be confirmed.
            (4, Some(0x1D)) => self.out_acl.push_back(acl_packet(handle, 4, &[0x1E], self.acl_mtu)),
            // ATT requests from the keyboard to us: we have no attributes to offer.
            (4, Some(0x02)) => self.out_acl.push_back(acl_packet(handle, 4, &[0x03, 23, 0], self.acl_mtu)),
            (4, Some(op @ (0x04 | 0x06 | 0x08 | 0x0A | 0x0C | 0x10 | 0x12 | 0x18))) => {
                let h = if p.len() >= 3 { [p[1], p[2]] } else { [0, 0] };
                let code = if matches!(op, 0x04 | 0x06 | 0x08 | 0x10) { 0x0A } else { 0x01 };
                self.out_acl.push_back(acl_packet(handle, 4, &[0x01, op, h[0], h[1], code], self.acl_mtu));
            }
            // L2CAP signalling: accept connection parameter update requests.
            (5, Some(0x12)) if p.len() >= 12 => {
                let id = p[1];
                self.out_acl.push_back(acl_packet(handle, 5, &[0x13, id, 2, 0, 0, 0], self.acl_mtu));
                let mut cmd = Vec::new();
                cmd.extend_from_slice(&0x2013u16.to_le_bytes());
                cmd.push(14);
                cmd.extend_from_slice(&handle.to_le_bytes());
                cmd.extend_from_slice(&p[4..12]);
                cmd.extend_from_slice(&[0, 0, 0, 0]);
                self.out_hci.push_back(cmd);
            }
            _ => {
                if self.l2cap.len() >= 64 {
                    self.l2cap.pop_front();
                }
                self.l2cap.push_back((cid, p));
            }
        }
    }

    fn log(&mut self, s: String) {
        // Mark pauses of 200 ms or more, so a photo or the log shows where things stalled.
        let now = time::uptime_ms();
        if self.last_log_ms != 0 && now - self.last_log_ms >= 200 && self.trace.len() < 60 {
            self.trace.push(format!("[{}ms]", now - self.last_log_ms));
        }
        self.last_log_ms = now;
        if self.trace.len() < 60 {
            self.trace.push(s);
        }
    }

    /// Send queued replies. Called from the polling thread with the USB lock held.
    pub fn flush_outgoing(&mut self, c: &mut xhci::Controller) {
        while self.credits > 0 {
            let Some(pkt) = self.out_acl.pop_front() else { break };
            self.credits -= 1;
            if pkt.len() > 8 {
                let cid = u16::from_le_bytes([pkt[6], pkt[7]]);
                self.log(format!(">{cid}:{:02x}", pkt.get(8).copied().unwrap_or(0)));
            }
            if let Some(out) = self.acl_out.as_mut() {
                let _ = c.bulk_send(out, &pkt);
            }
        }
        while let Some(mut cmd) = self.out_hci.pop_front() {
            let len = (cmd.len() as u16).to_le_bytes();
            let _ = c.control_transfer(&mut self.dev, [0x20, 0, 0, 0, 0, 0, len[0], len[1]], Some(&mut cmd));
        }
    }
}

/// Build one HCI ACL packet (no fragmentation needed for our small packets, but
/// split anyway if the controller's buffer is smaller).
fn acl_packet(handle: u16, cid: u16, payload: &[u8], mtu: usize) -> Vec<u8> {
    let mut l2 = Vec::with_capacity(4 + payload.len());
    l2.extend_from_slice(&(payload.len() as u16).to_le_bytes());
    l2.extend_from_slice(&cid.to_le_bytes());
    l2.extend_from_slice(payload);
    let mut out = Vec::new();
    for (i, part) in l2.chunks(mtu.max(8)).enumerate() {
        let flags: u16 = if i == 0 { 0x0000 } else { 0x1000 };
        out.extend_from_slice(&(handle | flags).to_le_bytes());
        out.extend_from_slice(&(part.len() as u16).to_le_bytes());
        out.extend_from_slice(part);
    }
    out
}

static INFO: Mutex<Vec<String>> = Mutex::new(Vec::new());
static SCANNING: Mutex<bool> = Mutex::new(false);
/// Pairing wants the radio: a scan under way ends early.
static STOP_SCAN: AtomicBool = AtomicBool::new(false);
static OWN_ADDR: Mutex<[u8; 6]> = Mutex::new([0; 6]);

const QCA_VENDORS: [u16; 5] = [0x0CF3, 0x0489, 0x04CA, 0x13D3, 0x0930];

/// Qualcomm's RAM patch and configuration (nvm()) for the QCA6174 "Rome 3.2" Bluetooth ROM
/// (version 0x302) in the Surface Go, from linux-firmware (qca/). Linux always loads these;
/// without them the chip's link layer is unreliable. Licence: firmware/qca/LICENSE.*.
/// Files on the stick (\ZARUS\BTPATCH.BIN, BTNVM.BIN), see sysfiles.rs.
fn rampatch() -> &'static [u8] {
    crate::sysfiles::bytes(crate::sysfiles::BT_PATCH)
}
fn nvm() -> &'static [u8] {
    crate::sysfiles::bytes(crate::sysfiles::BT_NVM)
}

/// Qualcomm vendor request (IN) on endpoint 0.
fn qca_vendor_in(req: u8, len: usize) -> Option<Vec<u8>> {
    xhci::with_usb(|u| {
        let bt = u.bluetooth.as_mut()?;
        let mut v = alloc::vec![0u8; len];
        u.controllers[bt.controller].control_transfer_wait(&mut bt.dev, [0xC0, req, 0, 0, 0, 0, len as u8, 0], Some(&mut v), 2000).ok()?;
        Some(v)
    })
    .flatten()
}

/// Open the bulk endpoints (ACL data, also used for firmware download) if not open yet.
fn open_data() -> bool {
    xhci::with_usb(|u| {
        let bt = u.bluetooth.as_mut()?;
        if bt.acl_in.is_none() {
            let (rx, tx) = u.controllers[bt.controller].open_bulk(&mut bt.dev, 0)?;
            bt.acl_in = Some(rx);
            bt.acl_out = Some(tx);
        }
        Some(())
    })
    .flatten()
    .is_some()
}

/// Qualcomm download: the header goes as a vendor control request, the rest as bulk data
/// in 4 KiB pieces (same as Linux btusb).
fn qca_download(fw: &[u8], hdr: usize) -> Result<(), String> {
    let mut head = fw[..hdr].to_vec();
    let l = (hdr as u16).to_le_bytes();
    xhci::with_usb(|u| {
        let bt = u.bluetooth.as_mut().ok_or_else(|| String::from("no link"))?;
        u.controllers[bt.controller].control_transfer_wait(&mut bt.dev, [0x40, 0x01, 0, 0, 0, 0, l[0], l[1]], Some(&mut head), 5000).map(|_| ())
    })
    .ok_or("USB not running")?
    .map_err(|e| format!("header: {e}"))?;
    sched::sleep_ms(20); // the chip switches its bulk endpoint from data to download
    for (i, chunk) in fw[hdr..].chunks(4096).enumerate() {
        xhci::with_usb(|u| {
            let bt = u.bluetooth.as_mut().ok_or_else(|| String::from("no link"))?;
            let out = bt.acl_out.as_mut().ok_or_else(|| String::from("no data endpoint"))?;
            u.controllers[bt.controller].bulk_send_wait(out, chunk, 3000)
        })
        .ok_or("USB not running")?
        .map_err(|e| format!("{e} at piece {i}"))?;
    }
    Ok(())
}

fn port_status() -> u32 {
    xhci::with_usb(|u| u.bluetooth.as_ref().map(|b| u.controllers[b.controller].port_status(b.dev.port))).flatten().unwrap_or(0)
}

/// `bt fw`: send Qualcomm's patch and settings to the chip, printing every step.
pub fn firmware() {
    if INFO.lock().is_empty() {
        println!("Bluetooth is not running. Type usb to see what USB setup found.");
        return;
    }
    sched::spawn(|| {
        let say = |t: String| step(&t);
        let (Some(v), Some(st)) = (qca_vendor_in(0x09, 20), qca_vendor_in(0x05, 1)) else {
            say(String::from("fw: could not read the chip's version"));
            return;
        };
        let rom = u32::from_le_bytes([v[0], v[1], v[2], v[3]]);
        let patch = u32::from_le_bytes([v[4], v[5], v[6], v[7]]);
        let status = st[0];
        say(format!("fw: ROM {rom:#x} patch {patch:#x} status {status:#04x} port {:#010x}", port_status()));
        if rom != 0x302 {
            say(String::from("fw: no firmware bundled for this ROM"));
            return;
        }
        if rampatch().len() < 28 || nvm().len() < 4 {
            say(String::from("fw: the Bluetooth firmware is missing on the stick (\\ZARUS\\BTPATCH.BIN, BTNVM.BIN)"));
            return;
        }
        if !open_data() {
            say(String::from("fw: could not open the data endpoints"));
            return;
        }
        if status & 0x80 == 0 {
            let rpatch = u16::from_le_bytes([rampatch()[20], rampatch()[21]]) as u32;
            let r = qca_download(rampatch(), 28);
            say(format!("fw: patch {rpatch:#x} ({} bytes): {}", rampatch().len(), r.err().unwrap_or_else(|| String::from("sent"))));
            sched::sleep_ms(200);
            say(format!("fw: port after patch {:#010x}", port_status()));
        } else {
            say(String::from("fw: patch already loaded"));
        }
        match qca_vendor_in(0x05, 1) {
            Some(st) => say(format!("fw: status now {:#04x}", st[0])),
            None => say(String::from("fw: status query failed after patch")),
        }
        if status & 0x40 == 0 {
            let r = qca_download(nvm(), 4);
            say(format!("fw: settings ({} bytes): {}", nvm().len(), r.err().unwrap_or_else(|| String::from("sent"))));
            sched::sleep_ms(200);
        }
        match command(0x0C03, &[], 5000) {
            Ok(r) => say(format!("fw: HCI reset status {:#04x}", r.first().copied().unwrap_or(0xFF))),
            Err(e) => say(format!("fw: HCI reset: {e}")),
        }
        if let Ok(r) = command(0x1001, &[], 1000) {
            if r.len() >= 9 {
                say(format!("fw: LMP subversion now {:#x}", u16::from_le_bytes([r[7], r[8]])));
            }
        }
        let _ = command(0x0C01, &0x2000_9FFF_FFFF_FFFFu64.to_le_bytes(), 1000);
        let _ = command(0x2001, &0x3Fu64.to_le_bytes(), 1000);
        match qca_vendor_in(0x05, 1) {
            Some(st) => say(format!("fw: done, status {:#04x}, port {:#010x}", st[0], port_status())),
            None => say(format!("fw: done, status unreadable, port {:#010x}", port_status())),
        }
    });
}

/// Is this event the answer (Command Complete or Command Status) to `opcode`?
fn answers(e: &[u8], opcode: u16) -> bool {
    let op = opcode.to_le_bytes();
    (e[0] == 0x0E && e.len() >= 6 && e[3..5] == op) || (e[0] == 0x0F && e.len() >= 6 && e[4..6] == op)
}

/// Send an HCI command and wait for its Command Complete / Command Status event.
/// Returns the event parameters after the opcode (status first).
fn command(opcode: u16, params: &[u8], timeout_ms: u64) -> Result<Vec<u8>, String> {
    // One at a time: the chip may have room for a single command, and the keyboard's and the
    // speaker's threads both send some.
    static TURN: Mutex<()> = Mutex::new(());
    let _turn = loop {
        match TURN.try_lock() {
            Some(t) => break t,
            None => sched::sleep_ms(1),
        }
    };
    let mut packet = Vec::with_capacity(3 + params.len());
    packet.extend_from_slice(&opcode.to_le_bytes());
    packet.push(params.len() as u8);
    packet.extend_from_slice(params);
    let len = (packet.len() as u16).to_le_bytes();
    xhci::with_usb(|u| {
        let bt = u.bluetooth.as_mut().ok_or("no Bluetooth link")?;
        bt.answers.retain(|e| !answers(e, opcode)); // one that came too late last time
        let c = &mut u.controllers[bt.controller];
        c.control_transfer(&mut bt.dev, [0x20, 0, 0, 0, 0, 0, len[0], len[1]], Some(&mut packet))
            .map(|_| ())
            .map_err(|e| format!("send failed: {e}"))
    })
    .ok_or("USB not running")?
    .map_err(String::from)?;

    let deadline = time::deadline(timeout_ms);
    loop {
        let found = xhci::with_usb(|u| {
            let q = &mut u.bluetooth.as_mut()?.answers;
            let i = q.iter().position(|e| answers(e, opcode))?;
            q.remove(i)
        })
        .flatten();
        if let Some(e) = found {
            return Ok(if e[0] == 0x0E { e[5..].to_vec() } else { alloc::vec![e[2]] });
        }
        if time::rdtsc() > deadline {
            return Err(format!("no answer to command {opcode:#06x}"));
        }
        sched::sleep_ms(1);
    }
}

fn take_event() -> Option<Vec<u8>> {
    xhci::with_usb(|u| u.bluetooth.as_mut()?.queue.pop_front()).flatten()
}

fn addr_str(a: &[u8]) -> String {
    format!("{:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X}", a[5], a[4], a[3], a[2], a[1], a[0])
}

/// Set up the chip. Returns lines describing what happened.
pub fn start(controller: usize, mut dev: Device) -> Vec<String> {
    let mut out = Vec::new();
    let name = format!("{:04x}:{:04x} \"{}\"", dev.vendor, dev.product, dev.name);
    let qualcomm = QCA_VENDORS.contains(&dev.vendor);
    let events = xhci::with_usb(|u| {
        let c = &mut u.controllers[controller];
        let mut lines = Vec::new();
        if QCA_VENDORS.contains(&dev.vendor) {
            let mut v = [0u8; 20];
            match c.control_transfer(&mut dev, [0xC0, 0x09, 0, 0, 0, 0, 20, 0], Some(&mut v)) {
                Ok(_) => {
                    let w = |i: usize| u32::from_le_bytes([v[i], v[i + 1], v[i + 2], v[i + 3]]);
                    lines.push(format!(
                        "Qualcomm chip: ROM {:#x}, patch {:#x}, RAM {:#x}, chip id {:#x}",
                        w(0), w(4), w(8), v[12]
                    ));
                }
                Err(e) => lines.push(format!("Qualcomm version query failed: {e}")),
            }
            let mut st = [0u8; 1];
            if c.control_transfer(&mut dev, [0xC0, 0x05, 0, 0, 0, 0, 1, 0], Some(&mut st)).is_ok() {
                lines.push(format!(
                    "Qualcomm status {:#04x} (firmware patch {})",
                    st[0],
                    if st[0] & 0x80 != 0 { "already loaded" } else { "not loaded" }
                ));
            }
        }
        (c.open_interrupt_in(&mut dev, 0, 0), lines)
    });
    let Some((Some(events), lines)) = events else {
        out.push(format!("Bluetooth {name}: could not open its event endpoint"));
        *INFO.lock() = out.clone();
        return out;
    };
    out.push(format!("Bluetooth chip found: {name}"));
    out.extend(lines);
    xhci::with_usb(|u| {
        u.bluetooth = Some(Link {
            controller,
            dev,
            events,
            partial: Vec::new(),
            queue: VecDeque::new(),
            answers: VecDeque::new(),
            classic: speaker::Classic::default(),
            acl_in: None,
            acl_out: None,
            acl_partial: Vec::new(),
            l2cap_partial: Vec::new(),
            trace: Vec::new(),
            credits: 1,
            max_credits: 1,
            l2cap: VecDeque::new(),
            out_acl: VecDeque::new(),
            out_hci: VecDeque::new(),
            conn: None,
            acl_mtu: 27,
            kb_handles: Vec::new(),
            ptr_handles: Vec::new(),
            media_handles: Vec::new(),
            pointer_reports: 0,
            last_report: [0; 8],
            reports: 0,
            other_notes: 0,
            last_note: Vec::new(),
            last_log_ms: 0,
        })
    });

    let _ = qualcomm; // firmware patch is loaded on request: `bt fw`
    match command(0x0C03, &[], 3000) {
        Ok(r) if r.first() == Some(&0) => out.push(String::from("HCI reset: ok")),
        Ok(r) => out.push(format!("HCI reset: status {:#x}", r.first().copied().unwrap_or(0xFF))),
        Err(e) => out.push(format!("HCI reset: {e} (the chip may need its firmware patch)")),
    }
    if let Ok(r) = command(0x1001, &[], 1000) {
        if r.len() >= 9 {
            out.push(format!(
                "HCI version {} rev {:#x}, LMP {} subversion {:#x}, manufacturer {}",
                r[1], u16::from_le_bytes([r[2], r[3]]), r[4],
                u16::from_le_bytes([r[7], r[8]]), u16::from_le_bytes([r[5], r[6]])
            ));
        }
    }
    if let Ok(r) = command(0x1009, &[], 1000) {
        if r.len() >= 7 && r[0] == 0 {
            OWN_ADDR.lock().copy_from_slice(&r[1..7]);
            out.push(format!("Bluetooth address {}", addr_str(&r[1..7])));
        }
    }
    // Events we want, including LE meta events (bit 61).
    // (plus bit 47, Encryption Key Refresh Complete).
    let _ = command(0x0C01, &0x2000_9FFF_FFFF_FFFFu64.to_le_bytes(), 1000);
    // LE events: connection, advertising, updates, features, key request, and the
    // keyboard's connection parameter requests (which we must answer).
    let _ = command(0x2001, &0x3Fu64.to_le_bytes(), 1000);
    let _ = command(0x0C45, &[2], 1000); // inquiry results with names (extended)
    out.push(String::from("Bluetooth ready. Put your keyboard in pairing mode, then type: bt pair"));
    *INFO.lock() = out.clone();
    sched::spawn_named("Bluetooth reconnect", reconnect_loop);
    out
}

#[derive(Default, Clone)]
struct Found {
    addr: [u8; 6],
    le: bool,
    addr_type: u8,
    class: u32,
    name: String,
    appearance: u16,
    hid: bool,
    rssi: i8,
}

impl Found {
    fn kind(&self) -> &'static str {
        if self.le {
            match self.appearance {
                0x03C1 => "Keyboard",
                0x03C2 => "Mouse",
                0x03C0 | 0x03C3..=0x03C9 => "Input device",
                0x0040..=0x007F => "Phone",
                0x0080..=0x00BF => "Computer",
                0x00C0..=0x00FF => "Watch",
                0x0840..=0x087F | 0x0940..=0x097F => "Audio",
                _ if self.hid => "Input device",
                _ => "Device",
            }
        } else {
            let major = (self.class >> 8) & 0x1F;
            let minor = (self.class >> 2) & 0x3F;
            match (major, minor >> 4) {
                (5, 1) => "Keyboard",
                (5, 2) => "Mouse",
                (5, 3) => "Keyboard + touchpad",
                (5, _) => "Input device",
                (1, _) => "Computer",
                (2, _) => "Phone",
                (4, _) => "Audio",
                _ => "Device",
            }
        }
    }

    fn nearby(&self) -> Nearby {
        Nearby { addr: self.addr, le: self.le, name: self.name.clone(), kind: self.kind(), rssi: self.rssi as i32 }
    }

    fn describe(&self) -> String {
        let kind = if self.le {
            match self.appearance {
                0x03C1 => "keyboard",
                0x03C2 => "mouse",
                0x03C0 | 0x03C3..=0x03C9 => "HID device",
                _ if self.hid => "HID device",
                _ => "device",
            }
        } else {
            let major = (self.class >> 8) & 0x1F;
            let minor = (self.class >> 2) & 0x3F;
            match (major, minor >> 4) {
                (5, 1) => "keyboard",
                (5, 2) => "mouse/touchpad",
                (5, 3) => "keyboard + touchpad",
                (5, _) => "peripheral",
                (1, _) => "computer",
                (2, _) => "phone",
                (4, _) => "audio",
                _ => "device",
            }
        };
        format!(
            "{} {}  {:<20} {}  rssi {}",
            addr_str(&self.addr),
            if self.le { "LE     " } else { "classic" },
            kind,
            if self.name.is_empty() { "(no name)" } else { &self.name },
            self.rssi
        )
    }
}

/// Read name / appearance / HID service out of EIR or advertising data.
fn parse_ad(data: &[u8], f: &mut Found) {
    let mut i = 0;
    while i < data.len() {
        let len = data[i] as usize;
        if len == 0 || i + 1 + len > data.len() {
            break;
        }
        let (kind, body) = (data[i + 1], &data[i + 2..i + 1 + len]);
        match kind {
            0x08 | 0x09 => f.name = body.iter().filter(|b| b.is_ascii_graphic() || **b == b' ').map(|&b| b as char).collect(),
            0x19 if body.len() >= 2 => f.appearance = u16::from_le_bytes([body[0], body[1]]),
            0x02 | 0x03 => {
                if body.chunks_exact(2).any(|c| u16::from_le_bytes([c[0], c[1]]) == 0x1812) {
                    f.hid = true;
                }
            }
            _ => {}
        }
        i += 1 + len;
    }
}

fn merge(found: &mut Vec<Found>, f: Found) {
    match found.iter_mut().find(|x| x.addr == f.addr) {
        Some(x) => {
            if x.name.is_empty() {
                x.name = f.name;
            }
            if f.appearance != 0 {
                x.appearance = f.appearance;
            }
            x.hid |= f.hid;
            x.rssi = f.rssi;
        }
        None => found.push(f),
    }
}

fn is_keyboard(f: &Found) -> bool {
    // Some speakers and headsets have a HID service too, for their play buttons.
    f.le && f.kind() != "Audio" && (f.appearance == 0x03C1 || f.hid || f.name.to_ascii_lowercase().contains("keyboard"))
}

fn handle_scan_event(e: &[u8], found: &mut Vec<Found>) {
    let p = &e[2..];
    match e[0] {
        // Inquiry Result (standard / with RSSI / extended), assuming one response each.
        0x02 if p.len() >= 14 => {
            let mut f = Found { addr: p[1..7].try_into().unwrap(), ..Default::default() };
            f.class = p[10] as u32 | (p[11] as u32) << 8 | (p[12] as u32) << 16;
            merge(found, f);
        }
        0x22 | 0x2F if p.len() >= 15 => {
            let mut f = Found { addr: p[1..7].try_into().unwrap(), ..Default::default() };
            f.class = p[9] as u32 | (p[10] as u32) << 8 | (p[11] as u32) << 16;
            f.rssi = p[14] as i8;
            if e[0] == 0x2F {
                parse_ad(&p[15..], &mut f);
            }
            merge(found, f);
        }
        // Remote Name Request Complete
        0x07 if p.len() >= 7 && p[0] == 0 => {
            let addr: [u8; 6] = p[1..7].try_into().unwrap();
            let name: String = p[7..].iter().take_while(|&&b| b != 0).filter(|b| b.is_ascii()).map(|&b| b as char).collect();
            if let Some(x) = found.iter_mut().find(|x| x.addr == addr) {
                x.name = name;
            }
        }
        // LE Advertising Report
        0x3E if p.len() >= 12 && p[0] == 0x02 => {
            let len = p[10] as usize;
            if p.len() >= 11 + len + 1 {
                let mut f = Found { addr: p[4..10].try_into().unwrap(), le: true, addr_type: p[3], ..Default::default() };
                parse_ad(&p[11..11 + len], &mut f);
                f.rssi = p[11 + len] as i8;
                merge(found, f);
            }
        }
        _ => {}
    }
}

fn collect(ms: u64, found: &mut Vec<Found>, until: Option<u8>) {
    let deadline = time::deadline(ms);
    while time::rdtsc() < deadline && !STOP_SCAN.load(Ordering::SeqCst) {
        match take_event() {
            Some(e) => {
                if Some(e[0]) == until {
                    return;
                }
                handle_scan_event(&e, found);
            }
            None => sched::sleep_ms(5),
        }
    }
}

/// `bt`: show what we know about the chip.
pub fn info() {
    let info = INFO.lock();
    if info.is_empty() {
        println!("Bluetooth is not running. Type usb to see what USB setup found.");
    }
    for line in info.iter() {
        println!("{line}");
    }
    let state = xhci::with_usb(|u| {
        u.bluetooth.as_ref().filter(|b| b.conn.is_some()).map(|b| {
            let last: Vec<String> = b.last_note.iter().map(|x| format!("{x:02x}")).collect();
            (b.reports, b.other_notes, last.join(" "), b.pointer_reports, b.ptr_handles.len())
        })
    })
    .flatten();
    if let Some((keys, other, last, ptr, nptr)) = state {
        println!("Keyboard connected: {keys} key reports, {ptr} touchpad reports ({nptr} touchpad inputs), {other} other notifications, last: {last}");
    }
    let kind = POINTER_KIND.lock();
    if !kind.is_empty() {
        println!("{kind}");
    }
}

/// How long a scan takes at most: classic inquiry, names, then Low Energy.
const SCAN_S: u64 = 17;

/// Switch the LE scan on, asking devices for their names. With a keyboard connected it
/// listens half of the time, so the keyboard's link keeps its turns on the radio.
fn le_scan_on() -> Result<(), String> {
    let interval = if connected() { 0x60 } else { 0x30 };
    command(0x200B, &[1, interval, 0, 0x30, 0, 0, 0], 1000)?;
    let r = command(0x200C, &[1, 1], 1000)?;
    if r.first() == Some(&0) { Ok(()) } else { Err(format!("refused by the chip: status {:#04x}", r.first().copied().unwrap_or(0xFF))) }
}

/// `bt scan`: look for nearby devices for about 15 seconds, in the background. A
/// connected keyboard stays connected.
pub fn scan() {
    if INFO.lock().is_empty() {
        println!("Bluetooth is not running. Type usb to see what USB setup found.");
        return;
    }
    {
        let mut s = SCANNING.lock();
        if *s {
            println!("already scanning");
            return;
        }
        *s = true;
    }
    // One at a time: both read the same queue of events, so side by side they took each
    // other's answers and both failed.
    if *PAIRING.lock() {
        *SCANNING.lock() = false;
        println!("pairing is under way; scan again when it's done");
        return;
    }
    println!("Scanning for about 15 seconds. Put the device in pairing mode...");
    SCAN_STARTED.store(time::uptime_ms(), Ordering::Relaxed);
    NEARBY.lock().clear();
    sched::spawn(|| {
        wait_reconnect_idle();
        wait_refresh_idle();
        let show = |found: &Vec<Found>| *NEARBY.lock() = found.iter().map(|f| f.nearby()).collect();
        let mut found: Vec<Found> = Vec::new();
        while take_event().is_some() {}
        // Classic inquiry: general access code, 6 x 1.28 s.
        match command(0x0401, &[0x33, 0x8B, 0x9E, 6, 0], 2000) {
            Ok(r) if r.first() == Some(&0) => {
                collect(9000, &mut found, Some(0x01));
                if STOP_SCAN.load(Ordering::SeqCst) {
                    let _ = command(0x0402, &[], 1000); // inquiry cancel
                }
                show(&found);
            }
            Ok(r) => println!("classic scan refused: status {:#x}", r.first().copied().unwrap_or(0xFF)),
            Err(e) => println!("classic scan failed: {e}"),
        }
        // Names for classic devices that didn't include one.
        // Each question ends as soon as it is answered; all together get 4 seconds, so a
        // room full of silent devices can't keep the scan going.
        let nameless: Vec<[u8; 6]> = found.iter().filter(|f| !f.le && f.name.is_empty()).map(|f| f.addr).take(5).collect();
        let names_end = time::uptime_ms() + 4000;
        for addr in nameless {
            let left = names_end.saturating_sub(time::uptime_ms());
            if left < 200 || STOP_SCAN.load(Ordering::SeqCst) {
                break;
            }
            let mut p = addr.to_vec();
            p.extend_from_slice(&[1, 0, 0, 0]);
            if !matches!(command(0x0419, &p, 1000), Ok(r) if r.first() == Some(&0)) {
                continue;
            }
            let answer = |e: &[u8]| e[0] == 0x07 && e.len() >= 9 && e[3..9] == addr;
            let mut ev = wait_hci_event(left.min(2000), answer);
            if ev.is_none() {
                // Give up on this one, or the chip refuses the next question.
                let _ = command(0x041A, &addr, 1000);
                ev = wait_hci_event(300, answer);
            }
            if let Some(e) = ev {
                handle_scan_event(&e, &mut found);
                show(&found);
            }
        }
        // Bluetooth Low Energy: active scan for 5 seconds.
        if !STOP_SCAN.load(Ordering::SeqCst) {
            match le_scan_on() {
                Ok(()) => collect(5000, &mut found, None),
                Err(e) => println!("LE scan failed: {e}"),
            }
            // Off in any case: left on, it floods the chip's events and slows the keyboard.
            let _ = command(0x200C, &[0, 0], 1000);
        }
        println!("Found {} Bluetooth devices:", found.len());
        found.sort_by_key(|f| -(f.rssi as i32));
        *NEARBY.lock() = found.iter().map(|f| f.nearby()).collect();
        for f in &found {
            println!("  {}", f.describe());
        }
        if found.is_empty() {
            println!("  none. Is the keyboard in pairing mode and close by?");
        }
        *SCANNING.lock() = false;
    });
}

// ---------------------------------------------------------------------------
// Part 2: connect to a Bluetooth Low Energy keyboard, pair, and read its keys.
// ---------------------------------------------------------------------------

static PAIRING: Mutex<bool> = Mutex::new(false);

fn wait_hci_event(ms: u64, want: impl Fn(&[u8]) -> bool) -> Option<Vec<u8>> {
    let deadline = time::deadline(ms);
    loop {
        let found = xhci::with_usb(|u| {
            let q = &mut u.bluetooth.as_mut()?.queue;
            let i = q.iter().position(|e| want(e))?;
            q.remove(i)
        })
        .flatten();
        if found.is_some() || time::rdtsc() > deadline {
            return found;
        }
        sched::sleep_ms(2);
    }
}

fn send_l2cap(cid: u16, payload: &[u8]) -> Result<(), String> {
    // Wait until the chip has room (it tells us with Number Of Completed Packets).
    let deadline = time::deadline(3000);
    while xhci::with_usb(|u| u.bluetooth.as_ref().map(|b| b.credits)).flatten().unwrap_or(1) == 0 {
        if time::rdtsc() > deadline {
            xhci::with_usb(|u| u.bluetooth.as_mut().map(|b| b.log(String::from("nocredit"))));
            break;
        }
        sched::sleep_ms(2);
    }
    xhci::with_usb(|u| {
        let bt = u.bluetooth.as_mut().ok_or("no Bluetooth link")?;
        bt.credits = bt.credits.saturating_sub(1);
        let handle = bt.conn.ok_or("not connected")?;
        let pkt = acl_packet(handle, cid, payload, bt.acl_mtu);
        bt.log(format!(">{cid}:{:02x}", payload.first().copied().unwrap_or(0)));
        let out = bt.acl_out.as_mut().ok_or("no data endpoint")?;
        u.controllers[bt.controller].bulk_send(out, &pkt).map_err(|e| e.leak() as &str)
    })
    .ok_or("USB not running")?
    .map_err(String::from)
}

/// Wait for an L2CAP packet on `cid` whose first byte is one of `opcodes`.
fn wait_l2cap(cid: u16, opcodes: &[u8], ms: u64) -> Option<Vec<u8>> {
    let deadline = time::deadline(ms);
    loop {
        let found = xhci::with_usb(|u| {
            let bt = u.bluetooth.as_mut()?;
            let i = bt.l2cap.iter().position(|(c, p)| *c == cid && p.first().is_some_and(|o| opcodes.contains(o)))?;
            bt.l2cap.remove(i).map(|x| x.1)
        })
        .flatten();
        if found.is_some() || time::rdtsc() > deadline {
            return found;
        }
        if xhci::with_usb(|u| u.bluetooth.as_ref().map(|b| b.conn.is_none())).flatten().unwrap_or(true) {
            return None; // disconnected
        }
        sched::sleep_ms(2);
    }
}

/// AES-128 done by the Bluetooth chip itself (HCI LE Encrypt). Little-endian in and out.
fn aes(key: &[u8; 16], data: &[u8; 16]) -> Result<[u8; 16], String> {
    let mut p = key.to_vec();
    p.extend_from_slice(data);
    let r = command(0x2017, &p, 1000)?;
    if r.len() < 17 || r[0] != 0 {
        return Err(String::from("LE Encrypt failed"));
    }
    Ok(r[1..17].try_into().unwrap())
}

fn random16() -> Result<[u8; 16], String> {
    let mut out = [0u8; 16];
    for half in 0..2 {
        let r = command(0x2018, &[], 1000)?;
        if r.len() < 9 {
            return Err(String::from("LE Rand failed"));
        }
        out[half * 8..half * 8 + 8].copy_from_slice(&r[1..9]);
    }
    Ok(out)
}

fn xor(a: &[u8; 16], b: &[u8; 16]) -> [u8; 16] {
    core::array::from_fn(|i| a[i] ^ b[i])
}

/// Legacy pairing confirm value: c1 = e(k, e(k, r ^ p1) ^ p2).
#[allow(clippy::too_many_arguments)]
fn c1(k: &[u8; 16], r: &[u8; 16], preq: &[u8; 7], pres: &[u8; 7], iat: u8, ia: &[u8; 6], rat: u8, ra: &[u8; 6]) -> Result<[u8; 16], String> {
    let mut p1 = [0u8; 16];
    p1[0] = iat;
    p1[1] = rat;
    p1[2..9].copy_from_slice(preq);
    p1[9..16].copy_from_slice(pres);
    let mut p2 = [0u8; 16];
    p2[0..6].copy_from_slice(ra);
    p2[6..12].copy_from_slice(ia);
    let x = aes(k, &xor(r, &p1))?;
    aes(k, &xor(&x, &p2))
}

/// Read a whole attribute value (Read, then Read Blob while the value is longer).
fn read_long(handle: u16) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    loop {
        let req = if out.is_empty() {
            let mut r = alloc::vec![0x0A];
            r.extend_from_slice(&handle.to_le_bytes());
            r
        } else {
            let mut r = alloc::vec![0x0C];
            r.extend_from_slice(&handle.to_le_bytes());
            r.extend_from_slice(&(out.len() as u16).to_le_bytes());
            r
        };
        send_l2cap(4, &req)?;
        let rsp = wait_l2cap(4, &[0x0B, 0x0D, 0x01], 5000).ok_or("no answer to a read")?;
        if rsp[0] == 0x01 {
            // "Attribute not long" after the first part just means we have it all.
            return if out.is_empty() { Err(format!("read error {:#04x}", rsp.get(4).copied().unwrap_or(0))) } else { Ok(out) };
        }
        out.extend_from_slice(&rsp[1..]);
        if rsp.len() - 1 < 22 || out.len() >= 1024 {
            return Ok(out);
        }
    }
}

/// A scan under way makes room for a pairing (it won't start another while PAIRING is set).
fn stop_scan() {
    STOP_SCAN.store(true, Ordering::SeqCst);
    let deadline = time::deadline(10_000);
    while *SCANNING.lock() && time::rdtsc() < deadline {
        sched::sleep_ms(20);
    }
    STOP_SCAN.store(false, Ordering::SeqCst);
    wait_refresh_idle();
}

/// `bt pair`: find the keyboard, connect, pair and start reading keys.
pub fn pair() {
    if INFO.lock().is_empty() {
        println!("Bluetooth is not running. Type usb to see what USB setup found.");
        return;
    }
    {
        let mut p = PAIRING.lock();
        if *p {
            println!("already pairing");
            return;
        }
        *p = true;
    }
    println!("Pairing: put the keyboard in pairing mode now...");
    sched::spawn(|| {
        wait_reconnect_idle();
        stop_scan();
        let before = CONN_INFO.lock().since_ms;
        match pair_steps() {
            Ok(msg) => crate::cprint!(crate::framebuffer::colors::OK, "{msg}\n"),
            Err(e) => {
                crate::cprint!(crate::framebuffer::colors::WARN, "Pairing failed: {e}\n");
                // Show what the keyboard did send, to help find the cause.
                let seen = xhci::with_usb(|u| {
                    u.bluetooth.as_ref().map(|b| {
                        b.l2cap.iter().map(|(c, p)| format!("{c}:{:02x}", p.first().copied().unwrap_or(0))).collect::<Vec<_>>().join(" ")
                    })
                })
                .flatten()
                .unwrap_or_default();
                if !seen.is_empty() {
                    step(&format!("unhandled packets from the keyboard: {seen}"));
                }
                let trace = xhci::with_usb(|u| u.bluetooth.as_ref().map(|b| (b.trace.join(" "), b.acl_partial.len(), b.l2cap_partial.len())))
                    .flatten();
                if let Some((t, a, l)) = trace {
                    step(&format!("trace: {t} (leftover {a}/{l})"));
                }
                // End the half-made link, but not one from before that is still in use.
                let ours = CONN_INFO.lock().since_ms != before;
                if let Some(h) = xhci::with_usb(|u| u.bluetooth.as_ref().and_then(|b| b.conn)).flatten().filter(|_| ours) {
                    let mut p = h.to_le_bytes().to_vec();
                    p.push(0x13); // remote user terminated
                    let _ = command(0x0406, &p, 1000);
                }
            }
        }
        *PAIRING.lock() = false;
    });
}

fn step(text: &str) {
    crate::cprint!(crate::framebuffer::colors::DIM, "  {text}\n");
}

/// Open the data endpoints and learn the chip's LE buffer size and count.
fn setup_buffers() -> Result<(), String> {
    if !open_data() {
        return Err(String::from("could not open the Bluetooth data endpoints"));
    }
    // LE buffer size and count (if zero, LE shares the classic buffers).
    let (mut mtu, mut count) = (0usize, 0usize);
    if let Ok(r) = command(0x2002, &[], 1000) {
        if r.len() >= 4 && r[0] == 0 {
            mtu = u16::from_le_bytes([r[1], r[2]]) as usize;
            count = r[3] as usize;
        }
    }
    if mtu == 0 || count == 0 {
        if let Ok(r) = command(0x1005, &[], 1000) {
            if r.len() >= 6 && r[0] == 0 {
                mtu = u16::from_le_bytes([r[1], r[2]]) as usize;
                count = u16::from_le_bytes([r[4], r[5]]) as usize;
            }
        }
    }
    let (mtu, count) = (if mtu == 0 { 27 } else { mtu }, count.clamp(1, 64));
    xhci::with_usb(|u| {
        u.bluetooth.as_mut().map(|b| {
            b.acl_mtu = mtu;
            b.credits = count.saturating_sub(b.classic.borrowed());
            b.max_credits = count;
        })
    });
    Ok(())
}

/// LE Create Connection to one address; returns the connection handle.
fn connect(addr_type: u8, addr: &[u8; 6]) -> Result<u16, String> {
    let mut p = Vec::new();
    p.extend_from_slice(&[0x60, 0, 0x30, 0, 0]); // scan interval/window, no filter list
    p.push(addr_type);
    p.extend_from_slice(addr);
    p.push(0); // our public address
    p.extend_from_slice(&[0x18, 0, 0x28, 0, 0, 0, 0xF4, 0x01, 0, 0, 0, 0]); // 30-50 ms, 5 s timeout
    let r = command(0x200D, &p, 1000)?;
    if r.first() != Some(&0) {
        return Err(format!("connect refused by the chip: status {:#x}", r.first().copied().unwrap_or(0xFF)));
    }
    let Some(ev) = wait_hci_event(10_000, |e| e[0] == 0x3E && e.len() >= 7 && e[2] == 0x01) else {
        let _ = command(0x200E, &[], 1000); // cancel
        let _ = wait_hci_event(1000, |e| e[0] == 0x3E && e.len() >= 7 && e[2] == 0x01);
        return Err(String::from("the keyboard did not accept the connection"));
    };
    link_up(&ev)
}

/// An LE Connection Complete event came: note the new link.
fn link_up(ev: &[u8]) -> Result<u16, String> {
    if ev[3] != 0 {
        return Err(format!("connection failed: status {:#x}", ev[3]));
    }
    let handle = u16::from_le_bytes([ev[4], ev[5]]) & 0x0FFF;
    if ev.len() >= 20 {
        *CONN_INFO.lock() = ConnInfo {
            since_ms: time::uptime_ms(),
            interval: u16::from_le_bytes([ev[14], ev[15]]),
            latency: u16::from_le_bytes([ev[16], ev[17]]),
            timeout: u16::from_le_bytes([ev[18], ev[19]]),
        };
    } else {
        CONN_INFO.lock().since_ms = time::uptime_ms();
    }
    DETAILS.lock().rssi = None;
    xhci::with_usb(|u| {
        if let Some(b) = u.bluetooth.as_mut() {
            b.conn = Some(handle);
            b.l2cap.clear();
            b.acl_partial.clear();
            b.l2cap_partial.clear();
            b.trace.clear();
            b.last_log_ms = time::uptime_ms();
            b.last_report = [0; 8];
            xhci::keyboard_connected();
            b.reports = 0;
            b.other_notes = 0;
            b.last_note.clear();
            b.credits = b.max_credits;
        }
    });
    Ok(handle)
}

/// The chip refused the accept list or resolving list: reconnect by listening instead.
static NO_ACCEPT_LIST: AtomicBool = AtomicBool::new(false);

/// Put the keyboard on the chip's accept list (and its key on the resolving list, when
/// it uses changing private addresses), so the chip itself connects back to it.
fn arm_accept_list(b: &Bond) -> Result<(), String> {
    let ok = |r: Vec<u8>, what: &str| if r.first() == Some(&0) { Ok(()) } else { Err(format!("{what} refused: status {:#04x}", r.first().copied().unwrap_or(0xFF))) };
    ok(command(0x2010, &[], 1000)?, "clear accept list")?;
    let add = |kind: u8, addr: &[u8; 6]| -> Result<(), String> {
        let mut p = alloc::vec![kind];
        p.extend_from_slice(addr);
        ok(command(0x2011, &p, 1000)?, "accept list")
    };
    add(b.addr_type, &b.addr)?;
    if b.id_addr != [0; 6] && (b.id_addr, b.id_type) != (b.addr, b.addr_type) {
        add(b.id_type, &b.id_addr)?;
    }
    if b.has_irk {
        let (kind, addr) = if b.id_addr != [0; 6] { (b.id_type, b.id_addr) } else { (b.addr_type, b.addr) };
        let _ = command(0x202D, &[0], 1000); // the list can't change while resolution is on
        ok(command(0x2029, &[], 1000)?, "clear resolving list")?;
        let mut p = alloc::vec![kind];
        p.extend_from_slice(&addr);
        p.extend_from_slice(&b.irk);
        p.extend_from_slice(&[0; 16]); // we use our public address
        ok(command(0x2027, &p, 1000)?, "resolving list")?;
        ok(command(0x202D, &[1], 1000)?, "address resolution")?;
    }
    Ok(())
}

/// Ask the chip to connect to whatever on its accept list advertises, for up to `ms`.
/// It answers the keyboard's very first advertising packet after a key press, while it
/// still listens; connecting from here after seeing a report came too late, often (the
/// keyboard had moved on: links that never came up, 0x3e, or encryption that never started).
fn connect_accept_list(ms: u64) -> Result<Option<u16>, String> {
    let mut p = Vec::new();
    p.extend_from_slice(&[0x60, 0, 0x30, 0, 1]); // scan 30 ms of every 60 ms, accept list
    p.push(0);
    p.extend_from_slice(&[0; 6]);
    p.push(0); // our public address
    p.extend_from_slice(&[0x18, 0, 0x28, 0, 0, 0, 0xF4, 0x01, 0, 0, 0, 0]); // 30-50 ms, 5 s timeout
    let r = command(0x200D, &p, 1000)?;
    if r.first() != Some(&0) {
        return Err(format!("accept-list connect refused by the chip: status {:#04x}", r.first().copied().unwrap_or(0xFF)));
    }
    let complete = |e: &[u8]| e[0] == 0x3E && e.len() >= 7 && e[2] == 0x01;
    let deadline = time::deadline(ms);
    let mut ev = None;
    while ev.is_none() && time::rdtsc() < deadline && !busy() {
        ev = wait_hci_event(50, complete);
    }
    if ev.is_none() {
        let _ = command(0x200E, &[], 1000); // cancel; it may have connected just then
        ev = wait_hci_event(1000, complete);
    }
    match ev {
        Some(ev) if ev[3] == 0 => link_up(&ev).map(Some),
        Some(ev) if ev[3] == 0x02 => Ok(None), // cancelled
        Some(ev) => Err(format!("connection failed: status {:#04x}", ev[3])),
        None => Ok(None),
    }
}

/// Disconnect the current link, if any, and wait until it's gone.
fn drop_link() {
    let Some(h) = xhci::with_usb(|u| u.bluetooth.as_ref().and_then(|b| b.conn)).flatten() else { return };
    let mut p = h.to_le_bytes().to_vec();
    p.push(0x13); // remote user terminated
    let _ = command(0x0406, &p, 1000);
    let deadline = time::deadline(3000);
    while xhci::with_usb(|u| u.bluetooth.as_ref().map(|b| b.conn.is_some())).flatten().unwrap_or(false) && time::rdtsc() < deadline {
        sched::sleep_ms(10);
    }
    xhci::with_usb(|u| u.bluetooth.as_mut().map(|b| b.conn = None));
}

/// Start encryption on `handle` and wait for the result.
fn encrypt(handle: u16, rand: &[u8; 8], ediv: u16, key: &[u8; 16], wait_ms: u64) -> Result<(), String> {
    let mut p = handle.to_le_bytes().to_vec();
    p.extend_from_slice(rand);
    p.extend_from_slice(&ediv.to_le_bytes());
    p.extend_from_slice(key);
    let r = command(0x2019, &p, 1000)?;
    if r.first() != Some(&0) {
        return Err(format!("the chip refused to start encryption: status {:#04x}", r.first().copied().unwrap_or(0xFF)));
    }
    let Some(ev) = wait_hci_event(wait_ms, |e| (e[0] == 0x08 && e.len() >= 6) || (e[0] == 0x30 && e.len() >= 5) || e[0] == 0x05) else {
        let seen = xhci::with_usb(|u| {
            u.bluetooth.as_ref().map(|b| {
                b.queue.iter().map(|e| match e[0] {
                    0x3E if e.len() > 2 => format!("3E/{:02x}", e[2]),
                    0x0E if e.len() > 4 => format!("0E/{:02x}{:02x}", e[4], e[3]),
                    c => format!("{c:02x}"),
                }).collect::<Vec<_>>().join(" ")
            })
        })
        .flatten()
        .unwrap_or_default();
        return Err(format!("encryption did not start (events waiting: {})", if seen.is_empty() { "none" } else { &seen }));
    };
    match ev[0] {
        0x05 => Err(format!("the keyboard dropped the link while starting encryption (reason {:#04x})", ev.get(5).copied().unwrap_or(0))),
        0x08 if ev[2] != 0 || ev[5] == 0 => Err(format!("encryption failed: status {:#04x}", ev[2])),
        0x30 if ev[2] != 0 => Err(format!("encryption failed: status {:#04x}", ev[2])),
        _ => Ok(()),
    }
}

fn pair_steps() -> Result<String, String> {
    // 0. Data endpoints and buffer size (it also refills the count of free buffers, so
    // not while a link is using them; that link did this when it came up).
    if !connected() {
        setup_buffers()?;
    }

    // 1. Find the keyboard with a short LE scan. A keyboard that's connected stays so: it
    // isn't heard here, so what turns up is another one, or itself in pairing mode.
    while take_event().is_some() {}
    if let Err(e) = le_scan_on() {
        let _ = command(0x200C, &[0, 0], 1000);
        return Err(e);
    }
    let mut found: Vec<Found> = Vec::new();
    let deadline = time::deadline(8000);
    while time::rdtsc() < deadline && !found.iter().any(is_keyboard) {
        match take_event() {
            Some(e) => handle_scan_event(&e, &mut found),
            None => sched::sleep_ms(5),
        }
    }
    let _ = command(0x200C, &[0, 0], 1000);
    let kb = found.iter().filter(|f| is_keyboard(f)).max_by_key(|f| f.rssi).cloned()
        .ok_or("no Bluetooth LE keyboard found. Is it in pairing mode?")?;
    step(&format!("found {} ({})", if kb.name.is_empty() { "keyboard" } else { &kb.name }, addr_str(&kb.addr)));

    // 2. Connect; only now let go of the keyboard we have (there is room for one link).
    drop_link();
    setup_buffers()?;
    let handle = connect(kb.addr_type, &kb.addr)?;
    step("connected");

    // 3. Pair (LE legacy pairing). We say we have a display, so a keyboard can ask the
    // person to type a 6-digit code on it (Passkey Entry); otherwise it's "Just Works".
    // io DisplayOnly, bonding without MITM: Just Works unless the keyboard asks for MITM.
    // Bonding; we want the keyboard's long-term key and identity key (0x03).
    let preq: [u8; 7] = [0x01, 0x00, 0x00, 0x01, 16, 0x00, 0x03];
    send_l2cap(6, &preq)?;
    let pres_pdu = loop {
        let p = wait_l2cap(6, &[0x02, 0x05, 0x0B], 10_000).ok_or("the keyboard did not answer the pairing request")?;
        match p[0] {
            0x02 if p.len() >= 7 => break p,
            0x05 => return Err(format!("the keyboard refused pairing (reason {:#04x})", p.get(1).copied().unwrap_or(0))),
            _ => {} // security request: we are already pairing
        }
    };
    let pres: [u8; 7] = pres_pdu[..7].try_into().unwrap();
    let key_size = (pres[4].min(16)).max(7) as usize;
    let mut tk = [0u8; 16];
    let mitm = (preq[3] | pres[3]) & 0x04 != 0;
    let passkey_entry = mitm && matches!(pres[1], 0x02 | 0x04); // keyboard can type, we display
    if passkey_entry {
        let r = random16()?;
        let passkey = u32::from_le_bytes([r[0], r[1], r[2], r[3]]) % 1_000_000;
        tk[0..4].copy_from_slice(&passkey.to_le_bytes());
        crate::cprint!(crate::framebuffer::colors::OK, "  Type {:06} on the Bluetooth keyboard, then press Enter.\n", passkey);
    }
    if !passkey_entry {
        step(&format!("pairing without a code (keyboard io {:#04x}, auth {:#04x})", pres[1], pres[3]));
    }
    let mrand = random16()?;
    let ia = *OWN_ADDR.lock();
    let mconfirm = c1(&tk, &mrand, &preq, &pres, 0, &ia, kb.addr_type, &kb.addr)?;
    let mut pdu = alloc::vec![0x03];
    pdu.extend_from_slice(&mconfirm);
    send_l2cap(6, &pdu)?;
    let wait = if passkey_entry { 60_000 } else { 30_000 };
    let sconfirm = wait_l2cap(6, &[0x03, 0x05], wait).ok_or(if passkey_entry {
        "the code wasn't entered on the keyboard in time"
    } else {
        "no pairing confirm from the keyboard"
    })?;
    if sconfirm[0] == 0x05 || sconfirm.len() < 17 {
        return Err(format!("pairing failed at confirm (reason {:#04x})", sconfirm.get(1).copied().unwrap_or(0)));
    }
    let mut pdu = alloc::vec![0x04];
    pdu.extend_from_slice(&mrand);
    send_l2cap(6, &pdu)?;
    let srand_pdu = wait_l2cap(6, &[0x04, 0x05], 10_000).ok_or("no pairing random from the keyboard")?;
    if srand_pdu[0] == 0x05 || srand_pdu.len() < 17 {
        return Err(format!("pairing failed at random (reason {:#04x})", srand_pdu.get(1).copied().unwrap_or(0)));
    }
    let srand: [u8; 16] = srand_pdu[1..17].try_into().unwrap();
    let check = c1(&tk, &srand, &preq, &pres, 0, &ia, kb.addr_type, &kb.addr)?;
    if check[..] != sconfirm[1..17] {
        let _ = send_l2cap(6, &[0x05, 0x04]); // confirm value failed
        return Err(String::from(if passkey_entry { "the code typed on the keyboard didn't match" } else { "the keyboard's confirm value didn't match" }));
    }
    let mut r = [0u8; 16];
    r[0..8].copy_from_slice(&mrand[0..8]);
    r[8..16].copy_from_slice(&srand[0..8]);
    let mut stk = aes(&tk, &r)?;
    for b in stk.iter_mut().skip(key_size) {
        *b = 0;
    }

    // 4. Encrypt the link (random number and EDIV are zero for the STK).
    step("starting encryption (can take up to 40 s if the keyboard doesn't answer)");
    encrypt(handle, &[0; 8], 0, &stk, 42_000)?;
    step("paired and encrypted");
    // The keyboard now sends its keys (as agreed in the pairing response): the
    // long-term key with its EDIV/Rand, and its identity key and address.
    let mut bond = Bond { addr: kb.addr, addr_type: kb.addr_type, key_size: key_size as u8, name: kb.name.clone(), ..Default::default() };
    let dist = pres[6] & preq[6];
    let mut got_ltk = false;
    for (bit, op) in [(1u8, 0x06u8), (1, 0x07), (2, 0x08), (2, 0x09)] {
        if dist & bit == 0 {
            continue;
        }
        let Some(k) = wait_l2cap(6, &[op], 3000) else { continue };
        match op {
            0x06 if k.len() >= 17 => bond.ltk.copy_from_slice(&k[1..17]),
            0x07 if k.len() >= 11 => {
                bond.ediv = u16::from_le_bytes([k[1], k[2]]);
                bond.rand.copy_from_slice(&k[3..11]);
                got_ltk = true;
            }
            0x08 if k.len() >= 17 => {
                bond.irk.copy_from_slice(&k[1..17]);
                bond.has_irk = true;
            }
            0x09 if k.len() >= 8 => {
                bond.id_type = k[1];
                bond.id_addr.copy_from_slice(&k[2..8]);
            }
            _ => {}
        }
    }

    // 5. GATT: find the HID service.
    let mut hid_ranges = Vec::new();
    let mut start = 1u16;
    while start != 0 {
        let mut req = alloc::vec![0x10];
        req.extend_from_slice(&start.to_le_bytes());
        req.extend_from_slice(&0xFFFFu16.to_le_bytes());
        req.extend_from_slice(&0x2800u16.to_le_bytes());
        send_l2cap(4, &req)?;
        let rsp = wait_l2cap(4, &[0x11, 0x01], 5000).ok_or("no answer while listing services")?;
        if rsp[0] == 0x01 || rsp.len() < 2 {
            break;
        }
        let item = rsp[1] as usize;
        if item < 6 {
            break;
        }
        let mut last_end = 0xFFFF;
        for e in rsp[2..].chunks_exact(item) {
            let (s, end) = (u16::from_le_bytes([e[0], e[1]]), u16::from_le_bytes([e[2], e[3]]));
            if item == 6 && u16::from_le_bytes([e[4], e[5]]) == 0x1812 {
                hid_ranges.push((s, end));
            }
            last_end = end;
        }
        start = last_end.wrapping_add(1);
    }
    if hid_ranges.is_empty() {
        return Err(String::from("the keyboard has no HID service"));
    }

    // 6. List the HID service's characteristics (Read By Type 0x2803), then each one's
    //    descriptors (notification switch 0x2902, report reference 0x2908).
    #[derive(Clone, Copy)]
    struct Char {
        uuid: u16,
        decl: u16,
        value: u16,
        cccd: Option<u16>,
        rref: Option<u16>,
    }
    let mut chars: Vec<Char> = Vec::new();
    let mut errors: Vec<String> = Vec::new();
    let mut ends: Vec<u16> = Vec::new(); // service end for each char
    for &(s0, e0) in &hid_ranges {
        let mut s = s0;
        while s <= e0 && s != 0 {
            let mut req = alloc::vec![0x08];
            req.extend_from_slice(&s.to_le_bytes());
            req.extend_from_slice(&e0.to_le_bytes());
            req.extend_from_slice(&0x2803u16.to_le_bytes());
            send_l2cap(4, &req)?;
            let rsp = wait_l2cap(4, &[0x09, 0x01], 5000).ok_or("no answer while listing characteristics")?;
            if rsp[0] == 0x01 {
                if rsp.get(4) != Some(&0x0A) {
                    errors.push(format!("08@{s}:{:02x}", rsp.get(4).copied().unwrap_or(0)));
                }
                break;
            }
            let item = rsp.get(1).copied().unwrap_or(0) as usize;
            if item < 7 {
                errors.push(format!("08 item {item}"));
                break;
            }
            let mut last = None;
            for e in rsp[2..].chunks_exact(item) {
                let decl = u16::from_le_bytes([e[0], e[1]]);
                let value = u16::from_le_bytes([e[3], e[4]]);
                let uuid = if item == 7 { u16::from_le_bytes([e[5], e[6]]) } else { 0xFFFF };
                chars.push(Char { uuid, decl, value, cccd: None, rref: None });
                ends.push(e0);
                last = Some(decl);
            }
            let Some(last) = last else { break };
            s = last.wrapping_add(1);
        }
    }
    // Descriptors sit between a characteristic's value and the next declaration.
    for k in 0..chars.len() {
        let first = chars[k].value.wrapping_add(1);
        let last = if k + 1 < chars.len() && chars[k + 1].decl > chars[k].decl { chars[k + 1].decl - 1 } else { ends[k] };
        let mut s = first;
        while s != 0 && s <= last {
            let mut req = alloc::vec![0x04];
            req.extend_from_slice(&s.to_le_bytes());
            req.extend_from_slice(&last.to_le_bytes());
            send_l2cap(4, &req)?;
            let rsp = wait_l2cap(4, &[0x05, 0x01], 5000).ok_or("no answer while listing descriptors")?;
            if rsp[0] == 0x01 || rsp.len() < 2 {
                if rsp[0] == 0x01 && rsp.get(4) != Some(&0x0A) {
                    errors.push(format!("04@{s}:{:02x}", rsp.get(4).copied().unwrap_or(0)));
                }
                break;
            }
            let item = if rsp[1] == 1 { 4 } else { 18 };
            let mut lasth = None;
            for e in rsp[2..].chunks_exact(item) {
                let h = u16::from_le_bytes([e[0], e[1]]);
                let uuid = if item == 4 { u16::from_le_bytes([e[2], e[3]]) } else { 0xFFFF };
                match uuid {
                    0x2902 => {
                        chars[k].cccd.get_or_insert(h);
                    }
                    0x2908 => {
                        chars[k].rref.get_or_insert(h);
                    }
                    _ => {}
                }
                lasth = Some(h);
            }
            let Some(h) = lasth else { break };
            s = h.wrapping_add(1);
        }
    }
    let list: Vec<String> = chars
        .iter()
        .map(|c| format!("{:02X}@{}{}{}", c.uuid & 0xFF, c.value, if c.cccd.is_some() { "n" } else { "" }, if c.rref.is_some() { "r" } else { "" }))
        .collect();
    step(&format!(
        "GATT: HID {}, chars [{}]{}",
        hid_ranges.iter().map(|(a, b)| format!("{a}-{b}")).collect::<Vec<_>>().join(","),
        list.join(" "),
        if errors.is_empty() { String::new() } else { format!(", errors {}", errors.join(" ")) }
    ));
    let boot_kb = chars.iter().find(|c| c.uuid == 0x2A22 && c.cccd.is_some()).copied();
    let protocol = chars.iter().find(|c| c.uuid == 0x2A4E).copied();
    let report_map = chars.iter().find(|c| c.uuid == 0x2A4B).copied();

    // 7. Read the report map (the HID descriptor) and each report's id and type.
    let map = match report_map {
        Some(c) => read_long(c.value).unwrap_or_else(|e| {
            step(&format!("report map: {e}"));
            Vec::new()
        }),
        None => Vec::new(),
    };
    let desc = crate::hid::parse(&map);
    let mut inputs: Vec<(Char, u8)> = Vec::new(); // (input report, report id)
    for c in chars.iter().filter(|c| c.uuid == 0x2A4D && c.cccd.is_some()) {
        let (id, kind) = match c.rref.and_then(|h| read_long(h).ok()) {
            Some(r) if r.len() >= 2 => (r[0], r[1]),
            _ => (0, 1),
        };
        if kind == 1 {
            inputs.push((*c, id));
        }
    }
    let mut subscribe: Vec<(Char, KbLayout)> = Vec::new();
    for &(c, id) in &inputs {
        let l = KbLayout::from_map(&desc, id);
        if l.is_keyboard() {
            subscribe.push((c, l));
        }
    }
    let mut mode = "report";
    if subscribe.is_empty() {
        // We couldn't tell which report is the keyboard: use boot protocol if offered,
        // else take every input report and treat 8-byte ones as boot reports.
        match (boot_kb, protocol) {
            (Some(b), Some(pm)) => {
                let mut w = alloc::vec![0x52];
                w.extend_from_slice(&pm.value.to_le_bytes());
                w.push(0); // boot protocol
                send_l2cap(4, &w)?;
                subscribe.push((b, KbLayout::boot()));
                mode = "boot";
            }
            _ => {
                // Every characteristic that can notify; 8-byte ones are read as keys.
                subscribe.extend(chars.iter().filter(|c| c.cccd.is_some() && c.uuid != 0x2A33 && c.uuid != 0x2A4C).map(|&c| (c, KbLayout::boot())));
                mode = "guess";
            }
        }
    }
    // Notifications on: also for the other input reports (media keys, touchpad), so
    // the keyboard isn't left waiting; those are counted but not used yet.
    let mut results = Vec::new();
    let others: Vec<Char> = inputs.iter().map(|x| x.0).filter(|c| !subscribe.iter().any(|s| s.0.value == c.value)).collect();
    for c in subscribe.iter().map(|x| x.0).chain(others.into_iter()) {
        let mut w = alloc::vec![0x12];
        w.extend_from_slice(&c.cccd.unwrap().to_le_bytes());
        w.extend_from_slice(&[1, 0]); // notifications on
        send_l2cap(4, &w)?;
        results.push(match wait_l2cap(4, &[0x13, 0x01], 3000) {
            Some(r) if r[0] == 0x13 => String::from("ok"),
            Some(r) => format!("err{:02x}", r.get(4).copied().unwrap_or(0)),
            None => String::from("-"),
        });
    }
    xhci::with_usb(|u| {
        if let Some(b) = u.bluetooth.as_mut() {
            b.kb_handles = subscribe.iter().map(|(c, l)| (c.value, l.clone())).collect();
        }
    });
    let pointers = pointer_layouts(&desc, &inputs.iter().map(|(c, id)| (c.value, *id)).collect::<Vec<_>>(), &subscribe.iter().map(|x| x.0.value).collect::<Vec<_>>());
    let npointers = pointers.len();
    let media = media_layouts(&desc, &inputs.iter().map(|(c, id)| (c.value, *id)).collect::<Vec<_>>());
    xhci::with_usb(|u| {
        if let Some(b) = u.bluetooth.as_mut() {
            b.ptr_handles = pointers;
            b.media_handles = media;
        }
    });
    bond.inputs = inputs.iter().map(|(c, id)| (c.value, *id)).collect();
    bond.map = map.clone();
    bond.boot_protocol = if mode == "boot" { protocol.map_or(0, |p| p.value) } else { 0 };
    bond.cccds = subscribe.iter().map(|x| x.0).chain(inputs.iter().map(|x| x.0)).filter_map(|c| c.cccd).collect();
    bond.cccds.sort_unstable();
    bond.cccds.dedup();
    bond.kb = subscribe
        .iter()
        .map(|(c, _)| {
            let id = inputs.iter().find(|x| x.0.value == c.value).map_or(0, |x| x.1);
            (c.value, id, mode != "report")
        })
        .collect();
    let ids: Vec<String> = inputs.iter().map(|(c, id)| format!("{}#{id}", c.value)).collect();
    step(&format!(
        "HID: map {} bytes, inputs [{}], keyboard {} via {mode}, touchpad inputs {npointers}, notify [{}]",
        map.len(),
        ids.join(" "),
        subscribe.iter().map(|(c, _)| format!("{}", c.value)).collect::<Vec<_>>().join(","),
        results.join(" ")
    ));
    let saved = if got_ltk {
        let r = save_bond(&bond);
        *BOND.lock() = Some(bond);
        KEY_MISSING.store(false, Ordering::SeqCst);
        match r {
            Ok(()) => String::from("Pairing saved: it reconnects by itself after restarts."),
            Err(e) => format!("Pairing kept until restart, not saved to the stick: {e}."),
        }
    } else {
        String::from("The keyboard didn't send a pairing key, so it can't reconnect by itself.")
    };
    xhci::keyboard_connected();
    Ok(format!("Keyboard connected: {}. Start typing! {saved}", if kb.name.is_empty() { "Bluetooth keyboard" } else { &kb.name }))
}

// ---------------------------------------------------------------------------
// Part 3: remember the keyboard (bonding) and reconnect to it by itself.
// ---------------------------------------------------------------------------

/// What we keep about a paired keyboard, saved as BTKEYS.BIN on the boot stick.
#[derive(Clone, Default)]
struct Bond {
    addr: [u8; 6],
    addr_type: u8,
    key_size: u8,
    ltk: [u8; 16],
    ediv: u16,
    rand: [u8; 8],
    has_irk: bool,
    irk: [u8; 16],
    id_type: u8,
    id_addr: [u8; 6],
    name: String,
    /// Protocol Mode handle to switch to boot protocol on each connect (0: don't).
    boot_protocol: u16,
    /// Notification switches to turn on.
    cccds: Vec<u16>,
    /// Keyboard report handles: (value handle, report id, read as boot report).
    kb: Vec<(u16, u8, bool)>,
    /// The keyboard's HID report map.
    map: Vec<u8>,
    /// Every input report: (value handle, report id). Older files lack it.
    inputs: Vec<(u16, u8)>,
}

const BOND_FILE: &[u8; 11] = b"BTKEYS  BIN";
const BOND_MAGIC: &[u8; 8] = b"LZBOND1\0";

static BOND: Mutex<Option<Bond>> = Mutex::new(None);
/// A keyboard is remembered (read from interrupt context, so not behind the mutex).
static BONDED: AtomicBool = AtomicBool::new(false);
/// The keyboard said it no longer knows us: stop trying until `bt pair`.
static KEY_MISSING: AtomicBool = AtomicBool::new(false);
/// A reconnect attempt is using the radio.
static RECONNECTING: AtomicBool = AtomicBool::new(false);

impl Bond {
    fn to_bytes(&self) -> Vec<u8> {
        let mut o = BOND_MAGIC.to_vec();
        o.extend_from_slice(&self.addr);
        o.push(self.addr_type);
        o.push(self.key_size);
        o.extend_from_slice(&self.ltk);
        o.extend_from_slice(&self.ediv.to_le_bytes());
        o.extend_from_slice(&self.rand);
        o.push(self.has_irk as u8);
        o.extend_from_slice(&self.irk);
        o.push(self.id_type);
        o.extend_from_slice(&self.id_addr);
        let name = &self.name.as_bytes()[..self.name.len().min(64)];
        o.push(name.len() as u8);
        o.extend_from_slice(name);
        o.extend_from_slice(&self.boot_protocol.to_le_bytes());
        o.push(self.cccds.len().min(255) as u8);
        for h in self.cccds.iter().take(255) {
            o.extend_from_slice(&h.to_le_bytes());
        }
        o.push(self.kb.len().min(255) as u8);
        for &(h, id, boot) in self.kb.iter().take(255) {
            o.extend_from_slice(&h.to_le_bytes());
            o.push(id);
            o.push(boot as u8);
        }
        o.extend_from_slice(&(self.map.len() as u16).to_le_bytes());
        o.extend_from_slice(&self.map);
        o.push(self.inputs.len().min(255) as u8);
        for &(h, id) in self.inputs.iter().take(255) {
            o.extend_from_slice(&h.to_le_bytes());
            o.push(id);
        }
        o
    }

    fn from_bytes(d: &[u8]) -> Option<Bond> {
        struct R<'a>(&'a [u8], usize);
        impl R<'_> {
            fn take(&mut self, n: usize) -> Option<&[u8]> {
                let s = self.0.get(self.1..self.1 + n)?;
                self.1 += n;
                Some(s)
            }
            fn u8(&mut self) -> Option<u8> {
                Some(self.take(1)?[0])
            }
            fn u16(&mut self) -> Option<u16> {
                let s = self.take(2)?;
                Some(u16::from_le_bytes([s[0], s[1]]))
            }
        }
        let mut r = R(d, 0);
        if r.take(8)? != BOND_MAGIC {
            return None;
        }
        let mut b = Bond { addr: r.take(6)?.try_into().ok()?, addr_type: r.u8()?, key_size: r.u8()?, ..Default::default() };
        b.ltk.copy_from_slice(r.take(16)?);
        b.ediv = r.u16()?;
        b.rand.copy_from_slice(r.take(8)?);
        b.has_irk = r.u8()? != 0;
        b.irk.copy_from_slice(r.take(16)?);
        b.id_type = r.u8()?;
        b.id_addr.copy_from_slice(r.take(6)?);
        let n = r.u8()? as usize;
        b.name = r.take(n)?.iter().map(|&c| c as char).collect();
        b.boot_protocol = r.u16()?;
        for _ in 0..r.u8()? {
            b.cccds.push(r.u16()?);
        }
        for _ in 0..r.u8()? {
            let h = r.u16()?;
            let id = r.u8()?;
            b.kb.push((h, id, r.u8()? != 0));
        }
        let n = r.u16()? as usize;
        b.map = r.take(n)?.to_vec();
        if let Some(n) = r.u8() {
            for _ in 0..n {
                let h = r.u16()?;
                b.inputs.push((h, r.u8()?));
            }
        }
        Some(b)
    }

    fn label(&self) -> &str {
        if self.name.is_empty() { "Bluetooth keyboard" } else { &self.name }
    }
}

fn save_bond(b: &Bond) -> Result<(), String> {
    let (vol, _) = crate::fat::boot_volume()?;
    vol.write_root_file(BOND_FILE, &b.to_bytes())
}

fn load_bond() -> Result<Option<Bond>, String> {
    let (vol, _) = crate::fat::boot_volume()?;
    let Some(e) = vol.root_file(BOND_FILE)? else { return Ok(None) };
    Ok(Bond::from_bytes(&vol.read_file(&e)?))
}

/// `bt forget`: drop the saved pairing.
pub fn forget() {
    sched::spawn(|| {
        *BOND.lock() = None;
        BONDED.store(false, Ordering::SeqCst);
        wait_reconnect_idle();
        drop_link();
        match crate::fat::boot_volume().and_then(|(v, _)| v.delete_root_file(BOND_FILE)) {
            Ok(()) => println!("Keyboard forgotten. Type bt pair to pair it again."),
            Err(e) => println!("Keyboard forgotten until restart; the stick wasn't changed: {e}"),
        }
    });
}

/// Let a reconnect attempt that's under way finish or step aside (it checks the flags).
fn wait_reconnect_idle() {
    let deadline = time::deadline(15_000);
    while RECONNECTING.load(Ordering::SeqCst) && time::rdtsc() < deadline {
        sched::sleep_ms(20);
    }
}

/// Let the Bluetooth window's reading of signal and battery finish: it waits for answers
/// that a scan or pairing would take out of the queue.
fn wait_refresh_idle() {
    let deadline = time::deadline(3000);
    while REFRESHING.load(Ordering::SeqCst) && time::rdtsc() < deadline {
        sched::sleep_ms(20);
    }
}

/// Is this a resolvable private address made from `irk`? (ah function, done by the chip.)
fn resolves(irk: &[u8; 16], addr: &[u8; 6]) -> bool {
    if addr[5] & 0xC0 != 0x40 {
        return false;
    }
    let mut r = [0u8; 16];
    r[0..3].copy_from_slice(&addr[3..6]);
    matches!(aes(irk, &r), Ok(h) if h[0..3] == addr[0..3])
}

/// Plain words for an HCI disconnection reason.
fn disconnect_reason(r: u8) -> &'static str {
    match r {
        0x08 => "radio link timed out",
        0x13 => "the keyboard ended it",
        0x15 => "the keyboard is powering off",
        0x16 => "this Surface ended it",
        0x22 | 0x3B => "link timing not accepted",
        0x3D => "message check failed",
        0x3E => "connection never came up",
        _ => "other",
    }
}

fn busy() -> bool {
    *PAIRING.lock() || *SCANNING.lock()
}

/// True while the Bluetooth keyboard has a live connection.
pub fn keyboard_connected() -> bool {
    connected()
}

fn connected() -> bool {
    if DEMO.load(Ordering::Relaxed) {
        return true;
    }
    xhci::with_usb(|u| u.bluetooth.as_ref().map(|b| b.conn.is_some())).flatten().unwrap_or(false)
}

/// Background thread: load the saved pairing, then whenever the keyboard isn't
/// connected, listen for its advertising and connect back to it.
fn reconnect_loop() {
    // Keyboard and touchpad settings from last time.
    let _ = bt_options();
    speaker::load();
    match load_bond() {
        Ok(Some(b)) => {
            crate::cprint!(crate::framebuffer::colors::DIM, "Bluetooth: {} remembered; it connects when you press a key on it.\n", b.label());
            *BOND.lock() = Some(b);
            BONDED.store(true, Ordering::SeqCst);
        }
        Ok(None) => {}
        Err(e) => crate::cprint!(crate::framebuffer::colors::DIM, "Bluetooth: no saved pairing ({e})\n"),
    }
    let mut last_error = String::new();
    loop {
        sched::sleep_ms(500);
        BONDED.store(BOND.lock().is_some(), Ordering::SeqCst);
        let Some(bond) = BOND.lock().clone() else { continue };
        if KEY_MISSING.load(Ordering::SeqCst) || connected() || busy() || !bt_options().auto || HELD.load(Ordering::Relaxed) {
            continue;
        }
        RECONNECTING.store(true, Ordering::SeqCst);
        let r = if busy() { Ok(None) } else { reconnect_once(&bond) };
        RECONNECTING.store(false, Ordering::SeqCst);
        match r {
            Ok(Some(msg)) => {
                crate::cprint!(crate::framebuffer::colors::OK, "{msg}\n");
                last_error.clear();
            }
            Ok(None) => {}
            Err(e) => {
                drop_link();
                if e != last_error {
                    crate::cprint!(crate::framebuffer::colors::DIM, "Bluetooth reconnect: {e}\n");
                    last_error = e;
                }
                sched::sleep_ms(2000);
            }
        }
    }
}

/// One attempt: listen ~10 s for the keyboard; if it shows up, connect, encrypt with
/// the saved key and turn its reports back on. Ok(None): it didn't show up.
fn reconnect_once(b: &Bond) -> Result<Option<String>, String> {
    setup_buffers()?;
    while take_event().is_some() {}
    // First let the chip connect by itself for 10 s; it answers the keyboard at once.
    let mut direct = None;
    if !NO_ACCEPT_LIST.load(Ordering::Relaxed) {
        match arm_accept_list(b).and_then(|_| connect_accept_list(10_000)) {
            Ok(h) => direct = h,
            Err(e) if e.contains("refused") => {
                NO_ACCEPT_LIST.store(true, Ordering::Relaxed);
                println!("bt: the chip can't reconnect by itself ({e}); listening instead");
            }
            Err(e) => return Err(e),
        }
        if direct.is_none() && busy() {
            return Ok(None);
        }
    }
    if let Some(handle) = direct {
        let heard = time::uptime_ms();
        let was_asleep = crate::power::asleep();
        if was_asleep {
            crate::power::wake_soon();
        }
        return finish_reconnect(b, handle, heard, heard, was_asleep, "chip");
    }
    while take_event().is_some() {}
    // Then listen (passive scan, 100% duty) for a while, in case the keyboard's address
    // isn't one the chip recognises: 2 s after the chip's turn, 10 s without it.
    command(0x200B, &[0, 0x30, 0, 0x30, 0, 0, 0], 1000)?;
    command(0x200C, &[1, 0], 1000)?;
    let deadline = time::deadline(if NO_ACCEPT_LIST.load(Ordering::Relaxed) { 10_000 } else { 2_000 });
    let mut target = None;
    let mut checked: Vec<[u8; 6]> = Vec::new();
    while target.is_none() && time::rdtsc() < deadline && !busy() {
        let Some(e) = take_event() else {
            sched::sleep_lazy(5, 32);
            continue;
        };
        // LE Advertising Report(s)
        if e[0] != 0x3E || e.len() < 4 || e[2] != 0x02 {
            continue;
        }
        let mut at = 4; // first report
        for _ in 0..e[3] {
            if e.len() < at + 9 {
                break;
            }
            let kind = e[at + 1];
            let addr: [u8; 6] = e[at + 2..at + 8].try_into().unwrap();
            let len = e[at + 8] as usize;
            let mine = (addr == b.addr && kind == b.addr_type)
                || (b.id_addr != [0; 6] && addr == b.id_addr && kind == b.id_type)
                || (b.has_irk && kind == 1 && !checked.contains(&addr) && {
                    checked.push(addr);
                    resolves(&b.irk, &addr)
                });
            if mine {
                target = Some((kind, addr));
                break;
            }
            at += 9 + len + 1;
        }
    }
    let _ = command(0x200C, &[0, 0], 1000);
    let Some((kind, addr)) = target else { return Ok(None) };
    if busy() {
        return Ok(None);
    }
    // Heard it: a key on it was pressed. Wake the screen now, not after the whole
    // reconnect: asleep, every step below waits for the shared 50 ms beat, so it
    // took seconds. Awake, the steps run at full speed too.
    let heard = time::uptime_ms();
    let was_asleep = crate::power::asleep();
    if was_asleep {
        crate::power::wake_soon();
    }

    let handle = connect(kind, &addr)?;
    let linked = time::uptime_ms();
    finish_reconnect(b, handle, heard, linked, was_asleep, "listening")
}

/// Connected again: encrypt with the saved key and turn its reports back on.
fn finish_reconnect(b: &Bond, handle: u16, heard: u64, linked: u64, was_asleep: bool, how: &str) -> Result<Option<String>, String> {
    let mut key = b.ltk;
    for x in key.iter_mut().skip(b.key_size.clamp(7, 16) as usize) {
        *x = 0;
    }
    if let Err(e) = encrypt(handle, &b.rand, b.ediv, &key, 10_000) {
        if e.contains("0x06") {
            // PIN or Key Missing: the keyboard dropped our pairing.
            KEY_MISSING.store(true, Ordering::SeqCst);
            return Err(format!("{} doesn't know this Surface any more. Put it in pairing mode and type bt pair.", b.label()));
        }
        return Err(e);
    }
    let encrypted = time::uptime_ms();
    if b.boot_protocol != 0 {
        let mut w = alloc::vec![0x52];
        w.extend_from_slice(&b.boot_protocol.to_le_bytes());
        w.push(0);
        send_l2cap(4, &w)?;
    }
    for &h in &b.cccds {
        let mut w = alloc::vec![0x12];
        w.extend_from_slice(&h.to_le_bytes());
        w.extend_from_slice(&[1, 0]);
        send_l2cap(4, &w)?;
        let _ = wait_l2cap(4, &[0x13, 0x01], 3000);
    }
    let desc = crate::hid::parse(&b.map);
    let layouts: Vec<(u16, KbLayout)> =
        b.kb.iter().map(|&(h, id, boot)| (h, if boot { KbLayout::boot() } else { KbLayout::from_map(&desc, id) })).collect();
    xhci::with_usb(|u| u.bluetooth.as_mut().map(|x| x.kb_handles = layouts));
    let mut inputs = b.inputs.clone();
    if inputs.is_empty() {
        // Saved by an older build: read each report's id again (the Report Reference
        // usually sits right after the notification switch), then save it.
        for &h in &b.cccds {
            if let Ok(r) = read_long(h.wrapping_add(1)) {
                if r.len() == 2 && r[1] == 1 {
                    inputs.push((h.wrapping_sub(1), r[0]));
                }
            }
        }
        if !inputs.is_empty() {
            let mut nb = b.clone();
            nb.inputs = inputs.clone();
            let _ = save_bond(&nb);
            *BOND.lock() = Some(nb);
        }
    }
    let kb: Vec<u16> = b.kb.iter().map(|k| k.0).collect();
    let pointers = pointer_layouts(&desc, &inputs, &kb);
    let media = media_layouts(&desc, &inputs);
    xhci::with_usb(|u| {
        if let Some(x) = u.bluetooth.as_mut() {
            x.ptr_handles = pointers;
            x.media_handles = media;
        }
    });
    // The keyboard sleeps too: the key that woke it was spent reconnecting, so the
    // reconnect itself wakes the screen (as that key press would have), if hearing it didn't.
    if crate::power::asleep() {
        crate::power::wake_soon();
    }
    let done = time::uptime_ms();
    if encrypted - linked > 1000 {
        // Slow encryption: what came and went on the link meanwhile ([Ns] marks a pause).
        let t = xhci::with_usb(|u| u.bluetooth.as_ref().map(|x| x.trace.join(" "))).flatten().unwrap_or_default();
        println!("bt: slow reconnect, link trace: {t}");
    }
    println!(
        "bt: keyboard back {} ms after it was heard (by {how}; {}; connect {} ms, encrypt {} ms, reports {} ms)",
        done - heard,
        if was_asleep { "Surface was asleep, screen woke at once" } else { "Surface awake" },
        linked - heard,
        encrypted - linked,
        done - encrypted
    );
    xhci::keyboard_connected();
    Ok(Some(format!("{} reconnected. Start typing!", b.label())))
}


/// The last touchpad description (shown again by `bt`).
static POINTER_KIND: spin::Mutex<String> = spin::Mutex::new(String::new());

/// Mouse/touchpad layouts for the input reports that aren't the keyboard.
fn pointer_layouts(desc: &crate::hid::Descriptor, inputs: &[(u16, u8)], keyboard: &[u16]) -> Vec<(u16, crate::hid::PointerLayout)> {
    inputs
        .iter()
        .filter(|(h, _)| !keyboard.contains(h))
        .filter_map(|&(h, id)| crate::hid::PointerLayout::from_map(desc, id).map(|l| (h, l)))
        .inspect(|(_, l)| {
            let t = alloc::format!("bt: pointer report: {}", l.describe());
            crate::println!("{t}");
            *POINTER_KIND.lock() = t;
        })
        .collect()
}

/// Media key layouts for the input reports that have such keys.
fn media_layouts(desc: &crate::hid::Descriptor, inputs: &[(u16, u8)]) -> Vec<(u16, crate::hid::MediaLayout)> {
    inputs.iter().filter_map(|&(h, id)| crate::hid::MediaLayout::from_map(desc, id).map(|l| (h, l))).collect()
}

/// `bt keys`: which reports the keyboard has, and the last special keys it sent.
pub fn special_keys() {
    let bond = BOND.lock().clone();
    if let Some(b) = bond {
        let desc = crate::hid::parse(&b.map);
        for &(h, id) in &b.inputs {
            let mut has: Vec<&str> = Vec::new();
            if b.kb.iter().any(|k| k.0 == h) {
                has.push("keys");
            }
            if crate::hid::PointerLayout::from_map(&desc, id).is_some() {
                has.push("touchpad");
            }
            if crate::hid::MediaLayout::from_map(&desc, id).is_some() {
                has.push("media keys");
            }
            println!("report {id} at {h}: {}", if has.is_empty() { String::from("something else") } else { has.join(", ") });
        }
    }
    let keys = xhci::special_keys();
    if keys.is_empty() {
        println!("No special keys pressed yet. Press the Fn keys, then type bt keys again.");
    }
    for k in keys {
        println!("{k}");
    }
}

/// Whether the Bluetooth chip was found and started.
pub fn running() -> bool {
    !INFO.lock().is_empty()
}

/// Whether a pairing or a device scan is going on.
pub fn busy_now() -> bool {
    busy()
}


// ---- What the Bluetooth window shows ----

/// A device heard in the last scan.
#[derive(Clone)]
pub struct Nearby {
    pub addr: [u8; 6],
    pub le: bool,
    pub name: String,
    /// "Keyboard", "Mouse", "Phone", "Audio", ...
    pub kind: &'static str,
    pub rssi: i32,
}

static NEARBY: Mutex<Vec<Nearby>> = Mutex::new(Vec::new());
static SCAN_STARTED: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
static LAST_KEY_MS: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

#[derive(Clone, Copy, Default)]
struct ConnInfo {
    since_ms: u64,
    /// In 1.25 ms units, connection events, and 10 ms units (LE Connection Complete).
    interval: u16,
    latency: u16,
    timeout: u16,
}

static CONN_INFO: Mutex<ConnInfo> = Mutex::new(ConnInfo { since_ms: 0, interval: 0, latency: 0, timeout: 0 });

/// Read from the keyboard now and then (Battery and Device Information services).
#[derive(Clone, Default)]
struct Details {
    rssi: Option<i32>,
    rssi_hist: VecDeque<i8>,
    battery: Option<u8>,
    maker: String,
    model: String,
    firmware: String,
    read_at: u64,
    rssi_at: u64,
}

static DETAILS: Mutex<Details> = Mutex::new(Details {
    rssi: None,
    rssi_hist: VecDeque::new(),
    battery: None,
    maker: String::new(),
    model: String::new(),
    firmware: String::new(),
    read_at: 0,
    rssi_at: 0,
});
static REFRESHING: AtomicBool = AtomicBool::new(false);
/// Disconnected by hand: don't reconnect until asked.
static HELD: AtomicBool = AtomicBool::new(false);

/// Disconnected by hand (Connect brings it back).
pub fn held() -> bool {
    HELD.load(Ordering::Relaxed)
}

/// Devices from the last scan, strongest first, and seconds the scan still runs.
pub fn nearby() -> (Vec<Nearby>, Option<u64>) {
    let left = if *SCANNING.lock() {
        let el = time::uptime_ms().saturating_sub(SCAN_STARTED.load(Ordering::Relaxed)) / 1000;
        Some(SCAN_S.saturating_sub(el).max(1))
    } else {
        None
    };
    (NEARBY.lock().clone(), left)
}

/// The paired keyboard, for the Bluetooth window.
#[derive(Clone, Default)]
pub struct PairedDevice {
    pub name: String,
    /// The name the keyboard gave itself.
    pub own_name: String,
    pub addr: String,
    /// "public", "random (static)", "private (resolved with its key)".
    pub addr_kind: &'static str,
    pub key_bits: u8,
    pub connected: bool,
    pub connected_ms: u64,
    pub interval_us: u32,
    pub latency: u16,
    pub timeout_ms: u32,
    pub key_reports: u64,
    pub pointer_reports: u64,
    pub touchpad: bool,
    pub last_key_ago_ms: Option<u64>,
    pub rssi: Option<i32>,
    pub rssi_hist: Vec<i8>,
    pub battery: Option<u8>,
    pub maker: String,
    pub model: String,
    pub firmware: String,
    pub auto: bool,
}

/// The paired keyboard (None: nothing paired).
pub fn device() -> Option<PairedDevice> {
    let b = BOND.lock().clone()?;
    let opts = bt_options();
    let conn = connected();
    let (keys, ptr, nptr) = xhci::with_usb(|u| u.bluetooth.as_ref().map(|l| (l.reports, l.pointer_reports, l.ptr_handles.len()))).flatten().unwrap_or((0, 0, 0));
    let ci = *CONN_INFO.lock();
    let d = DETAILS.lock().clone();
    let now = time::uptime_ms();
    let last = LAST_KEY_MS.load(Ordering::Relaxed);
    let (addr, kind) = if b.has_irk && b.id_addr != [0; 6] {
        (addr_str(&b.id_addr), if b.id_type == 0 { "public (identity)" } else { "private, resolved with its key" })
    } else {
        (addr_str(&b.addr), if b.addr_type == 0 { "public" } else { "random (static)" })
    };
    Some(PairedDevice {
        name: if opts.alias.is_empty() { String::from(b.label()) } else { opts.alias.clone() },
        own_name: String::from(b.label()),
        addr,
        addr_kind: kind,
        key_bits: b.key_size.saturating_mul(8),
        connected: conn,
        connected_ms: if conn { now.saturating_sub(ci.since_ms) } else { 0 },
        interval_us: ci.interval as u32 * 1250,
        latency: ci.latency,
        timeout_ms: ci.timeout as u32 * 10,
        key_reports: keys,
        pointer_reports: ptr,
        touchpad: nptr > 0 || !b.inputs.is_empty() && b.inputs.len() > b.kb.len(),
        last_key_ago_ms: (conn && last != 0).then(|| now.saturating_sub(last)),
        rssi: if conn { d.rssi } else { None },
        rssi_hist: d.rssi_hist.iter().copied().collect(),
        battery: d.battery,
        maker: d.maker,
        model: d.model,
        firmware: d.firmware,
        auto: opts.auto,
    })
}

/// Chip facts from start-up (lines of `bt`).
pub fn chip_lines() -> Vec<String> {
    INFO.lock().clone()
}

/// While the Bluetooth window is open: read the signal every ~5 s, and the battery and
/// device information every 5 minutes (in the background).
pub fn refresh() {
    if !connected() || busy() || REFRESHING.swap(true, Ordering::SeqCst) {
        return;
    }
    let now = time::uptime_ms();
    let (rssi_due, info_due) = {
        let d = DETAILS.lock();
        (now.saturating_sub(d.rssi_at) >= 5000, d.read_at == 0 || now.saturating_sub(d.read_at) >= 300_000)
    };
    if !rssi_due && !info_due {
        REFRESHING.store(false, Ordering::SeqCst);
        return;
    }
    sched::spawn(move || {
        if let Some(h) = xhci::with_usb(|u| u.bluetooth.as_ref().and_then(|b| b.conn)).flatten() {
            if rssi_due {
                if let Ok(r) = command(0x1405, &h.to_le_bytes(), 1000) {
                    if r.len() >= 4 && r[0] == 0 {
                        let v = r[3] as i8;
                        let mut d = DETAILS.lock();
                        d.rssi = Some(v as i32);
                        d.rssi_at = time::uptime_ms();
                        if d.rssi_hist.len() >= 60 {
                            d.rssi_hist.pop_front();
                        }
                        d.rssi_hist.push_back(v);
                    }
                }
            }
            if info_due {
                DETAILS.lock().read_at = time::uptime_ms();
                let battery = read_by_type(0x2A19).and_then(|v| v.first().copied());
                let text = |u: u16| -> String { read_by_type(u).map(|v| String::from(String::from_utf8_lossy(&v).trim_end_matches('\0').trim())).unwrap_or_default() };
                let (maker, model, fw) = (text(0x2A29), text(0x2A24), text(0x2A26));
                let mut d = DETAILS.lock();
                d.battery = battery.filter(|&b| b <= 100).or(d.battery);
                if !maker.is_empty() {
                    d.maker = maker;
                }
                if !model.is_empty() {
                    d.model = model;
                }
                if !fw.is_empty() {
                    d.firmware = fw;
                }
            }
        }
        REFRESHING.store(false, Ordering::SeqCst);
    });
}

/// ATT Read By Type over the whole handle range: the first value with 16-bit UUID `uuid`.
fn read_by_type(uuid: u16) -> Option<Vec<u8>> {
    let mut req = alloc::vec![0x08, 0x01, 0x00, 0xFF, 0xFF];
    req.extend_from_slice(&uuid.to_le_bytes());
    send_l2cap(4, &req).ok()?;
    let rsp = wait_l2cap(4, &[0x09, 0x01], 3000)?;
    // 0x09, length of each (handle + value), then pairs.
    if rsp.first() != Some(&0x09) || rsp.len() < 4 {
        return None;
    }
    let each = rsp[1] as usize;
    rsp.get(4..(2 + each).min(rsp.len())).map(|v| v.to_vec())
}

// ---- Options (BTOPTS.TXT: "auto=1", "alias=NAME") ----

const OPT_FILE: &[u8; 11] = b"BTOPTS  TXT";

#[derive(Clone)]
pub struct BtOptions {
    /// Reconnect by itself.
    pub auto: bool,
    /// The name shown instead of the keyboard's own.
    pub alias: String,
    /// Key repeat: first repeat after, then every (ms).
    pub delay_ms: u64,
    pub every_ms: u64,
    /// Touchpad: pointer speed (percent), tap to click, natural scrolling.
    pub speed: i32,
    pub tap: bool,
    pub natural: bool,
}

impl BtOptions {
    /// Hand the keyboard and touchpad settings to the input code.
    fn apply(&self) {
        use core::sync::atomic::Ordering::Relaxed;
        xhci::REPEAT_DELAY_MS.store(self.delay_ms, Relaxed);
        xhci::REPEAT_EVERY_MS.store(self.every_ms, Relaxed);
        crate::ui::POINTER_SPEED.store(self.speed, Relaxed);
        crate::ui::TAP_CLICK.store(self.tap, Relaxed);
        crate::ui::NATURAL_SCROLL.store(self.natural, Relaxed);
    }
}

static OPTS: Mutex<Option<BtOptions>> = Mutex::new(None);

pub fn bt_options() -> BtOptions {
    if let Some(o) = OPTS.lock().clone() {
        return o;
    }
    let mut o = BtOptions { auto: true, alias: String::new(), delay_ms: 500, every_ms: 40, speed: 100, tap: true, natural: false };
    let text = crate::fat::boot_volume()
        .ok()
        .and_then(|(vol, _)| vol.root_file(OPT_FILE).ok().flatten().and_then(|e| vol.read_file(&e).ok()))
        .unwrap_or_default();
    for line in String::from_utf8_lossy(&text).lines() {
        match line.split_once('=') {
            Some(("auto", v)) => o.auto = v.trim() != "0",
            Some(("alias", v)) => o.alias = String::from(v.trim()),
            Some(("delay", v)) => o.delay_ms = v.trim().parse().unwrap_or(500u64).clamp(150, 1500),
            Some(("every", v)) => o.every_ms = v.trim().parse().unwrap_or(40u64).clamp(15, 200),
            Some(("speed", v)) => o.speed = v.trim().parse().unwrap_or(100i32).clamp(30, 300),
            Some(("tap", v)) => o.tap = v.trim() != "0",
            Some(("natural", v)) => o.natural = v.trim() == "1",
            _ => {}
        }
    }
    o.apply();
    *OPTS.lock() = Some(o.clone());
    o
}

fn save_options(o: BtOptions) {
    let text = format!(
        "auto={}\nalias={}\ndelay={}\nevery={}\nspeed={}\ntap={}\nnatural={}\n",
        o.auto as u8, o.alias, o.delay_ms, o.every_ms, o.speed, o.tap as u8, o.natural as u8
    );
    o.apply();
    *OPTS.lock() = Some(o);
    if let Err(e) = crate::fat::boot_volume().and_then(|(v, _)| v.write_root_file(OPT_FILE, text.as_bytes())) {
        println!("Could not save Bluetooth settings: {e}");
    }
}

/// `bt disconnect | auto on|off | rename NAME`.
pub fn ui_command(args: &str) {
    let mut w = args.split_whitespace();
    match w.next() {
        Some("disconnect") => {
            // It stays away until Connect is tapped (or the next start-up).
            HELD.store(true, Ordering::Relaxed);
            sched::spawn(|| {
                wait_reconnect_idle();
                drop_link();
            });
        }
        Some("connect") => HELD.store(false, Ordering::Relaxed),
        Some("auto") => {
            let mut o = bt_options();
            o.auto = w.next() != Some("off");
            save_options(o);
        }
        Some("rename") => {
            let mut o = bt_options();
            o.alias = w.collect::<Vec<_>>().join(" ");
            save_options(o);
        }
        // `bt set delay|every|speed|tap|natural VALUE`: keyboard and touchpad settings.
        Some("set") => {
            let mut o = bt_options();
            let (k, v) = (w.next().unwrap_or(""), w.next().unwrap_or(""));
            match k {
                "delay" => o.delay_ms = v.parse().unwrap_or(o.delay_ms).clamp(150, 1500),
                "every" => o.every_ms = v.parse().unwrap_or(o.every_ms).clamp(15, 200),
                "speed" => o.speed = v.parse().unwrap_or(o.speed).clamp(30, 300),
                "tap" => o.tap = v != "off",
                "natural" => o.natural = v == "on",
                _ => return println!("bt set delay|every|speed MS/PERCENT, bt set tap|natural on|off"),
            }
            save_options(o);
        }
        _ => println!("bt disconnect | connect | auto on|off | rename NAME | set ..."),
    }
}

static DEMO: AtomicBool = AtomicBool::new(false);

/// Sample data instead of the chip (`net-demo` builds, for QEMU screenshots).
#[cfg(feature = "net-demo")]
pub fn demo() {
    DEMO.store(true, Ordering::Relaxed);
    *INFO.lock() = alloc::vec![
        String::from("Bluetooth 0cf3:e300 \"QCA6174\" (sample data)"),
        String::from("Qualcomm chip: ROM 0x302, patch 0x1, RAM 0x30000, chip id 0x2"),
        String::from("HCI 4.2, LMP 4.2, address 02:11:22:33:44:66"),
    ];
    *BOND.lock() = Some(Bond {
        addr: [0x41, 0x52, 0x63, 0x74, 0x85, 0xC6],
        addr_type: 1,
        key_size: 16,
        has_irk: false,
        name: String::from("Bluetooth Keyboard"),
        kb: alloc::vec![(0x1C, 1, false)],
        inputs: alloc::vec![(0x1C, 1), (0x20, 2)],
        ..Default::default()
    });
    *CONN_INFO.lock() = ConnInfo { since_ms: time::uptime_ms().saturating_sub(4_320_000), interval: 6, latency: 0, timeout: 300 };
    LAST_KEY_MS.store(time::uptime_ms().saturating_sub(3000), Ordering::Relaxed);
    {
        let mut d = DETAILS.lock();
        d.battery = Some(80);
        d.maker = String::from("Generic");
        d.model = String::from("BT5.0 KB");
        d.firmware = String::from("1.2.4");
        d.rssi = Some(-61);
        d.read_at = time::uptime_ms() + 10_000_000;
        d.rssi_at = time::uptime_ms() + 10_000_000;
        for i in 0..60i32 {
            d.rssi_hist.push_back((-60 + [0, 2, -1, -3, 1, 3, 0, -2, 1, -1][(i % 10) as usize]) as i8);
        }
    }
    let n = |a: [u8; 6], le: bool, name: &str, kind: &'static str, rssi: i32| Nearby { addr: a, le, name: String::from(name), kind, rssi };
    *NEARBY.lock() = alloc::vec![
        n([1, 2, 3, 4, 5, 6], false, "Headphones WH-200", "Audio", -58),
        n([2, 3, 4, 5, 6, 7], false, "Pixel phone", "Phone", -66),
        n([3, 4, 5, 6, 7, 8], true, "Travel Keyboard", "Keyboard", -71),
        n([4, 5, 6, 7, 8, 9], true, "", "Device", -88),
    ];
}
