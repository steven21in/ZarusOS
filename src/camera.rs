//! Cameras, step 1: read how the firmware says the cameras are wired.
//!
//! The Surface Go's DSDT is Intel's generic camera template: devices LNK0-3 (sensors),
//! DSC0-3 (power by plain GPIOs) and CLP0-3 (power by a TPS68470 PMIC) take every
//! detail from the firmware's NVS memory ("GNVS"), filled in at boot. We read those
//! bytes directly instead of running AML. Field offsets come from the disassembled DSDT.

use crate::println;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::camlink::{self, Start};
use crate::user::camprog;

/// Find `OperationRegion (GNVS, SystemMemory, addr, len)` in the AML.
fn gnvs() -> Option<(u64, usize)> {
    for (a, l) in crate::acpi::aml_tables() {
        // SAFETY: firmware tables are identity mapped.
        let aml = unsafe { core::slice::from_raw_parts(a as *const u8, l) };
        for i in 0..aml.len().saturating_sub(16) {
            // ExtOpPrefix OpRegionOp "GNVS" SystemMemory(0)
            if aml[i] == 0x5B && aml[i + 1] == 0x80 && &aml[i + 2..i + 6] == b"GNVS" && aml[i + 6] == 0 {
                let (addr, n) = match aml[i + 7] {
                    0x0C => (u32::from_le_bytes([aml[i + 8], aml[i + 9], aml[i + 10], aml[i + 11]]) as u64, 5),
                    0x0E => (u64::from_le_bytes(aml[i + 8..i + 16].try_into().ok()?), 9),
                    _ => continue,
                };
                let s = i + 7 + n;
                let len = match aml[s] {
                    0x0A => aml[s + 1] as usize,
                    0x0B => u16::from_le_bytes([aml[s + 1], aml[s + 2]]) as usize,
                    0x0C => u32::from_le_bytes([aml[s + 1], aml[s + 2], aml[s + 3], aml[s + 4]]) as usize,
                    _ => continue,
                };
                return Some((addr, len));
            }
        }
    }
    None
}

fn hcid(sm: u8, h: &[u8]) -> String {
    const IDS: [&str; 15] = [
        "INT3471", "INT33BE", "INT3476", "INT3477", "INT3474", "INT3473", "INT3475", "INT3478", "INT3479", "INT347A", "INT347B",
        "OVTI2742", "OVTI9234", "OVTI8856", "OVTIF860",
    ];
    match IDS.get(sm as usize) {
        Some(s) => String::from(*s),
        None => h.iter().take_while(|&&b| b != 0).map(|&b| b as char).collect(),
    }
}

/// What a sensor id means (the Surface Go's known parts).
fn sensor_part(id: &str) -> &'static str {
    match id {
        "INT33BE" => "OV5693 (front, 5 MP)",
        "INT347A" => "OV8865 (rear, 8 MP)",
        "INT347E" => "OV7251 (IR, face login)",
        "INT3471" => "IMX135",
        "INT3474" => "OV2740",
        _ => "?",
    }
}

/// One camera link as the firmware describes it.
pub struct Link {
    pub index: usize,
    pub sensor_id: String,
    pub bus: u8,
    pub addresses: Vec<(u16, u8)>,
    pub lanes: u8,
    /// CSI-2 port on the CIO2 receiver (LiLU) and mounting rotation in degrees.
    pub port: u8,
    pub degree: u16,
    pub clock_hz: u32,
    pub pmic_link: u8,
    pub pmic_type: u8,
    pub pmic_bus: u8,
    pub pmic_addr: u16,
    /// (group, pad, function, active, init) per GPIO of a discrete (DSC) power link.
    pub gpios: Vec<(u8, u8, u8, u8, u8)>,
}

pub fn links() -> Result<(u64, Vec<Link>), String> {
    if pretend_chips() {
        return Ok((0, pretend_links()));
    }
    let (base, len) = gnvs().ok_or_else(|| String::from("no GNVS region in the ACPI tables"))?;
    if len < 0x70B {
        return Err(format!("GNVS is only {len:#x} bytes, expected the camera fields up to 0x70B"));
    }
    let b = |o: usize| -> u8 { unsafe { ((base as usize + o) as *const u8).read_volatile() } };
    let w = |o: usize| -> u16 { b(o) as u16 | (b(o + 1) as u16) << 8 };
    let d = |o: usize| -> u32 { w(o) as u32 | (w(o + 2) as u32) << 16 };
    let mut out = Vec::new();
    for i in 0..4 {
        if b(0x435 + i) == 0 {
            continue; // LiEN
        }
        let l = 0x4A6 + 0x52 * i;
        let h: Vec<u8> = (0..9).map(|k| b(l + 1 + k)).collect();
        let n = b(l + 0x1B) as usize; // LiDI
        let addresses = (0..n.min(12)).map(|k| (w(l + 0x1D + 2 * k), b(l + 0x35 + k))).collect();
        let cl = b(l + 0x51) as usize; // LiCL: which C block powers it
        let c = 0x43A + 0x1B * cl.min(3);
        let gp = b(c + 2) as usize;
        let gpios = (0..gp.min(4)).map(|k| (b(c + 0xA + k), b(c + 6 + k), b(c + 0xE + k), b(c + 0x12 + k), b(c + 0x16 + k))).collect();
        out.push(Link {
            index: i,
            // LNK2's _HID is the fixed string INT347E (IR camera), not the NVS choice.
            sensor_id: if i == 2 { String::from("INT347E") } else { hcid(b(l), &h) },
            bus: b(l + 0x1C),
            addresses,
            lanes: b(l + 0x44),
            port: b(l + 0x43),
            degree: 45 * b(l + 0x48) as u16,
            clock_hz: d(l + 0x4D),
            pmic_link: cl as u8,
            pmic_type: b(c),
            pmic_bus: b(c + 3),
            pmic_addr: w(c + 4),
            gpios,
        });
    }
    Ok((base, out))
}

/// `cam`: list the cameras the firmware describes.
pub fn info() {
    match links() {
        Err(e) => println!("cameras: {e}"),
        Ok((base, links)) => {
            println!("{}", camprog::info());
            println!("camera settings from firmware memory at {base:#x}:");
            if links.is_empty() {
                println!("  no camera links enabled");
            }
            for k in &links {
                let addrs: Vec<String> = k.addresses.iter().map(|(a, t)| format!("{a:#04x}(type {t})")).collect();
                println!(
                    "  LNK{}: {} {} on I2C{} at {}, CSI port {} with {} lanes, clock {} Hz, rotated {} deg",
                    k.index, k.sensor_id, sensor_part(&k.sensor_id), k.bus, addrs.join(" "), k.port, k.lanes, k.clock_hz, k.degree
                );
                let kind = match k.pmic_type {
                    1 => String::from("discrete GPIOs (DSC)"),
                    0 => String::from("none"),
                    t => format!("PMIC type {t} (CLP, TPS68470)"),
                };
                println!("    power: C{} {kind}, PMIC on I2C{} at {:#04x}", k.pmic_link, k.pmic_bus, k.pmic_addr);
                for (g, p, f, a, init) in &k.gpios {
                    println!("    gpio: group {g} pad {p} (pin {}), function {f:#04x}, active {a}, init {init}", 24 * *g as u32 + *p as u32);
                }
            }
            if base == 0 {
                return;
            }
            let raw: Vec<String> = (0x431..0x4A6).map(|o| format!("{:02x}", unsafe { ((base as usize + o) as *const u8).read_volatile() })).collect();
            crate::net::log_raw(&format!("@@GNVS 0x431 {}\n", raw.concat()));
        }
    }
}

// ---------------------------------------------------------------------------
// Front camera power (discrete GPIOs) and chip check
// ---------------------------------------------------------------------------

/// Chipset GPIO pin number (24 per group, as the firmware counts) -> pad DW0 address.
fn pad_dw0(pin: u32) -> Option<u64> {
    const SBREG: u64 = 0xFD00_0000;
    let (g, p) = (pin / 24, pin % 24);
    let (port, index) = match g {
        0 => (0xAF, p),      // GPP_A
        1 => (0xAF, 24 + p), // GPP_B
        2 => (0xAE, p),      // GPP_C
        3 => (0xAE, 24 + p), // GPP_D
        4 => (0xAE, 48 + p), // GPP_E
        5 => (0xAC, p),      // GPP_F
        6 => (0xAC, 24 + p), // GPP_G
        _ => return None,
    };
    Some(SBREG + ((port as u64) << 16) + 0x400 + index as u64 * 8)
}

fn pad_name(pin: u32) -> String {
    let g = ["A", "B", "C", "D", "E", "F", "G"].get((pin / 24) as usize).copied().unwrap_or("?");
    format!("GPP_{g}{}", pin % 24)
}

/// Drive a pad as a GPIO output at `high`. Returns (old DW0, new DW0).
fn drive(pin: u32, high: bool) -> Option<(u32, u32)> {
    let a = pad_dw0(pin)?;
    // SAFETY: PCH sideband (PCR) pad config registers, below 4 GiB, identity mapped. These
    // pads belong to the camera power link per the firmware's own tables.
    unsafe {
        let p = a as *mut u32;
        let old = p.read_volatile();
        // PMODE (bits 10-12) = GPIO, TX enabled (bit 8 = 0), TX state bit 0.
        let new = (old & !(0x7 << 10) & !(1 << 8) & !1) | high as u32;
        p.write_volatile(new);
        Some((old, p.read_volatile()))
    }
}

fn gpio_kind(f: u8) -> &'static str {
    match f {
        0x00 => "reset",
        0x01 => "powerdown",
        0x0b => "power enable",
        0x0c => "clock enable",
        0x0d => "privacy LED",
        _ => "?",
    }
}

fn front() -> Result<Link, String> {
    let (_, links) = links()?;
    links.into_iter().find(|l| l.sensor_id == "INT33BE").ok_or_else(|| String::from("no front camera (INT33BE) link enabled"))
}

/// Read a 16-bit-addressed register block from a camera sensor.
fn sensor_read(bus: u8, addr: u8, reg: u16, out: &mut [u8]) -> Result<(), String> {
    let buses = crate::touch::SPARE_BUSES.lock();
    let b = buses.iter().find(|b| b.index == bus as usize).ok_or_else(|| format!("I2C{bus} not available"))?;
    b.transfer(addr, &reg.to_be_bytes(), out).map_err(|e| format!("I2C{bus} {addr:#04x} reg {reg:#06x}: {e}"))
}

/// `cam on`: power the front camera (OV5693) the way the firmware describes and read its id.
pub fn front_on() {
    let link = match front() {
        Ok(l) => l,
        Err(e) => return println!("cam on: {e}"),
    };
    // In order: power, clock, then release reset; the LED shows the camera is on.
    let order = [0x0b, 0x0c, 0x0d, 0x00, 0x01];
    for f in order {
        for &(g, p, func, active, _) in link.gpios.iter().filter(|x| x.2 == f) {
            let pin = 24 * g as u32 + p as u32;
            match drive(pin, active != 0) {
                Some((old, new)) => println!("  {} {}: {old:#010x} -> {new:#010x}", pad_name(pin), gpio_kind(func)),
                None => println!("  pin {pin}: unknown pad"),
            }
            crate::time::busy_wait_us(if f == 0x00 { 20_000 } else { 5_000 });
        }
    }
    let addr = link.addresses.first().map_or(0x36, |a| a.0 as u8);
    let mut id = [0u8; 2];
    match sensor_read(link.bus, addr, 0x300A, &mut id) {
        Ok(()) => {
            let v = u16::from_be_bytes(id);
            println!(
                "front camera on I2C{} at {addr:#04x}: chip id {v:#06x}{}",
                link.bus,
                if v == 0x5690 { " = OV5693, it answers!" } else { " (expected 0x5690 for OV5693)" }
            );
        }
        Err(e) => println!("front camera did not answer: {e}"),
    }
}

/// `cam off`: power the front camera down again (reverse order, pins to "off").
pub fn front_off() {
    let link = match front() {
        Ok(l) => l,
        Err(e) => return println!("cam off: {e}"),
    };
    for f in [0x01, 0x00, 0x0d, 0x0c, 0x0b] {
        for &(g, p, func, active, _) in link.gpios.iter().filter(|x| x.2 == f) {
            let pin = 24 * g as u32 + p as u32;
            if let Some((old, new)) = drive(pin, active == 0) {
                println!("  {} {}: {old:#010x} -> {new:#010x}", pad_name(pin), gpio_kind(func));
            }
        }
    }
    println!("front camera off");
}

