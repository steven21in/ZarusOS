//! CAMDRV.EXE (apps/camdrv), the driver of the camera chips in a program of its own
//! (helper.rs). It switches a camera on and off and says which piece of memory the next
//! picture is in; camera.rs does everything with the pictures. Its settings come from Linux
//! and it is under the GPL, version 2, which can't be combined with this system's licence in
//! one program: that is why it is one of its own. Nothing here knows how its chips work, and
//! what the two say to each other (camlink.rs) fits any camera.
//!
//! Beside its jobs it has three calls, which only it can use:
//!
//!   LzDevMap(length) -> address           the camera receiver's registers (PCI)
//!   LzDevMemory(k, length, *physical) -> address
//!   LzDevI2c(bus << 8 | address, out, its length, in, its length) -> 0, or an `I2C_` number
//!
//! The receiver writes pictures to memory by itself, and there is no IOMMU set up that would
//! keep it to its buffers: the driver has to be trusted with that, as when it was part of the
//! kernel. If it breaks, the kernel goes on, and the buffers stay where they are.

use super::helper::{Answer, Def, Helper};
use super::win32::{Func, arg};
use super::{Frame, read_user, with_process, write_u64, write_user};
use crate::camlink::{self, Exposure, Format, One, Start, Wait};
use crate::i2c::Error;
use crate::memory::{frames, paging};
use crate::sysfiles;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};
use spin::Mutex;

/// (It stays while a camera is on, also when nobody asks for a picture, and a little longer.)
pub static DRIVER: Helper = Helper::new(Def { file: sysfiles::CAMDRV, word: "camdrv", tag: "[camera]", idle_ms: 30_000, busy: || ON.load(Ordering::SeqCst), job_ms: 10_000, per_second: 1 << 20, source: |_| None });

const MISSING: &str = "the camera driver (CAMDRV.EXE) is missing or doesn't start: update Zarus OS";
const BROKE: &str = "the camera driver stopped";

/// The camera receiver: Intel's CIO2.
const RECEIVER: (u16, u16) = (0x8086, 0x9D32);
/// Where the driver has the receiver's registers, and its memory.
const REGISTERS_AT: u64 = 0x132_0000_0000;
const MEMORY_AT: u64 = 0x133_0000_0000;
const I2C_MAX: u64 = 64;

/// The pieces of memory (physical address, length): taken once and never given back, since
/// the receiver may write there as long as it is on.
static PIECES: Mutex<[(u64, usize); camlink::PIECES]> = Mutex::new([(0, 0); camlink::PIECES]);
/// The chips the driver may talk to (bus, address): those of the cameras it was asked for.
static CHIPS: Mutex<Vec<(u8, u8)>> = Mutex::new(Vec::new());

/// A camera is on; and there is a new driver, which has to wait for that.
static ON: AtomicBool = AtomicBool::new(false);
static NEWER: AtomicBool = AtomicBool::new(false);

/// The driver's file changed (an update without a restart).
pub fn changed() {
    NEWER.store(true, Ordering::SeqCst);
    if !ON.load(Ordering::SeqCst) {
        take_newer();
    }
}

fn take_newer() {
    if NEWER.swap(false, Ordering::SeqCst) {
        DRIVER.changed();
    }
}

/// Is there a driver?
pub fn there() -> bool {
    DRIVER.there()
}

fn receiver() -> Option<crate::pci::Device> {
    crate::pci::scan().into_iter().find(|d| (d.vendor, d.device) == RECEIVER)
}

/// None: no picture in time, with what the driver says about it.
fn ask(kind: u64, data: &[u8]) -> Result<Result<Vec<u8>, String>, String> {
    let b = match DRIVER.ask(kind, data) {
        Answer::Found(b) => b,
        Answer::Broke => return Err(String::from(BROKE)),
        Answer::Missing => return Err(String::from(MISSING)),
    };
    let text = |b: &[u8]| -> String { String::from_utf8_lossy(b).chars().filter(|c| !c.is_control()).collect() };
    match b.split_first() {
        Some((&camlink::OK, rest)) => Ok(Ok(rest.to_vec())),
        Some((&camlink::NOTHING, rest)) => Ok(Err(text(rest))),
        Some((&camlink::FAILED, rest)) => Err(text(rest)),
        _ => Err(String::from(BROKE)),
    }
}

