//! Bluetooth speakers and headphones: the classic half of Bluetooth, beside the keyboard's
//! Low Energy link (bluetooth.rs), which keeps its own link, events and buffers.
//!
//! Pair with a speaker, remember it, connect, agree on the sound (AVDTP), and send it what
//! the mixer (sound.rs) plays, as SBC (sbc.rs). The speaker rests while nothing plays.
//! Its buttons and its own volume are in remote.rs, and what it can look up about us in sdp.rs.
//! One thread, "Bluetooth speaker", lives as long as a speaker is connected and does it all.

use super::*;
use super::remote::Remote;
use super::sbc::{self, Encoder};
use crate::sound;
use core::sync::atomic::AtomicU32;

/// The classic link, as the USB thread sees it (in [`Link`], under the USB lock).
#[derive(Default)]
pub(super) struct Classic {
    handle: Option<u16>,
    /// Events about classic links only, for the speaker's thread.
    events: VecDeque<Vec<u8>>,
    partial: Vec<u8>,
    /// Complete L2CAP packets: (channel, payload).
    packets: VecDeque<(u16, Vec<u8>)>,
    /// Packets the chip can still take, their most, and their size.
    credits: usize,
    max_credits: usize,
    mtu: usize,
    /// The chip has one set of buffers for both kinds of link: ours are the keyboard's.
    shared: bool,
    /// Sent and not reported as done yet.
    out: usize,
}

impl Classic {
    /// Is this event for the speaker's thread?
    pub(super) fn wants(&self, e: &[u8]) -> bool {
        match e[0] {
            0x03 | 0x04 | 0x06 | 0x12 | 0x16..=0x18 | 0x1B | 0x31..=0x36 => true,
            0x05 | 0x08 | 0x30 if e.len() >= 5 => self.handle == Some(u16::from_le_bytes([e[3], e[4]]) & 0x0FFF),
            _ => false,
        }
    }

    /// Take such an event; how many shared buffers it gave back.
    pub(super) fn event(&mut self, e: Vec<u8>) -> usize {
        let mut back = 0;
        match e[0] {
            // Connected: from now on packets may come, so before the thread sees the event.
            0x03 if e.len() >= 12 && e[2] == 0 && e[11] == 1 => {
                self.handle = Some(u16::from_le_bytes([e[3], e[4]]) & 0x0FFF);
                self.partial.clear();
                self.packets.clear();
                self.out = 0;
                self.credits = self.max_credits;
            }
            0x05 => {
                self.handle = None;
                self.partial.clear();
                self.packets.clear();
                if self.shared {
                    back = self.out;
                }
                self.out = 0;
            }
            _ => {}
        }
        // Somebody wants to connect, and no speaker's thread is there to answer.
        if e[0] == 0x04 && e.len() >= 8 && PHASE.load(Ordering::SeqCst) == OFF {
            *CALLER.lock() = e[2..8].try_into().ok();
            return back;
        }
        if self.events.len() >= 32 {
            self.events.pop_front();
        }
        self.events.push_back(e);
        back
    }

    /// `n` packets on `handle` have gone out. False: not our link, or its buffers are shared.
    pub(super) fn completed(&mut self, handle: u16, n: usize) -> bool {
        if self.handle != Some(handle) {
            return false;
        }
        self.out = self.out.saturating_sub(n);
        if !self.shared {
            self.credits = (self.credits + n).min(self.max_credits);
        }
        !self.shared
    }

    /// Buffers of the keyboard's that are in use by this link.
    pub(super) fn borrowed(&self) -> usize {
        if self.shared { self.out } else { 0 }
    }

    /// One ACL packet; false: not from this link.
    pub(super) fn receive(&mut self, handle: u16, goes_on: bool, data: &[u8]) -> bool {
        if self.handle != Some(handle) {
            return false;
        }
        if !goes_on {
            self.partial.clear();
        }
        self.partial.extend_from_slice(data);
        let p = &self.partial;
        if p.len() >= 4 {
            let total = 4 + u16::from_le_bytes([p[0], p[1]]) as usize;
            if p.len() >= total {
                if self.packets.len() >= 64 {
                    self.packets.pop_front();
                }
                self.packets.push_back((u16::from_le_bytes([p[2], p[3]]), p[4..total].to_vec()));
                self.partial.clear();
            }
        }
        true
    }
}

fn classic<R>(f: impl FnOnce(&mut Classic) -> R) -> Option<R> {
    xhci::with_usb(|u| u.bluetooth.as_mut().map(|b| f(&mut b.classic))).flatten()
}

// ---- What is remembered ----

const FILE: &[u8; 11] = b"BTSOUND BIN";
const MAGIC: &[u8; 8] = b"LZSPKR1\0";
const MOST: usize = 4;

#[derive(Clone)]
struct Saved {
    addr: [u8; 6],
    key: [u8; 16],
    name: String,
}

static SAVED: Mutex<Vec<Saved>> = Mutex::new(Vec::new());

fn to_bytes(list: &[Saved]) -> Vec<u8> {
    let mut o = MAGIC.to_vec();
    o.push(list.len() as u8);
    for s in list {
        o.extend_from_slice(&s.addr);
        o.extend_from_slice(&s.key);
        let name = &s.name.as_bytes()[..s.name.len().min(64)];
        o.push(name.len() as u8);
        o.extend_from_slice(name);
    }
    o
}

fn from_bytes(d: &[u8]) -> Option<Vec<Saved>> {
    let mut d = d.strip_prefix(MAGIC)?;
    let mut take = |n: usize| {
        let (a, b) = d.split_at_checked(n)?;
        d = b;
        Some(a)
    };
    let mut out = Vec::new();
    for _ in 0..take(1)?[0] {
        let addr = take(6)?.try_into().ok()?;
        let key = take(16)?.try_into().ok()?;
        let n = take(1)?[0] as usize;
        out.push(Saved { addr, key, name: String::from_utf8_lossy(take(n)?).into_owned() });
    }
    Some(out)
}

pub(super) fn load() {
    let read = || -> Result<Option<Vec<u8>>, String> {
        let (vol, _) = crate::fat::boot_volume()?;
        let Some(e) = vol.root_file(FILE)? else { return Ok(None) };
        vol.read_file(&e).map(Some)
    };
    match read() {
        Ok(Some(d)) => *SAVED.lock() = from_bytes(&d).unwrap_or_default(),
        Ok(None) => {}
        Err(e) => println!("bt: the saved speakers can't be read: {e}"),
    }
    let _ = sched::spawn_named("Bluetooth speakers", listen);
}

/// A device that wants to connect.
static CALLER: Mutex<Option<[u8; 6]>> = Mutex::new(None);
/// The person disconnected the speaker: it isn't let in again before they connect it, or
/// the next start.
static SENT_AWAY: AtomicBool = AtomicBool::new(false);
/// At the start the last speaker is called once the keyboard is there, or after this long.
const CALL_AFTER_MS: u64 = 40_000;

