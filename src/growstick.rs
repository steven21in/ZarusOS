//! A stick written from our image (tools/mkimage.py) has a partition only as big as the image.
//! At its first start this makes it as big as the stick (32 GB at most: the image's file
//! tables have room for that much). Only on a stick that carries the image's marks.
//!
//! Nothing moves: the tables are already long enough, and empty past the image's end. First
//! the partition grows, then the file system's own size, so a power cut leaves a sound stick
//! and the next start goes on.

use crate::disks;
use alloc::format;
use alloc::string::String;

/// The disk signature and the file system's maker, as tools/mkimage.py writes them.
const DISK_MARK: [u8; 4] = *b"ZSTK";
const MAKER: &[u8; 8] = b"ZARUSIMG";
/// The end of the stick stays free (some sticks give a size a little too big).
const SPARE: u64 = 2048;

/// At the first start from a stick, once the desktop is there: where the installer is.
fn welcome() {
    while !crate::desktop::answers() {
        crate::sched::sleep_ms(500);
    }
    crate::sched::sleep_ms(3000);
    while !crate::desktop::welcome() {
        crate::sched::sleep_ms(2000);
    }
    crate::println!("[stick] said welcome");
}

pub fn run() {
    for disk in 0..crate::usbstorage::count() {
        match grow(disk) {
            Ok(Some(gb)) => {
                crate::sched::spawn(welcome);
                crate::println!("[stick] first start from this stick: {gb} GB of it can be used now");
            }
            Ok(None) => {}
            Err(e) => crate::println!("[stick] can't use the whole stick: {e}"),
        }
    }
}

fn le32(b: &[u8], o: usize) -> u64 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]) as u64
}

fn grow(disk: usize) -> Result<Option<u64>, String> {
    let Some((_, blocks)) = disks::describe(disk).filter(|_| disks::block_size(disk) == Some(512)) else { return Ok(None) };
    let mut mbr = disks::read(disk, 0, 1)?;
    // One partition, FAT32, and our mark.
    let others = mbr[462..510].iter().any(|&b| b != 0);
    if mbr[510..512] != [0x55, 0xAA] || mbr[440..444] != DISK_MARK || mbr[450] != 0x0C || others {
        return Ok(None);
    }
    let (start, now) = (le32(&mbr, 454), le32(&mbr, 458));
    if start == 0 || start + now > blocks {
        return Ok(None);
    }
    let mut boot = disks::read(disk, start, 1)?;
    if &boot[3..11] != MAKER || &boot[82..90] != b"FAT32   " || boot[13] == 0 {
        return Ok(None);
    }
    let (reserved, fat, per, size) = (u16::from_le_bytes([boot[14], boot[15]]) as u64, le32(&boot, 36), boot[13] as u64, le32(&boot, 32));
    let most = reserved + boot[16] as u64 * fat + (fat * 128 - 2) * per;
    let new = (blocks.saturating_sub(start + SPARE)).min(most).min(u32::MAX as u64) / 2048 * 2048;
    if new <= size || size > now.max(new) {
        return Ok(None);
    }
    let new4 = (new as u32).to_le_bytes();
    if new > now {
        mbr[458..462].copy_from_slice(&new4);
        disks::write(disk, 0, &mbr)?;
    }
    boot[32..36].copy_from_slice(&new4);
    let copy = u16::from_le_bytes([boot[50], boot[51]]) as u64;
    if copy != 0 && copy < reserved {
        disks::write(disk, start + copy, &boot)?;
    }
    disks::write(disk, start, &boot)?;
    let v = crate::fat::Volume::open_at(disk, start)?;
    v.free_space_unknown()?;
    if disks::read(disk, start, 1)? != boot {
        return Err(format!("block {start} didn't read back the same"));
    }
    Ok(Some(new * 512 / 1_000_000_000))
}
