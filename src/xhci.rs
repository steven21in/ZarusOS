//! USB: a polled xHCI (USB 3) host controller driver, plus enough USB device setup to
//! use HID keyboards in boot protocol. The Surface Type Cover is a USB device inside,
//! connected to the chipset's xHCI controller.
//!
//! All DMA memory comes straight from the frame allocator: every physical page is
//! identity mapped, so a page's address is both the CPU pointer and the DMA address.

use crate::memory::frames;
use crate::{pci, sched, time};
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::fmt::Write;

const TRB_NORMAL: u32 = 1;
const TRB_SETUP: u32 = 2;
const TRB_DATA: u32 = 3;
const TRB_STATUS: u32 = 4;
const TRB_LINK: u32 = 6;
const TRB_ENABLE_SLOT: u32 = 9;
const TRB_ADDRESS_DEVICE: u32 = 11;
const TRB_CONFIGURE_EP: u32 = 12;
const TRB_EVALUATE_CTX: u32 = 13;
const EV_TRANSFER: u32 = 32;
const EV_COMMAND: u32 = 33;
const RING_TRBS: usize = 256;
/// This TRB and the next are parts of one transfer.
const TRB_CHAIN: u32 = 1 << 4;
/// The most `bulk_start` moves at once.
pub const CHAIN: usize = 64 << 10;

fn page() -> u64 {
    frames::alloc_frame().expect("out of memory for USB")
}

/// Memory for `bulk_start`.
pub fn chain_pages() -> Vec<u64> {
    (0..CHAIN / 4096).map(|_| page()).collect()
}

unsafe fn r32(a: u64) -> u32 {
    unsafe { (a as *const u32).read_volatile() }
}
unsafe fn w32(a: u64, v: u32) {
    unsafe { (a as *mut u32).write_volatile(v) }
}
fn w64(a: u64, v: u64) {
    unsafe {
        w32(a, v as u32);
        w32(a + 4, (v >> 32) as u32);
    }
}

#[derive(Clone, Copy, Default, Debug)]
pub struct Trb {
    pub param: u64,
    pub status: u32,
    pub control: u32,
}

impl Trb {
    fn kind(&self) -> u32 {
        (self.control >> 10) & 0x3F
    }
    fn code(&self) -> u32 {
        self.status >> 24
    }
    fn slot(&self) -> u8 {
        (self.control >> 24) as u8
    }
}

/// A producer ring (command or transfer ring) in one page, closed by a link TRB.
struct Ring {
    base: u64,
    index: usize,
    cycle: u32,
}

impl Ring {
    fn new() -> Ring {
        Ring { base: page(), index: 0, cycle: 1 }
    }

    /// Queue a TRB, returning its physical address.
    fn push(&mut self, trb: Trb) -> u64 {
        self.push_as(trb, true)
    }

    /// The same. Not `valid`: the controller doesn't take it until its cycle bit is turned.
    fn push_as(&mut self, trb: Trb, valid: bool) -> u64 {
        let addr = self.base + self.index as u64 * 16;
        unsafe {
            (addr as *mut u64).write_volatile(trb.param);
            w32(addr + 8, trb.status);
            w32(addr + 12, (trb.control & !1) | self.cycle ^ !valid as u32);
        }
        self.index += 1;
        if self.index == RING_TRBS - 1 {
            let link = self.base + self.index as u64 * 16;
            unsafe {
                (link as *mut u64).write_volatile(self.base);
                w32(link + 8, 0);
                w32(link + 12, TRB_LINK << 10 | trb.control & TRB_CHAIN | 1 << 1 | self.cycle); // toggle cycle
            }
            self.index = 0;
            self.cycle ^= 1;
        }
        addr
    }
}

#[derive(Clone, Copy, Debug)]
struct Endpoint {
    address: u8,
    max_packet: u16,
    interval: u8,
}

#[derive(Clone, Debug)]
pub struct Interface {
    number: u8,
    alt: u8,
    class: u8,
    subclass: u8,
    protocol: u8,
    int_in: Option<Endpoint>,
    bulk_in: Option<Endpoint>,
    bulk_out: Option<Endpoint>,
}

pub struct Controller {
    cap: u64,
    op: u64,
    run: u64,
    db: u64,
    ctx_size: u64,
    ports: u8,
    dcbaa: u64,
    cmd: Ring,
    ev_base: u64,
    ev_index: usize,
    ev_cycle: u32,
    usb2_ports: Vec<u8>,
    /// Events that arrived while waiting for a different one.
    pending: Vec<Trb>,
    /// Devices whose events `poll` leaves there (slots).
    left: Vec<u8>,
    pub log: Vec<String>,
}

/// A transfer under way (`bulk_start`): where its parts are on the ring.
pub struct Sent {
    places: Vec<u64>,
    len: usize,
    read: bool,
}

/// One attached USB device that we use.
pub struct Device {
    pub slot: u8,
    /// Root hub port the device (or the hub it hangs off) is plugged into.
    pub port: u8,
    pub speed: u8,
    /// Hub ports on the way from the root port (4 bits per tier), 0 if directly on it.
    route: u32,
    /// For full/low-speed devices behind a high-speed hub: (hub slot, hub port).
    tt: (u8, u8),
    /// For hubs: number of downstream ports (0 = not a hub).
    hub_ports: u8,
    /// Device class from the device descriptor.
    class: u8,
    pub vendor: u16,
    pub product: u16,
    pub name: String,
    ep0: Ring,
    in_ctx: u64,
    interfaces: Vec<Interface>,
    /// The raw configuration descriptor we chose (class drivers read extra descriptors).
    pub config: Vec<u8>,
    /// Highest endpoint context index configured so far.
    max_dci: u8,
}

/// An interrupt IN endpoint we keep a read queued on.
pub struct IntIn {
    pub slot: u8,
    dci: u8,
    ring: Ring,
    buf: u64,
    len: u32,
    /// Bytes in a full packet.
    packet: u32,
}

/// A boot-protocol keyboard or mouse.
pub struct Keyboard {
    ep: IntIn,
    pub interface: u8,
    pub name: String,
    last: [u8; 8],
    pub mouse: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Char(char),
    Enter,
    Backspace,
    Tab,
    Escape,
    Up,
    Down,
    Left,
    Right,
    /// A Windows-style shortcut: modifiers (`MOD_*`) and the HID usage of the key
    /// (0 = the Windows key pressed and let go on its own).
    Shortcut(u8, u8),
    /// A media key (volume, brightness, screen capture): its usage on the HID consumer
    /// page. What each does: desktop::media_key.
    Media(u16),
}

/// Media keys (HID consumer page) that do something.
pub const MEDIA_CAPTURE: u16 = 0x65;
pub const MEDIA_BRIGHTER: u16 = 0x6F;
pub const MEDIA_DIMMER: u16 = 0x70;
pub const MEDIA_MUTE: u16 = 0xE2;
pub const MEDIA_LOUDER: u16 = 0xE9;
pub const MEDIA_QUIETER: u16 = 0xEA;
pub const MEDIA_NEXT: u16 = 0xB5;
pub const MEDIA_PREVIOUS: u16 = 0xB6;
pub const MEDIA_STOP: u16 = 0xB7;
pub const MEDIA_PLAY: u16 = 0xCD;

/// The last keys pressed that aren't letters, digits or shortcuts (`bt keys`): which code
/// a keyboard's Fn keys send differs from one maker to the next. What is typed isn't kept.
static SPECIAL: spin::Mutex<alloc::collections::VecDeque<String>> = spin::Mutex::new(alloc::collections::VecDeque::new());

pub fn note_special(text: String) {
    let mut s = SPECIAL.lock();
    if s.len() >= 24 {
        s.pop_front();
    }
    s.push_back(alloc::format!("{:>8} ms  {text}", time::uptime_ms()));
}

pub fn special_keys() -> Vec<String> {
    SPECIAL.lock().iter().cloned().collect()
}

/// Media keys: those that went down, and whether any is still down (brightness and
/// volume repeat while held).
pub fn media(pressed: &[u16], any_down: bool, out: &mut Vec<Key>) {
    let mut held = HELD.lock();
    if !any_down && matches!(*held, Some((_, Key::Media(_), _))) {
        *held = None;
    }
    for &usage in pressed {
        let known = matches!(usage, MEDIA_CAPTURE | MEDIA_BRIGHTER | MEDIA_DIMMER | MEDIA_MUTE | MEDIA_LOUDER | MEDIA_QUIETER | MEDIA_NEXT | MEDIA_PREVIOUS | MEDIA_STOP | MEDIA_PLAY);
        note_special(alloc::format!("media key {usage:#x}{}", if known { "" } else { " (does nothing yet)" }));
        WIN_ALONE.store(false, core::sync::atomic::Ordering::Relaxed);
        if !known {
            continue;
        }
        let k = Key::Media(usage);
        out.push(k);
        *held = matches!(usage, MEDIA_BRIGHTER | MEDIA_DIMMER | MEDIA_LOUDER | MEDIA_QUIETER)
            .then(|| (0, k, time::uptime_ms() + REPEAT_DELAY_MS.load(core::sync::atomic::Ordering::Relaxed)));
    }
}

pub const MOD_CTRL: u8 = 1;
pub const MOD_SHIFT: u8 = 2;
pub const MOD_ALT: u8 = 4;
pub const MOD_WIN: u8 = 8;

