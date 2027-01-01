//! What the Open windows of Zarus OS's own programs show (Draw, the Text Editor): the
//! places on the left, the folders of every drive with the files the program can open,
//! and those it opened or saved lately. Its settings are kept here too.
//!
//! A program asks for a list by an address: "" (Recent), "places", or
//! "2|Pictures/Holiday" (drive 2 of `files::drives`, then its folders). An address that
//! lasts names the drive: "ZARUSOS|USB stick|Pictures/Holiday". The answer has a line
//! for each row: kind, size, date, name, address, tabs between.

use super::*;
use crate::files::{self, FileRef, Item, Source};
use alloc::vec;

/// One program's Open window.
pub(crate) struct Picker {
    /// Its name in the log.
    word: &'static str,
    /// The latest files, newest first: "drive's name|its kind|Folder/File.png" a line.
    file: &'static str,
    settings: &'static str,
    /// What an ordinary file's row is called.
    row: &'static str,
    /// Can the program open it?
    wanted: fn(&Item) -> bool,
    /// The usual places, best first; `always`: the first is listed even before it is made.
    places: fn() -> Vec<String>,
    always: bool,
    /// Where the newest files are looked for, to follow the latest ones ("" the top).
    newest: fn() -> Vec<String>,
    latest: Mutex<Option<Vec<String>>>,
    /// The rows of the last list: the file, and its line for `latest`.
    rows: Mutex<Vec<Option<(FileRef, String)>>>,
}

pub(crate) static DRAW: Picker = Picker {
    word: "draw",
    file: "ZARUS\\DRAWLAST.TXT",
    settings: "ZARUS\\DRAWSET.TXT",
    row: "picture",
    wanted: |i| !i.dir && i.size > 0 && drawapp::picture_name(&i.name),
    places: || vec![drawapp::FOLDER.into(), crate::camera::folder(), "Downloads".into(), "Documents".into()],
    always: false,
    newest: || vec![drawapp::FOLDER.into(), crate::camera::folder(), "Downloads".into(), "Documents".into(), String::new()],
    latest: Mutex::new(None),
    rows: Mutex::new(Vec::new()),
};

pub(crate) static EDITOR: Picker = Picker {
    word: "edit",
    file: "ZARUS\\EDITLAST.TXT",
    settings: "ZARUS\\EDITSET.TXT",
    row: "file",
    wanted: |i| !i.dir && editapp::can_open(&i.name),
    places: || vec![editapp::FOLDER.into(), "Downloads".into(), drawapp::FOLDER.into()],
    always: true,
    newest: || vec![editapp::FOLDER.into(), "Downloads".into()],
    latest: Mutex::new(None),
    rows: Mutex::new(Vec::new()),
};

const MOST: usize = 24;

struct List {
    text: String,
    rows: Vec<Option<(FileRef, String)>>,
}

impl List {
    fn row(&mut self, kind: &str, size: u64, date: &str, name: &str, to: &str, file: Option<(FileRef, String)>) {
        let name: String = name.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
        self.text.push_str(&format!("{kind}\t{size}\t{date}\t{name}\t{to}\n"));
        self.rows.push(file);
    }

    /// A file in folder `dir` of drive `k`, as `kind`.
    fn file(&mut self, kind: &str, k: usize, drive: &files::Location, dir: u32, path: &str, i: &Item) {
        let Ok(start) = drive.start else { return };
        let f = FileRef { source: drive.source, start, name: i.name.clone(), dir: false, size: i.size, first: i.first, parent: dir, cut: false };
        let full = if path.is_empty() { i.name.clone() } else { format!("{path}/{}", i.name) };
        self.row(kind, i.size, &i.when(), &i.name, &format!("{k}|{path}"), Some((f, format!("{}|{}|{full}", drive.name, drive.detail))));
    }
}

/// The drive Zarus OS keeps its files on.
fn home(drives: &[files::Location]) -> Option<usize> {
    drives.iter().position(|d| matches!(d.source, Source::Usb(_)) && d.start.is_ok())
}

/// Address `to`, of either kind: the drive, and the folder on it.
pub(crate) fn resolve(to: &str, drives: &[files::Location]) -> Result<(usize, String), String> {
    let p: Vec<&str> = to.splitn(3, '|').collect();
    let k = match p[..] {
        [k, _] => k.parse().ok(),
        [name, detail, _] => drives.iter().position(|d| d.name == name && d.detail == detail && d.start.is_ok()),
        _ => None,
    };
    let k = k.filter(|&k: &usize| k < drives.len()).ok_or("This folder isn't there any more.")?;
    Ok((k, String::from(p[p.len() - 1])))
}

/// The address of `path` on drive `d` that lasts.
pub(crate) fn lasting(d: &files::Location, path: &str) -> String {
    format!("{}|{}|{path}", d.name, d.detail)
}

