//! The Windows registry for apps (advapi32 Reg* calls).
//!
//! One tree for the whole OS, like Windows: HKEY_LOCAL_MACHINE and HKEY_USERS at the
//! top. HKEY_CURRENT_USER is HKEY_USERS\Person<N> for whoever is signed in, and
//! HKEY_CLASSES_ROOT is HKEY_LOCAL_MACHINE\SOFTWARE\Classes. The tree lives in memory
//! and is saved to REGISTRY.BIN in the stick's top folder (where apps can't reach it as
//! a file) when an app changes it and then closes or flushes a key, or ends.
//! Key and value names are case-insensitive; strings are kept as UTF-16, as on Windows.

use super::files::read_path;
use super::win32::{Func, arg};
use super::{Frame, current_pid, read_user, write_u32, write_u64, write_user};
use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;
use alloc::{format, vec};
use spin::Mutex;

const OK: u64 = 0;
const ERROR_FILE_NOT_FOUND: u64 = 2;
const ERROR_ACCESS_DENIED: u64 = 5;
const ERROR_INVALID_HANDLE: u64 = 6;
const ERROR_INVALID_PARAMETER: u64 = 87;
const ERROR_MORE_DATA: u64 = 234;
const ERROR_NO_MORE_ITEMS: u64 = 259;
const ERROR_UNSUPPORTED_TYPE: u64 = 1630;

const REG_SZ: u32 = 1;
const REG_EXPAND_SZ: u32 = 2;
const REG_BINARY: u32 = 3;
const REG_DWORD: u32 = 4;
const REG_MULTI_SZ: u32 = 7;
const REG_QWORD: u32 = 11;

const FILE: &str = "REGISTRY.BIN";
const MAGIC: &[u8; 8] = b"LZREG1\0\0";

struct Value {
    name: String,
    kind: u32,
    data: Vec<u8>,
}

struct Key {
    name: String,
    values: Vec<Value>,
    /// Kept sorted by name (case-insensitive), as Windows enumerates them.
    subkeys: Vec<Key>,
    /// REG_OPTION_VOLATILE: never saved.
    volatile: bool,
}

impl Key {
    fn new(name: &str) -> Key {
        Key { name: String::from(name), values: Vec::new(), subkeys: Vec::new(), volatile: false }
    }

    fn sub(&self, name: &str) -> Option<&Key> {
        self.subkeys.iter().find(|k| k.name.eq_ignore_ascii_case(name))
    }

    fn sub_mut(&mut self, name: &str) -> Option<&mut Key> {
        self.subkeys.iter_mut().find(|k| k.name.eq_ignore_ascii_case(name))
    }

    fn walk(&self, path: &[String]) -> Option<&Key> {
        path.iter().try_fold(self, |k, p| k.sub(p))
    }

    fn walk_mut(&mut self, path: &[String]) -> Option<&mut Key> {
        path.iter().try_fold(self, |k, p| k.sub_mut(p))
    }

    /// Open or create; returns (key, created).
    fn make(&mut self, path: &[String], volatile: bool) -> (&mut Key, bool) {
        let mut k = self;
        let mut created = false;
        for p in path {
            let i = match k.subkeys.iter().position(|s| s.name.eq_ignore_ascii_case(p)) {
                Some(i) => i,
                None => {
                    let upper = p.to_ascii_uppercase();
                    let at = k.subkeys.iter().position(|s| s.name.to_ascii_uppercase() > upper).unwrap_or(k.subkeys.len());
                    let mut new = Key::new(p);
                    new.volatile = volatile || k.volatile;
                    k.subkeys.insert(at, new);
                    created = true;
                    at
                }
            };
            k = &mut k.subkeys[i];
        }
        (k, created)
    }

    fn value(&self, name: &str) -> Option<&Value> {
        self.values.iter().find(|v| v.name.eq_ignore_ascii_case(name))
    }

    fn set(&mut self, name: &str, kind: u32, data: Vec<u8>) {
        match self.values.iter_mut().find(|v| v.name.eq_ignore_ascii_case(name)) {
            Some(v) => {
                v.kind = kind;
                v.data = data;
            }
            None => self.values.push(Value { name: String::from(name), kind, data }),
        }
    }
}

struct Registry {
    root: Key,
    loaded: bool,
    dirty: bool,
    /// Open keys: handle -> (process, path from the root).
    handles: BTreeMap<u64, (u64, Vec<String>)>,
    next: u64,
}

static REG: Mutex<Registry> = Mutex::new(Registry {
    root: Key { name: String::new(), values: Vec::new(), subkeys: Vec::new(), volatile: false },
    loaded: false,
    dirty: false,
    handles: BTreeMap::new(),
    next: 0x5_0000,
});

// ---- Saving and loading ------------------------------------------------------------------

fn put_str(out: &mut Vec<u8>, s: &str) {
    out.extend_from_slice(&(s.len() as u16).to_le_bytes());
    out.extend_from_slice(s.as_bytes());
}

fn save_key(out: &mut Vec<u8>, k: &Key) {
    put_str(out, &k.name);
    out.extend_from_slice(&(k.values.len() as u32).to_le_bytes());
    for v in &k.values {
        put_str(out, &v.name);
        out.extend_from_slice(&v.kind.to_le_bytes());
        out.extend_from_slice(&(v.data.len() as u32).to_le_bytes());
        out.extend_from_slice(&v.data);
    }
    let kept: Vec<&Key> = k.subkeys.iter().filter(|s| !s.volatile).collect();
    out.extend_from_slice(&(kept.len() as u32).to_le_bytes());
    for s in kept {
        save_key(out, s);
    }
}

struct Reader<'a>(&'a [u8]);