/// The Windows key went down and nothing else was pressed with it (yet).
/// Modifier keys held right now (`MOD_*`), for Ctrl/Alt + click = right click.
pub static MODS_HELD: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(0);
static WIN_ALONE: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
/// When the Windows key went down (ms), and when a keyboard last (re)connected.
static WIN_DOWN_MS: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
static KB_CONNECTED_MS: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// A keyboard just (re)connected: its first reports can carry a stale Windows key
/// (a Bluetooth keyboard waking up opened Spotlight), so for a
/// moment the Windows key alone does nothing.
pub fn keyboard_connected() {
    KB_CONNECTED_MS.store(crate::time::uptime_ms(), core::sync::atomic::Ordering::Relaxed);
    WIN_ALONE.store(false, core::sync::atomic::Ordering::Relaxed);
}

impl Controller {
    fn op_r(&self, off: u64) -> u32 {
        unsafe { r32(self.op + off) }
    }
    fn op_w(&self, off: u64, v: u32) {
        unsafe { w32(self.op + off, v) }
    }
    fn portsc(&self, port: u8) -> u64 {
        self.op + 0x400 + 0x10 * (port as u64 - 1)
    }
    fn note(&mut self, s: String) {
        // (With the time: a slow start shows which device took it.)
        let s = alloc::format!("{:>6} ms  {s}", time::uptime_ms());
        crate::serial_log!("xhci: {s}");
        self.log.push(s);
    }

    pub fn init(dev: &pci::Device) -> Result<Controller, &'static str> {
        dev.enable();
        let cap = dev.bar(0).ok_or("no BAR0")?;
        let caplen = unsafe { r32(cap) } & 0xFF;
        let hcs1 = unsafe { r32(cap + 4) };
        let hcs2 = unsafe { r32(cap + 8) };
        let hcc1 = unsafe { r32(cap + 0x10) };
        let db = cap + (unsafe { r32(cap + 0x14) } & !3) as u64;
        let run = cap + (unsafe { r32(cap + 0x18) } & !0x1F) as u64;
        let op = cap + caplen as u64;
        let slots = (hcs1 & 0xFF) as u8;
        let ports = (hcs1 >> 24) as u8;
        let ctx_size = if hcc1 & (1 << 2) != 0 { 64 } else { 32 };

        let mut usb2_ports = Vec::new();
        // Extended capabilities: take ownership from the firmware, find USB2 ports.
        let mut xecp = cap + ((hcc1 >> 16) << 2) as u64;
        if hcc1 >> 16 != 0 {
            loop {
                let v = unsafe { r32(xecp) };
                match v & 0xFF {
                    1 => unsafe {
                        w32(xecp, v | 1 << 24); // OS owned
                        let deadline = time::deadline(1000);
                        while r32(xecp) & (1 << 16) != 0 && time::rdtsc() < deadline {
                            core::hint::spin_loop();
                        }
                        w32(xecp + 4, 0xE000_0000); // disable firmware SMIs, clear status
                    },
                    2 => {
                        let major = (v >> 24) as u8;
                        let d2 = unsafe { r32(xecp + 8) };
                        let (first, count) = ((d2 & 0xFF) as u8, ((d2 >> 8) & 0xFF) as u8);
                        if major == 2 {
                            usb2_ports.extend(first..first.saturating_add(count));
                        }
                    }
                    _ => {}
                }
                let next = (v >> 8) & 0xFF;
                if next == 0 {
                    break;
                }
                xecp += (next << 2) as u64;
            }
        }

        let mut c = Controller {
            cap,
            op,
            run,
            db,
            ctx_size,
            ports,
            dcbaa: page(),
            cmd: Ring::new(),
            ev_base: page(),
            ev_index: 0,
            ev_cycle: 1,
            usb2_ports,
            pending: Vec::new(), left: Vec::new(),
            log: Vec::new(),
        };

        // Stop and reset.
        c.op_w(0x00, c.op_r(0x00) & !1);
        let deadline = time::deadline(100);
        while c.op_r(0x04) & 1 == 0 && time::rdtsc() < deadline {}
        c.op_w(0x00, 1 << 1);
        let deadline = time::deadline(1000);
        while (c.op_r(0x00) & (1 << 1) != 0 || c.op_r(0x04) & (1 << 11) != 0) && time::rdtsc() < deadline {}
        if c.op_r(0x04) & (1 << 11) != 0 {
            return Err("controller did not come out of reset");
        }

        c.op_w(0x38, slots as u32); // CONFIG: enable all device slots
        // Scratchpad buffers the controller needs for itself.
        let scratch = ((hcs2 >> 21) & 0x1F) << 5 | (hcs2 >> 27);
        if scratch > 0 {
            let array = page();
            for i in 0..scratch.min(512) as u64 {
                unsafe { (array as *mut u64).add(i as usize).write(page()) };
            }
            unsafe { (c.dcbaa as *mut u64).write(array) };
        }
        w64(op + 0x30, c.dcbaa);
        w64(op + 0x18, c.cmd.base | 1);

        // Event ring: one segment of 256 TRBs.
        let erst = page();
        unsafe {
            (erst as *mut u64).write(c.ev_base);
            w32(erst + 8, RING_TRBS as u32);
        }
        let ir0 = run + 0x20;
        unsafe { w32(ir0 + 0x08, 1) };
        w64(ir0 + 0x18, c.ev_base);
        w64(ir0 + 0x10, erst);

