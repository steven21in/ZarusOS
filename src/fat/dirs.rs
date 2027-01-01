//! Folders and long file names on the stick (FAT32 with VFAT long names), for apps:
//! look up a path like `Apps\My Tool\settings.json`, list a folder, create files and
//! folders (with long names and Windows-style short aliases like `MYTOOL~1`), rename
//! and delete them.
//!
//! Long names are stored the standard way (13 UTF-16 characters per extra directory
//! entry, checksum of the short name), so Windows, macOS and Linux read them too.

use super::{EOC, Entry, Volume, read, write};
use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

/// Folder listings read since the last disk write: ((disk, partition start, folder), write count, entries).
#[allow(clippy::type_complexity)]
/// Remembered folder listings: (disk, partition start, first cluster), the sectors
/// whose change makes it stale (its clusters, and the FAT sectors holding its last
/// cluster's link, where it grows), its entries.
static LISTINGS: spin::Mutex<Vec<((usize, u64, u32), Vec<(u64, u64)>, Vec<DirEntry>)>> = spin::Mutex::new(Vec::new());

/// A write of `count` sectors at `lba` on `disk`: forget the listings it touches.
pub(super) fn written(disk: usize, lba: u64, count: u64) {
    x86_64::instructions::interrupts::without_interrupts(|| {
        LISTINGS.lock().retain(|l| l.0 .0 != disk || !l.1.iter().any(|&(a, n)| a < lba + count && lba < a + n));
    });
}

/// One entry of a folder, as an app sees it.
#[derive(Clone)]
pub struct DirEntry {
    /// Long name if there is one, else the short name as "NAME.EXT".
    pub name: String,
    pub short: [u8; 11],
    pub is_dir: bool,
    pub size: u32,
    pub first: u32,
    /// When it was last written (FAT date and time), and its attribute byte.
    pub date: u16,
    pub time: u16,
    pub attr: u8,
    /// Where the short entry is.
    pub sector: u64,
    pub offset: usize,
    /// Where its long-name entries are.
    lfn: Vec<(u64, usize)>,
}

impl DirEntry {
    /// A file that isn't on the disk yet (nt/live.rs), to be shown among the others.
    pub fn unsaved(name: &str, size: u32) -> DirEntry {
        DirEntry { name: String::from(name), short: [b' '; 11], is_dir: false, size, first: 0, date: 0, time: 0, attr: 0x20, sector: 0, offset: 0, lfn: Vec::new() }
    }

    pub fn entry(&self) -> Entry {
        Entry { sector: self.sector, offset: self.offset, first: self.first, size: self.size }
    }
}

/// Characters a short name may hold (besides letters and digits).
fn short_ok(c: u8) -> bool {
    c.is_ascii_uppercase() || c.is_ascii_digit() || b"$%'-_@~`!(){}^#&".contains(&c) || c >= 0x80
}

fn checksum(short: &[u8; 11]) -> u8 {
    short.iter().fold(0u8, |s, &c| ((s & 1) << 7).wrapping_add(s >> 1).wrapping_add(c))
}

/// "NAME    EXT" -> "NAME.EXT"
fn short_display(s: &[u8; 11]) -> String {
    let base: String = s[0..8].iter().map(|&c| c as char).collect::<String>().trim_end().into();
    let ext: String = s[8..11].iter().map(|&c| c as char).collect::<String>().trim_end().into();
    if ext.is_empty() { base } else { format!("{base}.{ext}") }
}

/// If `name` is a valid 8.3 name in upper case, its short form (no long name needed).
fn exact_short(name: &str) -> Option<[u8; 11]> {
    let (base, ext) = match name.rsplit_once('.') {
        Some((b, e)) if !b.is_empty() => (b, e),
        _ => (name, ""),
    };
    if base.is_empty() || base.len() > 8 || ext.len() > 3 || base.contains('.') {
        return None;
    }
    if !base.bytes().chain(ext.bytes()).all(short_ok) {
        return None;
    }
    let mut out = [b' '; 11];
    out[..base.len()].copy_from_slice(base.as_bytes());
    out[8..8 + ext.len()].copy_from_slice(ext.as_bytes());
    Some(out)
}

