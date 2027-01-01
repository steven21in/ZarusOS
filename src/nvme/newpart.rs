//! A partition of our own on the SSD, for `ssdinstall`: made only in space that no partition
//! uses, never by changing, moving or shrinking one that is there. `remove` deletes that one again.
//!
//! The order keeps the disk whole if the power goes: the empty FAT32 volume is written into
//! the free space first (nothing points at it yet), then the backup partition table, then the
//! main one. Cut off anywhere, at least one table is whole, and every other partition's entry
//! is the same in both. A table with anything unusual about it isn't touched at all.

use super::*;
use crate::sysfiles::crc32;
use alloc::vec;

/// The smallest space worth installing into, and how much to suggest, in blocks.
pub const LEAST: u64 = 12 << 21;
/// Partitions start and end on whole MiB.
const ALIGN: u64 = 2048;
const TABLE: usize = 128 * 128;
const EFI_SYSTEM: [u8; 16] = [0x28, 0x73, 0x2A, 0xC1, 0x1F, 0xF8, 0xD2, 0x11, 0xBA, 0x4B, 0x00, 0xA0, 0xC9, 0x3E, 0xC9, 0x3B];

/// Free space, first and last block.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Room {
    pub first: u64,
    pub last: u64,
}

impl Room {
    pub fn blocks(&self) -> u64 {
        self.last + 1 - self.first
    }
}

/// Both copies of the partition table, checked.
struct Gpt {
    main: Vec<u8>,
    backup: Vec<u8>,
    entries: Vec<u8>,
}

fn u64_at(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap())
}

fn u32_at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}

fn put(b: &mut [u8], o: usize, v: &[u8]) {
    b[o..o + v.len()].copy_from_slice(v);
}

/// The header's own checksum, which counts itself as zero.
fn header_crc(h: &[u8]) -> u32 {
    let mut h = h[..92].to_vec();
    h[16..20].fill(0);
    crc32(&h)
}

fn header(lba: u64, other: Option<u64>) -> Result<(Vec<u8>, Vec<u8>), String> {
    let odd = |what: &str| Err(format!("the partition table is unusual ({what}), so it isn't changed"));
    let h = read(lba, 1)?;
    if &h[..8] != b"EFI PART" {
        return Err(String::from("the drive has no complete GPT partition table"));
    }
    if u32_at(&h, 12) != 92 || u32_at(&h, 80) != 128 || u32_at(&h, 84) != 128 {
        return odd("its size");
    }
    if header_crc(&h) != u32_at(&h, 16) || u64_at(&h, 24) != lba || other.is_some_and(|o| u64_at(&h, 32) != o) {
        return odd("its header");
    }
    let e = read(u64_at(&h, 72), TABLE / 512)?;
    if crc32(&e) != u32_at(&h, 88) {
        return odd("its checksum");
    }
    Ok((h, e))
}

/// The power went after `create` wrote the backup table and before the main one, or after
/// `remove` wrote the main one and before the backup: the backup has one more partition, ours, and everything else is the same. The main table still counts.
fn cut_off(main: &[u8], backup: &[u8]) -> bool {
    let mut more = main.chunks(128).zip(backup.chunks(128)).filter(|(a, b)| a != b);
    let name: Vec<u8> = LABEL.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let ours = more.next().is_some_and(|(a, b)| a.iter().all(|&x| x == 0) && b[..16] == EFI_SYSTEM && b[56..].starts_with(&name));
    ours && more.next().is_none()
}

impl Gpt {
    fn read() -> Result<Gpt, String> {
        init()?;
        if block_size() != 512 {
            return Err(String::from("the drive's blocks aren't 512 bytes"));
        }
        let blocks = DRIVE.lock().as_ref().map_or(0, |n| n.blocks);
        let mbr = read(0, 1)?;
        let kinds = [mbr[450], mbr[466], mbr[482], mbr[498]];
        if mbr[510..512] != [0x55, 0xAA] || kinds != [0xEE, 0, 0, 0] {
            return Err(String::from("the drive has no plain GPT partition table"));
        }
        let (main, entries) = header(1, None)?;
        let at = u64_at(&main, 32);
        if at <= 1 || at >= blocks {
            return Err(String::from("the backup partition table isn't on the drive"));
        }
        let (backup, copy) = header(at, Some(1))?;
        // The same disk, the same usable blocks, the same partitions.
        if (entries != copy && !cut_off(&entries, &copy)) || main[40..72] != backup[40..72] {
            return Err(String::from("the two copies of the partition table differ, so they aren't changed"));
        }
        let t = Gpt { main, backup, entries };
        let (first, last) = t.usable();
        let (e1, e2) = (u64_at(&t.main, 72), u64_at(&t.backup, 72));
        let n = (TABLE / 512) as u64;
        if e1 < 2 || e1 + n > first || first > last || e2 <= last || e2 + n > at {
            return Err(String::from("the partition table is unusual (its places), so it isn't changed"));
        }
        Ok(t)
    }

