//! Windows paths on the USB stick: folders, long names, searches (FindFirstFile),
//! the current folder, and the rules for what apps may touch.
//!
//! `C:\` is the stick's top folder. The OS's own data there (every `*.BIN` file in the
//! top folder: Bluetooth and Wi-Fi keys, accounts, face data, settings) is off limits to
//! apps, and the `EFI` folder (the OS itself) is read-only.

use super::win32::{Func, arg, fail, set_last_error};
use super::{Frame, read_cstr, read_user, with_process, write_user};
use crate::fat::{self, DirEntry};
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

const ERROR_FILE_NOT_FOUND: u32 = 2;
const ERROR_PATH_NOT_FOUND: u32 = 3;
const ERROR_ACCESS_DENIED: u32 = 5;
const ERROR_INVALID_PARAMETER: u32 = 87;
const ERROR_NO_MORE_FILES: u32 = 18;
const ERROR_ALREADY_EXISTS: u32 = 183;
const ERROR_DIR_NOT_EMPTY: u32 = 145;
const ERROR_INVALID_NAME: u32 = 123;

/// Read a path string (ANSI/UTF-8 or UTF-16) from the app.
pub fn read_path(ptr: u64, wide: bool) -> Option<String> {
    if wide {
        let mut units = Vec::new();
        while units.len() < 1024 {
            let b = read_user(ptr + units.len() as u64 * 2, 2)?;
            let u = u16::from_le_bytes([b[0], b[1]]);
            if u == 0 {
                break;
            }
            units.push(u);
        }
        Some(char::decode_utf16(units).map(|c| c.unwrap_or('?')).collect())
    } else {
        read_cstr(ptr, 1024).map(|b| String::from_utf8_lossy(&b).into_owned())
    }
}

/// A Windows path -> path on the stick from its top folder, components joined by '\'.
/// `C:\a\b`, `\a\b`, `a\b` (from the current folder), `.` and `..` are understood.
/// `writing`: the caller wants to change it (stricter rules).
pub fn stick_path(raw: &str, writing: bool) -> Result<String, u32> {
    let parts = app_parts(raw)?;
    // A setup program an install runs: its own file (to read its packed files) and
    // the folder it installs into (anything, programs and DLLs too).
    if let Some((file, dir)) = super::sandbox::setup() {
        let joined = parts.join("\\");
        if !writing && joined.eq_ignore_ascii_case(&file) {
            return Ok(file);
        }
        let d: Vec<&str> = dir.split('\\').filter(|s| !s.is_empty()).collect();
        if !d.is_empty() && parts.len() >= d.len() && d.iter().zip(&parts).all(|(a, b)| a.eq_ignore_ascii_case(b)) {
            return Ok(joined);
        }
    }
    // An installed program's own folder (\Apps\NAME, and the folder itself):
    // readable as it is, sandbox or not; its programs and DLLs there can't be changed (nothing can plant code in it).
    let own = with_process(|p| p.app_dir.clone()).unwrap_or_default();
    let own: Vec<&str> = own.split('\\').filter(|s| !s.is_empty()).collect();
    if !own.is_empty() && (parts.len() > own.len() || (!writing && parts.len() == own.len())) && own.iter().zip(&parts).all(|(a, b)| a.eq_ignore_ascii_case(b)) {
        let last = parts.last().map(|s| s.to_ascii_lowercase()).unwrap_or_default();
        if writing && (last.ends_with(".exe") || last.ends_with(".dll")) {
            return Err(ERROR_ACCESS_DENIED);
        }
        return Ok(parts.join("\\"));
    }
    // A program's temporary and settings folders (C:\TEMP = Wine's %TEMP%, C:\users =
    // its profile with AppData, C:\ProgramData) are always in its private folder:
    // programs look at them at every start, and asking then held KeePass for two
    // minutes at each start (Surface, 2026-12-20).
    const PRIVATE: [&str; 4] = ["TEMP", "TMP", "users", "ProgramData"];
    if parts.first().is_some_and(|p| PRIVATE.iter().any(|q| p.eq_ignore_ascii_case(q))) {
        if let Some(j) = super::sandbox::jail_quiet() {
            return Ok(j.split('\\').map(String::from).chain(parts).collect::<Vec<_>>().join("\\"));
        }
    }
    // The sandbox: C:\ is the program's own folder unless it may use the whole stick.
    // (Which path made a program ask, the first time.)
    if with_process(|p| p.pid).is_some() && super::sandbox::answers()[1] == 0 {
        crate::cprint!(crate::framebuffer::colors::DIM, "  [sandbox] files question for C:\\{}\n", parts.join("\\"));
        crate::nt::prof::mark("files question");
    }
    let real: Vec<String> = match super::sandbox::jail() {
        Some(j) => {
            ensure_folder(&j);
            j.split('\\').map(String::from).chain(parts).collect()
        }
        None => parts,
    };
    // The OS's own files and folders: keys, accounts and settings (*.BIN in the top
    // folder) are neither read nor changed; the boot files (\EFI) and system files
    // (\ZARUS: our DLLs, firmware) can't be changed, so nothing can plant code that
    // later programs or the next start-up would run.
    if real.len() == 1 && real[0].to_ascii_uppercase().ends_with(".BIN") {
        return Err(ERROR_ACCESS_DENIED);
    }
    if writing && real.first().is_some_and(|f| f.eq_ignore_ascii_case("EFI") || f.eq_ignore_ascii_case(crate::sysfiles::DIR)) {
        return Err(ERROR_ACCESS_DENIED);
    }
    let real = real.join("\\");
    // Ransomware guard: Documents, Pictures, ... only for programs allowed to.
    if writing && !crate::ransom::may_change(&real) {
        return Err(ERROR_ACCESS_DENIED);
    }
    Ok(real)
}

