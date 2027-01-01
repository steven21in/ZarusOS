//! Intel HD Audio controller and codec driver: playback, and the microphone.
//!
//! The Surface Go has the chipset's controller (8086:9D71) with a codec chip behind it;
//! QEMU has the same kind of controller with a small codec of its own. Everything here
//! follows Intel's public "High Definition Audio Specification" 1.0a: the codec describes
//! itself (converters, mixers, pins and what is wired to them), so the way from the
//! converter to the speakers is worked out rather than written down per machine.
//!
//! Polled, no interrupts. Commands go through the CORB/RIRB rings. Sound is one stream,
//! 48 kHz 16-bit stereo, from a ring of [`RING_FRAMES`] frames the controller plays
//! round and round; `sound.rs` keeps it filled. The microphone is a second stream the other
//! way, into a ring of the same size.
//!
//! Nothing here touches the hardware until something asks for sound.

use crate::memory::frames;
use crate::pci;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{Ordering, fence};

pub const RATE: u32 = 48_000;
const PAGE: usize = 4096;
const RING_PAGES: usize = 16;
/// Stereo frames (left + right, 4 bytes) in the ring: 341 ms.
pub const RING_FRAMES: usize = RING_PAGES * PAGE / 4;
/// 48 kHz, 16 bits, 2 channels (the stream and the converters must agree).
const FORMAT: u16 = 0x0011;
const FORMAT_MONO: u16 = 0x0010;
/// The streams' numbers on the link (0 means "none").
const TAG: u32 = 1;
const MIC_TAG: u32 = 2;
/// The end of what was recorded may still be on its way to memory (5 ms).
const MIC_BEHIND: usize = 240;

// Controller registers.
const GCAP: u64 = 0x00;
const GCTL: u64 = 0x08;
const STATESTS: u64 = 0x0E;
const INTCTL: u64 = 0x20;
const CORBLBASE: u64 = 0x40;
const CORBUBASE: u64 = 0x44;
const CORBWP: u64 = 0x48;
const CORBRP: u64 = 0x4A;
const CORBCTL: u64 = 0x4C;
const CORBSIZE: u64 = 0x4E;
const RIRBLBASE: u64 = 0x50;
const RIRBUBASE: u64 = 0x54;
const RIRBWP: u64 = 0x58;
const RINTCNT: u64 = 0x5A;
const RIRBCTL: u64 = 0x5C;
const RIRBSTS: u64 = 0x5D;
const RIRBSIZE: u64 = 0x5E;
// Stream descriptor registers (from the stream's base).
const SD_CTL: u64 = 0x00;
const SD_LPIB: u64 = 0x04;
const SD_CBL: u64 = 0x08;
const SD_LVI: u64 = 0x0C;
const SD_FMT: u64 = 0x12;
const SD_BDPL: u64 = 0x18;
const SD_BDPU: u64 = 0x1C;

// Where things sit in the one page of control structures.
const CORB_AT: u64 = 0x000;
const RIRB_AT: u64 = 0x800;

// Codec verbs with an 8-bit value.
const GET_PARAM: u32 = 0xF00;
const GET_CONN_LIST: u32 = 0xF02;
const GET_PIN_SENSE: u32 = 0xF09;
const GET_CONFIG: u32 = 0xF1C;
const SET_CONN: u32 = 0x701;
const SET_POWER: u32 = 0x705;
const SET_STREAM: u32 = 0x706;
const SET_PIN: u32 = 0x707;
const PIN_SENSE_MEASURE: u32 = 0x709;
const SET_EAPD: u32 = 0x70C;
const GET_EAPD: u32 = 0xF0C;
// ... and with a 16-bit value.
const SET_FORMAT: u32 = 0x2;
const SET_AMP: u32 = 0x3;

// Codec parameters.
const P_VENDOR: u32 = 0x00;
const P_REVISION: u32 = 0x02;
const P_NODES: u32 = 0x04;
const P_GROUP: u32 = 0x05;
const P_WIDGET: u32 = 0x09;
const P_PIN: u32 = 0x0C;
const P_AMP_IN: u32 = 0x0D;
const P_CONNS: u32 = 0x0E;
const P_AMP_OUT: u32 = 0x12;

const PIN_OUT: u32 = 0x40;
const PIN_IN: u32 = 0x20;
const PIN_HEADPHONE_AMP: u32 = 0x80;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Kind {
    Dac,
    Adc,
    Mixer,
    Selector,
    Pin,
    Other,
}

