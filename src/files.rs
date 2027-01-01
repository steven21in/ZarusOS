//! Files: browse folders on the USB stick and on the SSD's readable partitions.
//!
//! READ-ONLY. This module only reads blocks (usbstorage read, nvme read); it has no
//! way to write. FAT32 with long file names. BitLocker and NTFS partitions are listed
//! but can't be opened yet.

#[allow(dead_code)] // (installable: only Files uses it)
#[path = "fileitem.rs"]
mod fileitem;
pub(crate) use crate::pictures::{jpeg, size_text};
pub use fileitem::{Item, SortBy};
use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use spin::Mutex;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Source {
    Usb(usize),
    Ssd,
}

/// A place Files can show at the top level.
#[derive(Clone)]
pub struct Location {
    pub name: String,
    pub detail: String,
    pub source: Source,
    /// First block of the FAT32 volume, None if it can't be opened (and why).
    pub start: Result<u64, &'static str>,
    /// Size in bytes, and free bytes where known (FAT32 keeps a count).
    pub total: u64,
    pub free: Option<u64>,
}

/// Our partition on the SSD, in saved addresses and shortcuts too.
pub const SSD_NAME: &str = "Zarus OS";

struct Fat {
    source: Source,
    start: u64,
    per_cluster: usize,
    reserved: u64,
    fat_size: u64,
    root: u32,
    data_start: u64,
    clusters: u32,
}

/// Where Files is: a location (index into `locations()`), and folders opened inside it.
/// A place Files has been: (location, folders) for Back and Forward.
type Spot = (Option<usize>, Vec<(String, u32)>);

struct State {
    back: Vec<Spot>,
    fwd: Vec<Spot>,
    locs: Vec<Location>,
    at: Option<usize>,
    /// (name, first cluster) of each folder opened, from the top folder down.
    path: Vec<(String, u32)>,
    items: Vec<Item>,
    error: Option<String>,
}

static STATE: Mutex<State> = Mutex::new(State { back: Vec::new(), fwd: Vec::new(), locs: Vec::new(), at: None, path: Vec::new(), items: Vec::new(), error: None });

fn read(source: Source, lba: u64, count: usize) -> Result<Vec<u8>, String> {
    match source {
        Source::Usb(disk) => crate::disks::read(disk, lba, count),
        Source::Ssd => crate::nvme::read(lba, count),
    }
}

fn le16(b: &[u8], o: usize) -> u64 {
    u16::from_le_bytes([b[o], b[o + 1]]) as u64
}
fn le32(b: &[u8], o: usize) -> u64 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]) as u64
}

fn is_bitlocker(bs: &[u8]) -> bool {
    bs.len() >= 11 && &bs[3..11] == b"-FVE-FS-"
}

/// A plain FAT32 boot sector (BitLocker volumes carry a FAT32-looking one too).
fn is_fat32(bs: &[u8]) -> bool {
    bs.len() >= 512 && !is_bitlocker(bs) && &bs[82..87] == b"FAT32" && le16(bs, 11) == 512 && bs[13] != 0
}