/// A paired speaker that is switched on calls the device it last played for. This thread
/// lets it: the chip listens for such calls while no speaker is connected.
fn listen() {
    let mut listens = false;
    let mut called = false;
    loop {
        sched::sleep_lazy(500, 512);
        let off = PHASE.load(Ordering::SeqCst) == OFF;
        called |= !off;
        let want = off && !SAVED.lock().is_empty() && !SENT_AWAY.load(Ordering::SeqCst);
        if want && !called && !crate::power::asleep() && (super::connected() || time::uptime_ms() > CALL_AFTER_MS) {
            called = true;
            let last = SAVED.lock().first().map(|s| s.addr);
            if let Some(a) = last {
                begin(a, How::Itself);
                continue;
            }
        }
        if want != listens && (!want || prepare().is_ok()) {
            // 2: devices that know our address may connect; nobody finds us in a scan.
            match must(0x0C1A, &[if want { 2 } else { 0 }], "the chip doesn't listen for speakers") {
                Ok(()) => listens = want,
                Err(e) => {
                    println!("bt: {e}");
                    sched::sleep_ms(30_000);
                }
            }
        }
        let Some(addr) = CALLER.lock().take() else { continue };
        if want && SAVED.lock().iter().any(|s| s.addr == addr) {
            begin(addr, How::Called);
        } else if off {
            let mut p = addr.to_vec();
            p.push(0x0F);
            let _ = command(0x040A, &p, 1000);
        }
    }
}

fn save() -> Result<(), String> {
    let list = SAVED.lock().clone();
    let (vol, _) = crate::fat::boot_volume()?;
    vol.write_root_file(FILE, &to_bytes(&list))
}

// ---- What the Bluetooth window shows ----

const OFF: u32 = 0;
const CONNECTING: u32 = 1;
const READY: u32 = 2;
static PHASE: AtomicU32 = AtomicU32::new(OFF);
/// Asked to disconnect.
static LEAVE: AtomicBool = AtomicBool::new(false);
static PLAYING: AtomicBool = AtomicBool::new(false);
/// The speaker being connected or connected, and what sound it takes.
static CURRENT: Mutex<([u8; 6], String)> = Mutex::new(([0; 6], String::new()));

#[derive(Clone)]
pub struct Speaker {
    pub addr: [u8; 6],
    pub name: String,
    pub connected: bool,
    pub connecting: bool,
    /// Sound is being sent to it.
    pub playing: bool,
    /// "SBC, 44.1 and 48 kHz", once connected.
    pub takes: String,
}

/// The paired speakers and headphones.
pub fn speakers() -> Vec<Speaker> {
    let (now, takes) = CURRENT.lock().clone();
    let phase = PHASE.load(Ordering::SeqCst);
    let list = SAVED.lock().clone();
    list.into_iter()
        .map(|s| {
            let it = s.addr == now;
            Speaker { addr: s.addr, name: s.name, connected: it && phase == READY, connecting: it && phase == CONNECTING, playing: it && phase == READY && PLAYING.load(Ordering::SeqCst), takes: if it { takes.clone() } else { String::new() } }
        })
        .collect()
}

fn parse_addr(t: &str) -> Option<[u8; 6]> {
    let mut a = [0; 6];
    let mut n = 0;
    for part in t.split(':') {
        *a.get_mut(5usize.checked_sub(n)?)? = u8::from_str_radix(part, 16).ok()?;
        n += 1;
    }
    (n == 6).then_some(a)
}

/// `bt speaker [pair|connect|forget ADDRESS | disconnect]`.
pub fn shell(args: &[&str]) {
    let addr = args.get(1).and_then(|t| parse_addr(t));
    match (args.first().copied(), addr) {
        (Some("pair"), Some(a)) => begin(a, How::Pair),
        (Some("connect"), Some(a)) => begin(a, How::Connect),
        (Some("disconnect"), _) => {
            SENT_AWAY.store(true, Ordering::SeqCst);
            LEAVE.store(true, Ordering::SeqCst);
        }
        (Some("forget"), Some(a)) => {
            if CURRENT.lock().0 == a {
                LEAVE.store(true, Ordering::SeqCst);
            }
            SAVED.lock().retain(|s| s.addr != a);
            match save() {
                Ok(()) => println!("Speaker forgotten."),
                Err(e) => println!("Speaker forgotten until the next start: {e}"),
            }
        }
        (None, _) => {
            let list = speakers();
            if list.is_empty() {
                println!("No Bluetooth speaker paired. bt scan lists what is near; then bt speaker pair ADDRESS");
            }
            for s in list {
                let state = if s.playing { "connected, playing" } else if s.connected { "connected" } else if s.connecting { "connecting" } else { "not connected" };
                println!("{}  {}  {state}{}{}", addr_str(&s.addr), s.name, if s.takes.is_empty() { "" } else { ", takes " }, s.takes);
            }
        }
        _ => println!("bt speaker pair ADDRESS | connect ADDRESS | disconnect | forget ADDRESS"),
    }
}

fn tell(text: &str) {
    crate::desktop::notify(None, "Bluetooth", text);
}

/// How a connection begins.
#[derive(Clone, Copy, PartialEq)]
enum How {
    /// The person asked for it.
    Pair,
    Connect,
    /// At the start, for the speaker of last time; it may well be off.
    Itself,
    /// The speaker calls.
    Called,
}