struct Widget {
    nid: u8,
    kind: Kind,
    caps: u32,
    pin_caps: u32,
    /// A pin's "configuration default": what the maker wired to it.
    config: u32,
    amp_in: u32,
    amp_out: u32,
    conns: Vec<u8>,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Out {
    Speaker,
    Headphones,
    LineOut,
}

/// One output: the widgets from its pin to a converter.
struct Path {
    out: Out,
    nodes: Vec<u8>,
    /// The pin can tell whether something is plugged in.
    detects: bool,
}

/// The microphone: the widgets from its converter to its pin.
struct MicPath {
    nodes: Vec<u8>,
    /// Built in, not a socket.
    built_in: bool,
    channels: usize,
}

/// The recording stream.
struct Capture {
    sd: u64,
    bdl: u64,
    ring: [u64; RING_PAGES],
    running: bool,
    last_pos: usize,
    /// Frames recorded since the driver started; frame `n` is at `n % RING_FRAMES`.
    total: usize,
    /// Where the present run began (older frames are gone).
    from: usize,
}

struct Codec {
    addr: u8,
    group: u8,
    vendor: u32,
    revision: u32,
    widgets: Vec<Widget>,
    paths: Vec<Path>,
    mic: Option<MicPath>,
}

pub struct Hda {
    base: u64,
    dev: pci::Device,
    /// Registers of the output stream we use.
    sd: u64,
    control: u64,
    bdl: u64,
    ring: [u64; RING_PAGES],
    codec: Codec,
    /// Codec commands that got no answer.
    timeouts: u32,
    running: bool,
    /// Where the controller was in the ring at the last look (frames).
    last_pos: usize,
    headphones: bool,
    /// Switched off for want of anything to play (`rest`), until `reopen`.
    pub resting: bool,
    capture: Option<Capture>,
}

// SAFETY (all six): `a` is a register of the controller, mapped by `Device::bar`, or
// inside a page this driver owns.
fn r8(a: u64) -> u8 {
    unsafe { (a as *const u8).read_volatile() }
}
fn w8(a: u64, v: u8) {
    unsafe { (a as *mut u8).write_volatile(v) }
}
fn r16(a: u64) -> u16 {
    unsafe { (a as *const u16).read_volatile() }
}
fn w16(a: u64, v: u16) {
    unsafe { (a as *mut u16).write_volatile(v) }
}
fn r32(a: u64) -> u32 {
    unsafe { (a as *const u32).read_volatile() }
}
fn w32(a: u64, v: u32) {
    unsafe { (a as *mut u32).write_volatile(v) }
}

fn wait(us: u64, mut done: impl FnMut() -> bool) -> bool {
    let end = crate::time::uptime_us() + us;
    loop {
        if done() {
            return true;
        }
        if crate::time::uptime_us() > end {
            return false;
        }
        crate::time::busy_wait_us(5);
    }
}

/// Stop the stream whose registers are at `sd`.
fn stop_dma(sd: u64) {
    w32(sd + SD_CTL, r32(sd + SD_CTL) & 0x00FF_FFFF & !0x2);
    wait(10_000, || r32(sd + SD_CTL) & 0x2 == 0);
}

/// Start it at the beginning of the ring in the buffer list `bdl`.
fn start_dma(sd: u64, bdl: u64, format: u16, tag: u32) -> Result<(), String> {
    w32(sd + SD_CTL, 1);
    let in_reset = wait(10_000, || r32(sd + SD_CTL) & 1 != 0);
    w32(sd + SD_CTL, 0);
    if !in_reset || !wait(10_000, || r32(sd + SD_CTL) & 1 == 0) {
        return Err("the sound stream doesn't reset".into());
    }
    w32(sd + SD_BDPL, bdl as u32);
    w32(sd + SD_BDPU, (bdl >> 32) as u32);
    w32(sd + SD_CBL, (RING_FRAMES * 4) as u32);
    w16(sd + SD_LVI, RING_PAGES as u16 - 1);
    w16(sd + SD_FMT, format);
    fence(Ordering::SeqCst);
    w32(sd + SD_CTL, tag << 20);
    w32(sd + SD_CTL, tag << 20 | 0x2);
    Ok(())
}

/// The sound controller, if the machine has one (class 04.03).
pub fn find() -> Option<pci::Device> {
    pci::scan().into_iter().find(|d| d.class == 0x04 && d.subclass == 0x03)
}

impl Hda {
    /// Find the controller, start it and work out the way to the speakers.
    pub fn open() -> Result<Hda, String> {
        let dev = find().ok_or("no HD Audio controller on this machine")?;
        dev.enable();
        let base = dev.bar(0).ok_or("the sound controller has no registers")?;
        let gcap = r16(base + GCAP);
        let (inputs, outputs) = ((gcap >> 8 & 0xF) as u64, gcap >> 12 & 0xF);
        if gcap == 0xFFFF || outputs == 0 {
            return Err(format!("the sound controller has no output streams (GCAP {gcap:#06x})"));
        }
        // Without this capability the controller only reaches memory below 4 GiB.
        let limit = if gcap & 1 != 0 { u64::MAX } else { 1 << 32 };
        let page = || -> Result<u64, String> {
            let p = frames::alloc_frame().ok_or("out of memory for sound")?;
            if p + PAGE as u64 > limit {
                return Err("no memory the sound controller can reach".into());
            }
            // SAFETY: a fresh frame, identity mapped, ours alone.
            unsafe { core::ptr::write_bytes(p as *mut u8, 0, PAGE) };
            Ok(p)
        };
        let control = page()?;
        let bdl = page()?;
        // A ring and its buffer list at `list`: address, length, no interrupt.
        let make_ring = |list: u64| -> Result<[u64; RING_PAGES], String> {
            let mut ring = [0u64; RING_PAGES];
            for (i, r) in ring.iter_mut().enumerate() {
                let p = page()?;
                *r = p;
                let e = list + i as u64 * 16;
                w32(e, p as u32);
                w32(e + 4, (p >> 32) as u32);
                w32(e + 8, PAGE as u32);
                w32(e + 12, 0);
            }
            Ok(ring)
        };
        let ring = make_ring(bdl)?;
        // The input streams' registers come first.
        let capture = if inputs == 0 {
            None
        } else {
            let list = bdl + PAGE as u64 / 2;
            Some(Capture { sd: base + 0x80, bdl: list, ring: make_ring(list)?, running: false, last_pos: 0, total: 0, from: 0 })
        };
        let codec = Codec { addr: 0, group: 0, vendor: 0, revision: 0, widgets: Vec::new(), paths: Vec::new(), mic: None };
        let mut hda = Hda {
            base,
            dev,
            sd: base + 0x80 + inputs * 0x20,
            control,
            bdl,
            ring,
            codec,
            timeouts: 0,
            running: false,
            last_pos: 0,
            headphones: false,
            resting: false,
            capture,
        };
        let present = hda.reset()?;
        // The first codec with a speaker, headphone or line output (the other one on a
        // laptop is the graphics chip's HDMI sound).
        let mut seen = String::new();
        for addr in (0..15u8).filter(|a| present & 1 << a != 0) {
            match hda.read_codec(addr) {
                Ok(c) if !c.paths.is_empty() => {
                    hda.codec = c;
                    hda.set_up_paths();
                    return Ok(hda);
                }
                Ok(c) => seen += &format!(" #{addr} {} has no speaker output;", codec_name(c.vendor)),
                Err(e) => seen += &format!(" #{addr}: {e};"),
            }
        }
        hda.shut();
        Err(format!("no usable sound chip:{seen}"))
    }