/// Today's date and the time now, as FAT stores them (date, time).
pub fn now_fat() -> (u16, u16) {
    let (y, mo, d) = crate::time::date().map_or((2026, 1, 1), |(y, mo, d, _)| (y, mo, d));
    let date = y.saturating_sub(1980) << 9 | (mo as u16) << 5 | d as u16;
    let (h, mi) = crate::time::clock().unwrap_or((0, 0));
    ((date), (h as u16) << 11 | (mi as u16) << 5)
}

/// Characters Windows refuses in file names.
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 255
        && name != "."
        && name != ".."
        && !name.chars().any(|c| (c as u32) < 32 || "\"*/:<>?\\|".contains(c))
        && !name.ends_with(' ')
        && !name.ends_with('.')
}

impl Volume {
    /// Folder cluster `c`, where 0 means the top folder (as in ".." entries).
    pub fn folder(&self, c: u32) -> u32 {
        if c == 0 { self.root } else { c }
    }

    /// Every 32-byte slot of a folder: (sector, offset, bytes).
    fn slots(&self, dir: u32, all: bool) -> Result<Vec<(u64, usize, [u8; 32])>, String> {
        let mut out = Vec::new();
        for c in self.chain(dir)? {
            // FAT folders hold at most 65,536 entries: a longer chain is a damaged
            // folder (once, one shared clusters with the swap file), not a list to read.
            if out.len() >= 65_536 {
                return Err(String::from("damaged folder (too long)"));
            }
            let lba = self.cluster_lba(c);
            let data = read(self.disk, lba, self.per_cluster)?;
            let mut end = false;
            for (i, e) in data.chunks(32).enumerate() {
                out.push((lba + (i * 32 / 512) as u64, i * 32 % 512, e.try_into().unwrap()));
                end |= e[0] == 0;
            }
            // Past the end marker nothing is in use (`all` = every slot, for
            // finding room for new entries).
            if end && !all {
                break;
            }
        }
        Ok(out)
    }

    /// The entries of the folder whose first cluster is `dir` (without "." and "..").
    /// Remembered until a write touches that folder: every path lookup lists each
    /// folder on the way, and reading them from the stick each time made opening a
    /// file take ~130 ms (Wine opens ~60 font files at start-up). Forgetting all of
    /// them at any write made lookups slow again while a program wrote files.
    pub fn list_dir(&self, dir: u32) -> Result<Vec<DirEntry>, String> {
        self.with_listing(dir, |v| v.to_vec())
    }

    /// Run `f` on a folder's entries (remembered or read now) without copying them:
    /// the kernel heap is slow with many small allocations.
    fn with_listing<R>(&self, dir: u32, f: impl FnOnce(&[DirEntry]) -> R) -> Result<R, String> {
        use core::sync::atomic::Ordering;
        use x86_64::instructions::interrupts::without_interrupts;
        let key = (self.disk, self.start, dir);
        let mut f = Some(f);
        let hit = without_interrupts(|| {
            let c = LISTINGS.lock();
            c.iter().find(|l| l.0 == key).map(|l| (f.take().unwrap())(&l.2))
        });
        if let Some(r) = hit {
            return Ok(r);
        }
        let at = super::WRITES.load(Ordering::Acquire);
        let chain = self.chain(dir)?;
        let mut v = self.list_dir_from_disk(dir)?;
        if dir == self.root {
            // Folders of a disk from before the system's new name.
            for k in 0..v.len() {
                if let Some(new) = crate::oldnames::new_name(&v[k].name, |n| v.iter().any(|e| e.name.eq_ignore_ascii_case(n))) {
                    v[k].name = String::from(new);
                    v[k].short = exact_short(new).unwrap_or(v[k].short);
                }
            }
        }
        let r = (f.take().unwrap())(&v);
        // Only if no write ran meanwhile (it may have changed what was read).
        if at % 2 == 0 && super::WRITES.load(Ordering::Acquire) == at {
            let mut guard: Vec<(u64, u64)> = chain.iter().map(|&c| (self.cluster_lba(c), self.per_cluster as u64)).collect();
            if let Some(&last) = chain.last() {
                for copy in 0..self.fats {
                    guard.push((self.fat_lba(copy, last).0, 1));
                }
            }
            without_interrupts(|| {
                let mut c = LISTINGS.lock();
                c.retain(|l| l.0 != key);
                if c.len() >= 64 {
                    c.remove(0);
                }
                c.push((key, guard, v));
            });
        }
        Ok(r)
    }

