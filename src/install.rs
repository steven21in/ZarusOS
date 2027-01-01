//! Installing Windows programs: a .zip (portable apps) or .msix / .appx package is
//! unpacked into \Apps\NAME on the stick and listed in APPS.BIN (top folder; programs
//! can't read or change *.BIN files there).
//!
//! An installed program runs in the sandbox as any other, and may also read its own
//! folder (user/files.rs) but not change its .exe / .dll files there.
//!
//! The install record: APPS.BIN keeps, under each program's line, everything its
//! installation added: each folder and file unpacked, its private data folder
//! (\AppData\<exe name>), every registry key the program creates while it runs, and
//! the program name its privacy and firewall settings go by. Uninstall takes all of
//! that away (and its desktop and dock shortcuts), checks it is gone, and only then
//! drops the record; anything left keeps the record, marked "incomplete", so the App
//! Manager can show it and try again. System files are never part of a record.
//!
//! Shell: `install FILE.zip|.msix [NAME]`, `apps`, `apps run NAME [args]`,
//! `apps remove NAME [NAME...]`, `apps record NAME`.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU32, Ordering};
use spin::Mutex;

const LIST: &str = "APPS.BIN";
const ROOT: &str = "Apps";
/// The most an unpacked file may be (it is held in memory while written).
const FILE_MAX: usize = 512 << 20;