    /// Reset the controller and start the command rings. Returns the codecs present (bits).
    fn reset(&mut self) -> Result<u16, String> {
        let b = self.base;
        // Ordinary traffic class, and let the controller see the CPU's caches ("no
        // snoop" off): the firmware may have left either set.
        let tc = self.dev.read(0x44);
        self.dev.write(0x44, tc & !0x7);
        self.allow_snoop();

        // The chipset's (Sunrise Point) own clock gating is kept off during the reset, or
        // codecs can be missed.
        let gating = (self.dev.vendor == 0x8086 && self.dev.device & 0xFFFE == 0x9D70).then(|| self.dev.read(0x48));
        if let Some(g) = gating {
            self.dev.write(0x48, g & !(1 << 6));
        }

        // Cleared before the reset: QEMU's codecs announce themselves during it.
        w16(b + STATESTS, 0x7FFF);
        w32(b + GCTL, r32(b + GCTL) & !1);
        if !wait(100_000, || r32(b + GCTL) & 1 == 0) {
            return Err("the sound controller doesn't stop".into());
        }
        crate::time::busy_wait_us(200);
        w32(b + GCTL, r32(b + GCTL) | 1);
        if !wait(100_000, || r32(b + GCTL) & 1 != 0) {
            return Err("the sound controller doesn't come out of reset".into());
        }
        // Codecs announce themselves within 25 frames (0.5 ms); be generous.
        wait(20_000, || r16(b + STATESTS) != 0);
        crate::time::busy_wait_us(1_000);
        let present = r16(b + STATESTS) & 0x7FFF;
        if let Some(g) = gating {
            self.dev.write(0x48, g);
        }
        w32(b + INTCTL, 0);

        w8(b + CORBCTL, 0);
        w8(b + RIRBCTL, 0);
        wait(1_000, || r8(b + CORBCTL) & 2 == 0 && r8(b + RIRBCTL) & 2 == 0);
        w8(b + CORBSIZE, r8(b + CORBSIZE) & !3 | 2); // 256 entries
        w8(b + RIRBSIZE, r8(b + RIRBSIZE) & !3 | 2);
        w32(b + CORBLBASE, (self.control + CORB_AT) as u32);
        w32(b + CORBUBASE, ((self.control + CORB_AT) >> 32) as u32);
        w32(b + RIRBLBASE, (self.control + RIRB_AT) as u32);
        w32(b + RIRBUBASE, ((self.control + RIRB_AT) >> 32) as u32);
        w16(b + CORBWP, 0);
        w16(b + CORBRP, 0x8000);
        wait(1_000, || r16(b + CORBRP) & 0x8000 != 0);
        w16(b + CORBRP, 0);
        wait(1_000, || r16(b + CORBRP) & 0x8000 == 0);
        w16(b + RIRBWP, 0x8000);
        // One answer at a time; its "interrupt" flag is only looked at (INTCTL is 0),
        // but QEMU waits for it to be cleared before it takes the next command.
        w16(b + RINTCNT, 1);
        w8(b + RIRBCTL, 0b11);
        w8(b + CORBCTL, 0b10);
        if present == 0 {
            return Err("no sound chip answered on the HD Audio link".into());
        }
        Ok(present)
    }

    /// PCI Express capability, Device Control bit 11: "no snoop".
    fn allow_snoop(&self) {
        if self.dev.read(0x04) >> 16 & 0x10 == 0 {
            return;
        }
        let mut cap = (self.dev.read(0x34) & 0xFC) as u8;
        for _ in 0..48 {
            if cap == 0 {
                return;
            }
            let h = self.dev.read(cap);
            if h & 0xFF == 0x10 {
                let ctl = self.dev.read(cap + 8);
                self.dev.write(cap + 8, ctl & 0xFFFF & !(1 << 11));
                return;
            }
            cap = (h >> 8 & 0xFC) as u8;
        }
    }

