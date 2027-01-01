//! One list of the disks our FAT code can use: USB storage devices (0, 1, ...) and
//! our own partition on the internal SSD (`SSD`), which looks like a whole disk
//! starting at block 0. Nothing outside that partition can be named from here.

use alloc::string::String;
use alloc::vec::Vec;

/// Disk number of the Zarus OS partition on the SSD.
pub const SSD: usize = 64;

pub fn read(disk: usize, lba: u64, count: usize) -> Result<Vec<u8>, String> {
    if disk == SSD {
        return crate::nvme::part_read(lba, count);
    }
    crate::usbstorage::with_disk(disk, |d, c| d.read(c, lba, count)).unwrap_or_else(|| Err(String::from("no such disk")))
}

pub fn write(disk: usize, lba: u64, data: &[u8]) -> Result<(), String> {
    if disk == SSD {
        return crate::nvme::part_write(lba, data);
    }
    crate::usbstorage::with_disk(disk, |d, c| d.write(c, lba, data)).unwrap_or_else(|| Err(String::from("no such disk")))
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
