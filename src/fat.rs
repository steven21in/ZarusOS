//! Just enough FAT32 to find and replace `EFI\BOOT\BOOTX64.EFI` on our boot stick.
//!
//! Replacing is done so that a power cut at any moment leaves either the old or the
//! new file: the new data goes into free clusters first, then the directory entry is
//! switched over (one sector write), and only then are the old clusters freed.

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crate::disks;

mod dirs;
mod table;
pub use dirs::{DirEntry, now_fat, valid_name as dirs_valid_name};

#[derive(Clone)]
pub struct Volume {
    disk: usize,
    /// First block of the partition.
    start: u64,
    sector: usize,
    per_cluster: usize,
    reserved: u64,
    fats: u64,
    fat_size: u64,
    root: u32,
    data_start: u64,
    clusters: u32,
    /// FSInfo sector (free-space hint), relative to the partition; 0 if none.
    fsinfo: u64,
}

/// Where a file's directory entry is, and what it says.
pub struct Entry {
    sector: u64,
    offset: usize,
    pub first: u32,
    pub size: u32,
}

const EOC: u32 = 0x0FFF_FFFF;

/// A file being written piece by piece (`Volume::stream_start`).
pub struct Stream {
    clusters: Vec<u32>,
    len: usize,
    /// Bytes received, and clusters written out so far.
    got: usize,
    written: usize,
    buf: Vec<u8>,
}

impl Stream {
    pub fn received(&self) -> usize {
        self.got
    }
}

fn read(disk: usize, lba: u64, count: usize) -> Result<Vec<u8>, String> {
    disks::read(disk, lba, count)
}

/// Bumped before and after every write to a disk (odd while one is under way):
/// remembered folder listings (dirs.rs) are only good for the value they were read at.
pub(crate) static WRITES: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

fn write(disk: usize, lba: u64, data: &[u8]) -> Result<(), String> {
    use core::sync::atomic::Ordering;
    WRITES.fetch_add(1, Ordering::AcqRel);
    dirs::written(disk, lba, (data.len() as u64).div_ceil(512));
    let r = disks::write(disk, lba, data);
    table::written(disk, lba, data, r.is_ok());
    WRITES.fetch_add(1, Ordering::AcqRel);
    r
}

fn le16(b: &[u8], o: usize) -> u64 {
    u16::from_le_bytes([b[o], b[o + 1]]) as u64
}

fn le32(b: &[u8], o: usize) -> u64 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]) as u64
}

/// Date and time now, as folder entries hold them (two-second steps; 1 Jan 2026 if the
/// clock looks unset).
fn stamp() -> ([u8; 2], [u8; 2]) {
    let (y, mo, d) = crate::time::date().map_or((2026, 1, 1), |(y, mo, d, _)| (y, mo, d));
    let date = y.saturating_sub(1980) << 9 | (mo as u16) << 5 | d as u16;
    let t = crate::time::seconds_today().unwrap_or(0);
    let time = ((t / 3600) << 11 | (t / 60 % 60) << 5 | t % 60 / 2) as u16;
    (date.to_le_bytes(), time.to_le_bytes())
}

impl Volume {
    /// Find a FAT32 volume on storage device `disk` (no partition table, MBR or GPT).
    pub fn open(disk: usize) -> Result<Volume, String> {
        let block = disks::block_size(disk).ok_or("no such disk")?;
        if block != 512 {
            return Err(format!("{block}-byte blocks aren't supported"));
        }
        let b0 = read(disk, 0, 1)?;
        let mut candidates = vec![0u64];
        if b0[510] == 0x55 && b0[511] == 0xAA {
            for i in 0..4 {
                let e = &b0[446 + i * 16..462 + i * 16];
                let lba = le32(e, 8);
                if e[4] == 0xEE {
                    // GPT: look through its partition entries.
                    let h = read(disk, 1, 1)?;
                    if &h[0..8] == b"EFI PART" {
                        let (elba, n, size) = (le32(&h, 72), le32(&h, 80).min(128), le32(&h, 84).max(128));
                        let per = 512 / size as usize;
                        let blocks = (n as usize).div_ceil(per.max(1));
                        let ents = read(disk, elba, blocks.max(1))?;
                        for k in 0..n as usize {
                            let ent = &ents[k * size as usize..];
                            if ent[0..16].iter().any(|&x| x != 0) {
                                candidates.push(le32(ent, 32) | le32(ent, 36) << 32);
                            }
                        }
                    }
                } else if e[4] != 0 && lba != 0 {
                    candidates.push(lba);
                }
            }
        }
        for start in candidates {
            let bs = if start == 0 { b0.clone() } else { read(disk, start, 1)? };
            if let Some(v) = Self::from_boot(disk, start, &bs) {
                return Ok(v);
            }
        }
        Err(String::from("no FAT32 volume"))
    }