// ---------------------------------------------------------------------------
// Rear camera (8 MP): 1632x1224, binned 2x2, about 30 fps
// ---------------------------------------------------------------------------

pub const REAR_W: usize = 1632;
pub const REAR_H: usize = 1224;
const REAR_BPL: usize = (REAR_W + 49) / 50 * 64;
/// OV8865 black level target (BLC default 0x40 in 10-bit units).
const REAR_GEOM: Geom = Geom { w: REAR_W, h: REAR_H, bpl: REAR_BPL, black: 64 };

fn rear() -> Result<Link, String> {
    let (_, links) = links()?;
    links.into_iter().find(|l| l.sensor_id == "INT347A").ok_or_else(|| String::from("no rear camera (INT347A) link enabled"))
}

// ---- rear autofocus ----

/// The lens' nearest place (0: the farthest).
const VCM_MAX: u16 = camlink::FOCUS_MOST as u16;

/// Tap on the viewfinder (or Focus now): focus again.
pub static REFOCUS: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
/// Focus locked: once focused, the lens stays put when the scene changes (only a tap
/// or Focus now moves it). Off: it focuses again by itself.
pub static AF_LOCK: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
/// 0 not focused yet, 1 focusing, 2 focused (holding).
pub static AF_STATE: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(0);

/// How sharp the middle of a picture is: summed green differences between neighbours.
fn sharpness(px: &[u32], w: usize, h: usize) -> u64 {
    let (x0, x1, y0, y1) = (w / 3, w * 2 / 3, h / 3, h * 2 / 3);
    let g = |x: usize, y: usize| ((px[y * w + x] >> 8) & 0xFF) as i32;
    let mut sum = 0u64;
    for y in y0..y1 {
        for x in x0..x1 {
            let c = g(x, y);
            let d = (g(x + 1, y) - c).unsigned_abs() + (g(x, y + 1) - c).unsigned_abs();
            // Squared, so edges count more than noise.
            sum += (d * d) as u64;
        }
    }
    sum
}

/// Contrast autofocus: a coarse sweep, a fine one round the best spot, then hold until
/// a tap or the scene changes.
struct Focus {
    /// Positions still to try and the best so far (position, sharpness).
    queue: Vec<u16>,
    best: (u16, u64),
    fine_done: bool,
    /// The lens is moving: frames to skip before measuring.
    settle: u8,
    pos: u16,
    /// Holding: the brightness and sharpness it was focused at, frames that looked off.
    held: Option<(u32, u64)>,
    off_frames: u32,
}

impl Focus {
    fn new() -> Self {
        Focus { queue: Vec::new(), best: (0, 0), fine_done: false, settle: 0, pos: 300, held: None, off_frames: 0 }
    }

    fn start(&mut self) {
        self.queue = (0..=VCM_MAX).step_by(80).collect();
        self.best = (0, 0);
        self.fine_done = false;
        self.held = None;
        self.off_frames = 0;
        AF_STATE.store(1, AO::SeqCst);
    }

    /// One frame. Returns where the lens should go next, if it moves.
    fn step(&mut self, px: &[u32], w: usize, h: usize, mean: u32) -> Option<u16> {
        if REFOCUS.swap(false, AO::SeqCst) || (self.queue.is_empty() && self.held.is_none() && self.best.1 == 0) {
            self.start();
        }
        if self.settle > 0 {
            self.settle -= 1;
            return None;
        }
        let s = sharpness(px, w, h);
        if let Some((m0, s0)) = self.held {
            if AF_LOCK.load(AO::SeqCst) {
                self.off_frames = 0;
                return None;
            }
            // Pointed somewhere else (brightness or detail changed a lot) for half a second.
            let moved = mean * 4 < m0 * 3 || mean * 3 > m0 * 4 || s * 2 < s0;
            self.off_frames = if moved { self.off_frames + 1 } else { 0 };
            if self.off_frames > 15 {
                self.start();
            } else {
                return None;
            }
        }
        // Measuring a sweep position (the one the lens was sent to).
        if s > self.best.1 {
            self.best = (self.pos, s);
        }
        if self.queue.is_empty() {
            if !self.fine_done {
                self.fine_done = true;
                let c = self.best.0 as i32;
                self.queue = (-64..=64).step_by(16).map(|d| (c + d).clamp(0, VCM_MAX as i32) as u16).collect();
            } else {
                // Done: go to the sharpest and hold.
                self.held = Some((mean.max(1), self.best.1));
                AF_STATE.store(2, AO::SeqCst);
                self.pos = self.best.0;
                self.settle = 2;
                crate::println!("focus: lens at {} (sharpness {})", self.best.0, self.best.1);
                return Some(self.best.0);
            }
        }
        self.pos = self.queue.remove(0);
        // A big jump needs longer to settle than a small one.
        self.settle = 2;
        Some(self.pos)
    }
}

fn ir() -> Result<Link, String> {
    let (_, links) = links()?;
    links
        .into_iter()
        .find(|l| l.sensor_id == "INT347E")
        .ok_or_else(|| String::from("no IR camera (INT347E) link enabled"))
}

/// `cam ir`: does the IR camera start? (On, then off again.)
pub fn ir_on() {
    match Cam::open("cam ir", camlink::INFRARED, 600, 32, false) {
        Ok(_) => println!("cam ir: it started; off again"),
        Err(e) => println!("cam ir: {e}"),
    }
}

/// `cam ir off`: power the IR camera down, if something left it on.
pub fn ir_off() {
    let start = match ir() {
        Ok(l) => start_of(&l, camlink::INFRARED, 0, 0, false),
        Err(e) => return println!("cam ir off: {e}"),
    };
    match take_turn("cam ir off") {
        Ok(_turn) => camprog::stop(&start),
        Err(e) => return println!("cam ir off: {e}"),
    }
    println!("IR camera off");
}

// ---------------------------------------------------------------------------
// Front camera (5 MP): 1296x972, binned 2x2
// ---------------------------------------------------------------------------

/// Output size: the full 2592x1944 area, binned 2x2.
pub const WIDTH: usize = 1296;
pub const HEIGHT: usize = 972;
/// The receiver packs 25 10-bit pixels in 32 bytes; lines are padded to 64 bytes.
pub const BYTES_PER_LINE: usize = (WIDTH + 49) / 50 * 64;
pub const FRAME_BYTES: usize = BYTES_PER_LINE * HEIGHT;

// ---------------------------------------------------------------------------
// A camera that is on (its driver: user/camprog.rs), one at a time
// ---------------------------------------------------------------------------