/// The volumes on a disk with 512-byte blocks: (first block, name, what it is).
/// (first block, name, FAT32 start or why not, size in bytes, free bytes).
type Volume = (u64, String, Result<u64, &'static str>, u64, Option<u64>);

/// Size and free space of a FAT32 volume whose boot sector is `bs`.
fn fat_space(source: Source, start: u64, bs: &[u8]) -> (u64, Option<u64>) {
    let total = if le16(bs, 19) != 0 { le16(bs, 19) } else { le32(bs, 32) };
    let cluster = bs[13] as u64 * 512;
    let free = read(source, start + le16(bs, 48), 1).ok().and_then(|f| {
        let n = le32(&f, 488);
        (&f[0..4] == b"RRaA" && n != 0xFFFF_FFFF).then_some(n * cluster)
    });
    (total * 512, free)
}

fn volumes(source: Source) -> Result<Vec<Volume>, String> {
    let b0 = read(source, 0, 1)?;
    let mut out = Vec::new();
    if is_fat32(&b0) {
        let (total, free) = fat_space(source, 0, &b0);
        out.push((0, String::new(), Ok(0), total, free));
        return Ok(out);
    }
    let h = read(source, 1, 1)?;
    let gpt = &h[0..8] == b"EFI PART";
    if !gpt && (b0[510] != 0x55 || b0[511] != 0xAA) {
        return Ok(out);
    }
    let mut parts: Vec<(u64, String, u64)> = Vec::new();
    if gpt {
        {
            let (elba, n, size) = (le32(&h, 72) | le32(&h, 76) << 32, le32(&h, 80).min(128) as usize, le32(&h, 84) as usize);
            if (128..=512).contains(&size) {
                let ents = read(source, elba, (n * size).div_ceil(512))?;
                for k in 0..n {
                    let e = &ents[k * size..(k + 1) * size];
                    if e[0..16].iter().all(|b| *b == 0) {
                        continue;
                    }
                    let name: String = char::decode_utf16(e[56..128].chunks(2).map(|c| u16::from_le_bytes([c[0], c[1]])))
                        .map(|c| c.unwrap_or('?'))
                        .take_while(|c| *c != '\0')
                        .collect();
                    let (first, last) = (le32(e, 32) | le32(e, 36) << 32, le32(e, 40) | le32(e, 44) << 32);
                    parts.push((first, name, (last + 1).saturating_sub(first) * 512));
                }
            }
        }
    } else {
        for i in 0..4 {
            let e = &b0[446 + i * 16..462 + i * 16];
            if e[4] != 0 && le32(e, 8) != 0 {
                parts.push((le32(e, 8), String::new(), le32(e, 12) * 512));
            }
        }
    }
    for (first, name, size) in parts {
        let bs = read(source, first, 1)?;
        let (mut total, mut free) = (size, None);
        if is_fat32(&bs) {
            (total, free) = fat_space(source, first, &bs);
        }
        let what = if is_fat32(&bs) {
            Ok(first)
        } else if is_bitlocker(&bs) {
            Err("Locked (BitLocker)")
        } else if &bs[3..11] == b"NTFS    " {
            Err("NTFS (not yet readable)")
        } else if bs.iter().all(|b| *b == 0) {
            Err("Empty")
        } else {
            Err("Unknown format")
        };
        out.push((first, name, what, total, free));
    }
    Ok(out)
}

/// Every place Files can show: USB disks, then the SSD's partitions.
fn find_locations() -> Vec<Location> {
    let mut locs = Vec::new();
    for disk in 0..crate::usbstorage::count() {
        let label = crate::disks::describe(disk).map(|d| d.0).unwrap_or_default();
        let bs = crate::disks::block_size(disk).unwrap_or(0);
        if bs != 512 {
            continue;
        }
        let label = if label.trim().is_empty() { String::from("USB disk") } else { String::from(label.trim()) };
        match volumes(Source::Usb(disk)) {
            Ok(v) => {
                for (k, (_, name, start, total, free)) in v.into_iter().enumerate() {
                    let detail = if name.is_empty() { format!("USB, part {}", k + 1) } else { name };
                    locs.push(Location { name: label.clone(), detail, source: Source::Usb(disk), start, total, free });
                }
            }
            Err(_) => locs.push(Location { name: label, detail: String::from("USB"), source: Source::Usb(disk), start: Err("Can't read"), total: 0, free: None }),
        }
    }
    // Our own partition on the SSD: writable, like a USB drive.
    let ours = crate::nvme::fence().ok();
    if ours.is_some() {
        if let Ok(v) = volumes(Source::Usb(crate::disks::SSD)) {
            for (_, _, start, total, free) in v {
                locs.push(Location { name: String::from(SSD_NAME), detail: String::from("SSD"), source: Source::Usb(crate::disks::SSD), start, total, free });
            }
        }
    }
    if crate::nvme::init().is_ok() && crate::nvme::block_size() == 512 {
        match volumes(Source::Ssd) {
            Err(e) => crate::println!("files: SSD: {e}"),
            Ok(v) => {
                for (_, name, start, total, free) in v {
                if ours.is_some_and(|f| start == Ok(f.first)) {
                    continue;
                }
                let name = if name.is_empty() { String::from("Partition") } else { name };
                locs.push(Location { name, detail: String::from("SSD"), source: Source::Ssd, start, total, free });
                }
            }
        }
    }
    locs
}

impl Fat {
    fn open(source: Source, start: u64) -> Result<Fat, String> {
        let bs = read(source, start, 1)?;
        if !is_fat32(&bs) {
            return Err(String::from("not FAT32"));
        }
        let reserved = le16(&bs, 14);
        let fats = bs[16] as u64;
        let fat_size = le32(&bs, 36);
        let total = if le16(&bs, 19) != 0 { le16(&bs, 19) } else { le32(&bs, 32) };
        let data_start = reserved + fats * fat_size;
        let per_cluster = bs[13] as usize;
        Ok(Fat {
            source,
            start,
            per_cluster,
            reserved,
            fat_size,
            root: le32(&bs, 44) as u32,
            data_start,
            clusters: ((total.saturating_sub(data_start)) / per_cluster as u64) as u32,
        })
    }

    fn cluster_lba(&self, c: u32) -> u64 {
        self.start + self.data_start + (c as u64 - 2) * self.per_cluster as u64
    }

    fn chain(&self, first: u32) -> Result<Vec<u32>, String> {
        let _ = self.fat_size;
        let mut out = Vec::new();
        let mut c = first;
        let mut cached: Option<(u64, Vec<u8>)> = None;
        while (2..0x0FFF_FFF8).contains(&c) {
            out.push(c);
            if out.len() > self.clusters as usize + 1 {
                return Err(String::from("broken folder"));
            }
            let byte = c as u64 * 4;
            let lba = self.start + self.reserved + byte / 512;
            if cached.as_ref().is_none_or(|(l, _)| *l != lba) {
                cached = Some((lba, read(self.source, lba, 1)?));
            }
            let s = &cached.as_ref().unwrap().1;
            c = le32(s, (byte % 512) as usize) as u32 & 0x0FFF_FFFF;
        }
        Ok(out)
    }

    /// The first `max` bytes of a file.
    fn read_file(&self, first: u32, size: u64, max: usize) -> Result<Vec<u8>, String> {
        let want = (size as usize).min(max);
        // (As fat.rs's read_file_start: never past `want`, and an error when it doesn't fit.)
        let mut out = Vec::new();
        out.try_reserve_exact(want).map_err(|_| format!("not enough memory to read {} KiB at once", want / 1024))?;
        for c in self.chain(first)? {
            if out.len() >= want {
                break;
            }
            let data = read(self.source, self.cluster_lba(c), self.per_cluster)?;
            out.extend_from_slice(&data[..data.len().min(want - out.len())]);
        }
        Ok(out)
    }

    /// The entries of the folder starting at cluster `dir` (0 = the top folder).
    fn list(&self, dir: u32) -> Result<Vec<Item>, String> {
        let dir = if dir == 0 { self.root } else { dir };
        let mut out = Vec::new();
        let mut lfn: Vec<u16> = Vec::new();
        'all: for c in self.chain(dir)? {
            let data = read(self.source, self.cluster_lba(c), self.per_cluster)?;
            for e in data.chunks(32) {
                if e[0] == 0 {
                    break 'all;
                }
                if e[0] == 0xE5 {
                    lfn.clear();
                    continue;
                }
                if e[11] == 0x0F {
                    // Long name piece: pieces come last-first; each holds 13 UTF-16 chars.
                    let mut piece: Vec<u16> = Vec::with_capacity(13);
                    for o in (1..11).step_by(2).chain((14..26).step_by(2)).chain((28..32).step_by(2)) {
                        piece.push(le16(e, o) as u16);
                    }
                    if e[0] & 0x40 != 0 {
                        lfn.clear();
                    }
                    piece.extend_from_slice(&lfn);
                    lfn = piece;
                    continue;
                }
                let attr = e[11];
                if attr & 0x08 != 0 {
                    // Volume label.
                    lfn.clear();
                    continue;
                }
                let name = if !lfn.is_empty() {
                    char::decode_utf16(lfn.iter().copied().take_while(|u| *u != 0 && *u != 0xFFFF))
                        .map(|c| c.unwrap_or('?'))
                        .collect()
                } else {
                    let base = String::from_utf8_lossy(&e[0..8]).trim_end().to_lowercase();
                    let ext = String::from_utf8_lossy(&e[8..11]).trim_end().to_lowercase();
                    if ext.is_empty() { base } else { format!("{base}.{ext}") }
                };
                lfn.clear();
                if name == "." || name == ".." || attr & 0x02 != 0 {
                    continue; // hidden and system entries stay hidden, like Finder
                }
                out.push(Item {
                    name,
                    dir: attr & 0x10 != 0,
                    size: le32(e, 28),
                    first: (le16(e, 20) << 16 | le16(e, 26)) as u32,
                    date: le16(e, 24) as u16,
                    time: le16(e, 22) as u16,
                });
            }
        }
        if dir == self.root {
            for k in 0..out.len() {
                if let Some(new) = crate::oldnames::new_name(&out[k].name, |n| out.iter().any(|i| i.name.eq_ignore_ascii_case(n))) {
                    out[k].name = new.to_lowercase();
                }
            }
        }
        out.sort_by(|a, b| b.dir.cmp(&a.dir).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
        Ok(out)
    }
}

fn reload(s: &mut State) {
    s.items.clear();
    s.error = None;
    let Some(at) = s.at else { return };
    let Some(loc) = s.locs.get(at) else { return };
    let start = match loc.start {
        Ok(st) => st,
        Err(why) => {
            s.error = Some(String::from(why));
            return;
        }
    };
    let dir = s.path.last().map_or(0, |p| p.1);
    match Fat::open(loc.source, start).and_then(|f| f.list(dir)) {
        Ok(mut items) => {
            sort_items(&mut items);
            s.items = items
        }
        Err(e) => s.error = Some(e),
    }
}

static SORT: Mutex<(SortBy, bool)> = Mutex::new((SortBy::Name, false));

/// The sort column and whether it runs backwards (Z-A, newest first, biggest first).
pub fn sort() -> (SortBy, bool) {
    *SORT.lock()
}

/// Sort by `by`: the same column again flips the direction. Dates and sizes start
/// newest / biggest first, names and types A-Z. The open folder is re-sorted.
pub fn set_sort(by: SortBy) {
    {
        let mut st = SORT.lock();
        *st = if st.0 == by { (by, !st.1) } else { (by, matches!(by, SortBy::Date | SortBy::Size)) };
    }
    let mut s = STATE.lock();
    sort_items(&mut s.items);
}

fn sort_items(items: &mut [Item]) {
    let (by, desc) = *SORT.lock();
    let stamp = |i: &Item| (i.date as u32) << 16 | i.time as u32;
    items.sort_by(|a, b| {
        let name = || a.name.to_lowercase().cmp(&b.name.to_lowercase());
        let o = match by {
            SortBy::Name => name(),
            SortBy::Date => stamp(a).cmp(&stamp(b)).then_with(name),
            SortBy::Type => a.kind().cmp(&b.kind()).then_with(name),
            SortBy::Size => a.size.cmp(&b.size).then_with(name),
        };
        b.dir.cmp(&a.dir).then(if desc { o.reverse() } else { o })
    });
}

/// What the Files screen shows: (locations, the open location's index, path, items, error).
pub fn view() -> (Vec<Location>, Option<usize>, String, Vec<Item>, Option<String>) {
    let s = STATE.lock();
    let path = match s.at {
        Some(at) => {
            let mut p = s.locs.get(at).map_or(String::new(), |l| l.name.clone());
            for (n, _) in &s.path {
                p.push_str(" / ");
                p.push_str(n);
            }
            p
        }
        None => String::new(),
    };
    (s.locs.clone(), s.at, path, s.items.clone(), s.error.clone())
}

/// `files` shell command (the Files app's rows run these):
/// `files` (find places), `files open N`, `files cd NAME`, `files up`, `files top`, `files ls`.
pub fn command(rest: &str) {
    let rest = rest.trim();
    let (word, arg) = rest.split_once(' ').map_or((rest, ""), |(a, b)| (a, b.trim()));
    match word {
        "" | "places" => {
            refresh();
            let s = STATE.lock();
            if crate::desktop::view() != crate::desktop::View::Files {
                for (k, l) in s.locs.iter().enumerate() {
                    crate::println!("{k}: {} ({}) {}", l.name, l.detail, l.start.err().unwrap_or("FAT32"));
                }
            }
            let open = s.locs.iter().filter(|l| l.start.is_ok()).count();
            crate::println!("{} places found, {open} can be opened", s.locs.len());
        }
        "open" => {
            ensure_locations();
            match arg.parse::<usize>() {
                Ok(k) if go_location(k) => {}
                _ => crate::println!("files open N: N from `files` (locked drives can't be opened)"),
            }
        }
        "cd" => {
            let k = STATE.lock().items.iter().position(|i| i.dir && i.name.eq_ignore_ascii_case(arg));
            if !k.is_some_and(go_into) {
                crate::println!("no folder \"{arg}\" here");
            }
        }
        "up" => go_up(),
        "back" => {
            go_back();
        }
        "top" => go_home(),
        "ls" => {
            let (_, _, path, items, err) = view();
            crate::println!("{path}");
            if let Some(e) = err {
                crate::println!("  {e}");
            }
            for i in items {
                crate::println!("  {}{}  {}  {}", i.name, if i.dir { "/" } else { "" }, if i.dir { String::new() } else { size_text(i.size) }, i.when());
            }
        }
        "select" | "list" | "grid" | "copy" | "cut" | "paste" | "install" => crate::desktop::files_shell(word, arg),
        _ => crate::println!("files [open N | cd NAME | up | back | top | ls | select N | list | grid | copy N | cut N | paste | install N]"),
    }
    crate::desktop::files_changed();
}

/// A file or folder found by the search index.
#[derive(Clone)]
pub struct Found {
    pub name: String,
    pub dir: bool,
    /// The location (index into the index's own list) and the folders leading to it.
    loc: usize,
    path: Vec<(String, u32)>,
}

impl Found {
    /// Where it is, e.g. "EFI system partition / efi / boot".
    pub fn place(&self) -> String {
        let idx = INDEX.lock();
        let mut p = idx.as_ref().and_then(|(l, _)| l.get(self.loc)).map_or(String::new(), |l| l.name.clone());
        for (n, _) in &self.path {
            p.push_str(" / ");
            p.push_str(n);
        }
        p
    }
}

/// Names on every readable volume (built once, in the background), for Spotlight.
static INDEX: Mutex<Option<(Vec<Location>, Vec<Found>)>> = Mutex::new(None);
static INDEXING: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
const INDEX_MAX: usize = 4000;
const INDEX_DEPTH: usize = 6;

/// Start building the index if it isn't there yet; `done` runs when it is.
pub fn index_start(done: fn()) {
    use core::sync::atomic::Ordering;
    if INDEX.lock().is_some() || INDEXING.swap(true, Ordering::SeqCst) {
        return;
    }
    let _ = crate::sched::spawn(move || {
        let locs = find_locations();
        let mut found = Vec::new();
        for (k, l) in locs.iter().enumerate() {
            let Ok(start) = l.start else { continue };
            let Ok(fat) = Fat::open(l.source, start) else { continue };
            // Breadth first: (cluster, path to it).
            let mut todo: Vec<(u32, Vec<(String, u32)>)> = vec![(0, Vec::new())];
            while let Some((dir, path)) = (!todo.is_empty()).then(|| todo.remove(0)) {
                let Ok(items) = fat.list(dir) else { continue };
                for i in items {
                    if found.len() >= INDEX_MAX {
                        break;
                    }
                    if i.dir && path.len() + 1 < INDEX_DEPTH && i.first >= 2 {
                        let mut p = path.clone();
                        p.push((i.name.clone(), i.first));
                        todo.push((i.first, p));
                    }
                    found.push(Found { name: i.name, dir: i.dir, loc: k, path: path.clone() });
                }
                crate::sched::yield_now();
            }
        }
        *INDEX.lock() = Some((locs, found));
        INDEXING.store(false, Ordering::SeqCst);
        done();
    });
}

pub fn indexing() -> bool {
    INDEXING.load(core::sync::atomic::Ordering::SeqCst)
}

/// Index entries whose name matches `q` (lower case): (score, entry), best first.
pub fn search(q: &str, max: usize) -> Vec<(u8, Found)> {
    let idx = INDEX.lock();
    let Some((_, all)) = idx.as_ref() else { return Vec::new() };
    let mut out: Vec<(u8, Found)> = all
        .iter()
        .filter_map(|f| {
            let s = crate::desktop::match_score(&f.name, q);
            (s > 0).then(|| (s, f.clone()))
        })
        .collect();
    out.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.name.len().cmp(&b.1.name.len())));
    out.truncate(max);
    out
}