impl Reader<'_> {
    fn take(&mut self, n: usize) -> Option<&[u8]> {
        if self.0.len() < n {
            return None;
        }
        let (a, b) = self.0.split_at(n);
        self.0 = b;
        Some(a)
    }
    fn u32(&mut self) -> Option<u32> {
        self.take(4).map(|b| u32::from_le_bytes(b.try_into().unwrap()))
    }
    fn str(&mut self) -> Option<String> {
        let n = u16::from_le_bytes(self.take(2)?.try_into().unwrap()) as usize;
        Some(String::from_utf8_lossy(self.take(n)?).into_owned())
    }
    fn key(&mut self, depth: u32) -> Option<Key> {
        if depth > 64 {
            return None;
        }
        let mut k = Key::new(&self.str()?);
        for _ in 0..self.u32()? {
            let name = self.str()?;
            let kind = self.u32()?;
            let n = self.u32()? as usize;
            k.values.push(Value { name, kind, data: self.take(n)?.to_vec() });
        }
        for _ in 0..self.u32()? {
            k.subkeys.push(self.key(depth + 1)?);
        }
        Some(k)
    }
}

fn wide(s: &str) -> Vec<u8> {
    s.encode_utf16().chain([0]).flat_map(|c| c.to_le_bytes()).collect()
}

/// Keys and values Windows always has, which apps look for.
fn defaults(root: &mut Key) {
    let path = |s: &str| -> Vec<String> { s.split('\\').map(String::from).collect() };
    root.make(&path("HKEY_USERS"), false);
    let (cv, _) = root.make(&path(r"HKEY_LOCAL_MACHINE\SOFTWARE\Microsoft\Windows NT\CurrentVersion"), false);
    cv.set("ProductName", REG_SZ, wide("Zarus OS"));
    cv.set("CurrentMajorVersionNumber", REG_DWORD, 10u32.to_le_bytes().to_vec());
    cv.set("CurrentMinorVersionNumber", REG_DWORD, 0u32.to_le_bytes().to_vec());
    cv.set("CurrentBuild", REG_SZ, wide("22631"));
    cv.set("CurrentBuildNumber", REG_SZ, wide("22631"));
    cv.set("CurrentVersion", REG_SZ, wide("6.3"));
    let (wv, _) = root.make(&path(r"HKEY_LOCAL_MACHINE\SOFTWARE\Microsoft\Windows\CurrentVersion"), false);
    wv.set("ProgramFilesDir", REG_SZ, wide(r"C:\Program Files"));
    wv.set("CommonFilesDir", REG_SZ, wide(r"C:\Program Files\Common Files"));
    root.make(&path(r"HKEY_LOCAL_MACHINE\SOFTWARE\Classes"), false);
    // COM classes in Wine's DLLs that setup programs create (Wine's wineboot registers
    // them on a Wine install): shortcuts (ShellLink), and the Windows sound API's device
    // list (MMDeviceEnumerator), which browsers need for any sound.
    for (clsid, dll, threads) in [
        ("{00021401-0000-0000-C000-000000000046}", r"C:\windows\system32\shell32.dll", "Apartment"),
        ("{BCDE0395-E52F-467C-8E3D-C4579291692E}", r"C:\windows\system32\mmdevapi.dll", "Both"),
    ] {
        let (k, _) = root.make(&path(&alloc::format!(r"HKEY_LOCAL_MACHINE\SOFTWARE\Classes\CLSID\{clsid}\InprocServer32")), false);
        k.set("", REG_SZ, wide(dll));
        k.set("ThreadingModel", REG_SZ, wide(threads));
    }
    root.make(&path(r"HKEY_LOCAL_MACHINE\SYSTEM\CurrentControlSet\Hardware Profiles\Current"), false);
    // The fonts that come with Wine (\ZARUS\WINE\fonts = C:\windows\fonts): DirectWrite's
    // system font collection is the list here (Wine's dwrite reads only this key).
    let (fk, _) = root.make(&path(r"HKEY_LOCAL_MACHINE\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Fonts"), false);
    for (name, file) in [
        ("Tahoma (TrueType)", "tahoma.ttf"),
        ("Tahoma Bold (TrueType)", "tahomabd.ttf"),
        ("Microsoft Sans Serif (TrueType)", "ms_sans_serif.ttf"),
        ("Courier New (TrueType)", "courier.ttf"),
        ("Marlett (TrueType)", "marlett.ttf"),
        ("Symbol (TrueType)", "symbol.ttf"),
        ("Webdings (TrueType)", "webdings.ttf"),
        ("Wingdings (TrueType)", "wingding.ttf"),
    ] {
        fk.set(name, REG_SZ, wide(file));
    }
    // Wine finds the names of the time zone here, and says there is none without them.
    for (key, name, tzi) in crate::zones::windows_list() {
        let (k, _) = root.make(&path(&alloc::format!(r"HKEY_LOCAL_MACHINE\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Time Zones\{key}")), false);
        let summer = key.replace("Standard", "Daylight");
        for (value, text) in [("Display", name.as_str()), ("Std", key), ("MUI_Std", key), ("Dlt", &summer), ("MUI_Dlt", &summer)] {
            k.set(value, REG_SZ, wide(text));
        }
        k.set("TZI", REG_BINARY, tzi.to_vec());
    }
    // CryptoAPI's providers, all in Wine's rsaenh.dll (its rsaenh.rgs, which wineboot
    // registers on a Wine install). Without them CryptAcquireContext fails, and with it
    // CryptProtectData (browsers' saved passwords) and the trusted root store.
    let cr = r"HKEY_LOCAL_MACHINE\SOFTWARE\Microsoft\Cryptography\Defaults";
    for (name, kind) in [
        ("Microsoft Base Cryptographic Provider v1.0", 1u32),
        ("Microsoft Enhanced Cryptographic Provider v1.0", 1),
        ("Microsoft Enhanced RSA and AES Cryptographic Provider", 24),
        ("Microsoft Enhanced RSA and AES Cryptographic Provider (Prototype)", 24),
        ("Microsoft RSA SChannel Cryptographic Provider", 12),
        ("Microsoft Strong Cryptographic Provider", 1),
    ] {
        let (k, _) = root.make(&path(&alloc::format!(r"{cr}\Provider\{name}")), false);
        k.set("Image Path", REG_SZ, wide(r"C:\windows\system32\rsaenh.dll"));
        k.set("Signature", REG_BINARY, alloc::vec![0xde, 0xad, 0xbe, 0xef]);
        k.set("Type", REG_DWORD, kind.to_le_bytes().to_vec());
    }
    for (kind, name, type_name) in [
        ("001", "Microsoft Enhanced Cryptographic Provider v1.0", "RSA Full (Signature and Key Exchange)"),
        ("012", "Microsoft RSA SChannel Cryptographic Provider", "RSA SChannel"),
        ("024", "Microsoft Enhanced RSA and AES Cryptographic Provider", "RSA Full and AES"),
    ] {
        let (k, _) = root.make(&path(&alloc::format!(r"{cr}\Provider Types\Type {kind}")), false);
        k.set("Name", REG_SZ, wide(name));
        k.set("TypeName", REG_SZ, wide(type_name));
    }
}

