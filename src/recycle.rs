//! The Recycle Bin: Delete in Files moves an item into a hidden folder in the
//! stick's top folder ("Zarus Bin"), and a line in its index remembers where it
//! came from, so Restore can put it back. Empty Bin and Shift+Delete delete for good
//! and free the space.
//!
//! Items in the bin are named B0001, B0002, ... (their real names are in the index),
//! so two deleted files with the same name never clash. Index lines:
//! `id <TAB> fat date <TAB> fat time <TAB> 0|1 folder <TAB> bytes <TAB> path`,
//! path = original folder names and the name, joined with '/'.

use crate::fat::{DirEntry, Volume};
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use spin::Mutex;

pub const BIN: &str = "Zarus Bin";
const INDEX: &str = "index.txt";

/// One item in the bin.
#[derive(Clone)]
pub struct BinItem {
    pub id: String,
    pub name: String,
    /// Original folder, as names from the top folder ("" = top folder).
    pub folder: Vec<String>,
    pub dir: bool,
    pub size: u64,
    /// When it was deleted (FAT date and time).
    pub date: u16,
    pub time: u16,
}

/// Saving the index from two threads at once would lose a line.
static LOCK: Mutex<()> = Mutex::new(());
/// The last Delete (volume start, ids: several after Select All), for Undo (Ctrl+Z).
static LAST: Mutex<Option<(usize, u64, Vec<String>)>> = Mutex::new(None);

/// Files in the stick's top folder that the system needs: never deleted.
pub fn protected(folder: &[String], name: &str) -> bool {
    if !folder.is_empty() {
        return false;
    }
    let up = name.to_ascii_uppercase();
    matches!(up.as_str(), "EFI" | "SETTINGS.BIN" | "ACCOUNTS.BIN" | "BTKEYS.BIN" | "WIFIKEYS.BIN" | "DESKTOP.BIN" | "REGISTRY.BIN" | "CAMERA.BIN" | "CAMLEARN.BIN" | "PRIVACY.BIN" | "ZARUS" | "SWAP.BIN" | "FAVPICS.TXT" | "ZARUS PRIVATE")
        || (up.starts_with("FACE") && up.ends_with(".BIN"))
        || name.eq_ignore_ascii_case(BIN)
}

/// The bin folder (made, hidden, on first use).
fn bin_dir(v: &Volume, make: bool) -> Result<Option<u32>, String> {
    crate::oldnames::folders(v)?;
    let top = v.folder(0);
    if let Some(e) = v.find_name(top, BIN)? {
        return Ok(Some(v.folder(e.first)));
    }
    if !make {
        return Ok(None);
    }
    let e = v.create_dir_in(top, BIN)?;
    v.set_attr(&e, 0x10 | 0x02 | 0x04)?; // folder, hidden, system
    Ok(Some(v.folder(e.first)))
}

fn read_index(v: &Volume, bin: u32) -> Result<Vec<BinItem>, String> {
    let Some(e) = v.find_name(bin, INDEX)? else { return Ok(Vec::new()) };
    let data = v.read_file(&e.entry())?;
    let text = String::from_utf8_lossy(&data);
    let mut out = Vec::new();
    for line in text.lines() {
        let f: Vec<&str> = line.split('\t').collect();
        if f.len() < 6 {
            continue;
        }
        let mut path: Vec<String> = f[5].split('/').filter(|p| !p.is_empty()).map(String::from).collect();
        let Some(name) = path.pop() else { continue };
        out.push(BinItem {
            id: String::from(f[0]),
            name,
            folder: path,
            dir: f[3] == "1",
            size: f[4].parse().unwrap_or(0),
            date: f[1].parse().unwrap_or(0),
            time: f[2].parse().unwrap_or(0),
        });
    }
    // Only items still there (a PC may have tidied the folder).
    let there = v.list_dir(bin)?;
    out.retain(|it| there.iter().any(|e| e.name.eq_ignore_ascii_case(&it.id)));
    Ok(out)
}

fn write_index(v: &Volume, bin: u32, items: &[BinItem]) -> Result<(), String> {
    let mut text = String::new();
    for it in items {
        let mut path = it.folder.join("/");
        if !path.is_empty() {
            path.push('/');
        }
        path.push_str(&it.name);
        text.push_str(&format!("{}\t{}\t{}\t{}\t{}\t{}\n", it.id, it.date, it.time, if it.dir { 1 } else { 0 }, it.size, path));
    }
    let e = match v.find_name(bin, INDEX)? {
        Some(e) => e,
        None => v.create_file_in(bin, INDEX)?,
    };
    v.replace(&e.entry(), text.as_bytes(), |_| {})
}