    fn usable(&self) -> (u64, u64) {
        (u64_at(&self.main, 40), u64_at(&self.main, 48))
    }

    /// First and last block of every partition, in order.
    fn used(&self) -> Result<Vec<(u64, u64)>, String> {
        let (from, to) = self.usable();
        let mut v: Vec<(u64, u64)> = self.entries.chunks(128).filter(|e| e[..16].iter().any(|&b| b != 0)).map(|e| (u64_at(e, 32), u64_at(e, 40))).collect();
        v.sort_unstable();
        let bad = v.iter().any(|&(a, b)| a < from || b > to || a > b) || v.windows(2).any(|w| w[0].1 >= w[1].0);
        if bad { Err(String::from("partitions overlap or lie outside the drive, so nothing is changed")) } else { Ok(v) }
    }

    /// The largest stretch no partition uses.
    fn room(&self) -> Result<Option<Room>, String> {
        let (from, to) = self.usable();
        let mut best: Option<Room> = None;
        let mut at = from;
        for (a, b) in self.used()?.into_iter().chain([(to + 1, to + 1)]) {
            let r = Room { first: at.div_ceil(ALIGN) * ALIGN, last: (a / ALIGN * ALIGN).saturating_sub(1) };
            if r.last > r.first && best.is_none_or(|x| x.blocks() < r.blocks()) {
                best = Some(r);
            }
            at = b + 1;
        }
        Ok(best)
    }
}

/// The largest free space on the drive, however small.
pub fn room() -> Result<Option<Room>, String> {
    Gpt::read()?.room()
}

/// Write blocks at `lba`; refused unless they lie wholly in `within`.
fn put_blocks(lba: u64, data: &[u8], within: Room) -> Result<(), String> {
    let mut g = DRIVE.lock();
    let n = g.as_mut().ok_or_else(|| String::from("no SSD"))?;
    if data.is_empty() || data.len() % 512 != 0 || lba < within.first || lba + (data.len() / 512) as u64 > within.last + 1 {
        crate::println!("nvme: REFUSED write at block {lba} (outside {}..={})", within.first, within.last);
        return Err(String::from("write outside the allowed blocks: refused"));
    }
    let mut at = lba;
    for chunk in data.chunks(XFER_PAGES * PAGE) {
        n.copy_in(chunk);
        n.xfer(IO_WRITE, at, chunk.len() / 512)?;
        at += (chunk.len() / 512) as u64;
    }
    n.flush()
}

/// Write blocks and see that they read back the same.
fn put_checked(lba: u64, data: &[u8], within: Room) -> Result<(), String> {
    put_blocks(lba, data, within)?;
    if read(lba, data.len() / 512)? != data { Err(format!("block {lba} didn't read back the same")) } else { Ok(()) }
}

/// An empty FAT32 volume called `label` that fills `r`.
fn format(r: Room, label: &[u8; 11]) -> Result<(), String> {
    let total = r.blocks();
    let per: u64 = match total >> 21 {
        0..=8 => 8,
        9..=16 => 16,
        17..=32 => 32,
        _ => 64,
    };
    if total > u32::MAX as u64 {
        return Err(String::from("the free space is over 2 TB"));
    }
    let fat = ((total / per + 2) * 4).div_ceil(512);
    // The files begin on a whole MiB, which suits the SSD.
    let data = (32 + 2 * fat).div_ceil(ALIGN) * ALIGN;
    let reserved = data - 2 * fat;
    let clusters = (total - data) / per;
    if !(65525..0x0FFF_FFF5).contains(&clusters) || reserved > 0xFFFF {
        return Err(String::from("the free space has an unsuitable size for FAT32"));
    }
    let mut b = vec![0u8; 512];
    put(&mut b, 0, &[0xEB, 0x58, 0x90]);
    put(&mut b, 3, b"ZARUSOS ");
    put(&mut b, 11, &512u16.to_le_bytes());
    b[13] = per as u8;
    put(&mut b, 14, &(reserved as u16).to_le_bytes());
    b[16] = 2;
    b[21] = 0xF8;
    put(&mut b, 24, &63u16.to_le_bytes());
    put(&mut b, 26, &255u16.to_le_bytes());
    put(&mut b, 28, &(r.first as u32).to_le_bytes());
    put(&mut b, 32, &(total as u32).to_le_bytes());
    put(&mut b, 36, &(fat as u32).to_le_bytes());
    put(&mut b, 44, &2u32.to_le_bytes());
    put(&mut b, 48, &1u16.to_le_bytes());
    put(&mut b, 50, &6u16.to_le_bytes());
    b[64] = 0x80;
    b[66] = 0x29;
    put(&mut b, 67, &crate::crypto::random32()[..4]);
    put(&mut b, 71, label);
    put(&mut b, 82, b"FAT32   ");
    put(&mut b, 510, &[0x55, 0xAA]);
    let mut info = vec![0u8; 512];
    put(&mut info, 0, b"RRaA");
    put(&mut info, 484, b"rrAa");
    put(&mut info, 488, &(clusters as u32 - 1).to_le_bytes());
    put(&mut info, 492, &3u32.to_le_bytes());
    put(&mut info, 510, &[0x55, 0xAA]);

    // Everything before the files, and the top folder: empty.
    let zero = vec![0u8; XFER_PAGES * PAGE];
    let mut at = 0;
    while at < data + per {
        let n = (zero.len() as u64 / 512).min(data + per - at);
        put_blocks(r.first + at, &zero[..n as usize * 512], r)?;
        at += n;
    }
    let mut f = vec![0u8; 512];
    for (k, v) in [0x0FFF_FFF8u32, 0x0FFF_FFFF, 0x0FFF_FFFF].iter().enumerate() {
        put(&mut f, k * 4, &v.to_le_bytes());
    }
    for k in 0..2 {
        put_checked(r.first + reserved + k * fat, &f, r)?;
    }
    let mut top = vec![0u8; 512];
    put(&mut top, 0, label);
    top[11] = 0x08;
    put_checked(r.first + data, &top, r)?;
    for k in [6, 0] {
        put_checked(r.first + k + 1, &info, r)?;
        put_checked(r.first + k, &b, r)?;
    }
    Ok(())
}

