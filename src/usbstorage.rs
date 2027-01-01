//! USB mass storage (USB sticks, card readers): Bulk-Only Transport with SCSI commands.
//!
//! Used to update our own boot stick (`fat.rs` on top). Synchronous: every command
//! runs with the USB lock held, which is fine for the short bursts we need.

use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crate::xhci::{self, Controller, Device, IntIn};

pub struct Disk {
    pub controller: usize,
    dev: Device,
    rx: IntIn,
    /// Memory for what goes to and comes from it.
    pages: Vec<u64>,
    tx: IntIn,
    tag: u32,
    pub block_size: usize,
    pub blocks: u64,
    pub name: String,
}

pub fn is_storage(dev: &Device) -> bool {
    dev.interface_classes().iter().any(|i| i.1 == 8 && i.2 == 6 && i.3 == 0x50)
}

impl Disk {
    /// Run one SCSI command. `data_in`: bytes to read; `data_out`: bytes to write.
    fn command(&mut self, c: &mut Controller, cb: &[u8], data_in: usize, data_out: Option<&[u8]>) -> Result<Vec<u8>, String> {
        self.tag = self.tag.wrapping_add(1);
        let len = data_out.map_or(data_in, |d| d.len());
        let mut cbw = vec![0u8; 31];
        cbw[0..4].copy_from_slice(&0x4342_5355u32.to_le_bytes());
        cbw[4..8].copy_from_slice(&self.tag.to_le_bytes());
        cbw[8..12].copy_from_slice(&(len as u32).to_le_bytes());
        cbw[12] = if data_out.is_some() { 0x00 } else { 0x80 };
        cbw[14] = cb.len() as u8;
        cbw[15..15 + cb.len()].copy_from_slice(cb);
        c.bulk_send_wait(&mut self.tx, &cbw, 2000)?;

        let mut data = Vec::new();
        let mut stalled = false;
        if let Some(out) = data_out {
            for chunk in out.chunks(xhci::CHAIN) {
                if let Err(e) = c.bulk_chain(&mut self.tx, &self.pages, chunk.len(), Some(chunk), 5000) {
                    c.clear_halt(&mut self.dev, &self.tx);
                    return Err(format!("write: {e}"));
                }
            }
        } else {
            while data.len() < data_in {
                let want = (data_in - data.len()).min(xhci::CHAIN);
                match c.bulk_chain(&mut self.rx, &self.pages, want, None, 5000) {
                    Ok(part) => {
                        let short = part.len() < want;
                        data.extend_from_slice(&part);
                        if short {
                            break;
                        }
                    }
                    Err(_) => {
                        // A stall here means "no (more) data"; the status still follows.
                        c.clear_halt(&mut self.dev, &self.rx);
                        stalled = true;
                        break;
                    }
                }
            }
        }
        let mut csw = c.bulk_recv(&mut self.rx, 13, 5000);
        if csw.is_err() {
            c.clear_halt(&mut self.dev, &self.rx);
            csw = c.bulk_recv(&mut self.rx, 13, 5000);
        }
        let csw = csw?;
        if csw.len() < 13 || csw[0..4] != 0x5342_5355u32.to_le_bytes() {
            return Err(String::from("bad status from the device"));
        }
        let _ = stalled;
        match csw[12] {
            0 => Ok(data),
            1 => Err(String::from("command failed")),
            _ => Err(String::from("phase error")),
        }
    }

    fn ready(&mut self, c: &mut Controller) -> bool {
        let ok = self.command(c, &[0x00, 0, 0, 0, 0, 0], 0, None).is_ok();
        if !ok {
            let _ = self.command(c, &[0x03, 0, 0, 0, 18, 0], 18, None); // REQUEST SENSE
        }
        ok
    }

    pub fn read(&mut self, c: &mut Controller, lba: u64, count: usize) -> Result<Vec<u8>, String> {
        let mut out = Vec::with_capacity(count * self.block_size);
        let per = (65536 / self.block_size).max(1);
        let mut done = 0;
        while done < count {
            let n = (count - done).min(per);
            let l = (lba + done as u64) as u32;
            let cb = [0x28, 0, (l >> 24) as u8, (l >> 16) as u8, (l >> 8) as u8, l as u8, 0, (n >> 8) as u8, n as u8, 0];
            let d = self.command(c, &cb, n * self.block_size, None)?;
            if d.len() != n * self.block_size {
                return Err(format!("short read at block {l}"));
            }
            out.extend_from_slice(&d);
            done += n;
        }
        Ok(out)
    }