/// The three cameras share the receiver.
static TURN: spin::Mutex<()> = spin::Mutex::new(());
/// Who has it, and since when (uptime ms), for the log.
static HOLDER: spin::Mutex<(&'static str, u64)> = spin::Mutex::new(("", 0));

/// The camera receiver, waiting (asleep, not spinning) up to 6 s for whoever has it.
fn take_turn(who: &'static str) -> Result<spin::MutexGuard<'static, ()>, String> {
    let t0 = crate::time::uptime_ms();
    let mut said = false;
    loop {
        if let Some(g) = TURN.try_lock() {
            *HOLDER.lock() = (who, crate::time::uptime_ms());
            if said {
                println!("camera: {who} got the camera after {} ms", crate::time::uptime_ms() - t0);
            }
            return Ok(g);
        }
        let (h, since) = *HOLDER.lock();
        if !said {
            said = true;
            println!("camera: {who} waits for the camera ({h} has it, for {} ms)", crate::time::uptime_ms().saturating_sub(since));
        }
        if crate::time::uptime_ms() - t0 > 6000 {
            println!("camera: {who} gave up waiting ({h} still has it)");
            return Err(format!("The camera is busy ({h} is using it)."));
        }
        crate::sched::sleep_ms(20);
    }
}

/// What the driver has to know to start this camera.
fn start_of(link: &Link, camera: u32, lines: u32, gain: u16, bars: bool) -> Start {
    // Where the sensors are if the firmware doesn't say.
    let usual = match camera {
        camlink::FRONT => 0x36,
        camlink::INFRARED => 0x60,
        _ => 0x10,
    };
    // The front one gets its power from us (`front_on`).
    let own_power = camera == camlink::FRONT;
    Start {
        version: camlink::VERSION,
        camera,
        how: if bars { camlink::TEST_PICTURE } else { 0 } | if pretend_chips() { camlink::PRETEND } else { 0 },
        bus: link.bus as u32,
        address: link.addresses.first().map_or(usual, |a| a.0 as u32),
        port: link.port as u32,
        lanes: link.lanes.max(1) as u32,
        power_bus: if own_power { 0 } else { link.pmic_bus as u32 },
        power_address: if own_power { 0 } else { link.pmic_addr as u32 },
        lines,
        gain: gain as u32,
    }
}

/// The back camera's focus motor (if the firmware doesn't list it).
const LENS: u8 = 0x0c;

/// A camera that sends pictures, until this is dropped.
struct Cam {
    cam: camprog::Camera,
    front: bool,
    _turn: spin::MutexGuard<'static, ()>,
}

impl Cam {
    /// Wait for the turn of `who`, then switch the camera on.
    fn open(who: &'static str, camera: u32, lines: u32, gain: u16, bars: bool) -> Result<Cam, String> {
        let link = match camera {
            camlink::FRONT => front(),
            camlink::INFRARED => ir(),
            _ => rear(),
        }?;
        let _turn = take_turn(who)?;
        let front = camera == camlink::FRONT && !pretend_chips();
        if front {
            front_on();
        }
        let mut chips: Vec<(u8, u8)> = link.addresses.iter().map(|a| (link.bus, a.0 as u8)).collect();
        if camera == camlink::BACK {
            chips.push((link.bus, LENS));
        }
        match camprog::Camera::start(start_of(&link, camera, lines, gain, bars), &chips) {
            Ok(cam) => {
                let c = Cam { cam, front, _turn };
                let f = &c.cam.format;
                let (w, h, bpl) = match camera {
                    camlink::FRONT => (WIDTH, HEIGHT, BYTES_PER_LINE),
                    camlink::INFRARED => (IR_W, IR_H, IR_BPL),
                    _ => (REAR_W, REAR_H, REAR_BPL),
                };
                if (f.width as usize, f.height as usize, f.line_bytes as usize) != (w, h, bpl) {
                    return Err(format!("the driver makes pictures of {}x{}, not {w}x{h}", f.width, f.height));
                }
                Ok(c)
            }
            Err(e) => {
                if front {
                    front_off();
                }
                Err(e)
            }
        }
    }
}

impl core::ops::Deref for Cam {
    type Target = camprog::Camera;
    fn deref(&self) -> &camprog::Camera {
        &self.cam
    }
}

impl Drop for Cam {
    fn drop(&mut self) {
        self.cam.stop();
        if self.front {
            front_off();
        }
    }
}

/// 10-bit pixel `x` of a line packed 25 pixels per 32 bytes.
#[inline]
fn px(line: &[u8], x: usize) -> u16 {
    let block = &line[x / 25 * 32..];
    let bit = (x % 25) * 10;
    let i = bit / 8;
    let v = block[i] as u16 | (block.get(i + 1).copied().unwrap_or(0) as u16) << 8;
    (v >> (bit % 8)) & 0x3FF
}

/// Sensor black level in 10-bit units (BLC target register 0x4009 = 0x10).
const BLACK: u16 = 16;

use lzcommon::campic::{FrameStats, Geom, Levels, Tone};
pub use lzcommon::campic::Adjust;

const FRONT_GEOM: Geom = Geom { w: WIDTH, h: HEIGHT, bpl: BYTES_PER_LINE, black: BLACK };

/// Where the picture goes: one screen pixel per 2x2 sensor block, in the top right,
/// above the on-screen keyboard so the shell keeps working.
fn placement() -> (usize, usize, usize) {
    let (w, h) = (WIDTH / 2, HEIGHT / 2);
    if let Some(p) = window_place(w, h) {
        return p;
    }
    let (sw, sh) = crate::framebuffer::with_console(|c| (c.width(), c.height())).unwrap_or((1800, 1200));
    let bottom = crate::ui::keyboard_top().unwrap_or(sh).min(sh);
    let scale = if sw >= 2 * w + 40 && bottom >= 2 * h + 20 { 2 } else { 1 };
    let x0 = sw.saturating_sub(w * scale + 16);
    let y0 = bottom.saturating_sub(h * scale) / 2;
    (x0, y0, scale)
}

/// A camera picture built off screen (scaled up), then put on screen in one quick
/// copy. Drawing pixel by pixel held the screen for a whole frame, which stalled
/// window dragging and touch drawing while a live picture ran.
struct Picture {
    px: Vec<u32>,
    w: usize,
    scale: usize,
    row: usize,
    /// The screen's byte order: true = 0x00RRGGBB.
    bgr: bool,
}

impl Picture {
    fn new(w: usize, scale: usize) -> Picture {
        let bgr = crate::framebuffer::with_console(|c| c.encode_rgb(0xFF0000) == 0xFF0000).unwrap_or(true);
        Picture { px: Vec::new(), w, scale, row: 0, bgr }
    }

    fn set(&mut self, x: usize, r: u8, g: u8, b: u8) {
        let v = if self.bgr { (r as u32) << 16 | (g as u32) << 8 | b as u32 } else { (b as u32) << 16 | (g as u32) << 8 | r as u32 };
        let pw = self.w * self.scale;
        if self.px.len() < pw {
            self.px.resize(pw, 0);
        }
        let start = (self.px.len() - pw) + x * self.scale;
        for i in 0..self.scale {
            self.px[start + i] = v;
        }
    }

    /// The row is done: repeat it `scale` times and start the next one.
    fn end_row(&mut self) {
        let pw = self.w * self.scale;
        let start = self.px.len() - pw;
        for _ in 1..self.scale {
            self.px.extend_from_within(start..start + pw);
        }
        self.row += 1;
        self.px.resize(self.px.len() + pw, 0);
    }

    /// On screen at (x0, y0), unless a window is being dragged (the picture would be
    /// left behind where the window was) or the screen is asleep.
    fn show(self, x0: usize, y0: usize, place: fn() -> (usize, usize, usize)) {
        let sc = self.scale;
        self.show_as(x0, y0, sc, place)
    }

    /// `show`, for a picture placed with scale `as_scale` (0: 3/4 size).
    fn show_as(mut self, x0: usize, y0: usize, as_scale: usize, place: fn() -> (usize, usize, usize)) {
        let pw = self.w * self.scale;
        let ph = self.row * self.scale;
        self.px.truncate(pw * ph);
        // The window must still be where this frame was placed (it may have been
        // dragged and let go while the frame was built). Asked before taking the
        // screen: the fallback place reads the screen itself.
        if place() != (x0, y0, as_scale) {
            return;
        }
        crate::framebuffer::with_console(|c| {
            // Checked with the screen held: a drag starting now waits for this frame.
            if crate::desktop::dragging() {
                return;
            }
            let was = c.set_hidden(true);
            c.put_part(&self.px, pw, x0, y0, x0, y0, x0 + pw, y0 + ph);
            c.set_hidden(was);
            c.show_rect(x0, y0, pw.min(c.width().saturating_sub(x0)), ph.min(c.height().saturating_sub(y0)));
        });
    }
}

/// Turn a BGGR frame into colour (black level removed, gray-world white balance,
/// contrast stretched to the 1st..99.5th percentile, gamma) and draw it at (x0, y0).
fn show_frame(frame: &[u8], x0: usize, y0: usize, scale: usize, report: bool) -> (String, FrameStats) {
    let (w, h) = (WIDTH / 2, HEIGHT / 2);
    let mut rgb: Vec<(u16, u16, u16)> = Vec::with_capacity(w * h);
    let (mut sr, mut sg, mut sb) = (0u64, 0u64, 0u64);
    let mut clipped = 0u32;
    let mut hist = [0u32; 1024];
    // Centre-weighted metering for auto exposure: the middle half of the picture,
    // where a face usually is, so a bright ceiling light doesn't darken everything.
    let (mut centre, mut centre_n) = (0u64, 0u64);
    for y in 0..h {
        let l0 = &frame[(2 * y) * BYTES_PER_LINE..][..BYTES_PER_LINE];
        let l1 = &frame[(2 * y + 1) * BYTES_PER_LINE..][..BYTES_PER_LINE];
        for x in 0..w {
            let raw_g = px(l0, 2 * x + 1).max(px(l1, 2 * x));
            if raw_g >= 1000 {
                clipped += 1;
            }
            let b = px(l0, 2 * x).saturating_sub(BLACK);
            let g = ((px(l0, 2 * x + 1) + px(l1, 2 * x)) / 2).saturating_sub(BLACK);
            let r = px(l1, 2 * x + 1).saturating_sub(BLACK);
            sr += r as u64;
            sg += g as u64;
            sb += b as u64;
            hist[g as usize] += 1;
            if x >= w / 4 && x < w * 3 / 4 && y >= h / 4 && y < h * 3 / 4 {
                centre += g as u64;
                centre_n += 1;
            }
            rgb.push((r, g, b));
        }
    }
    let n = (w * h) as u64;
    let (mr, mg, mb) = ((sr / n).max(1), (sg / n).max(1), (sb / n).max(1));
    // White balance: bring red and blue averages to green (x1024).
    let (gr, gb) = (mg * 1024 / mr, mg * 1024 / mb);
    // Contrast: green 1st percentile -> black, 99.5th -> white.
    let pick = |frac_per_mille: u64| {
        let want = n * frac_per_mille / 1000;
        let mut acc = 0u64;
        for (v, c) in hist.iter().enumerate() {
            acc += *c as u64;
            if acc >= want {
                return v as u64;
            }
        }
        1023
    };
    let lo = pick(10);
    let hi = pick(995).max(lo + 64);
    let summary = format!(
        "average raw level R {} G {} B {} above black {BLACK}, range {lo}..{hi}, clipped {}/1000",
        mr, mg, mb, clipped as u64 * 1000 / n
    );
    if report {
        // Print before drawing so the text scrolling doesn't move the picture.
        println!("  {summary}");
    }
    // Gamma 1/2.2-ish via square root table: 0..1023 -> 0..255.
    let mut gamma = [0u8; 1024];
    for (i, g) in gamma.iter_mut().enumerate() {
        let target = i as u32 * 65025 / 1023; // (255^2) * i / 1023
        let mut v = 0u32;
        while (v + 1) * (v + 1) <= target {
            v += 1;
        }
        *g = v as u8;
    }
    let span = hi - lo;
    let mut pic = Picture::new(w, scale);
    for y in 0..h {
        for x in 0..w {
            let (r, g, b) = rgb[y * w + x];
            let c = |v: u16, k: u64| -> u8 {
                let v = (v as u64 * k) >> 10;
                gamma[(v.saturating_sub(lo) * 1023 / span).min(1023) as usize]
            };
            pic.set(x, c(r, gr), c(g, 1024), c(b, gb));
        }
        pic.end_row();
    }
    pic.show(x0, y0, placement);
    (summary, FrameStats { mean: (centre / centre_n.max(1)) as u32, all: 0, clipped: (clipped as u64 * 1000 / n) as u32 })
}

/// Longest exposure (lines) in a frame of the usual length.
const LINES: u32 = 1030;
/// In the dark one frame may last as long as this many usual ones.
const NIGHT_FRAMES: u32 = 4;

/// Simple auto exposure: aim the green average at ~22% of full scale while keeping
/// clipped pixels under 1%. Total = exposure lines x gain/16.
struct AutoExposure {
    total: u32,
    /// Brighter or darker than usual, in 1/8 stops (what the camera has learnt).
    ev: i8,
    /// How many usual frames' time one frame may take.
    longest: u32,
}

impl AutoExposure {
    const TARGET: u32 = 210;
    /// A full frame at 8x gain.
    const MAX: u32 = LINES * 8;

    fn new(total: u32) -> AutoExposure {
        AutoExposure { total, ev: 0, longest: 1 }
    }

    /// The most light it can gather.
    fn most(&self) -> u32 {
        Self::MAX * self.longest
    }

    /// As `step`, while a camera starts and nobody sees its pictures yet: far from right
    /// it goes all the way at once. `s` must be measured with the exposure set last.
    fn leap(&mut self, s: &FrameStats) -> Option<(u32, u16)> {
        let was = self.total;
        let set = self.step(s)?;
        // `step` went half of the way.
        let want = (2 * self.total).saturating_sub(was).clamp(4, self.most());
        if want > was / 2 * 3 || want < was / 3 * 2 {
            self.total = want;
            return Some(self.split_now());
        }
        Some(set)
    }

    /// Returns the new (exposure, gain) if it changed.
    fn step(&mut self, s: &FrameStats) -> Option<(u32, u16)> {
        let target = crate::camlearn::scale_ev(Self::TARGET, self.ev);
        let mut want = self.total as u64 * target as u64 / s.mean.max(4) as u64;
        if s.clipped > 150 {
            want = want.min(self.total as u64 * 3 / 4);
        }
        // Move halfway (in ratio) to avoid oscillation.
        let next = ((self.total as u64 + want) / 2).clamp(4, self.most() as u64) as u32;
        if next.abs_diff(self.total) * 20 < self.total {
            return None;
        }
        self.total = next;
        Some(self.split_now())
    }

    fn split_now(&self) -> (u32, u16) {
        Self::split_long(self.total, self.longest)
    }

    fn split(total: u32) -> (u32, u16) {
        Self::split_long(total, 1)
    }

    /// Exposure lines and gain for `total`: time first, then gain up to 4x, then longer
    /// frames (up to `longest` usual ones), and the rest of the gain last.
    fn split_long(total: u32, longest: u32) -> (u32, u16) {
        let lines = if total <= LINES { total } else { (total / 4).clamp(LINES, LINES * longest) };
        (lines, (total * 16).div_ceil(lines.max(1)).clamp(16, 127) as u16)
    }
}

/// `cam shot [bars] [exposure] [gain]`: take one picture with the front camera and show it.
pub fn shot(bars: bool, exposure: u32, gain: u16) {
    let _use = match camera_use("Terminal") {
        Ok(u) => u,
        Err(e) => return println!("cam shot: {e}"),
    };
    let cam = match Cam::open("cam shot", camlink::FRONT, exposure, gain, bars) {
        Ok(c) => c,
        Err(e) => return println!("cam shot: {e}"),
    };
    println!("waiting for pictures...");
    // Skip a few frames so exposure settles, keep the last one.
    let mut got = None;
    for _ in 0..4 {
        match cam.picture(1000, false) {
            Ok(p) => got = Some(p),
            Err(e) => {
                println!("  {e}");
                break;
            }
        }
    }
    drop(cam);
    match got {
        None => println!("no frame arrived (see the receiver status above)"),
        Some(p) => {
            println!("frame {}: {} bytes (expected {FRAME_BYTES})", p.number, p.bytes);
            let (x0, y0, scale) = placement();
            show_frame(p.data, x0, y0, scale, true);
        }
    }
}

/// One front-camera picture, not shown anywhere (the failed sign-in photo): about
/// a second of frames so the exposure settles, then the last one at full size.
pub fn grab_front(app: &str) -> Result<(usize, usize, Vec<u32>), String> {
    // Asked for by the person's own setting: no question on the lock screen.
    let _use = crate::privacy::begin(app, crate::privacy::CAMERA, crate::privacy::ALLOWED);
    let mut ae = AutoExposure::new(500);
    let (e0, g0) = AutoExposure::split(ae.total);
    // (Another camera user, the face check, finishes first.)
    let cam = Cam::open("Sign-in photos", camlink::FRONT, e0, g0, false)?;
    let geom = FRONT_GEOM;
    let a = Adjust { auto_exp: true, ..adjust() };
    let t0 = crate::time::uptime_ms();
    let mut out = None;
    while crate::time::uptime_ms() - t0 < 1500 {
        let Ok(p) = cam.picture(500, false) else { break };
        let (_, stats, tone) = develop_g(p.data, &a, &geom);
        if let Some((e, g)) = ae.step(&stats) {
            let _ = cam.expose(e, g);
        }
        if crate::time::uptime_ms() - t0 > 900 {
            out = Some(develop_full_g(p.data, &tone, &geom));
            break;
        }
    }
    drop(cam);
    out.ok_or_else(|| String::from("no picture"))
}

/// `cam live [seconds]`: show the front camera live on screen.
/// Asks a running live picture (`cam live`, `cam ir live`) to stop: set when the
/// screen switches to another app, so the picture never draws over it.
static STOP: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
/// A live picture is running.
static RUNNING: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// Stop a running live picture (it ends within one frame).
pub fn stop_live() {
    if RUNNING.load(core::sync::atomic::Ordering::SeqCst) {
        STOP.store(true, core::sync::atomic::Ordering::SeqCst);
    }
}

pub fn live_running() -> bool {
    RUNNING.load(core::sync::atomic::Ordering::SeqCst)
}

fn stop_asked() -> bool {
    STOP.load(core::sync::atomic::Ordering::SeqCst) || crate::term::interrupted()
}

/// Marks a live picture as running until dropped.
struct LiveGuard;
impl LiveGuard {
    fn start() -> LiveGuard {
        STOP.store(false, core::sync::atomic::Ordering::SeqCst);
        RUNNING.store(true, core::sync::atomic::Ordering::SeqCst);
        LiveGuard
    }
}
impl Drop for LiveGuard {
    fn drop(&mut self) {
        let stopped = STOP.swap(false, core::sync::atomic::Ordering::SeqCst);
        RUNNING.store(false, core::sync::atomic::Ordering::SeqCst);
        *LAST_VIEW.lock() = None;
        // Stopped by a screen switch: the last frame may have landed on the new screen.
        if stopped {
            crate::desktop::after_camera();
        }
    }
}

/// Settings > Privacy: may `app` turn a camera on? Counted and shown while the
/// returned guard lives.
fn camera_use(app: &str) -> Result<crate::privacy::Use, String> {
    let how = crate::privacy::request(app, crate::privacy::CAMERA)?;
    Ok(crate::privacy::begin(app, crate::privacy::CAMERA, how))
}

pub fn live(seconds: u64) {
    let _use = match camera_use("Terminal") {
        Ok(u) => u,
        Err(e) => return println!("cam live: {e}"),
    };
    let _live = LiveGuard::start();
    let mut ae = AutoExposure::new(500);
    let (e0, g0) = AutoExposure::split(ae.total);
    let cam = match Cam::open("cam live", camlink::FRONT, e0, g0, false) {
        Ok(c) => c,
        Err(e) => return println!("cam live: {e}"),
    };
    println!("live picture for {seconds} s (the privacy light is on)");
    let end = crate::time::uptime_ms() + seconds * 1000;
    let (mut shown, mut last) = (0u32, String::new());
    while crate::time::uptime_ms() < end && !stop_asked() {
        // The newest: others may have piled up while we were drawing.
        let Ok(p) = cam.picture(1000, true) else {
            last = String::from("frames stopped");
            break;
        };
        if stop_asked() {
            last = String::from("stopped");
            break;
        }
        // Where the window is now: it may have been moved since the last frame.
        let (x0, y0, scale) = placement();
        let (text, stats) = show_frame(p.data, x0, y0, scale, false);
        last = text;
        if let Some((e, g)) = ae.step(&stats) {
            let _ = cam.expose(e, g);
        }
        shown += 1;
    }
    drop(cam);
    let (e, g) = AutoExposure::split(ae.total);
    println!("cam live: {shown} frames shown in {seconds} s, exposure {e} lines, gain {g}/16, {last}");
}

// ---------------------------------------------------------------------------
// Infrared camera: 640x480, grey
// ---------------------------------------------------------------------------

pub const IR_W: usize = 640;
pub const IR_H: usize = 480;
const IR_BPL: usize = (IR_W + 49) / 50 * 64;
const IR_FRAME: usize = IR_BPL * IR_H;
/// Its longest exposure (lines).
const IR_LINES: u32 = 1704;
/// How strong its light is (4 = 130 mA), only while the camera runs.
const IR_LIGHT_STEPS: u8 = 4;

/// Inside the app's window (when an app window is on screen): bottom right, as big
/// as fits (2x or 1x).
fn window_place(w: usize, h: usize) -> Option<(usize, usize, usize)> {
    // The Face ID window's camera area: full size, or 3/4 size (scale 0).
    if let Some((vx, vy, vw, vh)) = crate::desktop::face_view() {
        let scale = if vw >= w && vh >= h { 1 } else { 0 };
        let (pw, ph) = if scale == 1 { (w, h) } else { (w * 3 / 4, h * 3 / 4) };
        return Some((vx + vw.saturating_sub(pw) / 2, vy + vh.saturating_sub(ph) / 2, scale));
    }
    // The Camera app's viewfinder: centred in it, as big as fits.
    if let Some((vx, vy, vw, vh)) = crate::desktop::camera_view() {
        let scale = if vw >= 2 * w && vh >= 2 * h { 2 } else { 1 };
        return Some((vx + vw.saturating_sub(w * scale) / 2, vy + vh.saturating_sub(h * scale) / 2, scale));
    }
    let (ax, ay, aw, ah) = crate::desktop::picture_area()?;
    let scale = if aw >= 2 * w + 32 && ah >= 2 * h + 120 { 2 } else { 1 };
    if aw < w + 16 || ah < h + 16 {
        return None;
    }
    Some((ax + aw - w * scale - 16, ay + ah - h * scale - 16, scale))
}

/// Where the IR picture goes: top right, above the keyboard if it is shown.
fn ir_placement() -> (usize, usize, usize) {
    if let Some(p) = window_place(IR_W, IR_H) {
        return p;
    }
    let (sw, sh) = crate::framebuffer::with_console(|c| (c.width(), c.height())).unwrap_or((1800, 1200));
    let bottom = crate::ui::keyboard_top().unwrap_or(sh).min(sh);
    let scale = if sw >= 2 * IR_W + 40 && bottom >= 2 * IR_H + 20 { 2 } else { 1 };
    (sw.saturating_sub(IR_W * scale + 16), bottom.saturating_sub(IR_H * scale) / 2, scale)
}

/// While set, `ir_run` keeps the IR picture off the screen (lock-screen Face ID: no preview).
pub static IR_QUIET: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
/// Show the IR picture mirrored, like a mirror (Face ID's "Mirror view").
pub static IR_MIRROR: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(true);

/// Average level (0..1023) of a 640x480 10-bit grey frame, for auto exposure without drawing.
fn frame_level(frame: &[u8]) -> u32 {
    let mut sum = 0u64;
    for y in (0..IR_H).step_by(2) {
        let line = &frame[y * IR_BPL..][..IR_BPL];
        for x in (0..IR_W).step_by(2) {
            sum += px(line, x) as u64;
        }
    }
    (sum / ((IR_W / 2) * (IR_H / 2)) as u64) as u32
}

/// How to stretch a 640x480 10-bit grey frame's contrast (1st..99.5th percentile): its
/// black, and the span to white; and the average level (0..1023) for auto exposure.
fn ir_stretch(frame: &[u8]) -> (u64, u64, u32) {
    let mut hist = [0u32; 1024];
    let mut sum = 0u64;
    for y in 0..IR_H {
        let line = &frame[y * IR_BPL..][..IR_BPL];
        for x in 0..IR_W {
            let v = px(line, x);
            hist[v as usize] += 1;
            sum += v as u64;
        }
    }
    let n = (IR_W * IR_H) as u64;
    let pick = |per_mille: u64| {
        let want = n * per_mille / 1000;
        let mut acc = 0u64;
        for (v, c) in hist.iter().enumerate() {
            acc += *c as u64;
            if acc >= want {
                return v as u64;
            }
        }
        1023
    };
    let lo = pick(10);
    let span = (pick(995).max(lo + 32) - lo).max(1);
    (lo, span, (sum / n) as u32)
}

/// Draw a 640x480 10-bit grey frame, contrast stretched. Returns the average level.
fn show_ir(frame: &[u8], x0: usize, y0: usize, scale: usize) -> u32 {
    let (lo, span, level) = ir_stretch(frame);
    // Scale 0: 3/4 size (nearest pixels).
    let (w, h) = if scale == 0 { (IR_W * 3 / 4, IR_H * 3 / 4) } else { (IR_W, IR_H) };
    let mirror = IR_MIRROR.load(core::sync::atomic::Ordering::Relaxed);
    let mut pic = Picture::new(w, scale.max(1));
    for y in 0..h {
        let line = &frame[(y * IR_H / h) * IR_BPL..][..IR_BPL];
        for x in 0..w {
            let fx = x * IR_W / w;
            let sx = if mirror { IR_W - 1 - fx } else { fx };
            let v = (px(line, sx) as u64).saturating_sub(lo) * 255 / span;
            let g = v.min(255) as u8;
            pic.set(x, g, g, g);
        }
        pic.end_row();
    }
    pic.show_as(x0, y0, scale, ir_placement);
    level
}

/// `show_ir` for the Camera app: as large as its viewfinder allows, like the other
/// cameras' pictures (nothing is drawn while that is covered). Returns the average level.
fn show_ir_app(frame: &[u8]) -> u32 {
    let (lo, span, level) = ir_stretch(frame);
    let Some(view) = crate::desktop::camera_view() else { return level };
    let mirror = IR_MIRROR.load(AO::Relaxed);
    let mut grey = Vec::with_capacity(IR_W * IR_H);
    for line in frame.chunks(IR_BPL).take(IR_H) {
        grey.extend((0..IR_W).map(|x| {
            let v = px(line, if mirror { IR_W - 1 - x } else { x }) as u64;
            (v.saturating_sub(lo) * 255 / span).min(255) as u32
        }));
    }
    // Enlarged smoothly (whole pixels of this small picture would show as blocks).
    let w = view.2.min(view.3 * IR_W / IR_H).max(1);
    let h = (w * IR_H / IR_W).max(1);
    // For each place along `to`: the two pixels it lies between, and how far (of 256).
    let between = |to: usize, from: usize| -> Vec<(usize, usize, u32)> {
        (0..to)
            .map(|i| {
                let at = i * (from - 1) * 256 / (to - 1).max(1);
                (at / 256, (at / 256 + 1).min(from - 1), (at % 256) as u32)
            })
            .collect()
    };
    let (xs, ys) = (between(w, IR_W), between(h, IR_H));
    let mut out = Vec::with_capacity(w * h);
    let mut row = alloc::vec![0u32; IR_W];
    for &(y0, y1, f) in &ys {
        let (a, b) = (&grey[y0 * IR_W..][..IR_W], &grey[y1 * IR_W..][..IR_W]);
        for ((r, a), b) in row.iter_mut().zip(a).zip(b) {
            *r = a * (256 - f) + b * f;
        }
        out.extend(xs.iter().map(|&(x0, x1, f)| ((row[x0] * (256 - f) + row[x1] * f) >> 16) * 0x01_01_01));
    }
    show_in_view(out, w, h, view, 1, false, None);
    level
}

/// `cam ir shot [bars]` / `cam ir live N`: IR picture(s) on screen.
pub fn ir_capture(seconds: u64, bars: bool) {
    // The Camera app's infrared view was allowed (and is counted) by app_live_ir.
    let _use = if IR_APP.load(AO::SeqCst) {
        None
    } else {
        match camera_use("Terminal") {
            Ok(u) => Some(u),
            Err(e) => return println!("cam ir: {e}"),
        }
    };
    let _live = LiveGuard::start();
    let (mut lines, mut gain) = (800u32, 16u16);
    let cam = match Cam::open("cam ir", camlink::INFRARED, lines, gain, bars) {
        Ok(c) => c,
        Err(e) => return println!("cam ir: {e}"),
    };
    let light = if bars { 0 } else { IR_LIGHT_STEPS };
    let _ = cam.light(light);
    println!("IR camera on, its light at {light}");
    let end = crate::time::uptime_ms() + seconds.max(1) * 1000;
    let (mut shown, mut level, mut first) = (0u32, 0u32, None);
    loop {
        let p = match cam.picture(1000, true) {
            Ok(p) => p,
            Err(e) => {
                println!("  no IR frame arrived: {e}");
                break;
            }
        };
        if stop_asked() || (IR_APP.load(AO::SeqCst) && (SOURCE.load(AO::SeqCst) != 1 || !crate::desktop::camera_app_shown())) {
            break;
        }
        first.get_or_insert(p.bytes);
        let data = p.data;
        level = if IR_APP.load(AO::SeqCst) {
            show_ir_app(data)
        } else {
            let (x0, y0, scale) = ir_placement();
            show_ir(data, x0, y0, scale)
        };
        shown += 1;
        // Simple auto exposure toward a mid-grey average (~300 of 1023).
        if !bars && shown % 3 == 0 {
            let total = (lines * gain as u32 / 16).max(1);
            let want = (total as u64 * 300 / level.max(8) as u64) as u32;
            let next = ((total + want) / 2).clamp(4, IR_LINES * 16);
            if next.abs_diff(total) * 20 > total {
                if next <= IR_LINES {
                    (lines, gain) = (next, 16);
                } else {
                    (lines, gain) = (IR_LINES, (next * 16 / IR_LINES).min(255) as u16);
                }
                let _ = cam.expose(lines, gain);
            }
        }
        if crate::time::uptime_ms() >= end {
            break;
        }
    }
    drop(cam);
    println!(
        "IR: {shown} frames in {} s, frame {} bytes (expected {IR_FRAME}), average level {level}, exposure {lines} lines, gain {gain}/16",
        (crate::time::uptime_ms() + seconds.max(1) * 1000).saturating_sub(end) / 1000,
        first.unwrap_or(0)
    );
}

/// One 10-bit pixel of an IR frame.
#[inline]
pub fn ir_px(frame: &[u8], x: usize, y: usize) -> u16 {
    px(&frame[y * IR_BPL..][..IR_BPL], x)
}

/// Run the IR camera with its light on for up to `ms`, drawing each frame, with auto
/// exposure; `f` gets every newest frame and the picture's (x0, y0, scale) on screen,
/// and returns false to stop early.
/// With `flicker`, the light alternates every two frames and `f` gets `Some(true)` for a
/// lit frame, `Some(false)` for an unlit one and `None` for frames taken while it switched.
pub fn ir_run(ms: u64, flicker: bool, mut f: impl FnMut(&[u8], (usize, usize, usize), Option<bool>) -> bool) -> Result<(), String> {
    let _use = camera_use("Face ID")?;
    let (mut lines, mut gain) = (600u32, 32u16);
    let cam = Cam::open("Face ID", camlink::INFRARED, lines, gain, false)?;
    let _ = cam.light(IR_LIGHT_STEPS);
    let end = crate::time::uptime_ms() + ms;
    let mut result = Ok(());
    let mut shown = 0u32;
    while crate::time::uptime_ms() < end && !crate::term::interrupted() {
        // Flicker needs every frame in order (the light pattern follows them); otherwise show the newest.
        let data = match cam.picture(1000, !flicker) {
            Ok(p) => p.data,
            Err(e) => {
                result = Err(format!("IR frames stopped: {e}"));
                break;
            }
        };
        // Flicker pattern over 4 frames: light on (settling), lit, light off (settling), unlit.
        let phase = shown % 4;
        let lit = if !flicker {
            Some(true)
        } else {
            match phase {
                0 => None,
                1 => Some(true),
                2 => None,
                _ => Some(false),
            }
        };
        let quiet = IR_QUIET.load(core::sync::atomic::Ordering::Relaxed);
        // Asked every frame: the window showing the picture may move or change size.
        let place = ir_placement();
        let level = match lit {
            Some(true) if quiet => frame_level(data),
            Some(true) => show_ir(data, place.0, place.1, place.2),
            _ => 0,
        };
        shown += 1;
        if flicker {
            match shown % 4 {
                0 => _ = cam.light(IR_LIGHT_STEPS),
                2 => _ = cam.light(0),
                _ => {}
            }
        }
        if lit == Some(true) && (!flicker || shown % 12 == 2) {
            let total = (lines * gain as u32 / 16).max(1);
            let want = (total as u64 * 250 / level.max(8) as u64) as u32;
            let next = ((total + want) / 2).clamp(4, IR_LINES * 8);
            if next.abs_diff(total) * 20 > total {
                (lines, gain) = if next <= IR_LINES { (next, 16) } else { (IR_LINES, (next * 16 / IR_LINES) as u16) };
                let _ = cam.expose(lines, gain);
            }
        }
        if !f(data, place, lit) {
            break;
        }
    }
    result
}

// ===========================================================================
// The Camera app: a live view that runs while the app is open, adjustments
// (exposure, brightness, contrast, saturation, white balance) and photos.

use core::sync::atomic::{AtomicU64, AtomicU8, Ordering as AO};

static ADJUST: spin::Mutex<Adjust> = spin::Mutex::new(Adjust::DEFAULT);

/// What the person set (see `camsmart::shown` for what is in use).
pub fn adjust() -> Adjust {
    *ADJUST.lock()
}

pub fn set_adjust(a: Adjust) {
    *ADJUST.lock() = a;
}

/// Which camera the app shows: 0 front, 1 infrared, 2 back.
pub static SOURCE: AtomicU8 = AtomicU8::new(0);
/// When (uptime ms) the requested photo is due; 0 = none.
static PHOTO_AT: AtomicU64 = AtomicU64::new(0);
/// Frames left to show the white "shutter" flash.
static FLASH: AtomicU8 = AtomicU8::new(0);
/// Why the live view stopped on its own (no camera, ...): shown in the viewfinder.
static APP_ERROR: spin::Mutex<Option<String>> = spin::Mutex::new(None);
/// The last photo: its shown name and a small picture (THUMB_W x THUMB_H, 0xRRGGBB).
static LAST_PHOTO: spin::Mutex<Option<(String, Vec<u32>)>> = spin::Mutex::new(None);
/// A photo is being saved.
static SAVING: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
/// Folder on the USB stick for photos and videos (names from the top, '/' between).
pub static FOLDER: spin::Mutex<String> = spin::Mutex::new(String::new());
pub const DEFAULT_FOLDER: &str = "Camera Roll";
pub const THUMB_W: usize = 96;
pub const THUMB_H: usize = 72;

pub fn folder() -> String {
    let f = FOLDER.lock();
    if f.is_empty() { String::from(DEFAULT_FOLDER) } else { f.clone() }
}

/// Take a photo in `delay_ms` (the self-timer), from the running live view.
pub fn take_photo(delay_ms: u64) {
    PHOTO_AT.store(crate::time::uptime_ms() + delay_ms.max(1), AO::SeqCst);
}

/// Cancel a self-timer photo.
pub fn cancel_photo() {
    PHOTO_AT.store(0, AO::SeqCst);
}

/// Seconds left on the self-timer (None: no photo waiting).
pub fn photo_countdown() -> Option<u64> {
    let at = PHOTO_AT.load(AO::SeqCst);
    (at != 0).then(|| at.saturating_sub(crate::time::uptime_ms()).div_ceil(1000))
}

pub fn photo_saving() -> bool {
    SAVING.load(AO::SeqCst)
}

// ---- Zoom and Enhance ----

/// Digital zoom × 100 (100 = none, up to 400): the middle of the picture, enlarged.
pub static ZOOM: core::sync::atomic::AtomicU16 = core::sync::atomic::AtomicU16::new(100);
pub const ZOOM_MAX: u16 = 400;
/// Photos are saved enhanced (see `enhance.rs`).
pub static ENHANCE: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
/// The app's shutter records (Video) rather than takes a photo.
pub static VIDEO_MODE: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

pub fn zoom() -> u16 {
    ZOOM.load(AO::Relaxed).clamp(100, ZOOM_MAX)
}

/// `px` (w x h, 0xRRGGBB) resized to ow x oh (nearest of 2x2 averages; for shrinking).
fn scale_image(px: &[u32], w: usize, h: usize, ow: usize, oh: usize) -> Vec<u32> {
    let mut out = Vec::with_capacity(ow * oh);
    for y in 0..oh {
        let sy = (y * h / oh).min(h - 2);
        for x in 0..ow {
            let sx = (x * w / ow).min(w - 2);
            let (a, b, c, d) = (px[sy * w + sx], px[sy * w + sx + 1], px[(sy + 1) * w + sx], px[(sy + 1) * w + sx + 1]);
            let avg = |s: u32| (((a >> s) & 0xFF) + ((b >> s) & 0xFF) + ((c >> s) & 0xFF) + ((d >> s) & 0xFF)) / 4;
            out.push(avg(16) << 16 | avg(8) << 8 | avg(0));
        }
    }
    out
}

/// The middle 1/(z/100) of `px` (w x h, 0xRRGGBB) enlarged back to w x h (bilinear).
pub fn zoom_image(px: &[u32], w: usize, h: usize, z: u16) -> Vec<u32> {
    let z = z.clamp(100, ZOOM_MAX) as usize;
    if z == 100 {
        return px.to_vec();
    }
    // Source window in 1/256 pixel steps.
    let (cw, ch) = (w * 100 * 256 / z, h * 100 * 256 / z);
    let (x0, y0) = ((w * 256 - cw) / 2, (h * 256 - ch) / 2);
    let xs: Vec<(usize, u32)> = (0..w)
        .map(|x| {
            let f = x0 + x * cw / w;
            ((f >> 8).min(w - 2), (f & 0xFF) as u32)
        })
        .collect();
    let mut out = Vec::with_capacity(w * h);
    for y in 0..h {
        let f = y0 + y * ch / h;
        let (sy, fy) = ((f >> 8).min(h - 2), (f & 0xFF) as u32);
        let (r0, r1) = (&px[sy * w..(sy + 1) * w], &px[(sy + 1) * w..(sy + 2) * w]);
        for &(sx, fx) in &xs {
            let mix = |a: u32, b: u32, t: u32| -> u32 {
                let mut o = 0;
                for sh in [0, 8, 16] {
                    let (ca, cb) = ((a >> sh) & 0xFF, (b >> sh) & 0xFF);
                    o |= ((ca * (256 - t) + cb * t) >> 8) << sh;
                }
                o
            };
            out.push(mix(mix(r0[sx], r0[sx + 1], fx), mix(r1[sx], r1[sx + 1], fx), fy));
        }
    }
    out
}

// ---- Video ----

/// Recorded video: 640 x 480 Motion JPEG, about 15 frames a second, no sound yet.
pub const VIDEO_W: usize = 640;
pub const VIDEO_H: usize = 480;
const VIDEO_FRAME_MS: u64 = 66;
/// Frames are kept in memory until the recording stops (the kernel heap is 256 MiB).
const VIDEO_MAX_BYTES: usize = 96 * 1024 * 1024;
const VIDEO_MAX_MS: u64 = 10 * 60 * 1000;
static REC_ON: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
static REC_SAVING: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
static REC_STARTED: AtomicU64 = AtomicU64::new(0);

struct Recording {
    enc: crate::mjpeg::Encoder,
    frames: Vec<Vec<u8>>,
    bytes: usize,
    first: u64,
    last: u64,
    next: u64,
    thumb: Vec<u32>,
    lesson: Option<crate::camlearn::Lesson>,
}
static REC: spin::Mutex<Option<Recording>> = spin::Mutex::new(None);

/// Start recording (the live view must be running from the front camera).
pub fn start_recording() {
    if !REC_SAVING.load(AO::SeqCst) {
        REC_STARTED.store(crate::time::uptime_ms(), AO::SeqCst);
        REC_ON.store(true, AO::SeqCst);
    }
}

/// Stop recording; the video is saved in the background.
pub fn stop_recording() {
    REC_ON.store(false, AO::SeqCst);
}

/// Seconds recorded so far (None: not recording).
pub fn recording_secs() -> Option<u64> {
    REC_ON.load(AO::SeqCst).then(|| crate::time::uptime_ms().saturating_sub(REC_STARTED.load(AO::SeqCst)) / 1000)
}

pub fn video_saving() -> bool {
    REC_SAVING.load(AO::SeqCst)
}

/// One live frame (`half`: 0xRRGGBB, WIDTH/2 x HEIGHT/2, not mirrored) for the recording.
fn record_frame(half: &[u32], hw: usize, hh: usize, now: u64) {
    let mut g = REC.lock();
    if !REC_ON.load(AO::SeqCst) {
        drop(g);
        return finish_recording();
    }
    let r = g.get_or_insert_with(|| Recording {
        enc: crate::mjpeg::Encoder::new(VIDEO_W, VIDEO_H, 75),
        frames: Vec::new(),
        bytes: 0,
        first: now,
        last: now,
        next: now,
        lesson: None,
        thumb: (0..THUMB_W * THUMB_H).map(|i| half[(i / THUMB_W * hh / THUMB_H) * hw + (i % THUMB_W) * hw / THUMB_W]).collect(),
    });
    if now < r.next {
        return;
    }
    // Behind (a slow frame): carry on from now rather than catching up.
    r.next = if now - r.next > VIDEO_FRAME_MS { now + VIDEO_FRAME_MS } else { r.next + VIDEO_FRAME_MS };
    let jpeg = if hw == VIDEO_W + 8 && hh == VIDEO_H + 6 {
        // The front camera's 648 x 486: the middle 640 x 480 as it is.
        let (ox, oy) = ((hw - VIDEO_W) / 2, (hh - VIDEO_H) / 2);
        r.enc.encode(&half[oy * hw + ox..], hw)
    } else {
        r.enc.encode(&scale_image(half, hw, hh, VIDEO_W, VIDEO_H), VIDEO_W)
    };
    r.bytes += jpeg.len();
    r.frames.push(jpeg);
    r.last = now;
    // The settings it was taken with: as they are at its end.
    r.lesson = crate::camsmart::lesson(true);
    let full = r.bytes >= VIDEO_MAX_BYTES || now - r.first >= VIDEO_MAX_MS;
    drop(g);
    if full {
        REC_ON.store(false, AO::SeqCst);
        finish_recording();
    }
}

/// Save what was recorded (if anything), in the background.
fn finish_recording() {
    let Some(r) = REC.lock().take() else {
        REC_ON.store(false, AO::SeqCst);
        return;
    };
    REC_ON.store(false, AO::SeqCst);
    if r.frames.is_empty() {
        return;
    }
    REC_SAVING.store(true, AO::SeqCst);
    let _ = crate::sched::spawn_sized(256 * 1024, move || {
        let n = r.frames.len() as u64;
        let span = r.last - r.first;
        let us = if n > 1 { (span * 1000 / (n - 1)).clamp(10_000, 1_000_000) } else { VIDEO_FRAME_MS * 1000 } as u32;
        let layout = crate::mjpeg::avi_layout(&r.frames, VIDEO_W as u32, VIDEO_H as u32, us);
        let parts = crate::mjpeg::avi_parts(&layout, &r.frames);
        let t = crate::time::uptime_ms();
        let res = save_media_parts("VID_", "AVI", &parts);
        REC_SAVING.store(false, AO::SeqCst);
        let secs = (span + VIDEO_FRAME_MS) / 1000;
        match res {
            Ok(name) => {
                crate::camsmart::learn(r.lesson, &name);
                println!("video: {name}, {n} frames in {} s, {} KB, written in {} ms", secs, r.bytes / 1024, crate::time::uptime_ms() - t);
                *LAST_PHOTO.lock() = Some((name.clone(), r.thumb));
                crate::desktop::camera_saved(&format!("Saved {name} ({} s) in {}", secs.max(1), folder()));
            }
            Err(e) => crate::desktop::camera_saved(&format!("Video not saved: {e}")),
        }
    });
}

pub fn app_error() -> Option<String> {
    APP_ERROR.lock().clone()
}

pub fn clear_app_error() {
    *APP_ERROR.lock() = None;
}

pub fn last_photo() -> Option<(String, Vec<u32>)> {
    LAST_PHOTO.lock().clone()
}

/// Photo `name` went into the private album: the Gallery button shows it no more.
pub fn forget_last_photo(name: &str) {
    let mut l = LAST_PHOTO.lock();
    if l.as_ref().is_some_and(|(n, _)| n == name) {
        *l = None;
    }
}

/// The Gallery button's picture read back from the folder (after a restart), unless a
/// photo was taken meanwhile.
pub fn set_last_photo_if_none(name: String, thumb: Vec<u32>) {
    let mut l = LAST_PHOTO.lock();
    if l.is_none() && thumb.len() == THUMB_W * THUMB_H {
        *l = Some((name, thumb));
    }
}

/// Manual exposure 0..=100 to sensor exposure*gain (16 = 1x).
fn manual_total(e: u8) -> u32 {
    // 8 .. MAX lines*gain, evenly spaced in stops (doubling every 100/ln2(MAX/8) steps).
    let max = AutoExposure::MAX as u64;
    let mut v = 8u64;
    let stops = 64 - (max / 8).leading_zeros() as u64; // whole doublings to MAX
    let want = e as u64 * stops * 16 / 100; // in 1/16 stops
    for _ in 0..want / 16 {
        v *= 2;
    }
    v = v * (16 + (want % 16)) / 16;
    v.clamp(4, max) as u32
}

/// A frame at half size (one colour pixel per 2x2 Bayer block), 0xRRGGBB, with
/// what auto exposure needs and the tone used (photos reuse it). One frame by itself:
/// the live view averages several (`LiveView`).
fn develop_g(frame: &[u8], a: &Adjust, g: &Geom) -> (Vec<u32>, FrameStats, Tone) {
    let (mut half, stats) = lzcommon::campic::half(frame, g);
    lzcommon::campic::remove_black(&mut half, g.black);
    let tone = Tone::new(&Levels::measure(&half), a);
    (tone.apply(&half), stats, tone)
}

/// A frame at full size, (w-1) x (h-1).
fn develop_full_g(frame: &[u8], tone: &Tone, g: &Geom) -> (usize, usize, Vec<u32>) {
    let mut one = lzcommon::campic::Burst::new(*g);
    one.add(frame, &lzcommon::campic::Noise::none());
    one.develop(tone)
}

/// Whether the screen wants 0x00RRGGBB (else 0x00BBGGRR).
fn screen_rgb() -> bool {
    crate::framebuffer::with_console(|c| c.encode_rgb(0xFF0000) == 0xFF0000).unwrap_or(true)
}

/// The live picture shown last (camera, width, height, 0xRRGGBB), while it runs.
type LastView = (u8, usize, usize, alloc::sync::Arc<Vec<u32>>);
static LAST_VIEW: spin::Mutex<Option<LastView>> = spin::Mutex::new(None);

/// Draw the live picture shown last into the viewfinder `view`: the window is being drawn
/// again (moved, another size) and the next live picture is still to come. False: there
/// is none of the camera chosen now.
pub fn draw_last_view(view: (usize, usize, usize, usize)) -> bool {
    let Some((source, sw, sh, src)) = LAST_VIEW.lock().clone() else { return false };
    if source != SOURCE.load(AO::SeqCst) {
        return false;
    }
    let (out, ox, oy, dw, dh) = fit_in_view(&src, sw, sh, view, false);
    crate::framebuffer::with_console(|c| c.put_part(&out, dw, ox, oy, ox, oy, ox + dw, oy + dh));
    true
}

/// A `sw` x `sh` picture (0xRRGGBB) fitted (4:3, centred) into `view`: the pixels as the
/// screen wants them, and where they go (x, y, w, h).
fn fit_in_view(src: &[u32], sw: usize, sh: usize, view: (usize, usize, usize, usize), white: bool) -> (Vec<u32>, usize, usize, usize, usize) {
    let (vx, vy, vw, vh) = view;
    let dw = vw.min(vh * sw / sh).max(1);
    let dh = (dw * sh / sw).min(vh).max(1);
    let (ox, oy) = (vx + (vw - dw) / 2, vy + (vh - dh) / 2);
    let rgb = screen_rgb();
    let xs: Vec<usize> = (0..dw).map(|x| x * sw / dw).collect();
    let mut out = Vec::with_capacity(dw * dh);
    for y in 0..dh {
        let row = &src[(y * sh / dh) * sw..][..sw];
        for &sx in &xs {
            let v = if white { 0xFF_FFFF } else { row[sx] };
            out.push(if rgb { v } else { (v & 0xFF) << 16 | (v & 0xFF00) | (v >> 16) & 0xFF });
        }
    }
    (out, ox, oy, dw, dh)
}

/// Draw a live picture into the viewfinder `view`, unless the viewfinder moved, its window
/// is being dragged or on its way to its place, or a menu covers it.
fn show_in_view(src: Vec<u32>, sw: usize, sh: usize, view: (usize, usize, usize, usize), source: u8, white: bool, note: Option<&str>) {
    let (out, ox, oy, dw, dh) = fit_in_view(&src, sw, sh, view, white);
    if crate::desktop::camera_view() != Some(view) {
        return;
    }
    *LAST_VIEW.lock() = Some((source, sw, sh, alloc::sync::Arc::new(src)));
    let suggestion = crate::camsmart::suggestion().map(|s| (s.text(), s.usable()));
    let zoomed = crate::desktop::camera_zoom_note();
    crate::framebuffer::with_console(|c| {
        // Another camera was picked meanwhile: the viewfinder was cleared for its picture.
        if crate::desktop::dragging() || crate::desktop::window_flying() || SOURCE.load(AO::SeqCst) != source {
            return;
        }
        let was = c.set_hidden(true);
        c.put_part(&out, dw, ox, oy, ox, oy, ox + dw, oy + dh);
        if let Some(t) = note {
            let size = crate::framebuffer::RasterHeight::Size24;
            let tw = crate::framebuffer::text_width(t, size, true);
            let ny = if t.starts_with("Too dark") { oy + dh / 2 } else { oy + dh - size.val() * 2 };
            c.draw_text_over(ox + dw.saturating_sub(tw) / 2, ny, t, crate::framebuffer::Color(0xE8, 0xEA, 0xF0), size, true);
        } else if let Some(t) = &zoomed {
            crate::desktop::draw_camera_zoom(c, (ox, oy, dw, dh), t);
        } else {
            // (Looked up before: no other lock is taken with the console held.)
            if let Some((text, usable)) = &suggestion {
                crate::desktop::draw_camera_suggestion(c, view, text, *usable);
            }
        }
        c.set_hidden(was);
        c.show_rect(ox, oy, dw, dh);
    });
}

/// Save a photo (PNG) in the camera folder on the USB stick: "IMG_0001.PNG", ...
fn save_photo(w: usize, h: usize, px: Vec<u32>) -> Result<String, String> {
    let png = crate::clipboard::png(&crate::clipboard::Picture { w, h, px }, |v| ((v >> 16) as u8, (v >> 8) as u8, v as u8));
    save_media("IMG_", "PNG", &png)
}

/// Write `data` as the next free "<prefix>NNNN.<ext>" in the camera folder (made if
/// missing). Returns the name.
pub fn save_media(prefix: &str, ext: &str, data: &[u8]) -> Result<String, String> {
    save_media_parts(prefix, ext, &[data])
}

/// `save_media` with the contents in pieces (see `fat::Volume::replace_parts`).
/// The NNNN of "IMG_NNNN.PNG" / "VID_NNNN.AVI".
pub fn media_number(name: &str) -> Option<u32> {
    let up = name.to_ascii_uppercase();
    let rest = up.strip_prefix("IMG_").or_else(|| up.strip_prefix("VID_"))?;
    let digits = rest.split('.').next()?;
    if digits.len() == 4 && digits.bytes().all(|b| b.is_ascii_digit()) {
        digits.parse().ok()
    } else {
        None
    }
}

pub fn save_media_parts(prefix: &str, ext: &str, parts: &[&[u8]]) -> Result<String, String> {
    save_media_by(prefix, ext, |v, e| v.replace_parts(e, parts, |_| {}))
}

/// The same for `len` bytes that `fill(from, out)` gives a piece at a time.
pub fn save_media_with(prefix: &str, ext: &str, len: usize, fill: impl Fn(usize, &mut [u8])) -> Result<String, String> {
    save_media_by(prefix, ext, |v, e| v.replace_with(e, len, &fill, |_| {}))
}

fn save_media_by(prefix: &str, ext: &str, write: impl FnOnce(&crate::fat::Volume, &crate::fat::Entry) -> Result<(), String>) -> Result<String, String> {
    static ONE: spin::Mutex<()> = spin::Mutex::new(());
    let _one = ONE.lock();
    let (disk, start) = crate::files::stick().ok_or("No USB stick to save on.")?;
    let v = crate::fat::Volume::open_at(disk, start)?;
    let mut dir = v.folder(0);
    for part in folder().split('/').filter(|p| !p.is_empty()) {
        dir = match v.find_name(dir, part)? {
            Some(e) if e.is_dir => v.folder(e.first),
            Some(_) => return Err(format!("\"{part}\" is a file, not a folder")),
            None => v.folder(v.create_dir_in(dir, part)?.first),
        };
    }
    let used: Vec<String> = v.list_dir(dir)?.into_iter().map(|e| e.name.to_ascii_uppercase()).collect();
    // One count for photos and videos, after the highest so far: the number says
    // which is newest (the gallery sorts by it).
    let next = used.iter().filter_map(|n| media_number(n)).max().unwrap_or(0) + 1;
    let name = (next..10_000)
        .chain(1..next)
        .map(|n| format!("{prefix}{n:04}.{ext}"))
        .find(|n| !used.contains(n))
        .ok_or("The folder is full.")?;
    let e = v.create_file_in(dir, &name)?;
    write(&v, &e.entry())?;
    // Files may have this folder open: read it again so the new file shows.
    crate::files::refresh_here();
    crate::desktop::files_changed();
    Ok(name)
}

/// The Camera app's live view (front camera) until the app goes away. Errors are
/// kept for the viewfinder to show.
pub fn app_live() {
    if let Err(e) = app_live_inner(false) {
        *APP_ERROR.lock() = Some(e);
    }
}

/// The Camera app's live view from the rear camera.
pub fn app_live_rear() {
    if let Err(e) = app_live_inner(true) {
        *APP_ERROR.lock() = Some(e);
    }
}

/// `cam rear`: start the rear camera, count its frames for 3 s, print what they look
/// like, and switch it off (a test without the Camera app).
pub fn rear_probe() {
    let _use = match camera_use("Terminal") {
        Ok(u) => u,
        Err(e) => return println!("cam rear: {e}"),
    };
    let _live = LiveGuard::start();
    let cam = match Cam::open("rear probe", camlink::BACK, 600, 32, false) {
        Ok(c) => c,
        Err(e) => return println!("rear camera: {e}"),
    };
    let t0 = crate::time::uptime_ms();
    let mut n = 0;
    let mut last = Err(String::new());
    while crate::time::uptime_ms() - t0 < 3000 && !crate::term::interrupted() {
        match cam.picture(500, false) {
            Ok(p) => {
                n += 1;
                last = Ok(p.data);
            }
            Err(e) if n == 0 => last = Err(e),
            Err(_) => {}
        }
    }
    match last {
        Ok(data) => {
            let (_, stats, _) = develop_g(data, &adjust(), &REAR_GEOM);
            // Raw 10-bit values of the first pixels of the middle row (black level check).
            let row = &data[REAR_GEOM.bpl * (REAR_H / 2)..][..8];
            println!("rear camera: {n} frames in 3 s, mean {} clipped {} per mille, raw middle row {:02x?}", stats.mean, stats.clipped, row);
        }
        Err(e) => println!("rear camera: no frames ({e})"),
    }
}

/// A photo being gathered: in the dark, from several frames.
struct Shot {
    burst: lzcommon::campic::Burst,
    frames: u32,
    noise: lzcommon::campic::Noise,
    noisy: bool,
    zoom: u16,
    thumb: Vec<u32>,
    lesson: Option<crate::camlearn::Lesson>,
    adjust: Adjust,
}

/// The live view's work on each frame, whatever camera it came from: exposure, noise
/// reduction, colours, learning, photos, video, and showing it.
struct LiveView {
    /// As `SOURCE`: 0 front, 2 back.
    cam: u8,
    geom: Geom,
    ae: AutoExposure,
    manual: Option<u32>,
    steady: lzcommon::campic::Temporal,
    levels: Option<Levels>,
    tuner: crate::camlearn::Tuner,
    next_look: u64,
    /// Frames since the exposure last changed.
    since_exposure: u32,
    /// Until when the picture counts as moving.
    moving_until: u64,
    shot: Option<Shot>,
    /// How noisy the last frame looked (`Noise::visible`).
    noise: u32,
    /// Just started, and the exposure isn't right yet: until when to wait for it at most.
    /// The pictures aren't shown so long (they jump between far too bright and dark).
    settling: Option<u64>,
}

/// The longest a starting camera's pictures are held back for their exposure (ms).
const SETTLE_MS: u64 = 800;
/// A new exposure shows in the pictures from this many frames later.
const EXPOSURE_LAG: u32 = 3;
/// The exposure the front and back camera ended with (0: none yet): the next start begins
/// there, most likely in the same light.
static LAST_TOTAL: [core::sync::atomic::AtomicU32; 2] = [const { core::sync::atomic::AtomicU32::new(0) }; 2];

/// Noise reduction takes over at this visible noise and lets go a little below it.
const QUIET: u32 = lzcommon::campic::Noise::WORTH;

impl LiveView {
    fn new(rear_cam: bool) -> LiveView {
        let geom = if rear_cam { REAR_GEOM } else { FRONT_GEOM };
        LiveView {
            cam: if rear_cam { 2 } else { 0 },
            geom,
            ae: AutoExposure::new(match LAST_TOTAL[rear_cam as usize].load(AO::Relaxed) {
                0 => 500,
                total => total,
            }),
            manual: None,
            steady: lzcommon::campic::Temporal::new(geom.w / 2, geom.h / 2),
            levels: None,
            tuner: Default::default(),
            next_look: 0,
            since_exposure: 0,
            moving_until: 0,
            shot: None,
            noise: 0,
            settling: Some(u64::MAX),
        }
    }

    /// One frame. Returns the exposure and gain to set, if they change; `focus` gets the
    /// developed picture (w, h, brightness).
    fn frame(&mut self, data: &[u8], view: Option<(usize, usize, usize, usize)>, focus: impl FnOnce(&[u32], usize, usize, u32)) -> Option<(u32, u16)> {
        use lzcommon::campic;
        let now = crate::time::uptime_ms();
        let (hw, hh) = (self.geom.w / 2, self.geom.h / 2);
        let rear_cam = self.cam == 2;
        let a = crate::camsmart::shown();
        let (mut px, stats) = campic::half(data, &self.geom);
        // Less noise: average over time where nothing moves, then smooth what is left.
        let noise = campic::Noise::measure(&px, hw, hh, self.geom.black);
        self.since_exposure += 1;
        if self.noise >= QUIET {
            let moved = self.steady.add(&mut px, &noise, self.since_exposure < 6);
            if moved > 60 && self.since_exposure >= 6 {
                self.moving_until = now + 1500;
            }
            self.steady.smooth(&mut px, &noise, self.noise);
        } else {
            self.steady.reset();
        }
        campic::remove_black(&mut px, self.geom.black);
        let fresh = Levels::measure(&px);
        if self.settling.is_some() {
            self.levels = None; // nobody sees them jump
        }
        let levels = match self.levels.as_mut() {
            Some(l) => {
                l.ease(&fresh);
                *l
            }
            None => *self.levels.insert(fresh),
        };
        let visible = noise.visible(&levels);
        self.noise = if self.noise >= QUIET && visible + 3 >= QUIET { visible.max(QUIET) } else { visible };
        let recording = REC_ON.load(AO::SeqCst);
        let moving = now < self.moving_until;
        if now >= self.next_look && self.since_exposure >= 6 {
            self.next_look = now + 350;
            let auto = (self.ae.total as u64 * AutoExposure::TARGET as u64 / stats.mean.max(1) as u64).min(self.ae.most() as u64) as u32;
            crate::camsmart::look(&mut self.tuner, self.cam, &campic::sample(&px), &levels, &stats, self.noise, self.ae.total, auto, moving, recording);
        }
        let tone = Tone::new(&levels, &a);
        let mut half = tone.apply(&px);
        drop(px);
        focus(&half, hw, hh, stats.mean);
        let z = zoom();
        if z > 100 {
            half = zoom_image(&half, hw, hh, z);
        }
        let set = self.expose(&a, &stats, moving, recording);
        if let Some(until) = self.settling {
            let until = until.min(now + SETTLE_MS);
            let settled = set.is_none() && self.since_exposure >= EXPOSURE_LAG;
            self.settling = (!settled && now < until).then_some(until);
            if self.settling.is_none() {
                println!("camera: first picture shown, exposure {:?} {} after {} ms", self.ae.split_now(), if settled { "right" } else { "not right yet" }, now + SETTLE_MS - until);
            }
        }
        // (A photo asked for before that waits for it too.)
        if self.settling.is_none() {
            self.photo(data, noise, &a, &half, z, now);
        }
        let view = view.filter(|_| self.settling.is_none());
        if recording || REC.lock().is_some() {
            record_frame(&half, hw, hh, now);
        }
        if let Some(v) = view {
            let flash = FLASH.load(AO::SeqCst);
            if flash > 0 {
                FLASH.store(flash - 1, AO::SeqCst);
            }
            // The selfie camera is mirrored, like a mirror (and every phone's); photos aren't.
            if !rear_cam {
                for row in half.chunks_mut(hw) {
                    row.reverse();
                }
            }
            // Too dark to see anything even at the longest exposure: the picture is
            // mostly noise. Show it dimmed with a word, not as coloured static.
            let dark = a.auto_exp && self.ae.total >= self.ae.most() / 10 * 9 && stats.mean < 2;
            if dark {
                for p in half.iter_mut() {
                    *p = (*p >> 3) & 0x1F1F1F;
                }
            }
            let profile = !rear_cam && crate::photos::profile_target().is_some();
            if profile && !dark {
                crate::photos::profile_guide(&mut half, hw, hh);
            }
            let note = if dark { Some("Too dark: add some light") } else if self.shot.is_some() { Some("Hold still...") } else if profile { Some("Profile photo: your face in the circle, then the shutter") } else { None };
            show_in_view(half, hw, hh, v, self.cam, flash > 0, note);
        }
        set
    }

    /// The exposure for the next frames, if it changes.
    fn expose(&mut self, a: &Adjust, stats: &FrameStats, moving: bool, recording: bool) -> Option<(u32, u16)> {
        // A photo's frames all have the same exposure.
        if self.shot.is_some() {
            return None;
        }
        let set = if a.auto_exp {
            self.manual = None;
            self.ae.ev = crate::camsmart::ev();
            // In the dark, longer frames gather more light: fewer of them for the rear
            // camera (its frames are twice as long already), for video (it must stay
            // smooth) and when something moves (it would blur).
            let longest = if recording || moving { 2 } else if self.cam == 2 { 3 } else { NIGHT_FRAMES };
            let was = core::mem::replace(&mut self.ae.longest, longest);
            let split = self.ae.split_now();
            let next = if self.settling.is_none() {
                self.ae.step(stats)
            } else if self.since_exposure >= EXPOSURE_LAG {
                self.ae.leap(stats)
            } else {
                None
            };
            next.or_else(|| (was != longest && AutoExposure::split_long(self.ae.total, was) != split).then_some(split))
        } else {
            let total = manual_total(a.exposure);
            if self.manual == Some(total) {
                return None;
            }
            self.manual = Some(total);
            self.ae.longest = 1;
            self.ae.total = total;
            Some(AutoExposure::split(total))
        };
        if set.is_some() {
            self.since_exposure = 0;
        }
        set
    }

    /// Take the photo that is due: from this frame, or in the dark from this one and the
    /// next few.
    fn photo(&mut self, data: &[u8], noise: lzcommon::campic::Noise, a: &Adjust, half: &[u32], zoom: u16, now: u64) {
        let (hw, hh) = (self.geom.w / 2, self.geom.h / 2);
        let due = PHOTO_AT.load(AO::SeqCst);
        if self.shot.is_none() && due != 0 && now >= due && !SAVING.load(AO::SeqCst) {
            SAVING.store(true, AO::SeqCst);
            PHOTO_AT.store(0, AO::SeqCst);
            FLASH.store(2, AO::SeqCst);
            self.shot = Some(Shot {
                burst: lzcommon::campic::Burst::new(self.geom),
                frames: if self.noise < QUIET { 1 } else { (self.noise / 5).clamp(2, 8) },
                noise,
                noisy: self.noise >= QUIET,
                zoom,
                thumb: (0..THUMB_W * THUMB_H).map(|i| half[(i / THUMB_W * hh / THUMB_H) * hw + (i % THUMB_W) * hw / THUMB_W]).collect(),
                lesson: crate::camsmart::lesson(false),
                adjust: *a,
            });
        }
        let Some(s) = self.shot.as_mut() else { return };
        s.burst.add(data, &s.noise);
        if s.burst.frames < s.frames {
            return;
        }
        let Some(s) = self.shot.take() else { return };
        let Some(levels) = self.levels else { return };
        let tone = Tone::new(&levels, &s.adjust);
        // Developing and compressing take a while: not on the live view's thread.
        let profile = crate::photos::profile_target().filter(|_| self.cam == 0);
        if profile.is_some() {
            // A profile photo (Settings > Account > Take Photo): not in the gallery.
            crate::photos::end_profile_photo();
        }
        let enhance = ENHANCE.load(AO::Relaxed);
        let _ = crate::sched::spawn_sized(512 * 1024, move || {
            let t = crate::time::uptime_ms();
            let (w, h, mut full) = s.burst.develop(&tone);
            if s.noisy {
                lzcommon::campic::clean_photo(&mut full, w, h);
                println!("photo: {} frames merged and cleaned in {} ms", s.frames, crate::time::uptime_ms() - t);
            }
            if let Some(i) = profile {
                crate::photos::set_photo(i, w, h, &full, true);
                SAVING.store(false, AO::SeqCst);
                crate::desktop::profile_photo_taken();
                return;
            }
            if s.zoom > 100 {
                full = zoom_image(&full, w, h, s.zoom);
            }
            if enhance {
                crate::enhance::enhance(&mut full, w, h);
            }
            let r = save_photo(w, h, full);
            SAVING.store(false, AO::SeqCst);
            match r {
                Ok(name) => {
                    *LAST_PHOTO.lock() = Some((name.clone(), s.thumb));
                    crate::desktop::camera_saved(&format!("Saved {name} in {}", folder()));
                    crate::camsmart::learn(s.lesson, &name);
                }
                Err(e) => crate::desktop::camera_saved(&format!("Photo not saved: {e}")),
            }
        });
    }
}

/// When the live view must end, and its timing for the log.
struct Watch {
    source: u8,
    name: &'static str,
    gone_since: Option<u64>,
    frames: u32,
    slowest: u64,
    stat_t: u64,
    turn_t: u64,
}

impl Watch {
    fn new(source: u8, name: &'static str) -> Watch {
        println!("camera: {name} live view started");
        Watch { source, name, gone_since: None, frames: 0, slowest: 0, stat_t: crate::time::uptime_ms(), turn_t: 0 }
    }

    /// Before each frame: why to stop, if so. Logs the timing every 5 s.
    fn turn(&mut self, l: &LiveView) -> Option<&'static str> {
        let t = crate::time::uptime_ms();
        if self.turn_t != 0 {
            self.slowest = self.slowest.max(t - self.turn_t);
        }
        self.turn_t = t;
        if t - self.stat_t >= 5000 {
            println!("camera: {} {} fps, slowest frame {} ms, exposure {:?}, noise {}", self.name, self.frames * 1000 / (t - self.stat_t) as u32, self.slowest, l.ae.split_now(), l.noise);
            (self.frames, self.slowest, self.stat_t) = (0, 0, t);
        }
        self.frames += 1;
        if SOURCE.load(AO::SeqCst) != self.source {
            return Some("switched camera");
        }
        if stop_asked() {
            return Some("asked to stop");
        }
        None
    }

    /// The viewfinder. Hidden (a menu over it, the gallery, a drag): keep streaming,
    /// don't draw. Gone for good (another screen): Err, the app restarts it when it
    /// comes back.
    fn view(&mut self) -> Result<Option<(usize, usize, usize, usize)>, &'static str> {
        let view = crate::desktop::camera_view();
        let now = crate::time::uptime_ms();
        if view.is_none() && !crate::desktop::camera_app_shown() {
            if now - *self.gone_since.get_or_insert(now) > 1500 {
                return Err("the app went away");
            }
        } else {
            self.gone_since = None;
        }
        Ok(view)
    }

    fn end(&self, l: &LiveView, why: &str) {
        println!("camera: {} live view stopped ({why})", self.name);
        // The camera stopping (another screen, a camera switch) ends a recording too.
        REC_ON.store(false, AO::SeqCst);
        finish_recording();
        if l.settling.is_none() && l.manual.is_none() {
            LAST_TOTAL[(l.cam == 2) as usize].store(l.ae.total, AO::Relaxed);
        }
        if l.shot.is_some() {
            // Its photo was still being gathered.
            SAVING.store(false, AO::SeqCst);
        }
    }
}