fn tell(kind: u64, data: &[u8]) -> Result<(), String> {
    ask(kind, data).map(|_| ())
}

/// A camera that is on, until `stop`.
pub struct Camera {
    start: Start,
    pub format: Format,
}

pub struct Picture {
    pub data: &'static [u8],
    /// How much of it the receiver wrote, and the picture's number.
    pub bytes: u32,
    pub number: u32,
}

impl Camera {
    /// `chips`: more chips of this camera than `start` names (bus, address).
    pub fn start(start: Start, chips: &[(u8, u8)]) -> Result<Camera, String> {
        if start.how & camlink::PRETEND == 0 {
            let named = [(start.bus as u8, start.address as u8), (start.power_bus as u8, start.power_address as u8)];
            let mut have = CHIPS.lock();
            for &c in named.iter().chain(chips) {
                if c.1 != 0 && !have.contains(&c) {
                    have.push(c);
                }
            }
            drop(have);
            receiver().ok_or_else(|| String::from("no camera receiver on PCI"))?.enable();
        }
        ON.store(true, Ordering::SeqCst);
        let format = match ask(camlink::START, &start.bytes()) {
            Ok(answer) => answer.ok().and_then(|b| Format::read(&b)).filter(|f| f.version == camlink::VERSION),
            Err(e) => {
                if e == BROKE {
                    stop(&start);
                }
                ON.store(false, Ordering::SeqCst);
                take_newer();
                return Err(e);
            }
        };
        match format {
            Some(format) => Ok(Camera { start, format }),
            None => {
                stop(&start);
                Err(String::from("this camera driver is for another version of the system"))
            }
        }
    }

    /// The next picture, or the newest if several wait. The receiver writes to its place
    /// again after a few more.
    pub fn picture(&self, ms: u32, newest: bool) -> Result<Picture, String> {
        let b = ask(camlink::FRAME, &Wait { ms, newest: newest as u32 }.bytes())??;
        let f = camlink::Frame::read(&b).ok_or(BROKE)?;
        let (at, len) = PIECES.lock().get(f.piece as usize).copied().unwrap_or((0, 0));
        let want = self.format.line_bytes as usize * self.format.height as usize;
        if at == 0 || want > len {
            return Err(String::from("the camera driver named memory it doesn't have"));
        }
        // SAFETY: pages taken for pictures (`dev_memory`) and never given back.
        Ok(Picture { data: unsafe { core::slice::from_raw_parts(at as *const u8, want) }, bytes: f.bytes, number: f.number })
    }

    pub fn expose(&self, lines: u32, gain: u16) -> Result<(), String> {
        tell(camlink::EXPOSE, &Exposure { lines, gain: gain as u32 }.bytes())
    }

    pub fn light(&self, value: u8) -> Result<(), String> {
        tell(camlink::LIGHT, &One { value: value as u32 }.bytes())
    }

    pub fn focus(&self, value: u16) -> Result<(), String> {
        tell(camlink::FOCUS, &One { value: value as u32 }.bytes())
    }

    pub fn stop(&self) {
        stop(&self.start);
    }
}

/// Switch a camera off.
pub fn stop(start: &Start) {
    if let Err(e) = tell(camlink::STOP, &start.bytes()) {
        crate::println!("camera: switching it off didn't work: {e}");
        if start.how & camlink::PRETEND == 0 {
            // Then at least nothing is written to memory any more.
            if let Some(d) = receiver() {
                d.stop_dma();
            }
        }
    }
    ON.store(false, Ordering::SeqCst);
    take_newer();
}

// ---- the driver's calls ----

fn pages(at: u64, len: usize) -> Vec<u64> {
    (0..len.div_ceil(4096) as u64).map(|k| at + k * 4096).collect()
}