    /// One codec command: 20 bits of verb and value for node `nid`.
    fn command(&mut self, addr: u8, nid: u8, verb: u32) -> Option<u32> {
        let b = self.base;
        let before = r16(b + RIRBWP) & 0xFF;
        let slot = (r16(b + CORBWP) & 0xFF) + 1 & 0xFF;
        w32(self.control + CORB_AT + slot as u64 * 4, (addr as u32) << 28 | (nid as u32) << 20 | verb & 0xF_FFFF);
        fence(Ordering::SeqCst);
        w16(b + CORBWP, slot);
        let mut at = before;
        let end = crate::time::uptime_us() + 20_000;
        loop {
            while at != r16(b + RIRBWP) & 0xFF {
                at = at + 1 & 0xFF;
                fence(Ordering::SeqCst);
                let e = self.control + RIRB_AT + at as u64 * 8;
                let (answer, from) = (r32(e), r32(e + 4));
                w8(b + RIRBSTS, 0b101);
                // Bit 4: something the codec said by itself.
                if from & 0x10 == 0 && from & 0xF == addr as u32 {
                    return Some(answer);
                }
            }
            if crate::time::uptime_us() > end {
                self.timeouts += 1;
                w8(b + RIRBSTS, 0b101);
                return None;
            }
            crate::time::busy_wait_us(2);
        }
    }

    fn verb(&mut self, nid: u8, verb: u32, value: u8) -> u32 {
        self.command(self.codec.addr, nid, verb << 8 | value as u32).unwrap_or(0)
    }

    fn verb16(&mut self, nid: u8, verb: u32, value: u16) {
        self.command(self.codec.addr, nid, verb << 16 | value as u32);
    }

    /// Any verb, for the `sound verb` command: `verb` is 12 bits with an 8-bit value or
    /// 4 bits with a 16-bit one.
    pub fn raw_verb(&mut self, nid: u8, verb: u32, value: u32) -> Option<u32> {
        let v = if verb > 0xF { (verb & 0xFFF) << 8 | value & 0xFF } else { verb << 16 | value & 0xFFFF };
        self.command(self.codec.addr, nid, v)
    }

    /// Read what codec `addr` says about itself and find its outputs.
    fn read_codec(&mut self, addr: u8) -> Result<Codec, String> {
        let mut param = |nid: u8, p: u32| self.command(addr, nid, GET_PARAM << 8 | p);
        let vendor = param(0, P_VENDOR).ok_or("no answer")?;
        let revision = param(0, P_REVISION).unwrap_or(0);
        let groups = param(0, P_NODES).unwrap_or(0);
        let (first, count) = ((groups >> 16) as u8, groups as u8);
        let group = (0..count)
            .map(|i| first.wrapping_add(i))
            .find(|&g| param(g, P_GROUP).is_some_and(|t| t & 0xFF == 1))
            .ok_or("no audio function")?;
        // Awake first: some codecs only describe themselves properly then.
        self.command(addr, group, SET_POWER << 8);
        crate::time::busy_wait_us(10_000);

        let mut param = |nid: u8, p: u32| self.command(addr, nid, GET_PARAM << 8 | p).unwrap_or(0);
        let nodes = param(group, P_NODES);
        let (group_in, group_out) = (param(group, P_AMP_IN), param(group, P_AMP_OUT));
        let (first, count) = ((nodes >> 16) as u8, nodes as u8);
        let mut widgets = Vec::new();
        for nid in (0..count).map(|i| first.wrapping_add(i)) {
            let mut param = |p: u32| self.command(addr, nid, GET_PARAM << 8 | p).unwrap_or(0);
            let caps = param(P_WIDGET);
            let kind = match caps >> 20 & 0xF {
                0 => Kind::Dac,
                1 => Kind::Adc,
                2 => Kind::Mixer,
                3 => Kind::Selector,
                4 => Kind::Pin,
                _ => Kind::Other,
            };
            // Bit 3: its own amplifier values, otherwise the group's.
            let own = caps & 1 << 3 != 0;
            let amp_in = if caps & 1 << 1 == 0 { 0 } else if own { param(P_AMP_IN) } else { group_in };
            let amp_out = if caps & 1 << 2 == 0 { 0 } else if own { param(P_AMP_OUT) } else { group_out };
            let pin_caps = if kind == Kind::Pin { param(P_PIN) } else { 0 };
            let conn_len = if caps & 1 << 8 != 0 { param(P_CONNS) } else { 0 };
            let config = if kind == Kind::Pin { self.command(addr, nid, GET_CONFIG << 8).unwrap_or(0) } else { 0 };
            let conns = self.connections(addr, nid, conn_len);
            widgets.push(Widget { nid, kind, caps, pin_caps, config, amp_in, amp_out, conns });
        }
        let paths = find_paths(&widgets);
        let mic = find_mic(&widgets);
        Ok(Codec { addr, group, vendor, revision, widgets, paths, mic })
    }

