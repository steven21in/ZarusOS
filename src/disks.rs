//! One list of the disks our FAT code can use: USB storage devices (0, 1, ...) and
//! our own partition on the internal SSD (`SSD`), which looks like a whole disk
//! starting at block 0. Nothing outside that partition can be named from here.

use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

/// Disk number of the Zarus OS partition on the SSD.
pub const SSD: usize = 64;

/// Reads, blocks read, writes and blocks written since the start (`stick` shows them).
static COUNTS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

fn note(what: usize, blocks: u64) {
    COUNTS[what].fetch_add(1, Ordering::Relaxed);
    COUNTS[what + 1].fetch_add(blocks, Ordering::Relaxed);
}

/// What was read and written since the start.
pub fn traffic() -> String {
    let [r, rb, w, wb] = [0, 1, 2, 3].map(|i| COUNTS[i].load(Ordering::Relaxed));
    alloc::format!("{r} reads ({} KiB), {w} writes ({} KiB) since the start", rb / 2, wb / 2)
}

pub fn read(disk: usize, lba: u64, count: usize) -> Result<Vec<u8>, String> {
    note(0, count as u64);
    if disk == SSD {
        return crate::nvme::part_read(lba, count);
    }
    // (In pieces: the keyboard, Bluetooth and other programs get their turn in between.)
    let mut out = Vec::with_capacity(count * 512);
    for at in (0..count).step_by(PIECE) {
        let n = PIECE.min(count - at);
        out.append(&mut on_usb(disk, |d, c| d.read(c, lba + at as u64, n))?);
    }
    Ok(out)
}

/// Blocks a USB drive reads or writes in one turn.
const PIECE: usize = 128;

fn on_usb<R>(disk: usize, f: impl FnOnce(&mut crate::usbstorage::Disk, &mut crate::xhci::Controller) -> Result<R, String>) -> Result<R, String> {
    crate::usbstorage::with_disk(disk, f).unwrap_or_else(|| Err(String::from("no such disk")))
}

pub fn write(disk: usize, lba: u64, data: &[u8]) -> Result<(), String> {
    note(2, data.len() as u64 / 512);
    if disk == SSD {
        return crate::nvme::part_write(lba, data);
    }
    if data.len() <= PIECE * 512 {
        return on_usb(disk, |d, c| d.write(c, lba, data));
    }
    let block = block_size(disk).unwrap_or(512);
    for (i, part) in data.chunks(PIECE * block).enumerate() {
        on_usb(disk, |d, c| d.write(c, lba + (i * PIECE) as u64, part))?;
    }
    Ok(())
}

pub fn block_size(disk: usize) -> Option<usize> {
    if disk == SSD {
        return crate::nvme::part_blocks().map(|_| 512);
    }
    crate::usbstorage::with_disk(disk, |d, _| d.block_size)
}

/// (name, size in blocks)
pub fn describe(disk: usize) -> Option<(String, u64)> {
    if disk == SSD {
        return crate::nvme::part_blocks().map(|b| (String::from("Zarus OS (SSD)"), b));
    }
    crate::usbstorage::with_disk(disk, |d, _| (d.name.clone(), d.blocks))
}

/// Every disk there is: USB ones, then the SSD partition once it passed its checks.
pub fn list() -> Vec<usize> {
    let mut v: Vec<usize> = (0..crate::usbstorage::count()).collect();
    if crate::nvme::fence().is_ok() {
        v.push(SSD);
    }
    v
}

/// Did the firmware start us from the SSD (our partition), not a USB stick?
pub fn booted_from_ssd() -> bool {
    let (nvme, guid) = crate::bootdev::booted();
    nvme && crate::nvme::fence().is_ok_and(|f| guid == Some(f.guid))
}
