//! USB mass storage (USB sticks, card readers): Bulk-Only Transport with SCSI commands.
//!
//! `fat.rs` is on top, and a system started from a stick has everything there. A cheap stick
//! takes up to a second for one write. Only other users of the drives wait for that: USB itself
//! is locked just to start each transfer and to see whether it has ended, so the Bluetooth
//! keyboard, pointer and speaker and the network go on meanwhile. (They used to wait too: a
//! browser playing a video from a stick made the pointer stick, with the processor idle.)

use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

use crate::line::Line;
use crate::xhci::{self, Controller, Device, IntIn, Usb};
use crate::{sched, time};

pub struct Disk {
    controller: usize,
    dev: Device,
    rx: IntIn,
    /// Memory for what goes to and comes from it.
    pages: Vec<u64>,
    tx: IntIn,
    tag: u32,
    block_size: usize,
    blocks: u64,
    name: String,
}

/// The drives. Whoever has them may sleep: always through `with_disks`, and USB after them.
static DISKS: spin::Mutex<Vec<Disk>> = spin::Mutex::new(Vec::new());
static LINE: Line = Line::new();
/// The thread that has them (0: none).
static HOLDER: AtomicU64 = AtomicU64::new(0);
/// Bytes in a block, blocks and name of each, without waiting for a drive at work.
static FACTS: spin::Mutex<Vec<(usize, u64, String)>> = spin::Mutex::new(Vec::new());

pub fn held_by(thread: u64) -> bool {
    HOLDER.load(Ordering::SeqCst) == thread
}

/// The drives, between two commands. None: USB is off.
fn with_disks<R>(f: impl FnOnce(&mut Vec<Disk>) -> R) -> Option<R> {
    // The crash screen's report: the code that crashed may have them.
    let crashed = crate::crash::CRASHED.load(Ordering::Relaxed) && !x86_64::instructions::interrupts::are_enabled();
    let end = time::deadline(1000);
    let stop = || xhci::given_up() || crashed && time::rdtsc() > end;
    let mut g = LINE.wait(|| DISKS.try_lock(), stop)?;
    HOLDER.store(sched::current_id(), Ordering::SeqCst);
    let r = f(&mut g);
    HOLDER.store(0, Ordering::SeqCst);
    drop(g);
    LINE.next();
    Some(r)
}

