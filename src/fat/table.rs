//! The FAT as far as it was read, in memory: a few megabytes at most. Every open and every
//! read of a part of a file walks the file's chain in it, each save looks for free space, and
//! Chromium asks for the free space every ten seconds, which reads all of it. From a USB stick
//! that was most of what was read.

use super::{WRITES, read};
use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::Ordering;
use x86_64::instructions::interrupts::without_interrupts;

/// Blocks kept together, and read together at least.
const GROUP: u64 = 8;
/// So many groups at most (8 MB).
const MOST: usize = 2048;

/// (disk, first block of the group) -> its bytes, and which drives there were then
/// (usbstorage::DISKS_CHANGED).
#[allow(clippy::type_complexity)]
static KEPT: spin::Mutex<(u64, BTreeMap<(usize, u64), Vec<u8>>)> = spin::Mutex::new((0, BTreeMap::new()));

fn with<R>(f: impl FnOnce(&mut BTreeMap<(usize, u64), Vec<u8>>) -> R) -> R {
    let drives = crate::usbstorage::DISKS_CHANGED.load(Ordering::Acquire);
    without_interrupts(|| {
        let mut k = KEPT.lock();
        if k.0 != drives {
            *k = (drives, BTreeMap::new());
        }
        f(&mut k.1)
    })
}

/// `count` blocks of the FAT at `lba`.
pub(super) fn blocks(disk: usize, lba: u64, count: usize) -> Result<Vec<u8>, String> {
    let (from, to) = (lba / GROUP * GROUP, (lba + count as u64).next_multiple_of(GROUP));
    let mut out = Vec::with_capacity((to - from) as usize * 512);
    let kept = with(|k| {
        (from..to).step_by(GROUP as usize).all(|g| k.get(&(disk, g)).map(|d| out.extend_from_slice(d)).is_some())
    });
    if !kept {
        // What is read while somebody writes may be out of date at once.
        let before = WRITES.load(Ordering::Acquire);
        out = match read(disk, from, (to - from) as usize) {
            Ok(d) => d,
            // (The last group may reach past the end of the disk.)
            Err(_) => return read(disk, lba, count),
        };
        with(|k| {
            if before % 2 == 0 && WRITES.load(Ordering::Acquire) == before {
                for (g, d) in (from..to).step_by(GROUP as usize).zip(out.chunks_exact(GROUP as usize * 512)) {
                    if k.len() >= MOST && !k.contains_key(&(disk, g)) {
                        k.pop_first();
                    }
                    k.insert((disk, g), Vec::from(d));
                }
            }
        });
    }
    let at = (lba - from) as usize * 512;
    out.drain(..at);
    out.truncate(count * 512);
    Ok(out)
}

/// `data` was written at `lba`. Not `ok`: nobody knows what is there now.
pub(super) fn written(disk: usize, lba: u64, data: &[u8], ok: bool) {
    let end = lba + (data.len() / 512) as u64;
    with(|k| {
        let first = lba / GROUP * GROUP;
        if !ok {
            k.retain(|&(d, g), _| d != disk || g < first || g >= end);
            return;
        }
        for (&(_, g), kept) in k.range_mut((disk, first)..(disk, end)) {
            let (a, b) = (g.max(lba), (g + GROUP).min(end));
            kept[(a - g) as usize * 512..(b - g) as usize * 512].copy_from_slice(&data[(a - lba) as usize * 512..(b - lba) as usize * 512]);
        }
    });
}