    fn list_dir_from_disk(&self, dir: u32) -> Result<Vec<DirEntry>, String> {
        let mut out = Vec::new();
        let mut lfn: Vec<(u8, [u16; 13], u64, usize)> = Vec::new();
        for (sector, offset, e) in self.slots(dir, false)? {
            if e[0] == 0 {
                break;
            }
            if e[0] == 0xE5 {
                lfn.clear();
                continue;
            }
            if e[11] == 0x0F {
                let mut chars = [0u16; 13];
                for (k, at) in [1, 3, 5, 7, 9, 14, 16, 18, 20, 22, 24, 28, 30].iter().enumerate() {
                    chars[k] = u16::from_le_bytes([e[*at], e[at + 1]]);
                }
                if e[0] & 0x40 != 0 {
                    lfn.clear();
                }
                lfn.push((e[13], chars, sector, offset));
                continue;
            }
            if e[11] & 0x08 != 0 {
                lfn.clear();
                continue; // volume label
            }
            let short: [u8; 11] = e[0..11].try_into().unwrap();
            if short == *b".          " || short == *b"..         " {
                lfn.clear();
                continue;
            }
            // Long name: pieces in reverse order, all with this entry's checksum.
            let sum = checksum(&short);
            let mut name = None;
            if !lfn.is_empty() && lfn.iter().all(|l| l.0 == sum) {
                let units: Vec<u16> = lfn.iter().rev().flat_map(|l| l.1).take_while(|&u| u != 0).collect();
                name = Some(char::decode_utf16(units).map(|c| c.unwrap_or('?')).collect::<String>());
            }
            let first = (u16::from_le_bytes([e[20], e[21]]) as u32) << 16 | u16::from_le_bytes([e[26], e[27]]) as u32;
            let mut short_fixed = short;
            if short_fixed[0] == 0x05 {
                short_fixed[0] = 0xE5;
            }
            out.push(DirEntry {
                name: name.unwrap_or_else(|| short_display(&short_fixed)),
                short,
                is_dir: e[11] & 0x10 != 0,
                size: u32::from_le_bytes(e[28..32].try_into().unwrap()),
                first,
                date: u16::from_le_bytes([e[24], e[25]]),
                time: u16::from_le_bytes([e[22], e[23]]),
                attr: e[11],
                sector,
                offset,
                lfn: lfn.iter().map(|l| (l.2, l.3)).collect(),
            });
            lfn.clear();
        }
        Ok(out)
    }

    /// Find `name` (long or short, any case) in a folder.
    pub fn find_name(&self, dir: u32, name: &str) -> Result<Option<DirEntry>, String> {
        self.with_listing(dir, |v| {
            v.iter().find(|e| e.name.eq_ignore_ascii_case(name) || short_display(&e.short).eq_ignore_ascii_case(name)).cloned()
        })
    }

    /// Look up a path relative to the top folder ("" or "\" = the top folder itself:
    /// None with Ok). Returns (folder cluster it's in, its entry).
    pub fn lookup(&self, path: &str) -> Result<(u32, Option<DirEntry>), String> {
        let parts: Vec<&str> = path.split(['\\', '/']).filter(|p| !p.is_empty() && *p != ".").collect();
        let mut dir = self.root;
        for (i, part) in parts.iter().enumerate() {
            let Some(e) = self.find_name(dir, part)? else {
                return if i + 1 == parts.len() { Ok((dir, None)) } else { Err(String::from("path not found")) };
            };
            if i + 1 == parts.len() {
                return Ok((dir, Some(e)));
            }
            if !e.is_dir {
                return Err(String::from("path not found"));
            }
            dir = if e.first == 0 { self.root } else { e.first };
        }
        Ok((self.root, None))
    }