/// File `k` of the folder open in Files: that folder's lasting address, and its name.
pub(crate) fn picked(k: usize) -> Result<(String, String), String> {
    let f = files::file_ref(k, false)?;
    let (_, _, path) = files::here().ok_or("Pick a file first")?;
    let drives = files::drives();
    let d = drives.iter().find(|d| d.source == f.source && d.start == Ok(f.start)).ok_or("That drive isn't there any more.")?;
    Ok((lasting(d, &path.join("/")), f.name))
}

impl Picker {
    /// The list at address `to`.
    pub(crate) fn list(&self, to: &str) -> Result<String, String> {
        let mut l = List { text: String::new(), rows: Vec::new() };
        let r = match to {
            "" => self.recent(&mut l),
            "places" => {
                // (The rows of the list on screen stay.)
                self.places(&mut l);
                return Ok(l.text);
            }
            _ => self.folder(&mut l, to),
        };
        *self.rows.lock() = l.rows;
        r.map(|_| l.text)
    }

    fn places(&self, l: &mut List) {
        files::refresh_drives();
        let drives = files::drives();
        if let Some(k) = home(&drives) {
            let there: Vec<Item> = files::list_at(&drives[k], "").map_or(Vec::new(), |r| r.1);
            let mut names: Vec<String> = Vec::new();
            for f in (self.places)() {
                if !names.iter().any(|n| n.eq_ignore_ascii_case(&f)) {
                    names.push(f);
                }
            }
            for (n, f) in names.iter().enumerate() {
                let mut parts = f.split('/');
                let top = parts.next().unwrap_or(f);
                if (n == 0 && self.always) || there.iter().any(|i| i.dir && i.name.eq_ignore_ascii_case(top)) {
                    l.row("folder", 0, "", parts.last().unwrap_or(top), &format!("{k}|{f}"), None);
                }
            }
        }
        for (k, d) in drives.iter().enumerate().filter(|d| d.1.start.is_ok()) {
            l.row("drive", d.total, &d.detail, &d.name, &format!("{k}|"), None);
        }
    }

    fn folder(&self, l: &mut List, to: &str) -> Result<(), String> {
        let drives = files::drives();
        let (k, path) = resolve(to, &drives)?;
        let (drive, path) = (&drives[k], path.as_str());
        // Its own folder may not have been made yet.
        if self.always && home(&drives) == Some(k) && (self.places)().first().is_some_and(|f| f.eq_ignore_ascii_case(path)) && !files::list_at(drive, "")?.1.iter().any(|i| i.dir && i.name.eq_ignore_ascii_case(path)) {
            return Ok(());
        }
        let (dir, items) = files::list_at(drive, path)?;
        for i in items.iter().filter(|i| i.dir) {
            let sub = if path.is_empty() { i.name.clone() } else { format!("{path}/{}", i.name) };
            l.row("folder", 0, &i.when(), &i.name, &format!("{k}|{sub}"), None);
        }
        for i in items.iter().filter(|i| (self.wanted)(i)) {
            l.file(self.row, k, drive, dir, path, i);
        }
        Ok(())
    }

    /// What the program opened and saved lately, then the newest files of the usual places.
    fn recent(&self, l: &mut List) -> Result<(), String> {
        let drives = files::drives();
        // Folders already read: most files share one or two.
        let mut seen: Vec<(usize, String, u32, Vec<Item>)> = Vec::new();
        let mut read = |k: usize, path: &str| -> Option<(u32, Vec<Item>)> {
            if let Some(s) = seen.iter().find(|s| s.0 == k && s.1.eq_ignore_ascii_case(path)) {
                return Some((s.2, s.3.clone()));
            }
            let (dir, items) = files::list_at(&drives[k], path).ok()?;
            seen.push((k, String::from(path), dir, items.clone()));
            Some((dir, items))
        };
        for line in self.latest() {
            let mut p = line.splitn(3, '|');
            let (Some(name), Some(detail), Some(full)) = (p.next(), p.next(), p.next()) else { continue };
            let Some(k) = drives.iter().position(|d| d.name == name && d.detail == detail && d.start.is_ok()) else { continue };
            let (path, file) = full.rsplit_once('/').unwrap_or(("", full));
            let Some((dir, items)) = read(k, path) else { continue };
            if let Some(i) = items.iter().find(|i| (self.wanted)(i) && i.name.eq_ignore_ascii_case(file)) {
                l.file("recent", k, &drives[k], dir, path, i);
            }
        }
        let Some(k) = home(&drives) else { return Ok(()) };
        let mut found: Vec<(String, u32, Item)> = Vec::new();
        let places = (self.newest)();
        for (n, path) in places.iter().enumerate() {
            if places[..n].contains(path) {
                continue;
            }
            let Some((dir, items)) = read(k, path) else { continue };
            found.extend(items.into_iter().filter(self.wanted).map(|i| (path.clone(), dir, i)));
        }
        found.sort_by(|a, b| (b.2.date, b.2.time).cmp(&(a.2.date, a.2.time)).then_with(|| b.2.name.cmp(&a.2.name)));
        for (path, dir, i) in found.iter().take(60) {
            let listed = l.rows.iter().flatten().any(|r| r.0.parent == *dir && r.0.first == i.first && r.0.name == i.name);
            if !listed {
                l.file(self.row, k, &drives[k], *dir, path, i);
            }
        }
        Ok(())
    }