    fn connections(&mut self, addr: u8, nid: u8, len: u32) -> Vec<u8> {
        let count = (len & 0x7F) as usize;
        let mut list: Vec<u8> = Vec::new();
        // Long form (16-bit entries) only exists for codecs with more than 127 nodes.
        if len & 0x80 != 0 {
            return list;
        }
        let mut i = 0;
        while i < count {
            let Some(four) = self.command(addr, nid, GET_CONN_LIST << 8 | i as u32) else { break };
            for (k, e) in four.to_le_bytes().into_iter().enumerate() {
                if i + k >= count {
                    break;
                }
                let n = e & 0x7F;
                // Bit 7: a range from the entry before up to this one.
                match (e & 0x80 != 0, list.last().copied()) {
                    (true, Some(from)) => list.extend(from.saturating_add(1)..=n),
                    _ => list.push(n),
                }
            }
            i += 4;
        }
        list
    }

    /// Switch every output's path on: power, amplifiers at 0 dB, connections, converters.
    fn set_up_paths(&mut self) {
        let group = self.codec.group;
        self.verb(group, SET_POWER, 0);
        crate::time::busy_wait_us(10_000);
        struct Step {
            nid: u8,
            kind: Kind,
            caps: u32,
            amp_in: u32,
            amp_out: u32,
            pin_caps: u32,
            /// Which connection leads on towards the converter, and out of how many.
            input: Option<(usize, usize)>,
            out: Out,
        }
        let c = &self.codec;
        let mut steps: Vec<Step> = Vec::new();
        for p in &c.paths {
            for (i, nid) in p.nodes.iter().enumerate() {
                let Some(w) = c.widgets.iter().find(|w| w.nid == *nid) else { continue };
                let input = p.nodes.get(i + 1).and_then(|n| Some((w.conns.iter().position(|c| c == n)?, w.conns.len())));
                steps.push(Step { nid: w.nid, kind: w.kind, caps: w.caps, amp_in: w.amp_in, amp_out: w.amp_out, pin_caps: w.pin_caps, input, out: p.out });
            }
        }
        // Converters first, pins last, so nothing is let through to the speakers before
        // it is set up.
        for s in steps.iter().rev() {
            if s.caps & 1 << 10 != 0 {
                self.verb(s.nid, SET_POWER, 0);
            }
            if s.kind == Kind::Dac {
                self.verb16(s.nid, SET_FORMAT, FORMAT);
                self.verb(s.nid, SET_STREAM, (TAG << 4) as u8);
            }
            if let Some((index, of)) = s.input {
                // Mixers take all their inputs; the others have a switch.
                if s.kind != Kind::Mixer && of > 1 {
                    self.verb(s.nid, SET_CONN, index as u8);
                }
                if s.amp_in != 0 {
                    // Input amplifier, both sides, at 0 dB.
                    self.verb16(s.nid, SET_AMP, 0x7000 | (index as u16 & 0xF) << 8 | (s.amp_in & 0x7F) as u16);
                }
            }
            if s.amp_out != 0 {
                self.verb16(s.nid, SET_AMP, 0xB000 | (s.amp_out & 0x7F) as u16);
            }
            if s.kind == Kind::Pin {
                if s.pin_caps & 1 << 16 != 0 {
                    // The external amplifier's power (EAPD).
                    let was = self.verb(s.nid, GET_EAPD, 0) as u8;
                    self.verb(s.nid, SET_EAPD, was & 0x7 | 0x2);
                }
                self.verb(s.nid, SET_PIN, pin_control(s.out, s.pin_caps, true));
            }
        }
        self.headphones = false;
        self.check_headphones();
    }

    /// Something plugged into the headphone socket switches the speakers off, and back.
    /// Returns the new state when it has changed.
    pub fn check_headphones(&mut self) -> Option<bool> {
        let sockets: Vec<(u8, u32)> = self.pins(|p| p.out == Out::Headphones && p.detects);
        let mut plugged = false;
        for (nid, caps) in sockets {
            if caps & 2 != 0 {
                self.verb(nid, PIN_SENSE_MEASURE, 0);
            }
            plugged |= self.verb(nid, GET_PIN_SENSE, 0) & 1 << 31 != 0;
        }
        if plugged == self.headphones {
            return None;
        }
        self.headphones = plugged;
        for (nid, caps) in self.pins(|p| p.out == Out::Speaker) {
            self.verb(nid, SET_PIN, pin_control(Out::Speaker, caps, !plugged));
        }
        Some(plugged)
    }

    fn pins(&self, want: impl Fn(&Path) -> bool) -> Vec<(u8, u32)> {
        let caps = |nid: u8| self.codec.widgets.iter().find(|w| w.nid == nid).map_or(0, |w| w.pin_caps);
        self.codec.paths.iter().filter(|p| want(p)).filter_map(|p| p.nodes.first().map(|&n| (n, caps(n)))).collect()
    }

    // ---- the stream ----

    fn stop(&mut self) {
        stop_dma(self.sd);
        self.running = false;
    }

    /// Stop playing and clear the ring.
    pub fn stop_stream(&mut self) {
        self.stop();
        self.silence(0, RING_FRAMES);
    }