fn app_live_inner(rear_cam: bool) -> Result<(), String> {
    let _use = camera_use("Camera")?;
    let pretend = *SIM.lock();
    if let Some(scene) = pretend {
        app_live_sim(rear_cam, scene);
        return Ok(());
    }
    let mut af = Focus::new();
    AF_STATE.store(0, AO::SeqCst);
    let _live = LiveGuard::start();
    let mut live = LiveView::new(rear_cam);
    let (e0, g0) = live.ae.split_now();
    let cam = Cam::open("Camera app", if rear_cam { camlink::BACK } else { camlink::FRONT }, e0, g0, false)?;
    let mut result = Ok(());
    let mut watch = Watch::new(live.cam, if rear_cam { "back" } else { "front" });
    let why = loop {
        if let Some(why) = watch.turn(&live) {
            break why;
        }
        let data = match cam.picture(1000, true) {
            Ok(p) => p.data,
            Err(e) => {
                println!("camera app: {e}");
                result = Err(if rear_cam { format!("The rear camera sent no pictures ({e}).") } else { String::from("The camera stopped sending pictures.") });
                break "no pictures for 1 s";
            }
        };
        let view = match watch.view() {
            Ok(v) => v,
            Err(why) => break why,
        };
        let set = live.frame(data, view, |px, w, h, mean| {
            if cam.format.focus != 0 {
                if let Some(pos) = af.step(px, w, h, mean) {
                    let _ = cam.focus(pos);
                }
            }
        });
        if let Some((e, g)) = set {
            let _ = cam.expose(e, g);
        }
    };
    watch.end(&live, why);
    result
}