/// Pair with or connect to a speaker, on a thread that then stays with it.
fn begin(addr: [u8; 6], how: How) {
    let pairing = how == How::Pair;
    let asked = matches!(how, How::Pair | How::Connect);
    if INFO.lock().is_empty() {
        println!("Bluetooth is not running. Type usb to see what USB setup found.");
        return;
    }
    let old = SAVED.lock().iter().find(|s| s.addr == addr).cloned();
    if !pairing && old.is_none() {
        println!("That speaker isn't paired. bt speaker pair {}", addr_str(&addr));
        return;
    }
    if PHASE.compare_exchange(OFF, CONNECTING, Ordering::SeqCst, Ordering::SeqCst).is_err() {
        // (A second tap for the same speaker isn't about another one.)
        if asked && CURRENT.lock().0 == addr {
            println!("That speaker is connected or connecting already");
        } else if asked {
            println!("A speaker is connected already: bt speaker disconnect");
            tell("Disconnect the other speaker first");
        }
        return;
    }
    // The radio is for one thing at a time: the same turn as pairing a keyboard.
    if core::mem::replace(&mut *PAIRING.lock(), true) {
        PHASE.store(OFF, Ordering::SeqCst);
        if asked {
            println!("already pairing");
        }
        return;
    }
    LEAVE.store(false, Ordering::SeqCst);
    if asked {
        SENT_AWAY.store(false, Ordering::SeqCst);
    }
    let near = NEARBY.lock().iter().find(|n| n.addr == addr).map(|n| n.name.clone()).filter(|n| !n.is_empty());
    let known = near.or(old.as_ref().map(|s| s.name.clone()));
    let mut name = known.clone().unwrap_or_else(|| String::from("Bluetooth speaker"));
    *CURRENT.lock() = (addr, String::new());
    println!("{} {name}...", match how {
        How::Pair => "Pairing with",
        How::Connect | How::Itself => "Connecting to",
        How::Called => "Connecting, as asked by",
    });
    sched::spawn_named("Bluetooth speaker", move || {
        wait_reconnect_idle();
        stop_scan();
        let mut s = Session {
            addr,
            pairing,
            called: how == How::Called,
            key: old.map(|o| o.key),
            new_key: None,
            lost: None,
            secure: false,
            ident: 0,
            next: 0x40,
            chans: Vec::new(),
            label: 0,
            signals: 0,
            sink: None,
            opened: false,
            media: None,
            streaming: false,
            started: 0,
            remote: Remote::default(),
        };
        let r = s.up();
        if let (Ok(_), None) = (&r, &known) {
            name = s.ask_name().unwrap_or(name);
        }
        // The keyboard may use the radio again.
        *PAIRING.lock() = false;
        match r {
            Ok(takes) => {
                println!("bt: {name} is connected; it takes {takes}");
                CURRENT.lock().1 = takes;
                if let Some(key) = s.new_key {
                    remember(Saved { addr, key, name: name.clone() });
                }
                PHASE.store(READY, Ordering::SeqCst);
                tell(&format!("{name} connected"));
                let why = s.stay();
                let playing = s.streaming;
                s.over();
                if playing {
                    // As with pulled headphones: not suddenly aloud from the Surface.
                    crate::desktop::musicapp::pause();
                    crate::desktop::videoapp::pause();
                }
                println!("bt: {name} disconnected: {why}");
                tell(&format!("{name} disconnected"));
            }
            Err(mut e) => {
                if pairing && e == why(0x04) {
                    e = String::from("it didn't answer. Is it on, close by and in pairing mode?");
                }
                // (Told only when the link is down: the person may try again at once.)
                s.over();
                if asked {
                    crate::cprint!(crate::framebuffer::colors::WARN, "{name}: {e}\n");
                    tell(&format!("{name}: {e}"));
                } else {
                    println!("bt: {name}: {e}");
                }
            }
        }
    });
}

fn remember(s: Saved) {
    {
        let mut list = SAVED.lock();
        list.retain(|x| x.addr != s.addr);
        list.insert(0, s);
        list.truncate(MOST);
    }
    if let Err(e) = save() {
        println!("bt: the pairing is kept until restart only: {e}");
    }
}

// ---- One connection ----

/// L2CAP services: finding out what a device can do, and sound.
const AVDTP: u16 = 0x19;
const AVCTP: u16 = 0x17;
const SDP: u16 = 1;
/// Our sound output's number, as AVDTP writes it.
const OUR_ID: u8 = 1 << 2;
/// What AVDTP asks: settle on settings, open the channel, start, close it, rest, give up.
const SET: u8 = 3;
const OPEN: u8 = 6;
const START: u8 = 7;
const CLOSE: u8 = 8;
const REST: u8 = 9;
const ABORT: u8 = 10;
/// What we take in one L2CAP packet.
const OUR_MTU: u16 = 672;

pub(super) struct Chan {
    service: u16,
    pub(super) ours: u16,
    theirs: u16,
    /// The largest packet they take.
    pub(super) mtu: u16,
    /// They accepted our settings; we accepted theirs.
    ours_set: bool,
    theirs_set: bool,
    /// None: still asking. Else the answer to our request (0 is yes).
    answer: Option<u16>,
    closed: bool,
}

impl Chan {
    fn ready(&self) -> bool {
        self.ours_set && self.theirs_set && !self.closed
    }
}

pub(super) struct Session {
    addr: [u8; 6],
    /// The speaker called us.
    called: bool,
    /// Pairing anew, which the person asked for: only then may a new key be made.
    pairing: bool,
    key: Option<[u8; 16]>,
    new_key: Option<[u8; 16]>,
    /// Why the link ended.
    lost: Option<u8>,
    /// The link is encrypted: before that only `sdp` answers.
    secure: bool,
    ident: u8,
    next: u16,
    pub(super) chans: Vec<Chan>,
    /// AVDTP transaction label.
    label: u8,
    /// Our end of the signalling channel.
    signals: u16,
    /// The sound input of the speaker that we use.
    sink: Option<Sink>,
    /// The input is open: the next channel to that service is for sound.
    opened: bool,
    /// Our end of the channel for sound, once it is there.
    media: Option<u16>,
    /// It takes sound now, since then (uptime).
    streaming: bool,
    started: u64,
    pub(super) remote: Remote,
}

/// One sound input of a speaker, and the settings for it.
#[derive(Clone)]
struct Sink {
    /// Its number there, as AVDTP writes it.
    id: u8,
    /// SBC as we send it: the four bytes of the codec's settings.
    config: [u8; 4],
    joint: bool,
}

impl Sink {
    /// The settings as AVDTP lists them: sound, as SBC.
    fn settings(&self) -> [u8; 10] {
        let [a, b, c, d] = self.config;
        [1, 0, 7, 6, 0, 0, a, b, c, d]
    }
}

/// Bits for each block of SBC at 48 kHz: the specification's "high quality", 345 kbit/s.
const QUALITY: u8 = 51;
/// The speaker rests after this long without a sound.
const REST_MS: u64 = 5000;
/// RTP's header and SBC's, before the frames in each packet.
const HEAD: usize = 13;

/// Sound on its way out: frames are collected until a packet is full.
struct Sound {
    encoder: Encoder,
    packet: Vec<u8>,
    /// Frames in it, and how many fit.
    frames: usize,
    most: usize,
    number: u16,
    /// The time of its first sample, in samples.
    time: u32,
    /// Packets that couldn't be sent.
    failed: u32,
}

impl Sound {
    fn new(sink: &Sink, mtu: usize) -> Result<Sound, String> {
        let encoder = Encoder::new(sink.config[3] as usize, sink.joint);
        // (15: the count has four bits.)
        let most = (mtu.saturating_sub(HEAD) / encoder.size()).min(15);
        if most == 0 {
            return Err(String::from("it only takes packets that are too small for sound"));
        }
        Ok(Sound { encoder, packet: Vec::with_capacity(HEAD + sbc::LONGEST * most), frames: 0, most, number: 0, time: 0, failed: 0 })
    }