    /// Start playing the ring from its beginning (`write` some sound first).
    pub fn start_stream(&mut self) -> Result<(), String> {
        self.stop();
        start_dma(self.sd, self.bdl, FORMAT, TAG)?;
        self.last_pos = 0;
        self.running = true;
        Ok(())
    }

    pub fn running(&self) -> bool {
        self.running
    }

    /// Frames played since the last call.
    pub fn advanced(&mut self) -> usize {
        let pos = r32(self.sd + SD_LPIB) as usize / 4 % RING_FRAMES;
        let n = (pos + RING_FRAMES - self.last_pos) % RING_FRAMES;
        self.last_pos = pos;
        n
    }

    /// Put `sound` (left, right, left...) in the ring from frame `at` on.
    pub fn write(&mut self, at: usize, sound: &[i16]) {
        for (i, f) in sound.chunks_exact(2).enumerate() {
            self.put(at + i, f[0] as u16 as u32 | (f[1] as u16 as u32) << 16);
        }
        fence(Ordering::SeqCst);
    }

    pub fn silence(&mut self, at: usize, frames: usize) {
        for i in 0..frames.min(RING_FRAMES) {
            self.put(at + i, 0);
        }
        fence(Ordering::SeqCst);
    }

    fn put(&self, frame: usize, v: u32) {
        let f = frame % RING_FRAMES;
        w32(self.ring[f / (PAGE / 4)] + (f % (PAGE / 4)) as u64 * 4, v);
    }

    // ---- the microphone ----

    /// Set up the way from the microphone and start recording into its ring.
    pub fn start_mic(&mut self) -> Result<(), String> {
        let (Some(mic), Some(cap)) = (self.codec.mic.as_ref(), self.capture.as_ref()) else {
            return Err("no microphone found".into());
        };
        if cap.running {
            return Ok(());
        }
        let (sd, bdl) = (cap.sd, cap.bdl);
        let format = if mic.channels == 2 { FORMAT } else { FORMAT_MONO };
        let nodes = mic.nodes.clone();
        for (i, &nid) in nodes.iter().enumerate() {
            let Some(w) = self.codec.widgets.iter().find(|w| w.nid == nid) else { continue };
            let (kind, caps, pin_caps, amp_in, amp_out) = (w.kind, w.caps, w.pin_caps, w.amp_in, w.amp_out);
            let of = w.conns.len();
            let index = nodes.get(i + 1).and_then(|n| w.conns.iter().position(|c| c == n)).unwrap_or(0);
            if caps & 1 << 10 != 0 {
                self.verb(nid, SET_POWER, 0);
            }
            if kind == Kind::Adc {
                self.verb16(nid, SET_FORMAT, format);
                self.verb(nid, SET_STREAM, (MIC_TAG << 4) as u8);
            }
            if kind != Kind::Mixer && kind != Kind::Pin && of > 1 {
                self.verb(nid, SET_CONN, index as u8);
            }
            if amp_in != 0 {
                // At 0 dB; a mixer's other inputs are muted. (`sound.rs` makes it louder.)
                for k in 0..if kind == Kind::Mixer { of } else { 0 } {
                    self.verb16(nid, SET_AMP, 0x7080 | (k as u16 & 0xF) << 8);
                }
                self.verb16(nid, SET_AMP, 0x7000 | (index as u16 & 0xF) << 8 | (amp_in & 0x7F) as u16);
            }
            if amp_out != 0 && kind != Kind::Pin {
                self.verb16(nid, SET_AMP, 0xB000 | (amp_out & 0x7F) as u16);
            }
            if kind == Kind::Pin {
                // Power for the microphone, where the pin can give it: 80% or else 50%.
                let bias = if pin_caps & 1 << 12 != 0 { 4 } else if pin_caps & 1 << 9 != 0 { 1 } else { 0 };
                self.verb(nid, SET_PIN, PIN_IN as u8 | bias);
            }
        }
        stop_dma(sd);
        start_dma(sd, bdl, format, MIC_TAG)?;
        if let Some(c) = self.capture.as_mut() {
            // Go on counting from the start of the ring (twice as long for one channel).
            c.total = c.total.next_multiple_of(2 * RING_FRAMES);
            (c.from, c.last_pos, c.running) = (c.total, 0, true);
        }
        Ok(())
    }

    pub fn stop_mic(&mut self) {
        let Some(c) = self.capture.as_mut().filter(|c| c.running) else { return };
        c.running = false;
        stop_dma(c.sd);
        if let Some((adc, pin)) = self.codec.mic.as_ref().and_then(|m| Some((*m.nodes.first()?, *m.nodes.last()?))) {
            self.verb(adc, SET_STREAM, 0);
            self.verb(pin, SET_PIN, 0);
        }
    }

    pub fn mic_running(&self) -> bool {
        self.capture.as_ref().is_some_and(|c| c.running)
    }

    /// How many frames were recorded up to now. To be asked at least three times a second
    /// while recording, or a turn of the ring is missed.
    pub fn recorded(&mut self) -> usize {
        let frame = self.codec.mic.as_ref().map_or(2, |m| m.channels) * 2;
        let Some(c) = self.capture.as_mut() else { return 0 };
        if c.running {
            let len = RING_PAGES * PAGE / frame;
            let pos = r32(c.sd + SD_LPIB) as usize / frame % len;
            c.total += (pos + len - c.last_pos) % len;
            c.last_pos = pos;
        }
        c.total.saturating_sub(MIC_BEHIND).max(c.from)
    }