/// Show `f` in Files: open its folder (or the folder itself).
pub fn reveal(f: &Found) {
    let idx = INDEX.lock();
    let Some((locs, _)) = idx.as_ref() else { return };
    let mut s = STATE.lock();
    remember(&mut s);
    s.locs = locs.clone();
    s.at = Some(f.loc);
    s.path = f.path.clone();
    drop(idx);
    reload(&mut s);
    if f.dir {
        let found = s.items.iter().find(|i| i.dir && i.name == f.name).map(|i| (i.name.clone(), i.first));
        if let Some(p) = found {
            s.path.push(p);
            reload(&mut s);
        }
    }
}

// ---- navigation (the Files window and the shell use these) ----

fn remember(s: &mut State) {
    let here = (s.at, s.path.clone());
    if s.back.last() != Some(&here) {
        s.back.push(here);
        if s.back.len() > 50 {
            s.back.remove(0);
        }
    }
    s.fwd.clear();
}

// ---- tabs ----

/// A Files tab that isn't in front: where it was and its history.
#[derive(Default)]
struct Tab {
    back: Vec<Spot>,
    fwd: Vec<Spot>,
    at: Option<usize>,
    path: Vec<(String, u32)>,
    /// Its folder as last read (split view draws the side not in front from this).
    items: Vec<Item>,
}