    /// Folder cluster of a path that names a folder ("" = top folder).
    pub fn dir_cluster(&self, path: &str) -> Result<u32, String> {
        if path.split(['\\', '/']).all(|p| p.is_empty() || p == ".") {
            return Ok(self.root);
        }
        match self.lookup(path)? {
            (_, Some(e)) if e.is_dir => Ok(if e.first == 0 { self.root } else { e.first }),
            _ => Err(String::from("path not found")),
        }
    }

    /// A short alias for `name` that isn't used in `dir` yet (like Windows: MYTOOL~1.TXT).
    fn make_short(&self, dir: u32, name: &str) -> Result<[u8; 11], String> {
        let existing: Vec<[u8; 11]> = self.list_dir(dir)?.iter().map(|e| e.short).collect();
        let upper = name.to_uppercase();
        let (base, ext) = match upper.rsplit_once('.') {
            Some((b, e)) if !b.is_empty() => (String::from(b), String::from(e)),
            _ => (upper.clone(), String::new()),
        };
        let clean = |s: &str, n: usize| -> Vec<u8> {
            s.bytes().filter(|&c| c != b' ' && c != b'.').map(|c| if short_ok(c) && c < 0x80 { c } else { b'_' }).take(n).collect()
        };
        let base = clean(&base, 8);
        let ext = clean(&ext, 3);
        let base = if base.is_empty() { b"FILE".to_vec() } else { base };
        for n in 1..1_000_000u32 {
            let tail = format!("~{n}");
            let keep = (8 - tail.len()).min(base.len());
            let mut out = [b' '; 11];
            out[..keep].copy_from_slice(&base[..keep]);
            out[keep..keep + tail.len()].copy_from_slice(tail.as_bytes());
            out[8..8 + ext.len()].copy_from_slice(&ext);
            if !existing.contains(&out) {
                return Ok(out);
            }
        }
        Err(String::from("too many similar names"))
    }

    /// Add a cluster to a folder (zeroed) and return it.
    pub(super) fn grow_dir(&self, dir: u32) -> Result<u32, String> {
        let _change = super::change_guard();
        let chain = self.chain(dir)?;
        let new = self.free_clusters(1)?[0];
        write(self.disk, self.cluster_lba(new), &vec![0u8; self.cluster_bytes()])?;
        self.set_fat(&[(new, EOC)])?;
        self.set_fat(&[(*chain.last().ok_or("empty folder chain")?, new)])?;
        Ok(new)
    }

    /// Write `entries` (32 bytes each) into `count` consecutive free slots of `dir`.
    /// Returns where the last one (the short entry) went, and the earlier ones.
    fn place(&self, dir: u32, entries: &[[u8; 32]]) -> Result<((u64, usize), Vec<(u64, usize)>), String> {
        let need = entries.len();
        for attempt in 0..2 {
            let slots = self.slots(dir, true)?;
            let mut run = 0;
            for (i, s) in slots.iter().enumerate() {
                if s.2[0] == 0 || s.2[0] == 0xE5 {
                    run += 1;
                    if run == need {
                        let start = i + 1 - need;
                        let places: Vec<(u64, usize)> = slots[start..=i].iter().map(|s| (s.0, s.1)).collect();
                        // Read-modify-write each sector touched.
                        let mut k = 0;
                        while k < need {
                            let sector = places[k].0;
                            let mut buf = read(self.disk, sector, 1)?;
                            while k < need && places[k].0 == sector {
                                let o = places[k].1;
                                buf[o..o + 32].copy_from_slice(&entries[k]);
                                k += 1;
                            }
                            write(self.disk, sector, &buf)?;
                        }
                        let last = places[need - 1];
                        return Ok((last, places[..need - 1].to_vec()));
                    }
                } else {
                    run = 0;
                }
            }
            if attempt == 0 {
                self.grow_dir(dir)?;
            }
        }
        Err(String::from("folder is full"))
    }

    fn timestamp(e: &mut [u8; 32]) {
        let (date, time) = now_fat();
        Self::stamp(e, date, time);
    }