    /// Fill the packet with what there is to play. True: it is full.
    fn fill(&mut self) -> bool {
        let mut samples = [0i16; sbc::FRAMES * 2];
        while self.frames < self.most {
            if !sound::take_away(&mut samples) {
                return false;
            }
            if self.frames == 0 {
                self.packet.clear();
                self.packet.extend_from_slice(&[0x80, 0x60]);
                self.packet.extend_from_slice(&self.number.to_be_bytes());
                self.packet.extend_from_slice(&self.time.to_be_bytes());
                self.packet.extend_from_slice(&[0, 0, 0, 1, 0]);
            }
            let at = self.packet.len();
            self.packet.resize(at + self.encoder.size(), 0);
            self.encoder.frame(&samples, &mut self.packet[at..]);
            self.frames += 1;
            self.packet[HEAD - 1] = self.frames as u8;
            self.time = self.time.wrapping_add(sbc::FRAMES as u32);
        }
        true
    }

    /// The packet is gone: the next one.
    fn next(&mut self) {
        self.frames = 0;
        self.number = self.number.wrapping_add(1);
    }
}

/// A command that must succeed at once (Command Status or Command Complete 0).
fn must(opcode: u16, params: &[u8], what: &str) -> Result<(), String> {
    match command(opcode, params, 2000)?.first() {
        Some(0) => Ok(()),
        s => Err(format!("{what} (status {:#04x})", s.copied().unwrap_or(0xFF))),
    }
}

fn why(status: u8) -> String {
    match status {
        0x04 => String::from("it didn't answer. Is it on and close by?"),
        0x05 => String::from("pairing was refused"),
        0x06 => String::from("it doesn't know this Surface any more. Pair it again"),
        0x08 => String::from("it went out of reach"),
        0x09 | 0x0D | 0x14 => String::from("it is busy with another device"),
        0x13 => String::from("it ended the connection"),
        0x15 => String::from("it switched off"),
        0x16 => String::from("disconnected here"),
        0x18 | 0x37 => String::from("it isn't in pairing mode"),
        s => format!("Bluetooth error {s:#04x}"),
    }
}

/// Once, at the first use of classic links: pairing without codes, its events, buffers.
fn prepare() -> Result<(), String> {
    static DONE: AtomicBool = AtomicBool::new(false);
    if DONE.load(Ordering::SeqCst) {
        return Ok(());
    }
    if !open_data() {
        return Err(String::from("could not open the Bluetooth data endpoints"));
    }
    // As at the start, plus the events of Secure Simple Pairing (bits 48 to 58).
    must(0x0C01, &0x27FF_9FFF_FFFF_FFFFu64.to_le_bytes(), "the chip refused its settings")?;
    must(0x0C56, &[1], "the chip can't pair speakers")?;
    // What we are to others: a tablet-sized computer that plays sound. And a name.
    let _ = command(0x0C24, &[0x1C, 0x01, 0x20], 1000);
    let mut name = [0u8; 248];
    name[..7].copy_from_slice(b"Surface");
    let _ = command(0x0C13, &name, 1000);
    let r = command(0x1005, &[], 1000)?;
    if r.len() < 6 || r[0] != 0 {
        return Err(String::from("the chip didn't tell its buffers"));
    }
    let (mtu, count) = (u16::from_le_bytes([r[1], r[2]]) as usize, u16::from_le_bytes([r[4], r[5]]) as usize);
    let shared = command(0x2002, &[], 1000).is_ok_and(|r| r.len() >= 4 && r[0] == 0 && (r[1..3] == [0, 0] || r[3] == 0));
    if shared && !super::connected() {
        // The keyboard's side of the count, which its reconnecting would set.
        setup_buffers()?;
    }
    classic(|c| {
        (c.mtu, c.max_credits, c.credits, c.shared) = (mtu.max(27), count.max(1), count.max(1), shared);
    });
    println!("bt: buffers for speakers: {count} of {mtu} bytes{}", if shared { ", shared with the keyboard" } else { "" });
    DONE.store(true, Ordering::SeqCst);
    Ok(())
}

impl Session {
    /// Connect, make the link safe, and agree on the sound; what it takes, in words.
    fn up(&mut self) -> Result<String, String> {
        prepare()?;
        classic(|c| c.events.clear());

        // 1. The link.
        let mut p = self.addr.to_vec();
        if self.called {
            p.push(0); // we lead, as with the keyboard
            must(0x0409, &p, "the chip refused its call")?;
        } else {
            // Page for up to about 5 s (the chip's own limit).
            p.extend_from_slice(&[0x18, 0xCC, 2, 0, 0, 0, 0]); // all basic packets, scan mode R2, no role switch
            must(0x0405, &p, "the chip refused to connect")?;
        }
        let addr = self.addr;
        let Some(e) = self.event(12_000, |e| e[0] == 0x03 && e.len() >= 12 && e[5..11] == addr) else {
            let _ = command(0x0408, &addr, 1000); // cancel
            let _ = self.event(1000, |e| e[0] == 0x03);
            return Err(why(4));
        };
        if e[2] != 0 {
            return Err(why(e[2]));
        }
        let handle = [e[3], e[4]];
        step("connected");

        // One that calls mostly does the next two steps itself.
        let encrypted = |e: &[u8]| matches!(e[0], 0x08 | 0x30) && e.len() >= 5;
        if self.called && self.event(2000, encrypted).is_some_and(|e| e[2] == 0 && (e[0] == 0x30 || e.get(5) != Some(&0))) {
            self.secure = true;
        } else {
            self.make_safe(handle)?;
        }
        if command(0x1408, &handle, 1000).is_ok_and(|r| r.len() >= 4 && r[0] == 0 && r[3] < 7) {
            return Err(String::from("it only offers weak encryption"));
        }
        step("paired and encrypted");
        self.agree()
    }

    fn make_safe(&mut self, handle: [u8; 2]) -> Result<(), String> {
        // 2. Who is it: with the saved key, or a new one (the answers are in `answer`).
        must(0x0411, &handle, "the chip refused to pair")?;
        let e = self.event(30_000, |e| e[0] == 0x06 && e.len() >= 5 && e[3..5] == handle).ok_or_else(|| self.gone("pairing took too long"))?;
        if e[2] != 0 {
            return Err(why(e[2]));
        }
        if self.pairing && self.new_key.is_none() {
            return Err(String::from("it didn't agree on a key"));
        }

        // 3. Encrypted, with a key that isn't laughably short.
        must(0x0413, &[handle[0], handle[1], 1], "the chip refused to encrypt")?;
        let e = self.event(10_000, |e| matches!(e[0], 0x08 | 0x30) && e.len() >= 5).ok_or_else(|| self.gone("encryption didn't start"))?;
        if e[2] != 0 || (e[0] == 0x08 && e.get(5) == Some(&0)) {
            return Err(format!("encryption failed (status {:#04x})", e[2]));
        }
        self.secure = true;
        Ok(())
    }