    /// The FAT32 volume that starts at block `start` of storage device `disk`.
    pub fn open_at(disk: usize, start: u64) -> Result<Volume, String> {
        let block = disks::block_size(disk).ok_or("no such disk")?;
        if block != 512 {
            return Err(format!("{block}-byte blocks aren't supported"));
        }
        Self::from_boot(disk, start, &read(disk, start, 1)?).ok_or_else(|| String::from("no FAT32 volume"))
    }

    fn from_boot(disk: usize, start: u64, bs: &[u8]) -> Option<Volume> {
        if &bs[82..87] == b"FAT32" && le16(bs, 11) == 512 && bs[13] != 0 {
            let reserved = le16(bs, 14);
            let fats = bs[16] as u64;
            let fat_size = le32(bs, 36);
            let total = if le16(bs, 19) != 0 { le16(bs, 19) } else { le32(bs, 32) };
            let data_start = reserved + fats * fat_size;
            let per_cluster = bs[13] as usize;
            return Some(Volume {
                disk,
                start,
                sector: 512,
                per_cluster,
                reserved,
                fats,
                fat_size,
                root: le32(bs, 44) as u32,
                data_start,
                clusters: (total.saturating_sub(data_start) / per_cluster as u64) as u32,
                fsinfo: le16(bs, 48),
            });
        }
        None
    }

    fn cluster_bytes(&self) -> usize {
        self.sector * self.per_cluster
    }

    fn cluster_lba(&self, c: u32) -> u64 {
        self.start + self.data_start + (c as u64 - 2) * self.per_cluster as u64
    }

    fn fat_lba(&self, copy: u64, c: u32) -> (u64, usize) {
        let byte = c as u64 * 4;
        (self.start + self.reserved + copy * self.fat_size + byte / 512, (byte % 512) as usize)
    }

    fn chain(&self, first: u32) -> Result<Vec<u32>, String> {
        let mut out = Vec::new();
        let mut c = first;
        // FAT sectors read 8 at a time and kept while the chain stays in them: a big
        // file's chain used to cost one disk read per cluster.
        let mut held: (u64, Vec<u8>) = (u64::MAX, Vec::new());
        while (2..0x0FFF_FFF8).contains(&c) {
            out.push(c);
            if out.len() > self.clusters as usize {
                return Err(String::from("broken cluster chain"));
            }
            let (lba, off) = self.fat_lba(0, c);
            if !(held.0..held.0 + 8).contains(&lba) {
                let fat_end = self.start + self.reserved + self.fat_size;
                held = (lba, table::blocks(self.disk, lba, (fat_end - lba).clamp(1, 8) as usize)?);
            }
            let at = (lba - held.0) as usize * 512 + off;
            c = le32(&held.1, at) as u32 & 0x0FFF_FFFF;
        }
        Ok(out)
    }

    /// Where a file is on the disk: (place in the file, block, blocks), in order.
    pub fn extents(&self, first: u32) -> Option<Vec<(u64, u64, u64)>> {
        if self.sector != 512 {
            return None;
        }
        let mut out: Vec<(u64, u64, u64)> = Vec::new();
        for (i, c) in self.chain(first).ok()?.into_iter().enumerate() {
            let (lba, n) = (self.cluster_lba(c), self.per_cluster as u64);
            match out.last_mut() {
                Some(e) if e.1 + e.2 == lba => e.2 += n,
                _ => out.push((i as u64 * self.cluster_bytes() as u64, lba, n)),
            }
        }
        Some(out)
    }

    /// `into.len()` bytes of a file from `offset` (cut short at its end: returns the count).
    pub fn read_file_range(&self, first: u32, size: u64, offset: u64, into: &mut [u8]) -> Result<usize, String> {
        if offset >= size || into.is_empty() {
            return Ok(0);
        }
        let want = (into.len() as u64).min(size - offset) as usize;
        let cb = self.cluster_bytes() as u64;
        let chain = self.chain(first)?;
        let mut done = 0usize;
        while done < want {
            let at = offset + done as u64;
            let i = (at / cb) as usize;
            let skip = (at % cb) as usize;
            let Some(&c0) = chain.get(i) else { return Err(String::from("file shorter than its size")) };
            // Consecutive clusters in one read, up to 1 MiB.
            let mut j = i + 1;
            let need = (skip + want - done).div_ceil(cb as usize);
            while j < chain.len() && chain[j] == chain[j - 1] + 1 && j - i < need && (j - i + 1) * (cb as usize) <= 1 << 20 {
                j += 1;
            }
            let data = read(self.disk, self.cluster_lba(c0), self.per_cluster * (j - i))?;
            let n = (data.len() - skip).min(want - done);
            into[done..done + n].copy_from_slice(&data[skip..skip + n]);
            done += n;
        }
        Ok(done)
    }