#[derive(Clone, Debug, Default)]
pub struct App {
    pub name: String,
    /// Folder on the stick, e.g. "Apps\\Notepad2".
    pub dir: String,
    /// The program to start, relative to `dir` (may be in a subfolder).
    pub exe: String,
    /// What the installation added (see the top of this file).
    pub record: Vec<(Rec, String)>,
    pub state: State,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rec {
    /// The package it came from (kept for the App Manager).
    Source,
    /// When (FAT date, time as "d t").
    When,
    Folder,
    File,
    /// Its private data folder.
    Data,
    /// A registry key it made (path from the root, `\` between levels).
    Key,
    /// The name its privacy / firewall settings go by ("notepad2.exe").
    Net,
    /// Something an uninstall couldn't take away.
    Left,
    Version,
    Publisher,
}

const RECS: [(Rec, &str); 10] = [
    (Rec::Version, "version"),
    (Rec::Publisher, "publisher"),
    (Rec::Source, "source"),
    (Rec::When, "when"),
    (Rec::Folder, "folder"),
    (Rec::File, "file"),
    (Rec::Data, "data"),
    (Rec::Key, "key"),
    (Rec::Net, "app"),
    (Rec::Left, "left"),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum State {
    #[default]
    Ok,
    /// Being unpacked (or stopped half-way: the App Manager offers to remove it).
    Installing,
    /// An uninstall left something behind (the `Left` lines say what).
    Incomplete,
}

impl App {
    pub fn count(&self, r: Rec) -> usize {
        self.record.iter().filter(|x| x.0 == r).count()
    }
    pub fn first(&self, r: Rec) -> Option<&str> {
        self.record.iter().find(|x| x.0 == r).map(|x| x.1.as_str())
    }
    /// When it was installed, as FAT (date, time).
    pub fn when(&self) -> (u16, u16) {
        let mut w = self.first(Rec::When).unwrap_or("0 0").split(' ').map(|n| n.parse().unwrap_or(0));
        (w.next().unwrap_or(0), w.next().unwrap_or(0))
    }
    /// The program's file name, lower case ("notepad2.exe"): its process name.
    pub fn exe_name(&self) -> String {
        self.exe.rsplit('\\').next().unwrap_or(&self.exe).to_ascii_lowercase()
    }
}

fn volume() -> Result<crate::fat::Volume, String> {
    crate::fat::boot_volume().map(|(v, _)| v)
}

/// Serialises changes to APPS.BIN (installs, uninstalls, registry notes).
static LIST_LOCK: Mutex<()> = Mutex::new(());

/// Installed programs, with their records.
pub fn installed() -> Vec<App> {
    let Ok(v) = volume() else { return Vec::new() };
    let list = match v.read_path(LIST) {
        Ok(Some(data)) => parse(&String::from_utf8_lossy(&data)),
        Ok(None) => Vec::new(),
        Err(_) => return Vec::new(),
    };
    remember(&list);
    list
}

/// Names of the installed programs, as last read or written (for menus, which
/// mustn't read the stick while drawing). Unfinished installs are left out.
static NAMES: Mutex<Option<Vec<String>>> = Mutex::new(None);

fn remember(list: &[App]) {
    let names: Vec<String> = list.iter().filter(|a| a.state != State::Installing).map(|a| a.name.clone()).collect();
    let mut n = NAMES.lock();
    if n.as_ref() != Some(&names) {
        *n = Some(names);
        GENERATION.fetch_add(1, Ordering::Relaxed);
    }
}

/// The installed programs' names without reading the stick (empty until the list was
/// first read: `installed()` at start-up).
pub fn names() -> Vec<String> {
    NAMES.lock().clone().unwrap_or_default()
}

fn parse(text: &str) -> Vec<App> {
    let mut out: Vec<App> = Vec::new();
    for l in text.lines() {
        if let Some(rest) = l.strip_prefix('\t') {
            let (kind, val) = rest.split_once('\t').unwrap_or((rest, ""));
            let Some(a) = out.last_mut() else { continue };
            if kind == "state" {
                a.state = match val {
                    "installing" => State::Installing,
                    "incomplete" => State::Incomplete,
                    _ => State::Ok,
                };
            } else if let Some((r, _)) = RECS.iter().find(|(_, n)| *n == kind) {
                a.record.push((*r, String::from(val)));
            }
            continue;
        }
        let mut f = l.split('\t');
        if let (Some(name), Some(dir), Some(exe)) = (f.next(), f.next(), f.next()) {
            out.push(App { name: String::from(name), dir: String::from(dir), exe: String::from(exe), ..Default::default() });
        }
    }
    out
}

fn save(apps: &[App]) -> Result<(), String> {
    let mut text = String::new();
    for a in apps {
        text.push_str(&format!("{}\t{}\t{}\n", a.name, a.dir, a.exe));
        match a.state {
            State::Ok => {}
            State::Installing => text.push_str("\tstate\tinstalling\n"),
            State::Incomplete => text.push_str("\tstate\tincomplete\n"),
        }
        for (r, v) in &a.record {
            let n = RECS.iter().find(|x| x.0 == *r).map_or("left", |x| x.1);
            text.push_str(&format!("\t{n}\t{v}\n"));
        }
    }
    volume()?.write_path(LIST, text.as_bytes())?;
    GENERATION.fetch_add(1, Ordering::Relaxed);
    remember(apps);
    Ok(())
}

/// Bumped by every change to the list (the App Manager and menus redraw).
pub static GENERATION: AtomicU32 = AtomicU32::new(0);

/// Change the list under the lock: load, `f`, save.
fn change<R>(f: impl FnOnce(&mut Vec<App>) -> R) -> Result<R, String> {
    let _one = LIST_LOCK.lock();
    let mut list = installed();
    let r = f(&mut list);
    save(&list)?;
    Ok(r)
}

/// A folder no record may ever hold (the OS's own).
fn protected(path: &str) -> bool {
    let top = path.split('\\').find(|p| !p.is_empty()).unwrap_or("").to_ascii_uppercase();
    !path.contains('\\') && top.ends_with(".BIN") || matches!(top.as_str(), "EFI" | "ZARUS" | "$RECYCLE.BIN" | "SYSTEM VOLUME INFORMATION") || path.trim_matches('\\').is_empty() || path.split('\\').any(|p| p == "..")
}

// ---- registry keys a program makes while it runs ----

/// Keys made by installed programs since their records were last saved: (app dir, key).
static NOTES: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());

/// The shallowest key a record may hold: a program's own key under SOFTWARE
/// (HKEY_USERS\\Person1\\Software\\Vendor, HKEY_LOCAL_MACHINE\\SOFTWARE\\Vendor), never
/// a person's key or SOFTWARE itself.
///
/// Keys every program shares are skipped too: Wow6432Node, Classes (the record gets
/// Classes\\X), and under Microsoft / Policies the Windows areas setup programs write
/// into (...\\CurrentVersion\\Uninstall\\X, App Paths\\X, Run ...): the record gets
/// the program's own key there, never Microsoft or Uninstall itself.
pub fn key_depth(path: &[String]) -> usize {
    let is = |i: usize, s: &str| path.get(i).is_some_and(|p| p.eq_ignore_ascii_case(s));
    // The level after HKEY_USERS\\PersonN\\Software or HKEY_LOCAL_MACHINE\\SOFTWARE.
    let mut d = if is(0, "HKEY_USERS") { 3 } else { 2 };
    if is(0, "HKEY_LOCAL_MACHINE") && is(1, "SYSTEM") {
        // SYSTEM\\CurrentControlSet\\Services\\X
        return 5;
    }
    if is(d, "Wow6432Node") {
        d += 1;
    }
    if is(d, "Classes") {
        d += 1;
    } else if is(d, "Microsoft") || is(d, "Policies") {
        const SHARED: [&str; 14] = [
            "microsoft", "policies", "windows", "windows nt", "currentversion", "uninstall", "app paths", "run", "runonce",
            "explorer", "shell extensions", "approved", "sharedtools", "installer",
        ];
        while path.get(d).is_some_and(|p| SHARED.contains(&p.to_ascii_lowercase().as_str())) {
            d += 1;
        }
    }
    d + 1
}

/// The registry made key `path`, whose first new level is `path[..top]`: if the
/// calling program is an installed one (it runs from \\Apps\\...), remember the key
/// for its record. Levels the OS shares (Software ...) are never taken: the record
/// gets the first level below them.
pub fn note_key(path: &[String], top: usize) {
    // HKEY_LOCAL_MACHINE\\SYSTEM is the OS's (Wine's window code fills in display
    // and device keys there while any program runs): never a program's to take away.
    if path.len() > 1 && path[0].eq_ignore_ascii_case("HKEY_LOCAL_MACHINE") && path[1].eq_ignore_ascii_case("SYSTEM") {
        return;
    }
    let depth = top.max(key_depth(path));
    if depth > path.len() {
        return;
    }
    let Some(dir) = crate::user::with_process(|p| p.app_dir.clone()) else { return };
    if !dir.to_ascii_lowercase().starts_with(&format!("{}\\", ROOT.to_ascii_lowercase())) {
        return;
    }
    let key = path[..depth].join("\\");
    let mut n = NOTES.lock();
    if !n.iter().any(|(d, k)| d.eq_ignore_ascii_case(&dir) && k.eq_ignore_ascii_case(&key)) {
        n.push((dir, key));
    }
}

/// A program ended: write the keys it made into its record.
pub fn save_notes() {
    let notes = core::mem::take(&mut *NOTES.lock());
    if notes.is_empty() {
        return;
    }
    let r = change(|list| {
        for (dir, key) in &notes {
            // Its own folder, or a subfolder of it (the program may live in one).
            let Some(a) = list.iter_mut().find(|a| dir.eq_ignore_ascii_case(&a.dir) || dir.to_ascii_lowercase().starts_with(&format!("{}\\", a.dir.to_ascii_lowercase()))) else { continue };
            let k = String::from(key.as_str());
            if !a.record.iter().any(|(r, v)| *r == Rec::Key && (v.eq_ignore_ascii_case(&k) || k.to_ascii_lowercase().starts_with(&format!("{}\\", v.to_ascii_lowercase())))) {
                a.record.push((Rec::Key, k));
            }
        }
    });
    if let Err(e) = r {
        crate::println!("install: registry keys not added to the record: {e}");
    }
}

/// The entry at `path`, or None when it (or a folder on the way) isn't there.
fn find(v: &crate::fat::Volume, path: &str) -> Result<Option<crate::fat::DirEntry>, String> {
    match v.lookup(path) {
        Ok((_, e)) => Ok(e),
        Err(e) if e == "path not found" => Ok(None),
        Err(e) => Err(e),
    }
}

/// Make each folder level of `path` (real stick path).
fn make_dirs(v: &crate::fat::Volume, path: &str) -> Result<(), String> {
    let mut at = String::new();
    for part in path.split('\\').filter(|p| !p.is_empty()) {
        if !at.is_empty() {
            at.push('\\');
        }
        at.push_str(part);
        match v.lookup(&at)? {
            (_, Some(e)) if e.is_dir => {}
            (_, Some(_)) => return Err(format!("{at} is a file")),
            (dir, None) => {
                v.create_dir_in(dir, part)?;
            }
        }
    }
    Ok(())
}

// ---- ZIP -----------------------------------------------------------------------------------

struct ZipEntry {
    name: String,
    method: u16,
    compressed: usize,
    size: usize,
    local: usize,
}

fn u16_at(d: &[u8], o: usize) -> Option<u16> {
    Some(u16::from_le_bytes(d.get(o..o + 2)?.try_into().ok()?))
}
fn u32_at(d: &[u8], o: usize) -> Option<u32> {
    Some(u32::from_le_bytes(d.get(o..o + 4)?.try_into().ok()?))
}

/// The central directory of a ZIP file.
fn zip_entries(d: &[u8]) -> Result<Vec<ZipEntry>, String> {
    // End of central directory: in the last 64 KiB + 22 bytes.
    let from = d.len().saturating_sub(65_557);
    let eocd = (from..d.len().saturating_sub(21)).rev().find(|&i| d[i..].starts_with(b"PK\x05\x06")).ok_or("not a ZIP file")?;
    let count = u16_at(d, eocd + 10).ok_or("cut short")? as usize;
    let mut at = u32_at(d, eocd + 16).ok_or("cut short")? as usize;
    if count == 0xFFFF || at == 0xFFFF_FFFF as usize {
        return Err(String::from("ZIP64 packages (over 4 GB) aren't supported yet"));
    }
    let mut out = Vec::new();
    for _ in 0..count {
        if d.get(at..at + 4) != Some(b"PK\x01\x02") {
            return Err(String::from("damaged ZIP directory"));
        }
        let flags = u16_at(d, at + 8).ok_or("cut short")?;
        let method = u16_at(d, at + 10).ok_or("cut short")?;
        let compressed = u32_at(d, at + 20).ok_or("cut short")? as usize;
        let size = u32_at(d, at + 24).ok_or("cut short")? as usize;
        let (nl, xl, cl) = (u16_at(d, at + 28).ok_or("cut short")? as usize, u16_at(d, at + 30).ok_or("cut short")? as usize, u16_at(d, at + 32).ok_or("cut short")? as usize);
        let local = u32_at(d, at + 42).ok_or("cut short")? as usize;
        let raw = d.get(at + 46..at + 46 + nl).ok_or("cut short")?;
        // Bit 11: UTF-8 names; otherwise code page 437 (ASCII is the same).
        let name = if flags & 0x800 != 0 { String::from_utf8_lossy(raw).into_owned() } else { raw.iter().map(|&b| if b < 0x80 { b as char } else { '_' }).collect() };
        if flags & 1 != 0 {
            return Err(format!("{name} is encrypted"));
        }
        out.push(ZipEntry { name, method, compressed, size, local });
        at += 46 + nl + xl + cl;
    }
    Ok(out)
}

fn zip_data(d: &[u8], e: &ZipEntry) -> Result<Vec<u8>, String> {
    let l = e.local;
    if d.get(l..l + 4) != Some(b"PK\x03\x04") {
        return Err(format!("{}: damaged", e.name));
    }
    let start = l + 30 + u16_at(d, l + 26).ok_or("cut short")? as usize + u16_at(d, l + 28).ok_or("cut short")? as usize;
    let raw = d.get(start..start + e.compressed).ok_or_else(|| format!("{}: cut short", e.name))?;
    if e.size > FILE_MAX {
        return Err(format!("{}: over {} MB", e.name, FILE_MAX >> 20));
    }
    match e.method {
        0 => Ok(raw.to_vec()),
        8 => miniz_oxide::inflate::decompress_to_vec_with_limit(raw, e.size.max(1)).map_err(|_| format!("{}: damaged data", e.name)),
        m => Err(format!("{}: packed with method {m}, only Deflate is supported", e.name)),
    }
}

/// "%20" -> " " (MSIX names are URL-escaped).
fn unescape(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Ok(v) = u8::from_str_radix(core::str::from_utf8(&b[i + 1..i + 3]).unwrap_or("x"), 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The value of attribute `attr` in the first `<tag ...>` of `xml`.
fn xml_attr(xml: &str, tag: &str, attr: &str) -> Option<String> {
    let start = xml.find(&format!("<{tag} "))?;
    let end = start + xml[start..].find('>')?;
    let el = &xml[start..end];
    let key = format!(" {attr}=\"");
    let a = el.find(&key)? + key.len();
    Some(String::from(&el[a..a + el[a..].find('"')?]))
}

fn xml_text(xml: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}>");
    let a = xml.find(&open)? + open.len();
    Some(String::from(xml[a..a + xml[a..].find('<')?].trim()))
}

/// Where a program called `name` would be installed ("Apps\\Notepad2").
pub fn folder_for(name: &str) -> String {
    format!("{ROOT}\\{}", clean_name(name))
}

/// A safe folder name for the program.
fn clean_name(s: &str) -> String {
    let n: String = s.chars().filter(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '_' | '.')).take(40).collect();
    let n = String::from(n.trim().trim_end_matches('.'));
    if n.is_empty() { String::from("App") } else { n }
}

/// Install the package at `path` (real stick path). `name`: the folder / list name
/// (default from the package). Reports progress with `say`.
pub fn install(path: &str, name: Option<&str>, say: &dyn Fn(&str)) -> Result<App, String> {
    if path.to_ascii_lowercase().ends_with(".exe") {
        return install_setup(path, name, say);
    }
    let v = volume()?;
    let data = v.read_path(path)?.ok_or_else(|| format!("{path} isn't on the stick"))?;
    crate::malscan::guard(path, &data)?;
    let entries = zip_entries(&data)?;
    let lower = path.to_ascii_lowercase();
    let msix = lower.ends_with(".msix") || lower.ends_with(".appx");
    // Names inside, cleaned: forward slashes, no "..", no drive letters.
    let mut files = Vec::new();
    for e in &entries {
        let n = if msix { unescape(&e.name) } else { e.name.clone() };
        let parts: Vec<&str> = n.split(['/', '\\']).filter(|p| !p.is_empty() && *p != ".").collect();
        if parts.iter().any(|p| *p == ".." || p.contains(':') || !crate::fat::dirs_valid_name(p)) {
            return Err(format!("{n}: unsafe name in the package"));
        }
        if parts.is_empty() {
            continue;
        }
        let rel = parts.join("\\");
        // Package bookkeeping that isn't the program's.
        if msix && (matches!(rel.as_str(), "[Content_Types].xml" | "AppxBlockMap.xml" | "AppxSignature.p7x") || rel.starts_with("AppxMetadata\\")) {
            continue;
        }
        files.push((rel, e.name.ends_with('/'), e));
    }
    // Which program to start, and the name.
    let mut about: Vec<(Rec, String)> = Vec::new();
    let (pkg_name, exe) = if msix {
        let man = entries.iter().find(|e| e.name == "AppxManifest.xml").ok_or("no AppxManifest.xml: not an app package")?;
        let xml = String::from_utf8_lossy(&zip_data(&data, man)?).into_owned();
        if xml_attr(&xml, "Identity", "ProcessorArchitecture").is_some_and(|a| a != "x64" && a != "neutral") {
            return Err(String::from("this package is for another processor (only x64 runs here)"));
        }
        let exe = xml_attr(&xml, "Application", "Executable").ok_or("the package names no program")?.replace('/', "\\");
        let display = xml_text(&xml, "DisplayName").filter(|d| !d.starts_with("ms-resource:")).or_else(|| xml_attr(&xml, "Identity", "Name")).unwrap_or_default();
        if let Some(v) = xml_attr(&xml, "Identity", "Version") {
            about.push((Rec::Version, v));
        }
        if let Some(p) = xml_text(&xml, "PublisherDisplayName").filter(|d| !d.starts_with("ms-resource:")) {
            about.push((Rec::Publisher, p));
        }
        (display, exe)
    } else {
        let stem = path.rsplit('\\').next().unwrap_or(path);
        let stem = stem.rsplit_once('.').map_or(stem, |(s, _)| s);
        let exes: Vec<&String> = files.iter().filter(|(r, dir, _)| !dir && r.to_ascii_lowercase().ends_with(".exe")).map(|(r, _, _)| r).collect();
        let depth = |r: &String| r.matches('\\').count();
        let shallow = exes.iter().map(|r| depth(r)).min().ok_or("no .exe in the package")?;
        let top: Vec<&&String> = exes.iter().filter(|r| depth(r) == shallow).collect();
        let pick = top
            .iter()
            .find(|r| {
                let f = r.rsplit('\\').next().unwrap_or(r).to_ascii_lowercase();
                f.trim_end_matches(".exe") == stem.to_ascii_lowercase() || stem.to_ascii_lowercase().starts_with(f.trim_end_matches(".exe"))
            })
            .or_else(|| top.iter().find(|r| !r.to_ascii_lowercase().contains("unins") && !r.to_ascii_lowercase().contains("setup")))
            .or(top.first())
            .ok_or("no .exe in the package")?;
        (String::from(stem), (**pick).clone())
    };
    // Version and maker from the program's own version information (a .zip's only source).
    if about.is_empty() {
        if let Some((_, _, e)) = files.iter().find(|(r, d, _)| !d && r.eq_ignore_ascii_case(&exe)) {
            if let Ok(bytes) = zip_data(&data, e) {
                if let Some(v) = version_string(&bytes, "ProductVersion").or_else(|| version_string(&bytes, "FileVersion")) {
                    about.push((Rec::Version, v));
                }
                if let Some(c) = version_string(&bytes, "CompanyName") {
                    about.push((Rec::Publisher, c));
                }
            }
        }
    }
    let name = clean_name(name.unwrap_or(&pkg_name));
    if installed().iter().any(|a| a.name.eq_ignore_ascii_case(&name)) {
        return Err(format!("{name} is already installed. Pick another name, or uninstall it first."));
    }
    let dir = format!("{ROOT}\\{name}");
    if matches!(v.lookup(&dir), Ok((_, Some(_)))) {
        return Err(format!("\\{dir} is already on the stick (not from an install). Pick another name."));
    }
    // The record goes down first, marked "installing": a crash half-way still leaves
    // a record the App Manager can clean up.
    let (d, t) = crate::fat::now_fat();
    let mut app = App { name: name.clone(), dir: dir.clone(), exe: exe.clone(), record: Vec::new(), state: State::Installing };
    app.record.push((Rec::Source, String::from(path)));
    app.record.push((Rec::When, format!("{d} {t}")));
    app.record.push((Rec::Folder, dir.clone()));
    let stem = app.exe_name();
    let stem = stem.strip_suffix(".exe").unwrap_or(&stem);
    let stem: String = stem.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ' ' | '.')).take(40).collect();
    if !stem.is_empty() {
        app.record.push((Rec::Data, format!("AppData\\{stem}")));
    }
    app.record.push((Rec::Net, app.exe_name()));
    app.record.extend(about);
    change(|l| l.push(app.clone()))?;
    let total = files.iter().filter(|f| !f.1).count();
    let unpack = || -> Result<Vec<(Rec, String)>, String> {
        let mut got = Vec::new();
        make_dirs(&v, &dir)?;
        let mut done = 0;
        let folder = |full: &str, got: &mut Vec<(Rec, String)>| -> Result<(), String> {
            make_dirs(&v, full)?;
            if !got.iter().any(|(r, p): &(Rec, String)| *r == Rec::Folder && p.eq_ignore_ascii_case(full)) {
                got.push((Rec::Folder, String::from(full)));
            }
            Ok(())
        };
        for (rel, is_dir, e) in &files {
            if CANCEL.load(Ordering::Relaxed) {
                return Err(String::from("stopped"));
            }
            let full = format!("{dir}\\{rel}");
            if *is_dir {
                folder(&full, &mut got)?;
                continue;
            }
            if let Some((parent, _)) = full.rsplit_once('\\') {
                if !parent.eq_ignore_ascii_case(&dir) {
                    folder(parent, &mut got)?;
                }
            }
            let bytes = zip_data(&data, e)?;
            // Each file inside too, before it is written (a package of known malware).
            crate::malscan::guard(&format!("{path}\\{rel}"), &bytes)?;
            v.write_path(&full, &bytes).map_err(|err| format!("{rel}: {err}"))?;
            got.push((Rec::File, full));
            done += 1;
            if done % 5 == 0 || done == total {
                say(&format!("Unpacking {done} of {total} files"));
            }
        }
        if !matches!(v.lookup(&format!("{dir}\\{exe}"))?, (_, Some(_))) {
            return Err(format!("the package's program {exe} isn't in it"));
        }
        Ok(got)
    };
    CANCEL.store(false, Ordering::Relaxed);
    match unpack() {
        Ok(got) => {
            app.record.extend(got);
            app.state = State::Ok;
            let done = app.clone();
            change(|l| match l.iter_mut().find(|a| a.name.eq_ignore_ascii_case(&done.name)) {
                Some(a) => *a = done,
                None => l.push(done),
            })?;
            Ok(app)
        }
        Err(e) => {
            // Take away what was unpacked, and the record with it.
            // Its data folder stays: it may hold what an earlier copy of the program saved.
            say("Undoing...");
            let _ = change(|l| {
                if let Some(a) = l.iter_mut().find(|a| a.name.eq_ignore_ascii_case(&name)) {
                    a.record.retain(|(r, _)| *r != Rec::Data);
                }
            });
            let _ = uninstall(&name);
            Err(e)
        }
    }
}