    fn stamp(e: &mut [u8; 32], date: u16, time: u16) {
        let (date, time) = (date.to_le_bytes(), time.to_le_bytes());
        for at in [16, 18, 24] {
            e[at..at + 2].copy_from_slice(&date);
        }
        e[14..16].copy_from_slice(&time);
        e[22..24].copy_from_slice(&time);
    }

    /// Directory entries for `name`: long-name entries (if needed) then the short one.
    fn entries_for(&self, dir: u32, name: &str, attr: u8, first: u32, size: u32) -> Result<(Vec<[u8; 32]>, [u8; 11]), String> {
        if !valid_name(name) {
            return Err(String::from("invalid name"));
        }
        let (short, need_lfn) = match exact_short(name) {
            Some(s) => (s, false),
            None => (self.make_short(dir, name)?, true),
        };
        let mut out = Vec::new();
        if need_lfn {
            let units: Vec<u16> = name.encode_utf16().collect();
            let pieces = units.len().div_ceil(13);
            let sum = checksum(&short);
            for p in (0..pieces).rev() {
                let mut e = [0u8; 32];
                e[0] = (p + 1) as u8 | if p + 1 == pieces { 0x40 } else { 0 };
                e[11] = 0x0F;
                e[13] = sum;
                for (k, at) in [1, 3, 5, 7, 9, 14, 16, 18, 20, 22, 24, 28, 30].iter().enumerate() {
                    let i = p * 13 + k;
                    let u: u16 = if i < units.len() {
                        units[i]
                    } else if i == units.len() {
                        0
                    } else {
                        0xFFFF
                    };
                    e[*at..at + 2].copy_from_slice(&u.to_le_bytes());
                }
                out.push(e);
            }
        }
        let mut e = [0u8; 32];
        e[0..11].copy_from_slice(&short);
        e[11] = attr;
        Self::timestamp(&mut e);
        e[20..22].copy_from_slice(&((first >> 16) as u16).to_le_bytes());
        e[26..28].copy_from_slice(&(first as u16).to_le_bytes());
        e[28..32].copy_from_slice(&size.to_le_bytes());
        out.push(e);
        Ok((out, short))
    }

    /// Where the volume's label is in the top folder, and what it says.
    fn label_entry(&self) -> Result<Option<(u64, usize, [u8; 32])>, String> {
        Ok(self.slots(self.root, false)?.into_iter().find(|s| s.2[0] != 0 && s.2[0] != 0xE5 && s.2[11] & 0x0F == 0x08))
    }

    /// The volume's label (None: none in the top folder).
    pub fn label(&self) -> Result<Option<String>, String> {
        Ok(self.label_entry()?.map(|s| String::from_utf8_lossy(&s.2[..11]).trim_end().into()))
    }

    /// Give the volume another label: in the top folder, where Windows and we look first, then
    /// in the boot sector and its copy.
    pub fn set_label(&self, label: &str) -> Result<(), String> {
        let _change = super::change_guard();
        let mut l = [b' '; 11];
        l[..label.len()].copy_from_slice(label.as_bytes());
        if let Some((sector, offset, _)) = self.label_entry()? {
            let mut s = read(self.disk, sector, 1)?;
            s[offset..offset + 11].copy_from_slice(&l);
            write(self.disk, sector, &s)?;
        }
        let boot = read(self.disk, self.start, 1)?;
        let copy = u16::from_le_bytes([boot[50], boot[51]]) as u64;
        for at in [0, copy] {
            let mut s = read(self.disk, self.start + at, 1)?;
            if at < self.reserved && s[82..87] == *b"FAT32" {
                s[71..82].copy_from_slice(&l);
                write(self.disk, self.start + at, &s)?;
            }
        }
        Ok(())
    }

    /// Create an empty file `name` in folder `dir`.
    pub fn create_file_in(&self, dir: u32, name: &str) -> Result<DirEntry, String> {
        let _change = super::change_guard();
        if self.find_name(dir, name)?.is_some() {
            return Err(String::from("already exists"));
        }
        let (entries, short) = self.entries_for(dir, name, 0x20, 0, 0)?;
        let ((sector, offset), lfn) = self.place(dir, &entries)?;
        Ok(DirEntry { name: String::from(name), short, is_dir: false, size: 0, first: 0, date: now_fat().0, time: now_fat().1, attr: 0x20, sector, offset, lfn })
    }