/// All tabs (the one in front is an empty placeholder: it lives in `STATE`) and
/// which is in front.
static TABS: Mutex<(Vec<Tab>, usize)> = Mutex::new((Vec::new(), 0));
/// At most this many tabs.
pub const MAX_TABS: usize = 8;

fn tab_title(locs: &[Location], at: Option<usize>, path: &[(String, u32)]) -> String {
    match (at, path.last()) {
        (_, Some((n, _))) => n.clone(),
        (Some(a), None) => locs.get(a).map_or(String::from("Drive"), |l| l.name.clone()),
        (None, None) => String::from("This PC"),
    }
}

/// The tab titles and which one is in front.
pub fn tabs() -> (Vec<String>, usize) {
    let s = STATE.lock();
    let t = TABS.lock();
    if t.0.is_empty() {
        return (alloc::vec![tab_title(&s.locs, s.at, &s.path)], 0);
    }
    let names = t.0.iter().enumerate().map(|(k, tab)| if k == t.1 { tab_title(&s.locs, s.at, &s.path) } else { tab_title(&s.locs, tab.at, &tab.path) }).collect();
    (names, t.1)
}

/// Put the front tab away and bring tab `k` to the front (reads its folder).
fn bring(s: &mut State, t: &mut (Vec<Tab>, usize), k: usize) {
    let cur = t.1;
    t.0[cur] = Tab { back: core::mem::take(&mut s.back), fwd: core::mem::take(&mut s.fwd), at: s.at, path: core::mem::take(&mut s.path), items: core::mem::take(&mut s.items) };
    let n = core::mem::take(&mut t.0[k]);
    (s.back, s.fwd, s.at, s.path) = (n.back, n.fwd, n.at, n.path);
    // The drives may have changed since that tab was in front.
    if s.at.is_some_and(|a| a >= s.locs.len()) {
        s.at = None;
        s.path.clear();
    }
    t.1 = k;
    reload(s);
}

/// A new tab showing the same folder as the one in front (Ctrl+T). False: too many.
pub fn new_tab() -> bool {
    let mut s = STATE.lock();
    let mut t = TABS.lock();
    if t.0.is_empty() {
        t.0.push(Tab::default());
    }
    if t.0.len() >= MAX_TABS {
        return false;
    }
    let k = t.1 + 1;
    t.0.insert(k, Tab { back: Vec::new(), fwd: Vec::new(), at: s.at, path: s.path.clone(), items: Vec::new() });
    {
        let mut sp = SPLIT.lock();
        if let Some((a, b)) = sp.as_mut() {
            *a += (*a >= k) as usize;
            *b += (*b >= k) as usize;
        }
    }
    bring(&mut s, &mut t, k);
    true
}

/// Bring tab `k` to the front.
pub fn switch_tab(k: usize) {
    let mut s = STATE.lock();
    let mut t = TABS.lock();
    if k < t.0.len() && k != t.1 {
        // A tab outside the split pair ends the split.
        let mut sp = SPLIT.lock();
        if sp.is_some_and(|(a, b)| k != a && k != b) {
            *sp = None;
        }
        drop(sp);
        bring(&mut s, &mut t, k);
    }
}

/// The next tab (Ctrl+Tab), or the one before (Ctrl+Shift+Tab).
pub fn step_tab(back: bool) {
    let n = TABS.lock().0.len();
    if n > 1 {
        let cur = TABS.lock().1;
        switch_tab(if back { (cur + n - 1) % n } else { (cur + 1) % n });
    }
}

/// Close tab `k`. False: it was the last tab (close the window instead).
pub fn close_tab(k: usize) -> bool {
    let mut s = STATE.lock();
    let mut t = TABS.lock();
    if t.0.len() <= 1 || k >= t.0.len() {
        return false;
    }
    *SPLIT.lock() = None;
    if k == t.1 {
        // The neighbour comes to the front first, then the closed one goes.
        let to = if k + 1 < t.0.len() { k + 1 } else { k - 1 };
        bring(&mut s, &mut t, to);
    }
    t.0.remove(k);
    if t.1 > k {
        t.1 -= 1;
    }
    if t.0.len() == 1 {
        t.0.clear();
        t.1 = 0;
    }
    true
}

// ---- split view ----

/// Split view: the two tabs shown side by side (left, right). The one in front is
/// the side being used; the other is drawn from what it last read.
static SPLIT: Mutex<Option<(usize, usize)>> = Mutex::new(None);

/// The split pair, if split view is on.
pub fn split() -> Option<(usize, usize)> {
    *SPLIT.lock()
}

/// Split view on (with a second tab at the same folder if there is only one tab, or
/// the tab after the front one) or off.
pub fn toggle_split() {
    if SPLIT.lock().take().is_some() {
        return;
    }
    let (n, cur) = { let t = TABS.lock(); (t.0.len().max(1), t.1) };
    if n == 1 {
        if new_tab() {
            *SPLIT.lock() = Some((0, 1));
        }
    } else {
        let other = if cur + 1 < n { cur + 1 } else { cur - 1 };
        *SPLIT.lock() = Some((cur.min(other), cur.max(other)));
    }
}

/// The side not in front: (its tab, title path, items).
pub fn other_side() -> Option<(usize, String, Vec<Item>)> {
    let (a, b) = split()?;
    let s = STATE.lock();
    let t = TABS.lock();
    let k = if t.1 == a { b } else { a };
    let tab = t.0.get(k)?;
    let mut title = match tab.at {
        Some(at) => s.locs.get(at).map_or(String::from("Drive"), |l| l.name.clone()),
        None => String::from("This PC"),
    };
    for (n, _) in &tab.path {
        title.push_str(" > ");
        title.push_str(n);
    }
    Some((k, title, tab.items.clone()))
}

/// Paste `rs` into the folder of the other side of the split (Copy / Move to Other
/// Side), then come back. Returns the last message or the first error.
pub fn paste_to_other(rs: &[FileRef]) -> Result<String, String> {
    let (k, _, _) = other_side().ok_or_else(|| String::from("Split view is off"))?;
    let back = TABS.lock().1;
    switch_tab(k);
    let mut done = Ok(String::new());
    for r in rs {
        done = paste(r);
        if done.is_err() {
            break;
        }
    }
    switch_tab(back);
    done
}

/// Find the drives again if not done yet.
pub fn ensure_locations() {
    if STATE.lock().locs.is_empty() {
        let locs = find_locations();
        let mut s = STATE.lock();
        if s.locs.is_empty() {
            s.locs = locs;
        }
    }
}