/// Install a program sent from the PC already unpacked (`zarus.py putapp`): too big
/// for `install` (a .zip is read whole into memory; Brave's is 268 MB). `fetch(rel,
/// full)` brings one file into stick path `full`, piece by piece. The record is the same
/// as a .zip install's, so the App Manager can uninstall it.
pub fn install_fetched(name: &str, source: &str, exe: &str, dirs: &[String], files: &[String], fetch: &dyn Fn(&str, &str) -> Result<(), String>, say: &dyn Fn(&str)) -> Result<App, String> {
    let v = volume()?;
    for rel in dirs.iter().chain(files.iter()) {
        let parts: Vec<&str> = rel.split('\\').collect();
        if parts.iter().any(|p| p.is_empty() || *p == "." || *p == ".." || p.contains(':') || !crate::fat::dirs_valid_name(p)) {
            return Err(format!("{rel}: unsafe name"));
        }
    }
    if !files.iter().any(|f| f.eq_ignore_ascii_case(exe)) {
        return Err(format!("the program {exe} isn't among the files"));
    }
    let name = clean_name(name);
    if installed().iter().any(|a| a.name.eq_ignore_ascii_case(&name)) {
        return Err(format!("{name} is already installed. Pick another name, or uninstall it first."));
    }
    let dir = format!("{ROOT}\\{name}");
    if matches!(v.lookup(&dir), Ok((_, Some(_)))) {
        return Err(format!("\\{dir} is already on the stick (not from an install). Pick another name."));
    }
    let (d, t) = crate::fat::now_fat();
    let mut app = App { name: name.clone(), dir: dir.clone(), exe: String::from(exe), record: Vec::new(), state: State::Installing };
    app.record.push((Rec::Source, String::from(source)));
    app.record.push((Rec::When, format!("{d} {t}")));
    app.record.push((Rec::Folder, dir.clone()));
    let stem = app.exe_name();
    let stem = stem.strip_suffix(".exe").unwrap_or(&stem);
    let stem: String = stem.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ' ' | '.')).take(40).collect();
    if !stem.is_empty() {
        app.record.push((Rec::Data, format!("AppData\\{stem}")));
    }
    app.record.push((Rec::Net, app.exe_name()));
    change(|l| l.push(app.clone()))?;
    let unpack = || -> Result<Vec<(Rec, String)>, String> {
        let mut got = Vec::new();
        make_dirs(&v, &dir)?;
        for rel in dirs {
            let full = format!("{dir}\\{rel}");
            make_dirs(&v, &full)?;
            got.push((Rec::Folder, full));
        }
        for (k, rel) in files.iter().enumerate() {
            if CANCEL.load(Ordering::Relaxed) {
                return Err(String::from("stopped"));
            }
            let full = format!("{dir}\\{rel}");
            if let Some((parent, _)) = full.rsplit_once('\\') {
                make_dirs(&v, parent)?;
            }
            say(&format!("Copying {} of {}: {rel}", k + 1, files.len()));
            // Recorded first: a stop half-way still leaves the file for uninstall.
            got.push((Rec::File, full.clone()));
            fetch(rel, &full).map_err(|e| format!("{rel}: {e}"))?;
        }
        Ok(got)
    };
    CANCEL.store(false, Ordering::Relaxed);
    match unpack() {
        Ok(got) => {
            app.record.extend(got);
            // Version and maker from the program's own version information.
            if let Ok(Some(bytes)) = v.read_path(&format!("{dir}\\{exe}")) {
                if let Some(ver) = version_string(&bytes, "ProductVersion").or_else(|| version_string(&bytes, "FileVersion")) {
                    app.record.push((Rec::Version, ver));
                }
                if let Some(c) = version_string(&bytes, "CompanyName") {
                    app.record.push((Rec::Publisher, c));
                }
            }
            app.state = State::Ok;
            let done = app.clone();
            change(|l| match l.iter_mut().find(|a| a.name.eq_ignore_ascii_case(&done.name)) {
                Some(a) => *a = done,
                None => l.push(done),
            })?;
            Ok(app)
        }
        Err(e) => {
            say("Undoing...");
            let _ = change(|l| {
                if let Some(a) = l.iter_mut().find(|a| a.name.eq_ignore_ascii_case(&name)) {
                    a.record.retain(|(r, _)| *r != Rec::Data);
                }
            });
            let _ = uninstall(&name);
            Err(e)
        }
    }
}