        c.op_w(0x00, 1); // run
        let deadline = time::deadline(100);
        while c.op_r(0x04) & 1 != 0 && time::rdtsc() < deadline {}
        let _ = c.cap;
        let (version, s) = (unsafe { r32(cap) } >> 16, ctx_size);
        c.note(alloc::format!(
            "xHCI {:x}.{:02x}, {ports} ports, {slots} slots, {scratch} scratchpads, {s}-byte contexts, USB2 ports {:?}",
            version >> 8, version & 0xFF, c.usb2_ports
        ));
        Ok(c)
    }

    fn next_event(&mut self) -> Option<Trb> {
        if !self.pending.is_empty() {
            let e = self.pending.remove(0);
            return Some(e);
        }
        let addr = self.ev_base + self.ev_index as u64 * 16;
        let control = unsafe { r32(addr + 12) };
        if control & 1 != self.ev_cycle {
            return None;
        }
        let trb = Trb { param: unsafe { (addr as *const u64).read_volatile() }, status: unsafe { r32(addr + 8) }, control };
        self.ev_index += 1;
        if self.ev_index == RING_TRBS {
            self.ev_index = 0;
            self.ev_cycle ^= 1;
        }
        w64(self.run + 0x20 + 0x18, (self.ev_base + self.ev_index as u64 * 16) | 1 << 3);
        Some(trb)
    }

    /// Wait for an event matching `want`; others are kept for later.
    /// (A drive mostly answers within half a millisecond; a cheap stick takes many to write,
    /// and this thread sleeps then.)
    fn wait_event(&mut self, ms: u64, want: impl Fn(&Trb) -> bool) -> Option<Trb> {
        let deadline = time::deadline(ms);
        let soon = time::rdtsc() + time::tsc_per_ms() / 2;
        let mut skipped = Vec::new();
        let found = loop {
            match self.next_event() {
                Some(e) if want(&e) => break Some(e),
                Some(e) => {
                    if e.kind() == EV_TRANSFER {
                        skipped.push(e);
                    }
                }
                None if time::rdtsc() > deadline => break None,
                None if time::rdtsc() > soon && x86_64::instructions::interrupts::are_enabled() => sched::sleep_exact(1),
                None => relax(),
            }
        };
        self.pending.extend(skipped);
        found
    }

    fn ring(&self, slot: u8, target: u32) {
        unsafe { w32(self.db + slot as u64 * 4, target) };
    }

    fn command(&mut self, trb: Trb) -> Result<Trb, String> {
        let addr = self.cmd.push(trb);
        self.ring(0, 0);
        match self.wait_event(500, |e| e.kind() == EV_COMMAND && e.param == addr) {
            Some(e) if e.code() == 1 => Ok(e),
            Some(e) => Err(alloc::format!("command {} failed, code {}", trb.control >> 10 & 0x3F, e.code())),
            None => Err(alloc::format!("command {} timed out", trb.control >> 10 & 0x3F)),
        }
    }

    /// After a transfer timed out or failed, get the endpoint going again: reset it if it
    /// halted, stop it, and point it past whatever was left on its ring. Without this,
    /// one timeout leaves the ring out of step and every later transfer times out too.
    fn recover_ep(&mut self, slot: u8, dci: u8, ring: &Ring) -> String {
        let ep = (dci as u32) << 16 | (slot as u32) << 24;
        let mut notes = String::new();
        if let Err(e) = self.command(Trb { control: 14 << 10 | ep, ..Default::default() }) {
            let _ = write!(notes, "reset: {e}; ");
        }
        if let Err(e) = self.command(Trb { control: 15 << 10 | ep, ..Default::default() }) {
            let _ = write!(notes, "stop: {e}; ");
        }
        let deq = (ring.base + ring.index as u64 * 16) | ring.cycle as u64;
        if let Err(e) = self.command(Trb { param: deq, control: 16 << 10 | ep, ..Default::default() }) {
            let _ = write!(notes, "dequeue: {e}");
        }
        // Drop any late completions for this endpoint.
        self.pending.retain(|e| !(e.slot() == slot && ((e.control >> 16) & 0x1F) as u8 == dci));
        notes
    }

    /// Port status register of a root hub port (bit 0 connected, bit 17 connect changed).
    pub fn port_status(&self, port: u8) -> u32 {
        unsafe { r32(self.portsc(port)) }
    }

    /// Control transfer on endpoint 0. Returns bytes received.
    fn control(&mut self, dev: &mut Device, setup: [u8; 8], data: Option<&mut [u8]>) -> Result<usize, String> {
        self.control_wait(dev, setup, data, 500)
    }

    fn control_wait(&mut self, dev: &mut Device, setup: [u8; 8], data: Option<&mut [u8]>, ms: u64) -> Result<usize, String> {
        let len = data.as_ref().map_or(0, |d| d.len());
        let buf = if len > 0 { page() } else { 0 };
        let dir_in = setup[0] & 0x80 != 0;
        let trt = if len == 0 { 0 } else if dir_in { 3 } else { 2 };
        if let (false, Some(d)) = (dir_in, data.as_ref()) {
            unsafe { core::ptr::copy_nonoverlapping(d.as_ptr(), buf as *mut u8, len) };
        }
        dev.ep0.push(Trb { param: u64::from_le_bytes(setup), status: 8, control: TRB_SETUP << 10 | 1 << 6 | trt << 16 });
        if len > 0 {
            dev.ep0.push(Trb { param: buf, status: len as u32, control: TRB_DATA << 10 | (dir_in as u32) << 16 });
        }
        let status_in = len == 0 || !dir_in;
        let last = dev.ep0.push(Trb { param: 0, status: 0, control: TRB_STATUS << 10 | 1 << 5 | (status_in as u32) << 16 });
        self.ring(dev.slot, 1);
        let slot = dev.slot;
        let ev = self.wait_event(ms, |e| e.kind() == EV_TRANSFER && e.slot() == slot && ((e.control >> 16) & 0x1F) == 1 && (e.param == last || e.code() != 1));
        let result = match ev {
            Some(e) if e.code() == 1 || e.code() == 13 => {
                if let (true, Some(d)) = (dir_in, data) {
                    unsafe { core::ptr::copy_nonoverlapping(buf as *const u8, d.as_mut_ptr(), len) };
                }
                Ok(len)
            }
            Some(e) => {
                let r = self.recover_ep(slot, 1, &dev.ep0);
                Err(alloc::format!("transfer failed, code {} {r}", e.code()))
            }
            None => {
                let r = self.recover_ep(slot, 1, &dev.ep0);
                Err(alloc::format!("transfer timed out {r}"))
            }
        };
        if buf != 0 {
            frames::FRAMES.lock().free(buf);
        }
        // A failed or short control transfer may leave the status TRB's event behind.
        let _ = self.wait_event(5, |e| e.kind() == EV_TRANSFER && e.slot() == slot && ((e.control >> 16) & 0x1F) == 1 && e.param == last);
        result
    }

    fn reset_port(&mut self, port: u8) -> bool {
        let reg = self.portsc(port);
        let v = unsafe { r32(reg) };
        // Don't write 1 to the enable bit or the change bits (writing 1 clears them).
        unsafe { w32(reg, (v & !0x00FE_0002) | 1 << 4) };
        let deadline = time::deadline(500);
        while time::rdtsc() < deadline {
            let v = unsafe { r32(reg) };
            if v & (1 << 21) != 0 && v & (1 << 4) == 0 {
                unsafe { w32(reg, (v & !0x00FE_0002) | 1 << 21) }; // clear reset-change
                return v & (1 << 1) != 0;
            }
        }
        false
    }

    /// Find connected devices on the root ports and set them up.
    pub fn enumerate(&mut self) -> Vec<Device> {
        let mut found = Vec::new();
        let mut hubs = Vec::new();
        // After a controller reset, ports may be unpowered and devices take a while to
        // reappear (on QEMU it's instant, on real hardware it is not). Power every port,
        // then wait until the set of connected ports stops changing (up to 1.5 s).
        for port in 1..=self.ports {
            let reg = self.portsc(port);
            let v = unsafe { r32(reg) };
            if v & (1 << 9) == 0 {
                unsafe { w32(reg, (v & !0x00FE_0002) | 1 << 9) };
            }
        }
        let connected = |c: &Self| (1..=c.ports).filter(|&p| unsafe { r32(c.portsc(p)) } & 1 != 0).count();
        let deadline = time::deadline(1500);
        let mut last = connected(self);
        let mut stable_since = time::rdtsc();
        while time::rdtsc() < deadline {
            time::busy_wait_us(50_000);
            let now = connected(self);
            if now != last {
                last = now;
                stable_since = time::rdtsc();
            } else if time::rdtsc() - stable_since > 300 * time::tsc_per_ms() && now > 0 {
                break;
            }
        }
        let mut states = String::from("port status:");
        for port in 1..=self.ports {
            let v = unsafe { r32(self.portsc(port)) };
            if v & 1 != 0 || port <= 16 {
                let _ = write!(states, " {port}:{}", if v & 1 != 0 { "connected" } else if v & (1 << 9) != 0 { "-" } else { "off" });
            }
        }
        self.note(states);
        for port in 1..=self.ports {
            let v = unsafe { r32(self.portsc(port)) };
            if v & 1 == 0 {
                continue; // nothing connected
            }
            if self.usb2_ports.contains(&port) && !self.reset_port(port) {
                self.note(alloc::format!("port {port}: reset failed"));
                continue;
            }
            time::busy_wait_us(20_000);
            let v = unsafe { r32(self.portsc(port)) };
            if v & 2 == 0 {
                self.note(alloc::format!("port {port}: connected but not enabled ({v:#x})"));
                continue;
            }
            let speed = ((v >> 10) & 0xF) as u8;
            match self.setup_device(port, 0, speed, (0, 0)) {
                Ok(d) if d.is_hub() => hubs.push(d),
                Ok(d) => found.push(d),
                Err(e) => self.note(alloc::format!("port {port}: {e}")),
            }
        }
        // What is on the hubs, level by level: a hub needs up to a second after its ports get
        // power, and all hubs of a level take it at the same time.
        let mut tier = 1;
        while !hubs.is_empty() {
            hubs = self.setup_hubs(hubs, tier, &mut found);
            tier += 1;
        }
        found
    }

    fn setup_device(&mut self, port: u8, route: u32, speed: u8, tt: (u8, u8)) -> Result<Device, String> {
        let slot = self.command(Trb { control: TRB_ENABLE_SLOT << 10, ..Default::default() })?.slot();
        let out_ctx = page();
        unsafe { (self.dcbaa as *mut u64).add(slot as usize).write(out_ctx) };
        let mut dev = Device {
            slot,
            port,
            speed,
            route,
            tt,
            hub_ports: 0,
            class: 0,
            vendor: 0,
            product: 0,
            name: String::new(),
            ep0: Ring::new(),
            in_ctx: page(),
            interfaces: Vec::new(),
            config: Vec::new(),
            max_dci: 1,
        };
        let mps0: u32 = match speed {
            2 | 1 => 8, // low / full speed: start with 8, fixed below
            3 => 64,
            _ => 512,
        };
        self.fill_slot_ctx(&dev, 1);
        self.fill_ep0(&dev, mps0);
        self.set_add_flags(&dev, 0b11);
        self.command(Trb { param: dev.in_ctx, control: TRB_ADDRESS_DEVICE << 10 | (slot as u32) << 24, ..Default::default() })?;
        time::busy_wait_us(10_000);

        let mut d8 = [0u8; 8];
        self.control(&mut dev, [0x80, 6, 0, 1, 0, 0, 8, 0], Some(&mut d8))?;
        if speed <= 2 && d8[7] as u32 != mps0 && d8[7] != 0 {
            self.fill_ep0(&dev, d8[7] as u32);
            self.set_add_flags(&dev, 0b10);
            self.command(Trb { param: dev.in_ctx, control: TRB_EVALUATE_CTX << 10 | (slot as u32) << 24, ..Default::default() })?;
        }
        let mut dd = [0u8; 18];
        self.control(&mut dev, [0x80, 6, 0, 1, 0, 0, 18, 0], Some(&mut dd))?;
        dev.class = dd[4];
        dev.vendor = u16::from_le_bytes([dd[8], dd[9]]);
        dev.product = u16::from_le_bytes([dd[10], dd[11]]);
        if dd[15] != 0 {
            dev.name = self.string(&mut dev, dd[15]);
        }

        // Most devices have one configuration. Network adapters often have several
        // (e.g. a vendor one first and a standard CDC Ethernet one second): prefer the
        // standard one, since that's the one we have a driver for.
        let mut cfg = Vec::new();
        for index in 0..dd[17].clamp(1, 4) {
            let mut c9 = [0u8; 9];
            self.control(&mut dev, [0x80, 6, index, 2, 0, 0, 9, 0], Some(&mut c9))?;
            let total = u16::from_le_bytes([c9[2], c9[3]]).clamp(9, 4000) as usize;
            let mut this = vec![0u8; total];
            let tl = (total as u16).to_le_bytes();
            self.control(&mut dev, [0x80, 6, index, 2, 0, 0, tl[0], tl[1]], Some(&mut this))?;
            let is_net = parse_config(&this).iter().any(|i| i.class == 2 && matches!(i.subclass, 6 | 0x0D));
            if index == 0 || is_net {
                cfg = this;
            }
            if is_net {
                break;
            }
        }
        dev.interfaces = parse_config(&cfg);
        self.control(&mut dev, [0x00, 9, cfg[5], 0, 0, 0, 0, 0], None)?; // SET_CONFIGURATION
        dev.config = cfg;

        let place = if route == 0 { alloc::format!("port {port}") } else { alloc::format!("port {port}.{}", route_str(route)) };
        let mut line = alloc::format!(
            "{place}: {:04x}:{:04x} \"{}\" speed {speed}, interfaces:",
            dev.vendor, dev.product, dev.name
        );
        for i in &dev.interfaces {
            if i.alt != 0 {
                continue;
            }
            let _ = write!(line, " [{} class {:02x}.{:02x}.{:02x}{}]", i.number, i.class, i.subclass, i.protocol,
                if i.int_in.is_some() { " int-in" } else { "" });
        }
        self.note(line);
        Ok(dev)
    }

    pub fn string(&mut self, dev: &mut Device, index: u8) -> String {
        let mut buf = [0u8; 64];
        if self.control(dev, [0x80, 6, index, 3, 0x09, 0x04, 64, 0], Some(&mut buf)).is_err() {
            return String::new();
        }
        let len = (buf[0] as usize).min(64);
        let units: Vec<u16> = buf[2..len].chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        char::decode_utf16(units).map(|c| c.unwrap_or('?')).filter(|c| c.is_ascii() && !c.is_ascii_control()).collect()
    }

    fn ctx(&self, dev: &Device, index: u64) -> u64 {
        dev.in_ctx + index * self.ctx_size
    }

    fn set_add_flags(&self, dev: &Device, flags: u32) {
        unsafe {
            w32(dev.in_ctx, 0);
            w32(dev.in_ctx + 4, flags);
        }
    }

    fn fill_slot_ctx(&self, dev: &Device, entries: u32) {
        let s = self.ctx(dev, 1);
        let hub = (dev.hub_ports > 0) as u32;
        unsafe {
            w32(s, dev.route & 0xF_FFFF | (dev.speed as u32) << 20 | hub << 26 | entries << 27);
            w32(s + 4, (dev.port as u32) << 16 | (dev.hub_ports as u32) << 24);
            w32(s + 8, dev.tt.0 as u32 | (dev.tt.1 as u32) << 8);
            w32(s + 12, 0);
        }
    }

    /// Set up the ports of `hubs` (all `tier` deep) and the devices on them, which go into
    /// `found`; returns the hubs among them (3 levels at most).
    fn setup_hubs(&mut self, hubs: Vec<Device>, tier: u32, found: &mut Vec<Device>) -> Vec<Device> {
        let mut on = Vec::new();
        let mut power_wait = 0;
        for hub in hubs {
            if let Some((hub, ms)) = self.power_hub(hub, tier) {
                on.push((hub, 0u32));
                power_wait = power_wait.max(ms);
            }
        }
        if on.is_empty() {
            return Vec::new();
        }
        time::busy_wait_us(power_wait * 1000 + 100_000);
        // Wait for connections to settle (devices take a moment after power-on).
        let deadline = time::deadline(1500);
        let mut stable = time::rdtsc();
        while time::rdtsc() < deadline {
            let mut changed = false;
            for (hub, last) in on.iter_mut() {
                let mask = (1..=hub.hub_ports).filter(|&p| self.hub_port_status(hub, p).0 & 1 != 0).fold(0, |m, p| m | 1 << p);
                changed |= mask != *last;
                *last = mask;
            }
            if changed {
                stable = time::rdtsc();
            } else if time::rdtsc() - stable > 300 * time::tsc_per_ms() {
                break;
            }
            time::busy_wait_us(50_000);
        }
        let mut deeper = Vec::new();
        for (hub, connected) in on {
            for d in self.hub_devices(hub, connected, tier) {
                if d.is_hub() && tier < 3 { deeper.push(d) } else { found.push(d) }
            }
        }
        deeper
    }

    /// Get hub `hub` going and give its ports power. None: it didn't answer. Otherwise with
    /// how long (ms) its power needs to be good.
    fn power_hub(&mut self, mut hub: Device, tier: u32) -> Option<(Device, u64)> {
        let superspeed = hub.speed >= 4;
        // Hub descriptor: USB 2 type 0x29, USB 3 type 0x2A.
        let mut hd = [0u8; 12];
        let kind = if superspeed { 0x2A } else { 0x29 };
        if let Err(e) = self.control(&mut hub, [0xA0, 6, 0, kind, 0, 0, 12, 0], Some(&mut hd)) {
            self.note(alloc::format!("hub on port {}: no hub descriptor ({e})", hub.port));
            return None;
        }
        let ports = hd[2].min(15);
        let power_wait = (hd[5] as u64 * 2).max(20);
        hub.hub_ports = ports;
        self.fill_slot_ctx(&hub, hub.max_dci as u32);
        self.set_add_flags(&hub, 1);
        if let Err(e) = self.command(Trb { param: hub.in_ctx, control: TRB_CONFIGURE_EP << 10 | (hub.slot as u32) << 24, ..Default::default() }) {
            self.note(alloc::format!("hub on port {}: slot update failed ({e})", hub.port));
        }
        if superspeed {
            let _ = self.control(&mut hub, [0x20, 12, (tier - 1) as u8, 0, 0, 0, 0, 0], None); // SET_HUB_DEPTH
        }
        self.note(alloc::format!("hub {:04x}:{:04x} on port {} ({}), {ports} ports, power good after {power_wait} ms", hub.vendor, hub.product, hub.port,
            if superspeed { "USB 3" } else { "USB 2" }));
        for p in 1..=ports {
            let _ = self.control(&mut hub, [0x23, 3, 8, 0, p, 0, 0, 0], None); // SET_FEATURE PORT_POWER
        }
        Some((hub, power_wait))
    }

    /// Set up the devices on the ports `connected` (a bit for each) of `hub`.
    fn hub_devices(&mut self, mut hub: Device, connected: u32, tier: u32) -> Vec<Device> {
        let mut found = Vec::new();
        let superspeed = hub.speed >= 4;
        for p in 1..=hub.hub_ports {
            if connected & (1 << p) == 0 {
                continue;
            }
            // Reset the port (on USB 3 hubs this is a warm reset of the link).
            let _ = self.control(&mut hub, [0x23, 3, 4, 0, p, 0, 0, 0], None); // SET_FEATURE PORT_RESET
            let deadline = time::deadline(800);
            while time::rdtsc() < deadline {
                time::busy_wait_us(10_000);
                let status = self.hub_port_status(&mut hub, p);
                if status.1 & 0x10 != 0 && status.0 & 0x10 == 0 {
                    break; // reset done
                }
            }
            for feature in [16u8, 20, 25, 26, 29] {
                // clear the change bits: connection, reset, link state, config error, warm reset
                let _ = self.control(&mut hub, [0x23, 1, feature, 0, p, 0, 0, 0], None);
            }
            time::busy_wait_us(20_000);
            let st = self.hub_port_status(&mut hub, p).0;
            if st & 2 == 0 {
                self.note(alloc::format!("hub port {p}: connected but not enabled (status {st:#06x})"));
                continue;
            }
            let speed = if superspeed {
                4
            } else if st & (1 << 9) != 0 {
                2 // low
            } else if st & (1 << 10) != 0 {
                3 // high
            } else {
                1 // full
            };
            let route = hub.route | (p as u32) << ((tier - 1) * 4);
            // Full/low-speed devices behind a high-speed hub go through its transaction translator.
            let tt = if speed <= 2 && hub.speed == 3 { (hub.slot, p) } else if speed <= 2 { hub.tt } else { (0, 0) };
            match self.setup_device(hub.port, route, speed, tt) {
                Ok(d) => found.push(d),
                Err(e) => self.note(alloc::format!("hub port {p}: {e}")),
            }
        }
        found
    }

    /// (status, change) of a hub port.
    fn hub_port_status(&mut self, hub: &mut Device, port: u8) -> (u16, u16) {
        let mut b = [0u8; 4];
        match self.control(hub, [0xA3, 0, 0, 0, port, 0, 4, 0], Some(&mut b)) {
            Ok(_) => (u16::from_le_bytes([b[0], b[1]]), u16::from_le_bytes([b[2], b[3]])),
            Err(_) => (0, 0),
        }
    }

    fn fill_ep0(&self, dev: &Device, mps: u32) {
        let e = self.ctx(dev, 2);
        unsafe {
            w32(e, 0);
            w32(e + 4, 3 << 1 | 4 << 3 | mps << 16); // 3 retries, control endpoint
            (e as *mut u64).add(1).write_volatile(dev.ep0.base | 1);
            w32(e + 16, 8);
        }
    }

    /// Open an interrupt IN endpoint of an interface and queue the first read.
    fn open_int_in(&mut self, dev: &mut Device, ep: Endpoint, len: u32) -> Option<IntIn> {
        let mut e = self.open_ep(dev, ep, len, 7)?;
        self.queue_read(&mut e);
        Some(e)
    }

    /// Configure one endpoint. `ep_type`: 2 bulk OUT, 6 bulk IN, 7 interrupt IN.
    fn open_ep(&mut self, dev: &mut Device, ep: Endpoint, len: u32, ep_type: u32) -> Option<IntIn> {
        let dci = (ep.address & 0xF) * 2 + (ep.address >> 7);
        let ring = Ring::new();
        // Interval in 2^n * 125 us units (interrupt endpoints only).
        let interval = if ep_type != 7 {
            0
        } else if dev.speed <= 2 {
            let frames = (ep.interval.max(1) as u32) * 8;
            31 - frames.leading_zeros()
        } else {
            (ep.interval.clamp(1, 16) - 1) as u32
        };
        dev.max_dci = dev.max_dci.max(dci);
        self.fill_slot_ctx(dev, dev.max_dci as u32);
        let e = self.ctx(dev, dci as u64 + 1);
        unsafe {
            core::ptr::write_bytes(e as *mut u8, 0, self.ctx_size as usize);
            w32(e, interval << 16);
            w32(e + 4, 3 << 1 | ep_type << 3 | (ep.max_packet as u32) << 16);
            (e as *mut u64).add(1).write_volatile(ring.base | 1);
            let esit = if ep_type == 7 { (ep.max_packet as u32) << 16 } else { 0 };
            w32(e + 16, 8 | esit);
        }
        self.set_add_flags(dev, 1 | 1 << dci);
        if let Err(err) = self.command(Trb { param: dev.in_ctx, control: TRB_CONFIGURE_EP << 10 | (dev.slot as u32) << 24, ..Default::default() }) {
            self.note(alloc::format!("endpoint {:#x} setup failed: {err}", ep.address));
            return None;
        }
        Some(IntIn { slot: dev.slot, dci, ring, buf: page(), len, packet: (ep.max_packet as u32).max(8) })
    }

    /// Set up a boot-protocol keyboard (or mouse) interface for polling.
    pub fn keyboard(&mut self, dev: &mut Device) -> Option<Keyboard> {
        let iface = dev.interfaces.iter().find(|i| i.class == 3 && i.subclass == 1 && matches!(i.protocol, 1 | 2) && i.int_in.is_some())?.clone();
        let n = iface.number;
        let _ = self.control(dev, [0x21, 0x0B, 0, 0, n, 0, 0, 0], None); // SET_PROTOCOL boot
        let _ = self.control(dev, [0x21, 0x0A, 0, 0, n, 0, 0, 0], None); // SET_IDLE 0
        let ep = self.open_int_in(dev, iface.int_in?, 8)?;
        Some(Keyboard { ep, interface: n, name: dev.name.clone(), last: [0; 8], mouse: iface.protocol == 2 })
    }

    pub fn queue_read(&mut self, ep: &mut IntIn) {
        ep.ring.push(Trb { param: ep.buf, status: ep.len, control: TRB_NORMAL << 10 | 1 << 5 | 1 << 2 });
        self.ring(ep.slot, ep.dci as u32);
    }
}