/// Look for drives again (a stick plugged in).
pub fn refresh() {
    let locs = find_locations();
    let mut s = STATE.lock();
    s.locs = locs;
    if s.at.is_some_and(|a| a >= s.locs.len()) {
        s.at = None;
        s.path.clear();
    }
    reload(&mut s);
}

/// Look for drives again; the open folder stays as it is.
pub fn refresh_drives() {
    let locs = find_locations();
    let mut s = STATE.lock();
    // (Files' open drive goes by its place in the list: only take a list where it is.)
    if s.at.is_none_or(|a| locs.get(a).is_some_and(|l| l.source == s.locs[a].source && l.start == s.locs[a].start)) {
        s.locs = locs;
    }
}

pub fn drives() -> Vec<Location> {
    ensure_locations();
    STATE.lock().locs.clone()
}

/// The folder at `path` ("Pictures/Holiday", "" the top one) of a drive: its first
/// cluster, and what is in it. Files' own open folder isn't touched.
pub fn list_at(drive: &Location, path: &str) -> Result<(u32, Vec<Item>), String> {
    let fat = Fat::open(drive.source, drive.start.map_err(String::from)?)?;
    let mut dir = 0;
    for part in path.split('/').filter(|p| !p.is_empty()) {
        let sub = fat.list(dir)?.into_iter().find(|i| i.dir && i.name.eq_ignore_ascii_case(part));
        dir = sub.ok_or("This folder isn't there any more.")?.first;
    }
    Ok((dir, fat.list(dir)?))
}

/// "This PC": the list of drives.
pub fn go_home() {
    let mut s = STATE.lock();
    if s.at.is_none() {
        return;
    }
    remember(&mut s);
    s.at = None;
    s.path.clear();
    reload(&mut s);
}

pub fn go_location(k: usize) -> bool {
    let mut s = STATE.lock();
    if k >= s.locs.len() || s.locs[k].start.is_err() {
        return false;
    }
    remember(&mut s);
    s.at = Some(k);
    s.path.clear();
    reload(&mut s);
    true
}

/// Open item `k` of the folder if it is a folder.
pub fn go_into(k: usize) -> bool {
    let mut s = STATE.lock();
    let Some(i) = s.items.get(k).filter(|i| i.dir).map(|i| (i.name.clone(), i.first)) else { return false };
    remember(&mut s);
    s.path.push(i);
    reload(&mut s);
    true
}

/// Up one folder (from a drive's top folder: to This PC).
pub fn go_up() {
    let mut s = STATE.lock();
    if s.at.is_none() {
        return;
    }
    remember(&mut s);
    if s.path.pop().is_none() {
        s.at = None;
    }
    reload(&mut s);
}

/// Path bar: crumb 0 is the drive, 1.. its folders.
pub fn go_crumb(n: usize) {
    let mut s = STATE.lock();
    if s.at.is_none() || n >= s.path.len() + 1 {
        return;
    }
    remember(&mut s);
    s.path.truncate(n);
    reload(&mut s);
}

/// The folders a path bar arrow lists, after segment `j` (0 = This PC: the drives
/// that open, with their location number; 1 = the drive's top folder; j = the
/// folder at crumb j-1): (name, first cluster or location), A-Z.
pub fn crumb_children(j: usize) -> Vec<(String, u32)> {
    let s = STATE.lock();
    if j == 0 {
        return s.locs.iter().enumerate().filter(|(_, l)| l.start.is_ok()).map(|(k, l)| (l.name.clone(), k as u32)).collect();
    }
    let Some(loc) = s.at.and_then(|a| s.locs.get(a)) else { return Vec::new() };
    let Ok(start) = loc.start else { return Vec::new() };
    if j > s.path.len() + 1 {
        return Vec::new();
    }
    let dir = if j == 1 { 0 } else { s.path[j - 2].1 };
    let mut out: Vec<(String, u32)> = match Fat::open(loc.source, start).and_then(|f| f.list(dir)) {
        Ok(items) => items.into_iter().filter(|i| i.dir && i.name != "." && i.name != "..").map(|i| (i.name, i.first)).collect(),
        Err(_) => Vec::new(),
    };
    out.sort_by(|a, b| a.0.to_lowercase().cmp(&b.0.to_lowercase()));
    out
}

/// Open folder `name` (first cluster `first`; a drive's location for j = 0) listed by
/// the path bar arrow after segment `j`.
pub fn go_crumb_child(j: usize, name: &str, first: u32) {
    if j == 0 {
        go_location(first as usize);
        return;
    }
    let mut s = STATE.lock();
    if s.at.is_none() || j > s.path.len() + 1 {
        return;
    }
    remember(&mut s);
    s.path.truncate(j - 1);
    s.path.push((String::from(name), first));
    reload(&mut s);
}

/// The path typed in the path bar: "Drive\folder\sub" (or with / or >; a leading
/// "This PC" is fine; empty = This PC). Err names the part not found.
pub fn go_typed(text: &str) -> Result<(), String> {
    let mut parts: Vec<String> = text
        .split(|c| c == '\\' || c == '/' || c == '>')
        .map(|p| String::from(p.trim()))
        .filter(|p| !p.is_empty())
        .collect();
    if parts.first().is_some_and(|p| p.eq_ignore_ascii_case("This PC")) {
        parts.remove(0);
    }
    ensure_locations();
    let Some(drive) = parts.first() else {
        go_home();
        return Ok(());
    };
    let k = {
        let s = STATE.lock();
        s.locs.iter().position(|l| l.name.eq_ignore_ascii_case(drive) && l.start.is_ok())
    };
    // Not a drive: a folder in the open one (".." is the one above), as in Windows.
    let (k, mut path, rest) = match k {
        Some(k) => (k, Vec::new(), &parts[1..]),
        None => {
            let s = STATE.lock();
            match s.at {
                Some(at) => (at, s.path.clone(), &parts[..]),
                None => return Err(format!("No drive called \"{drive}\"")),
            }
        }
    };
    // Find every folder first: a wrong name leaves the current folder as it was.
    let (source, start) = {
        let s = STATE.lock();
        let l = &s.locs[k];
        (l.source, l.start.map_err(String::from)?)
    };
    let fat = Fat::open(source, start)?;
    for n in rest {
        if n == ".." {
            path.pop();
            continue;
        }
        if n == "." {
            continue;
        }
        let dir = path.last().map_or(0, |p| p.1);
        let items = fat.list(dir)?;
        let Some(i) = items.into_iter().find(|i| i.dir && i.name.eq_ignore_ascii_case(n)) else {
            return Err(format!("No folder called \"{n}\""));
        };
        path.push((i.name, i.first));
    }
    let mut s = STATE.lock();
    remember(&mut s);
    s.at = Some(k);
    s.path = path;
    reload(&mut s);
    Ok(())
}

pub fn go_back() -> bool {
    let mut s = STATE.lock();
    let Some(to) = s.back.pop() else { return false };
    let here = (s.at, s.path.clone());
    s.fwd.push(here);
    (s.at, s.path) = to;
    reload(&mut s);
    true
}

pub fn go_forward() -> bool {
    let mut s = STATE.lock();
    let Some(to) = s.fwd.pop() else { return false };
    let here = (s.at, s.path.clone());
    s.back.push(here);
    (s.at, s.path) = to;
    reload(&mut s);
    true
}