/// For sleep: no drive is in the middle of a command until this is dropped.
pub struct Paused(Option<spin::MutexGuard<'static, Vec<Disk>>>);

pub fn pause() -> Paused {
    let end = time::deadline(6000);
    Paused(LINE.wait(|| DISKS.try_lock(), || time::rdtsc() > end))
}

impl Drop for Paused {
    fn drop(&mut self) {
        if self.0.take().is_some() {
            LINE.next();
        }
    }
}

pub fn is_storage(dev: &Device) -> bool {
    dev.interface_classes().iter().any(|i| i.1 == 8 && i.2 == 6 && i.3 == 0x50)
}

/// The longest a drive took for one transfer since the start, in ms.
static LONGEST: AtomicU64 = AtomicU64::new(0);

pub fn longest_ms() -> u64 {
    LONGEST.load(Ordering::Relaxed)
}

fn usb<R>(controller: usize, f: impl FnOnce(&mut Controller) -> R) -> Result<R, String> {
    xhci::with_usb(|u: &mut Usb| f(&mut u.controllers[controller])).ok_or_else(|| String::from("USB is off"))
}

/// One transfer, `out` to the drive or `len` bytes from it, USB free for others while it takes.
fn transfer(controller: usize, ep: &mut IntIn, pages: &[u64], len: usize, out: Option<&[u8]>, ms: u64) -> Result<Vec<u8>, String> {
    let (from, end) = (time::uptime_ms(), time::deadline(ms));
    // (Most end at once: a stick reads a block in a fraction of a millisecond.)
    let (sent, mut done) = usb(controller, |c| {
        let sent = c.bulk_start(ep, pages, len, out)?;
        let done = c.bulk_end(ep, pages, &sent, true, false);
        Ok::<_, String>((sent, done))
    })??;
    loop {
        if let Some(r) = done {
            LONGEST.fetch_max(time::uptime_ms() - from, Ordering::Relaxed);
            return r;
        }
        if x86_64::instructions::interrupts::are_enabled() {
            sched::sleep_exact(1);
        }
        let late = time::rdtsc() > end;
        done = usb(controller, |c| c.bulk_end(ep, pages, &sent, false, late))?;
    }
}

impl Disk {
    /// The endpoint stalled: clear that.
    fn clear(&mut self, rx: bool) -> Result<(), String> {
        let ep = if rx { &self.rx } else { &self.tx };
        usb(self.controller, |c| c.clear_halt(&mut self.dev, ep))
    }

    /// Run one SCSI command. `data_in`: bytes to read; `data_out`: bytes to write.
    fn command(&mut self, cb: &[u8], data_in: usize, data_out: Option<&[u8]>) -> Result<Vec<u8>, String> {
        self.tag = self.tag.wrapping_add(1);
        let c = self.controller;
        let len = data_out.map_or(data_in, |d| d.len());
        let mut cbw = vec![0u8; 31];
        cbw[0..4].copy_from_slice(&0x4342_5355u32.to_le_bytes());
        cbw[4..8].copy_from_slice(&self.tag.to_le_bytes());
        cbw[8..12].copy_from_slice(&(len as u32).to_le_bytes());
        cbw[12] = if data_out.is_some() { 0x00 } else { 0x80 };
        cbw[14] = cb.len() as u8;
        cbw[15..15 + cb.len()].copy_from_slice(cb);
        transfer(c, &mut self.tx, &self.pages, cbw.len(), Some(&cbw), 2000)?;

        let mut data = Vec::new();
        if let Some(out) = data_out {
            for chunk in out.chunks(xhci::CHAIN) {
                if let Err(e) = transfer(c, &mut self.tx, &self.pages, chunk.len(), Some(chunk), 5000) {
                    self.clear(false)?;
                    return Err(format!("write: {e}"));
                }
            }
        } else {
            while data.len() < data_in {
                let want = (data_in - data.len()).min(xhci::CHAIN);
                match transfer(c, &mut self.rx, &self.pages, want, None, 5000) {
                    Ok(part) => {
                        let short = part.len() < want;
                        data.extend_from_slice(&part);
                        if short {
                            break;
                        }
                    }
                    Err(_) => {
                        // A stall here means "no (more) data"; the status still follows.
                        self.clear(true)?;
                        break;
                    }
                }
            }
        }
        let mut csw = transfer(c, &mut self.rx, &self.pages, 13, None, 5000);
        if csw.is_err() {
            self.clear(true)?;
            csw = transfer(c, &mut self.rx, &self.pages, 13, None, 5000);
        }
        let csw = csw?;
        if csw.len() < 13 || csw[0..4] != 0x5342_5355u32.to_le_bytes() {
            return Err(String::from("bad status from the device"));
        }
        match csw[12] {
            0 => Ok(data),
            1 => Err(String::from("command failed")),
            _ => Err(String::from("phase error")),
        }
    }

    fn ready(&mut self) -> bool {
        let ok = self.command(&[0x00, 0, 0, 0, 0, 0], 0, None).is_ok();
        if !ok {
            let _ = self.command(&[0x03, 0, 0, 0, 18, 0], 18, None); // REQUEST SENSE
        }
        ok
    }

    fn read(&mut self, lba: u64, count: usize) -> Result<Vec<u8>, String> {
        let mut out = Vec::with_capacity(count * self.block_size);
        let per = (65536 / self.block_size).max(1);
        let mut done = 0;
        while done < count {
            let n = (count - done).min(per);
            let l = (lba + done as u64) as u32;
            let cb = [0x28, 0, (l >> 24) as u8, (l >> 16) as u8, (l >> 8) as u8, l as u8, 0, (n >> 8) as u8, n as u8, 0];
            let d = self.command(&cb, n * self.block_size, None)?;
            if d.len() != n * self.block_size {
                return Err(format!("short read at block {l}"));
            }
            out.extend_from_slice(&d);
            done += n;
        }
        Ok(out)
    }

    fn write(&mut self, lba: u64, data: &[u8]) -> Result<(), String> {
        if data.len() % self.block_size != 0 {
            return Err(String::from("write must be whole blocks"));
        }
        let per = (65536 / self.block_size).max(1);
        for (i, chunk) in data.chunks(per * self.block_size).enumerate() {
            let n = chunk.len() / self.block_size;
            let l = (lba + (i * per) as u64) as u32;
            let cb = [0x2A, 0, (l >> 24) as u8, (l >> 16) as u8, (l >> 8) as u8, l as u8, 0, (n >> 8) as u8, n as u8, 0];
            self.command(&cb, 0, Some(chunk))?;
        }
        Ok(())
    }
}

/// Set up a storage device. Returns lines for the USB report.
pub fn start(controller: usize, mut dev: Device) -> Vec<String> {
    let mut out = Vec::new();
    let Some(iface) = dev.interface_classes().iter().find(|i| i.1 == 8 && i.2 == 6 && i.3 == 0x50).map(|i| i.0) else {
        return out;
    };
    let opened = usb(controller, |c| {
        let eps = c.open_bulk_sync(&mut dev, iface);
        c.leave_to_it(dev.slot);
        eps
    });
    let (rx, tx) = match opened {
        Ok(Some(eps)) => eps,
        Ok(None) => return vec![String::from("storage: could not open its endpoints")],
        Err(_) => return out,
    };
    let mut disk = Disk { controller, dev, rx, tx, pages: xhci::chain_pages(), tag: 0, block_size: 512, blocks: 0, name: String::new() };
    match disk.command(&[0x12, 0, 0, 0, 36, 0], 36, None) {
        Ok(inq) if inq.len() >= 32 => {
            let text: String = inq[8..32].iter().map(|&b| if b.is_ascii_graphic() { b as char } else { ' ' }).collect();
            disk.name = text.split_whitespace().collect::<Vec<_>>().join(" ");
        }
        Ok(_) => {}
        Err(e) => return vec![format!("storage: inquiry: {e}")],
    }
    // A drive may need a moment, and an empty card reader never gets ready.
    let mut tries = 0;
    while !disk.ready() {
        tries += 1;
        if tries == 10 {
            out.push(format!("storage: \"{}\": no medium", disk.name));
            return out;
        }
        sched::sleep_ms(100);
    }
    let cap = match disk.command(&[0x25, 0, 0, 0, 0, 0, 0, 0, 0, 0], 8, None) {
        Ok(cap) if cap.len() >= 8 => cap,
        Ok(_) => return vec![String::from("storage: no capacity")],
        Err(e) => return vec![format!("storage: capacity: {e}")],
    };
    disk.blocks = u32::from_be_bytes([cap[0], cap[1], cap[2], cap[3]]) as u64 + 1;
    disk.block_size = (u32::from_be_bytes([cap[4], cap[5], cap[6], cap[7]]) as usize).clamp(512, 4096);
    out.push(format!("storage \"{}\": {} MiB, {}-byte blocks", disk.name, disk.blocks * disk.block_size as u64 >> 20, disk.block_size));
    let facts = (disk.block_size, disk.blocks, disk.name.clone());
    with_disks(|d| {
        d.push(disk);
        FACTS.lock().push(facts);
        DISKS_CHANGED.fetch_add(1, Ordering::Release);
    });
    out
}

fn on<R>(index: usize, f: impl FnOnce(&mut Disk) -> Result<R, String>) -> Result<R, String> {
    with_disks(|d| d.get_mut(index).map(f)).flatten().unwrap_or_else(|| Err(String::from("no such disk")))
}

/// `count` blocks of drive `index` from `lba`.
pub fn read(index: usize, lba: u64, count: usize) -> Result<Vec<u8>, String> {
    on(index, |d| d.read(lba, count))
}

pub fn write(index: usize, lba: u64, data: &[u8]) -> Result<(), String> {
    on(index, |d| d.write(lba, data))
}

/// Bytes in a block, blocks, name.
pub fn facts(index: usize) -> Option<(usize, u64, String)> {
    FACTS.lock().get(index).cloned()
}

/// Bumped whenever the list of storage devices changes (fat::stick_volume remembers
/// the boot stick's volume until then).
pub static DISKS_CHANGED: AtomicU64 = AtomicU64::new(0);

pub fn count() -> usize {
    FACTS.lock().len()
}