/// Give both tables (their headers, in the order to write them) the same new entries.
fn write_tables(headers: [&Vec<u8>; 2], entries: &[u8]) -> Result<(), String> {
    for h in headers {
        let mut h = h.clone();
        put(&mut h, 88, &crc32(entries).to_le_bytes());
        let crc = header_crc(&h);
        put(&mut h, 16, &crc.to_le_bytes());
        let (at, list) = (u64_at(&h, 24), u64_at(&h, 72));
        put_checked(list, entries, Room { first: list, last: list + (TABLE / 512) as u64 - 1 })?;
        put_checked(at, &h, Room { first: at, last: at })?;
    }
    if Gpt::read()?.entries != entries {
        return Err(String::from("the partition table didn't read back the same"));
    }
    Ok(())
}

/// Take our partition `f` (as `fence` found it) out of the table: its entry becomes empty,
/// every other one stays as it is, and no other block is written. The main table goes first:
/// cut off after it, what is left is what `cut_off` knows.
pub fn remove(f: Fence) -> Result<(), String> {
    let _one = FENCE_CHECK.lock();
    let t = Gpt::read()?;
    t.used()?;
    // Still the only one that is ours, and the very one that was asked about.
    let ours: Vec<Partition> = partitions()?.into_iter().filter(is_ours).collect();
    let [p] = ours.as_slice() else { return Err(format!("{} partitions are labelled {LABEL}: none is deleted", ours.len())) };
    let slot = (p.number - 1) as usize;
    let e = &t.entries[slot * 128..(slot + 1) * 128];
    if (p.first, p.last, p.guid) != (f.first, f.last, f.guid) || e[16..32] != f.guid || (u64_at(e, 32), u64_at(e, 40)) != (f.first, f.last) {
        return Err(String::from("the partition isn't what it was a moment ago"));
    }
    // From here on nothing may write to it any more.
    *FENCE.lock() = None;
    let mut entries = t.entries.clone();
    entries[slot * 128..(slot + 1) * 128].fill(0);
    write_tables([&t.main, &t.backup], &entries)?;
    crate::println!("nvme: partition {} \"{}\" deleted, blocks {}..={}", p.number, p.label, f.first, f.last);
    Ok(())
}

/// Make an empty FAT32 partition called LABEL in `r`, which must still be free. Every
/// other entry of the table stays as it is.
pub fn create(r: Room) -> Result<(), String> {
    let _one = FENCE_CHECK.lock();
    let t = Gpt::read()?;
    if t.room()? != Some(r) || r.blocks() < LEAST {
        return Err(String::from("the free space isn't what it was a moment ago"));
    }
    if partitions()?.iter().any(is_ours) {
        return Err(String::from("there is a partition of ours already"));
    }
    let slot = t.entries.chunks(128).position(|e| e.iter().all(|&b| b == 0)).ok_or_else(|| String::from("the partition table is full"))?;
    let mut label = [b' '; 11];
    label[..LABEL.len()].copy_from_slice(LABEL.as_bytes());
    format(r, &label)?;

    let mut entries = t.entries.clone();
    let e = &mut entries[slot * 128..(slot + 1) * 128];
    put(e, 0, &EFI_SYSTEM);
    let mut guid: [u8; 16] = crate::crypto::random32()[..16].try_into().unwrap();
    guid[7] = guid[7] & 0x0F | 0x40;
    guid[8] = guid[8] & 0x3F | 0x80;
    put(e, 16, &guid);
    put(e, 32, &r.first.to_le_bytes());
    put(e, 40, &r.last.to_le_bytes());
    for (k, c) in LABEL.encode_utf16().enumerate() {
        put(e, 56 + k * 2, &c.to_le_bytes());
    }
    write_tables([&t.backup, &t.main], &entries)?;
    crate::println!("nvme: new partition {} \"{}\", blocks {}..={}", slot + 1, LABEL, r.first, r.last);
    Ok(())
}