/// Has the driver something at `at` already?
fn has(pml4: u64, at: u64) -> bool {
    // SAFETY: a leaf entry of this address space's own tables.
    paging::leaf(pml4, at).is_some_and(|e| unsafe { e.read_volatile() } != 0)
}

fn dev_map(f: &mut Frame) -> u64 {
    let len = arg(f, 0);
    let Some(pml4) = with_process(|p| p.pml4).filter(|_| DRIVER.calls()) else { return 0 };
    if has(pml4, REGISTERS_AT) {
        return REGISTERS_AT;
    }
    let Some((at, size)) = receiver().and_then(|d| d.bar_range(0)) else { return 0 };
    if len == 0 || len > size || at % 4096 != 0 {
        return 0;
    }
    if paging::map_user_device(pml4, REGISTERS_AT, &pages(at, len as usize)).is_err() { 0 } else { REGISTERS_AT }
}

fn dev_memory(f: &mut Frame) -> u64 {
    let (k, len, physical) = (arg(f, 0) as usize, arg(f, 1) as usize, arg(f, 2));
    let Some(pml4) = with_process(|p| p.pml4).filter(|_| DRIVER.calls()) else { return 0 };
    if k >= camlink::PIECES || len == 0 || len > camlink::PIECE_MAX {
        return 0;
    }
    let piece = {
        let mut p = PIECES.lock();
        if p[k].1 < len {
            // (A driver of a later version may want a longer one; the old one stays.)
            let whole = len.next_multiple_of(4096);
            match frames::alloc_contiguous(whole as u64 / 4096, 1 << 39) {
                Some(at) => p[k] = (at, whole),
                None => return 0,
            }
        }
        p[k]
    };
    let at = MEMORY_AT + (k * camlink::PIECE_MAX) as u64;
    if !has(pml4, at) && paging::map_user_frames(pml4, at, &pages(piece.0, piece.1), true, false).is_err() {
        return 0;
    }
    if write_u64(physical, piece.0) { at } else { 0 }
}

fn dev_i2c(f: &mut Frame) -> u64 {
    let (device, out, out_len, into, into_len) = (arg(f, 0), arg(f, 1), arg(f, 2), arg(f, 3), arg(f, 4));
    if out_len > I2C_MAX || into_len > I2C_MAX {
        return camlink::I2C_TOO_LONG;
    }
    let (bus, address) = ((device >> 8) as u8, device as u8);
    if !DRIVER.calls() || device >> 16 != 0 || !CHIPS.lock().contains(&(bus, address)) {
        return camlink::I2C_NOT_YOURS;
    }
    // (Nothing has no address.)
    let Some(out) = (if out_len == 0 { Some(Vec::new()) } else { read_user(out, out_len) }) else { return camlink::I2C_NOT_YOURS };
    let mut b = [0u8; I2C_MAX as usize];
    let b = &mut b[..into_len as usize];
    let went = {
        let buses = crate::touch::SPARE_BUSES.lock();
        let Some(bus) = buses.iter().find(|x| x.index == bus as usize) else { return camlink::I2C_NOT_YOURS };
        bus.transfer(address, &out, b)
    };
    match went {
        Ok(()) if b.is_empty() || write_user(into, b) => 0,
        Ok(()) => camlink::I2C_NOT_YOURS,
        Err(Error::NoAck(_)) => camlink::I2C_NO_ANSWER,
        Err(Error::Timeout) => camlink::I2C_TIMEOUT,
        Err(Error::TooLong) => camlink::I2C_TOO_LONG,
    }
}

/// `cam`: what there is of it.
pub fn info() -> String {
    let memory: usize = PIECES.lock().iter().map(|p| p.1).sum();
    format!("camera driver {}: {}, {} KB for pictures", sysfiles::NAMES[sysfiles::CAMDRV], if there() { "there" } else { "missing" }, memory / 1024)
}

pub static FUNCS: &[(&str, Func)] = &[("LzDevMap", dev_map), ("LzDevMemory", dev_memory), ("LzDevI2c", dev_i2c)];