/// Set to stop an install under way (its Cancel button).
pub static CANCEL: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// What an uninstall did.
#[derive(Default, Debug)]
pub struct Removed {
    pub files: usize,
    pub data: bool,
    pub keys: usize,
    pub settings: usize,
    /// What couldn't be taken away (the record stays, marked incomplete).
    pub left: Vec<String>,
}

/// Is the program running? (Its process name is its .exe file name.)
pub fn running(a: &App) -> bool {
    let exe = a.exe_name();
    crate::user::list().iter().any(|(_, n)| n.eq_ignore_ascii_case(&exe))
}

/// Remove an installed program and everything its record lists: its files and
/// folders, its private data, the registry keys it made, its privacy and firewall
/// settings, its desktop and dock shortcuts. The record goes only when all of that
/// is gone; otherwise it stays, marked incomplete, with what was left.
pub fn uninstall(name: &str) -> Result<Removed, String> {
    let app = installed().into_iter().find(|a| a.name.eq_ignore_ascii_case(name)).ok_or_else(|| format!("{name} isn't installed"))?;
    if running(&app) {
        return Err(format!("{} is running. Quit it first.", app.name));
    }
    let v = volume()?;
    let mut out = Removed::default();
    let others: Vec<App> = installed().into_iter().filter(|a| !a.name.eq_ignore_ascii_case(&app.name)).collect();
    let shared = |p: &str| others.iter().any(|o| o.record.iter().any(|(r, x)| matches!(r, Rec::Data | Rec::Folder | Rec::File) && x.eq_ignore_ascii_case(p)));
    // Files first, then folders deepest first, then the folder itself with anything the
    // program added to it.
    for (r, p) in &app.record {
        if *r != Rec::File || protected(p) || shared(p) {
            continue;
        }
        match find(&v, p) {
            Ok(Some(e)) if !e.is_dir => match v.delete_entry(&e) {
                Ok(()) => out.files += 1,
                Err(err) => out.left.push(format!("file {p}: {err}")),
            },
            Ok(_) => {}
            Err(err) => out.left.push(format!("file {p}: {err}")),
        }
    }
    let mut folders: Vec<&String> = app.record.iter().filter(|(r, p)| (*r == Rec::Folder || *r == Rec::Data) && !protected(p) && !shared(p)).map(|(_, p)| p).collect();
    folders.sort_by_key(|p| core::cmp::Reverse(p.matches('\\').count()));
    for p in folders {
        match find(&v, p) {
            Ok(Some(e)) if e.is_dir => match v.delete_tree(&e) {
                Ok(n) => {
                    out.files += n;
                    if app.record.iter().any(|(r, x)| *r == Rec::Data && x == p) {
                        out.data = true;
                    }
                }
                Err(err) => out.left.push(format!("folder {p}: {err}")),
            },
            Ok(_) => {}
            Err(err) => out.left.push(format!("folder {p}: {err}")),
        }
        if matches!(find(&v, p), Ok(Some(_))) {
            out.left.push(format!("folder {p}: still there"));
        }
    }
    // Registry keys it made.
    for (r, k) in &app.record {
        if *r != Rec::Key {
            continue;
        }
        let path: Vec<String> = k.split('\\').map(String::from).collect();
        match crate::user::registry::remove_key(&path) {
            Ok(true) => out.keys += 1,
            Ok(false) => {}
            Err(e) => out.left.push(format!("registry key {k}: {e}")),
        }
    }
    // Its settings elsewhere.
    for (r, n) in &app.record {
        if *r == Rec::Net && !others.iter().any(|o| o.exe_name() == *n) {
            out.settings += crate::privacy::forget(n) + crate::firewall::forget_app(n);
        }
    }
    out.settings += crate::desktop::program_removed(&app.name);
    // The record: gone when everything is, else kept with what was left.
    change(|l| {
        if out.left.is_empty() {
            l.retain(|a| !a.name.eq_ignore_ascii_case(&app.name));
        } else if let Some(a) = l.iter_mut().find(|a| a.name.eq_ignore_ascii_case(&app.name)) {
            a.state = State::Incomplete;
            a.record.retain(|(r, _)| *r != Rec::Left);
            a.record.extend(out.left.iter().map(|x| (Rec::Left, x.clone())));
        }
    })?;
    Ok(out)
}