    /// Find `name` (8.3, upper case, e.g. "BOOTX64 EFI") in the directory at `dir`.
    fn find_in(&self, dir: u32, name: &[u8; 11]) -> Result<Option<Entry>, String> {
        for c in self.chain(dir)? {
            let lba = self.cluster_lba(c);
            let data = read(self.disk, lba, self.per_cluster)?;
            for (i, e) in data.chunks(32).enumerate() {
                if e[0] == 0 {
                    return Ok(None);
                }
                if e[0] == 0xE5 || e[11] == 0x0F {
                    continue;
                }
                let upper: Vec<u8> = e[0..11].iter().map(|b| b.to_ascii_uppercase()).collect();
                if upper[..] == name[..] {
                    let first = (le16(e, 20) << 16 | le16(e, 26)) as u32;
                    return Ok(Some(Entry { sector: lba + (i * 32 / 512) as u64, offset: i * 32 % 512, first, size: le32(e, 28) as u32 }));
                }
            }
        }
        Ok(None)
    }

    /// Find a file in the root folder (8.3 name like "BTKEYS  BIN").
    pub fn root_file(&self, name: &[u8; 11]) -> Result<Option<Entry>, String> {
        self.find_in(self.root, name)
    }

    /// Create an empty file in the root folder (the caller then `replace`s its contents).
    fn create_in_root(&self, name: &[u8; 11]) -> Result<Entry, String> {
        let _change = change_guard();
        if let Some(e) = self.take_root_slot(name)? {
            return Ok(e);
        }
        // Every entry is taken: make the folder a cluster longer.
        self.grow_dir(self.root)?;
        self.take_root_slot(name)?.ok_or_else(|| String::from("the stick's top folder is full"))
    }

    /// Put an empty file in the root folder's first free entry (None: all are taken).
    fn take_root_slot(&self, name: &[u8; 11]) -> Result<Option<Entry>, String> {
        let _change = change_guard();
        for c in self.chain(self.root)? {
            let lba = self.cluster_lba(c);
            for k in 0..self.per_cluster as u64 {
                let mut s = read(self.disk, lba + k, 1)?;
                for i in 0..16 {
                    let o = i * 32;
                    if s[o] == 0 || s[o] == 0xE5 {
                        let was_end = s[o] == 0;
                        s[o..o + 32].fill(0);
                        s[o..o + 11].copy_from_slice(name);
                        s[o + 11] = 0x20; // archive
                        let (date, time) = stamp();
                        for at in [16, 18, 24] {
                            s[o + at..o + at + 2].copy_from_slice(&date);
                        }
                        s[o + 22..o + 24].copy_from_slice(&time);
                        // keep the "end of folder" marker after us valid
                        if was_end && i + 1 < 16 {
                            s[o + 32] = 0;
                        }
                        write(self.disk, lba + k, &s)?;
                        return Ok(Some(Entry { sector: lba + k, offset: o, first: 0, size: 0 }));
                    }
                }
            }
        }
        Ok(None)
    }

    /// Write a whole file in the root folder, creating it if needed.
    pub fn write_root_file(&self, name: &[u8; 11], data: &[u8]) -> Result<(), String> {
        let e = match self.root_file(name)? {
            Some(e) => e,
            None => self.create_in_root(name)?,
        };
        self.replace(&e, data, |_| {})
    }

    /// Overwrite a file's space with zeros, before it is deleted for good. (An SSD may
    /// still keep the old contents in cells it has set aside.)
    pub fn wipe(&self, e: &Entry) -> Result<(), String> {
        let _change = change_guard();
        let chain = self.chain(e.first)?;
        let mut i = 0;
        while i < chain.len() {
            let mut j = i + 1;
            while j < chain.len() && chain[j] == chain[j - 1] + 1 && j - i < 16 {
                j += 1;
            }
            crate::nt::image::before_reuse(self.disk, self.cluster_lba(chain[i]), ((j - i) * self.per_cluster) as u64)?;
            write(self.disk, self.cluster_lba(chain[i]), &vec![0u8; (j - i) * self.cluster_bytes()])?;
            i = j;
        }
        Ok(())
    }