/// Read REGISTRY.BIN the first time an app uses the registry.
fn ensure_loaded() {
    if REG.lock().loaded {
        return;
    }
    let data = super::files::read_file(FILE).ok().flatten();
    let tree = data.as_deref().and_then(|d| {
        let mut r = Reader(d.strip_prefix(MAGIC)?);
        r.key(0)
    });
    let mut reg = REG.lock();
    if reg.loaded {
        return;
    }
    if let Some(t) = tree {
        reg.root = t;
    }
    defaults(&mut reg.root);
    reg.loaded = true;
}

/// Write the tree to the stick if an app changed it.
fn save_if_changed() {
    let out = {
        let mut reg = REG.lock();
        if !reg.dirty {
            return;
        }
        reg.dirty = false;
        let mut out = MAGIC.to_vec();
        save_key(&mut out, &reg.root);
        out
    };
    if super::files::write_file(FILE, &out).is_err() {
        REG.lock().dirty = true; // try again next time
    }
}

/// An app ended: forget its open keys and save what it changed.
pub fn process_ended(pid: u64) {
    REG.lock().handles.retain(|_, (p, _)| *p != pid);
    save_if_changed();
    crate::install::save_notes();
}

/// Uninstall: take away key `path` (from the root) and everything under it. Keys
/// near the top (a person's own key, HKEY_LOCAL_MACHINE\SOFTWARE ...) are refused.
/// Returns whether it was there.
pub fn remove_key(path: &[String]) -> Result<bool, String> {
    if path.len() < crate::install::key_depth(path) {
        return Err(format!("{} is too near the top to remove", path.join("\\")));
    }
    ensure_loaded();
    let gone = {
        let mut reg = REG.lock();
        let (last, parent) = path.split_last().unwrap();
        let i = reg.root.walk_mut(parent).and_then(|p| p.subkeys.iter().position(|k| k.name.eq_ignore_ascii_case(last)));
        if let Some(i) = i {
            reg.root.walk_mut(parent).unwrap().subkeys.remove(i);
            reg.dirty = true;
        }
        // Nothing may hold it open any more.
        reg.handles.retain(|_, (_, p)| !(p.len() >= path.len() && p.iter().zip(path).all(|(a, b)| a.eq_ignore_ascii_case(b))));
        i.is_some()
    };
    save_if_changed();
    if REG.lock().dirty {
        return Err(String::from("the registry couldn't be saved"));
    }
    Ok(gone)
}

/// The names of key `path`'s subkeys (none if it isn't there).
pub fn subkeys(path: &[String]) -> Vec<String> {
    ensure_loaded();
    REG.lock().root.walk(path).map(|k| k.subkeys.iter().map(|s| s.name.clone()).collect()).unwrap_or_default()
}

/// A text value of key `path` (REG_SZ / REG_EXPAND_SZ), if there.
pub fn text_value(path: &[String], name: &str) -> Option<String> {
    let (kind, data) = nt_value(path, name)?;
    if !is_text(kind) {
        return None;
    }
    let units: Vec<u16> = data.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|&c| c != 0).collect();
    Some(String::from_utf16_lossy(&units))
}

/// Is key `path` there?
pub fn has_key(path: &[String]) -> bool {
    ensure_loaded();
    REG.lock().root.walk(path).is_some()
}

// ---- Handles and paths -------------------------------------------------------------------

fn person_key() -> String {
    format!("Person{}", crate::accounts::current())
}

/// Path from the root for a key handle (predefined or opened).
fn base_path(h: u64) -> Option<Vec<String>> {
    let s = |v: &[&str]| -> Vec<String> { v.iter().map(|x| String::from(*x)).collect() };
    let high = h >> 32;
    if (high == 0 || high == 0xFFFF_FFFF) && (h as u32) & 0xF000_0000 == 0x8000_0000 {
        return Some(match h as u32 {
            0x8000_0000 => s(&["HKEY_LOCAL_MACHINE", "SOFTWARE", "Classes"]),
            0x8000_0001 => vec![String::from("HKEY_USERS"), person_key()],
            0x8000_0002 => s(&["HKEY_LOCAL_MACHINE"]),
            0x8000_0003 => s(&["HKEY_USERS"]),
            0x8000_0005 => s(&["HKEY_LOCAL_MACHINE", "SYSTEM", "CurrentControlSet", "Hardware Profiles", "Current"]),
            _ => return None,
        });
    }
    let pid = current_pid();
    REG.lock().handles.get(&h).filter(|(p, _)| *p == pid).map(|(_, path)| path.clone())
}

