//! Internet protocols for apps: IPv4 routing, ARP, TCP, UDP sockets and a DNS resolver.
//!
//! The network adapters (USB Ethernet in net.rs, Wi-Fi in wifi.rs) keep doing their
//! own link work (DHCP, the development console, Wi-Fi keys). They hand every other
//! IPv4 and ARP packet to `input`, and send whatever `outgoing` gives them, on their
//! own loops. This module never calls into an adapter, so it can be used while an
//! adapter holds its own lock.
//!
//! Security: nothing here accepts connections from outside (no listening sockets):
//! an unexpected incoming TCP connection gets a reset, like a firewall that denies
//! all inbound traffic.

use alloc::collections::{BTreeMap, VecDeque};
use alloc::string::String;
use alloc::vec::Vec;
use alloc::{format, vec};
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use spin::Mutex;

use crate::net::{checksum, ip_str};
use crate::{sched, time};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Iface {
    Usb = 0,
    Wifi = 1,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum NetError {
    WouldBlock,
    NoNetwork,
    Refused,
    Reset,
    TimedOut,
    NotConnected,
    Closed,
    NotFound,
    InvalidArgument,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TcpState {
    SynSent,
    Established,
    FinWait1,
    FinWait2,
    CloseWait,
    Closing,
    LastAck,
    TimeWait,
    Closed,
}

const MSS: usize = 1400;
/// The most a connection holds for a program that hasn't read it yet, and so the most that
/// can be under way: with 64 KB (all a header can say without WINDOW_SHIFT) a server 40 ms
/// away sends at most 13 Mbit/s, too little for a good video.
const RCV_WINDOW: usize = 1024 * 1024;
const WINDOW_SHIFT: u8 = 6;
/// Pieces that came out of order, waiting for the one before them.
const OOO_MOST: usize = 2048;
/// This many segments may come in before one ACK for all of them.
const ACK_EVERY: u32 = 4;
const SND_LIMIT: usize = 256 * 1024;
/// Packets a UDP socket holds: YouTube's come in bursts (QUIC), and one lost slows it down.
const UDP_QUEUE: usize = 1024;

#[derive(Default)]
struct IfConf {
    up: bool,
    mac: [u8; 6],
    ip: [u8; 4],
    mask: [u8; 4],
    router: [u8; 4],
    dns: [u8; 4],
    out: VecDeque<Vec<u8>>,
    /// When a program last sent or got something through it (ms).
    used: u64,
}

struct Tcb {
    local_ip: [u8; 4],
    local_port: u16,
    remote_ip: [u8; 4],
    remote_port: u16,
    state: TcpState,
    error: Option<NetError>,
    iss: u32,
    snd_una: u32,
    snd_nxt: u32,
    snd_wnd: u32,
    cwnd: usize,
    mss: usize,
    /// Bytes from snd_una on: sent but not acknowledged, then not yet sent.
    sndbuf: VecDeque<u8>,
    fin_queued: bool,
    fin_sent: bool,
    rcv_nxt: u32,
    rcvbuf: VecDeque<u8>,
    /// Bytes received in order so far: what `ooo` counts from (sequence numbers wrap).
    rcv_total: u64,
    ooo: BTreeMap<u64, Vec<u8>>,
    /// Where the newest piece out of order lies (its block goes first in a SACK).
    ooo_last: u64,
    /// The other side takes SACK blocks (which pieces came although one is missing).
    sack: bool,
    /// Window scaling, if both sides have it: ours, theirs.
    scale: Option<(u8, u8)>,
    /// Segments received since our last ACK.
    unacked: u32,
    rcv_fin: bool,
    last_adv: usize,
    /// Retransmission: deadline (ms since boot), timeout, tries.
    rtx_at: Option<u64>,
    rto: u64,
    tries: u32,
    srtt: u64,
    rttvar: u64,
    /// Round-trip timing of one segment: (sequence number that acks it, time sent).
    timing: Option<(u32, u64)>,
    dup_acks: u32,
    app_closed: bool,
    remove_at: Option<u64>,
    /// Bytes the app sent / received, and when the connection started (firewall).
    tx: u64,
    rx: u64,
    started: u64,
}

struct UdpSock {
    port: u16,
    queue: VecDeque<([u8; 4], u16, Vec<u8>)>,
}

struct Pending {
    iface: Iface,
    next_hop: [u8; 4],
    packet: Vec<u8>,
    since: u64,
}

struct Inet {
    ifs: [IfConf; 2],
    arp: BTreeMap<[u8; 4], [u8; 6]>,
    arp_asked: BTreeMap<[u8; 4], u64>,
    pending: Vec<Pending>,
    tcp: BTreeMap<u64, Tcb>,
    udp: BTreeMap<u64, UdpSock>,
    next_id: u64,
    next_port: u16,
    ip_id: u16,
    dns_cache: BTreeMap<String, (Vec<[u8; 4]>, u64)>,
    stats: [u64; 4], // packets in, out, bad checksums, resets sent
}

/// The thread that carries each adapter's frames (0: none).
static CARRIERS: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];
/// Something came for a program since its waiting threads were last told.
static ARRIVED: AtomicBool = AtomicBool::new(false);

/// The calling thread carries `iface`'s frames from now on: it is woken for each one to
/// send.
pub fn carry(iface: Iface) {
    CARRIERS[iface as usize].store(sched::current_id(), Relaxed);
}

/// The calling thread stops doing that (another may have taken over already).
pub fn carry_no_more(iface: Iface) {
    let _ = CARRIERS[iface as usize].compare_exchange(sched::current_id(), 0, Relaxed, Relaxed);
}

/// How long that thread may sleep before it looks for frames again: a tick while programs
/// use the network (each wait here is added to every answer's way), else `idle` ms.
pub fn rest(iface: Iface, idle: u64) -> u64 {
    if now().saturating_sub(INET.lock().ifs[iface as usize].used) < 300 { 1 } else { idle }
}

/// That thread's sleep. While nobody uses the Surface and no program the network, it looks
/// when the USB devices are looked at too.
pub fn take_rest(iface: Iface, idle: u64) {
    match rest(iface, idle) {
        ms if ms < idle => sched::sleep_ms(ms),
        _ => sched::sleep_lazy(idle, idle.next_multiple_of(32)),
    }
}

/// Packets in and out so far.
pub fn packets() -> u64 {
    let n = INET.lock();
    n.stats[0] + n.stats[1]
}

/// Queue a frame for the adapter's thread.
fn queue_frame(n: &mut Inet, iface: Iface, f: Vec<u8>) {
    let c = &mut n.ifs[iface as usize];
    if c.out.len() >= 512 {
        return;
    }
    // (With frames waiting already it has been told, and its own it sends anyway.)
    let first = c.out.is_empty();
    c.out.push_back(f);
    let carrier = CARRIERS[iface as usize].load(Relaxed);
    if first && carrier != 0 && carrier != sched::current_id() {
        sched::wake(carrier);
    }
}

static INET: Mutex<Inet> = Mutex::new(Inet {
    ifs: [
        IfConf { up: false, mac: [0; 6], ip: [0; 4], mask: [0; 4], router: [0; 4], dns: [0; 4], out: VecDeque::new(), used: 0 },
        IfConf { up: false, mac: [0; 6], ip: [0; 4], mask: [0; 4], router: [0; 4], dns: [0; 4], out: VecDeque::new(), used: 0 },
    ],
    arp: BTreeMap::new(),
    arp_asked: BTreeMap::new(),
    pending: Vec::new(),
    tcp: BTreeMap::new(),
    udp: BTreeMap::new(),
    next_id: 1,
    next_port: 0,
    ip_id: 1,
    dns_cache: BTreeMap::new(),
    stats: [0; 4],
});

fn now() -> u64 {
    time::uptime_ms()
}

/// Sequence number comparisons (wrapping).
fn lt(a: u32, b: u32) -> bool {
    (a.wrapping_sub(b) as i32) < 0
}
fn le(a: u32, b: u32) -> bool {
    (a.wrapping_sub(b) as i32) <= 0
}

// ---- Adapters ------------------------------------------------------------------------------

/// An adapter has an address (from DHCP or otherwise).
pub fn configure(iface: Iface, mac: [u8; 6], ip: [u8; 4], mask: [u8; 4], router: [u8; 4], dns: [u8; 4]) {
    let mut n = INET.lock();
    let c = &mut n.ifs[iface as usize];
    c.up = ip != [0; 4];
    c.mac = mac;
    c.ip = ip;
    c.mask = mask;
    c.router = router;
    c.dns = dns;
}

/// An adapter's address, while it has one.
pub fn address(iface: Iface) -> Option<[u8; 4]> {
    let n = INET.lock();
    let c = &n.ifs[iface as usize];
    c.up.then_some(c.ip)
}

/// An adapter lost its link.
pub fn down(iface: Iface) {
    let mut n = INET.lock();
    let c = &mut n.ifs[iface as usize];
    c.up = false;
    c.out.clear();
}

/// The adapter used to reach `dst`: one on the same network, else one with a router
/// (Wi-Fi first). Returns (adapter, next hop).
fn route(n: &Inet, dst: [u8; 4]) -> Option<(Iface, [u8; 4])> {
    let on_link = |c: &IfConf| c.up && (0..4).all(|i| dst[i] & c.mask[i] == c.ip[i] & c.mask[i]);
    for i in [Iface::Wifi, Iface::Usb] {
        if on_link(&n.ifs[i as usize]) || dst == [255; 4] && n.ifs[i as usize].up {
            return Some((i, dst));
        }
    }
    for i in [Iface::Wifi, Iface::Usb] {
        let c = &n.ifs[i as usize];
        if c.up && c.router != [0; 4] {
            return Some((i, c.router));
        }
    }
    None
}

fn eth_frame(dst: [u8; 6], src: [u8; 6], kind: u16, payload: &[u8]) -> Vec<u8> {
    let mut f = Vec::with_capacity(14 + payload.len());
    f.extend_from_slice(&dst);
    f.extend_from_slice(&src);
    f.extend_from_slice(&kind.to_be_bytes());
    f.extend_from_slice(payload);
    f
}

fn arp_request(n: &mut Inet, iface: Iface, ip: [u8; 4]) {
    let t = now();
    if n.arp_asked.get(&ip).is_some_and(|&at| t - at < 1000) {
        return;
    }
    n.arp_asked.insert(ip, t);
    let c = &n.ifs[iface as usize];
    let mut a = vec![0, 1, 0x08, 0, 6, 4, 0, 1];
    a.extend_from_slice(&c.mac);
    a.extend_from_slice(&c.ip);
    a.extend_from_slice(&[0; 6]);
    a.extend_from_slice(&ip);
    let f = eth_frame([0xFF; 6], c.mac, 0x0806, &a);
    queue_frame(n, iface, f);
}

/// Send an IPv4 packet (header included) via `iface` to `next_hop`.
fn transmit(n: &mut Inet, iface: Iface, next_hop: [u8; 4], packet: Vec<u8>) {
    let c = &n.ifs[iface as usize];
    if !c.up {
        return;
    }
    let mac = if next_hop == [255; 4] { Some([0xFF; 6]) } else { n.arp.get(&next_hop).copied() };
    match mac {
        Some(m) => {
            let f = eth_frame(m, c.mac, 0x0800, &packet);
            queue_frame(n, iface, f);
            n.ifs[iface as usize].used = now();
            n.stats[1] += 1;
        }
        None => {
            if n.pending.len() < 256 {
                n.pending.push(Pending { iface, next_hop, packet, since: now() });
            }
            arp_request(n, iface, next_hop);
        }
    }
}

/// Build and send an IPv4 packet from us to `dst`.
fn send_ip(n: &mut Inet, dst: [u8; 4], proto: u8, payload: &[u8]) -> Result<(), NetError> {
    let (iface, hop) = route(n, dst).ok_or(NetError::NoNetwork)?;
    let src = n.ifs[iface as usize].ip;
    let mut p = Vec::with_capacity(20 + payload.len());
    let total = (20 + payload.len()) as u16;
    n.ip_id = n.ip_id.wrapping_add(1);
    p.extend_from_slice(&[0x45, 0]);
    p.extend_from_slice(&total.to_be_bytes());
    p.extend_from_slice(&n.ip_id.to_be_bytes());
    p.extend_from_slice(&[0x40, 0, 64, proto, 0, 0]); // don't fragment, TTL 64
    p.extend_from_slice(&src);
    p.extend_from_slice(&dst);
    let c = checksum(&p);
    p[10..12].copy_from_slice(&c.to_be_bytes());
    p.extend_from_slice(payload);
    transmit(n, iface, hop, p);
    Ok(())
}

fn source_for(n: &Inet, dst: [u8; 4]) -> Option<[u8; 4]> {
    route(n, dst).map(|(i, _)| n.ifs[i as usize].ip)
}

/// Frames waiting to go out on `iface` (complete Ethernet frames). Also runs timers.
pub fn outgoing(iface: Iface) -> Vec<Vec<u8>> {
    let mut n = INET.lock();
    tick(&mut n);
    let out = n.ifs[iface as usize].out.drain(..).collect();
    drop(n);
    if ARRIVED.swap(false, Relaxed) {
        crate::nt::waits::poke_sockets();
    }
    out
}

/// A received packet: `kind` 0x0800 (IPv4) or 0x0806 (ARP), payload after the
/// Ethernet header.
pub fn input(iface: Iface, kind: u16, p: &[u8]) {
    let mut n = INET.lock();
    match kind {
        0x0806 if p.len() >= 28 => {
            let ip: [u8; 4] = p[14..18].try_into().unwrap();
            let mac: [u8; 6] = p[8..14].try_into().unwrap();
            if ip != [0; 4] && (p[7] == 2 || p[24..28] == n.ifs[iface as usize].ip) {
                n.arp.insert(ip, mac);
                n.arp_asked.remove(&ip);
                let ready: Vec<Pending> = {
                    let (r, keep) = core::mem::take(&mut n.pending).into_iter().partition(|q| q.next_hop == ip);
                    n.pending = keep;
                    r
                };
                for q in ready {
                    transmit(&mut n, q.iface, q.next_hop, q.packet);
                }
            }
        }
        0x0800 if p.len() >= 20 => ip_input(&mut n, iface, p),
        _ => {}
    }
}

fn ip_input(n: &mut Inet, iface: Iface, p: &[u8]) {
    let ihl = (p[0] & 0xF) as usize * 4;
    let total = (u16::from_be_bytes([p[2], p[3]]) as usize).min(p.len());
    if p[0] >> 4 != 4 || ihl < 20 || total < ihl {
        return;
    }
    // Fragments aren't reassembled (we ask for none: DF on what we send, MSS 1400).
    if u16::from_be_bytes([p[6], p[7]]) & 0x3FFF != 0 {
        return;
    }
    let src: [u8; 4] = p[12..16].try_into().unwrap();
    let dst: [u8; 4] = p[16..20].try_into().unwrap();
    let me = n.ifs[iface as usize].ip;
    if dst != me && dst != [255; 4] {
        return;
    }
    n.stats[0] += 1;
    let body = &p[ihl..total];
    match p[9] {
        6 => tcp_input(n, src, dst, body),
        17 => udp_input(n, src, dst == me, body),
        1 if dst == me => icmp_input(n, src, body),
        _ => {}
    }
}

// ---- ICMP (ping) --------------------------------------------------------------------------

/// The echo `ping` waits for: (from, sequence number, when it came in us), once it is there.
static ECHO: Mutex<Option<([u8; 4], u16, u64)>> = Mutex::new(None);
/// Our echo requests' identifier.
const PING_ID: [u8; 2] = *b"LZ";

fn icmp_input(_n: &mut Inet, src: [u8; 4], b: &[u8]) {
    // Echo replies to us only: requests stay unanswered, the firewall's stealth mode.
    if b.len() >= 8 && b[0] == 0 && b[4..6] == PING_ID && checksum(b) == 0 {
        *ECHO.lock() = Some((src, u16::from_be_bytes([b[6], b[7]]), crate::time::uptime_us()));
    }
}

/// Send one echo request to `ip` and wait up to `ms` for its answer. Returns the time it
/// took (us), or None if none came. `stop` ends the wait early.
pub fn ping(ip: [u8; 4], seq: u16, ms: u64, stop: &dyn Fn() -> bool) -> Result<Option<u64>, NetError> {
    let mut p = vec![8, 0, 0, 0, PING_ID[0], PING_ID[1]];
    p.extend_from_slice(&seq.to_be_bytes());
    p.extend((0..56u8).map(|i| b'a' + i % 26));
    let c = checksum(&p);
    p[2..4].copy_from_slice(&c.to_be_bytes());
    *ECHO.lock() = None;
    let t0 = crate::time::uptime_us();
    send_ip(&mut INET.lock(), ip, 1, &p)?;
    while crate::time::uptime_us() - t0 < ms * 1000 && !stop() {
        if let Some((from, s, at)) = *ECHO.lock() {
            if from == ip && s == seq {
                return Ok(Some(at.saturating_sub(t0)));
            }
        }
        sched::sleep_ms(2);
    }
    Ok(None)
}

fn pseudo_sum(src: [u8; 4], dst: [u8; 4], proto: u8, seg: &[u8]) -> u16 {
    let mut b = Vec::with_capacity(12 + seg.len());
    b.extend_from_slice(&src);
    b.extend_from_slice(&dst);
    b.extend_from_slice(&[0, proto]);
    b.extend_from_slice(&(seg.len() as u16).to_be_bytes());
    b.extend_from_slice(seg);
    checksum(&b)
}

// ---- Timers ------------------------------------------------------------------------------

fn tick(n: &mut Inet) {
    let t = now();
    n.pending.retain(|q| t - q.since < 3000);
    let hops: Vec<(Iface, [u8; 4])> = n.pending.iter().map(|q| (q.iface, q.next_hop)).collect();
    for (i, h) in hops {
        arp_request(n, i, h);
    }
    let ids: Vec<u64> = n.tcp.keys().copied().collect();
    for id in ids {
        let Some(mut tcb) = n.tcp.remove(&id) else { continue };
        if tcb.app_closed {
            if tcb.state == TcpState::Closed || tcb.remove_at.is_some_and(|at| t >= at) {
                continue; // gone
            }
            if tcb.state == TcpState::TimeWait {
                tcb.remove_at = Some(tcb.remove_at.map_or(t + 2000, |at| at.min(t + 2000)));
            }
        }
        if tcb.rtx_at.is_some_and(|at| t >= at) {
            retransmit(n, &mut tcb);
        }
        if tcb.unacked > 0 {
            send_ack(n, &mut tcb);
        }
        n.tcp.insert(id, tcb);
    }
}

fn retransmit(n: &mut Inet, tcb: &mut Tcb) {
    tcb.tries += 1;
    let limit = if tcb.state == TcpState::SynSent { 6 } else { 12 };
    if tcb.tries > limit {
        tcb.state = TcpState::Closed;
        tcb.error = Some(NetError::TimedOut);
        tcb.rtx_at = None;
        return;
    }
    tcb.rto = (tcb.rto * 2).min(60_000);
    tcb.timing = None;
    if tcb.state == TcpState::SynSent {
        let syn = segment(tcb, tcb.iss, 0x02, &[], true);
        let _ = send_ip(n, tcb.remote_ip, 6, &syn);
        tcb.rtx_at = Some(now() + tcb.rto);
        return;
    }
    // Go back to the oldest unacknowledged byte, one segment at a time.
    tcb.cwnd = tcb.mss;
    tcb.snd_nxt = tcb.snd_una;
    tcb.fin_sent = false;
    tcb.rtx_at = None;
    output(n, tcb, true);
}

// ---- TCP -----------------------------------------------------------------------------------

impl Tcb {
    /// The most it may hold unread: without window scaling a header can't say more than 64 KB.
    fn window(&self) -> usize {
        if self.scale.is_some() || self.state == TcpState::SynSent { RCV_WINDOW } else { 65535 }
    }

    fn room(&self) -> usize {
        self.window().saturating_sub(self.rcvbuf.len())
    }

    /// Received in order: `d` goes to the program.
    fn take(&mut self, d: &[u8]) {
        let n = d.len().min(self.room());
        self.rcvbuf.extend(&d[..n]);
        self.rcv_nxt = self.rcv_nxt.wrapping_add(n as u32);
        self.rcv_total += n as u64;
    }

    /// Up to three stretches that came out of order, the newest first (SACK, RFC 2018).
    fn blocks(&self) -> Vec<(u32, u32)> {
        let mut all: Vec<(u64, u64)> = Vec::new();
        for (&at, d) in &self.ooo {
            let end = at + d.len() as u64;
            match all.last_mut() {
                Some(b) if at <= b.1 => b.1 = b.1.max(end),
                _ => all.push((at, end)),
            }
        }
        if let Some(i) = all.iter().position(|b| (b.0..b.1).contains(&self.ooo_last)) {
            let newest = all.remove(i);
            all.insert(0, newest);
        }
        let seq = |at: u64| self.rcv_nxt.wrapping_add(at.wrapping_sub(self.rcv_total) as u32);
        all.into_iter().take(3).map(|(a, b)| (seq(a), seq(b))).collect()
    }
}

/// A TCP segment (header + data) with the checksum filled in.
fn segment(tcb: &Tcb, seq: u32, flags: u8, data: &[u8], syn_opts: bool) -> Vec<u8> {
    let mut opts: Vec<u8> = Vec::new();
    if syn_opts {
        opts.extend_from_slice(&[2, 4]);
        opts.extend_from_slice(&(MSS as u16).to_be_bytes());
        opts.extend_from_slice(&[1, 1, 4, 2, 1, 3, 3, WINDOW_SHIFT]); // SACK, window scaling
    } else if tcb.sack && data.is_empty() && flags & 0x10 != 0 && !tcb.ooo.is_empty() {
        let b = tcb.blocks();
        opts.extend_from_slice(&[1, 1, 5, 2 + 8 * b.len() as u8]);
        for (from, to) in b {
            opts.extend_from_slice(&from.to_be_bytes());
            opts.extend_from_slice(&to.to_be_bytes());
        }
    }
    let hlen = 20 + opts.len();
    let mut s = Vec::with_capacity(hlen + data.len());
    s.extend_from_slice(&tcb.local_port.to_be_bytes());
    s.extend_from_slice(&tcb.remote_port.to_be_bytes());
    s.extend_from_slice(&seq.to_be_bytes());
    let ack = if flags & 0x10 != 0 { tcb.rcv_nxt } else { 0 };
    s.extend_from_slice(&ack.to_be_bytes());
    s.push(((hlen / 4) as u8) << 4);
    s.push(flags);
    // (A SYN's own window is never scaled.)
    let shift = if syn_opts { 0 } else { tcb.scale.map_or(0, |s| s.0) };
    let wnd = (tcb.room() >> shift).min(65535) as u16;
    s.extend_from_slice(&wnd.to_be_bytes());
    s.extend_from_slice(&[0, 0, 0, 0]);
    s.extend_from_slice(&opts);
    s.extend_from_slice(data);
    let c = pseudo_sum(tcb.local_ip, tcb.remote_ip, 6, &s);
    s[16..18].copy_from_slice(&c.to_be_bytes());
    s
}

fn send_ack(n: &mut Inet, tcb: &mut Tcb) {
    let s = segment(tcb, tcb.snd_nxt, 0x10, &[], false);
    tcb.last_adv = tcb.room();
    tcb.unacked = 0;
    let _ = send_ip(n, tcb.remote_ip, 6, &s);
}

/// Send what the windows allow: new data, then our FIN once all data is out.
/// `one`: send at most one segment (after a timeout).
fn output(n: &mut Inet, tcb: &mut Tcb, one: bool) {
    if !matches!(tcb.state, TcpState::Established | TcpState::CloseWait | TcpState::FinWait1 | TcpState::Closing | TcpState::LastAck) {
        return;
    }
    let mut sent_any = false;
    loop {
        let in_flight = tcb.snd_nxt.wrapping_sub(tcb.snd_una) as usize;
        let data_len = tcb.sndbuf.len();
        let window = (tcb.snd_wnd as usize).min(tcb.cwnd);
        let offset = in_flight.min(data_len);
        let mut room = window.saturating_sub(in_flight);
        // Zero window: probe with one byte after a timeout.
        if room == 0 && one && !sent_any && offset < data_len {
            room = 1;
        }
        if offset < data_len && room > 0 {
            let len = (data_len - offset).min(room).min(tcb.mss);
            let data: Vec<u8> = tcb.sndbuf.range(offset..offset + len).copied().collect();
            let push = if offset + len == data_len { 0x08 } else { 0 };
            let s = segment(tcb, tcb.snd_nxt, 0x10 | push, &data, false);
            if tcb.timing.is_none() {
                tcb.timing = Some((tcb.snd_nxt.wrapping_add(len as u32), now()));
            }
            tcb.snd_nxt = tcb.snd_nxt.wrapping_add(len as u32);
            let _ = send_ip(n, tcb.remote_ip, 6, &s);
            sent_any = true;
        } else if offset == data_len && tcb.fin_queued && !tcb.fin_sent {
            let s = segment(tcb, tcb.snd_nxt, 0x11, &[], false);
            tcb.snd_nxt = tcb.snd_nxt.wrapping_add(1);
            tcb.fin_sent = true;
            let _ = send_ip(n, tcb.remote_ip, 6, &s);
            sent_any = true;
        } else {
            break;
        }
        if one {
            break;
        }
    }
    if sent_any {
        tcb.last_adv = tcb.room();
        tcb.unacked = 0; // (each carries an ACK)
        if tcb.rtx_at.is_none() {
            tcb.rtx_at = Some(now() + tcb.rto);
        }
    }
}

fn send_reset(n: &mut Inet, src: [u8; 4], dst: [u8; 4], sport: u16, dport: u16, seq: u32, ack: Option<u32>) {
    let mut s = Vec::with_capacity(20);
    s.extend_from_slice(&dport.to_be_bytes());
    s.extend_from_slice(&sport.to_be_bytes());
    s.extend_from_slice(&seq.to_be_bytes());
    s.extend_from_slice(&ack.unwrap_or(0).to_be_bytes());
    s.push(5 << 4);
    s.push(if ack.is_some() { 0x14 } else { 0x04 });
    s.extend_from_slice(&[0, 0, 0, 0, 0, 0]);
    let c = pseudo_sum(dst, src, 6, &s);
    s[16..18].copy_from_slice(&c.to_be_bytes());
    n.stats[3] += 1;
    let _ = send_ip(n, src, 6, &s);
}

fn tcp_input(n: &mut Inet, src: [u8; 4], dst: [u8; 4], s: &[u8]) {
    if s.len() < 20 {
        return;
    }
    if pseudo_sum(src, dst, 6, s) != 0 {
        n.stats[2] += 1;
        return;
    }
    let sport = u16::from_be_bytes([s[0], s[1]]);
    let dport = u16::from_be_bytes([s[2], s[3]]);
    let seq = u32::from_be_bytes(s[4..8].try_into().unwrap());
    let ack = u32::from_be_bytes(s[8..12].try_into().unwrap());
    let off = ((s[12] >> 4) as usize * 4).clamp(20, s.len());
    let flags = s[13];
    let wnd = u16::from_be_bytes([s[14], s[15]]) as u32;
    let data = &s[off..];
    let (fin, syn, rst, has_ack) = (flags & 1 != 0, flags & 2 != 0, flags & 4 != 0, flags & 0x10 != 0);
    let id = n.tcp.iter().find(|(_, t)| t.local_port == dport && t.remote_port == sport && t.remote_ip == src && t.state != TcpState::Closed).map(|(id, _)| *id);
    ARRIVED.store(true, Relaxed);
    let Some(id) = id else {
        // No such connection (and we never listen): refuse, unless it's a reset.
        if syn && !has_ack {
            crate::firewall::inbound_refused(src, dport, true);
        }
        // Stealth: no answer at all, so a scan can't even tell this device is there.
        if !rst && !crate::firewall::stealth() {
            let len = data.len() as u32 + syn as u32 + fin as u32;
            if has_ack {
                send_reset(n, src, dst, sport, dport, ack, None);
            } else {
                send_reset(n, src, dst, sport, dport, 0, Some(seq.wrapping_add(len)));
            }
        }
        return;
    };
    let mut tcb = n.tcp.remove(&id).unwrap();
    tcp_segment(n, &mut tcb, seq, ack, flags, wnd, data, s, off);
    n.tcp.insert(id, tcb);
}

#[allow(clippy::too_many_arguments)]
fn tcp_segment(n: &mut Inet, tcb: &mut Tcb, seq: u32, ack: u32, flags: u8, wnd: u32, data: &[u8], s: &[u8], off: usize) {
    let (fin, syn, rst, has_ack) = (flags & 1 != 0, flags & 2 != 0, flags & 4 != 0, flags & 0x10 != 0);
    if tcb.state == TcpState::SynSent {
        if has_ack && ack != tcb.iss.wrapping_add(1) {
            if !rst {
                send_reset(n, tcb.remote_ip, tcb.local_ip, tcb.remote_port, tcb.local_port, ack, None);
            }
            return;
        }
        if rst {
            if has_ack {
                tcb.state = TcpState::Closed;
                tcb.error = Some(NetError::Refused);
                tcb.rtx_at = None;
            }
            return;
        }
        if syn && has_ack {
            // Its largest segment, and whether it has window scaling and SACK too.
            let mut o = &s[20..off];
            while !o.is_empty() {
                match o[0] {
                    0 => break,
                    1 => o = &o[1..],
                    k => {
                        let l = (*o.get(1).unwrap_or(&2) as usize).max(2);
                        if k == 2 && l == 4 && o.len() >= 4 {
                            tcb.mss = (u16::from_be_bytes([o[2], o[3]]) as usize).clamp(536, MSS);
                        }
                        if k == 3 && l == 3 && o.len() >= 3 {
                            tcb.scale = Some((WINDOW_SHIFT, o[2].min(14)));
                        }
                        if k == 4 {
                            tcb.sack = true;
                        }
                        o = o.get(l..).unwrap_or(&[]);
                    }
                }
            }
            tcb.rcv_nxt = seq.wrapping_add(1);
            tcb.snd_una = ack;
            tcb.snd_wnd = wnd;
            tcb.state = TcpState::Established;
            tcb.rtx_at = None;
            tcb.tries = 0;
            tcb.rto = 1000;
            tcb.cwnd = 10 * tcb.mss;
            send_ack(n, tcb);
            output(n, tcb, false);
        }
        return;
    }

    let wnd = wnd << tcb.scale.map_or(0, |s| s.1);

    // Is the segment in our receive window at all?
    let seg_len = data.len() as u32 + syn as u32 + fin as u32;
    let space = tcb.room() as u32;
    let end = seq.wrapping_add(seg_len);
    let acceptable = if seg_len == 0 {
        le(tcb.rcv_nxt, seq) && lt(seq, tcb.rcv_nxt.wrapping_add(space.max(1))) || seq == tcb.rcv_nxt
    } else {
        lt(tcb.rcv_nxt.wrapping_sub(1), end) && lt(seq, tcb.rcv_nxt.wrapping_add(space.max(1)))
    };
    if !acceptable {
        if !rst {
            send_ack(n, tcb);
        }
        return;
    }
    if rst {
        tcb.state = TcpState::Closed;
        tcb.error = Some(if tcb.app_closed { NetError::Closed } else { NetError::Reset });
        tcb.rtx_at = None;
        return;
    }
    if syn {
        send_ack(n, tcb);
        return;
    }
    if !has_ack {
        return;
    }

    // Acknowledgement of what we sent.
    if lt(tcb.snd_una, ack) && le(ack, tcb.snd_nxt) {
        let mut acked = ack.wrapping_sub(tcb.snd_una) as usize;
        let fin_acked = tcb.fin_sent && ack == tcb.snd_nxt;
        if fin_acked {
            acked -= 1;
        }
        let acked = acked.min(tcb.sndbuf.len());
        tcb.sndbuf.drain(..acked);
        tcb.snd_una = ack;
        tcb.tries = 0;
        tcb.dup_acks = 0;
        if let Some((at, sent)) = tcb.timing {
            if le(at, ack) {
                let r = now() - sent;
                if tcb.srtt == 0 {
                    tcb.srtt = r;
                    tcb.rttvar = r / 2;
                } else {
                    tcb.rttvar = (3 * tcb.rttvar + r.abs_diff(tcb.srtt)) / 4;
                    tcb.srtt = (7 * tcb.srtt + r) / 8;
                }
                tcb.rto = (tcb.srtt + 4 * tcb.rttvar).clamp(200, 60_000);
                tcb.timing = None;
            }
        }
        tcb.cwnd = (tcb.cwnd + tcb.mss).min(1024 * 1024);
        tcb.rtx_at = if tcb.snd_una == tcb.snd_nxt { None } else { Some(now() + tcb.rto) };
        if fin_acked {
            tcb.state = match tcb.state {
                TcpState::FinWait1 => TcpState::FinWait2,
                TcpState::Closing => TcpState::TimeWait,
                TcpState::LastAck => TcpState::Closed,
                s => s,
            };
        }
    } else if ack == tcb.snd_una && data.is_empty() && !fin && tcb.snd_una != tcb.snd_nxt && wnd == tcb.snd_wnd {
        tcb.dup_acks += 1;
        if tcb.dup_acks == 3 {
            // Fast retransmit of the first missing segment.
            tcb.cwnd = (tcb.cwnd / 2).max(2 * tcb.mss);
            let len = tcb.sndbuf.len().min(tcb.mss);
            if len > 0 {
                let d: Vec<u8> = tcb.sndbuf.range(..len).copied().collect();
                let seg = segment(tcb, tcb.snd_una, 0x10, &d, false);
                let _ = send_ip(n, tcb.remote_ip, 6, &seg);
                tcb.timing = None;
            }
        }
    }
    if le(tcb.snd_una, ack) {
        tcb.snd_wnd = wnd;
    }

    // Data.
    let mut need_ack = false;
    if !data.is_empty() && matches!(tcb.state, TcpState::Established | TcpState::FinWait1 | TcpState::FinWait2) {
        let mut seq = seq;
        let mut data = data;
        if lt(seq, tcb.rcv_nxt) {
            let skip = tcb.rcv_nxt.wrapping_sub(seq) as usize;
            data = &data[skip.min(data.len())..];
            seq = tcb.rcv_nxt;
        }
        if seq == tcb.rcv_nxt {
            // (While a piece is missing, each one is told at once.)
            tcb.unacked += if tcb.ooo.is_empty() { 1 } else { ACK_EVERY };
            tcb.take(data);
            // Anything held back that now fits on.
            while let Some(e) = tcb.ooo.first_entry().filter(|e| *e.key() <= tcb.rcv_total) {
                let (at, d) = e.remove_entry();
                let skip = (tcb.rcv_total - at) as usize;
                if skip < d.len() {
                    tcb.take(&d[skip..]);
                }
            }
        } else {
            tcb.unacked += ACK_EVERY;
            let at = tcb.rcv_total + seq.wrapping_sub(tcb.rcv_nxt) as u64;
            tcb.ooo_last = at;
            if tcb.ooo.len() < OOO_MOST && tcb.ooo.get(&at).is_none_or(|d| d.len() < data.len()) {
                tcb.ooo.insert(at, data.to_vec());
            }
        }
        // The rest get theirs from `outgoing`, when the adapter has given us all it had.
        need_ack = tcb.unacked >= ACK_EVERY;
    }
    // Their FIN, once everything before it has arrived.
    if fin && seq.wrapping_add(data.len() as u32) == tcb.rcv_nxt && !tcb.rcv_fin {
        tcb.rcv_nxt = tcb.rcv_nxt.wrapping_add(1);
        tcb.rcv_fin = true;
        need_ack = true;
        tcb.state = match tcb.state {
            TcpState::Established => TcpState::CloseWait,
            TcpState::FinWait1 => TcpState::Closing,
            TcpState::FinWait2 => TcpState::TimeWait,
            s => s,
        };
    }
    if need_ack {
        send_ack(n, tcb);
    }
    output(n, tcb, false);
}

fn new_port(n: &mut Inet) -> u16 {
    if n.next_port == 0 {
        n.next_port = 49152 + (time::rdtsc() % 8192) as u16;
    }
    loop {
        n.next_port = if n.next_port >= 65000 { 49152 } else { n.next_port + 1 };
        let p = n.next_port;
        if !n.tcp.values().any(|t| t.local_port == p) && !n.udp.values().any(|u| u.port == p) {
            return p;
        }
    }
}

/// Start connecting to `ip:port`. Returns at once; see `tcp_state`.
pub fn tcp_connect(ip: [u8; 4], port: u16) -> Result<u64, NetError> {
    let mut n = INET.lock();
    let local_ip = source_for(&n, ip).ok_or(NetError::NoNetwork)?;
    let local_port = new_port(&mut n);
    let iss = (time::rdtsc() >> 4) as u32 ^ (local_port as u32) << 16;
    let mut tcb = Tcb {
        local_ip,
        local_port,
        remote_ip: ip,
        remote_port: port,
        state: TcpState::SynSent,
        error: None,
        iss,
        snd_una: iss,
        snd_nxt: iss.wrapping_add(1),
        snd_wnd: 0,
        cwnd: 10 * MSS,
        mss: MSS,
        sndbuf: VecDeque::new(),
        fin_queued: false,
        fin_sent: false,
        rcv_nxt: 0,
        rcvbuf: VecDeque::new(),
        rcv_total: 0,
        ooo: BTreeMap::new(),
        ooo_last: 0,
        sack: false,
        scale: None,
        unacked: 0,
        rcv_fin: false,
        last_adv: RCV_WINDOW,
        rtx_at: Some(now() + 1000),
        rto: 1000,
        tries: 0,
        srtt: 0,
        rttvar: 0,
        timing: None,
        dup_acks: 0,
        app_closed: false,
        remove_at: None,
        tx: 0,
        rx: 0,
        started: now(),
    };
    let syn = segment(&tcb, iss, 0x02, &[], true);
    send_ip(&mut n, ip, 6, &syn)?;
    tcb.snd_nxt = iss.wrapping_add(1);
    let id = n.next_id;
    n.next_id += 1;
    n.tcp.insert(id, tcb);
    Ok(id)
}

/// Every TCP connection: (id, remote ip, remote port, state, bytes sent, received,
/// seconds open), for the firewall's connection list.
pub fn tcp_list() -> Vec<(u64, [u8; 4], u16, TcpState, u64, u64, u32)> {
    let n = INET.lock();
    let t = now();
    n.tcp.iter().map(|(id, c)| (*id, c.remote_ip, c.remote_port, c.state, c.tx, c.rx, (t.saturating_sub(c.started) / 1000) as u32)).collect()
}

/// (state, error) of a connection.
pub fn tcp_state(id: u64) -> Option<(TcpState, Option<NetError>)> {
    INET.lock().tcp.get(&id).map(|t| (t.state, t.error))
}

/// Queue data to send; returns how much was taken (0 = buffer full: try later).
pub fn tcp_send(id: u64, data: &[u8]) -> Result<usize, NetError> {
    let mut n = INET.lock();
    let mut tcb = n.tcp.remove(&id).ok_or(NetError::NotConnected)?;
    let r = match tcb.state {
        TcpState::SynSent => Ok(0),
        TcpState::Established | TcpState::CloseWait if !tcb.fin_queued => {
            let take = data.len().min(SND_LIMIT.saturating_sub(tcb.sndbuf.len()));
            tcb.sndbuf.extend(&data[..take]);
            tcb.tx += take as u64;
            output(&mut n, &mut tcb, false);
            Ok(take)
        }
        _ => Err(tcb.error.unwrap_or(NetError::Closed)),
    };
    n.tcp.insert(id, tcb);
    r
}

/// Take received data (up to `max`). Ok(empty) = the other side finished sending;
/// Err(WouldBlock) = nothing yet.
pub fn tcp_recv(id: u64, max: usize, peek: bool) -> Result<Vec<u8>, NetError> {
    let mut n = INET.lock();
    let mut tcb = n.tcp.remove(&id).ok_or(NetError::NotConnected)?;
    let r = if !tcb.rcvbuf.is_empty() {
        let take = max.min(tcb.rcvbuf.len());
        let out: Vec<u8> = if peek { tcb.rcvbuf.range(..take).copied().collect() } else { tcb.rcvbuf.drain(..take).collect() };
        if !peek {
            tcb.rx += take as u64;
        }
        // Tell the sender about a window that opened up a lot.
        let half = tcb.window() / 2;
        if !peek && tcb.last_adv < half && tcb.room() >= half && !tcb.rcv_fin {
            send_ack(&mut n, &mut tcb);
        }
        Ok(out)
    } else if tcb.rcv_fin {
        Ok(Vec::new())
    } else if let Some(e) = tcb.error {
        Err(e)
    } else if tcb.state == TcpState::Closed {
        Ok(Vec::new())
    } else {
        Err(NetError::WouldBlock)
    };
    n.tcp.insert(id, tcb);
    r
}

/// Bytes ready to read.
pub fn tcp_available(id: u64) -> usize {
    INET.lock().tcp.get(&id).map_or(0, |t| t.rcvbuf.len())
}

/// Whether a read would not wait (data, end of data, or an error).
pub fn tcp_readable(id: u64) -> bool {
    INET.lock().tcp.get(&id).is_none_or(|t| !t.rcvbuf.is_empty() || t.rcv_fin || t.state == TcpState::Closed)
}

/// Whether a send would not wait.
pub fn tcp_writable(id: u64) -> bool {
    INET.lock().tcp.get(&id).is_none_or(|t| t.state != TcpState::SynSent && t.sndbuf.len() < SND_LIMIT)
}

/// No more sending from us (FIN after the queued data).
pub fn tcp_shutdown(id: u64) {
    let mut n = INET.lock();
    let Some(mut tcb) = n.tcp.remove(&id) else { return };
    if !tcb.fin_queued {
        match tcb.state {
            TcpState::Established => {
                tcb.fin_queued = true;
                tcb.state = TcpState::FinWait1;
            }
            TcpState::CloseWait => {
                tcb.fin_queued = true;
                tcb.state = TcpState::LastAck;
            }
            _ => {}
        }
        output(&mut n, &mut tcb, false);
    }
    n.tcp.insert(id, tcb);
}

/// The app is done with the connection: finish it politely in the background (or
/// reset it if unread data is left, as Windows does).
pub fn tcp_close(id: u64) {
    let unread = INET.lock().tcp.get(&id).is_some_and(|t| !t.rcvbuf.is_empty());
    if unread {
        tcp_abort(id);
        return;
    }
    tcp_shutdown(id);
    let mut n = INET.lock();
    if let Some(t) = n.tcp.get_mut(&id) {
        t.app_closed = true;
        if t.state == TcpState::SynSent {
            t.state = TcpState::Closed;
        }
        // Don't linger forever on a peer that never answers.
        t.remove_at.get_or_insert(now() + 30_000);
    }
}

/// Drop the connection at once with a reset.
pub fn tcp_abort(id: u64) {
    let mut n = INET.lock();
    let Some(t) = n.tcp.remove(&id) else { return };
    if !matches!(t.state, TcpState::Closed | TcpState::SynSent | TcpState::TimeWait) {
        let (ri, li, rp, lp, nxt, rn) = (t.remote_ip, t.local_ip, t.remote_port, t.local_port, t.snd_nxt, t.rcv_nxt);
        send_reset(&mut n, ri, li, rp, lp, nxt, Some(rn));
    }
}

/// (local ip, local port, remote ip, remote port).
pub fn tcp_addresses(id: u64) -> Option<([u8; 4], u16, [u8; 4], u16)> {
    INET.lock().tcp.get(&id).map(|t| (t.local_ip, t.local_port, t.remote_ip, t.remote_port))
}

// ---- UDP -----------------------------------------------------------------------------------

fn udp_input(n: &mut Inet, src: [u8; 4], to_me: bool, u: &[u8]) {
    if u.len() < 8 {
        return;
    }
    let sport = u16::from_be_bytes([u[0], u[1]]);
    let dport = u16::from_be_bytes([u[2], u[3]]);
    let len = (u16::from_be_bytes([u[4], u[5]]) as usize).clamp(8, u.len());
    if let Some(s) = n.udp.values_mut().find(|s| s.port == dport) {
        ARRIVED.store(true, Relaxed);
        if s.queue.len() < UDP_QUEUE {
            s.queue.push_back((src, sport, u[8..len].to_vec()));
        }
    } else if to_me {
        // Nothing asked for it (broadcasts aren't counted): the firewall drops it.
        crate::firewall::inbound_refused(src, dport, false);
    }
}

/// A UDP socket on `port` (0 = any free port).
pub fn udp_open(port: u16) -> Result<u64, NetError> {
    let mut n = INET.lock();
    let port = if port == 0 { new_port(&mut n) } else { port };
    if n.udp.values().any(|s| s.port == port) || matches!(port, 67 | 68 | 6666 | 6667 | 50069) {
        return Err(NetError::InvalidArgument);
    }
    let id = n.next_id;
    n.next_id += 1;
    n.udp.insert(id, UdpSock { port, queue: VecDeque::new() });
    Ok(id)
}

pub fn udp_port(id: u64) -> Option<u16> {
    INET.lock().udp.get(&id).map(|s| s.port)
}

pub fn udp_send(id: u64, ip: [u8; 4], port: u16, data: &[u8]) -> Result<(), NetError> {
    if data.len() > 1472 {
        return Err(NetError::InvalidArgument);
    }
    let mut n = INET.lock();
    let sport = n.udp.get(&id).ok_or(NetError::NotConnected)?.port;
    let src = source_for(&n, ip).ok_or(NetError::NoNetwork)?;
    let mut u = Vec::with_capacity(8 + data.len());
    u.extend_from_slice(&sport.to_be_bytes());
    u.extend_from_slice(&port.to_be_bytes());
    u.extend_from_slice(&((8 + data.len()) as u16).to_be_bytes());
    u.extend_from_slice(&[0, 0]);
    u.extend_from_slice(data);
    let mut c = pseudo_sum(src, ip, 17, &u);
    if c == 0 {
        c = 0xFFFF;
    }
    u[6..8].copy_from_slice(&c.to_be_bytes());
    send_ip(&mut n, ip, 17, &u)
}

/// (source ip, source port, data), if one has arrived.
pub fn udp_recv(id: u64, peek: bool) -> Option<([u8; 4], u16, Vec<u8>)> {
    let mut n = INET.lock();
    let q = &mut n.udp.get_mut(&id)?.queue;
    if peek { q.front().cloned() } else { q.pop_front() }
}

pub fn udp_readable(id: u64) -> bool {
    INET.lock().udp.get(&id).is_none_or(|s| !s.queue.is_empty())
}

pub fn udp_close(id: u64) {
    INET.lock().udp.remove(&id);
}

// ---- DNS -----------------------------------------------------------------------------------

/// Parse a dotted IPv4 address.
pub fn parse_ip(s: &str) -> Option<[u8; 4]> {
    let mut out = [0u8; 4];
    let mut parts = s.split('.');
    for o in out.iter_mut() {
        *o = parts.next()?.parse().ok()?;
    }
    parts.next().is_none().then_some(out)
}

fn dns_query(id: u16, name: &str) -> Vec<u8> {
    let mut q = Vec::new();
    q.extend_from_slice(&id.to_be_bytes());
    q.extend_from_slice(&[0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 0]); // recursion desired, 1 question
    for label in name.trim_end_matches('.').split('.') {
        q.push(label.len() as u8);
        q.extend_from_slice(label.as_bytes());
    }
    q.extend_from_slice(&[0, 0, 1, 0, 1]); // type A, class IN
    q
}

fn skip_name(p: &[u8], mut i: usize) -> Option<usize> {
    loop {
        let l = *p.get(i)? as usize;
        if l == 0 {
            return Some(i + 1);
        }
        if l & 0xC0 == 0xC0 {
            return Some(i + 2);
        }
        i += 1 + l;
    }
}

/// (addresses, ttl seconds), or the DNS error code.
fn dns_parse(p: &[u8], id: u16) -> Option<Result<(Vec<[u8; 4]>, u32), u8>> {
    if p.len() < 12 || u16::from_be_bytes([p[0], p[1]]) != id || p[2] & 0x80 == 0 {
        return None;
    }
    let rcode = p[3] & 0xF;
    if rcode != 0 {
        return Some(Err(rcode));
    }
    let qd = u16::from_be_bytes([p[4], p[5]]);
    let an = u16::from_be_bytes([p[6], p[7]]);
    let mut i = 12;
    for _ in 0..qd {
        i = skip_name(p, i)? + 4;
    }
    let mut out = Vec::new();
    let mut ttl = u32::MAX;
    for _ in 0..an {
        i = skip_name(p, i)?;
        let h = p.get(i..i + 10)?;
        let (kind, class) = (u16::from_be_bytes([h[0], h[1]]), u16::from_be_bytes([h[2], h[3]]));
        let t = u32::from_be_bytes(h[4..8].try_into().unwrap());
        let len = u16::from_be_bytes([h[8], h[9]]) as usize;
        let data = p.get(i + 10..i + 10 + len)?;
        if kind == 1 && class == 1 && len == 4 {
            out.push([data[0], data[1], data[2], data[3]]);
            ttl = ttl.min(t);
        }
        i += 10 + len;
    }
    Some(Ok((out, ttl.min(3600))))
}

/// Look up a host name's IPv4 addresses (waits up to ~6 s). `check` is called while
/// waiting (apps use it to end the wait when the app is being stopped).
pub fn resolve(name: &str, check: &dyn Fn()) -> Result<Vec<[u8; 4]>, NetError> {
    let name = name.trim().trim_end_matches('.');
    if let Some(ip) = parse_ip(name) {
        return Ok(vec![ip]);
    }
    if name.eq_ignore_ascii_case("localhost") {
        return Ok(vec![[127, 0, 0, 1]]);
    }
    if name.is_empty() || name.len() > 253 || name.split('.').any(|l| l.is_empty() || l.len() > 63) {
        return Err(NetError::InvalidArgument);
    }
    let key = name.to_ascii_lowercase();
    // Trackers don't resolve, for anyone (firewall.rs).
    if crate::firewall::tracker(&key) {
        return Err(NetError::NotFound);
    }
    if let Some((ips, until)) = INET.lock().dns_cache.get(&key) {
        if now() < *until {
            return Ok(ips.clone());
        }
    }
    let server = {
        let n = INET.lock();
        let mut s = [0u8; 4];
        for i in [Iface::Wifi, Iface::Usb] {
            let c = &n.ifs[i as usize];
            if c.up && c.dns != [0; 4] {
                s = c.dns;
                break;
            }
        }
        s
    };
    if server == [0; 4] {
        return Err(NetError::NoNetwork);
    }
    let sock = udp_open(0)?;
    let id = (time::rdtsc() as u16) | 1;
    let query = dns_query(id, &key);
    let mut result = Err(NetError::TimedOut);
    'tries: for _ in 0..3 {
        if let Err(e) = udp_send(sock, server, 53, &query) {
            result = Err(e);
            break;
        }
        let deadline = now() + 2000;
        while now() < deadline {
            while let Some((from, port, p)) = udp_recv(sock, false) {
                if from != server || port != 53 {
                    continue;
                }
                match dns_parse(&p, id) {
                    Some(Ok((mut ips, ttl))) if !ips.is_empty() => {
                        // Malware addresses and DNS rebinding (firewall.rs).
                        if !crate::firewall::answer_ok(&key, &mut ips) {
                            result = Err(NetError::NotFound);
                            break 'tries;
                        }
                        INET.lock().dns_cache.insert(key.clone(), (ips.clone(), now() + ttl as u64 * 1000));
                        crate::firewall::resolved(&key, &ips);
                        result = Ok(ips);
                        break 'tries;
                    }
                    Some(_) => {
                        result = Err(NetError::NotFound);
                        break 'tries;
                    }
                    None => {}
                }
            }
            check();
            if crate::term::interrupted() {
                break 'tries;
            }
            sched::sleep_ms(5);
        }
    }
    udp_close(sock);
    result
}