    /// Add the frames recorded from `at` on to `out`, up to 1024 of them. Returns where to go
    /// on; that is further when frames were lost (the reader came too late).
    pub fn read_mic(&mut self, at: usize, out: &mut Vec<[i16; 2]>) -> usize {
        let end = self.recorded();
        let mono = self.codec.mic.as_ref().is_some_and(|m| m.channels == 1);
        let Some(c) = self.capture.as_ref() else { return at };
        // Only as old as half the ring: the rest may be overwritten while it is read.
        let from = at.max(c.from).max(end.saturating_sub(RING_FRAMES / 2));
        let end = end.min(from + 1024);
        for i in from..end {
            if mono {
                let i = i % (RING_FRAMES * 2);
                let v = r16(c.ring[i / (PAGE / 2)] + (i % (PAGE / 2)) as u64 * 2) as i16;
                out.push([v, v]);
            } else {
                let i = i % RING_FRAMES;
                let v = r32(c.ring[i / (PAGE / 4)] + (i % (PAGE / 4)) as u64 * 4);
                out.push([v as i16, (v >> 16) as i16]);
            }
        }
        end.max(from)
    }

    // ---- sleep ----

    /// Quiet and off, before the controller goes to low power (which forgets everything).
    pub fn shut(&mut self) {
        self.stop_stream();
        self.stop_mic();
        for (nid, _) in self.pins(|_| true) {
            self.verb(nid, SET_PIN, 0);
        }
        let group = self.codec.group;
        if group != 0 {
            self.verb(group, SET_POWER, 3);
        }
        let b = self.base;
        w8(b + CORBCTL, 0);
        w8(b + RIRBCTL, 0);
        wait(1_000, || r8(b + CORBCTL) & 2 == 0 && r8(b + RIRBCTL) & 2 == 0);
        w32(b + GCTL, r32(b + GCTL) & !1);
    }

    /// Off until the next sound.
    pub fn rest(&mut self) {
        self.shut();
        self.resting = true;
    }

    /// Start again after `shut` or `rest`.
    pub fn reopen(&mut self) -> Result<(), String> {
        self.resting = false;
        self.dev.enable();
        let present = self.reset()?;
        if present & 1 << self.codec.addr == 0 {
            return Err("the sound chip didn't come back".into());
        }
        self.set_up_paths();
        Ok(())
    }

    // ---- reports ----

    pub fn summary(&self) -> String {
        let c = &self.codec;
        let outs: Vec<String> = c
            .paths
            .iter()
            .map(|p| format!("{:?} ({})", p.out, p.nodes.iter().map(|n| format!("{n:#04x}")).collect::<Vec<_>>().join(" < ")))
            .collect();
        format!(
            "{} on {:04x}:{:04x}, outputs: {}; microphone: {}{}{}",
            codec_name(c.vendor), self.dev.vendor, self.dev.device,
            outs.join(", "),
            c.mic.as_ref().map_or(String::from("none"), |m| format!("{} ({})", if m.built_in { "built in" } else { "socket" }, m.nodes.iter().map(|n| format!("{n:#04x}")).collect::<Vec<_>>().join(" < "))),
            if self.headphones { ", headphones plugged in" } else { "" },
            if self.timeouts > 0 { format!(", {} commands unanswered", self.timeouts) } else { String::new() },
        )
    }

    /// Its name, whether headphones are plugged in, whether there is a microphone.
    pub fn about(&self) -> (String, bool, bool) {
        (codec_name(self.codec.vendor), self.headphones, self.codec.mic.is_some() && self.capture.is_some())
    }