/// Start an installed program.
pub fn run(name: &str, args: &str) -> Result<(), String> {
    let app = installed().into_iter().find(|a| a.name.eq_ignore_ascii_case(name)).ok_or_else(|| format!("{name} isn't installed"))?;
    crate::user::shell_command(&format!("\"{}\\{}\" {args}", app.dir, app.exe));
    Ok(())
}

/// Shell: `install FILE [NAME]`.
pub fn install_command(args: &str) {
    let mut args = args.trim();
    if let Some(rest) = args.strip_prefix("-t ") {
        crate::nt::process::TRACE_SETUP.store(true, Ordering::Relaxed);
        args = rest.trim();
    }
    // -q: quiet (no wizard), -w: the setup's own wizard; it stays the default after.
    for (flag, on) in [("-q ", false), ("-w ", true)] {
        if let Some(rest) = args.strip_prefix(flag) {
            WIZARD.store(on, Ordering::Relaxed);
            args = rest.trim();
        }
    }
    let (file, name) = match args.strip_prefix('"').and_then(|a| a.split_once('"')) {
        Some((f, r)) => (f, r.trim()),
        None => args.split_once(' ').map_or((args, ""), |(f, r)| (f, r.trim())),
    };
    if file.is_empty() {
        crate::println!("install FILE.zip|FILE.msix [NAME]   unpack a program into \\Apps\\NAME (apps lists them)");
        return;
    }
    let path = file.trim_start_matches("C:").trim_start_matches(['\\', '/']).replace('/', "\\");
    match install(&path, (!name.is_empty()).then_some(name), &|s| crate::println!("  {s}")) {
        Ok(a) => crate::println!("installed {} in \\{} (starts {}); run it: apps run {}", a.name, a.dir, a.exe, a.name),
        Err(e) => crate::println!("install: {e}"),
    }
}