/// A path as the program sees it (C:\ = its root, sandboxed or not), as parts.
fn app_parts(raw: &str) -> Result<Vec<String>, u32> {
    let mut p = raw.trim_start_matches(r"\\?\");
    let absolute;
    if p.len() >= 2 && p.as_bytes()[1] == b':' {
        if !p.as_bytes()[0].eq_ignore_ascii_case(&b'C') {
            return Err(ERROR_PATH_NOT_FOUND);
        }
        p = &p[2..];
        absolute = true;
    } else {
        absolute = p.starts_with(['\\', '/']);
    }
    let mut parts: Vec<String> = if absolute {
        Vec::new()
    } else {
        with_process(|pr| pr.cwd.split('\\').filter(|s| !s.is_empty()).map(String::from).collect()).unwrap_or_default()
    };
    for part in p.split(['\\', '/']) {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop(); // never above C:\ (so never out of the sandbox folder)
            }
            name => {
                if !fat::dirs_valid_name(name) {
                    return Err(ERROR_INVALID_NAME);
                }
                parts.push(String::from(name));
            }
        }
    }
    Ok(parts)
}

/// The path as the program sees it, without C:\ (for its current folder and full paths).
fn app_path(raw: &str) -> Result<String, u32> {
    app_parts(raw).map(|p| p.join("\\"))
}

/// Make the folders of `path` (each level) if they aren't there yet.
pub fn ensure_folder(path: &str) {
    let Ok(v) = volume() else { return };
    let mut at = String::new();
    for part in path.split('\\') {
        let parent = at.clone();
        if !at.is_empty() {
            at.push('\\');
        }
        at.push_str(part);
        match v.lookup(&at) {
            Ok((_, Some(_))) => {}
            Ok((dir, None)) => {
                if v.create_dir_in(dir, part).is_err() {
                    return;
                }
            }
            Err(_) => {
                let _ = parent;
                return;
            }
        }
    }
}

/// The entries of a folder on the stick (path as from `stick_path`; "" = the root,
/// where the OS's own *.BIN files are left out).
pub fn list_folder(path: &str) -> Result<Vec<DirEntry>, u32> {
    let v = volume()?;
    let c = v.dir_cluster(path).map_err(|e| code(&e))?;
    let mut l = v.list_dir(c).map_err(|e| code(&e))?;
    if path.is_empty() {
        l.retain(|e| !e.name.to_ascii_uppercase().ends_with(".BIN"));
    }
    Ok(l)
}

fn volume() -> Result<fat::Volume, u32> {
    fat::stick_volume().map_err(|_| ERROR_PATH_NOT_FOUND)
}

/// Is the disk that programs' files are on a USB stick?
pub fn on_usb() -> bool {
    volume().is_ok_and(|v| v.disk() != crate::disks::SSD)
}