    pub fn write(&mut self, c: &mut Controller, lba: u64, data: &[u8]) -> Result<(), String> {
        if data.len() % self.block_size != 0 {
            return Err(String::from("write must be whole blocks"));
        }
        let per = (65536 / self.block_size).max(1);
        for (i, chunk) in data.chunks(per * self.block_size).enumerate() {
            let n = chunk.len() / self.block_size;
            let l = (lba + (i * per) as u64) as u32;
            let cb = [0x2A, 0, (l >> 24) as u8, (l >> 16) as u8, (l >> 8) as u8, l as u8, 0, (n >> 8) as u8, n as u8, 0];
            self.command(c, &cb, 0, Some(chunk))?;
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
    let opened = xhci::with_usb(|u| {
        let c = &mut u.controllers[controller];
        let (rx, tx) = c.open_bulk_sync(&mut dev, iface).ok_or("could not open its endpoints")?;
        let mut disk = Disk { controller, dev, rx, tx, pages: xhci::chain_pages(), tag: 0, block_size: 512, blocks: 0, name: String::new() };
        let inq = disk.command(c, &[0x12, 0, 0, 0, 36, 0], 36, None).map_err(|e| format!("inquiry: {e}"))?;
        if inq.len() >= 32 {
            let text: String = inq[8..32].iter().map(|&b| if b.is_ascii_graphic() { b as char } else { ' ' }).collect();
            disk.name = text.split_whitespace().collect::<Vec<_>>().join(" ");
        }
        Ok::<Disk, String>(disk)
    });
    let mut disk = match opened {
        Some(Ok(d)) => d,
        Some(Err(e)) => {
            out.push(format!("storage: {e}"));
            return out;
        }
        None => return out,
    };
    // A drive may need a moment, and an empty card reader never gets ready: keyboards and the
    // network go on meanwhile (USB is free between two tries).
    let mut tries = 0;
    while xhci::with_usb(|u| disk.ready(&mut u.controllers[controller])) != Some(true) {
        tries += 1;
        if tries == 10 {
            out.push(format!("storage: \"{}\": no medium", disk.name));
            return out;
        }
        crate::sched::sleep_ms(100);
    }
    let result = xhci::with_usb(move |u| {
        let c = &mut u.controllers[controller];
        let cap = disk.command(c, &[0x25, 0, 0, 0, 0, 0, 0, 0, 0, 0], 8, None).map_err(|e| format!("capacity: {e}"))?;
        if cap.len() < 8 {
            return Err(String::from("no capacity"));
        }
        disk.blocks = u32::from_be_bytes([cap[0], cap[1], cap[2], cap[3]]) as u64 + 1;
        disk.block_size = (u32::from_be_bytes([cap[4], cap[5], cap[6], cap[7]]) as usize).clamp(512, 4096);
        let line = format!("storage \"{}\": {} MiB, {}-byte blocks", disk.name, disk.blocks * disk.block_size as u64 >> 20, disk.block_size);
        u.storage.push(disk);
        DISKS_CHANGED.fetch_add(1, core::sync::atomic::Ordering::Release);
        Ok(line)
    });
    match result {
        Some(Ok(line)) => out.push(line),
        Some(Err(e)) => out.push(format!("storage: {e}")),
        None => {}
    }
    out
}

/// Run `f` on storage device `index` with its controller, USB lock held.
pub fn with_disk<R>(index: usize, f: impl FnOnce(&mut Disk, &mut Controller) -> R) -> Option<R> {
    xhci::with_usb(|u| {
        let xhci::Usb { controllers, storage, .. } = u;
        let d = storage.get_mut(index)?;
        let c = &mut controllers[d.controller];
        Some(f(d, c))
    })
    .flatten()
}

/// Bumped whenever the list of storage devices changes (fat::stick_volume remembers
/// the boot stick's volume until then).
pub static DISKS_CHANGED: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

pub fn count() -> usize {
    xhci::with_usb(|u| u.storage.len()).unwrap_or(0)
}