/// Shell: `apps`, `apps run NAME [args]`, `apps remove NAME`.
pub fn apps_command(args: &str) {
    let mut w = args.trim().splitn(2, ' ');
    match w.next() {
        Some("run") => {
            let rest = w.next().unwrap_or("").trim();
            let (name, a) = match rest.strip_prefix('"').and_then(|a| a.split_once('"')) {
                Some((n, r)) => (n, r.trim()),
                None => rest.split_once(' ').unwrap_or((rest, "")),
            };
            if let Err(e) = run(name, a) {
                crate::println!("apps: {e}");
            }
        }
        Some("remove") => {
            for name in split_names(w.next().unwrap_or("")) {
                match uninstall(&name) {
                    Ok(r) if r.left.is_empty() => crate::println!("removed {name}: {} files, data folder {}, {} registry keys, {} settings; record gone", r.files, if r.data { "removed" } else { "none" }, r.keys, r.settings),
                    Ok(r) => {
                        crate::println!("removed part of {name} ({} files); left (record kept):", r.files);
                        for l in r.left {
                            crate::println!("  {l}");
                        }
                    }
                    Err(e) => crate::println!("apps: {e}"),
                }
            }
        }
        Some("record") => {
            let name = w.next().unwrap_or("").trim().trim_matches('"');
            match installed().into_iter().find(|a| a.name.eq_ignore_ascii_case(name)) {
                Some(a) => {
                    crate::println!("{} ({:?}): \\{}\\{}", a.name, a.state, a.dir, a.exe);
                    for (r, v) in &a.record {
                        crate::println!("  {r:?}: {v}");
                    }
                }
                None => crate::println!("apps: {name} isn't installed"),
            }
        }
        _ => {
            let list = installed();
            if list.is_empty() {
                crate::println!("no programs installed (install FILE.zip)");
            }
            for a in list {
                let state = match a.state {
                    State::Ok => "",
                    State::Installing => " (unfinished install)",
                    State::Incomplete => " (uninstall incomplete)",
                };
                crate::println!("  {}: \\{}\\{}, {} files, {} registry keys{state}", a.name, a.dir, a.exe, if a.count(Rec::File) > 0 { a.count(Rec::File) } else { folder_size(&a.dir).1 }, a.count(Rec::Key));
            }
            crate::println!("  apps run NAME [args], apps remove NAME [NAME...] (\"names with spaces\"), apps record NAME");
        }
    }
}

/// `"Seven Zip" Notepad2` -> ["Seven Zip", "Notepad2"].
fn split_names(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = s.trim();
    while !rest.is_empty() {
        if let Some(r) = rest.strip_prefix('"') {
            let (n, r) = r.split_once('"').unwrap_or((r, ""));
            out.push(String::from(n));
            rest = r.trim_start();
        } else {
            let (n, r) = rest.split_once(' ').unwrap_or((rest, ""));
            out.push(String::from(n));
            rest = r.trim_start();
        }
    }
    out
}

/// A string from a program's version information ("CompanyName", "FileVersion"...):
/// the UTF-16 key, padding, then the value up to its NUL.
fn version_string(exe: &[u8], key: &str) -> Option<String> {
    let k: Vec<u8> = key.encode_utf16().chain([0]).flat_map(|c| c.to_le_bytes()).collect();
    let at = exe.windows(k.len()).position(|w| w == k.as_slice())? + k.len();
    let mut i = at + (at & 2); // values start on a 4-byte boundary
    while exe.get(i..i + 2) == Some(&[0, 0]) {
        i += 2;
    }
    let mut out = String::new();
    while let Some(c) = exe.get(i..i + 2).map(|b| u16::from_le_bytes([b[0], b[1]])) {
        if c == 0 || out.len() > 60 {
            break;
        }
        out.push(char::from_u32(c as u32).filter(|c| !c.is_control()).unwrap_or('?'));
        i += 2;
    }
    let out = String::from(out.trim().trim_end_matches(".0").trim_end_matches(".0"));
    (!out.is_empty()).then_some(out)
}

/// Bytes and files under folder `path` on the stick (0, 0 if it isn't there).
pub fn folder_size(path: &str) -> (u64, usize) {
    let Ok(v) = volume() else { return (0, 0) };
    let Ok(Some(e)) = find(&v, path) else { return (0, 0) };
    fn walk(v: &crate::fat::Volume, e: &crate::fat::DirEntry, depth: usize) -> (u64, usize) {
        if !e.is_dir {
            return (e.size as u64, 1);
        }
        if depth > 32 || e.first < 2 {
            return (0, 0);
        }
        let mut t = (0, 0);
        for x in v.list_dir(e.first).unwrap_or_default() {
            if x.name == "." || x.name == ".." {
                continue;
            }
            let (b, n) = walk(v, &x, depth + 1);
            t.0 += b;
            t.1 += n;
        }
        t
    }
    walk(&v, &e, 0)
}

/// Reset: clear a program's saved data (its AppData folder and the registry keys it
/// made); the program stays installed. Returns (files, keys) removed.
pub fn reset(name: &str) -> Result<(usize, usize), String> {
    let app = installed().into_iter().find(|a| a.name.eq_ignore_ascii_case(name)).ok_or_else(|| format!("{name} isn't installed"))?;
    if running(&app) {
        return Err(format!("{} is running. Quit it first.", app.name));
    }
    let v = volume()?;
    let (mut files, mut keys) = (0, 0);
    for (r, p) in &app.record {
        match r {
            Rec::Data if !protected(p) => {
                if let Some(e) = find(&v, p)? {
                    files += v.delete_tree(&e)?;
                }
            }
            Rec::Key => {
                let path: Vec<String> = p.split('\\').map(String::from).collect();
                if crate::user::registry::remove_key(&path)? {
                    keys += 1;
                }
            }
            _ => {}
        }
    }
    change(|l| {
        if let Some(a) = l.iter_mut().find(|a| a.name.eq_ignore_ascii_case(&app.name)) {
            a.record.retain(|(r, _)| *r != Rec::Key);
        }
    })?;
    Ok((files, keys))
}

/// End a running program (all its processes). Returns how many ended.
pub fn terminate(a: &App) -> usize {
    let exe = a.exe_name();
    crate::user::list().into_iter().filter(|(_, n)| n.eq_ignore_ascii_case(&exe)).filter(|(pid, _)| crate::user::kill(*pid)).count()
}

// ---- setup programs (setup.exe) ----

/// Which kind of setup program: its silent-install switches differ.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SetupKind {
    Nsis,
    Inno,
}