/// Map an error text from the FAT code to a Windows error code.
fn code(e: &str) -> u32 {
    match e {
        "path not found" => ERROR_PATH_NOT_FOUND,
        "already exists" => ERROR_ALREADY_EXISTS,
        "folder isn't empty" => ERROR_DIR_NOT_EMPTY,
        "invalid name" => ERROR_INVALID_NAME,
        "that's a folder" => ERROR_ACCESS_DENIED,
        "the stick is full" | "folder is full" => 112, // ERROR_DISK_FULL
        _ => 29,                                        // ERROR_WRITE_FAULT
    }
}

pub fn read_file(path: &str) -> Result<Option<Vec<u8>>, u32> {
    volume()?.read_path(path).map_err(|e| code(&e))
}

/// Part of a file, read straight into `into` (for files too big to hold whole).
pub fn read_range(path: &str, offset: u64, into: &mut [u8]) -> Result<usize, u32> {
    let v = volume()?;
    match v.lookup(path).map_err(|e| code(&e))? {
        (_, Some(e)) if !e.is_dir => v.read_file_range(e.first, e.size as u64, offset, into).map_err(|e| code(&e)),
        (_, Some(_)) => Err(ERROR_ACCESS_DENIED),
        (_, None) => Err(ERROR_FILE_NOT_FOUND),
    }
}

/// Where a file of `size` bytes is on the disk: the disk, and (place in the file, block,
/// blocks) for each stretch of it.
pub fn extents(path: &str, size: u64) -> Option<(usize, Vec<(u64, u64, u64)>)> {
    let v = volume().ok()?;
    let e = v.lookup(path).ok()?.1.filter(|e| !e.is_dir && e.size as u64 == size)?;
    Some((v.disk(), v.extents(e.first)?))
}

/// The disk's size and free space in bytes. Counting reads the whole FAT, so an answer
/// is used again for ten seconds (Chromium asks before every cache and database).
pub fn space() -> Option<(u64, u64)> {
    static LAST: spin::Mutex<Option<(u64, (u64, u64))>> = spin::Mutex::new(None);
    let now = crate::time::uptime_ms();
    if let Some((at, s)) = x86_64::instructions::interrupts::without_interrupts(|| *LAST.lock()) {
        if now.saturating_sub(at) < 10_000 {
            return Some(s);
        }
    }
    let s = volume().ok()?.space().ok()?;
    x86_64::instructions::interrupts::without_interrupts(|| *LAST.lock() = Some((now, s)));
    Some(s)
}

pub fn write_file(path: &str, data: &[u8]) -> Result<(), u32> {
    volume()?.write_path(path, data).map_err(|e| code(&e))
}

/// Write a file of `len` bytes, asking `fill(from, out)` for its contents a piece at a time.
pub fn write_file_with(path: &str, len: usize, fill: impl Fn(usize, &mut [u8])) -> Result<(), u32> {
    crate::disks::note_save(path, len);
    volume()?.write_path_with(path, len, fill).map_err(|e| code(&e))
}

/// Make a folder (its parent must be there).
pub fn create_dir(path: &str) -> Result<(), u32> {
    let (dir, e) = lookup(path)?;
    if e.is_some() {
        return Err(ERROR_ALREADY_EXISTS);
    }
    let name = path.rsplit('\\').next().unwrap_or("");
    volume()?.create_dir_in(dir, name).map(|_| ()).map_err(|e| code(&e))
}

/// Delete a file or an empty folder.
pub fn delete_path(path: &str) -> Result<(), u32> {
    match lookup(path)?.1 {
        Some(e) => volume()?.delete_entry(&e).map_err(|e| code(&e)),
        None => Err(ERROR_FILE_NOT_FOUND),
    }
}

pub fn lookup(path: &str) -> Result<(u32, Option<DirEntry>), u32> {
    volume()?.lookup(path).map_err(|e| code(&e))
}

// ---- Deleting, folders, moving ---------------------------------------------------------