    /// Take packets for up to `ms`, answering its sound requests, until `done`.
    fn until(&mut self, ms: u64, done: impl Fn(&Session) -> bool) -> bool {
        let deadline = time::deadline(ms);
        while !done(self) {
            if self.lost.is_some() || LEAVE.load(Ordering::SeqCst) || time::rdtsc() > deadline {
                return false;
            }
            if let Some((c, p)) = self.packet(20) {
                // (Before we know which channel its requests come on, it is the first.)
                if self.signals == 0 && self.chans.iter().any(|x| x.ours == c && x.service == AVDTP) {
                    self.signals = c;
                }
                if c == self.signals && p.first().is_some_and(|b| b & 3 == 0) {
                    self.asked(&p);
                }
            }
        }
        true
    }

    /// 4. Its sound service: agree on the settings and open the channel for sound.
    fn agree(&mut self) -> Result<String, String> {
        // One that called may begin with this too; else we do.
        if self.called && self.until(2000, |s| s.chans.iter().any(|c| c.service == AVDTP)) {
            if !self.until(5000, |s| s.chans.iter().any(|c| c.service == AVDTP && c.ready())) {
                return Err(self.gone("its sound channel didn't open"));
            }
            self.signals = self.chans.iter().find(|c| c.service == AVDTP).map_or(0, |c| c.ours);
            self.until(1500, |s| s.sink.is_some());
        } else {
            self.signals = self.open(AVDTP)?;
        }
        if self.sink.is_some() {
            if !self.until(6000, |s| s.media.is_some_and(|m| s.chans.iter().any(|c| c.ours == m && c.ready()))) {
                return Err(self.gone("it didn't open its sound channel"));
            }
            step("ready for sound, as it asked");
            return Ok(String::from("SBC, 48 kHz, stereo"));
        }
        let (sink, takes) = self.discover()?;
        let mut p = alloc::vec![sink.id, OUR_ID];
        p.extend_from_slice(&sink.settings());
        let id = sink.id;
        // (Before asking: from here on its own settings are refused.)
        self.sink = Some(sink);
        self.call(SET, &p)?;
        self.call(OPEN, &[id])?;
        // Sound goes over a channel of its own, to the same service.
        self.media = Some(self.open(AVDTP)?);
        step("ready for sound");
        Ok(takes)
    }

    /// The name it gives itself, when no scan heard it.
    fn ask_name(&mut self) -> Option<String> {
        let mut p = self.addr.to_vec();
        p.extend_from_slice(&[2, 0, 0, 0]);
        must(0x0419, &p, "no name").ok()?;
        // (This event goes to the common queue, as a scan's do.)
        let addr = self.addr;
        let e = wait_hci_event(3000, |e| e[0] == 0x07 && e.len() >= 9 && e[3..9] == addr)?;
        let mut found = alloc::vec![Found { addr, ..Default::default() }];
        handle_scan_event(&e, &mut found);
        found.pop().map(|f| f.name).filter(|n| !n.is_empty())
    }

    /// Why the link is gone, else `text`.
    fn gone(&self, text: &str) -> String {
        self.lost.map_or_else(|| String::from(text), why)
    }

    /// Wait for a classic event, answering the chip's questions meanwhile.
    fn event(&mut self, ms: u64, want: impl Fn(&[u8]) -> bool) -> Option<Vec<u8>> {
        let deadline = time::deadline(ms);
        loop {
            while let Some(e) = classic(|c| c.events.pop_front()).flatten() {
                self.answer(&e);
                if want(&e) {
                    return Some(e);
                }
            }
            if self.lost.is_some() || LEAVE.load(Ordering::SeqCst) || time::rdtsc() > deadline {
                return None;
            }
            sched::sleep_ms(3);
        }
    }

    fn answer(&mut self, e: &[u8]) {
        let about = |at: usize| e.get(at..at + 6);
        let ours = about(2) == Some(&self.addr[..]);
        let mut p = about(2).unwrap_or(&[0; 6]).to_vec();
        match e[0] {
            0x05 if e.len() >= 6 => self.lost = Some(e[5]),
            // A device we didn't ask wants to connect.
            0x04 => {
                p.push(0x0F);
                let _ = command(0x040A, &p, 1000);
            }
            // The saved key?
            0x17 => match self.key.filter(|_| ours && !self.pairing) {
                Some(k) => {
                    p.extend_from_slice(&k);
                    let _ = command(0x040B, &p, 1000);
                }
                None => {
                    let _ = command(0x040C, &p, 1000);
                }
            },
            // A PIN: devices from before 2007. Theirs is fixed, nearly always 0000.
            0x16 if ours && self.pairing => {
                p.push(4);
                p.extend_from_slice(b"0000");
                p.extend_from_slice(&[0; 12]);
                let _ = command(0x040D, &p, 1000);
            }
            0x16 => {
                let _ = command(0x040E, &p, 1000);
            }
            // No display or keys on either side: pair without a code, and keep the key.
            0x31 if ours && self.pairing => {
                p.extend_from_slice(&[3, 0, 2]);
                let _ = command(0x042B, &p, 1000);
            }
            0x31 => {
                p.push(0x18);
                let _ = command(0x0434, &p, 1000);
            }
            0x33 => {
                let _ = command(if ours && self.pairing { 0x042C } else { 0x042D }, &p, 1000);
            }
            0x18 if ours && self.pairing && e.len() >= 24 => self.new_key = e[8..24].try_into().ok(),
            _ => {}
        }
    }

    // ---- L2CAP ----

    /// Can the chip take a packet of `n` bytes now? With shared buffers the keyboard keeps one.
    fn room(&self, n: usize) -> bool {
        xhci::with_usb(|u| {
            let b = u.bluetooth.as_ref()?;
            let c = &b.classic;
            let (left, kept) = if c.shared { (b.credits, 1) } else { (c.credits, 0) };
            Some(left >= (n + 4).div_ceil(c.mtu.max(1)) + kept)
        })
        .flatten()
        .unwrap_or(false)
    }