    /// Create folder `name` in folder `dir`.
    pub fn create_dir_in(&self, dir: u32, name: &str) -> Result<DirEntry, String> {
        let _change = super::change_guard();
        if self.find_name(dir, name)?.is_some() {
            return Err(String::from("already exists"));
        }
        // 1. its first cluster with "." and ".."; 2. the entry in the parent.
        let c = self.free_clusters(1)?[0];
        let mut data = vec![0u8; self.cluster_bytes()];
        let parent = if dir == self.root { 0 } else { dir };
        for (i, (n, first)) in [(*b".          ", c), (*b"..         ", parent)].iter().enumerate() {
            let mut e = [0u8; 32];
            e[0..11].copy_from_slice(n);
            e[11] = 0x10;
            Self::timestamp(&mut e);
            e[20..22].copy_from_slice(&((first >> 16) as u16).to_le_bytes());
            e[26..28].copy_from_slice(&(*first as u16).to_le_bytes());
            data[i * 32..i * 32 + 32].copy_from_slice(&e);
        }
        write(self.disk, self.cluster_lba(c), &data)?;
        self.set_fat(&[(c, EOC)])?;
        let (entries, short) = self.entries_for(dir, name, 0x10, c, 0)?;
        let ((sector, offset), lfn) = self.place(dir, &entries)?;
        Ok(DirEntry { name: String::from(name), short, is_dir: true, size: 0, first: c, date: now_fat().0, time: now_fat().1, attr: 0x10, sector, offset, lfn })
    }

    /// Mark an entry (and its long-name entries) deleted. Clusters are left alone.
    fn unlink(&self, e: &DirEntry) -> Result<(), String> {
        let mut places = e.lfn.clone();
        places.push((e.sector, e.offset));
        let mut k = 0;
        while k < places.len() {
            let sector = places[k].0;
            let mut buf = read(self.disk, sector, 1)?;
            while k < places.len() && places[k].0 == sector {
                buf[places[k].1] = 0xE5;
                k += 1;
            }
            write(self.disk, sector, &buf)?;
        }
        Ok(())
    }

    /// Remove an entry whose data another entry has too (a move that was cut off).
    pub fn forget_name(&self, e: &DirEntry) -> Result<(), String> {
        let _change = super::change_guard();
        self.unlink(e)
    }

    /// Set an entry's attribute byte (0x02 hidden, 0x04 system, 0x10 folder, 0x20 file).
    pub fn set_attr(&self, e: &DirEntry, attr: u8) -> Result<(), String> {
        let _change = super::change_guard();
        let mut s = read(self.disk, e.sector, 1)?;
        s[e.offset + 11] = attr;
        write(self.disk, e.sector, &s)
    }

    /// Set when an entry was last written (FAT date and time).
    pub fn set_date(&self, e: &DirEntry, date: u16, time: u16) -> Result<(), String> {
        let _change = super::change_guard();
        let mut s = read(self.disk, e.sector, 1)?;
        let at = &mut s[e.offset..e.offset + 32];
        at[22..24].copy_from_slice(&time.to_le_bytes());
        at[24..26].copy_from_slice(&date.to_le_bytes());
        write(self.disk, e.sector, &s)
    }

    /// Delete a file or a folder with everything in it, and free its space.
    pub fn delete_tree(&self, e: &DirEntry) -> Result<usize, String> {
        let _change = super::change_guard();
        self.delete_tree_at(e, 0)
    }

    fn delete_tree_at(&self, e: &DirEntry, depth: usize) -> Result<usize, String> {
        if depth > 64 {
            return Err(String::from("folders nested too deep"));
        }
        let mut n = 0;
        if e.is_dir && e.first >= 2 {
            for inner in self.list_dir(e.first)? {
                n += self.delete_tree_at(&inner, depth + 1)?;
            }
            // The folder's own clusters hold only deleted entries now.
            self.unlink(e)?;
            let free: Vec<(u32, u32)> = self.chain(e.first)?.iter().map(|&c| (c, 0)).collect();
            self.set_fat(&free)?;
            self.free_space_unknown()?;
            return Ok(n);
        }
        self.delete_entry(e)?;
        self.free_space_unknown()?;
        Ok(n + 1)
    }