fn delete_file(f: &mut Frame, wide: bool) -> u64 {
    let Some(raw) = read_path(arg(f, 0), wide) else { return fail(ERROR_INVALID_PARAMETER) };
    let path = match stick_path(&raw, true) {
        Ok(p) => p,
        Err(e) => return fail(e),
    };
    let r = lookup(&path).and_then(|(_, e)| match e {
        Some(e) if !e.is_dir => volume()?.delete_entry(&e).map_err(|e| code(&e)),
        Some(_) => Err(ERROR_ACCESS_DENIED),
        None => Err(ERROR_FILE_NOT_FOUND),
    });
    match r {
        Ok(()) => {
            crate::ransom::removed(&path);
            1
        }
        Err(e) => fail(e),
    }
}

fn delete_file_a(f: &mut Frame) -> u64 {
    delete_file(f, false)
}

fn delete_file_w(f: &mut Frame) -> u64 {
    delete_file(f, true)
}

fn create_directory(f: &mut Frame, wide: bool) -> u64 {
    let Some(raw) = read_path(arg(f, 0), wide) else { return fail(ERROR_INVALID_PARAMETER) };
    let path = match stick_path(&raw, true) {
        Ok(p) if !p.is_empty() => p,
        Ok(_) => return fail(ERROR_ALREADY_EXISTS),
        Err(e) => return fail(e),
    };
    let r = lookup(&path).and_then(|(dir, e)| match e {
        Some(_) => Err(ERROR_ALREADY_EXISTS),
        None => {
            let name = path.rsplit('\\').next().unwrap_or("");
            volume()?.create_dir_in(dir, name).map(|_| ()).map_err(|e| code(&e))
        }
    });
    match r {
        Ok(()) => 1,
        Err(e) => fail(e),
    }
}

fn create_directory_a(f: &mut Frame) -> u64 {
    create_directory(f, false)
}

fn create_directory_w(f: &mut Frame) -> u64 {
    create_directory(f, true)
}

fn remove_directory(f: &mut Frame, wide: bool) -> u64 {
    let Some(raw) = read_path(arg(f, 0), wide) else { return fail(ERROR_INVALID_PARAMETER) };
    let path = match stick_path(&raw, true) {
        Ok(p) if !p.is_empty() => p,
        Ok(_) => return fail(ERROR_ACCESS_DENIED),
        Err(e) => return fail(e),
    };
    let r = lookup(&path).and_then(|(_, e)| match e {
        Some(e) if e.is_dir => volume()?.delete_entry(&e).map_err(|e| code(&e)),
        Some(_) => Err(267), // ERROR_DIRECTORY
        None => Err(ERROR_FILE_NOT_FOUND),
    });
    match r {
        Ok(()) => 1,
        Err(e) => fail(e),
    }
}

fn remove_directory_a(f: &mut Frame) -> u64 {
    remove_directory(f, false)
}

fn remove_directory_w(f: &mut Frame) -> u64 {
    remove_directory(f, true)
}

/// MoveFileEx(from, to, flags): flag 1 = replace an existing file.
fn move_file(f: &mut Frame, wide: bool, flags: u32) -> u64 {
    let (Some(from), Some(to)) = (read_path(arg(f, 0), wide), read_path(arg(f, 1), wide)) else {
        return fail(ERROR_INVALID_PARAMETER);
    };
    let (from, to) = match (stick_path(&from, true), stick_path(&to, true)) {
        (Ok(a), Ok(b)) if !a.is_empty() && !b.is_empty() => (a, b),
        (Err(e), _) | (_, Err(e)) => return fail(e),
        _ => return fail(ERROR_ACCESS_DENIED),
    };
    match rename_path(&from, &to, flags & 1 != 0) {
        Ok(()) => {
            crate::ransom::renamed(&from, &to);
            1
        }
        Err(e) => fail(e),
    }
}

/// Rename or move `from` to `to` (both stick paths); `replace` an existing file there.
pub fn rename_path(from: &str, to: &str, replace: bool) -> Result<(), u32> {
    let v = volume()?;
    let (_, src) = v.lookup(from).map_err(|e| code(&e))?;
    let src = src.ok_or(ERROR_FILE_NOT_FOUND)?;
    let (to_dir, existing) = v.lookup(to).map_err(|e| code(&e))?;
    if let Some(t) = existing {
        if !replace || t.is_dir {
            return Err(ERROR_ALREADY_EXISTS);
        }
        v.delete_entry(&t).map_err(|e| code(&e))?;
    }
    let name = to.rsplit('\\').next().unwrap_or("");
    // Look the source up again: keep the entry positions fresh after a delete.
    let (_, src2) = v.lookup(from).map_err(|e| code(&e))?;
    v.rename_entry(&src2.unwrap_or(src), to_dir, name).map_err(|e| code(&e))
}

