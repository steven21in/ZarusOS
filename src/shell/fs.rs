//! The Terminal's view of the disk: paths with `/` from the top folder of the disk
//! Zarus OS started from (the SSD partition or the stick), relative to the folder
//! `cd` went to. Names ignore upper and lower case, as FAT32 does. Files Zarus OS
//! itself needs can be read but not changed.

use crate::fat::{DirEntry, Volume};
use alloc::string::String;
use alloc::vec::Vec;
use alloc::{format, vec};
use spin::Mutex;

/// The folder commands work in, as names from the top folder.
static CWD: Mutex<Vec<String>> = Mutex::new(Vec::new());

pub fn cwd() -> Vec<String> {
    CWD.lock().clone()
}

pub fn set_cwd(p: Vec<String>) {
    *CWD.lock() = p;
}

pub fn show(p: &[String]) -> String {
    format!("/{}", p.join("/"))
}

/// `text` as names from the top folder: `..`, `.`, `~` and `C:\` understood.
pub fn resolve(text: &str) -> Vec<String> {
    let t = text.replace('\\', "/");
    let t = match t.get(..2) {
        Some(d) if d.eq_ignore_ascii_case("c:") => format!("/{}", &t[2..]),
        _ => t,
    };
    let from_top = t.starts_with('/') || t == "~" || t.starts_with("~/");
    let mut out = if from_top { Vec::new() } else { cwd() };
    for part in t.trim_start_matches('~').split('/') {
        match part {
            "" | "." => {}
            ".." => {
                out.pop();
            }
            p => out.push(String::from(p)),
        }
    }
    out
}

pub fn volume() -> Result<Volume, String> {
    crate::fat::stick_volume()
}

/// What a path names.
pub enum Found {
    /// A folder: its first cluster, and its entry (none for the top folder).
    Folder(u32, Option<DirEntry>),
    File(DirEntry),
}

/// Look `p` up. The error is what Linux would say.
pub fn find(v: &Volume, p: &[String]) -> Result<Found, String> {
    if p.is_empty() {
        return Ok(Found::Folder(v.folder(0), None));
    }
    match v.lookup(&p.join("/")) {
        Ok((_, Some(e))) if e.is_dir => Ok(Found::Folder(v.folder(e.first), Some(e))),
        Ok((_, Some(e))) => Ok(Found::File(e)),
        Ok((_, None)) => Err(String::from("No such file or directory")),
        Err(e) if e == "path not found" => Err(String::from("No such file or directory")),
        Err(e) => Err(e),
    }
}

pub fn list(v: &Volume, folder: u32) -> Result<Vec<DirEntry>, String> {
    let mut l = v.list_dir(folder)?;
    l.sort_by_key(|e| e.name.to_lowercase());
    Ok(l)
}

/// Hidden: a dot in front, as on Linux, or the disk's own hidden mark.
pub fn hidden(e: &DirEntry) -> bool {
    e.name.starts_with('.') || e.attr & 0x02 != 0
}

/// The most a command reads into memory at once: a part of what is free, so a huge file
/// is refused instead of using up the kernel's memory.
fn read_limit() -> u64 {
    crate::memory::heap::HEAP_SIZE.saturating_sub(crate::memory::heap::used()) / 3
}

pub fn read(p: &[String]) -> Result<Vec<u8>, String> {
    let v = volume()?;
    match find(&v, p)? {
        Found::Folder(..) => Err(String::from("Is a directory")),
        Found::File(e) => read_entry(&v, &e),
    }
}

pub fn read_entry(v: &Volume, e: &DirEntry) -> Result<Vec<u8>, String> {
    if e.size as u64 > read_limit() {
        return Err(format!("File too large for the Terminal ({})", crate::files::size_text(e.size as u64)));
    }
    v.read_file(&e.entry())
}

/// May `p` be written, moved or deleted?
pub fn may_change(p: &[String]) -> Result<(), String> {
    match p.first() {
        None => Err(String::from("The top folder can't be changed")),
        Some(top) => {
            // By its real name too: FAT32 also finds a file by its short one (LAZARU~1).
            let real = volume().and_then(|v| v.find_name(v.folder(0), top)).ok().flatten().map(|e| e.name);
            if crate::recycle::protected(&[], top) || real.is_some_and(|n| crate::recycle::protected(&[], &n)) {
                return Err(String::from("Permission denied (Zarus OS needs it)"));
            }
            Ok(())
        }
    }
}

/// The folder that holds `p` (its cluster) and the last name.
pub fn parent<'a>(v: &Volume, p: &'a [String]) -> Result<(u32, &'a str), String> {
    let (name, folder) = p.split_last().ok_or_else(|| String::from("The top folder can't be changed"))?;
    match find(v, folder)? {
        Found::Folder(c, _) => Ok((c, name)),
        Found::File(_) => Err(String::from("Not a directory")),
    }
}

/// Write file `p` (made if it isn't there).
pub fn write(p: &[String], data: &[u8]) -> Result<(), String> {
    may_change(p)?;
    let v = volume()?;
    let (_, name) = parent(&v, p)?;
    if !crate::fat::dirs_valid_name(name) {
        return Err(String::from("This name isn't possible"));
    }
    if let Ok(Found::Folder(..)) = find(&v, p) {
        return Err(String::from("Is a directory"));
    }
    v.write_path(&p.join("/"), data)
}

/// Every path a pattern word names, sorted; None if nothing matches.
pub fn glob(pattern: &[(char, bool)]) -> Option<Vec<String>> {
    use super::parse::{is_pattern, matches};
    let v = volume().ok()?;
    let from_top = pattern.first().is_some_and(|c| c.0 == '/');
    // (text so far, names from the top)
    let mut at: Vec<(String, Vec<String>)> = vec![if from_top { (String::from("/"), Vec::new()) } else { (String::new(), cwd()) }];
    let parts: Vec<&[(char, bool)]> = pattern.split(|c| c.0 == '/').filter(|p| !p.is_empty()).collect();
    for (k, part) in parts.iter().enumerate() {
        let last = k + 1 == parts.len();
        let end = if last { "" } else { "/" };
        let plain: String = part.iter().map(|c| c.0).collect();
        let mut next = Vec::new();
        for (text, path) in at {
            if !is_pattern(part) {
                next.push((format!("{text}{plain}{end}"), resolve_in(&path, &plain)));
                continue;
            }
            let Ok(Found::Folder(c, _)) = find(&v, &path) else { continue };
            for e in list(&v, c).unwrap_or_default() {
                let name: Vec<char> = e.name.chars().collect();
                if (last || e.is_dir) && (!hidden(&e) || part[0].0 == '.') && matches(part, &name) {
                    let mut p = path.clone();
                    p.push(e.name.clone());
                    next.push((format!("{text}{}{end}", e.name), p));
                }
            }
        }
        at = next;
    }
    let out: Vec<String> = at.into_iter().filter(|(_, p)| find(&v, p).is_ok()).map(|a| a.0).collect();
    (!out.is_empty()).then_some(out)
}

fn resolve_in(folder: &[String], name: &str) -> Vec<String> {
    let mut p = folder.to_vec();
    match name {
        "." => {}
        ".." => {
            p.pop();
        }
        n => p.push(String::from(n)),
    }
    p
}

/// Files shows this disk too: let it look again.
pub fn changed() {
    crate::sched::spawn(|| {
        crate::files::refresh_here();
        crate::desktop::files_changed();
    });
}