// ---- Shell command -------------------------------------------------------------------------

/// `inet` shell command: status, `inet dns NAME`, `inet get HOST[:PORT] [PATH]`.
pub fn command(args: &str) {
    let mut words = args.split_whitespace();
    match words.next() {
        Some("dns") => {
            let name = words.next().unwrap_or("example.com");
            let t = now();
            match resolve(name, &|| {}) {
                Ok(ips) => {
                    let list: Vec<String> = ips.iter().map(ip_str).collect();
                    crate::println!("{name}: {} ({} ms)", list.join(", "), now() - t);
                }
                Err(_) if crate::term::interrupted() => {}
                Err(e) => crate::println!("{name}: {e:?}"),
            }
        }
        Some("get") => {
            let target = words.next().unwrap_or("example.com");
            let path = words.next().unwrap_or("/");
            let (host, port) = match target.rsplit_once(':') {
                Some((h, p)) => (h, p.parse().unwrap_or(80)),
                None => (target, 80),
            };
            http_get(host, port, path);
        }
        _ => {
            let n = INET.lock();
            for (name, c) in [("USB Ethernet", &n.ifs[0]), ("Wi-Fi", &n.ifs[1])] {
                if c.up {
                    crate::println!("{name}: {} mask {} router {} DNS {}", ip_str(&c.ip), ip_str(&c.mask), ip_str(&c.router), ip_str(&c.dns));
                } else {
                    crate::println!("{name}: not connected");
                }
            }
            crate::println!(
                "TCP connections {}, UDP sockets {}, packets in {} out {}, bad checksums {}, resets sent {}",
                n.tcp.len(),
                n.udp.len(),
                n.stats[0],
                n.stats[1],
                n.stats[2],
                n.stats[3]
            );
            for t in n.tcp.values() {
                crate::println!("  {}:{} -> {}:{} {:?}", ip_str(&t.local_ip), t.local_port, ip_str(&t.remote_ip), t.remote_port, t.state);
            }
        }
    }
}