fn move_file_a(f: &mut Frame) -> u64 {
    move_file(f, false, 0)
}

fn move_file_w(f: &mut Frame) -> u64 {
    move_file(f, true, 0)
}

fn move_file_ex_a(f: &mut Frame) -> u64 {
    let flags = arg(f, 2) as u32;
    move_file(f, false, flags)
}

fn move_file_ex_w(f: &mut Frame) -> u64 {
    let flags = arg(f, 2) as u32;
    move_file(f, true, flags)
}

fn attributes(raw: &str) -> Result<u32, u32> {
    let path = stick_path(raw, false)?;
    if path.is_empty() {
        return Ok(0x10);
    }
    match lookup(&path)? {
        (_, Some(e)) => Ok(if e.is_dir { 0x10 } else { 0x20 }),
        (_, None) => Err(ERROR_FILE_NOT_FOUND),
    }
}

fn get_file_attributes(f: &mut Frame, wide: bool) -> u64 {
    let Some(raw) = read_path(arg(f, 0), wide) else { return fail(ERROR_INVALID_PARAMETER) | 0xFFFF_FFFF };
    match attributes(&raw) {
        Ok(a) => a as u64,
        Err(e) => fail(e) | 0xFFFF_FFFF, // INVALID_FILE_ATTRIBUTES
    }
}

fn get_file_attributes_a(f: &mut Frame) -> u64 {
    get_file_attributes(f, false)
}

fn get_file_attributes_w(f: &mut Frame) -> u64 {
    get_file_attributes(f, true)
}

// ---- Searching folders (FindFirstFile / FindNextFile) ------------------------------------

/// Does `name` match a pattern with * and ? (case-insensitive)?
fn matches(pattern: &[char], name: &[char]) -> bool {
    match (pattern.first(), name.first()) {
        (None, None) => true,
        (Some('*'), _) => matches(&pattern[1..], name) || (!name.is_empty() && matches(pattern, &name[1..])),
        (Some('?'), Some(_)) => matches(&pattern[1..], &name[1..]),
        (Some(p), Some(n)) => p.to_lowercase().eq(n.to_lowercase()) && matches(&pattern[1..], &name[1..]),
        _ => false,
    }
}

pub fn wildcard(pattern: &str, name: &str) -> bool {
    // "*.*" matches names without a dot too, as on Windows.
    if pattern == "*.*" || pattern == "*" {
        return true;
    }
    let p: Vec<char> = pattern.chars().collect();
    let n: Vec<char> = name.chars().collect();
    matches(&p, &n)
}

/// WIN32_FIND_DATAA (320 bytes) or WIN32_FIND_DATAW (592 bytes) for an entry.
fn find_data(e: &DirEntry, wide: bool) -> Vec<u8> {
    let mut d = alloc::vec![0u8; if wide { 592 } else { 320 }];
    let attr: u32 = if e.is_dir { 0x10 } else { 0x20 };
    d[0..4].copy_from_slice(&attr.to_le_bytes());
    d[32..36].copy_from_slice(&e.size.to_le_bytes()); // nFileSizeLow (High stays 0)
    if wide {
        let units: Vec<u8> = e.name.encode_utf16().take(259).flat_map(|u| u.to_le_bytes()).collect();
        d[44..44 + units.len()].copy_from_slice(&units);
    } else {
        let b = e.name.as_bytes();
        let n = b.len().min(259);
        d[44..44 + n].copy_from_slice(&b[..n]);
    }
    d
}