fn parse_config(cfg: &[u8]) -> Vec<Interface> {
    let mut out: Vec<Interface> = Vec::new();
    let mut i = 0;
    while i + 2 <= cfg.len() {
        let (len, kind) = (cfg[i] as usize, cfg[i + 1]);
        if len < 2 || i + len > cfg.len() {
            break;
        }
        let d = &cfg[i..i + len];
        match kind {
            4 if len >= 9 => out.push(Interface { number: d[2], alt: d[3], class: d[5], subclass: d[6], protocol: d[7], int_in: None, bulk_in: None, bulk_out: None }),
            5 if len >= 7 => {
                if let Some(iface) = out.last_mut() {
                    let ep = Endpoint { address: d[2], max_packet: u16::from_le_bytes([d[4], d[5]]) & 0x7FF, interval: d[6] };
                    let is_in = d[2] & 0x80 != 0;
                    if d[3] & 3 == 2 && is_in && iface.bulk_in.is_none() {
                        iface.bulk_in = Some(ep);
                    }
                    if d[3] & 3 == 2 && !is_in && iface.bulk_out.is_none() {
                        iface.bulk_out = Some(ep);
                    }
                    if d[3] & 3 == 3 && is_in && iface.int_in.is_none() {
                        iface.int_in = Some(ep);
                    }
                }
            }
            _ => {}
        }
        i += len;
    }
    out
}