fn http_get(host: &str, port: u16, path: &str) {
    let t0 = now();
    let ips = match resolve(host, &|| {}) {
        Ok(i) => i,
        Err(_) if crate::term::interrupted() => return,
        Err(e) => {
            crate::println!("can't find {host}: {e:?}");
            return;
        }
    };
    let id = match tcp_connect(ips[0], port) {
        Ok(id) => id,
        Err(e) => {
            crate::println!("can't connect: {e:?}");
            return;
        }
    };
    loop {
        if crate::term::interrupted() {
            tcp_abort(id);
            return;
        }
        match tcp_state(id) {
            Some((TcpState::SynSent, _)) => sched::sleep_ms(5),
            Some((TcpState::Established, _)) => break,
            other => {
                crate::println!("connect to {}:{port} failed: {:?}", ip_str(&ips[0]), other.and_then(|o| o.1));
                tcp_abort(id);
                return;
            }
        }
    }
    let t1 = now();
    let req = format!("GET {path} HTTP/1.1\r\nHost: {host}\r\nUser-Agent: ZarusOS\r\nConnection: close\r\n\r\n");
    let _ = tcp_send(id, req.as_bytes());
    let mut got = Vec::new();
    let deadline = now() + 20_000;
    loop {
        if crate::term::interrupted() {
            tcp_abort(id);
            return;
        }
        match tcp_recv(id, 65536, false) {
            Ok(d) if d.is_empty() => break,
            Ok(d) => got.extend_from_slice(&d),
            Err(NetError::WouldBlock) if now() < deadline => sched::sleep_ms(5),
            Err(e) => {
                crate::println!("receive stopped: {e:?}");
                break;
            }
        }
    }
    tcp_close(id);
    let first = got.split(|&b| b == b'\n').next().unwrap_or(&[]);
    crate::println!(
        "{} -> {}: {} bytes, connect {} ms, total {} ms",
        host,
        String::from_utf8_lossy(first).trim(),
        got.len(),
        t1 - t0,
        now() - t0
    );
}

/// Ask who has `ip` on `iface` (ARP) and wait up to `ms` for the answer: is a neighbour
/// (the router) there? An address already known is asked again.
pub fn probe_neighbour(iface: Iface, ip: [u8; 4], ms: u64) -> bool {
    {
        let mut n = INET.lock();
        if !n.ifs[iface as usize].up || ip == [0; 4] {
            return false;
        }
        n.arp.remove(&ip);
        n.arp_asked.remove(&ip);
        arp_request(&mut n, iface, ip);
    }
    let end = now() + ms;
    while now() < end {
        if INET.lock().arp.contains_key(&ip) {
            return true;
        }
        sched::sleep_ms(10);
    }
    false
}