/// Path bar pieces: the drive's name, then each folder.
pub fn crumbs() -> Vec<String> {
    let s = STATE.lock();
    let Some(at) = s.at else { return Vec::new() };
    let mut out = vec![s.locs.get(at).map_or(String::from("?"), |l| l.name.clone())];
    out.extend(s.path.iter().map(|(n, _)| n.clone()));
    out
}

/// Open a folder by its path bar names (drive name first), as saved in a desktop
/// shortcut. Returns false if the drive or a folder on the way is gone.
pub fn open_path(names: &[String]) -> bool {
    ensure_locations();
    let Some(drive) = names.first() else {
        go_home();
        return true;
    };
    let k = {
        let s = STATE.lock();
        s.locs.iter().position(|l| l.name == *drive && l.start.is_ok())
    };
    let Some(k) = k else { return false };
    if !go_location(k) {
        return false;
    }
    for n in &names[1..] {
        let at = STATE.lock().items.iter().position(|i| i.dir && i.name.eq_ignore_ascii_case(n));
        if !at.is_some_and(go_into) {
            return false;
        }
    }
    true
}

/// The first USB drive that can be opened, if any.
pub fn open_stick() -> bool {
    ensure_locations();
    let k = STATE.lock().locs.iter().position(|l| matches!(l.source, Source::Usb(_)) && l.start.is_ok());
    k.is_some_and(go_location)
}

/// File `r` as a picture: width, height, pixels as 0x00RRGGBB. (A GIF that moves: its first
/// one.)
pub fn picture(r: &FileRef) -> Option<(usize, usize, Vec<u32>)> {
    let ext = r.name.rsplit_once('.')?.1.to_lowercase();
    if r.dir || r.size > crate::pictures::FILE_MAX {
        return None;
    }
    crate::pictures::read(&ext, read_ref(r).ok()?)?.ok()
}

// ---- copy, cut and paste (Ctrl+C / Ctrl+X / Ctrl+V, like Windows Explorer) ----

/// A file or folder put on the clipboard by Copy or Cut in Files.
#[derive(Clone)]
pub struct FileRef {
    pub source: Source,
    pub start: u64,
    pub name: String,
    pub dir: bool,
    pub size: u64,
    pub first: u32,
    /// Folder it is in (first cluster; 0 = the drive's top folder).
    pub parent: u32,
    /// Cut: Paste moves it instead of copying.
    pub cut: bool,
}

/// Largest single file Paste copies (it is read whole into memory first).
const COPY_MAX: u64 = 1 << 30;

/// Item `k` of the open folder, for the clipboard.
pub fn file_ref(k: usize, cut: bool) -> Result<FileRef, String> {
    let s = STATE.lock();
    let it = s.items.get(k).ok_or("Pick a file first")?;
    ref_in(&s, it, cut)
}

fn ref_in(s: &State, it: &Item, cut: bool) -> Result<FileRef, String> {
    let loc = s.at.and_then(|at| s.locs.get(at)).ok_or("Pick a file first")?;
    if cut && loc.source == Source::Ssd {
        return Err(String::from("The SSD is read-only, so files can't be moved off it. Use Copy instead."));
    }
    Ok(FileRef {
        source: loc.source,
        start: loc.start.map_err(String::from)?,
        name: it.name.clone(),
        dir: it.dir,
        size: it.size,
        first: it.first,
        parent: s.path.last().map_or(0, |p| p.1),
        cut,
    })
}

/// Which folder is open, as a number (it changes with the drive and the folder).
fn folder_id(s: &State) -> u64 {
    let loc = s.at.and_then(|at| s.locs.get(at));
    let (disk, start) = loc.map_or((0, 0), |l| (if let Source::Usb(d) = l.source { d as u64 + 2 } else { 1 }, l.start.unwrap_or(0)));
    let parts = [disk, start].into_iter().chain(s.path.iter().map(|p| p.1 as u64));
    parts.fold(0xCBF2_9CE4_8422_2325, |h, v| v.to_le_bytes().iter().fold(h, |h, b| (h ^ *b as u64).wrapping_mul(0x100_0000_01B3)))
}

/// Files of the open folder that something is to be done with.
pub struct Picked {
    /// The drive if it can be changed, and why not.
    pub drive: Result<(usize, u64), String>,
    /// The folder's name and those around it, from the top one down.
    pub path: Vec<String>,
    /// Their places in the list.
    pub ks: Vec<usize>,
    /// To copy or read.
    pub refs: Vec<FileRef>,
}

const CHANGED: &str = "The folder changed: try again";

/// The files `names` of folder `folder` (`Told::folder`), if that is still the open one and
/// they are in it.
pub fn picked(folder: u64, names: &[String], cut: bool) -> Result<Picked, String> {
    let s = STATE.lock();
    if folder_id(&s) != folder {
        return Err(String::from(CHANGED));
    }
    // (By name in one go: a folder can hold thousands.)
    let at: alloc::collections::BTreeMap<&str, usize> = s.items.iter().enumerate().map(|(k, i)| (i.name.as_str(), k)).collect();
    let ks = names.iter().map(|n| at.get(n.as_str()).copied()).collect::<Option<Vec<_>>>().filter(|k| !k.is_empty()).ok_or(CHANGED)?;
    let refs = ks.iter().map(|&k| ref_in(&s, &s.items[k], cut)).collect::<Result<Vec<_>, _>>()?;
    let drive = match s.at.and_then(|at| s.locs.get(at)).map(|l| (l.source, l.start)) {
        Some((Source::Usb(d), Ok(start))) => Ok((d, start)),
        _ => Err(String::from(READ_ONLY)),
    };
    Ok(Picked { drive, path: s.path.iter().map(|p| p.0.clone()).collect(), ks, refs })
}

const READ_ONLY: &str = "The SSD is read-only. Only files on the USB stick can be changed.";