    /// Delete a file in the root folder (nothing to do if it isn't there).
    pub fn delete_root_file(&self, name: &[u8; 11]) -> Result<(), String> {
        let Some(e) = self.root_file(name)? else { return Ok(()) };
        let mut s = read(self.disk, e.sector, 1)?;
        s[e.offset] = 0xE5;
        write(self.disk, e.sector, &s)?;
        let free: Vec<(u32, u32)> = self.chain(e.first)?.iter().map(|&c| (c, 0)).collect();
        self.set_fat(&free)
    }

    /// Find EFI\BOOT\BOOTX64.EFI.
    pub fn boot_file(&self) -> Result<Entry, String> {
        let efi = self.find_in(self.root, b"EFI        ")?.ok_or("no EFI folder")?;
        let boot = self.find_in(efi.first, b"BOOT       ")?.ok_or("no EFI\\BOOT folder")?;
        self.find_in(boot.first, b"BOOTX64 EFI")?.ok_or_else(|| String::from("no EFI\\BOOT\\BOOTX64.EFI"))
    }

    pub fn read_file(&self, e: &Entry) -> Result<Vec<u8>, String> {
        self.read_file_start(e, e.size as usize)
    }

    /// The first `max` bytes of a file (all of it if smaller).
    pub fn read_file_start(&self, e: &Entry, max: usize) -> Result<Vec<u8>, String> {
        let want = (e.size as usize).min(max);
        // An error the caller can tell, instead of the red screen, when the heap has no
        // stretch this long.
        let mut out = Vec::new();
        out.try_reserve_exact(want).map_err(|_| format!("not enough memory to read {} KiB at once", want / 1024))?;
        if want == 0 {
            return Ok(out);
        }
        let chain = self.chain(e.first)?;
        let mut i = 0;
        while i < chain.len() && out.len() < want {
            // Runs of consecutive clusters in one read.
            let mut j = i + 1;
            let left = (want - out.len()).div_ceil(self.cluster_bytes());
            while j < chain.len() && chain[j] == chain[j - 1] + 1 && j - i < 32 && j - i < left {
                j += 1;
            }
            // (Not the rest of the last cluster: one byte past `want` made the Vec move to
            // a place twice as big, which stopped the system on a 22 MB file, 2026-12-30.)
            let data = read(self.disk, self.cluster_lba(chain[i]), self.per_cluster * (j - i))?;
            out.extend_from_slice(&data[..data.len().min(want - out.len())]);
            i = j;
        }
        Ok(out)
    }

    /// Free clusters. The search starts where the last one ended and goes around once:
    /// from the start of the FAT it read past everything in use for every file written.
    fn free_clusters(&self, want: usize) -> Result<Vec<u32>, String> {
        use core::sync::atomic::{AtomicU64, Ordering};
        /// (disk << 48 | start of the volume's part, FAT sector)
        static LAST: [AtomicU64; 2] = [AtomicU64::new(u64::MAX), AtomicU64::new(0)];
        let mut out = Vec::new();
        let per_sector = 128u32;
        let chunk = 64; // sectors per read
        let me = (self.disk as u64) << 48 | self.start & 0xFFFF_FFFF_FFFF;
        let from = if LAST[0].load(Ordering::SeqCst) == me { LAST[1].load(Ordering::SeqCst) % self.fat_size.max(1) } else { 0 };
        let mut sector = from;
        let mut looked = 0u64;
        while out.len() < want && looked < self.fat_size + chunk as u64 {
            if sector >= self.fat_size {
                sector = 0;
            }
            LAST[0].store(me, Ordering::SeqCst);
            LAST[1].store(sector, Ordering::SeqCst);
            // (Around again only up to where it began.)
            let end = if looked > 0 && sector < from { from } else { self.fat_size };
            if looked > 0 && sector == from {
                break;
            }
            let n = chunk.min((end - sector) as usize);
            let data = table::blocks(self.disk, self.start + self.reserved + sector, n)?;
            for (i, e) in data.chunks(4).enumerate() {
                let c = sector as u32 * per_sector + i as u32;
                if c >= 2 && c < self.clusters + 2 && le32(e, 0) as u32 & 0x0FFF_FFFF == 0 {
                    out.push(c);
                    if out.len() == want {
                        break;
                    }
                }
            }
            sector += n as u64;
            looked += n as u64;
        }
        if out.len() < want {
            return Err(String::from("the stick is full"));
        }
        Ok(out)
    }