/// Bytes in a file or folder (everything inside).
fn tree_size(v: &Volume, e: &DirEntry, depth: usize) -> u64 {
    if !e.is_dir {
        return e.size as u64;
    }
    if depth > 32 || e.first < 2 {
        return 0;
    }
    v.list_dir(e.first).map_or(0, |l| l.iter().map(|i| tree_size(v, i, depth + 1)).sum())
}

/// The folder at `path` (names from the top), made if `make` and missing.
fn folder_at(v: &Volume, path: &[String], make: bool) -> Result<Option<u32>, String> {
    let mut dir = v.folder(0);
    for name in path {
        dir = match v.find_name(dir, name)? {
            Some(e) if e.is_dir => v.folder(e.first),
            Some(_) => return Err(format!("\"{name}\" is a file")),
            None if make => v.folder(v.create_dir_in(dir, name)?.first),
            None => return Ok(None),
        };
    }
    Ok(Some(dir))
}

/// Move `name` in folder `folder` (names from the top) of the stick volume into the bin.
pub fn delete(disk: usize, start: u64, folder: &[String], name: &str) -> Result<(), String> {
    if protected(folder, name) {
        return Err(format!("\"{name}\" is needed by Zarus OS and can't be deleted"));
    }
    let _one = LOCK.lock();
    let v = Volume::open_at(disk, start)?;
    let dir = folder_at(&v, folder, false)?.ok_or("folder not found")?;
    let e = v.find_name(dir, name)?.ok_or_else(|| format!("\"{name}\" isn't there any more"))?;
    let bin = bin_dir(&v, true)?.ok_or("no bin")?;
    let mut items = read_index(&v, bin)?;
    let used: Vec<String> = v.list_dir(bin)?.into_iter().map(|e| e.name.to_ascii_uppercase()).collect();
    let id = (1..100_000).map(|n| format!("B{n:04}")).find(|id| !used.contains(id)).ok_or("the bin is full")?;
    let size = tree_size(&v, &e, 0);
    v.rename_entry(&e, bin, &id)?;
    let (date, time) = crate::fat::now_fat();
    items.push(BinItem { id: id.clone(), name: e.name.clone(), folder: folder.to_vec(), dir: e.is_dir, size, date, time });
    write_index(&v, bin, &items)?;
    *LAST.lock() = Some((disk, start, alloc::vec![id]));
    Ok(())
}

/// Delete several items of one folder to the bin; Undo brings them all back.
pub fn delete_many(disk: usize, start: u64, folder: &[String], names: &[String]) -> Result<(), String> {
    let list: Vec<(Vec<String>, String)> = names.iter().map(|n| (folder.to_vec(), n.clone())).collect();
    delete_list(disk, start, &list)
}

/// `delete_many` for items (folder, name) of any folders.
pub fn delete_list(disk: usize, start: u64, list: &[(Vec<String>, String)]) -> Result<(), String> {
    let mut ids = Vec::new();
    let mut result = Ok(());
    for (folder, name) in list {
        if let Err(e) = delete(disk, start, folder, name) {
            result = Err(e);
            break;
        }
        if let Some((_, _, mut id)) = LAST.lock().take() {
            ids.append(&mut id);
        }
    }
    if !ids.is_empty() {
        *LAST.lock() = Some((disk, start, ids));
    }
    result
}

/// Delete for good (Shift+Delete): no bin, the space is freed. Returns files deleted.
pub fn delete_forever(disk: usize, start: u64, folder: &[String], name: &str) -> Result<usize, String> {
    if protected(folder, name) {
        return Err(format!("\"{name}\" is needed by Zarus OS and can't be deleted"));
    }
    let v = Volume::open_at(disk, start)?;
    let dir = folder_at(&v, folder, false)?.ok_or("folder not found")?;
    let e = v.find_name(dir, name)?.ok_or_else(|| format!("\"{name}\" isn't there any more"))?;
    v.delete_tree(&e)
}

/// What the bin holds, newest first.
pub fn list(disk: usize, start: u64) -> Result<Vec<BinItem>, String> {
    let v = Volume::open_at(disk, start)?;
    let Some(bin) = bin_dir(&v, false)? else { return Ok(Vec::new()) };
    let mut items = read_index(&v, bin)?;
    items.reverse();
    for it in &mut items {
        it.name = shown(&it.name); // (the index keeps the real one, for Restore)
    }
    Ok(items)
}

/// A plain 8.3 name ("SHOT0012.PNG") in lower case, as Files shows it; long names as they are.
fn shown(name: &str) -> String {
    let short = name.len() <= 12 && !name.bytes().any(|b| b.is_ascii_lowercase() || b == b' ');
    if short { name.to_ascii_lowercase() } else { String::from(name) }
}