    pub(super) fn send(&self, cid: u16, payload: &[u8]) -> Result<(), String> {
        let mut l2 = Vec::with_capacity(4 + payload.len());
        l2.extend_from_slice(&(payload.len() as u16).to_le_bytes());
        l2.extend_from_slice(&cid.to_le_bytes());
        l2.extend_from_slice(payload);
        let deadline = time::deadline(3000);
        let mut at = 0;
        while at < l2.len() {
            let sent = xhci::with_usb(|u| -> Result<usize, String> {
                let bt = u.bluetooth.as_mut().ok_or("no Bluetooth link")?;
                let c = &mut bt.classic;
                let handle = c.handle.ok_or("not connected")?;
                let left = if c.shared { &mut bt.credits } else { &mut c.credits };
                if *left == 0 {
                    return Ok(0);
                }
                let part = &l2[at..(at + c.mtu).min(l2.len())];
                let mut pkt = Vec::with_capacity(4 + part.len());
                pkt.extend_from_slice(&(handle | if at == 0 { 0x2000 } else { 0x1000 }).to_le_bytes());
                pkt.extend_from_slice(&(part.len() as u16).to_le_bytes());
                pkt.extend_from_slice(part);
                *left -= 1;
                c.out += 1;
                let out = bt.acl_out.as_mut().ok_or("no data endpoint")?;
                u.controllers[bt.controller].bulk_send(out, &pkt)?;
                Ok(part.len())
            })
            .ok_or("USB not running")??;
            at += sent;
            if sent == 0 {
                if time::rdtsc() > deadline {
                    return Err(String::from("the chip takes no more data"));
                }
                sched::sleep_ms(2);
            }
        }
        Ok(())
    }

    /// The next packet on a channel of ours, within `ms`; everything else is answered here.
    fn packet(&mut self, ms: u64) -> Option<(u16, Vec<u8>)> {
        let deadline = time::deadline(ms);
        loop {
            // (Packets first: a packet from before the end counts.)
            while let Some((cid, p)) = classic(|c| c.packets.pop_front()).flatten() {
                if cid == 1 {
                    self.signals(&p);
                    continue;
                }
                match self.chans.iter().find(|c| c.ours == cid && !c.closed).map(|c| c.service) {
                    Some(SDP) => self.look_up(cid, &p),
                    Some(AVCTP) => self.remote_packet(cid, &p),
                    Some(_) => return Some((cid, p)),
                    None => {}
                }
            }
            while let Some(e) = classic(|c| c.events.pop_front()).flatten() {
                self.answer(&e);
            }
            if self.lost.is_some() || LEAVE.load(Ordering::SeqCst) || time::rdtsc() > deadline {
                return None;
            }
            sched::sleep_lazy(5, 32);
        }
    }

    /// L2CAP's own channel: several commands may share a packet.
    fn signals(&mut self, mut p: &[u8]) {
        while p.len() >= 4 {
            let (code, id, len) = (p[0], p[1], u16::from_le_bytes([p[2], p[3]]) as usize);
            let Some(d) = p.get(4..4 + len) else { return };
            self.signal(code, id, d);
            p = &p[4 + len..];
        }
    }

    fn reply(&self, code: u8, id: u8, d: &[u8]) {
        let mut p = alloc::vec![code, id];
        p.extend_from_slice(&(d.len() as u16).to_le_bytes());
        p.extend_from_slice(d);
        if let Err(e) = self.send(1, &p) {
            println!("bt: speaker: {e}");
        }
    }

    fn signal(&mut self, code: u8, id: u8, d: &[u8]) {
        let w = |i: usize| d.get(i..i + 2).map_or(0, |b| u16::from_le_bytes([b[0], b[1]]));
        match code {
            // It asks for a service of ours.
            0x02 if d.len() >= 4 => {
                let service = w(0);
                self.chans.retain(|c| !c.closed);
                let open = self.chans.iter().filter(|c| c.service == service).count();
                let sound = self.opened && self.media.is_none();
                let result = match service {
                    SDP if open < 3 => 0,
                    SDP | AVCTP | AVDTP if self.secure && self.chans.len() < 12 => match (service, open) {
                        (AVCTP | AVDTP, 0) => 0,
                        (AVDTP, 1) if sound => 0,
                        _ => 4, // no room
                    },
                    SDP | AVCTP | AVDTP => 3, // not before the link is safe
                    _ => 2,                   // not here
                };
                let ours = if result == 0 { self.new_chan(service, w(2)) } else { 0 };
                let o = ours.to_le_bytes();
                self.reply(0x03, id, &[o[0], o[1], d[2], d[3], result, 0, 0, 0]);
                if result == 0 {
                    if service == AVDTP && sound {
                        self.media = Some(ours);
                    }
                    self.settle(ours);
                }
            }
            0x03 if d.len() >= 8 => {
                let (theirs, result) = (w(0), w(4));
                if let Some(c) = self.chans.iter_mut().find(|c| c.ours == w(2)) {
                    // (1: wait, it is still thinking.)
                    if result != 1 && c.answer.is_none() {
                        (c.theirs, c.answer) = (theirs, Some(result));
                        c.closed = result != 0;
                        let ours = c.ours;
                        if result == 0 {
                            self.settle(ours);
                        }
                    }
                }
            }
            // Their settings for what we send.
            0x04 if d.len() >= 4 => {
                let Some(c) = self.chans.iter_mut().find(|c| c.ours == w(0)) else {
                    return self.reply(0x01, id, &[2, 0, d[0], d[1], 0, 0]); // no such channel
                };
                let goes_on = d[2] & 1;
                let mut bad = Vec::new();
                let mut o = &d[4..];
                while o.len() >= 2 && o.len() >= 2 + o[1] as usize {
                    let (kind, v) = (o[0], &o[2..2 + o[1] as usize]);
                    match kind & 0x7F {
                        1 if v.len() >= 2 => c.mtu = u16::from_le_bytes([v[0], v[1]]),
                        // Only the basic mode, which every device has.
                        4 if v.first() != Some(&0) => bad = alloc::vec![4, 9, 0, 0, 0, 0, 0, 0, 0, 0, 0],
                        _ => {}
                    }
                    o = &o[2 + v.len()..];
                }
                let theirs = c.theirs.to_le_bytes();
                c.theirs_set |= bad.is_empty() && goes_on == 0;
                let mut r = alloc::vec![theirs[0], theirs[1], goes_on, 0, !bad.is_empty() as u8, 0];
                r.extend_from_slice(&bad);
                self.reply(0x05, id, &r);
            }
            0x05 if d.len() >= 6 => {
                if let Some(c) = self.chans.iter_mut().find(|c| c.ours == w(0)) {
                    match w(4) {
                        0 => c.ours_set = true,
                        4 => {} // pending
                        _ => c.closed = true,
                    }
                }
            }
            0x06 if d.len() >= 4 => {
                if let Some(c) = self.chans.iter_mut().find(|c| c.ours == w(0)) {
                    c.closed = true;
                }
                self.reply(0x07, id, &d[..4]);
            }
            0x08 => self.reply(0x09, id, d),
            // What L2CAP can do here: nothing beyond the basics.
            0x0A if d.len() >= 2 => match w(0) {
                2 => self.reply(0x0B, id, &[2, 0, 0, 0, 0, 0, 0, 0]),
                _ => self.reply(0x0B, id, &[d[0], d[1], 1, 0]),
            },
            0x01 | 0x07 | 0x09 | 0x0B => {}
            _ => self.reply(0x01, id, &[0, 0]), // not understood
        }
    }