    /// Size and free space in bytes, counted from the FAT.
    pub fn space(&self) -> Result<(u64, u64), String> {
        let mut free = 0u64;
        let mut sector = 0u64;
        while sector < self.fat_size {
            let n = 64.min((self.fat_size - sector) as usize);
            let data = table::blocks(self.disk, self.start + self.reserved + sector, n)?;
            let first = sector * 128;
            free += data.chunks_exact(4).enumerate().filter(|(i, e)| {
                let c = first + *i as u64;
                c >= 2 && c < self.clusters as u64 + 2 && le32(e, 0) as u32 & 0x0FFF_FFFF == 0
            }).count() as u64;
            sector += n as u64;
        }
        let each = self.cluster_bytes() as u64;
        Ok((self.clusters as u64 * each, free * each))
    }

    /// Set FAT entries (in every FAT copy).
    fn set_fat(&self, values: &[(u32, u32)]) -> Result<(), String> {
        let mut sectors: BTreeMap<u64, Vec<(usize, u32)>> = BTreeMap::new();
        for &(c, v) in values {
            if v == 0 {
                crate::nt::image::before_reuse(self.disk, self.cluster_lba(c), self.per_cluster as u64)?;
            }
            let (lba, off) = self.fat_lba(0, c);
            sectors.entry(lba - self.start - self.reserved).or_default().push((off, v));
        }
        // Blocks next to each other go in one write: on a cheap stick one block takes as long
        // as a hundred. (The swap file's chain alone is 2,048 of them, in each copy.)
        let mut left = sectors.into_iter().peekable();
        while let Some((from, changes)) = left.next() {
            let mut run = vec![changes];
            while run.len() < 64 && left.peek().is_some_and(|n| n.0 == from + run.len() as u64) {
                run.extend(left.next().map(|n| n.1));
            }
            for copy in 0..self.fats {
                let lba = self.start + self.reserved + copy * self.fat_size + from;
                let mut s = table::blocks(self.disk, lba, run.len())?;
                for (i, changes) in run.iter().enumerate() {
                    for &(off, v) in changes {
                        let off = i * 512 + off;
                        let old = le32(&s, off) as u32;
                        let new = (old & 0xF000_0000) | (v & 0x0FFF_FFFF);
                        s[off..off + 4].copy_from_slice(&new.to_le_bytes());
                    }
                }
                write(self.disk, lba, &s)?;
            }
        }
        Ok(())
    }

    /// Replace a file's contents (see the module comment for the order of writes).
    pub fn replace(&self, e: &Entry, data: &[u8], progress: impl Fn(&str)) -> Result<(), String> {
        let _change = change_guard();
        self.replace_parts(e, &[data], progress)
    }

    /// Like `replace`, with the contents given as pieces one after another (a big file
    /// written without first copying it into one buffer).
    pub fn replace_parts(&self, e: &Entry, parts: &[&[u8]], progress: impl Fn(&str)) -> Result<(), String> {
        let total: usize = parts.iter().map(|p| p.len()).sum();
        // Where each part starts in the file.
        let mut starts = Vec::with_capacity(parts.len());
        let mut at = 0;
        for p in parts {
            starts.push(at);
            at += p.len();
        }
        // Copy file bytes [from, from + out.len()) into `out`.
        let fill = |from: usize, out: &mut [u8]| {
            let mut k = starts.partition_point(|&s| s <= from).saturating_sub(1);
            let mut done = 0;
            while done < out.len() && k < parts.len() {
                let off = from + done - starts[k];
                let n = (parts[k].len() - off.min(parts[k].len())).min(out.len() - done);
                out[done..done + n].copy_from_slice(&parts[k][off..off + n]);
                done += n;
                k += 1;
            }
        };
        self.replace_with(e, total, fill, progress)
    }