/// Read an optional key or value name (null pointer = "").
fn name_arg(ptr: u64, wide: bool) -> Option<String> {
    if ptr == 0 { Some(String::new()) } else { read_path(ptr, wide) }
}

/// `h` + `sub` as a path from the root.
fn full_path(h: u64, sub: u64, wide: bool) -> Result<Vec<String>, u64> {
    let mut path = base_path(h).ok_or(ERROR_INVALID_HANDLE)?;
    let sub = name_arg(sub, wide).ok_or(ERROR_INVALID_PARAMETER)?;
    path.extend(sub.split('\\').filter(|p| !p.is_empty()).map(String::from));
    Ok(path)
}

fn new_handle(path: Vec<String>) -> u64 {
    let pid = current_pid();
    let mut reg = REG.lock();
    let h = reg.next;
    reg.next += 4;
    reg.handles.insert(h, (pid, path));
    h
}

// ---- Data conversion between the A and W calls -------------------------------------------

fn is_text(kind: u32) -> bool {
    matches!(kind, REG_SZ | REG_EXPAND_SZ | REG_MULTI_SZ)
}

/// Data as the app gives it -> as stored (text becomes UTF-16).
fn to_stored(kind: u32, data: Vec<u8>, wide: bool) -> Vec<u8> {
    if wide || !is_text(kind) {
        return data;
    }
    String::from_utf8_lossy(&data).encode_utf16().flat_map(|c| c.to_le_bytes()).collect()
}

/// Stored data -> as an A or W caller sees it.
fn to_app(v: &Value, wide: bool) -> Vec<u8> {
    if wide || !is_text(v.kind) {
        return v.data.clone();
    }
    let units: Vec<u16> = v.data.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
    char::decode_utf16(units).map(|c| c.unwrap_or('?')).collect::<String>().into_bytes()
}

/// Windows' rule for returning value data: size only, too small, or copy.
fn give_data(data: &[u8], buf: u64, size_ptr: u64) -> u64 {
    if size_ptr == 0 {
        return if buf == 0 { OK } else { ERROR_INVALID_PARAMETER };
    }
    let Some(have) = read_user(size_ptr, 4).map(|b| u32::from_le_bytes(b.try_into().unwrap())) else {
        return ERROR_INVALID_PARAMETER;
    };
    write_u32(size_ptr, data.len() as u32);
    if buf == 0 {
        return OK;
    }
    if (have as usize) < data.len() {
        return ERROR_MORE_DATA;
    }
    if write_user(buf, data) { OK } else { ERROR_INVALID_PARAMETER }
}

/// Return a name into a buffer of `*len_ptr` characters; `*len_ptr` = length without NUL.
fn give_name(name: &str, buf: u64, len_ptr: u64, wide: bool) -> u64 {
    let Some(have) = read_user(len_ptr, 4).map(|b| u32::from_le_bytes(b.try_into().unwrap()) as usize) else {
        return ERROR_INVALID_PARAMETER;
    };
    let (bytes, chars) = if wide {
        let u: Vec<u16> = name.encode_utf16().collect();
        (u.iter().flat_map(|c| c.to_le_bytes()).chain([0, 0]).collect::<Vec<u8>>(), u.len())
    } else {
        (name.bytes().chain([0]).collect(), name.len())
    };
    if have < chars + 1 {
        return ERROR_MORE_DATA;
    }
    if !write_user(buf, &bytes) {
        return ERROR_INVALID_PARAMETER;
    }
    write_u32(len_ptr, chars as u32);
    OK
}

fn name_len(s: &str, wide: bool) -> usize {
    if wide { s.encode_utf16().count() } else { s.len() }
}

// ---- The calls ---------------------------------------------------------------------------

fn open(h: u64, sub: u64, out: u64, wide: bool) -> u64 {
    ensure_loaded();
    if out == 0 {
        return ERROR_INVALID_PARAMETER;
    }
    let path = match full_path(h, sub, wide) {
        Ok(p) => p,
        Err(e) => return e,
    };
    let exists = {
        let mut reg = REG.lock();
        // A person's own key exists as soon as they use it.
        if path.len() >= 2 && path[0] == "HKEY_USERS" && path[1] == person_key() {
            reg.root.make(&path[..2], false);
        }
        reg.root.walk(&path).is_some()
    };
    if !exists {
        return ERROR_FILE_NOT_FOUND;
    }
    write_u64(out, new_handle(path));
    OK
}

fn reg_open_key_ex(f: &mut Frame, wide: bool) -> u64 {
    open(arg(f, 0), arg(f, 1), arg(f, 4), wide)
}
fn reg_open_key_ex_a(f: &mut Frame) -> u64 {
    reg_open_key_ex(f, false)
}
fn reg_open_key_ex_w(f: &mut Frame) -> u64 {
    reg_open_key_ex(f, true)
}
fn reg_open_key_a(f: &mut Frame) -> u64 {
    open(arg(f, 0), arg(f, 1), arg(f, 2), false)
}
fn reg_open_key_w(f: &mut Frame) -> u64 {
    open(arg(f, 0), arg(f, 1), arg(f, 2), true)
}