    /// Delete a file, or an empty folder.
    pub fn delete_entry(&self, e: &DirEntry) -> Result<(), String> {
        let _change = super::change_guard();
        if e.is_dir && !self.list_dir(e.first)?.is_empty() {
            return Err(String::from("folder isn't empty"));
        }
        self.unlink(e)?;
        if e.first >= 2 {
            let free: Vec<(u32, u32)> = self.chain(e.first)?.iter().map(|&c| (c, 0)).collect();
            self.set_fat(&free)?;
        }
        Ok(())
    }

    /// Move/rename an entry to folder `to_dir` with name `to_name` (same stick).
    pub fn rename_entry(&self, e: &DirEntry, to_dir: u32, to_name: &str) -> Result<(), String> {
        let _change = super::change_guard();
        if self.find_name(to_dir, to_name)?.is_some() {
            return Err(String::from("already exists"));
        }
        let attr = if e.is_dir { 0x10 } else { 0x20 };
        self.rename_with(e, to_dir, to_name, attr)
    }

    /// The top folder's entries by the names they have on the disk (`list_dir` shows some
    /// under another: oldnames.rs).
    pub fn top_folder(&self) -> Result<Vec<DirEntry>, String> {
        self.list_dir_from_disk(self.root)
    }

    /// Rename folder `e` of the top folder, which stays hidden if it is.
    pub fn rename_in_top(&self, e: &DirEntry, to_name: &str) -> Result<(), String> {
        let _change = super::change_guard();
        self.rename_with(e, self.root, to_name, e.attr)
    }

    fn rename_with(&self, e: &DirEntry, to_dir: u32, to_name: &str, attr: u8) -> Result<(), String> {
        // New entries first (pointing at the same data), then drop the old ones.
        let (mut entries, _) = self.entries_for(to_dir, to_name, attr, e.first, e.size)?;
        // It stays as old as it is (moving a photo doesn't make it today's).
        if let Some(short) = entries.last_mut() {
            Self::stamp(short, e.date, e.time);
        }
        self.place(to_dir, &entries)?;
        self.unlink(e)?;
        if e.is_dir && e.first >= 2 {
            // Fix its ".." entry.
            let lba = self.cluster_lba(e.first);
            let mut s = read(self.disk, lba, 1)?;
            let parent = if to_dir == self.root { 0 } else { to_dir };
            s[32 + 20..32 + 22].copy_from_slice(&((parent >> 16) as u16).to_le_bytes());
            s[32 + 26..32 + 28].copy_from_slice(&(parent as u16).to_le_bytes());
            write(self.disk, lba, &s)?;
        }
        Ok(())
    }

    /// Write a whole file at `path` (its folder must exist), creating it if needed.
    pub fn write_path(&self, path: &str, data: &[u8]) -> Result<(), String> {
        self.write_path_with(path, data.len(), |from, out| out.copy_from_slice(&data[from..from + out.len()]))
    }

    /// As write_path; `fill(from, out)` gives the contents a piece at a time.
    pub fn write_path_with(&self, path: &str, len: usize, fill: impl Fn(usize, &mut [u8])) -> Result<(), String> {
        let _change = super::change_guard();
        let (dir, found) = self.lookup(path)?;
        let e = match found {
            Some(e) if e.is_dir => return Err(String::from("that's a folder")),
            Some(e) => e,
            None => {
                let name = path.rsplit(['\\', '/']).find(|p| !p.is_empty()).ok_or("no name")?;
                self.create_file_in(dir, name)?
            }
        };
        self.replace_with(&e.entry(), len, fill, |_| {})
    }

    /// Read a whole file at `path`.
    pub fn read_path(&self, path: &str) -> Result<Option<Vec<u8>>, String> {
        match self.lookup(path)? {
            (_, Some(e)) if !e.is_dir => self.read_file(&e.entry()).map(Some),
            (_, Some(_)) => Err(String::from("that's a folder")),
            (_, None) => Ok(None),
        }
    }
}