    fn ask(&mut self, code: u8, d: &[u8]) {
        self.ident = self.ident % 255 + 1;
        self.reply(code, self.ident, d);
    }

    /// A new channel; `theirs` is 0 until they told theirs.
    fn new_chan(&mut self, service: u16, theirs: u16) -> u16 {
        let ours = self.next;
        self.next = if self.next >= 0xFFF0 { 0x40 } else { self.next + 1 };
        let answer = (theirs != 0).then_some(0);
        self.chans.push(Chan { service, ours, theirs, mtu: 672, ours_set: false, theirs_set: false, answer, closed: false });
        ours
    }

    /// Our settings for a new channel.
    fn settle(&mut self, ours: u16) {
        let Some(c) = self.chans.iter().find(|c| c.ours == ours) else { return };
        let (t, m) = (c.theirs.to_le_bytes(), OUR_MTU.to_le_bytes());
        self.ask(0x04, &[t[0], t[1], 0, 0, 1, 2, m[0], m[1]]);
    }

    /// Ask for a channel to a service; the rest is done in `signal`.
    fn begin_open(&mut self, service: u16) -> u16 {
        let ours = self.new_chan(service, 0);
        let (s, o) = (service.to_le_bytes(), ours.to_le_bytes());
        self.ask(0x02, &[s[0], s[1], o[0], o[1]]);
        ours
    }

    /// Open a channel to a service and settle its settings.
    fn open(&mut self, service: u16) -> Result<u16, String> {
        let ours = self.begin_open(service);
        let deadline = time::deadline(15_000);
        loop {
            // (Closed ones are cleared away when another is asked for.)
            let c = self.chans.iter().find(|c| c.ours == ours).ok_or("it closed the sound channel")?;
            match c.answer {
                Some(2) => return Err(String::from("it has no sound service for this")),
                Some(r) if r != 0 => return Err(format!("it refused the sound channel ({r})")),
                _ => {}
            }
            if c.closed {
                return Err(String::from("it closed the sound channel"));
            }
            if c.ready() {
                return Ok(ours);
            }
            if self.lost.is_some() || time::rdtsc() > deadline {
                return Err(self.gone("its sound channel didn't open"));
            }
            if LEAVE.load(Ordering::SeqCst) {
                return Err(why(0x16));
            }
            self.packet(20);
        }
    }

    // ---- AVDTP: what sound it takes ----

    pub(super) fn theirs(&self, ours: u16) -> Result<u16, String> {
        self.chans.iter().find(|c| c.ours == ours && !c.closed).map(|c| c.theirs).ok_or_else(|| String::from("the channel is closed"))
    }

    /// Ask on the signalling channel and wait for the answer.
    fn call(&mut self, signal: u8, d: &[u8]) -> Result<Vec<u8>, String> {
        let chan = self.signals;
        self.label = (self.label + 1) & 15;
        let label = self.label;
        let mut p = alloc::vec![label << 4, signal];
        p.extend_from_slice(d);
        self.send(self.theirs(chan)?, &p)?;
        let deadline = time::deadline(6000);
        let mut out = Vec::new();
        while time::rdtsc() < deadline && self.lost.is_none() && !LEAVE.load(Ordering::SeqCst) {
            let Some((c, p)) = self.packet(100) else { continue };
            if c != chan || p.is_empty() {
                continue;
            }
            if p[0] & 3 == 0 {
                self.asked(&p);
                continue;
            }
            if p[0] >> 4 != label {
                continue;
            }
            // Whole (0), or in pieces: first (1, with their number), more (2), last (3).
            let kind = p[0] >> 2 & 3;
            let head = match kind {
                0 => 2,
                1 => 3,
                _ => 1,
            };
            out.extend_from_slice(p.get(head..).unwrap_or(&[]));
            match (p[0] & 3, kind) {
                (2, 0 | 3) => return Ok(out),
                (2, _) => {}
                _ => return Err(format!("it refused sound request {signal} ({:02x?})", &p[1..])),
            }
        }
        Err(self.gone("it didn't answer about its sound"))
    }

    /// It asks us on the signalling channel.
    fn asked(&mut self, p: &[u8]) {
        let Some(&signal) = p.get(1) else { return };
        let label = p[0] & 0xF0;
        let r: Vec<u8> = match signal & 0x3F {
            // One sound source, and what it can send: SBC, only as we do (`sbc_settings`).
            1 => alloc::vec![label | 2, 1, OUR_ID | (self.sink.is_some() as u8) << 1, 0],
            2 | 12 => alloc::vec![label | 2, signal, 1, 0, 7, 6, 0, 0, 0x13, 0x15, 2, QUALITY],
            // Its own settings: taken if it comes first (else 0x13: in use), and if we can
            // make that sound (else 0x29).
            SET if self.sink.is_some() => alloc::vec![label | 3, signal, 0, 0x13],
            SET => match p.get(3).zip(p.get(4..).and_then(theirs_settings)) {
                Some((id, (config, joint))) => {
                    self.sink = Some(Sink { id: id & 0xFC, config, joint });
                    alloc::vec![label | 2, signal]
                }
                None => alloc::vec![label | 3, signal, 7, 0x29],
            },
            OPEN if self.sink.is_some() && !self.opened => {
                self.opened = true;
                alloc::vec![label | 2, signal]
            }
            4 if self.sink.is_some() => {
                let mut r = alloc::vec![label | 2, signal];
                r.extend_from_slice(&self.sink.as_ref().map_or([0; 10], Sink::settings));
                r
            }
            // A button on it, or it was put away: it starts, rests, or ends the sound.
            START | REST if self.media.is_some() => {
                self.stream(signal == START);
                alloc::vec![label | 2, signal]
            }
            CLOSE | ABORT => {
                (self.media, self.opened) = (None, false);
                self.stream(false);
                alloc::vec![label | 2, signal]
            }
            _ => alloc::vec![label | 1, signal], // not understood
        };
        if let Ok(t) = self.theirs(self.signals) {
            let _ = self.send(t, &r);
        }
    }

    /// The mixer is told where sound goes.
    fn stream(&mut self, on: bool) {
        self.streaming = on;
        self.started = time::uptime_ms();
        PLAYING.store(on, Ordering::SeqCst);
        sound::set_away(if on { sound::AWAY_TAKES } else if self.media.is_some() { sound::AWAY_RESTS } else { sound::AWAY_NONE });
    }