fn create(h: u64, sub: u64, volatile: bool, out: u64, disposition: u64, wide: bool) -> u64 {
    ensure_loaded();
    if out == 0 {
        return ERROR_INVALID_PARAMETER;
    }
    let path = match full_path(h, sub, wide) {
        Ok(p) => p,
        Err(e) => return e,
    };
    if path.len() < 2 {
        return ERROR_ACCESS_DENIED; // no new top-level keys
    }
    let (created, top) = {
        let mut reg = REG.lock();
        // The first level that isn't there yet: what an uninstall takes away.
        let have = (0..=path.len()).rev().find(|&i| reg.root.walk(&path[..i]).is_some()).unwrap_or(0);
        let (_, created) = reg.root.make(&path, volatile);
        reg.dirty |= created;
        (created, have + 1)
    };
    if created && !volatile {
        crate::install::note_key(&path, top);
    }
    write_u64(out, new_handle(path));
    if disposition != 0 {
        write_u32(disposition, if created { 1 } else { 2 });
    }
    OK
}

fn reg_create_key_ex(f: &mut Frame, wide: bool) -> u64 {
    create(arg(f, 0), arg(f, 1), arg(f, 4) & 1 != 0, arg(f, 7), arg(f, 8), wide)
}
fn reg_create_key_ex_a(f: &mut Frame) -> u64 {
    reg_create_key_ex(f, false)
}
fn reg_create_key_ex_w(f: &mut Frame) -> u64 {
    reg_create_key_ex(f, true)
}
fn reg_create_key_a(f: &mut Frame) -> u64 {
    create(arg(f, 0), arg(f, 1), false, arg(f, 2), 0, false)
}
fn reg_create_key_w(f: &mut Frame) -> u64 {
    create(arg(f, 0), arg(f, 1), false, arg(f, 2), 0, true)
}

fn reg_close_key(f: &mut Frame) -> u64 {
    let h = arg(f, 0);
    let pid = current_pid();
    let removed = {
        let mut reg = REG.lock();
        match reg.handles.get(&h) {
            Some((p, _)) if *p == pid => reg.handles.remove(&h).is_some(),
            _ => false,
        }
    };
    if !removed && base_path(h).is_none() {
        return ERROR_INVALID_HANDLE;
    }
    save_if_changed();
    OK
}

fn reg_flush_key(f: &mut Frame) -> u64 {
    if base_path(arg(f, 0)).is_none() {
        return ERROR_INVALID_HANDLE;
    }
    save_if_changed();
    OK
}

/// Run `op` on the key at `path`, if it exists.
fn with_key<R>(path: &[String], op: impl FnOnce(&mut Key) -> R) -> Result<R, u64> {
    let mut reg = REG.lock();
    reg.root.walk_mut(path).map(op).ok_or(ERROR_FILE_NOT_FOUND)
}

fn query(path: &[String], name: &str, wide: bool) -> Result<(u32, Vec<u8>), u64> {
    with_key(path, |k| k.value(name).map(|v| (v.kind, to_app(v, wide))))?.ok_or(ERROR_FILE_NOT_FOUND)
}

fn reg_query_value_ex(f: &mut Frame, wide: bool) -> u64 {
    ensure_loaded();
    let (h, name, kind_ptr, buf, size_ptr) = (arg(f, 0), arg(f, 1), arg(f, 3), arg(f, 4), arg(f, 5));
    let Some(path) = base_path(h) else { return ERROR_INVALID_HANDLE };
    let Some(name) = name_arg(name, wide) else { return ERROR_INVALID_PARAMETER };
    match query(&path, &name, wide) {
        Ok((kind, data)) => {
            if kind_ptr != 0 {
                write_u32(kind_ptr, kind);
            }
            give_data(&data, buf, size_ptr)
        }
        Err(e) => e,
    }
}
fn reg_query_value_ex_a(f: &mut Frame) -> u64 {
    reg_query_value_ex(f, false)
}
fn reg_query_value_ex_w(f: &mut Frame) -> u64 {
    reg_query_value_ex(f, true)
}

fn set(path: &[String], name: &str, kind: u32, data_ptr: u64, size: u64, wide: bool) -> u64 {
    if size > 1024 * 1024 {
        return ERROR_INVALID_PARAMETER;
    }
    let data = if size == 0 {
        Vec::new()
    } else {
        match read_user(data_ptr, size) {
            Some(d) => d,
            None => return ERROR_INVALID_PARAMETER,
        }
    };
    let data = to_stored(kind, data, wide);
    let mut reg = REG.lock();
    let Some(k) = reg.root.walk_mut(path) else { return ERROR_FILE_NOT_FOUND };
    let volatile = k.volatile;
    k.set(name, kind, data);
    reg.dirty |= !volatile;
    OK
}

fn reg_set_value_ex(f: &mut Frame, wide: bool) -> u64 {
    ensure_loaded();
    let Some(path) = base_path(arg(f, 0)) else { return ERROR_INVALID_HANDLE };
    let Some(name) = name_arg(arg(f, 1), wide) else { return ERROR_INVALID_PARAMETER };
    set(&path, &name, arg(f, 3) as u32, arg(f, 4), arg(f, 5) as u32 as u64, wide)
}
fn reg_set_value_ex_a(f: &mut Frame) -> u64 {
    reg_set_value_ex(f, false)
}
fn reg_set_value_ex_w(f: &mut Frame) -> u64 {
    reg_set_value_ex(f, true)
}

/// RegSetKeyValue(key, subkey, value, type, data, size): creates the subkey if needed.
fn reg_set_key_value(f: &mut Frame, wide: bool) -> u64 {
    ensure_loaded();
    let path = match full_path(arg(f, 0), arg(f, 1), wide) {
        Ok(p) => p,
        Err(e) => return e,
    };
    let Some(name) = name_arg(arg(f, 2), wide) else { return ERROR_INVALID_PARAMETER };
    let (created, top) = {
        let mut reg = REG.lock();
        let have = (0..=path.len()).rev().find(|&i| reg.root.walk(&path[..i]).is_some()).unwrap_or(0);
        let (_, created) = reg.root.make(&path, false);
        reg.dirty |= created;
        (created, have + 1)
    };
    if created {
        crate::install::note_key(&path, top);
    }
    set(&path, &name, arg(f, 3) as u32, arg(f, 4), arg(f, 5) as u32 as u64, wide)
}
fn reg_set_key_value_a(f: &mut Frame) -> u64 {
    reg_set_key_value(f, false)
}
fn reg_set_key_value_w(f: &mut Frame) -> u64 {
    reg_set_key_value(f, true)
}