// ---- a pretend camera, for testing without one (QEMU) ----

/// `cam sim dark|room|sun`: the Camera app gets drawn frames of a room this light, with
/// a sensor's noise, in place of a camera's.
static SIM: spin::Mutex<Option<u32>> = spin::Mutex::new(None);

/// `cam sim driver`: the real way to a camera with everything but the chips, which the
/// driver makes up.
static NO_CHIPS: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

fn pretend_chips() -> bool {
    NO_CHIPS.load(AO::SeqCst)
}

fn pretend_links() -> Vec<Link> {
    ["INT33BE", "INT347A", "INT347E"]
        .iter()
        .enumerate()
        .map(|(index, id)| Link {
            index,
            sensor_id: String::from(*id),
            bus: 0,
            addresses: Vec::new(),
            lanes: 1,
            port: index as u8,
            degree: 0,
            clock_hz: 0,
            pmic_link: 0,
            pmic_type: 0,
            pmic_bus: 0,
            pmic_addr: 0,
            gpios: Vec::new(),
        })
        .collect()
}

/// Can there be a picture: is there a driver, or the pretend camera? Without either the
/// desktop doesn't show the Camera and Face ID. Asked while the dock is drawn.
pub fn there() -> bool {
    camprog::there() || SIM.lock().is_some()
}