    fn discover(&mut self) -> Result<(Sink, String), String> {
        let list = self.call(1, &[])?;
        for e in list.chunks_exact(2) {
            // Free, for sound, and one that takes it (a sink).
            if e[0] & 2 != 0 || e[1] >> 4 != 0 || e[1] & 8 == 0 {
                continue;
            }
            let caps = self.call(2, &[e[0] & 0xFC])?;
            if let Some((config, joint, t)) = sbc_settings(&caps) {
                return Ok((Sink { id: e[0] & 0xFC, config, joint }, t));
            }
        }
        Err(String::from("it has no free sound input this Surface knows"))
    }

    /// Stay connected, and play what there is, until it leaves or the person says so; why it
    /// ended.
    fn stay(&mut self) -> String {
        let mtu = self.chans.iter().find(|c| Some(c.ours) == self.media).map_or(0, |c| c.mtu as usize);
        let mut sound = match self.sink.as_ref().ok_or_else(|| String::from("it has no sound")).and_then(|s| Sound::new(s, mtu)) {
            Ok(s) => s,
            Err(e) => return e,
        };
        sched::set_rank(sched::current_id(), sched::Rank::Sound);
        // (One that called may have started already.)
        self.stream(self.streaming);
        let (mut heard, mut again) = (0, 0);
        let begun = time::uptime_ms();
        let mut asked_remote = false;
        // Some refuse to rest; they just get nothing.
        let mut restless = false;
        loop {
            if let Some((c, p)) = self.packet(if self.streaming { 0 } else { 20 }) {
                if c == self.signals && p.first().is_some_and(|b| b & 3 == 0) {
                    self.asked(&p);
                }
                continue;
            }
            if let Some(r) = self.lost {
                return why(r);
            }
            if LEAVE.load(Ordering::SeqCst) {
                return why(0x16);
            }
            if self.media.is_some_and(|m| self.theirs(m).is_err()) {
                self.media = None;
                self.stream(false);
            }
            let (Some(media), Some(id)) = (self.media, self.sink.as_ref().map(|s| s.id)) else {
                return String::from("it closed the sound channel");
            };
            let now = time::uptime_ms();
            // Its buttons and volume: most ask for that channel themselves, soon.
            if !asked_remote && now > begun + 1000 {
                asked_remote = true;
                if !self.chans.iter().any(|c| c.service == AVCTP && !c.closed) {
                    self.begin_open(AVCTP);
                }
            }
            let remote = self.chans.iter().find(|c| c.service == AVCTP && c.ready()).map(|c| c.ours);
            self.remote_look(remote, now);
            if self.streaming {
                if self.play(media, &mut sound) {
                    heard = now;
                } else if now > heard.max(self.started) + REST_MS && !restless {
                    // (First, so that a new sound waits for the start.)
                    self.stream(false);
                    if let Err(e) = self.call(REST, &[id]) {
                        println!("bt: speaker: {e}");
                        restless = true;
                        self.stream(self.media.is_some());
                    }
                }
                sched::sleep_ms(5);
            } else if sound::away_called() && now >= again {
                match self.call(START, &[id]) {
                    Ok(_) => {
                        sound.frames = 0;
                        self.stream(true);
                    }
                    Err(e) => {
                        println!("bt: speaker: {e}");
                        again = now + REST_MS;
                    }
                }
            }
        }
    }

    /// Send what there is, as far as the chip has room; whether there was something.
    fn play(&self, media: u16, sound: &mut Sound) -> bool {
        let Ok(to) = self.theirs(media) else { return false };
        let before = (sound.number, sound.frames);
        while sound.fill() && self.room(sound.packet.len()) {
            if let Err(e) = self.send(to, &sound.packet) {
                sound.failed += 1;
                if sound.failed == 1 {
                    println!("bt: speaker: sound not sent: {e}");
                }
            }
            sound.next();
        }
        (sound.number, sound.frames) != before
    }

    /// The end: from here on another connection may begin.
    fn over(&mut self) {
        self.media = None;
        self.stream(false);
        self.remote_over();
        self.down();
        CURRENT.lock().1.clear();
        PHASE.store(OFF, Ordering::SeqCst);
    }

    /// End the link, if there is one.
    fn down(&mut self) {
        LEAVE.store(false, Ordering::SeqCst);
        if let Some(h) = classic(|c| c.handle).flatten() {
            let mut p = h.to_le_bytes().to_vec();
            p.push(0x13);
            let _ = command(0x0406, &p, 1000);
            self.lost = None;
            self.event(3000, |e| e[0] == 0x05);
        }
    }
}

/// The settings a speaker chose for us, if we can make that sound: as ours in `sbc_settings`.
fn theirs_settings(mut caps: &[u8]) -> Option<([u8; 4], bool)> {
    while caps.len() >= 2 && caps.len() >= 2 + caps[1] as usize {
        let (kind, v) = (caps[0], &caps[2..2 + caps[1] as usize]);
        if kind == 7 {
            let fits = v.len() >= 6 && v[0] >> 4 == 0 && v[1] == 0 && matches!(v[2], 0x11 | 0x12) && v[3] == 0x15 && v[5] >= 2 && v[4] <= v[5];
            return fits.then(|| ([v[2], v[3], v[4], QUALITY.min(v[5]).max(v[4])], v[2] == 0x11));
        }
        caps = &caps[2 + v.len()..];
    }
    None
}

/// The SBC codec in a list of capabilities: the settings we choose, whether the sides share
/// bits, and what it takes in words.
fn sbc_settings(mut caps: &[u8]) -> Option<([u8; 4], bool, String)> {
    while caps.len() >= 2 && caps.len() >= 2 + caps[1] as usize {
        let (kind, v) = (caps[0], &caps[2..2 + caps[1] as usize]);
        if kind == 7 && v.len() >= 6 && v[0] >> 4 == 0 && v[1] == 0 {
            let rates: Vec<&str> = [(1, "48"), (2, "44.1"), (4, "32"), (8, "16")].iter().filter(|r| v[2] >> 4 & r.0 != 0).map(|r| r.1).collect();
            let words = format!("SBC, {} kHz, {}, quality up to {}", rates.join("/"), if v[2] & 7 != 0 { "stereo" } else { "mono" }, v[5]);
            // 48 kHz (as the mixer), 16 blocks, 8 bands, by loudness: every speaker must take
            // these, and both kinds of stereo.
            let joint = v[2] & 1 != 0;
            if v[2] & 0x10 == 0 || v[2] & 3 == 0 || v[3] & 0x15 != 0x15 || v[5] < v[4].max(2) {
                println!("bt: this speaker's sound isn't supported: {words} ({:02x?})", v);
                return None;
            }
            let pool = QUALITY.min(v[5]);
            return Some(([0x10 | if joint { 1 } else { 2 }, 0x15, v[4].min(pool), pool], joint, words));
        }
        caps = &caps[2 + v.len()..];
    }
    None
}