    /// The file in row `k` of the last list.
    pub(crate) fn row(&self, k: usize) -> Option<FileRef> {
        self.rows.lock().get(k)?.as_ref().map(|r| r.0.clone())
    }

    /// The file used last, as `find` takes it.
    pub(super) fn last(&self) -> Option<String> {
        self.latest().into_iter().next()
    }

    /// The file at `line` of the latest files, if it is there.
    pub(super) fn find(&self, line: &str) -> Option<FileRef> {
        let drives = files::drives();
        let (k, full) = resolve(line, &drives).ok()?;
        let (path, name) = full.rsplit_once('/').unwrap_or(("", &full));
        let (dir, items) = files::list_at(&drives[k], path).ok()?;
        let i = items.into_iter().find(|i| !i.dir && i.name == name)?;
        Some(FileRef { source: drives[k].source, start: drives[k].start.ok()?, name: i.name, dir: false, size: i.size, first: i.first, parent: dir, cut: false })
    }

    /// The program opened row `k`.
    pub(crate) fn opened(&self, k: usize) {
        let line = self.rows.lock().get(k).and_then(|r| r.as_ref().map(|r| r.1.clone()));
        if let Some(line) = line {
            self.remember(line);
        }
    }

    /// The program used the file `path` ("Pictures/Boat.png") of the drive at (source, start).
    pub(super) fn used(&self, source: Source, start: u64, path: &str) {
        if let Some(d) = files::drives().iter().find(|d| d.source == source && d.start == Ok(start)) {
            self.remember(lasting(d, path));
        }
    }

    /// The program was given `f` to edit: by Files (it is in the folder open there), or another
    /// app, from one of the usual places.
    pub(super) fn used_file(&self, f: &FileRef) {
        let drives = files::drives();
        let Some(d) = drives.iter().find(|d| d.source == f.source && d.start == Ok(f.start)) else { return };
        let here = files::here().filter(|h| (h.0, h.1) == (f.source, f.start)).map_or(String::new(), |h| h.2.join("/"));
        let mut places = (self.newest)();
        places.insert(0, here);
        places.push(String::new());
        for path in places.iter().map(String::as_str) {
            let there = files::list_at(d, path).is_ok_and(|(dir, items)| dir == f.parent && items.iter().any(|i| i.name == f.name));
            if there {
                return self.used(f.source, f.start, &if path.is_empty() { f.name.clone() } else { format!("{path}/{}", f.name) });
            }
        }
    }

    fn latest(&self) -> Vec<String> {
        let mut g = self.latest.lock();
        g.get_or_insert_with(|| {
            let b = crate::fat::boot_volume().and_then(|(v, _)| v.read_path(self.file)).ok().flatten().unwrap_or_default();
            crate::oldnames::addresses(String::from_utf8_lossy(&b).into_owned()).lines().filter(|l| !l.is_empty()).take(MOST).map(String::from).collect()
        })
        .clone()
    }

    fn remember(&self, line: String) {
        let mut all = self.latest();
        if all.first() == Some(&line) {
            return;
        }
        all.retain(|l| *l != line);
        all.insert(0, line);
        all.truncate(MOST);
        let mut text = all.join("\n");
        text.push('\n');
        *self.latest.lock() = Some(all);
        if let Err(e) = crate::fat::boot_volume().and_then(|(v, _)| v.write_path(self.file, text.as_bytes())) {
            crate::println!("[{}] {} not saved: {e}", self.word, self.file);
        }
    }

    /// The program's own settings, as it wrote them.
    pub(crate) fn kept(&self) -> String {
        let b = crate::fat::boot_volume().and_then(|(v, _)| v.read_path(self.settings)).ok().flatten().unwrap_or_default();
        crate::oldnames::addresses(String::from_utf8_lossy(&b).into_owned())
    }

    pub(crate) fn keep(&self, t: String) {
        if let Err(e) = crate::fat::boot_volume().and_then(|(v, _)| v.write_path(self.settings, t.as_bytes())) {
            crate::println!("[{}] {} not saved: {e}", self.word, self.settings);
        }
    }
}