/// Keys pressed on real keyboards so far, for the UI tests (`uistate`).
pub static PRESSES: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

/// Turn a boot keyboard report into newly pressed keys (US layout).
pub fn decode(prev: &[u8; 8], now: &[u8; 8], out: &mut Vec<Key>) {
    use core::sync::atomic::Ordering;
    const CTRL_SHIFT: u8 = MOD_CTRL | MOD_SHIFT;
    let shift = now[0] & 0x22 != 0;
    // Left and right modifiers alike.
    let m = now[0] | now[0] >> 4;
    let mods = (m & 1) * MOD_CTRL + (m >> 1 & 1) * MOD_SHIFT + (m >> 2 & 1) * MOD_ALT + (m >> 3 & 1) * MOD_WIN;
    MODS_HELD.store(mods, Ordering::Relaxed);
    let (win_was, win_now) = (prev[0] & 0x88 != 0, now[0] & 0x88 != 0);
    let now_ms = crate::time::uptime_ms();
    if win_now && !win_was {
        let settled = now_ms.saturating_sub(KB_CONNECTED_MS.load(Ordering::Relaxed)) > 2000;
        WIN_ALONE.store(settled, Ordering::Relaxed);
        WIN_DOWN_MS.store(now_ms, Ordering::Relaxed);
        if !settled {
            crate::println!("keys: Windows key right after the keyboard connected: ignored");
        }
    }
    // A tap: down and up within a second, nothing else pressed.
    let quick = now_ms.saturating_sub(WIN_DOWN_MS.load(Ordering::Relaxed)) < 1000;
    if !win_now && win_was && WIN_ALONE.swap(false, Ordering::Relaxed) && quick && now[2..].iter().all(|&c| c < 4) {
        out.push(Key::Shortcut(MOD_WIN, 0));
    }
    let mut held = HELD.lock();
    // The held key was let go: stop repeating it.
    // (A media key isn't in this report: `media` lets it go.)
    if let Some((code, k, _)) = *held {
        if !matches!(k, Key::Media(_)) && !now[2..].contains(&code) {
            *held = None;
        }
    }
    for &code in &now[2..] {
        if code < 4 || prev[2..].contains(&code) {
            continue;
        }
        PRESSES.fetch_add(1, Ordering::Relaxed);
        WIN_ALONE.store(false, Ordering::Relaxed);
        // Function keys and other keys without a character, for `bt keys`.
        if matches!(code, 0x39..=0x48 | 0x53 | 0x65..) {
            note_special(alloc::format!("keyboard key {code:#x}, modifiers {mods:#x}"));
        } else if mods & (MOD_WIN | MOD_ALT) != 0 {
            note_special(alloc::format!("shortcut: modifiers {mods:#x}, key {code:#x}"));
        }
        // Mute and volume, as some keyboards send them with their ordinary keys.
        if let 0x7F..=0x81 = code {
            let k = Key::Media([MEDIA_MUTE, MEDIA_LOUDER, MEDIA_QUIETER][code as usize - 0x7F]);
            out.push(k);
            *held = None;
            continue;
        }
        // Windows key or Alt with a key, Ctrl+Shift+Esc, Print Screen, Ctrl with a letter,
        // digit, sign or Tab, Insert, Delete, Home, End, Page Up, Page Down, F2, F3, F5, F6 and
        // F11: a shortcut. So are Ctrl or Shift with an arrow, and Ctrl+Backspace.
        let ctrl = mods & MOD_CTRL != 0;
        if mods & (MOD_WIN | MOD_ALT) != 0
            || (mods == CTRL_SHIFT && code == 0x29)
            || (ctrl && matches!(code, 0x04..=0x27 | 0x2A | 0x2B | 0x2D..=0x38))
            || (mods != 0 && matches!(code, 0x4F..=0x52))
            || matches!(code, 0x3B | 0x3C | 0x3E | 0x3F | 0x44 | 0x46 | 0x49..=0x4E)
        {
            let k = Key::Shortcut(mods, code);
            out.push(k);
            // Those that move, remove or undo in text repeat while held.
            // (Alt+Shift+arrows select a block in the Text Editor.)
            let block = mods == MOD_ALT | MOD_SHIFT && matches!(code, 0x4F..=0x52);
            let again = block || mods & (MOD_WIN | MOD_ALT) == 0 && (matches!(code, 0x2A | 0x4A..=0x52) || (ctrl && matches!(code, 0x1A | 0x1C | 0x1D)));
            *held = again.then(|| (code, k, time::uptime_ms() + REPEAT_DELAY_MS.load(Ordering::Relaxed)));
            continue;
        }
        if let Some(k) = usage_to_key(code, shift) {
            out.push(k);
            // The newest key pressed repeats if it's held down.
            *held = Some((code, k, time::uptime_ms() + REPEAT_DELAY_MS.load(core::sync::atomic::Ordering::Relaxed)));
        }
    }
}

/// Key repeat for physical keyboards (USB and Bluetooth): the last key pressed, while
/// it's held down: (usage code, key, when it next repeats).
static HELD: spin::Mutex<Option<(u8, Key, u64)>> = spin::Mutex::new(None);
/// Key repeat: wait before the first repeat, then time between repeats (Bluetooth
/// window > Keyboard).
pub static REPEAT_DELAY_MS: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(500);
pub static REPEAT_EVERY_MS: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(40);

/// When the keyboards were last read to the end (uptime). While something holds that up (the
/// USB stick, a slow drawing), a key let go long ago still looks held: don't repeat it then.
static READ_AT: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
const READ_LATELY_MS: u64 = 30;

/// A keyboard went away: nothing is held any more.
pub fn release_keys() {
    *HELD.lock() = None;
}

/// Thread: send the held key again every 40 ms after the first half second.
pub fn repeat_loop() {
    loop {
        crate::sched::sleep_lazy(10, 64);
        let now = time::uptime_ms();
        let key = {
            let mut held = HELD.lock();
            match held.as_mut() {
                Some((_, k, next)) if now >= *next && now <= READ_AT.load(core::sync::atomic::Ordering::Relaxed) + READ_LATELY_MS => {
                    // Brightness and volume: a step at a time that the eye can follow.
                    let least = if matches!(k, Key::Media(_)) { 120 } else { 0 };
                    *next = now + REPEAT_EVERY_MS.load(core::sync::atomic::Ordering::Relaxed).max(least);
                    Some(*k)
                }
                _ => None,
            }
        };
        if let Some(k) = key {
            crate::input::key(k);
        }
    }
}