/// RegGetValue(key, subkey, value, flags, *type, data, *size).
fn reg_get_value(f: &mut Frame, wide: bool) -> u64 {
    ensure_loaded();
    let path = match full_path(arg(f, 0), arg(f, 1), wide) {
        Ok(p) => p,
        Err(e) => return e,
    };
    let Some(name) = name_arg(arg(f, 2), wide) else { return ERROR_INVALID_PARAMETER };
    let flags = arg(f, 3) as u32;
    let (kind_ptr, buf, size_ptr) = (arg(f, 4), arg(f, 5), arg(f, 6));
    let (kind, mut data) = match query(&path, &name, wide) {
        Ok(v) => v,
        Err(e) => return e,
    };
    let bit = match kind {
        0 => 1,
        REG_SZ => 2,
        REG_EXPAND_SZ => 4,
        3 => 8,
        REG_DWORD => 0x10,
        REG_MULTI_SZ => 0x20,
        REG_QWORD => 0x40,
        _ => 0,
    };
    if flags & 0xFFFF != 0xFFFF && flags & bit == 0 {
        return ERROR_UNSUPPORTED_TYPE;
    }
    // Strings come back NUL-terminated even if stored without one.
    if is_text(kind) {
        let unit = if wide { 2 } else { 1 };
        if data.len() < unit || data[data.len() - unit..].iter().any(|b| *b != 0) {
            data.extend(core::iter::repeat_n(0, unit));
        }
    }
    if kind_ptr != 0 {
        write_u32(kind_ptr, kind);
    }
    give_data(&data, buf, size_ptr)
}
fn reg_get_value_a(f: &mut Frame) -> u64 {
    reg_get_value(f, false)
}
fn reg_get_value_w(f: &mut Frame) -> u64 {
    reg_get_value(f, true)
}

fn reg_delete_value(f: &mut Frame, wide: bool) -> u64 {
    ensure_loaded();
    let Some(path) = base_path(arg(f, 0)) else { return ERROR_INVALID_HANDLE };
    let Some(name) = name_arg(arg(f, 1), wide) else { return ERROR_INVALID_PARAMETER };
    let mut reg = REG.lock();
    let Some(k) = reg.root.walk_mut(&path) else { return ERROR_FILE_NOT_FOUND };
    let before = k.values.len();
    k.values.retain(|v| !v.name.eq_ignore_ascii_case(&name));
    if k.values.len() == before {
        return ERROR_FILE_NOT_FOUND;
    }
    reg.dirty = true;
    OK
}
fn reg_delete_value_a(f: &mut Frame) -> u64 {
    reg_delete_value(f, false)
}
fn reg_delete_value_w(f: &mut Frame) -> u64 {
    reg_delete_value(f, true)
}

/// Delete key `h\sub`; with `tree`, also everything under it (RegDeleteTree; an empty
/// `sub` then empties `h` itself and keeps it).
fn delete_key(h: u64, sub: u64, wide: bool, tree: bool) -> u64 {
    ensure_loaded();
    let path = match full_path(h, sub, wide) {
        Ok(p) => p,
        Err(e) => return e,
    };
    let empty_sub = name_arg(sub, wide).is_some_and(|s| s.trim_matches('\\').is_empty());
    let mut reg = REG.lock();
    if tree && empty_sub {
        let Some(k) = reg.root.walk_mut(&path) else { return ERROR_FILE_NOT_FOUND };
        k.subkeys.clear();
        k.values.clear();
        reg.dirty = true;
        return OK;
    }
    if path.len() < 3 || empty_sub {
        return ERROR_ACCESS_DENIED; // the top keys and a person's own key stay
    }
    let (last, parent) = path.split_last().unwrap();
    let Some(p) = reg.root.walk_mut(parent) else { return ERROR_FILE_NOT_FOUND };
    let Some(i) = p.subkeys.iter().position(|k| k.name.eq_ignore_ascii_case(last)) else { return ERROR_FILE_NOT_FOUND };
    if !tree && !p.subkeys[i].subkeys.is_empty() {
        return ERROR_ACCESS_DENIED;
    }
    p.subkeys.remove(i);
    reg.dirty = true;
    OK
}

fn reg_delete_key_a(f: &mut Frame) -> u64 {
    delete_key(arg(f, 0), arg(f, 1), false, false)
}
fn reg_delete_key_w(f: &mut Frame) -> u64 {
    delete_key(arg(f, 0), arg(f, 1), true, false)
}
fn reg_delete_tree_a(f: &mut Frame) -> u64 {
    delete_key(arg(f, 0), arg(f, 1), false, true)
}
fn reg_delete_tree_w(f: &mut Frame) -> u64 {
    delete_key(arg(f, 0), arg(f, 1), true, true)
}

/// RegEnumKeyEx(key, index, name, *name_len, reserved, class, *class_len, *last_write).
fn enum_key(h: u64, index: u64, buf: u64, len_ptr: u64, wide: bool) -> u64 {
    ensure_loaded();
    let Some(path) = base_path(h) else { return ERROR_INVALID_HANDLE };
    let name = match with_key(&path, |k| k.subkeys.get(index as u32 as usize).map(|s| s.name.clone())) {
        Ok(Some(n)) => n,
        Ok(None) => return ERROR_NO_MORE_ITEMS,
        Err(e) => return e,
    };
    give_name(&name, buf, len_ptr, wide)
}