/// Everything about the open folder, for FILES.EXE. (What isn't known here stays empty.)
pub fn told() -> lzapp::files::View {
    use lzapp::files::{self as say, Place};
    let item = |i: &Item| say::Item { name: i.name.clone(), is: i.dir as u8 * say::DIR, size: i.size, date: i.date, time: i.time };
    let (sort, backwards) = sort();
    let s = STATE.lock();
    let t = TABS.lock();
    let split = *SPLIT.lock();
    let title = |at, path: &[(String, u32)]| tab_title(&s.locs, at, path);
    let tabs = if t.0.is_empty() {
        vec![title(s.at, &s.path)]
    } else {
        t.0.iter().enumerate().map(|(k, tab)| if k == t.1 { title(s.at, &s.path) } else { title(tab.at, &tab.path) }).collect()
    };
    let other = split.and_then(|(a, b)| {
        let k = if t.1 == a { b } else { a };
        let tab = t.0.get(k)?;
        let mut title = match tab.at {
            Some(at) => s.locs.get(at).map_or(String::from("Drive"), |l| l.name.clone()),
            None => String::from("This PC"),
        };
        for (n, _) in &tab.path {
            title.push_str(" > ");
            title.push_str(n);
        }
        Some(say::Other { tab: k as u32, title, items: tab.items.iter().map(item).collect(), same_drive: tab.at == s.at })
    });
    let loc = s.at.and_then(|at| s.locs.get(at));
    let place = |l: &Location| Place {
        name: l.name.clone(),
        detail: l.detail.clone(),
        usb: matches!(l.source, Source::Usb(_)),
        locked: String::from(l.start.err().unwrap_or("")),
        total: l.total,
        free: l.free,
    };
    say::View {
        folder: folder_id(&s),
        places: s.locs.iter().map(place).collect(),
        at: s.at.map(|a| a as u32),
        crumbs: loc.map(|l| l.name.clone()).into_iter().chain(s.path.iter().map(|p| p.0.clone())).collect(),
        items: s.items.iter().map(item).collect(),
        error: s.error.clone(),
        can: [!s.back.is_empty(), !s.fwd.is_empty(), s.at.is_some()],
        tabs,
        tab: t.1 as u32,
        split: split.map(|(a, b)| (a as u32, b as u32)),
        left: split.is_some_and(|(a, _)| t.1 == a),
        other,
        sort: sort as u8,
        backwards,
        fixed: String::from(match loc.map(|l| (l.source, l.start.is_ok())) {
            Some((Source::Usb(_), true)) => "",
            Some((Source::Ssd, true)) => READ_ONLY,
            _ => NO_FOLDER,
        }),
        ..Default::default()
    }
}

const NO_FOLDER: &str = "Open a folder on the USB stick first";

/// Can the open folder take pasted files? (Only folders on a USB drive can.)
pub fn paste_target() -> Result<(usize, u64, u32, Vec<u32>), String> {
    let s = STATE.lock();
    let at = s.at.ok_or("Open a folder on the USB stick to paste into")?;
    let loc = s.locs.get(at).ok_or("Open a folder on the USB stick to paste into")?;
    let Source::Usb(disk) = loc.source else {
        return Err(String::from("The SSD is read-only. Paste into a folder on the USB stick."));
    };
    let start = loc.start.map_err(String::from)?;
    Ok((disk, start, s.path.last().map_or(0, |p| p.1), s.path.iter().map(|p| p.1).collect()))
}

/// Rename the items `olds` of folder `folder` to `names` (same order), on the stick.
/// System files are refused; names already used by other items are refused before
/// anything changes. Returns how many were renamed.
pub fn rename_many(folder: u64, olds: &[String], names: &[String]) -> Result<usize, String> {
    let p = picked(folder, olds, false)?;
    let (disk, start) = p.drive.map_err(|_| String::from("Only files on the USB stick can be renamed (the SSD is read-only)."))?;
    let dest = p.refs[0].parent;
    let mut jobs: Vec<(String, String)> = Vec::new();
    for (old, new) in olds.iter().zip(names) {
        let new = new.trim();
        if !crate::fat::dirs_valid_name(new) {
            return Err(format!("\"{new}\" can't be a name (no \\ / : * ? \" < > |)"));
        }
        if crate::recycle::protected(&p.path, old) {
            return Err(format!("\"{old}\" is a system file and keeps its name"));
        }
        if old != new {
            jobs.push((old.clone(), String::from(new)));
        }
    }
    // (Every name in it, by name: read before anything changes.)
    let v = crate::fat::Volume::open_at(disk, start)?;
    let dir = v.folder(dest);
    let items = v.list_dir(dir)?;
    let lower = |n: &str| n.to_lowercase();
    for (i, (_, new)) in jobs.iter().enumerate() {
        if jobs.iter().skip(i + 1).any(|(_, b)| lower(b) == lower(new)) {
            return Err(format!("Two items would both be called \"{new}\""));
        }
        // Taken by an item that isn't being renamed (case changes of itself are fine).
        let taken = items.iter().any(|it| lower(&it.name) == lower(new) && !jobs.iter().any(|(old, _)| lower(old) == lower(&it.name)));
        if taken {
            return Err(format!("This folder has a \"{new}\" already"));
        }
    }
    // Names swapped within the batch (a -> b while b -> c): through a temporary name.
    let clash = jobs.iter().any(|(_, new)| jobs.iter().any(|(old, _)| lower(old) == lower(new)));
    let mut done = 0;
    if clash {
        for (i, (old, _)) in jobs.iter_mut().enumerate() {
            let tmp = format!("~rename {i}.tmp");
            let e = v.find_name(dir, old)?.ok_or_else(|| format!("\"{old}\" isn't there any more"))?;
            v.rename_entry(&e, dir, &tmp)?;
            *old = tmp;
        }
    }
    for (old, new) in &jobs {
        let e = v.find_name(dir, old)?.ok_or_else(|| format!("\"{old}\" isn't there any more"))?;
        v.rename_entry(&e, dir, new)?;
        done += 1;
    }
    refresh_here();
    Ok(done)
}

/// "name - Copy.ext", "name - Copy (2).ext", ... (Windows' names for a second copy).
pub(crate) fn copy_name(v: &crate::fat::Volume, dir: u32, name: &str) -> Result<String, String> {
    if v.find_name(dir, name)?.is_none() {
        return Ok(String::from(name));
    }
    let (base, ext) = match name.rsplit_once('.') {
        Some((b, e)) if !b.is_empty() => (b, format!(".{e}")),
        _ => (name, String::new()),
    };
    for n in 1..1000 {
        let cand = if n == 1 { format!("{base} - Copy{ext}") } else { format!("{base} - Copy ({n}){ext}") };
        if v.find_name(dir, &cand)?.is_none() {
            return Ok(cand);
        }
    }
    Err(String::from("too many copies already"))
}

/// Copy file or folder `item` of `src` into folder `dir` of `v` as `name`.
/// Returns how many files were copied.
fn copy_tree(src: &Fat, item: &Item, v: &crate::fat::Volume, dir: u32, name: &str, depth: usize) -> Result<usize, String> {
    if depth > 32 {
        return Err(String::from("folders nested too deep"));
    }
    if !item.dir {
        if item.size > COPY_MAX {
            return Err(format!("\"{}\" is over 1 GB", item.name));
        }
        if item.first >= 2 && item.size > 8 << 20 {
            return copy_big(src, item, v, dir, name).map(|_| 1);
        }
        let data = if item.first < 2 { Vec::new() } else { src.read_file(item.first, item.size, item.size as usize)? };
        let e = v.create_file_in(dir, name)?;
        v.replace(&e.entry(), &data, |_| {})?;
        return Ok(1);
    }
    let made = v.create_dir_in(dir, name)?;
    let inside = if item.first < 2 { Vec::new() } else { src.list(item.first)? };
    let mut n = 0;
    for it in &inside {
        n += copy_tree(src, it, v, made.first, &it.name, depth + 1)?;
    }
    Ok(n)
}

/// One file a piece at a time: the browser's engine is as big as the kernel's whole heap.
fn copy_big(src: &Fat, item: &Item, v: &crate::fat::Volume, dir: u32, name: &str) -> Result<(), String> {
    let from = Pieces { chain: src.chain(item.first)?, fat: Fat { ..*src }, size: item.size, name: item.name.clone() };
    let e = v.create_file_in(dir, name)?;
    let mut to = v.stream_start(item.size as usize)?;
    while (to.received() as u64) < item.size {
        let r = from.read(to.received() as u64, 1 << 20).and_then(|d| v.stream_push(&mut to, &d));
        if let Err(e) = r {
            let _ = v.stream_abort(to);
            return Err(e);
        }
    }
    v.stream_finish(to, &e.entry())
}