fn usage_to_key(code: u8, shift: bool) -> Option<Key> {
    const DIGITS: &[u8] = b"1234567890";
    const SHIFTED_DIGITS: &[u8] = b"!@#$%^&*()";
    let c = match code {
        0x04..=0x1D => {
            let c = (b'a' + code - 0x04) as char;
            if shift { c.to_ascii_uppercase() } else { c }
        }
        0x1E..=0x27 => (if shift { SHIFTED_DIGITS } else { DIGITS })[(code - 0x1E) as usize] as char,
        0x28 => return Some(Key::Enter),
        0x29 => return Some(Key::Escape),
        0x2A => return Some(Key::Backspace),
        0x2B => return Some(Key::Tab),
        0x2C => ' ',
        0x4F => return Some(Key::Right),
        0x50 => return Some(Key::Left),
        0x51 => return Some(Key::Down),
        0x52 => return Some(Key::Up),
        _ => {
            const PLAIN: &[(u8, char, char)] = &[
                (0x2D, '-', '_'), (0x2E, '=', '+'), (0x2F, '[', '{'), (0x30, ']', '}'), (0x31, '\\', '|'),
                (0x33, ';', ':'), (0x34, '\'', '"'), (0x35, '`', '~'), (0x36, ',', '<'), (0x37, '.', '>'),
                (0x38, '/', '?'),
            ];
            let &(_, a, b) = PLAIN.iter().find(|p| p.0 == code)?;
            if shift { b } else { a }
        }
    };
    Some(Key::Char(c))
}

/// Everything USB that is running, shared between the polling thread and the shell.
pub struct Usb {
    pub controllers: Vec<Controller>,
    keyboards: Vec<(usize, Keyboard)>,
    pub bluetooth: Option<crate::bluetooth::Link>,
    pub net: Option<crate::usbnet::Nic>,
}

pub static USB: spin::Mutex<Option<Usb>> = spin::Mutex::new(None);
/// What USB setup found, for the `usb` shell command.
pub static REPORT: spin::Mutex<Vec<String>> = spin::Mutex::new(Vec::new());

impl Usb {
    /// Handle finished transfers: keyboard reports become keys, Bluetooth data is
    /// reassembled into HCI events.
    pub fn poll(&mut self, keys: &mut Vec<Key>) {
        for ci in 0..self.controllers.len() {
            let mut left = Vec::new();
            while let Some(e) = self.controllers[ci].next_event() {
                if e.kind() != EV_TRANSFER {
                    continue;
                }
                if self.controllers[ci].left.contains(&e.slot()) {
                    left.push(e);
                    continue;
                }
                let ep = ((e.control >> 16) & 0x1F) as u8;
                let ok = e.code() == 1 || e.code() == 13;
                if let Some(nic) = self.net.as_mut().filter(|n| n.controller == ci && n.rx.slot == e.slot() && n.rx.dci == ep) {
                    if ok {
                        let frame = Controller::read_data(&nic.rx, e.status);
                        nic.received(frame);
                    } else {
                        nic.errors += 1;
                    }
                    self.controllers[ci].queue_read(&mut nic.rx);
                } else if let Some((_, kb)) = self.keyboards.iter_mut().find(|(c, k)| *c == ci && k.ep.slot == e.slot() && k.ep.dci == ep) {
                    if ok {
                        let mut report = [0u8; 8];
                        unsafe { core::ptr::copy_nonoverlapping(kb.ep.buf as *const u8, report.as_mut_ptr(), 8) };
                        if kb.mouse {
                            // Boot mouse: buttons, X and Y movement (signed bytes), wheel.
                            crate::input::pointer(crate::hid::PointerReport {
                                buttons: report[0],
                                dx: report[1] as i8 as i32,
                                dy: report[2] as i8 as i32,
                                wheel: report[3] as i8 as i32,
                                pan: 0,
                                tap: false,
                                right_side: false,
                            });
                        } else {
                            decode(&kb.last, &report, keys);
                            kb.last = report;
                        }
                    }
                    self.controllers[ci].queue_read(&mut kb.ep);
                } else if let Some(bt) = self.bluetooth.as_mut().filter(|b| b.controller == ci && b.events.slot == e.slot() && b.events.dci == ep) {
                    if ok {
                        let got = bt.events.len.saturating_sub(e.status & 0xFF_FFFF) as usize;
                        let mut chunk = vec![0u8; got];
                        unsafe { core::ptr::copy_nonoverlapping(bt.events.buf as *const u8, chunk.as_mut_ptr(), got) };
                        bt.receive(&chunk);
                    }
                    self.controllers[ci].queue_read(&mut bt.events);
                    // An event may need a quick reply (e.g. connection parameter request).
                    let c = &mut self.controllers[ci];
                    bt.flush_outgoing(c);
                } else if let Some(bt) = self.bluetooth.as_mut().filter(|b| b.controller == ci && b.acl_in.as_ref().is_some_and(|a| a.slot == e.slot() && a.dci == ep)) {
                    let acl = bt.acl_in.as_mut().unwrap();
                    if ok {
                        let got = acl.len.saturating_sub(e.status & 0xFF_FFFF) as usize;
                        let mut chunk = vec![0u8; got];
                        unsafe { core::ptr::copy_nonoverlapping(acl.buf as *const u8, chunk.as_mut_ptr(), got) };
                        bt.receive_acl(&chunk, keys);
                    }
                    let acl = bt.acl_in.as_mut().unwrap();
                    self.controllers[ci].queue_read(acl);
                    let c = &mut self.controllers[ci];
                    bt.flush_outgoing(c);
                }
            }
            self.controllers[ci].pending.extend(left);
        }
    }
}

/// Run `f` with the USB state locked. Interrupts stay on; only threads use this.
/// USB is suspended for sleep: drivers see "USB not running" until resume.
static SUSPENDED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
/// Endpoints we stopped for suspend, to restart on resume: (controller, slot, dci).
static STOPPED: spin::Mutex<Vec<(usize, u8, u8)>> = spin::Mutex::new(Vec::new());

impl Controller {
    /// Stop every running endpoint (the spec asks for this before suspending a port).
    fn stop_endpoints(&mut self) -> Vec<(u8, u8)> {
        let mut stopped = Vec::new();
        let max_slots = (self.op_r(0x38) & 0xFF) as u64;
        for slot in 1..=max_slots {
            // SAFETY: device context base array set up by init; entries are output contexts.
            let ctx = unsafe { (self.dcbaa as *const u64).add(slot as usize).read_volatile() } & !0x3F;
            if ctx == 0 {
                continue;
            }
            let entries = unsafe { r32(ctx) } >> 27;
            for dci in 2..=entries.min(31) as u64 {
                let state = unsafe { r32(ctx + dci * self.ctx_size) } & 7;
                if state != 1 {
                    continue; // not running
                }
                let ep = (dci as u32) << 16 | (slot as u32) << 24;
                if self.command(Trb { control: 15 << 10 | ep, ..Default::default() }).is_ok() {
                    stopped.push((slot as u8, dci as u8));
                }
            }
        }
        stopped
    }

    /// Write a link state to a root port (LWS set; change bits and enable left alone).
    fn set_link_state(&self, port: u8, pls: u32) {
        let reg = self.portsc(port);
        let v = unsafe { r32(reg) };
        unsafe { w32(reg, (v & !0x00FE_0002 & !(0xF << 5) & !(1 << 4)) | pls << 5 | 1 << 16) };
    }

    fn link_state(&self, port: u8) -> u32 {
        (unsafe { r32(self.portsc(port)) } >> 5) & 0xF
    }

    /// Suspend every enabled root port (U3); hubs pass it on to their devices.
    fn suspend_ports(&self) -> Vec<u8> {
        let mut done = Vec::new();
        for port in 1..=self.ports {
            let v = unsafe { r32(self.portsc(port)) };
            if v & 3 == 3 && self.link_state(port) == 0 {
                self.set_link_state(port, 3);
                done.push(port);
            }
        }
        let deadline = time::deadline(50);
        while done.iter().any(|&p| self.link_state(p) != 3) && time::rdtsc() < deadline {}
        done
    }

    fn resume_ports(&self) {
        let usb2: Vec<u8> = (1..=self.ports).filter(|&p| self.link_state(p) == 3 && self.usb2_ports.contains(&p)).collect();
        for &p in &usb2 {
            self.set_link_state(p, 15); // USB2: drive resume signalling
        }
        if !usb2.is_empty() {
            time::busy_wait_us(25_000);
        }
        for port in 1..=self.ports {
            if matches!(self.link_state(port), 3 | 15) {
                self.set_link_state(port, 0);
            }
        }
        let deadline = time::deadline(100);
        while (1..=self.ports).any(|p| matches!(self.link_state(p), 3 | 15)) && time::rdtsc() < deadline {}
        // Clear port link state change bits.
        for port in 1..=self.ports {
            let reg = self.portsc(port);
            let v = unsafe { r32(reg) };
            if v & (1 << 22) != 0 {
                unsafe { w32(reg, (v & !0x00FE_0002) | 1 << 22) };
            }
        }
    }
}

/// Sleep: stop all USB transfers and suspend the ports, so USB devices and the
/// controller stop touching memory. Drivers see "USB not running" meanwhile.
/// Test switch: also suspend the root ports (else only the endpoints are stopped).
pub static SUSPEND_PORTS: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(true);