    /// The same, `fill(from, out)` giving the file's bytes a piece at a time.
    pub fn replace_with(&self, e: &Entry, len: usize, fill: impl Fn(usize, &mut [u8]), progress: impl Fn(&str)) -> Result<(), String> {
        let _change = change_guard();
        let cb = self.cluster_bytes();
        let old = self.chain(e.first)?;
        if len == 0 {
            // An empty file has no clusters (one would make fsck complain).
            let mut s = read(self.disk, e.sector, 1)?;
            let o = e.offset;
            s[o + 20..o + 22].fill(0);
            s[o + 26..o + 32].fill(0);
            write(self.disk, e.sector, &s)?;
            let free: Vec<(u32, u32)> = old.iter().map(|&c| (c, 0)).collect();
            self.set_fat(&free)?;
            return self.free_space_unknown();
        }
        let need = len.div_ceil(cb);
        let new = self.free_clusters(need)?;
        progress(&format!("writing {} KiB to {} free clusters", len / 1024, need));
        // 1. data
        let mut i = 0;
        while i < need {
            // write runs of consecutive clusters in one go
            let mut j = i + 1;
            while j < need && new[j] == new[j - 1] + 1 && j - i < 16 {
                j += 1;
            }
            let mut buf = vec![0u8; (j - i) * cb];
            let from = (i * cb).min(len);
            let to = (j * cb).min(len);
            fill(from, &mut buf[..to - from]);
            write(self.disk, self.cluster_lba(new[i]), &buf)?;
            i = j;
        }
        // 2. chain for the new clusters
        let mut chain: Vec<(u32, u32)> = new.windows(2).map(|w| (w[0], w[1])).collect();
        chain.push((*new.last().unwrap(), EOC));
        self.set_fat(&chain)?;
        // 3. switch the directory entry over
        let mut s = read(self.disk, e.sector, 1)?;
        let o = e.offset;
        s[o + 20..o + 22].copy_from_slice(&((new[0] >> 16) as u16).to_le_bytes());
        s[o + 26..o + 28].copy_from_slice(&(new[0] as u16).to_le_bytes());
        s[o + 28..o + 32].copy_from_slice(&(len as u32).to_le_bytes());
        let (date, time) = stamp();
        s[o + 22..o + 24].copy_from_slice(&time);
        s[o + 24..o + 26].copy_from_slice(&date);
        write(self.disk, e.sector, &s)?;
        // 4. free the old clusters
        let free: Vec<(u32, u32)> = old.iter().map(|&c| (c, 0)).collect();
        self.set_fat(&free)?;
        // 5. adjust the free-space hint
        self.free_space_unknown()
    }

    /// Start writing a `len`-byte file piece by piece as it arrives (a big download,
    /// never held whole in memory). Its clusters are taken in the FAT at once, so no
    /// other writer can take them; the file's entry points at them only in
    /// `stream_finish`. Call `stream_abort` if the copy stops (a crash in between
    /// leaves the clusters taken but in no file: lost space, nothing overwritten).
    pub fn stream_start(&self, len: usize) -> Result<Stream, String> {
        if len == 0 || len > u32::MAX as usize {
            return Err(format!("can't stream a file of {len} bytes"));
        }
        let _change = change_guard();
        let need = len.div_ceil(self.cluster_bytes());
        let clusters = self.free_clusters(need)?;
        let mut chain: Vec<(u32, u32)> = clusters.windows(2).map(|w| (w[0], w[1])).collect();
        chain.push((*clusters.last().unwrap(), EOC));
        self.set_fat(&chain)?;
        self.free_space_unknown()?;
        Ok(Stream { clusters, len, got: 0, written: 0, buf: Vec::new() })
    }

    /// The next bytes of a streamed file. Written out a run of clusters at a time.
    pub fn stream_push(&self, s: &mut Stream, data: &[u8]) -> Result<(), String> {
        if s.got + data.len() > s.len {
            return Err(format!("more than the {} bytes announced", s.len));
        }
        s.got += data.len();
        s.buf.extend_from_slice(data);
        let cb = self.cluster_bytes();
        while s.buf.len() >= cb * 16 {
            self.stream_write(s, 16)?;
        }
        Ok(())
    }

    /// Write `n` clusters' worth from the front of the buffer (the last one may be short).
    fn stream_write(&self, s: &mut Stream, n: usize) -> Result<(), String> {
        let cb = self.cluster_bytes();
        let mut done = 0;
        while done < n {
            // A run of consecutive clusters goes in one write.
            let i = s.written + done;
            let mut j = i + 1;
            while j < s.written + n && s.clusters[j] == s.clusters[j - 1] + 1 {
                j += 1;
            }
            let from = done * cb;
            let to = ((j - s.written) * cb).min(s.buf.len());
            let mut piece = s.buf[from..to].to_vec();
            piece.resize((j - i) * cb, 0);
            write(self.disk, self.cluster_lba(s.clusters[i]), &piece)?;
            done = j - s.written;
        }
        let used = (n * cb).min(s.buf.len());
        s.buf.drain(..used);
        s.written += n;
        Ok(())
    }