fn contains(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}

/// NSIS or Inno Setup, from marks in the first 8 MiB of the file.
pub fn setup_kind(data: &[u8]) -> Option<SetupKind> {
    let head = &data[..data.len().min(8 << 20)];
    if contains(head, b"NullsoftInst") || contains(head, b"Nullsoft.NSIS") {
        Some(SetupKind::Nsis)
    } else if contains(head, b"Inno Setup Setup Data") || contains(head, b"JR.Inno.Setup") {
        Some(SetupKind::Inno)
    } else {
        None
    }
}

/// Setup programs show their own wizard (Windows' way) instead of running silently.
pub static WIZARD: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(true);

/// What the permission prompt shows for a setup program: its product name, version,
/// maker, whether its signature checks out (malscan::signer) and its size. None if it isn't
/// a setup program this OS can run.
#[derive(Clone)]
pub struct SetupFacts {
    pub product: Option<String>,
    pub version: Option<String>,
    /// Who made it: the signing certificate's name when the signature checks out, else
    /// the CompanyName the file gives itself (which anyone can write).
    pub publisher: Option<String>,
    /// The signature checks out against a publisher the owner's PC trusts.
    pub signed: bool,
    /// Signed, but not to be trusted, and why.
    pub sig_problem: Option<String>,
    pub size: u64,
}

pub fn setup_facts(path: &str) -> Option<SetupFacts> {
    let data = volume().ok()?.read_path(path).ok()??;
    setup_kind(&data)?;
    let claimed = version_string(&data, "CompanyName");
    let (publisher, signed, sig_problem) = match crate::malscan::signer(&data) {
        crate::malscan::Signer::Verified(name) => (Some(name), true, None),
        crate::malscan::Signer::Bad(why) => (claimed, false, Some(why)),
        crate::malscan::Signer::Unsigned => (claimed, false, None),
    };
    Some(SetupFacts {
        product: version_string(&data, "ProductName"),
        version: version_string(&data, "ProductVersion"),
        publisher,
        signed,
        sig_problem,
        size: data.len() as u64,
    })
}

/// The switches that make the setup program run without questions into `dir`, or
/// with its own wizard (`WIZARD`) suggesting `dir`.
fn setup_args(kind: SetupKind, dir: &str) -> String {
    if WIZARD.load(Ordering::Relaxed) {
        return match kind {
            SetupKind::Nsis => format!("/D=C:\\{dir}"),
            // No Start menu group: this OS has none (the program goes in Applications).
            SetupKind::Inno => format!("/NORESTART /SP- /NOICONS /DIR=\"C:\\{dir}\""),
        };
    }
    match kind {
        // /D= must come last and is never quoted.
        SetupKind::Nsis => format!("/S /D=C:\\{dir}"),
        SetupKind::Inno => format!("/VERYSILENT /SUPPRESSMSGBOXES /NORESTART /SP- /NOICONS /DIR=\"C:\\{dir}\""),
    }
}

/// "HelloSetup", "hello-1.2.3-setup", "Hello_Setup_x86" -> "Hello".
pub fn setup_stem_name(stem: &str) -> String {
    let mut n = String::from(stem);
    for cut in ["-setup", "_setup", " setup", "setup", "-installer", "_installer", "installer", "-install", "_install"] {
        if let Some(i) = n.to_ascii_lowercase().find(cut) {
            if i > 0 {
                n.truncate(i);
                break;
            }
        }
    }
    // A trailing version: "hello-1.2.3" -> "hello".
    if let Some(i) = n.find(|c: char| c == '-' || c == '_' || c == ' ').filter(|&i| n[i + 1..].starts_with(|c: char| c.is_ascii_digit() || c == 'v')) {
        n.truncate(i);
    }
    n
}

/// Every file under folder `dir`, relative to it.
fn files_under(v: &crate::fat::Volume, dir: &str) -> Vec<String> {
    let mut out = Vec::new();
    let Ok(Some(e)) = find(v, dir) else { return out };
    fn walk(v: &crate::fat::Volume, first: u32, rel: &str, out: &mut Vec<String>, depth: usize) {
        if depth > 16 || first < 2 {
            return;
        }
        for x in v.list_dir(first).unwrap_or_default() {
            if x.name == "." || x.name == ".." {
                continue;
            }
            let r = if rel.is_empty() { x.name.clone() } else { format!("{rel}\\{}", x.name) };
            if x.is_dir {
                walk(v, x.first, &r, out, depth + 1);
            } else {
                out.push(r);
            }
        }
    }
    walk(v, e.first, "", &mut out, 0);
    out
}

/// The Uninstall key a setup program wrote for folder `dir`, with its values:
/// (key path, DisplayName, DisplayVersion, Publisher, DisplayIcon).
fn uninstall_entry(dir: &str) -> Option<(Vec<String>, [Option<String>; 4])> {
    let person = format!("Person{}", crate::accounts::current());
    let tail = ["Microsoft", "Windows", "CurrentVersion", "Uninstall"];
    let mut roots: Vec<Vec<String>> = Vec::new();
    for base in [alloc::vec!["HKEY_USERS", person.as_str(), "Software"], alloc::vec!["HKEY_LOCAL_MACHINE", "SOFTWARE"]] {
        for wow in [false, true] {
            let mut r: Vec<String> = base.iter().map(|s| String::from(*s)).collect();
            if wow {
                r.push(String::from("Wow6432Node"));
            }
            r.extend(tail.iter().map(|s| String::from(*s)));
            roots.push(r);
        }
    }
    let want = dir.to_ascii_lowercase();
    for root in roots {
        for sub in crate::user::registry::subkeys(&root) {
            let mut k = root.clone();
            k.push(sub);
            let val = |n: &str| crate::user::registry::text_value(&k, n);
            let ours = ["InstallLocation", "UninstallString", "DisplayIcon", "QuietUninstallString"]
                .iter()
                .filter_map(|n| val(n))
                .any(|x| x.to_ascii_lowercase().contains(&want));
            if ours {
                let vals = [val("DisplayName"), val("DisplayVersion"), val("Publisher"), val("DisplayIcon")];
                return Some((k, vals));
            }
        }
    }
    None
}