pub fn suspend() -> String {
    if GIVEN_UP.load(core::sync::atomic::Ordering::SeqCst) {
        return String::from("USB is off");
    }
    // (A drive finishes what it is doing first.)
    let _drives = crate::usbstorage::pause();
    let mut g = USB.lock();
    let Some(u) = g.as_mut() else { return String::from("no USB") };
    SUSPENDED.store(true, core::sync::atomic::Ordering::SeqCst);
    let mut stopped = STOPPED.lock();
    let mut notes = Vec::new();
    for (ci, c) in u.controllers.iter_mut().enumerate() {
        let eps = c.stop_endpoints();
        let ports = if SUSPEND_PORTS.load(core::sync::atomic::Ordering::Relaxed) { c.suspend_ports() } else { Vec::new() };
        notes.push(alloc::format!("controller {ci}: {} endpoints stopped, ports {:?} suspended", eps.len(), ports));
        stopped.extend(eps.into_iter().map(|(s, d)| (ci, s, d)));
    }
    notes.join("; ")
}

/// Wake: resume the ports and restart the stopped endpoints.
pub fn resume() -> String {
    if !SUSPENDED.load(core::sync::atomic::Ordering::SeqCst) {
        return String::from("not suspended");
    }
    let mut g = USB.lock();
    let Some(u) = g.as_mut() else { return String::from("no USB") };
    let mut states = Vec::new();
    for c in u.controllers.iter_mut() {
        c.resume_ports();
        // Stop Endpoint reports the transfer it interrupted as "stopped" (codes 26, 27).
        // That transfer isn't finished: it carries on after the restart. Drop those
        // events, or the drivers would take them as failed transfers.
        let mut keep = core::mem::take(&mut c.pending);
        while let Some(e) = c.next_event() {
            keep.push(e);
        }
        keep.retain(|e| !(e.kind() == EV_TRANSFER && matches!(e.code(), 26 | 27)));
        c.pending = keep;
        states.push((1..=c.ports).map(|p| alloc::format!("{p}:{}", c.link_state(p))).collect::<Vec<_>>().join(" "));
    }
    let mut stopped = STOPPED.lock();
    for &(ci, slot, dci) in stopped.iter() {
        if let Some(c) = u.controllers.get(ci) {
            c.ring(slot, dci as u32); // doorbell restarts a stopped endpoint
        }
    }
    let n = stopped.len();
    stopped.clear();
    SUSPENDED.store(false, core::sync::atomic::Ordering::SeqCst);
    alloc::format!("{n} endpoints restarted; port link states {}", states.join(" | "))
}

/// The thread inside `with_usb` (0: none).
static HOLDER: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
/// The thread holding USB crashed (drivers.rs): it never comes back.
static GIVEN_UP: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

pub fn held_by(thread: u64) -> bool {
    HOLDER.load(core::sync::atomic::Ordering::SeqCst) == thread
}

pub fn given_up() -> bool {
    GIVEN_UP.load(core::sync::atomic::Ordering::SeqCst)
}

pub fn give_up() {
    GIVEN_UP.store(true, core::sync::atomic::Ordering::SeqCst);
}

pub fn with_usb<R>(f: impl FnOnce(&mut Usb) -> R) -> Option<R> {
    use core::sync::atomic::Ordering;
    // Bluetooth, the network adapter and the stick all share this lock, and a holder
    // may wait seconds for a device. The others sleep meanwhile, and get it in turn: one
    // who reads the stick all the time doesn't keep the keyboard out.
    static LINE: crate::line::Line = crate::line::Line::new();
    // The crash screen's report to the PC: the code that crashed may hold the lock.
    let crashed = crate::crash::CRASHED.load(Ordering::Relaxed) && !x86_64::instructions::interrupts::are_enabled();
    let end = time::deadline(1000);
    let stop = || SUSPENDED.load(Ordering::Relaxed) || GIVEN_UP.load(Ordering::Relaxed) || crashed && time::rdtsc() > end;
    let mut g = LINE.wait(|| USB.try_lock(), stop)?;
    HOLDER.store(sched::current_id(), Ordering::SeqCst);
    let r = g.as_mut().map(f);
    HOLDER.store(0, Ordering::SeqCst);
    drop(g);
    LINE.next();
    r
}

/// Wait a moment without burning the time slice (when we're allowed to switch).
fn relax() {
    if x86_64::instructions::interrupts::are_enabled() {
        sched::yield_now();
    } else {
        core::hint::spin_loop();
    }
}

impl Controller {
    /// Send a control transfer to a device kept by the caller.
    pub fn control_transfer(&mut self, dev: &mut Device, setup: [u8; 8], data: Option<&mut [u8]>) -> Result<usize, String> {
        self.control(dev, setup, data)
    }

    /// Control transfer with a chosen timeout.
    pub fn control_transfer_wait(&mut self, dev: &mut Device, setup: [u8; 8], data: Option<&mut [u8]>, ms: u64) -> Result<usize, String> {
        self.control_wait(dev, setup, data, ms)
    }

    /// Open an interface's bulk IN (with a read queued) and bulk OUT endpoints.
    pub fn open_bulk(&mut self, dev: &mut Device, iface: u8) -> Option<(IntIn, IntIn)> {
        let i = dev.interfaces.iter().find(|i| i.number == iface)?.clone();
        let (bin, bout) = (i.bulk_in?, i.bulk_out?);
        let mut rx = self.open_ep(dev, bin, bin.max_packet as u32, 6)?;
        self.queue_read(&mut rx);
        let tx = self.open_ep(dev, bout, 0, 2)?;
        Some((rx, tx))
    }

    /// Select an alternate setting of an interface and open its bulk endpoints, with
    /// reads of `rx_len` bytes (for network adapters, the data interface's alt 1).
    pub fn open_bulk_alt(&mut self, dev: &mut Device, iface: u8, rx_len: u32) -> Option<(IntIn, IntIn)> {
        let i = dev.interfaces.iter().find(|i| i.number == iface && i.bulk_in.is_some() && i.bulk_out.is_some())?.clone();
        if i.alt != 0 {
            self.control(dev, [0x01, 11, i.alt, 0, iface, 0, 0, 0], None).ok()?; // SET_INTERFACE
        }
        let (bin, bout) = (i.bulk_in?, i.bulk_out?);
        let mut rx = self.open_ep(dev, bin, rx_len, 6)?;
        self.queue_read(&mut rx);
        let tx = self.open_ep(dev, bout, 0, 2)?;
        Some((rx, tx))
    }

    /// Open an interface's bulk IN and OUT endpoints for synchronous use (no read queued;
    /// see `bulk_start`).
    pub fn open_bulk_sync(&mut self, dev: &mut Device, iface: u8) -> Option<(IntIn, IntIn)> {
        let i = dev.interfaces.iter().find(|i| i.number == iface && i.bulk_in.is_some() && i.bulk_out.is_some())?.clone();
        let (bin, bout) = (i.bulk_in?, i.bulk_out?);
        let rx = self.open_ep(dev, bin, 4096, 6)?;
        let tx = self.open_ep(dev, bout, 0, 2)?;
        Some((rx, tx))
    }

    /// Queue one transfer of `len` bytes (at most `CHAIN`) on a bulk endpoint, through `pages`:
    /// `out` to the device, or what it sends. `bulk_end` looks for its end. (A wait for each
    /// 4 KB of it took most of the time: with busy processors every one cost a time slice.)
    pub fn bulk_start(&mut self, ep: &mut IntIn, pages: &[u64], len: usize, out: Option<&[u8]>) -> Result<Sent, String> {
        let n = len.div_ceil(4096);
        if n == 0 || n > pages.len() || out.is_some_and(|o| o.len() != len) {
            return Err(String::from("bulk transfer of a wrong size"));
        }
        let part = |i: usize| (len - i * 4096).min(4096);
        if let Some(o) = out {
            for (d, &p) in o.chunks(4096).zip(pages) {
                // SAFETY: `pages` are whole pages of ours, identity mapped.
                unsafe { core::ptr::copy_nonoverlapping(d.as_ptr(), p as *mut u8, d.len()) };
            }
        }
        // The controller may look at the ring at any time, so the first part is made valid
        // last, when the others are there.
        let first = ep.ring.base + ep.ring.index as u64 * 16;
        let mut places = Vec::with_capacity(n);
        for (i, &p) in pages.iter().enumerate().take(n) {
            let after = (len - i * 4096 - part(i)) as u32;
            let last = i + 1 == n;
            let flags = if last { 1 << 5 } else { TRB_CHAIN } | if out.is_none() { 1 << 2 } else { 0 };
            let status = part(i) as u32 | after.div_ceil(ep.packet).min(31) << 17;
            places.push(ep.ring.push_as(Trb { param: p, status, control: TRB_NORMAL << 10 | flags }, i > 0));
        }
        core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
        // SAFETY: the TRB just written.
        unsafe { w32(first + 12, r32(first + 12) ^ 1) };
        self.ring(ep.slot, ep.dci as u32);
        Ok(Sent { places, len, read: out.is_none() })
    }

    /// Has the transfer `sent` on `ep` ended? What came, if it was a read: maybe less than
    /// asked for. It is waited for up to half a millisecond, or not at all, never asleep: USB
    /// is locked. `late`: give it up if not.
    pub fn bulk_end(&mut self, ep: &IntIn, pages: &[u64], sent: &Sent, wait: bool, late: bool) -> Option<Result<Vec<u8>, String>> {
        let (slot, dci) = (ep.slot, ep.dci);
        let Sent { places, len, read } = sent;
        let soon = time::rdtsc() + time::tsc_per_ms() / 2;
        let mut others = Vec::new();
        let e = loop {
            match self.next_event() {
                Some(e) if e.kind() == EV_TRANSFER && e.slot() == slot && ((e.control >> 16) & 0x1F) as u8 == dci && places.contains(&e.param) => break Some(e),
                Some(e) => {
                    if e.kind() == EV_TRANSFER {
                        others.push(e);
                    }
                }
                None if wait && time::rdtsc() < soon => relax(),
                None => break None,
            }
        };
        self.pending.extend(others);
        match e {
            None if !late => None,
            Some(e) if e.code() == 1 || e.code() == 13 && *read => {
                if !read {
                    return Some(Ok(Vec::new()));
                }
                let at = places.iter().position(|&p| p == e.param).unwrap_or(0);
                let got = at * 4096 + (len - at * 4096).min(4096).saturating_sub((e.status & 0xFF_FFFF) as usize);
                let mut v = Vec::with_capacity(got);
                for (i, &p) in pages.iter().enumerate().take(got.div_ceil(4096)) {
                    // SAFETY: as above; the device is done with them.
                    v.extend_from_slice(unsafe { core::slice::from_raw_parts(p as *const u8, (got - i * 4096).min(4096)) });
                }
                Some(Ok(v))
            }
            e => {
                let r = self.recover_ep(slot, dci, &ep.ring);
                Some(Err(e.map_or_else(|| alloc::format!("bulk transfer timed out {r}"), |e| alloc::format!("bulk transfer failed, code {} {r}", e.code()))))
            }
        }
    }