fn reg_enum_key_ex(f: &mut Frame, wide: bool) -> u64 {
    let r = enum_key(arg(f, 0), arg(f, 1), arg(f, 2), arg(f, 3), wide);
    if r == OK {
        if arg(f, 6) != 0 {
            write_u32(arg(f, 6), 0);
        }
        if arg(f, 7) != 0 {
            write_u64(arg(f, 7), 0);
        }
    }
    r
}
fn reg_enum_key_ex_a(f: &mut Frame) -> u64 {
    reg_enum_key_ex(f, false)
}
fn reg_enum_key_ex_w(f: &mut Frame) -> u64 {
    reg_enum_key_ex(f, true)
}

/// RegEnumKey(key, index, name, name_len): the length is a value, not a pointer.
fn reg_enum_key(f: &mut Frame, wide: bool) -> u64 {
    // Borrow a scratch u32 from the app's own stack shadow space for the length.
    let scratch = f.rsp + 8;
    if !write_u32(scratch, arg(f, 3) as u32) {
        return ERROR_INVALID_PARAMETER;
    }
    enum_key(arg(f, 0), arg(f, 1), arg(f, 2), scratch, wide)
}
fn reg_enum_key_a(f: &mut Frame) -> u64 {
    reg_enum_key(f, false)
}
fn reg_enum_key_w(f: &mut Frame) -> u64 {
    reg_enum_key(f, true)
}

/// RegEnumValue(key, index, name, *name_len, reserved, *type, data, *data_len).
fn reg_enum_value(f: &mut Frame, wide: bool) -> u64 {
    ensure_loaded();
    let Some(path) = base_path(arg(f, 0)) else { return ERROR_INVALID_HANDLE };
    let index = arg(f, 1) as u32 as usize;
    let found = match with_key(&path, |k| k.values.get(index).map(|v| (v.name.clone(), v.kind, to_app(v, wide)))) {
        Ok(Some(v)) => v,
        Ok(None) => return ERROR_NO_MORE_ITEMS,
        Err(e) => return e,
    };
    let (name, kind, data) = found;
    let r = give_name(&name, arg(f, 2), arg(f, 3), wide);
    if r != OK {
        return r;
    }
    if arg(f, 5) != 0 {
        write_u32(arg(f, 5), kind);
    }
    give_data(&data, arg(f, 6), arg(f, 7))
}
fn reg_enum_value_a(f: &mut Frame) -> u64 {
    reg_enum_value(f, false)
}
fn reg_enum_value_w(f: &mut Frame) -> u64 {
    reg_enum_value(f, true)
}

/// RegQueryInfoKey(key, class, *class_len, reserved, *subkeys, *max_subkey_len,
/// *max_class_len, *values, *max_value_name_len, *max_value_len, *security, *last_write).
fn reg_query_info_key(f: &mut Frame, wide: bool) -> u64 {
    ensure_loaded();
    let Some(path) = base_path(arg(f, 0)) else { return ERROR_INVALID_HANDLE };
    let info = with_key(&path, |k| {
        (
            k.subkeys.len(),
            k.subkeys.iter().map(|s| name_len(&s.name, wide)).max().unwrap_or(0),
            k.values.len(),
            k.values.iter().map(|v| name_len(&v.name, wide)).max().unwrap_or(0),
            k.values.iter().map(|v| to_app(v, wide).len()).max().unwrap_or(0),
        )
    });
    let Ok((subs, max_sub, vals, max_name, max_data)) = info else { return ERROR_FILE_NOT_FOUND };
    if arg(f, 2) != 0 {
        write_u32(arg(f, 2), 0);
    }
    for (i, v) in [(4, subs), (5, max_sub), (6, 0), (7, vals), (8, max_name), (9, max_data), (10, 0)] {
        if arg(f, i) != 0 {
            write_u32(arg(f, i), v as u32);
        }
    }
    if arg(f, 11) != 0 {
        write_u64(arg(f, 11), 0);
    }
    OK
}
fn reg_query_info_key_a(f: &mut Frame) -> u64 {
    reg_query_info_key(f, false)
}
fn reg_query_info_key_w(f: &mut Frame) -> u64 {
    reg_query_info_key(f, true)
}

pub static FUNCS: &[(&str, Func)] = &[
    ("RegOpenKeyExA", reg_open_key_ex_a),
    ("RegOpenKeyExW", reg_open_key_ex_w),
    ("RegOpenKeyA", reg_open_key_a),
    ("RegOpenKeyW", reg_open_key_w),
    ("RegCreateKeyExA", reg_create_key_ex_a),
    ("RegCreateKeyExW", reg_create_key_ex_w),
    ("RegCreateKeyA", reg_create_key_a),
    ("RegCreateKeyW", reg_create_key_w),
    ("RegCloseKey", reg_close_key),
    ("RegFlushKey", reg_flush_key),
    ("RegQueryValueExA", reg_query_value_ex_a),
    ("RegQueryValueExW", reg_query_value_ex_w),
    ("RegSetValueExA", reg_set_value_ex_a),
    ("RegSetValueExW", reg_set_value_ex_w),
    ("RegSetKeyValueA", reg_set_key_value_a),
    ("RegSetKeyValueW", reg_set_key_value_w),
    ("RegGetValueA", reg_get_value_a),
    ("RegGetValueW", reg_get_value_w),
    ("RegDeleteValueA", reg_delete_value_a),
    ("RegDeleteValueW", reg_delete_value_w),
    ("RegDeleteKeyA", reg_delete_key_a),
    ("RegDeleteKeyW", reg_delete_key_w),
    ("RegDeleteKeyExA", reg_delete_key_a),
    ("RegDeleteKeyExW", reg_delete_key_w),
    ("RegDeleteTreeA", reg_delete_tree_a),
    ("RegDeleteTreeW", reg_delete_tree_w),
    ("RegEnumKeyExA", reg_enum_key_ex_a),
    ("RegEnumKeyExW", reg_enum_key_ex_w),
    ("RegEnumKeyA", reg_enum_key_a),
    ("RegEnumKeyW", reg_enum_key_w),
    ("RegEnumValueA", reg_enum_value_a),
    ("RegEnumValueW", reg_enum_value_w),
    ("RegQueryInfoKeyA", reg_query_info_key_a),
    ("RegQueryInfoKeyW", reg_query_info_key_w),
];