    /// All bytes are in: write the rest and point entry `e` (an existing file, whose
    /// old clusters are then freed) at the new contents.
    pub fn stream_finish(&self, mut s: Stream, e: &Entry) -> Result<(), String> {
        if s.got != s.len {
            return Err(format!("got {} of {} bytes", s.got, s.len));
        }
        let left = s.clusters.len() - s.written;
        if left > 0 {
            self.stream_write(&mut s, left)?;
        }
        let _change = change_guard();
        let old = self.chain(e.first)?;
        let first = s.clusters[0];
        let mut d = read(self.disk, e.sector, 1)?;
        let o = e.offset;
        d[o + 20..o + 22].copy_from_slice(&((first >> 16) as u16).to_le_bytes());
        d[o + 26..o + 28].copy_from_slice(&(first as u16).to_le_bytes());
        d[o + 28..o + 32].copy_from_slice(&(s.len as u32).to_le_bytes());
        write(self.disk, e.sector, &d)?;
        let free: Vec<(u32, u32)> = old.iter().map(|&c| (c, 0)).collect();
        self.set_fat(&free)?;
        self.free_space_unknown()
    }

    /// Give back a streamed file's clusters (the copy stopped).
    pub fn stream_abort(&self, s: Stream) -> Result<(), String> {
        let _change = change_guard();
        let free: Vec<(u32, u32)> = s.clusters.iter().map(|&c| (c, 0)).collect();
        self.set_fat(&free)?;
        self.free_space_unknown()
    }

    /// A file in the root folder of at least `size` bytes whose contents don't matter
    /// (the swap file): its clusters are taken without writing them. Returns the first
    /// block of each cluster and the blocks per cluster, for direct reads and writes. A new
    /// or larger file is refused unless `leave` bytes stay free after it.
    pub fn reserve_root_file(&self, name: &[u8; 11], size: u64, leave: u64) -> Result<(Vec<u64>, usize), String> {
        let _change = change_guard();
        let cb = self.cluster_bytes() as u64;
        let need = size.div_ceil(cb) as usize;
        let there = self.root_file(name)?;
        let mut chain = there.as_ref().map_or(Ok(Vec::new()), |e| self.chain(e.first))?;
        if chain.len() < need {
            if self.space()?.1 < size + leave {
                return Err(String::from("the stick is nearly full"));
            }
            let e = match there {
                Some(e) => e,
                None => self.create_in_root(name)?,
            };
            // Start over with a fresh run of clusters (the old ones are freed).
            let new = self.free_clusters(need)?;
            let mut links: Vec<(u32, u32)> = new.windows(2).map(|w| (w[0], w[1])).collect();
            links.push((*new.last().unwrap(), EOC));
            self.set_fat(&links)?;
            let mut s = read(self.disk, e.sector, 1)?;
            let o = e.offset;
            s[o + 20..o + 22].copy_from_slice(&((new[0] >> 16) as u16).to_le_bytes());
            s[o + 26..o + 28].copy_from_slice(&(new[0] as u16).to_le_bytes());
            s[o + 28..o + 32].copy_from_slice(&((need as u64 * cb).min(u32::MAX as u64) as u32).to_le_bytes());
            write(self.disk, e.sector, &s)?;
            let free: Vec<(u32, u32)> = chain.iter().map(|&c| (c, 0)).collect();
            self.set_fat(&free)?;
            self.free_space_unknown()?;
            chain = new;
        }
        chain.truncate(need);
        Ok((chain.iter().map(|&c| self.cluster_lba(c)).collect(), self.per_cluster * self.sector / 512))
    }

    /// The disk this volume is on (for direct block access).
    /// First block of the volume on its disk.
    pub fn start_block(&self) -> u64 {
        self.start
    }

    /// Can memory pages lie in whole clusters (4 KiB and up)?
    pub fn holds_pages(&self) -> bool {
        self.cluster_bytes().is_multiple_of(4096)
    }

    pub fn disk(&self) -> usize {
        self.disk
    }

    /// Mark the FSInfo free-cluster count "unknown": Windows and fsck recount it.
    pub(crate) fn free_space_unknown(&self) -> Result<(), String> {
        if self.fsinfo != 0 && self.fsinfo != 0xFFFF {
            let lba = self.start + self.fsinfo;
            let mut s = read(self.disk, lba, 1)?;
            // (It mostly says so already: every save asks.)
            if s[0..4] == 0x4161_5252u32.to_le_bytes() && s[484..488] == 0x6141_7272u32.to_le_bytes() && s[488..492] != [0xFF; 4] {
                s[488..492].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
                write(self.disk, lba, &s)?;
            }
        }
        Ok(())
    }
}