    /// The events of this device are for a thread that looks for them itself: `poll` leaves them.
    pub fn leave_to_it(&mut self, slot: u8) {
        self.left.push(slot);
    }

    /// Clear a stalled endpoint on the device side (CLEAR_FEATURE ENDPOINT_HALT) and
    /// reset our side of it.
    pub fn clear_halt(&mut self, dev: &mut Device, ep: &IntIn) {
        let address = (ep.dci / 2) | if ep.dci % 2 == 1 { 0x80 } else { 0 };
        let _ = self.recover_ep(ep.slot, ep.dci, &ep.ring);
        let _ = self.control(dev, [0x02, 1, 0, 0, address, 0, 0, 0], None);
    }

    /// Bytes received by the last completed read on `ep`, given its transfer event's
    /// residue; copies them out.
    pub fn read_data(ep: &IntIn, residue: u32) -> Vec<u8> {
        let got = ep.len.saturating_sub(residue & 0xFF_FFFF) as usize;
        let mut v = vec![0u8; got];
        unsafe { core::ptr::copy_nonoverlapping(ep.buf as *const u8, v.as_mut_ptr(), got) };
        v
    }

    /// Send data on a bulk OUT endpoint and wait until it has gone out.
    pub fn bulk_send(&mut self, ep: &mut IntIn, data: &[u8]) -> Result<(), String> {
        self.bulk_send_wait(ep, data, 500)
    }

    /// Like `bulk_send`, with a chosen timeout (firmware downloads can be slow).
    pub fn bulk_send_wait(&mut self, ep: &mut IntIn, data: &[u8], ms: u64) -> Result<(), String> {
        if data.len() > 4096 {
            return Err(String::from("bulk transfer too long"));
        }
        unsafe { core::ptr::copy_nonoverlapping(data.as_ptr(), ep.buf as *mut u8, data.len()) };
        let addr = ep.ring.push(Trb { param: ep.buf, status: data.len() as u32, control: TRB_NORMAL << 10 | 1 << 5 });
        self.ring(ep.slot, ep.dci as u32);
        let (slot, dci) = (ep.slot, ep.dci);
        match self.wait_event(ms, |e| e.kind() == EV_TRANSFER && e.slot() == slot && ((e.control >> 16) & 0x1F) as u8 == dci && e.param == addr) {
            Some(e) if e.code() == 1 => Ok(()),
            Some(e) => {
                let r = self.recover_ep(slot, dci, &ep.ring);
                Err(alloc::format!("bulk send failed, code {} {r}", e.code()))
            }
            None => {
                let r = self.recover_ep(slot, dci, &ep.ring);
                Err(alloc::format!("bulk send timed out {r}"))
            }
        }
    }

    pub fn open_interrupt_in(&mut self, dev: &mut Device, iface: u8, len: u32) -> Option<IntIn> {
        let ep = dev.interfaces.iter().find(|i| i.number == iface)?.int_in?;
        // One packet per read, so each completion is exactly one USB packet.
        let len = if len == 0 { ep.max_packet as u32 } else { len };
        self.open_int_in(dev, ep, len)
    }
}

fn route_str(route: u32) -> String {
    let mut s = String::new();
    let mut r = route;
    while r != 0 {
        if !s.is_empty() {
            s.push('.');
        }
        let _ = write!(s, "{}", r & 0xF);
        r >>= 4;
    }
    s
}

impl Device {
    fn is_hub(&self) -> bool {
        self.class == 9 || self.interfaces.iter().any(|i| i.class == 9)
    }

    /// (interface number, class, subclass, protocol) for each interface.
    pub fn interface_classes(&self) -> Vec<(u8, u8, u8, u8)> {
        self.interfaces.iter().map(|i| (i.number, i.class, i.subclass, i.protocol)).collect()
    }
}

/// Find xHCI controllers, set up keyboards and the Bluetooth chip, and keep polling.
pub fn start() -> Result<String, String> {
    let mut report = Vec::new();
    let devices = pci::scan();
    let mut controllers = Vec::new();
    let mut keyboards = Vec::new();
    let mut bt_device = None;
    let mut net_device = None;
    let mut storage_devices = Vec::new();
    for d in devices.iter().filter(|d| d.class == 0x0C && d.subclass == 0x03 && d.read(0x08) >> 8 & 0xFF == 0x30) {
        match Controller::init(d) {
            Ok(mut c) => {
                let devs = c.enumerate();
                for mut dev in devs {
                    if let Some(kb) = c.keyboard(&mut dev) {
                        c.note(alloc::format!("{} ready: \"{}\" (interface {})", if kb.mouse { "mouse" } else { "keyboard" }, kb.name, kb.interface));
                        keyboards.push((controllers.len(), kb));
                    } else if crate::usbstorage::is_storage(&dev) {
                        storage_devices.push((controllers.len(), dev));
                    } else if net_device.is_none() && crate::usbnet::is_network(&dev) {
                        net_device = Some((controllers.len(), dev));
                    } else if bt_device.is_none() && dev.interface_classes().iter().any(|i| (i.1, i.2, i.3) == (0xE0, 1, 1)) {
                        bt_device = Some((controllers.len(), dev));
                    }
                }
                report.append(&mut c.log);
                controllers.push(c);
            }
            Err(e) => report.push(alloc::format!("xHCI at {:02x}.{}: {e}", d.dev, d.func)),
        }
    }
    if controllers.is_empty() {
        report.push(String::from("no USB 3 (xHCI) controller found"));
        tell(&report);
        return Err(String::from("no controller found"));
    }
    let what = alloc::format!("{} controllers, {} keyboards and mice, {} drives", controllers.len(), keyboards.len(), storage_devices.len());
    *USB.lock() = Some(Usb { controllers, keyboards, bluetooth: None, net: None });
    sched::spawn_named("USB", poll_loop);
    *WAITING.lock() = Waiting { net: net_device, bluetooth: bt_device, storage: storage_devices };
    tell(&report);
    Ok(what)
}

/// What `start` found for the drivers that come after it (controller, device).
struct Waiting {
    net: Option<(usize, Device)>,
    bluetooth: Option<(usize, Device)>,
    storage: Vec<(usize, Device)>,
}
static WAITING: spin::Mutex<Waiting> = spin::Mutex::new(Waiting { net: None, bluetooth: None, storage: Vec::new() });

/// The drives on USB. An empty card reader takes a second or more to say so.
pub fn start_storage() -> Result<String, String> {
    let found = core::mem::take(&mut WAITING.lock().storage);
    if found.is_empty() {
        return Ok(String::from("none plugged in"));
    }
    let mut report = Vec::new();
    for (ci, dev) in found {
        report.extend(crate::usbstorage::start(ci, dev));
    }
    let said = report.join("; ");
    for l in &mut report {
        *l = alloc::format!("{:>6} ms  {l}", time::uptime_ms());
    }
    tell(&report);
    Ok(said)
}

pub fn start_network() -> Result<String, String> {
    let found = WAITING.lock().net.take();
    let Some((ci, dev)) = found else { return Ok(String::from("no adapter plugged in")) };
    let report = crate::usbnet::start(ci, dev);
    tell(&report);
    result(report)
}

pub fn start_bluetooth() -> Result<String, String> {
    let found = WAITING.lock().bluetooth.take();
    let Some((ci, dev)) = found else { return Ok(String::from("no chip found on USB")) };
    let report = crate::bluetooth::start(ci, dev);
    tell(&report);
    result(report)
}

/// What a driver told, in short: what went wrong, if anything did.
fn result(report: Vec<String>) -> Result<String, String> {
    let bad = |l: &&String| l.contains("could not") || l.contains("no data interface") || (l.starts_with("HCI reset:") && !l.ends_with(": ok"));
    match report.iter().find(bad) {
        Some(l) => Err(l.clone()),
        None => Ok(report.first().cloned().unwrap_or_default()),
    }
}

/// To the log, and remembered so that `usb` can show it again.
fn tell(lines: &[String]) {
    for line in lines {
        crate::tagged!(crate::framebuffer::colors::DIM, "  [usb]  ", "{line}");
    }
    REPORT.lock().extend(lines.iter().cloned());
}

fn poll_loop() {
    let mut keys = Vec::new();
    loop {
        keys.clear();
        with_usb(|u| u.poll(&mut keys));
        READ_AT.store(time::uptime_ms(), core::sync::atomic::Ordering::Relaxed);
        for k in &keys {
            crate::input::key(*k);
        }
        if crate::inet::rest(crate::inet::Iface::Usb, 2) == 2 {
            sched::sleep_lazy(2, 32);
        } else {
            sched::sleep_ms(2);
        }
    }
}