/// Copy everything in the top folder of FAT volume (`disk`, `start`) into the top
/// folder of `to`, except names in `skip` (case ignored). An item already there is
/// deleted first (so a second install starts clean). `progress` gets each name.
/// Returns how many files were copied.
pub fn copy_top_folder(disk: usize, start: u64, to: &crate::fat::Volume, only: Option<&[&str]>, skip: &[&str], progress: impl Fn(&str)) -> Result<usize, String> {
    let src = Fat::open(Source::Usb(disk), start)?;
    let dest = to.folder(0);
    let mut n = 0;
    for it in src.list(src.root)? {
        let take = only.is_none_or(|o| o.iter().any(|x| x.eq_ignore_ascii_case(&it.name)));
        if !take || skip.iter().any(|x| x.eq_ignore_ascii_case(&it.name)) {
            continue;
        }
        progress(&it.name);
        if let Some(old) = to.find_name(dest, &it.name)? {
            to.delete_tree(&old)?;
        }
        n += copy_tree(&src, &it, to, dest, &it.name, 0)?;
    }
    Ok(n)
}

/// Paste `r` into the open folder: copy it, or move it if it was cut.
/// Returns a line for the user.
pub fn paste(r: &FileRef) -> Result<String, String> {
    let (disk, start, dest, path) = paste_target()?;
    let v = crate::fat::Volume::open_at(disk, start)?;
    let same_drive = r.source == Source::Usb(disk) && r.start == start;
    let into_itself = r.dir && same_drive && path.contains(&r.first);
    if into_itself {
        return Err(format!("\"{}\" can't go inside itself", r.name));
    }
    let dest_dir = v.folder(dest);
    if r.cut {
        if !same_drive {
            return Err(String::from("Moving to another drive isn't done yet. Use Copy, then delete the old one."));
        }
        if v.folder(r.parent) == dest_dir {
            return Ok(format!("\"{}\" is in this folder already", r.name));
        }
        let e = v.find_name(v.folder(r.parent), &r.name)?.ok_or_else(|| format!("\"{}\" isn't there any more", r.name))?;
        if v.find_name(dest_dir, &r.name)?.is_some() {
            return Err(format!("This folder has a \"{}\" already", r.name));
        }
        v.rename_entry(&e, dest_dir, &r.name)?;
        refresh_here();
        return Ok(format!("Moved \"{}\"", r.name));
    }
    let src = Fat::open(r.source, r.start)?;
    let item = Item { name: r.name.clone(), dir: r.dir, size: r.size, first: r.first, date: 0, time: 0 };
    let name = copy_name(&v, dest_dir, &r.name)?;
    let res = copy_tree(&src, &item, &v, dest_dir, &name, 0);
    refresh_here();
    let n = res?;
    Ok(if r.dir { format!("Copied \"{name}\" ({n} file{})", if n == 1 { "" } else { "s" }) } else { format!("Copied \"{name}\"") })
}

/// The whole contents of the file `r`.
pub fn read_ref(r: &FileRef) -> Result<Vec<u8>, String> {
    let d = Fat::open(r.source, r.start)?.read_file(r.first, r.size, r.size as usize)?;
    if d.len() as u64 == r.size { Ok(d) } else { Err(format!("\"{}\" could not be read to its end", r.name)) }
}

/// A file to be read a piece at a time.
pub struct Pieces {
    fat: Fat,
    chain: Vec<u32>,
    pub size: u64,
    name: String,
}

pub fn pieces(r: &FileRef) -> Result<Pieces, String> {
    let fat = Fat::open(r.source, r.start)?;
    let chain = fat.chain(r.first)?;
    Ok(Pieces { fat, chain, size: r.size, name: r.name.clone() })
}

impl Pieces {
    /// Up to `n` bytes from `from` on.
    pub fn read(&self, from: u64, n: usize) -> Result<Vec<u8>, String> {
        let cb = self.fat.per_cluster * 512;
        let end = self.size.min(from.saturating_add(n as u64)) as usize;
        let mut at = from as usize;
        let mut out = Vec::with_capacity(end.saturating_sub(at));
        while at < end {
            let i = at / cb;
            if i >= self.chain.len() {
                return Err(format!("\"{}\" could not be read to its end", self.name));
            }
            // Clusters one after another in one go.
            let mut j = i + 1;
            while j < self.chain.len() && self.chain[j] == self.chain[j - 1] + 1 && j * cb < end && j - i < 32 {
                j += 1;
            }
            let data = read(self.fat.source, self.fat.cluster_lba(self.chain[i]), self.fat.per_cluster * (j - i))?;
            let to = end.min(j * cb);
            out.extend_from_slice(&data[at - i * cb..to - i * cb]);
            at = to;
        }
        Ok(out)
    }
}

/// Read the open folder again (after a paste or delete).
pub fn refresh_here() {
    let mut s = STATE.lock();
    reload(&mut s);
}

/// The first USB drive that can be opened: (disk, volume start).
pub fn stick() -> Option<(usize, u64)> {
    ensure_locations();
    let s = STATE.lock();
    s.locs.iter().find_map(|l| match (l.source, l.start) {
        (Source::Usb(d), Ok(st)) => Some((d, st)),
        _ => None,
    })
}

/// The name Files shows for the drive at (disk, volume start).
pub fn drive_name(disk: usize, start: u64) -> Option<String> {
    ensure_locations();
    let s = STATE.lock();
    s.locs.iter().find(|l| l.start == Ok(start) && matches!(l.source, Source::Usb(d) if d == disk)).map(|l| l.name.clone())
}

/// The open folder: (source, volume start, folder names from the top folder).
pub fn here() -> Option<(Source, u64, Vec<String>)> {
    let s = STATE.lock();
    let loc = s.locs.get(s.at?)?;
    Some((loc.source, loc.start.ok()?, s.path.iter().map(|p| p.0.clone()).collect()))
}

/// The file `p` stands for as a path on the stick the OS started from (the one
/// `crate::install` and programs use), e.g. "Downloads\\Notepad2.zip".
pub fn boot_stick_path(p: &Picked) -> Result<String, String> {
    let (disk, _) = p.drive.clone()?;
    let boot = crate::fat::boot_volume().map(|(v, _)| v.disk())?;
    if disk != boot {
        return Err(String::from("Copy it to the Zarus OS stick first: programs are installed there."));
    }
    let mut parts = p.path.clone();
    parts.push(p.refs[0].name.clone());
    Ok(parts.join("\\"))
}

/// File > New Folder: "New folder" (or "New folder (2)" ...) in the open folder.
pub fn new_folder() -> Result<String, String> {
    let (disk, start, dest, _) = paste_target()?;
    let v = crate::fat::Volume::open_at(disk, start)?;
    let dir = v.folder(dest);
    let mut name = String::from("New folder");
    let mut n = 2;
    while v.find_name(dir, &name)?.is_some() {
        name = format!("New folder ({n})");
        n += 1;
    }
    v.create_dir_in(dir, &name)?;
    refresh_here();
    Ok(name)
}