/// A name not used in `dir`: "name", then "name (2)", ... (as Windows restores).
fn free_name(v: &Volume, dir: u32, name: &str) -> Result<String, String> {
    if v.find_name(dir, name)?.is_none() {
        return Ok(String::from(name));
    }
    let (base, ext) = match name.rsplit_once('.') {
        Some((b, e)) if !b.is_empty() => (b, format!(".{e}")),
        _ => (name, String::new()),
    };
    (2..1000).map(|n| format!("{base} ({n}){ext}")).find(|c| v.find_name(dir, c).ok().flatten().is_none()).ok_or_else(|| String::from("too many with that name"))
}

/// Put item `id` back where it was (its folder is made again if it's gone).
/// Returns the name it got.
pub fn restore(disk: usize, start: u64, id: &str) -> Result<String, String> {
    let _one = LOCK.lock();
    let v = Volume::open_at(disk, start)?;
    let bin = bin_dir(&v, false)?.ok_or("the bin is empty")?;
    let mut items = read_index(&v, bin)?;
    let k = items.iter().position(|i| i.id == id).ok_or("not in the bin")?;
    let it = items[k].clone();
    let e = v.find_name(bin, &it.id)?.ok_or("not in the bin")?;
    let dir = folder_at(&v, &it.folder, true)?.ok_or("folder not found")?;
    let name = free_name(&v, dir, &it.name)?;
    v.rename_entry(&e, dir, &name)?;
    items.remove(k);
    write_index(&v, bin, &items)?;
    Ok(shown(&name))
}

/// Delete item `id` (or every item, with None) from the bin for good.
pub fn purge(disk: usize, start: u64, id: Option<&str>) -> Result<usize, String> {
    let _one = LOCK.lock();
    let v = Volume::open_at(disk, start)?;
    let Some(bin) = bin_dir(&v, false)? else { return Ok(0) };
    let mut items = read_index(&v, bin)?;
    let mut n = 0;
    for e in v.list_dir(bin)? {
        if e.name.eq_ignore_ascii_case(INDEX) {
            continue;
        }
        if id.is_none_or(|id| e.name.eq_ignore_ascii_case(id)) {
            n += v.delete_tree(&e)?;
        }
    }
    items.retain(|i| id.is_some_and(|id| i.id != id));
    write_index(&v, bin, &items)?;
    Ok(n)
}

/// Is there a Delete to undo?
pub fn can_undo() -> bool {
    LAST.lock().is_some()
}

/// Undo the last Delete (Ctrl+Z): restore it. Returns what to tell ("Restored ...").
pub fn undo() -> Result<String, String> {
    let (disk, start, ids) = LAST.lock().take().ok_or("Nothing to undo")?;
    let mut last = String::new();
    for id in &ids {
        last = restore(disk, start, id)?;
    }
    Ok(if ids.len() == 1 { format!("Restored \"{last}\"") } else { format!("Restored {} items", ids.len()) })
}

/// Shell: `bin` (list), `bin del PATH`, `bin kill PATH` (for good), `bin restore ID`,
/// `bin purge ID`, `bin empty`, `bin undo`. PATH from the stick's top folder, '/'.
pub fn command(rest: &str) {
    let rest = rest.trim();
    let (word, arg) = rest.split_once(' ').map_or((rest, ""), |(a, b)| (a, b.trim()));
    let Some((disk, start)) = crate::files::stick() else {
        crate::println!("bin: no USB stick");
        return;
    };
    let split = |p: &str| -> (Vec<String>, String) {
        let mut parts: Vec<String> = p.split('/').filter(|x| !x.is_empty()).map(String::from).collect();
        let name = parts.pop().unwrap_or_default();
        (parts, name)
    };
    let r: Result<String, String> = match word {
        "" | "list" => list(disk, start).map(|items| {
            let mut s = format!("{} item(s) in the bin", items.len());
            for i in items {
                s.push_str(&format!("\n  {}  {}{}  from /{}  {} bytes", i.id, i.name, if i.dir { "/" } else { "" }, i.folder.join("/"), i.size));
            }
            s
        }),
        "del" => {
            let (f, n) = split(arg);
            delete(disk, start, &f, &n).map(|_| format!("moved \"{n}\" to the bin"))
        }
        "kill" => {
            let (f, n) = split(arg);
            delete_forever(disk, start, &f, &n).map(|k| format!("deleted for good ({k} files)"))
        }
        "restore" => restore(disk, start, arg).map(|n| format!("restored as \"{n}\"")),
        "purge" => purge(disk, start, Some(arg)).map(|k| format!("{k} files deleted")),
        "empty" => purge(disk, start, None).map(|k| format!("bin emptied, {k} files deleted")),
        "undo" => undo(),
        _ => Ok(String::from("bin [list | del PATH | kill PATH | restore ID | purge ID | empty | undo]")),
    };
    match r {
        Ok(s) => crate::println!("{s}"),
        Err(e) => crate::println!("bin: {e}"),
    }
    crate::desktop::files_changed();
}