fn find_first(f: &mut Frame, wide: bool) -> u64 {
    const INVALID: u64 = u64::MAX;
    let (pattern_ptr, out) = (arg(f, 0), arg(f, 1));
    let Some(raw) = read_path(pattern_ptr, wide) else {
        set_last_error(ERROR_INVALID_PARAMETER);
        return INVALID;
    };
    // Split "dir\pattern".
    let (dir_raw, pattern) = match raw.rfind(['\\', '/']) {
        Some(i) => (&raw[..i + 1], &raw[i + 1..]),
        None if raw.len() >= 2 && raw.as_bytes()[1] == b':' => (&raw[..2], &raw[2..]),
        None => ("", raw.as_str()),
    };
    let dir_path = match stick_path(if dir_raw.is_empty() { "." } else { dir_raw }, false) {
        Ok(p) => p,
        Err(e) => {
            set_last_error(e);
            return INVALID;
        }
    };
    let listing = volume().and_then(|v| {
        let c = v.dir_cluster(&dir_path).map_err(|e| code(&e))?;
        v.list_dir(c).map_err(|e| code(&e))
    });
    let mut found: Vec<DirEntry> = match listing {
        Ok(l) => l.into_iter().filter(|e| wildcard(pattern, &e.name)).collect(),
        Err(e) => {
            set_last_error(e);
            return INVALID;
        }
    };
    // Hide the OS's own files in the top folder.
    if dir_path.is_empty() {
        found.retain(|e| !e.name.to_ascii_uppercase().ends_with(".BIN"));
    }
    if found.is_empty() {
        set_last_error(ERROR_FILE_NOT_FOUND);
        return INVALID;
    }
    let first = found.remove(0);
    if !write_user(out, &find_data(&first, wide)) {
        set_last_error(ERROR_INVALID_PARAMETER);
        return INVALID;
    }
    with_process(|p| {
        let h = p.next_handle;
        p.next_handle += 4;
        p.finds.insert(h, found);
        h
    })
    .unwrap_or(INVALID)
}

fn find_next(f: &mut Frame, wide: bool) -> u64 {
    let (h, out) = (arg(f, 0), arg(f, 1));
    let next = with_process(|p| p.finds.get_mut(&h).map(|l| if l.is_empty() { None } else { Some(l.remove(0)) })).flatten();
    match next {
        None => fail(6), // ERROR_INVALID_HANDLE
        Some(None) => fail(ERROR_NO_MORE_FILES),
        Some(Some(e)) => {
            if write_user(out, &find_data(&e, wide)) { 1 } else { fail(ERROR_INVALID_PARAMETER) }
        }
    }
}

pub fn close_find(h: u64) -> bool {
    with_process(|p| p.finds.remove(&h).is_some()).unwrap_or(false)
}

fn find_close(f: &mut Frame) -> u64 {
    if close_find(arg(f, 0)) { 1 } else { fail(6) }
}

fn find_first_a(f: &mut Frame) -> u64 {
    find_first(f, false)
}
fn find_first_w(f: &mut Frame) -> u64 {
    find_first(f, true)
}
/// FindFirstFileEx(name, level, data, ...): same as FindFirstFile for our purposes.
fn find_first_ex_a(f: &mut Frame) -> u64 {
    f.rdx = f.r8;
    find_first(f, false)
}
fn find_first_ex_w(f: &mut Frame) -> u64 {
    f.rdx = f.r8;
    find_first(f, true)
}
fn find_next_a(f: &mut Frame) -> u64 {
    find_next(f, false)
}
fn find_next_w(f: &mut Frame) -> u64 {
    find_next(f, true)
}

// ---- Current folder and full paths --------------------------------------------------------

fn windows_path(stick: &str) -> String {
    format!("C:\\{stick}")
}

/// Copy a string result into an app buffer of `size` characters, Windows style: the
/// length without the terminator if it fits, else the size needed (with terminator).
fn give_string(s: &str, buf: u64, size: u64, wide: bool) -> u64 {
    let (bytes, chars): (Vec<u8>, u64) = if wide {
        let u: Vec<u16> = s.encode_utf16().collect();
        (u.iter().flat_map(|c| c.to_le_bytes()).chain([0, 0]).collect(), u.len() as u64)
    } else {
        (s.bytes().chain([0]).collect(), s.len() as u64)
    };
    if size < chars + 1 {
        return chars + 1;
    }
    if write_user(buf, &bytes) { chars } else { fail(ERROR_INVALID_PARAMETER) }
}

fn get_current_directory(f: &mut Frame, wide: bool) -> u64 {
    let (size, buf) = (arg(f, 0) as u32 as u64, arg(f, 1));
    let cwd = with_process(|p| p.cwd.clone()).unwrap_or_default();
    give_string(&windows_path(&cwd), buf, size, wide)
}