/// One change to the FAT and folders at a time, across every `Volume` (the swap
/// file, programs' files and system updates each open their own): two threads
/// taking free clusters at once used to take the same ones. Re-entrant per thread.
pub(crate) struct ChangeGuard;

static CHANGE_OWNER: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
/// Those waiting for it (a save to a stick takes long).
static CHANGE_LINE: crate::line::Line = crate::line::Line::new();
static CHANGE_DEPTH: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

pub(crate) fn change_guard() -> ChangeGuard {
    use core::sync::atomic::Ordering;
    let me = crate::sched::current_id() + 1;
    if CHANGE_OWNER.load(Ordering::Acquire) != me {
        CHANGE_LINE.wait(|| CHANGE_OWNER.compare_exchange(0, me, Ordering::Acquire, Ordering::Relaxed).ok(), || false);
    }
    CHANGE_DEPTH.fetch_add(1, Ordering::Relaxed);
    ChangeGuard
}

impl Drop for ChangeGuard {
    fn drop(&mut self) {
        use core::sync::atomic::Ordering;
        if CHANGE_DEPTH.fetch_sub(1, Ordering::Relaxed) == 1 {
            CHANGE_OWNER.store(0, Ordering::Release);
            CHANGE_LINE.next();
        }
    }
}

/// The disk we started from (its volume) and its EFI\BOOT\BOOTX64.EFI entry.
pub fn boot_volume() -> Result<(Volume, Entry), String> {
    let v = stick_volume()?;
    let e = v.boot_file()?;
    Ok((v, e))
}

/// The volume we started from, remembered while the same USB disks are there.
/// Finding it again reads the partition table, the boot sector and three folders:
/// every file a Windows program opened or read did that first (KeePass opens ~670
/// files at start-up), several stick reads each time.
pub fn stick_volume() -> Result<Volume, String> {
    use core::sync::atomic::Ordering;
    use x86_64::instructions::interrupts::without_interrupts;
    static STICK: spin::Mutex<Option<(u64, Volume)>> = spin::Mutex::new(None);
    let now = crate::usbstorage::DISKS_CHANGED.load(Ordering::Acquire);
    if let Some((at, v)) = without_interrupts(|| STICK.lock().clone()) {
        if at == now {
            return Ok(v);
        }
    }
    let (v, _) = find_boot_volume()?;
    without_interrupts(|| *STICK.lock() = Some((now, v.clone())));
    Ok(v)
}

/// The disk we started from: our SSD partition when the firmware started us from
/// there, otherwise the first USB disk with EFI\BOOT\BOOTX64.EFI.
fn find_boot_volume() -> Result<(Volume, Entry), String> {
    if disks::booted_from_ssd() {
        return Volume::open(disks::SSD).and_then(|v| v.boot_file().map(|e| (v, e))).map_err(|e| format!("SSD: {e}"));
    }
    let mut why = Vec::new();
    for disk in 0..crate::usbstorage::count() {
        match Volume::open(disk).and_then(|v| v.boot_file().map(|e| (v, e))) {
            Ok(found) => return Ok(found),
            Err(e) => why.push(format!("disk {disk}: {e}")),
        }
    }
    if why.is_empty() {
        return Err(String::from("no USB storage found"));
    }
    Err(why.join("; "))
}

/// `stick` shell command: describe the boot stick.
pub fn info() {
    if disks::booted_from_ssd() {
        crate::println!("Started from the SSD (Zarus OS partition).");
    }
    crate::println!("{}", disks::traffic());
    let list = disks::list();
    for &disk in &list {
        let name = disks::describe(disk).map(|(n, b)| format!("\"{n}\", {} MiB", b >> 11)).unwrap_or_default();
        match Volume::open(disk) {
            Ok(v) => match v.boot_file() {
                Ok(e) => crate::println!("disk {disk} {name}: FAT32, {} KiB clusters, BOOTX64.EFI {} KiB", v.cluster_bytes() / 1024, e.size / 1024),
                Err(e) => crate::println!("disk {disk} {name}: FAT32, {e}"),
            },
            Err(e) => crate::println!("disk {disk} {name}: {e}"),
        }
    }
    if list.is_empty() {
        crate::println!("No USB storage found.");
    }
}