pub fn simulate(what: Option<&str>) {
    NO_CHIPS.store(what == Some("driver"), AO::SeqCst);
    let light = match what {
        Some("dark") => Some(4),
        Some("room") => Some(130),
        Some("sun") => Some(3000),
        _ => None,
    };
    *SIM.lock() = light;
    clear_app_error();
    stop_live();
    println!("camera: {}", if light.is_some() || pretend_chips() { "pretend pictures (cam sim off for the real camera)" } else { "the real one" });
}

/// `light`: a white wall's signal per 1024 of exposure x gain.
fn app_live_sim(rear_cam: bool, light: u32) {
    let _live = LiveGuard::start();
    let mut live = LiveView::new(rear_cam);
    let g = live.geom;
    let mut rng = 0x2545_F491u32;
    let mut random = move || {
        rng ^= rng << 13;
        rng ^= rng >> 17;
        rng ^= rng << 5;
        rng
    };
    // Noise with a bell-shaped spread: sums of four, deviation 74.
    let bell: Vec<i16> = (0..8192).map(|_| random().to_le_bytes().iter().map(|&b| b as i16 / 2).sum::<i16>() - 254).collect();
    // The room: how much of the light each spot sends back, per mille of white.
    let spot = |x: usize, y: usize| -> [u32; 3] {
        let (u, v) = (x * 1000 / g.w, y * 1000 / g.h);
        let shade = 1000 - (u as u32) / 2;
        let c = match (u, v) {
            (80..=300, 100..=420) => [900, 950, 1000],                                    // window
            (400..=640, 330..=900) if (u as i32 - 520).pow(2) + (v as i32 - 520).pow(2) / 2 < 12_000 => [620, 420, 300], // head
            (700..=780, 500..=600) => [600, 80, 60],
            (780..=860, 500..=600) => [70, 420, 90],
            (860..=940, 500..=600) => [60, 110, 520],
            (_, 700..) => [180, 120, 80], // table
            _ => [330, 320, 280],         // wall
        };
        c.map(|k| k * shade / 1000)
    };
    let base: Vec<u16> = (0..g.w * g.h)
        .map(|i| {
            let (x, y) = (i % g.w, i / g.w);
            let [r, gr, b] = spot(x & !1, y & !1);
            // The sensor sees green best.
            (match (x & 1, y & 1) {
                (0, 0) => b * 65 / 100,
                (1, 1) => r * 55 / 100,
                _ => gr,
            }) as u16
        })
        .collect();
    let mut frame = alloc::vec![0u8; g.bpl * g.h];
    let mut exposure = live.ae.split_now();
    let mut watch = Watch::new(live.cam, "pretend");
    let why = loop {
        if let Some(why) = watch.turn(&live) {
            break why;
        }
        crate::sched::sleep_ms(20);
        let view = match watch.view() {
            Ok(v) => v,
            Err(why) => break why,
        };
        let gain = exposure.1 as u32;
        let total = exposure.0 as u64 * gain as u64 / 16;
        // 10-bit signal per mille, and its noise: read noise and light's own, times gain.
        let full = (total * light as u64 / 1024) as u32;
        let mut sd = [0i32; 64];
        for (k, s) in sd.iter_mut().enumerate() {
            let signal = k as u32 * 16;
            *s = ((signal * gain / 64 + gain * gain / 400) * 256).isqrt() as i32; // x16
        }
        let mut at = random() as usize;
        for (y, line) in frame.chunks_mut(g.bpl).enumerate() {
            at = at.wrapping_add(random() as usize);
            let row = &base[y * g.w..][..g.w];
            for (k, px) in row.chunks(25).enumerate() {
                let out = &mut line[k * 32..k * 32 + 32];
                let (mut acc, mut bits, mut o) = (0u32, 0, 0);
                for &p in px {
                    let v = ((p as u32 * full) / 1000).min(1023) as i32;
                    at = at.wrapping_add(1);
                    let v = v + g.black as i32 + bell[at & 8191] as i32 * sd[(v >> 4) as usize] / (74 * 16);
                    acc |= (v.clamp(0, 1023) as u32) << bits;
                    bits += 10;
                    while bits >= 8 {
                        out[o] = acc as u8;
                        acc >>= 8;
                        bits -= 8;
                        o += 1;
                    }
                }
                if bits > 0 {
                    out[o] = acc as u8;
                }
            }
        }
        if let Some(e) = live.frame(&frame, view, |_, _, _, _| {}) {
            exposure = e;
        }
    };
    watch.end(&live, why);
}