fn get_current_directory_a(f: &mut Frame) -> u64 {
    get_current_directory(f, false)
}
fn get_current_directory_w(f: &mut Frame) -> u64 {
    get_current_directory(f, true)
}

fn set_current_directory(f: &mut Frame, wide: bool) -> u64 {
    let Some(raw) = read_path(arg(f, 0), wide) else { return fail(ERROR_INVALID_PARAMETER) };
    let path = match app_path(&raw) {
        Ok(p) => p,
        Err(e) => return fail(e),
    };
    match attributes(&windows_path(&path)) {
        Ok(a) if a & 0x10 != 0 => {
            with_process(|p| p.cwd = path);
            1
        }
        Ok(_) => fail(267), // ERROR_DIRECTORY
        Err(e) => fail(e),
    }
}

fn set_current_directory_a(f: &mut Frame) -> u64 {
    set_current_directory(f, false)
}
fn set_current_directory_w(f: &mut Frame) -> u64 {
    set_current_directory(f, true)
}

/// GetFullPathName(name, size, buf, *file part)
fn get_full_path_name(f: &mut Frame, wide: bool) -> u64 {
    let (size, buf, part) = (arg(f, 1) as u32 as u64, arg(f, 2), arg(f, 3));
    let Some(raw) = read_path(arg(f, 0), wide) else { return fail(ERROR_INVALID_PARAMETER) };
    let full = match app_path(&raw) {
        Ok(p) => windows_path(&p),
        Err(e) => return fail(e),
    };
    let n = give_string(&full, buf, size, wide);
    if part != 0 && n <= size && n != 0 {
        // Pointer to the last component inside `buf`.
        let last = full.rfind('\\').map(|i| i + 1).unwrap_or(0);
        let offset = if wide { full[..last].encode_utf16().count() as u64 * 2 } else { last as u64 };
        super::write_u64(part, buf + offset);
    }
    n
}

fn get_full_path_name_a(f: &mut Frame) -> u64 {
    get_full_path_name(f, false)
}
fn get_full_path_name_w(f: &mut Frame) -> u64 {
    get_full_path_name(f, true)
}

fn get_temp_path(f: &mut Frame, wide: bool) -> u64 {
    let (size, buf) = (arg(f, 0) as u32 as u64, arg(f, 1));
    // Make sure C:\Temp exists (in the program's own folder when sandboxed).
    if let Ok(t) = stick_path("C:\\Temp", true) {
        ensure_folder(&t);
    }
    give_string("C:\\Temp\\", buf, size, wide)
}

fn get_temp_path_a(f: &mut Frame) -> u64 {
    get_temp_path(f, false)
}
fn get_temp_path_w(f: &mut Frame) -> u64 {
    get_temp_path(f, true)
}

pub static FUNCS: &[(&str, Func)] = &[
    ("DeleteFileA", delete_file_a),
    ("DeleteFileW", delete_file_w),
    ("CreateDirectoryA", create_directory_a),
    ("CreateDirectoryW", create_directory_w),
    ("RemoveDirectoryA", remove_directory_a),
    ("RemoveDirectoryW", remove_directory_w),
    ("MoveFileA", move_file_a),
    ("MoveFileW", move_file_w),
    ("MoveFileExA", move_file_ex_a),
    ("MoveFileExW", move_file_ex_w),
    ("GetFileAttributesA", get_file_attributes_a),
    ("GetFileAttributesW", get_file_attributes_w),
    ("FindFirstFileA", find_first_a),
    ("FindFirstFileW", find_first_w),
    ("FindFirstFileExA", find_first_ex_a),
    ("FindFirstFileExW", find_first_ex_w),
    ("FindNextFileA", find_next_a),
    ("FindNextFileW", find_next_w),
    ("FindClose", find_close),
    ("GetCurrentDirectoryA", get_current_directory_a),
    ("GetCurrentDirectoryW", get_current_directory_w),
    ("SetCurrentDirectoryA", set_current_directory_a),
    ("SetCurrentDirectoryW", set_current_directory_w),
    ("GetFullPathNameA", get_full_path_name_a),
    ("GetFullPathNameW", get_full_path_name_w),
    ("GetTempPathA", get_temp_path_a),
    ("GetTempPathW", get_temp_path_w),
];