    /// Everything the codec says about itself, for working out a new machine.
    pub fn report(&self) -> Vec<String> {
        let c = &self.codec;
        let mut out = alloc::vec![format!("codec #{} {} ({:08x}, revision {:08x}), audio group {:#04x}", c.addr, codec_name(c.vendor), c.vendor, c.revision, c.group)];
        for w in &c.widgets {
            let mut line = format!("  {:#04x} {:<8} caps {:08x}", w.nid, format!("{:?}", w.kind), w.caps);
            if w.kind == Kind::Pin {
                line += &format!(" pin {:08x} config {:08x} ({})", w.pin_caps, w.config, config_text(w.config));
            }
            if w.amp_in != 0 {
                line += &format!(" amp-in {:08x}", w.amp_in);
            }
            if w.amp_out != 0 {
                line += &format!(" amp-out {:08x}", w.amp_out);
            }
            if !w.conns.is_empty() {
                line += &format!(" from {}", w.conns.iter().map(|n| format!("{n:#04x}")).collect::<Vec<_>>().join(" "));
            }
            out.push(line);
        }
        out
    }
}

fn pin_control(out: Out, pin_caps: u32, on: bool) -> u8 {
    let mut v = 0;
    if on {
        v |= PIN_OUT;
        // The stronger amplifier headphones need, where the pin has one.
        if out == Out::Headphones && pin_caps & 1 << 3 != 0 {
            v |= PIN_HEADPHONE_AMP;
        }
    }
    v as u8
}

/// The outputs the maker wired up, speakers first, each with a way to a converter
/// (its own where there are enough).
fn find_paths(widgets: &[Widget]) -> Vec<Path> {
    let mut pins: Vec<(Out, &Widget)> = widgets
        .iter()
        // An output pin (pin capability bit 4) with something on it (connectivity 1 = nothing).
        .filter(|w| w.kind == Kind::Pin && w.pin_caps & 1 << 4 != 0 && w.config >> 30 != 1)
        .filter_map(|w| {
            let out = match w.config >> 20 & 0xF {
                0x0 => Out::LineOut,
                0x1 => Out::Speaker,
                0x2 => Out::Headphones,
                _ => return None,
            };
            Some((out, w))
        })
        .collect();
    pins.sort_by_key(|(out, _)| match out {
        Out::Speaker => 0,
        Out::Headphones => 1,
        Out::LineOut => 2,
    });
    let mut used: Vec<u8> = Vec::new();
    let mut paths = Vec::new();
    for (out, pin) in pins {
        let mut nodes = Vec::new();
        if !walk(widgets, pin.nid, &used, &mut nodes) && !walk(widgets, pin.nid, &[], &mut nodes) {
            continue;
        }
        used.extend(nodes.last());
        // Presence detect in the pin, not overruled by the configuration (bit 8), on a
        // real socket (connectivity 0).
        let detects = pin.pin_caps & 1 << 2 != 0 && pin.config & 1 << 8 == 0 && pin.config >> 30 == 0;
        paths.push(Path { out, nodes, detects });
    }
    paths
}

/// The built-in microphone, or else one in a socket, and the converter that can hear it.
fn find_mic(widgets: &[Widget]) -> Option<MicPath> {
    let mut found: Vec<MicPath> = Vec::new();
    // Digital converters (caps bit 9) are for HDMI and S/PDIF.
    for adc in widgets.iter().filter(|w| w.kind == Kind::Adc && w.caps & 1 << 9 == 0) {
        for pin in widgets {
            // An input pin (pin capability bit 5) with a microphone (0xA) wired to it.
            if pin.kind != Kind::Pin || pin.pin_caps & 1 << 5 == 0 || pin.config >> 30 == 1 || pin.config >> 20 & 0xF != 0xA {
                continue;
            }
            let mut nodes = Vec::new();
            if walk_to_pin(widgets, adc.nid, pin.nid, &mut nodes) {
                found.push(MicPath { nodes, built_in: pin.config >> 30 != 0, channels: 1 + (adc.caps & 1) as usize });
            }
        }
    }
    // The shortest way: fewer places for something to go wrong.
    found.into_iter().min_by_key(|m| (!m.built_in, m.nodes.len()))
}

/// Depth first from `nid` (a converter at first) to the pin `to`.
fn walk_to_pin(widgets: &[Widget], nid: u8, to: u8, path: &mut Vec<u8>) -> bool {
    let Some(w) = widgets.iter().find(|w| w.nid == nid) else { return false };
    if path.len() >= 6 || path.contains(&nid) {
        return false;
    }
    path.push(nid);
    let through = path.len() == 1 || matches!(w.kind, Kind::Mixer | Kind::Selector);
    if nid == to || through && w.conns.iter().any(|&c| walk_to_pin(widgets, c, to, path)) {
        return true;
    }
    path.pop();
    false
}

/// Depth first from `nid` to a converter not in `used`; `path` gets the way there.
fn walk(widgets: &[Widget], nid: u8, used: &[u8], path: &mut Vec<u8>) -> bool {
    let Some(w) = widgets.iter().find(|w| w.nid == nid) else { return false };
    // Codecs are a few levels deep; the limit also ends any loop.
    if path.len() >= 6 || path.contains(&nid) {
        return false;
    }
    path.push(nid);
    // Digital converters (caps bit 9) are for HDMI and S/PDIF.
    if w.kind == Kind::Dac && w.caps & 1 << 9 == 0 && !used.contains(&nid) {
        return true;
    }
    let through = path.len() == 1 || matches!(w.kind, Kind::Mixer | Kind::Selector);
    if through && w.conns.iter().any(|&c| walk(widgets, c, used, path)) {
        return true;
    }
    path.pop();
    false
}

fn codec_name(vendor: u32) -> String {
    match vendor >> 16 {
        // Realtek's part numbers are the last three digits, with few exceptions.
        0x10EC => format!("Realtek ALC{:03x}", vendor & 0xFFF),
        0x8086 => format!("Intel display sound {:04x}", vendor & 0xFFFF),
        0x1AF4 => "QEMU's sound chip".into(),
        _ => format!("sound chip {:04x}:{:04x}", vendor >> 16, vendor & 0xFFFF),
    }
}

fn config_text(c: u32) -> &'static str {
    if c >> 30 == 1 {
        return "nothing";
    }
    ["line out", "speaker", "headphones", "CD", "S/PDIF out", "digital out", "modem", "modem", "line in", "aux", "microphone", "phone", "S/PDIF in", "digital in", "reserved", "other"][(c >> 20 & 0xF) as usize]
}