/// The infrared camera's pretend picture: a lit head in the dark (the same in any light).
fn app_live_ir_sim() {
    let _live = LiveGuard::start();
    println!("camera: pretend infrared live view started");
    let mut frame = alloc::vec![0u8; IR_FRAME];
    for y in 0..IR_H {
        for x in 0..IR_W {
            let (dx, dy) = (x as i32 - 320, y as i32 - 240);
            let r2 = dx * dx + dy * dy * 3 / 4;
            let v = if r2 < 110 * 110 { 900 - r2 / 40 } else { 40 + (300 - r2 / 500).max(0) } as u32;
            // 25 pixels of 10 bits to a 32-byte block (as `px` reads them).
            let (at, bit) = (y * IR_BPL + x / 25 * 32 + x % 25 * 10 / 8, x % 25 * 10 % 8);
            let v = v << bit;
            frame[at] |= v as u8;
            frame[at + 1] |= (v >> 8) as u8;
        }
    }
    while SOURCE.load(AO::SeqCst) == 1 && crate::desktop::camera_app_shown() && !stop_asked() {
        show_ir_app(&frame);
        crate::sched::sleep_ms(50);
    }
}

/// The live view runs `ir_capture` for the Camera app (ends when the app switches
/// camera or goes away).
static IR_APP: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// The Camera app's live view from the infrared camera.
pub fn app_live_ir() {
    let _use = match camera_use("Camera") {
        Ok(u) => u,
        Err(e) => {
            *APP_ERROR.lock() = Some(e);
            return;
        }
    };
    if SIM.lock().is_some() {
        return app_live_ir_sim();
    }
    IR_APP.store(true, AO::SeqCst);
    let t0 = crate::time::uptime_ms();
    ir_capture(24 * 3600, false);
    IR_APP.store(false, AO::SeqCst);
    if crate::time::uptime_ms() - t0 < 1500 && SOURCE.load(AO::SeqCst) == 1 && crate::desktop::camera_app_shown() {
        *APP_ERROR.lock() = Some(String::from("The infrared camera didn't start."));
    }
}