// ---- For NT programs (src/nt/registry.rs): paths are NT names --------------------------------

/// `\Registry\Machine\X` / `\Registry\User\X` -> path from the root. A user's SID
/// (S-1-5-21-...) or `.Default` under \Registry\User is the signed-in person's key.
pub fn nt_path(nt: &str) -> Option<Vec<String>> {
    let parts: Vec<&str> = nt.split('\\').filter(|p| !p.is_empty()).collect();
    if parts.len() < 2 || !parts[0].eq_ignore_ascii_case("Registry") {
        return None;
    }
    let mut out = Vec::new();
    let rest = if parts[1].eq_ignore_ascii_case("Machine") {
        out.push(String::from("HKEY_LOCAL_MACHINE"));
        &parts[2..]
    } else if parts[1].eq_ignore_ascii_case("User") {
        out.push(String::from("HKEY_USERS"));
        if let Some(who) = parts.get(2) {
            out.push(if who.starts_with("S-1-5-21-") || who.eq_ignore_ascii_case(".Default") { person_key() } else { String::from(*who) });
        }
        parts.get(3..).unwrap_or(&[])
    } else {
        return None;
    };
    out.extend(rest.iter().map(|p| String::from(*p)));
    Some(out)
}

/// Is the key there? With `create`, make it (and say whether it was new).
pub fn nt_open(path: &[String], create: bool, volatile: bool) -> Option<bool> {
    ensure_loaded();
    let mut reg = REG.lock();
    if reg.root.walk(path).is_some() {
        return Some(false);
    }
    if !create || path.len() < 2 {
        return None;
    }
    // Like Windows: only the last level is made; the parent must be there.
    reg.root.walk(&path[..path.len() - 1])?;
    let (_, created) = reg.root.make(path, volatile);
    if !volatile {
        reg.dirty = true;
    }
    drop(reg);
    if created && !volatile {
        crate::install::note_key(path, path.len());
    }
    Some(created)
}

/// A value: (type, data as stored: text is UTF-16).
pub fn nt_value(path: &[String], name: &str) -> Option<(u32, Vec<u8>)> {
    ensure_loaded();
    let reg = REG.lock();
    reg.root.walk(path)?.value(name).map(|v| (v.kind, v.data.clone()))
}

/// The `index`th value: (name, type, data).
pub fn nt_value_at(path: &[String], index: usize) -> Option<(String, u32, Vec<u8>)> {
    ensure_loaded();
    let reg = REG.lock();
    reg.root.walk(path)?.values.get(index).map(|v| (v.name.clone(), v.kind, v.data.clone()))
}

/// The `index`th sub-key's name.
pub fn nt_subkey_at(path: &[String], index: usize) -> Option<String> {
    ensure_loaded();
    let reg = REG.lock();
    reg.root.walk(path)?.subkeys.get(index).map(|k| k.name.clone())
}

/// (sub-keys, longest sub-key name, values, longest value name, largest data), names in UTF-16 bytes.
pub fn nt_counts(path: &[String]) -> Option<(u32, u32, u32, u32, u32)> {
    ensure_loaded();
    let reg = REG.lock();
    let k = reg.root.walk(path)?;
    let w = |s: &str| s.encode_utf16().count() as u32 * 2;
    Some((
        k.subkeys.len() as u32,
        k.subkeys.iter().map(|s| w(&s.name)).max().unwrap_or(0),
        k.values.len() as u32,
        k.values.iter().map(|v| w(&v.name)).max().unwrap_or(0),
        k.values.iter().map(|v| v.data.len() as u32).max().unwrap_or(0),
    ))
}

pub fn nt_set_value(path: &[String], name: &str, kind: u32, data: Vec<u8>) -> bool {
    ensure_loaded();
    let mut reg = REG.lock();
    let Some(k) = reg.root.walk_mut(path) else { return false };
    let volatile = k.volatile;
    k.set(name, kind, data);
    if !volatile {
        reg.dirty = true;
    }
    true
}

pub fn nt_delete_value(path: &[String], name: &str) -> bool {
    ensure_loaded();
    let mut reg = REG.lock();
    let Some(k) = reg.root.walk_mut(path) else { return false };
    let before = k.values.len();
    k.values.retain(|v| !v.name.eq_ignore_ascii_case(name));
    let gone = k.values.len() != before;
    reg.dirty |= gone;
    gone
}

/// Delete a key with no sub-keys. Err(true): it has sub-keys.
pub fn nt_delete_key(path: &[String]) -> Result<(), bool> {
    ensure_loaded();
    if path.len() < 3 {
        return Err(false); // never the top keys
    }
    let mut reg = REG.lock();
    let parent = reg.root.walk_mut(&path[..path.len() - 1]).ok_or(false)?;
    let i = parent.subkeys.iter().position(|k| k.name.eq_ignore_ascii_case(&path[path.len() - 1])).ok_or(false)?;
    if !parent.subkeys[i].subkeys.is_empty() {
        return Err(true);
    }
    parent.subkeys.remove(i);
    reg.dirty = true;
    Ok(())
}

/// Save now if anything changed (NtFlushKey, a program ending).
pub fn nt_flush() {
    save_if_changed();
}