/// Install a setup program (setup.exe from NSIS or Inno Setup): run it silently on
/// Wine into \\Apps\\NAME, in its sandbox, then record what it added: its folder, the
/// registry keys it made (noted as it runs), its Uninstall entry's name, version and
/// maker. A failed or stopped setup is undone like a failed unpack.
pub fn install_setup(path: &str, name: Option<&str>, say: &dyn Fn(&str)) -> Result<App, String> {
    let v = volume()?;
    let data = v.read_path(path)?.ok_or_else(|| format!("{path} isn't on the stick"))?;
    crate::malscan::guard(path, &data)?;
    if !crate::nt::wow64::is_pe32(&data) && !data.starts_with(b"MZ") {
        return Err(String::from("this isn't a Windows program"));
    }
    if !crate::store::wine_there() {
        return Err(String::from("Setup programs need an add-on: get \"Windows programs\" in zStore, then try again."));
    }
    let kind = setup_kind(&data).ok_or("this .exe isn't a setup program this OS can run silently yet (NSIS and Inno Setup can)")?;
    let file = path.rsplit('\\').next().unwrap_or(path);
    let stem = file.rsplit_once('.').map_or(file, |(s, _)| s);
    let guess = version_string(&data, "ProductName").unwrap_or_else(|| setup_stem_name(stem));
    let about_setup = (version_string(&data, "ProductVersion"), version_string(&data, "CompanyName"));
    drop(data);
    let given = name;
    let name = clean_name(name.unwrap_or(&guess));
    if installed().iter().any(|a| a.name.eq_ignore_ascii_case(&name)) {
        return Err(format!("{name} is already installed. Pick another name, or uninstall it first."));
    }
    let dir = format!("{ROOT}\\{name}");
    if matches!(v.lookup(&dir), Ok((_, Some(_)))) {
        return Err(format!("\\{dir} is already on the stick (not from an install). Pick another name."));
    }
    // Record first, marked installing (as for packages).
    let (d, t) = crate::fat::now_fat();
    let mut app = App { name: name.clone(), dir: dir.clone(), exe: String::new(), record: Vec::new(), state: State::Installing };
    app.record.push((Rec::Source, String::from(path)));
    app.record.push((Rec::When, format!("{d} {t}")));
    app.record.push((Rec::Folder, dir.clone()));
    change(|l| l.push(app.clone()))?;
    // The setup program's own private folder (its C:\\), with a temp folder: what it
    // leaves there (temp files, Start menu shortcuts) goes when it is done.
    let jail_stem: String = file.trim_end_matches(".exe").trim_end_matches(".EXE").chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ' ' | '.')).take(40).collect();
    let jail = format!("AppData\\{}", if jail_stem.is_empty() { "app" } else { &jail_stem });
    let jail_was_there = matches!(v.lookup(&jail), Ok((_, Some(_))));
    let run = || -> Result<(), String> {
        // With its wizard showing, the setup makes the folder itself (Inno asks "the
        // folder already exists, install there anyway?" otherwise).
        if !WIZARD.load(Ordering::Relaxed) {
            make_dirs(&v, &dir)?;
        }
        make_dirs(&v, &format!("{jail}\\TEMP"))?;
        say(&format!("Running {file}..."));
        CANCEL.store(false, Ordering::Relaxed);
        let pid = crate::nt::process::start_setup(path, &setup_args(kind, &dir), &dir, &jail);
        let done = alloc::sync::Arc::new(core::sync::atomic::AtomicBool::new(false));
        let watch = done.clone();
        crate::sched::spawn(move || {
            while !watch.load(Ordering::Relaxed) {
                if CANCEL.load(Ordering::Relaxed) || crate::term::interrupted() {
                    CANCEL.store(true, Ordering::Relaxed);
                    crate::user::kill(pid);
                    break;
                }
                crate::sched::sleep_ms(200);
            }
        });
        let code = crate::user::wait(pid);
        done.store(true, Ordering::Relaxed);
        if CANCEL.load(Ordering::Relaxed) {
            return Err(String::from("stopped"));
        }
        if code != 0 {
            return Err(format!("the setup program ended with code {code:#x}"));
        }
        Ok(())
    };
    let result = run();
    if !jail_was_there {
        if let Ok(Some(e)) = find(&v, &jail) {
            let _ = v.delete_tree(&e);
        }
    }
    let finish = || -> Result<App, String> {
        result?;
        let files = files_under(&v, &dir);
        let entry = uninstall_entry(&dir);
        // The program: the Uninstall entry's icon when it is a program in the folder,
        // else the shallowest program that isn't an uninstaller or updater.
        let skip = |f: &str| {
            let l = f.rsplit('\\').next().unwrap_or(f).to_ascii_lowercase();
            l.contains("unins") || l.contains("setup") || l.contains("update") || l.contains("crash")
        };
        let from_icon = entry.as_ref().and_then(|(_, v)| v[3].clone()).and_then(|i| {
            let i = i.trim_matches('"');
            let i = i.rsplit_once(',').filter(|(_, n)| n.trim().parse::<i32>().is_ok()).map_or(i, |(p, _)| p).trim_matches('"');
            let l = i.to_ascii_lowercase();
            let pre = format!("c:\\{}\\", dir.to_ascii_lowercase());
            l.strip_prefix(&pre).filter(|r| r.ends_with(".exe")).and_then(|r| files.iter().find(|f| f.eq_ignore_ascii_case(r)).cloned())
        });
        let exe = from_icon
            .filter(|f| !skip(f))
            .or_else(|| files.iter().filter(|f| f.to_ascii_lowercase().ends_with(".exe") && !skip(f)).min_by_key(|f| f.matches('\\').count()).cloned())
            .ok_or_else(|| format!("the setup finished but put no program in \\{dir}"))?;
        let mut got = Vec::new();
        if let Some((key, vals)) = &entry {
            if let Some(v) = vals[1].clone().or(about_setup.0.clone()) {
                got.push((Rec::Version, v));
            }
            if let Some(p) = vals[2].clone().or(about_setup.1.clone()) {
                got.push((Rec::Publisher, p));
            }
            got.push((Rec::Key, key.join("\\")));
        } else {
            if let Some(v) = about_setup.0.clone() {
                got.push((Rec::Version, v));
            }
            if let Some(p) = about_setup.1.clone() {
                got.push((Rec::Publisher, p));
            }
        }
        say(&format!("Installed {} files", files.len()));
        // The record as save_notes left it (keys the setup made), plus the rest.
        let mut done = installed().into_iter().find(|a| a.name.eq_ignore_ascii_case(&name)).unwrap_or_else(|| app.clone());
        done.exe = exe;
        // The name the setup gave it ("Hello Test"), unless one was asked for or another
        // program has it already. Its folder stays.
        if given.is_none() {
            if let Some(dn) = entry.as_ref().and_then(|(_, v)| v[0].clone()).map(|d| clean_name(&d)) {
                if !installed().iter().any(|a| a.name.eq_ignore_ascii_case(&dn) && !a.name.eq_ignore_ascii_case(&name)) {
                    done.name = dn;
                }
            }
        }
        let estem: String = done.exe_name().trim_end_matches(".exe").chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ' ' | '.')).take(40).collect();
        if !estem.is_empty() {
            done.record.push((Rec::Data, format!("AppData\\{estem}")));
        }
        done.record.push((Rec::Net, done.exe_name()));
        for (r, x) in got {
            let k = r == Rec::Key;
            if !(k && done.record.iter().any(|(r2, y)| *r2 == Rec::Key && (y.eq_ignore_ascii_case(&x) || x.to_ascii_lowercase().starts_with(&format!("{}\\", y.to_ascii_lowercase()))))) {
                done.record.push((r, x));
            }
        }
        done.state = State::Ok;
        let saved = done.clone();
        change(|l| match l.iter_mut().find(|a| a.name.eq_ignore_ascii_case(&name)) {
            Some(a) => *a = saved,
            None => l.push(saved),
        })?;
        Ok(done)
    };
    match finish() {
        Ok(a) => Ok(a),
        Err(e) => {
            say("Undoing...");
            let _ = uninstall(&name);
            Err(e)
        }
    }
}
