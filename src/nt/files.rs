//! Files, the console and sections (file mappings, DLL images) for NT programs.
//!
//! Paths: C:\windows\system32\X and C:\windows\X are Wine's DLLs in \ZARUS\WINE\;
//! any other C:\ path goes through the same sandbox as our own programs
//! (user::files::stick_path: C:\ is the program's private folder unless the person
//! allows the whole stick; \EFI and \ZARUS never writable, *.BIN never readable).
//! Files a program may change are held in memory once, for all who have them open, and
//! saved a moment after a change (live.rs).
//! \Device\ConDrv is the console: what programs write to it appears in the Terminal.

use super::live::{self, Live};
use super::*;
use alloc::sync::Arc;

/// The folder of Wine's DLLs and data files.
pub fn wine_dir() -> String {
    crate::store::wine_dir()
}

/// The 3D driver (apps/gpu3d): programs load it from system32, as on Windows. It comes with
/// Wine from zStore, or with the system.
fn vulkan() -> String {
    if crate::sysfiles::there(crate::sysfiles::WINE) { String::from("ZARUS\\GPU\\VULKAN-1.DLL") } else { alloc::format!("{}\\GPU\\VULKAN-1.DLL", wine_dir()) }
}

/// Is the 3D driver installed?
pub fn has_vulkan() -> bool {
    matches!(crate::user::files::lookup(&vulkan()), Ok((_, Some(e))) if e.size != 0)
}

#[derive(Clone)]
pub struct OpenFile {
    /// Path on the stick ("" for the console), and the NT name it was opened by.
    pub path: String,
    pub nt_name: String,
    /// The contents of a file that isn't changed: a system file, or the first bytes
    /// of a big one.
    pub data: Arc<Vec<u8>>,
    /// Any other file: its contents, shared with everyone who has it open.
    pub live: Option<Arc<Live>>,
    pub pos: u64,
    pub dir: bool,
    /// 0 = a file, 1 = console input, 2 = console output.
    pub console: u8,
    /// Opened for changing; delete when closed.
    pub writable: bool,
    pub delete: bool,
    /// For a folder: the name pattern of NtQueryDirectoryFile (set by its first call).
    pub mask: Option<String>,
    /// ... and what was found then: a program that deletes files while it goes through
    /// them must not miss any.
    pub listing: Option<Arc<Vec<crate::fat::DirEntry>>>,
    /// Size of a big file opened for reading: `data` then holds only its first
    /// HEAD bytes, and the rest is read from the stick when asked for (0 = whole in `data`).
    pub big: u64,
    /// Opened without the right to read it (attributes only): its size, with nothing
    /// in `data` (reads give nothing).
    pub meta: u64,
    /// The completion port its finished reads and writes are reported to, and the key;
    /// no report for those that finish at once (as all do here) if `quiet`.
    pub port: Option<(u64, u64)>,
    pub quiet: bool,
}

/// Files bigger than this, opened only for reading, aren't held whole in kernel memory
/// (Chrome's chrome.dll is 360 MB; the kernel heap is 256 MB).
const BIG: u64 = 8 << 20;
const HEAD: usize = 64 << 10;

impl OpenFile {
    pub fn console(nt: &str, out: bool) -> OpenFile {
        OpenFile { path: String::new(), nt_name: String::from(nt), data: Arc::new(Vec::new()), live: None, pos: 0, dir: false, console: if out { 2 } else { 1 }, writable: out, delete: false, mask: None, listing: None, big: 0, meta: 0, port: None, quiet: false }
    }

    pub fn size(&self) -> u64 {
        if let Some(l) = &self.live { l.size() } else if self.big != 0 { self.big } else if self.meta != 0 { self.meta } else { self.data.len() as u64 }
    }

    /// Where it is on the disk now (someone may have renamed it since).
    pub fn path_now(&self) -> String {
        self.live.as_ref().map_or_else(|| self.path.clone(), |l| l.path())
    }
}

#[derive(Clone)]
pub struct Section {
    /// The file's bytes, or for a big file only its first HEAD bytes (then `big` is
    /// its size and `path` where it is on the stick).
    pub data: Arc<Vec<u8>>,
    /// A section without a file (shared memory): its pages, which every view maps.
    pub shared: Option<Arc<SharedPages>>,
    /// What this handle may do (SECTION_MAP_READ 4, SECTION_MAP_WRITE 2, ...).
    pub access: u32,
    pub big: u64,
    pub path: String,
    pub image: bool,
    pub size: u64,
    pub nt_name: String,
    /// SEC_IMAGE_NO_EXECUTE: an image view only to look at (Chromium maps chrome.dll
    /// this way first to read it ahead, then loads it for real).
    pub no_exec: bool,
}

/// The memory of a section without a file. Pages are made when first mapped and
/// freed when the last handle and view let go of it.
pub struct SharedPages {
    pages: spin::Mutex<Vec<u64>>,
    /// The file they are the contents of, if any.
    file: Option<alloc::sync::Weak<Live>>,
}

impl SharedPages {
    pub fn new(n: usize) -> SharedPages {
        SharedPages { pages: spin::Mutex::new(alloc::vec![0u64; n]), file: None }
    }

    pub fn of_file(file: alloc::sync::Weak<Live>) -> SharedPages {
        SharedPages { pages: spin::Mutex::new(Vec::new()), file: Some(file) }
    }

    /// Look at or change the list of pages (0: not made yet, all zeros).
    pub fn with<R>(&self, f: impl FnOnce(&mut Vec<u64>) -> R) -> R {
        interrupts::without_interrupts(|| f(&mut self.pages.lock()))
    }

    /// A view a program could write to went away, or was flushed: its file changed.
    pub fn written(&self) {
        if let Some(l) = self.file.as_ref().and_then(|f| f.upgrade()) {
            l.touched();
        }
    }

    /// The physical pages for page indexes `first .. first + n` (made if needed).
    pub fn get(&self, first: usize, n: usize) -> Option<Vec<u64>> {
        interrupts::without_interrupts(|| {
            let mut p = self.pages.lock();
            let end = first.checked_add(n)?;
            if end > p.len() {
                if self.file.is_none() {
                    return None;
                }
                p.resize(end, 0); // (the end of a file never written so far)
            }
            for i in first..end {
                if p[i] == 0 {
                    p[i] = crate::memory::paging::shared_frame()?;
                }
            }
            Some(p[first..end].to_vec())
        })
    }
}

impl Drop for SharedPages {
    fn drop(&mut self) {
        let pages = core::mem::take(self.pages.get_mut());
        for f in pages.into_iter().filter(|&f| f != 0) {
            interrupts::without_interrupts(|| crate::memory::frames::FRAMES.lock().free(f));
        }
    }
}

/// Section rights with GENERIC_* and MAXIMUM_ALLOWED turned into the specific ones.
pub fn section_access(a: u32) -> u32 {
    let mut r = a & 0x00FF_FFFF;
    if a & 0x8000_0000 != 0 {
        r |= 0x2_0005; // GENERIC_READ: query + map read
    }
    if a & 0x4000_0000 != 0 {
        r |= 0x2_0002; // GENERIC_WRITE: map write
    }
    if a & 0x2000_0000 != 0 {
        r |= 0x2_0008; // GENERIC_EXECUTE: map execute
    }
    if a & 0x1000_0000 != 0 || a & 0x0200_0000 != 0 {
        r |= 0xF_001F; // GENERIC_ALL, MAXIMUM_ALLOWED
    }
    r
}

enum Target {
    Stick(String),
    Console,
}

/// Where an NT path points.
fn target(nt: &str, writing: bool, quiet: bool) -> Option<Target> {
    let p = nt.replace('/', "\\");
    let lower = p.to_ascii_lowercase();
    if lower.starts_with("\\device\\condrv") || lower == "\\??\\conin$" || lower == "\\??\\conout$" || lower == "\\??\\con" {
        return Some(Target::Console);
    }
    let rest = ["\\??\\", "\\\\?\\", "\\dosdevices\\", "\\global??\\"].iter().find_map(|pre| lower.starts_with(pre).then(|| &p[pre.len()..]))?;
    let rl = rest.to_ascii_lowercase();
    if !rl.starts_with("c:\\") && rl != "c:" {
        return None;
    }
    let inside = &rest[2.min(rest.len())..].trim_start_matches('\\');
    let il = inside.to_ascii_lowercase();
    // (The disk's folders have a real "..": it must not lead out of \ZARUS\WINE.)
    if (il == "windows" || il.starts_with("windows\\")) && il.split('\\').any(|p| p == "..") {
        return None;
    }
    // 32-bit DLLs (for WoW64) are in WINE\I386; wow64.dll itself sends 32-bit code's
    // system32 to syswow64.
    if il.starts_with("windows\\syswow64\\") {
        return Some(Target::Stick(alloc::format!("{}\\I386\\{}", wine_dir(), &inside["windows\\syswow64\\".len()..])));
    }
    if il == "windows\\syswow64" {
        return Some(Target::Stick(alloc::format!("{}\\I386", wine_dir())));
    }
    // (Chromium looks for the driver beside itself only.)
    if il == "windows\\system32\\vulkan-1.dll" || il.strip_suffix("\\vulkan-1.dll").is_some_and(crate::user::web::is_engine_folder) {
        return Some(Target::Stick(vulkan()));
    }
    for pre in ["windows\\system32\\", "windows\\"] {
        if let Some(name) = il.strip_prefix(pre) {
            let _ = name;
            return Some(Target::Stick(alloc::format!("{}\\{}", wine_dir(), &inside[pre.len()..])));
        }
    }
    if il == "windows" || il == "windows\\system32" {
        return Some(Target::Stick(wine_dir()));
    }
    let lock = super::lock::mine();
    if lock != super::lock::Lock::None {
        return super::lock::file(lock, inside, writing).map(Target::Stick);
    }
    // The stick, through the sandbox. Opening C:\ itself (every program's current
    // folder at start) doesn't ask: it's the private folder unless already allowed.
    if inside.is_empty() {
        return Some(Target::Stick(crate::user::sandbox::jail_quiet().unwrap_or_default()));
    }
    // The loader's look-ups (manifests, side-by-side .local folders, DLLs next to the
    // program) don't ask either: they only look in the private folder.
    let probe = [".manifest", ".local", ".dll", ".config"].iter().any(|e| il.ends_with(e));
    let own = crate::user::with_process(|p| p.app_dir.to_ascii_lowercase()).unwrap_or_default();
    let in_own = !own.is_empty() && il.starts_with(&own) && il[own.len()..].starts_with('\\');
    // Nor do look-ups that only ask whether something exists (NtQueryAttributesFile):
    // KeePass waited two minutes at every start on an unanswered Files question
    // (Surface, 2026-12-20) for one such check.
    if (probe || quiet) && !writing && !il.contains("..") && !in_own {
        if let Some(j) = crate::user::sandbox::jail_quiet() {
            return Some(Target::Stick(alloc::format!("{j}\\{inside}")));
        }
    }
    crate::user::files::stick_path(&alloc::format!("C:\\{inside}"), writing).ok().map(Target::Stick)
}

/// OBJECT_ATTRIBUTES -> full NT name (with RootDirectory, if any).
pub fn object_name(attr: u64) -> Option<String> {
    let name = read_unicode(read_u64(attr + 0x10)?)?;
    let root = read_u64(attr + 8).unwrap_or(0);
    if root != 0 {
        if let Some(Object::File(f)) = object(root) {
            return Some(alloc::format!("{}\\{}", f.nt_name.trim_end_matches('\\'), name));
        }
    }
    Some(name)
}

pub fn iosb(ptr: u64, status: Status, info: u64) {
    if ptr != 0 {
        write_u64(ptr, status as u64);
        write_u64(ptr + 8, info);
    }
}

pub fn trace() -> bool {
    with_nt(|p| p.trace).unwrap_or(false)
}

const FILE_OPENED: u64 = 1;
const FILE_CREATED: u64 = 2;
const FILE_OVERWRITTEN: u64 = 3;
const STATUS_OBJECT_NAME_COLLISION: Status = 0xC000_0035;
const STATUS_OBJECT_NAME_INVALID: Status = 0xC000_0033;
/// Access rights that change a file: GENERIC_WRITE/ALL, WRITE_DATA, APPEND_DATA,
/// WRITE_EA, WRITE_ATTRIBUTES, DELETE, MAXIMUM_ALLOWED.
/// Access rights that read a file's contents (or map it): READ_DATA, EXECUTE,
/// GENERIC_READ/EXECUTE/ALL, MAXIMUM_ALLOWED.
const READ_ACCESS: u32 = 0x1 | 0x20 | 0x8000_0000 | 0x2000_0000 | 0x1000_0000 | 0x0200_0000;
const WRITE_ACCESS: u32 = 0x4000_0000 | 0x1000_0000 | 0x2 | 0x4 | 0x10 | 0x100 | 0x1_0000 | 0x0200_0000;

/// Open or create a file, folder or the console. `disposition`: 0 supersede, 1 open,
/// 2 create, 3 open-if, 4 overwrite, 5 overwrite-if. Returns the file and what happened.
fn open(nt: &str, want_dir: Option<bool>, access: u32, disposition: u32) -> Result<(OpenFile, u64), Status> {
    open_as(nt, want_dir, access, disposition, false)
}

/// open(); `quiet`: only looking (attributes), never asks the Files question.
fn open_as(nt: &str, want_dir: Option<bool>, access: u32, disposition: u32, quiet: bool) -> Result<(OpenFile, u64), Status> {
    let writing = access & WRITE_ACCESS != 0 || disposition != 1;
    let t = target(nt, writing, quiet).ok_or(if writing { STATUS_ACCESS_DENIED } else { STATUS_OBJECT_PATH_NOT_FOUND })?;
    let path = match t {
        Target::Console => {
            let out = !nt.to_ascii_lowercase().contains("input") && !nt.to_ascii_lowercase().ends_with("conin$");
            return Ok((OpenFile::console(nt, out), FILE_OPENED));
        }
        Target::Stick(path) => path,
    };
    let system = is_system_file(&path);
    if system && (access & (WRITE_ACCESS & !0x0200_0000) != 0 || disposition != 1) {
        return Err(STATUS_ACCESS_DENIED); // C:\windows is every program's: nobody changes it
    }
    let writing = writing && !system; // (it asked for whatever it may have)
    // In memory already? Then what the disk says may be out of date.
    let mut live = if path.is_empty() || system { None } else { live::find(&path) };
    if let Some(l) = &live {
        l.ready();
    }
    let e = match &live {
        Some(_) => None,
        None => crate::user::files::lookup(&path).map_err(|_| STATUS_OBJECT_PATH_NOT_FOUND)?.1,
    };
    let exists = path.is_empty() || e.is_some() || live.is_some();
    let mut is_dir = path.is_empty() || e.as_ref().is_some_and(|e| e.is_dir);
    let size = live.as_ref().map_or(e.as_ref().map_or(0, |e| e.size as u64), |l| l.size());
    let mut how = FILE_OPENED;
    let mut data = Arc::new(Vec::new());
    let mut big = 0;
    let mut meta = 0;
    if !exists {
        if matches!(disposition, 1 | 4) {
            return Err(STATUS_OBJECT_NAME_NOT_FOUND);
        }
        is_dir = want_dir == Some(true);
        if is_dir {
            match crate::user::files::create_dir(&path) {
                // (Another thread made it just now.)
                Err(183) if disposition == 2 => return Err(STATUS_OBJECT_NAME_COLLISION),
                Ok(()) | Err(183) => {}
                Err(_) => return Err(STATUS_ACCESS_DENIED),
            }
        } else {
            let name = path.rsplit('\\').next().unwrap_or("");
            if name.is_empty() || name.chars().any(|c| c < ' ' || "<>:\"/|?*".contains(c)) {
                return Err(STATUS_OBJECT_NAME_INVALID);
            }
            live = match live::create(&path) {
                Some(l) => Some(l),
                None if disposition == 2 => return Err(STATUS_OBJECT_NAME_COLLISION),
                None => live::find(&path),
            };
        }
        how = FILE_CREATED;
    } else {
        if disposition == 2 {
            return Err(STATUS_OBJECT_NAME_COLLISION);
        }
        match want_dir {
            Some(true) if !is_dir => return Err(0xC000_0103), // STATUS_NOT_A_DIRECTORY
            Some(false) if is_dir => return Err(0xC000_00BA), // STATUS_FILE_IS_A_DIRECTORY
            _ => {}
        }
        if is_dir && writing && access & 0x1_0000 == 0 && disposition != 1 && disposition != 3 {
            return Err(0xC000_00BA);
        }
        let first = e.as_ref().map_or(0, |e| e.first);
        if is_dir {
        } else if matches!(disposition, 0 | 4 | 5) {
            how = FILE_OVERWRITTEN;
            let l = match live {
                Some(l) => l,
                None => live::load(&path, first, 0)?, // (its old contents aren't needed)
            };
            l.set_size(0);
            l.touched();
            live = Some(l);
        } else if !writing && access & READ_ACCESS == 0 {
            // Only its attributes are wanted (NtQueryAttributesFile, or a handle that
            // can't read): reading a whole DLL to say how big it is took seconds.
            meta = size;
            live = None;
        } else if live.is_some() {
        } else if system && !writing {
            if size > BIG {
                (data, big) = (head_of(&path)?, size);
            } else {
                data = system_file(&path, first, size as u32)?;
            }
        } else if !writing && size > BIG {
            (data, big) = (head_of(&path)?, size);
        } else {
            live = Some(live::load(&path, first, size as u32)?);
        }
    }
    Ok((OpenFile { path, nt_name: String::from(nt), data, live, pos: 0, dir: is_dir, console: 0, writable: writing && !is_dir, delete: false, mask: None, listing: None, big, meta, port: None, quiet: false }, how))
}

/// The first HEAD bytes of a big file.
fn head_of(path: &str) -> Result<Arc<Vec<u8>>, Status> {
    let mut data = alloc::vec![0u8; HEAD];
    crate::user::files::read_range(path, 0, &mut data).map_err(|_| 0xC000_0185u32)?; // STATUS_IO_DEVICE_ERROR
    Ok(Arc::new(data))
}

/// Read-only opens of system files (\\ZARUS\\: Wine's DLLs and data, which programs
/// can't change) share one copy in memory. Wine's loader opens a DLL file again at
/// every LoadLibrary of it, loaded or not (CryptoAPI loads rsaenh.dll for each hash
/// it makes: hundreds of times while checking certificates), and reading it from the
/// stick each time took ~0.2 s.
static SYSTEM_FILES: Mutex<BTreeMap<String, (u32, u32, Arc<Vec<u8>>)>> = Mutex::new(BTreeMap::new());
const SYSTEM_FILES_MAX: usize = 96 << 20;

/// Let go of the copies no program uses now (they are read again when needed). Returns
/// their bytes. They stay in the kernel heap otherwise, long after the last program ended.
pub fn forget_system_files() -> usize {
    let unused: Vec<_> = interrupts::without_interrupts(|| {
        let mut m = SYSTEM_FILES.lock();
        let keys: Vec<String> = m.iter().filter(|(_, (_, _, d))| Arc::strong_count(d) == 1).map(|(k, _)| k.clone()).collect();
        keys.iter().filter_map(|k| m.remove(k)).collect()
    });
    unused.iter().map(|(_, _, d)| d.len()).sum()
}

fn is_system_file(path: &str) -> bool {
    path.len() > crate::sysfiles::DIR.len() + 1
        && path[..crate::sysfiles::DIR.len()].eq_ignore_ascii_case(crate::sysfiles::DIR)
        && path.as_bytes()[crate::sysfiles::DIR.len()] == b'\\'
}

/// Is `path` a folder of Zarus OS itself (\ZARUS, \EFI) or something in one? No program
/// deletes, moves or replaces those.
fn is_ours(path: &str) -> bool {
    let top = path.split('\\').find(|p| !p.is_empty()).unwrap_or("");
    top.eq_ignore_ascii_case(crate::sysfiles::DIR) || top.eq_ignore_ascii_case("EFI")
}

/// A system file's contents; `first`/`size` (its first cluster and size) tell a file
/// an update replaced from the copy kept.
fn system_file(path: &str, first: u32, size: u32) -> Result<Arc<Vec<u8>>, Status> {
    let key = path.to_ascii_lowercase();
    if let Some((f, n, d)) = interrupts::without_interrupts(|| SYSTEM_FILES.lock().get(&key).cloned()) {
        if f == first && n == size {
            return Ok(d);
        }
    }
    let d = Arc::new(crate::user::files::read_file(path).map_err(|_| 0xC000_0185u32)?.unwrap_or_default());
    interrupts::without_interrupts(|| {
        let mut m = SYSTEM_FILES.lock();
        let held: usize = m.iter().filter(|(k, _)| **k != key).map(|(_, (_, _, d))| d.len()).sum();
        if held + d.len() <= SYSTEM_FILES_MAX {
            m.insert(key, (first, size, d.clone()));
        }
    });
    Ok(d)
}

fn open_common(out: u64, attr: u64, io: u64, access: u32, options: u32, disposition: u32) -> Status {
    let Some(nt) = object_name(attr) else { return STATUS_INVALID_PARAMETER };
    let lock = super::lock::mine();
    use super::lock::{Lock, refused};
    if !matches!(lock, Lock::None | Lock::Network) && nt.to_ascii_lowercase().starts_with("\\device\\afd") {
        refused("a socket");
        return STATUS_ACCESS_DENIED;
    }
    if nt.eq_ignore_ascii_case("\\Device\\Afd") || nt.to_ascii_lowercase().starts_with("\\device\\afd\\") {
        write_u64(out, new_handle(super::afd::open()));
        iosb(io, 0, FILE_OPENED);
        return 0;
    }
    if crate::gpu::drm::is_device(&nt) {
        if !matches!(lock, Lock::None | Lock::Drawing) {
            refused("the graphics chip");
            return STATUS_ACCESS_DENIED;
        }
        return match crate::gpu::drm::open() {
            Some(id) => {
                if lock == Lock::Drawing {
                    crate::gpu::uses::pages_start();
                }
                write_u64(out, new_handle(Object::Gpu(id)));
                iosb(io, 0, FILE_OPENED);
                0
            }
            None => 0xC000_000E, // STATUS_NO_SUCH_DEVICE
        };
    }
    if let Some(name) = super::pipes::pipe_name(&nt) {
        let r = super::pipes::open(&name, options);
        if trace() {
            crate::cprint!(crate::framebuffer::colors::DIM, "  [nt] open pipe {name}: {}\n", if r.is_ok() { "ok" } else { "no" });
        }
        return match r {
            Ok(o) => {
                write_u64(out, new_handle(o));
                iosb(io, 0, FILE_OPENED);
                0
            }
            Err(s) => s,
        };
    }
    let want_dir = if options & 1 != 0 { Some(true) } else if options & 0x40 != 0 { Some(false) } else { None };
    let t0 = crate::time::rdtsc();
    let r = open(&nt, want_dir, access, disposition);
    super::prof::file_open(&nt, crate::time::rdtsc() - t0, r.is_ok());
    if trace() {
        crate::cprint!(crate::framebuffer::colors::DIM, "  [nt] open {nt} (access {access:#x}, disposition {disposition}): {}\n", match &r { Ok(_) => "ok", Err(_) => "no" });
    }
    match r {
        Ok((mut file, how)) => {
            file.delete = options & 0x1000 != 0 && !is_ours(&file.path); // FILE_DELETE_ON_CLOSE
            write_u64(out, new_handle(Object::File(file)));
            iosb(io, 0, how);
            0
        }
        Err(s) => s,
    }
}

/// A handle to a file was closed (or its program ended). Changes are saved by live.rs.
pub fn closed(file: &OpenFile) {
    if file.delete {
        let _ = live::delete(&file.path_now());
    }
}

/// NtOpenFile(*handle, access, attr, *iosb, share, options)
pub fn open_file(f: &mut NtFrame) -> Status {
    open_common(arg(f, 0), arg(f, 2), arg(f, 3), arg(f, 1) as u32, arg(f, 5) as u32, 1)
}

/// NtCreateFile(*handle, access, attr, *iosb, alloc, attributes, share, disposition, options, ea, ealen)
pub fn create_file(f: &mut NtFrame) -> Status {
    open_common(arg(f, 0), arg(f, 2), arg(f, 3), arg(f, 1) as u32, arg(f, 8) as u32, arg(f, 7) as u32)
}

fn file_of(h: u64) -> Option<OpenFile> {
    match object(h)? {
        Object::File(f) => Some(f),
        _ => None,
    }
}

/// NtReadFile(handle, event, apc, ctx, *iosb, buf, len, *offset, key)
pub fn read_file(f: &mut NtFrame) -> Status {
    let a = super::afd::Async { handle: arg(f, 0), event: arg(f, 1), apc_ctx: arg(f, 3), iosb: arg(f, 4) };
    super::starts(a.event);
    let (buf, len) = (arg(f, 5), arg(f, 6) & 0xFFFF_FFFF);
    if let Some(Object::Pipe { id, server }) = object(a.handle) {
        return super::pipes::read(id, server, &a, buf, len);
    }
    let s = read_now(a.handle, a.iosb, buf, len, arg(f, 7));
    finished(&a, s);
    s
}

/// A read or write of a file has finished (they all do at once): set its event, and
/// tell the completion port. One that failed only returns its error.
fn finished(a: &super::afd::Async, s: Status) {
    if s != 0 {
        return;
    }
    super::signal_event(a.event);
    let Some(file) = file_of(a.handle).filter(|f| !f.quiet && a.apc_ctx != 0) else { return };
    if let Some((port, key)) = file.port {
        let n = read_u64(a.iosb + 8).unwrap_or(0);
        super::iocp::post(port, (key, a.apc_ctx, s, n));
    }
}

fn read_now(h: u64, io: u64, buf: u64, len: u64, poff: u64) -> Status {
    let Some(file) = file_of(h) else { return STATUS_INVALID_HANDLE };
    if file.console != 0 {
        iosb(io, STATUS_END_OF_FILE, 0);
        return STATUS_END_OF_FILE;
    }
    let off = match poff.checked_sub(0).and_then(|p| if p == 0 { None } else { read_u64(p) }) {
        Some(o) if o as i64 >= 0 => o,
        _ => file.pos,
    };
    if file.big != 0 {
        return read_big(&file, h, io, buf, len, off);
    }
    let size = file.size();
    if off >= size {
        iosb(io, STATUS_END_OF_FILE, 0);
        return STATUS_END_OF_FILE;
    }
    let n = len.min(size - off);
    let ok = match &file.live {
        None => crate::user::write_user(buf, &file.data[off as usize..(off + n) as usize]),
        Some(l) => {
            let mut part = alloc::vec![0u8; n.min(1 << 20) as usize];
            (0..n).step_by(1 << 20).all(|at| {
                let k = (n - at).min(1 << 20) as usize;
                l.read(off + at, &mut part[..k]);
                crate::user::write_user(buf + at, &part[..k])
            })
        }
    };
    if !ok {
        return STATUS_ACCESS_VIOLATION;
    }
    with_nt(|p| {
        if let Some(Object::File(o)) = p.handles.get_mut(&h) {
            o.pos = off + n;
        }
    });
    iosb(io, 0, n);
    0
}

/// NtReadFile on a big file: from the stick, a piece at a time.
fn read_big(file: &OpenFile, h: u64, io: u64, buf: u64, len: u64, off: u64) -> Status {
    if off >= file.big {
        iosb(io, STATUS_END_OF_FILE, 0);
        return STATUS_END_OF_FILE;
    }
    let n = len.min(file.big - off);
    if stream_to_user(&file.path, off, buf, n).is_err() {
        return 0xC000_0185; // STATUS_IO_DEVICE_ERROR
    }
    with_nt(|p| {
        if let Some(Object::File(o)) = p.handles.get_mut(&h) {
            o.pos = off + n;
        }
    });
    iosb(io, 0, n);
    0
}

/// Copy `n` bytes of a stick file from `off` to a program's memory, 1 MiB at a time.
fn stream_to_user(path: &str, off: u64, to: u64, n: u64) -> Result<(), Status> {
    let mut chunk = alloc::vec![0u8; (n.min(1 << 20)) as usize];
    let mut done = 0;
    while done < n {
        let k = (n - done).min(chunk.len() as u64) as usize;
        let got = crate::user::files::read_range(path, off + done, &mut chunk[..k]).map_err(|_| 0xC000_0185u32)?;
        if got == 0 {
            break;
        }
        if !crate::user::write_user(to + done, &chunk[..got]) {
            return Err(STATUS_ACCESS_VIOLATION);
        }
        done += got as u64;
    }
    Ok(())
}

/// NtWriteFile(handle, event, apc, ctx, *iosb, buf, len, *offset, key)
pub fn write_file(f: &mut NtFrame) -> Status {
    let a = super::afd::Async { handle: arg(f, 0), event: arg(f, 1), apc_ctx: arg(f, 3), iosb: arg(f, 4) };
    super::starts(a.event);
    let (buf, len) = (arg(f, 5), arg(f, 6) & 0xFFFF_FFFF);
    if let Some(Object::Pipe { id, server }) = object(a.handle) {
        return super::pipes::write(id, server, &a, buf, len);
    }
    let s = write_now(a.handle, a.iosb, buf, len, arg(f, 7));
    finished(&a, s);
    s
}

fn write_now(h: u64, io: u64, buf: u64, len: u64, poff: u64) -> Status {
    let Some(file) = file_of(h) else { return STATUS_INVALID_HANDLE };
    let Some(b) = crate::user::read_user(buf, len.min(64 << 20)) else { return STATUS_ACCESS_VIOLATION };
    if file.console == 2 {
        let text: String = String::from_utf8_lossy(&b).chars().filter(|&c| c != '\r').collect();
        if with_nt(|p| p.gui).unwrap_or(false) {
            use core::fmt::Write;
            x86_64::instructions::interrupts::without_interrupts(|| {
                let _ = crate::serial::SERIAL.lock().write_str(&text);
            });
        } else {
            crate::term::program_text(&text);
        }
        iosb(io, 0, len);
        return 0;
    }
    if !file.writable {
        return STATUS_ACCESS_DENIED;
    }
    // Offset: given, or -1 (0xFFFFFFFF_FFFFFFFF) = at the end, or -2/none = current.
    let given = if poff != 0 { read_u64(poff) } else { None };
    let Some(l) = &file.live else { return STATUS_ACCESS_DENIED };
    let off = match given {
        Some(u64::MAX) => None,
        Some(v) if (v as i64) >= 0 => Some(v),
        _ => Some(file.pos),
    };
    let Some(off) = l.write(off, &b) else {
        crate::println!("  [wine] write to {} refused: too big, or no memory", l.path());
        return 0xC000_007F; // STATUS_DISK_FULL
    };
    with_nt(|p| {
        if let Some(Object::File(o)) = p.handles.get_mut(&h) {
            o.pos = off + b.len() as u64;
        }
    });
    iosb(io, 0, len);
    0
}

/// NtFlushBuffersFile(handle, *iosb)
pub fn flush_buffers_file(f: &mut NtFrame) -> Status {
    let (h, io) = (arg(f, 0), arg(f, 1));
    if let Some(Object::Pipe { id, server }) = object(h) {
        let s = super::pipes::flush(id, server);
        iosb(io, s, 0);
        return s;
    }
    // (On its way: live.rs saves changes within half a second, many flushes as one.
    // Chromium's databases flush hundreds of times while it starts.)
    if file_of(h).is_none() {
        return STATUS_INVALID_HANDLE;
    }
    iosb(io, 0, 0);
    0
}

fn attributes(file: &OpenFile) -> u32 {
    if file.console != 0 {
        0x80
    } else if file.dir {
        0x10
    } else if file.path.to_ascii_uppercase().starts_with("ZARUS") {
        0x21 // archive, read-only
    } else {
        0x20
    }
}

fn basic_info(file: &OpenFile) -> Vec<u8> {
    let mut b = alloc::vec![0u8; 0x28];
    let t = 134_118_144_000_000_000u64; // 2026-01-01 (no file times yet)
    for k in 0..4 {
        b[k * 8..k * 8 + 8].copy_from_slice(&t.to_le_bytes());
    }
    b[0x20..0x24].copy_from_slice(&attributes(file).to_le_bytes());
    b
}

fn network_open_info(file: &OpenFile) -> Vec<u8> {
    let mut b = basic_info(file)[..0x20].to_vec();
    let size = file.size();
    b.extend_from_slice(&size.next_multiple_of(4096).to_le_bytes());
    b.extend_from_slice(&size.to_le_bytes());
    b.extend_from_slice(&attributes(file).to_le_bytes());
    b.extend_from_slice(&0u32.to_le_bytes());
    b
}

/// NtQueryAttributesFile(attr, *FILE_BASIC_INFORMATION)
pub fn query_attributes_file(f: &mut NtFrame) -> Status {
    let Some(nt) = object_name(arg(f, 0)) else { return STATUS_INVALID_PARAMETER };
    let t0 = crate::time::rdtsc();
    let r = open_as(&nt, None, 0x80, 1, true);
    super::prof::file_open(&nt, crate::time::rdtsc() - t0, r.is_ok());
    match r.map(|r| r.0) {
        Ok(file) => give(arg(f, 1), 0x28, 0, &basic_info(&file)),
        Err(s) => s,
    }
}

pub fn query_full_attributes_file(f: &mut NtFrame) -> Status {
    let Some(nt) = object_name(arg(f, 0)) else { return STATUS_INVALID_PARAMETER };
    let t0 = crate::time::rdtsc();
    let r = open_as(&nt, None, 0x80, 1, true);
    super::prof::file_open(&nt, crate::time::rdtsc() - t0, r.is_ok());
    match r.map(|r| r.0) {
        Ok(file) => give(arg(f, 1), 0x38, 0, &network_open_info(&file)),
        Err(s) => s,
    }
}

/// NtQueryInformationFile(handle, *iosb, buf, len, class)
pub fn query_information_file(f: &mut NtFrame) -> Status {
    let (h, io, buf, len, class) = (arg(f, 0), arg(f, 1), arg(f, 2), arg(f, 3), arg(f, 4) as u32);
    if let Some(Object::Pipe { id, server }) = object(h) {
        return match super::pipes::query(id, server, class) {
            Some(Ok(b)) => {
                let s = give(buf, len, 0, &b);
                iosb(io, s, b.len().min(len as usize) as u64);
                s
            }
            Some(Err(s)) => s,
            None => STATUS_INVALID_INFO_CLASS,
        };
    }
    let Some(file) = file_of(h) else { return STATUS_INVALID_HANDLE };
    let size = file.size();
    let b: Vec<u8> = match class {
        4 => basic_info(&file),
        5 => {
            let mut b = alloc::vec![0u8; 0x18];
            b[0..8].copy_from_slice(&size.next_multiple_of(4096).to_le_bytes());
            b[8..16].copy_from_slice(&size.to_le_bytes());
            b[16..20].copy_from_slice(&1u32.to_le_bytes());
            b[21] = file.dir as u8;
            b
        }
        14 => file.pos.to_le_bytes().to_vec(),
        // FileEndOfFileInformation (Wine answers it; the side-by-side manifest reader asks).
        20 => size.to_le_bytes().to_vec(),
        34 => network_open_info(&file),
        35 => {
            let mut b = attributes(&file).to_le_bytes().to_vec();
            b.extend_from_slice(&0u32.to_le_bytes());
            b
        }
        18 => {
            // FILE_ALL_INFORMATION: basic, standard, internal (id), EA size, access,
            // position, mode, alignment, then the name as class 9.
            let mut b = basic_info(&file);
            let mut st = alloc::vec![0u8; 0x18];
            st[0..8].copy_from_slice(&size.next_multiple_of(4096).to_le_bytes());
            st[8..16].copy_from_slice(&size.to_le_bytes());
            st[16..20].copy_from_slice(&1u32.to_le_bytes());
            st[21] = file.dir as u8;
            b.extend_from_slice(&st);
            b.extend_from_slice(&0u64.to_le_bytes()); // IndexNumber
            b.extend_from_slice(&0u32.to_le_bytes()); // EaSize
            b.extend_from_slice(&0x0012_019Fu32.to_le_bytes()); // AccessFlags
            b.extend_from_slice(&file.pos.to_le_bytes());
            b.extend_from_slice(&0u32.to_le_bytes()); // Mode
            b.extend_from_slice(&0u32.to_le_bytes()); // AlignmentRequirement
            let dos = file.nt_name.trim_start_matches("\\??\\");
            let name = utf16(dos.get(2..).unwrap_or(dos));
            b.extend_from_slice(&(name.len() as u32).to_le_bytes());
            b.extend_from_slice(&name);
            b
        }
        9 => {
            // FILE_NAME_INFORMATION: path without the drive
            let dos = file.nt_name.trim_start_matches("\\??\\");
            let name = utf16(dos.get(2..).unwrap_or(dos));
            let mut b = (name.len() as u32).to_le_bytes().to_vec();
            b.extend_from_slice(&name);
            b
        }
        _ => return STATUS_INVALID_INFO_CLASS,
    };
    if (len as usize) < b.len() {
        // Name queries give what fits.
        if (class == 9 && len >= 4) || (class == 18 && len >= 0x68) {
            crate::user::write_user(buf, &b[..len as usize]);
            iosb(io, STATUS_BUFFER_OVERFLOW, len);
            return STATUS_BUFFER_OVERFLOW;
        }
        return STATUS_INFO_LENGTH_MISMATCH;
    }
    if !crate::user::write_user(buf, &b) {
        return STATUS_ACCESS_VIOLATION;
    }
    iosb(io, 0, b.len() as u64);
    0
}

/// NtQueryDirectoryFile(handle, event, apc, apc_ctx, *iosb, buf, len, class,
/// single, *mask, restart): the folder's entries, from where the last call stopped
/// (the handle's position counts entries).
pub fn query_directory_file(f: &mut NtFrame) -> Status {
    const STATUS_NO_MORE_FILES: Status = 0x8000_0006;
    const STATUS_NO_SUCH_FILE: Status = 0xC000_000F;
    let (h, event, io, buf, len) = (arg(f, 0), arg(f, 1), arg(f, 4), arg(f, 5), arg(f, 6) as u32 as usize);
    let (class, single, mask_ptr, restart) = (arg(f, 7) as u32, arg(f, 8) as u8 != 0, arg(f, 9), arg(f, 10) as u8 != 0);
    let Some(file) = file_of(h) else { return STATUS_INVALID_HANDLE };
    if !file.dir {
        return STATUS_INVALID_PARAMETER;
    }
    // Where the name starts in each kind of entry.
    let name_at = match class {
        1 => 0x40,  // FileDirectoryInformation
        2 => 0x44,  // FileFullDirectoryInformation
        3 => 0x5E,  // FileBothDirectoryInformation
        12 => 0x0C, // FileNamesInformation
        37 => 0x68, // FileIdBothDirectoryInformation
        38 => 0x50, // FileIdFullDirectoryInformation
        _ => return STATUS_INVALID_INFO_CLASS,
    };
    let first = file.mask.is_none();
    let mask = match (&file.mask, mask_ptr) {
        (Some(m), _) => m.clone(),
        (None, 0) => String::from("*"),
        (None, p) => read_unicode(p).filter(|m| !m.is_empty()).unwrap_or_else(|| String::from("*")),
    };
    let list = match file.listing {
        Some(l) if !restart => l,
        _ => {
            let Ok(mut l) = live::list_folder(&file.path) else { return STATUS_OBJECT_PATH_NOT_FOUND };
            l.retain(|e| crate::user::files::wildcard(&mask, &e.name));
            Arc::new(l)
        }
    };
    let mut at = if restart { 0 } else { file.pos as usize };
    let mut out: Vec<u8> = Vec::new();
    let mut last = None;
    let t = 134_118_144_000_000_000u64;
    while at < list.len() {
        let e = &list[at];
        let name = utf16(&e.name);
        let mut d = alloc::vec![0u8; name_at];
        d.extend_from_slice(&name);
        while d.len() % 8 != 0 {
            d.push(0);
        }
        if class == 12 {
            d[4..8].copy_from_slice(&(at as u32).to_le_bytes());
            d[8..12].copy_from_slice(&(name.len() as u32).to_le_bytes());
        } else {
            d[4..8].copy_from_slice(&(at as u32).to_le_bytes());
            for k in 0..4 {
                d[8 + k * 8..16 + k * 8].copy_from_slice(&t.to_le_bytes());
            }
            let size = if e.is_dir { 0 } else { e.size as u64 };
            d[0x28..0x30].copy_from_slice(&size.to_le_bytes());
            d[0x30..0x38].copy_from_slice(&size.next_multiple_of(4096).to_le_bytes());
            let attr: u32 = if e.is_dir { 0x10 } else if file.path.to_ascii_uppercase().starts_with("ZARUS") { 0x21 } else { 0x20 };
            d[0x38..0x3C].copy_from_slice(&attr.to_le_bytes());
            d[0x3C..0x40].copy_from_slice(&(name.len() as u32).to_le_bytes());
            if class == 37 || class == 38 {
                let id_at = if class == 37 { 0x60 } else { 0x48 };
                d[id_at..id_at + 8].copy_from_slice(&(e.first as u64).to_le_bytes());
            }
            if class == 3 || class == 37 {
                // The 8.3 alias, as "NAME.EXT".
                let s = &e.short;
                let base: String = s[0..8].iter().map(|&c| c as char).collect::<String>().trim_end().into();
                let ext: String = s[8..11].iter().map(|&c| c as char).collect::<String>().trim_end().into();
                let short = if ext.is_empty() { base } else { alloc::format!("{base}.{ext}") };
                if !short.eq_ignore_ascii_case(&e.name) {
                    let su = utf16(&short);
                    let n = su.len().min(24);
                    d[0x44] = n as u8;
                    d[0x46..0x46 + n].copy_from_slice(&su[..n]);
                }
            }
        }
        if out.len() + name_at + name.len() > len {
            break;
        }
        if let Some(l) = last {
            let off = (out.len() - l) as u32;
            out[l..l + 4].copy_from_slice(&off.to_le_bytes());
        }
        last = Some(out.len());
        let keep = (name_at + name.len()).max(d.len().min(len - out.len()));
        out.extend_from_slice(&d[..keep]);
        at += 1;
        if single {
            break;
        }
    }
    with_nt(|p| {
        if let Some(Object::File(o)) = p.handles.get_mut(&h) {
            o.pos = at as u64;
            o.mask = Some(mask.clone());
            o.listing = Some(list.clone());
        }
    });
    let status = if out.is_empty() {
        if at < list.len() { STATUS_BUFFER_OVERFLOW } else if first && list.is_empty() { STATUS_NO_SUCH_FILE } else { STATUS_NO_MORE_FILES }
    } else {
        0
    };
    if !out.is_empty() && !crate::user::write_user(buf, &out) {
        return STATUS_ACCESS_VIOLATION;
    }
    iosb(io, status, out.len() as u64);
    if event != 0 {
        super::signal_event(event);
    }
    status
}

/// NtSetInformationFile(handle, *iosb, buf, len, class): only the position, for now.
pub fn set_information_file(f: &mut NtFrame) -> Status {
    let (h, io, buf, class) = (arg(f, 0), arg(f, 1), arg(f, 2), arg(f, 4) as u32);
    let v = read_u64(buf).unwrap_or(0);
    if let Some(Object::Pipe { id, server }) = object(h) {
        let s = super::pipes::set(id, server, class, buf).unwrap_or(0);
        iosb(io, s, 0);
        return s;
    }
    if let Some(Object::Socket(id)) = object(h) {
        let s = match class {
            // FileCompletionInformation {port, key}
            30 => super::afd::set_completion(id, super::iocp::port_of(v), read_u64(buf + 8).unwrap_or(0)),
            // FileIoCompletionNotificationInformation (1 = skip the port on success)
            41 => super::afd::set_skip_on_success(id, v & 1 != 0),
            _ => 0,
        };
        iosb(io, s, 0);
        return s;
    }
    if class == 10 || class == 65 {
        let r = rename(h, buf);
        if r == 0 {
            iosb(io, 0, 0);
        }
        return r;
    }
    if matches!(class, 13 | 64) && v & 1 != 0 {
        // A folder with something in it stays (RemoveDirectory).
        if let Some(d) = file_of(h).filter(|f| f.dir) {
            if live::list_folder(&d.path).is_ok_and(|l| l.iter().any(|e| e.name != "." && e.name != "..")) {
                return 0xC000_0101; // STATUS_DIRECTORY_NOT_EMPTY
            }
        }
    }
    if class == 19 || class == 20 {
        // FileAllocationInformation / FileEndOfFileInformation
        let Some(file) = file_of(h) else { return STATUS_INVALID_HANDLE };
        let Some(l) = file.live.as_ref().filter(|_| file.writable) else { return STATUS_ACCESS_DENIED };
        if (class == 20 || v < l.size()) && !l.set_size(v) {
            return 0xC000_007F; // STATUS_DISK_FULL
        }
        iosb(io, 0, 0);
        return 0;
    }
    let (port, key) = if class == 30 { (super::iocp::port_of(v), read_u64(buf + 8).unwrap_or(0)) } else { (None, 0) };
    let r = with_nt(|p| match p.handles.get_mut(&h) {
        Some(Object::File(o)) => match class {
            14 => {
                o.pos = v; // FilePositionInformation
                0
            }
            13 | 64 if (o.writable || o.dir) && !is_ours(&o.path) => {
                // FileDispositionInformation(Ex): delete when closed
                o.delete = v & 1 != 0;
                0
            }
            13 | 64 => STATUS_ACCESS_DENIED,
            30 => {
                // FileCompletionInformation: port, key
                match port {
                    Some(id) => {
                        o.port = Some((id, key));
                        0
                    }
                    None => STATUS_INVALID_HANDLE,
                }
            }
            41 => {
                // FileIoCompletionNotificationInformation: 1 = nothing for what finishes at once
                o.quiet = v & 1 != 0;
                0
            }
            4 => 0, // FileBasicInformation: times and attributes aren't kept yet
            _ => STATUS_NOT_SUPPORTED,
        },
        _ => STATUS_INVALID_HANDLE,
    })
    .unwrap_or(STATUS_INVALID_HANDLE);
    if r == 0 {
        iosb(io, 0, 0);
    }
    r
}

/// FileRenameInformation(Ex) {replace (BOOLEAN, or flags with bit 1), root, name length, name}:
/// live::rename does it.
fn rename(h: u64, buf: u64) -> Status {
    let Some(o) = file_of(h) else { return STATUS_INVALID_HANDLE };
    if o.console != 0 || o.path.is_empty() || !(o.writable || o.dir) {
        return STATUS_ACCESS_DENIED;
    }
    let replace = read_u32(buf).unwrap_or(0) & 1 != 0;
    let root = read_u64(buf + 8).unwrap_or(0);
    let len = u64::from(read_u32(buf + 16).unwrap_or(0)).min(2048);
    let Some(raw) = crate::user::read_user(buf + 20, len) else { return STATUS_ACCESS_VIOLATION };
    let w: Vec<u16> = raw.chunks(2).map(|c| u16::from_le_bytes([c[0], c.get(1).copied().unwrap_or(0)])).collect();
    let mut name = String::from_utf16_lossy(&w);
    if root != 0 {
        if let Some(Object::File(d)) = object(root) {
            name = alloc::format!("{}\\{}", d.nt_name.trim_end_matches('\\'), name);
        }
    } else if !name.starts_with('\\') {
        // A bare name: in the same folder.
        let dir = o.nt_name.rsplit_once('\\').map(|(d, _)| d).unwrap_or("");
        name = alloc::format!("{dir}\\{name}");
    }
    let Some(Target::Stick(to)) = target(&name, true, false) else { return STATUS_ACCESS_DENIED };
    let from = o.path_now();
    if to.is_empty() || is_ours(&from) || is_ours(&to) {
        return STATUS_ACCESS_DENIED;
    }
    match live::rename(&from, &to, replace) {
        Ok(()) => {
            with_nt(|p| {
                if let Some(Object::File(f)) = p.handles.get_mut(&h) {
                    f.path = to.clone();
                    f.nt_name = name.clone();
                }
            });
            0
        }
        Err(2) | Err(3) => 0xC000_0034, // STATUS_OBJECT_NAME_NOT_FOUND
        Err(183) | Err(80) => 0xC000_0035, // STATUS_OBJECT_NAME_COLLISION
        Err(5) => STATUS_ACCESS_DENIED,
        Err(_) => 0xC000_0001,
    }
}

/// NtQueryVolumeInformationFile(handle, *iosb, buf, len, class)
pub fn query_volume_information_file(f: &mut NtFrame) -> Status {
    let (h, io, buf, len, class) = (arg(f, 0), arg(f, 1), arg(f, 2), arg(f, 3), arg(f, 4) as u32);
    let Some(file) = file_of(h) else { return STATUS_INVALID_HANDLE };
    let b: Vec<u8> = match class {
        4 => {
            // FILE_FS_DEVICE_INFORMATION: console, or a disk
            let mut b = (if file.console != 0 { 0x50u32 } else { 7 }).to_le_bytes().to_vec();
            b.extend_from_slice(&0u32.to_le_bytes());
            b
        }
        3 => {
            // FILE_FS_SIZE_INFORMATION: units in all, free; sectors a unit, bytes a sector
            let (total, free) = crate::user::files::space().unwrap_or((0, 0));
            let free = live::room_in(&file.path).map_or(free, |room| free.min(room));
            let mut b = (total / 4096).to_le_bytes().to_vec();
            b.extend_from_slice(&(free / 4096).to_le_bytes());
            b.extend_from_slice(&8u32.to_le_bytes());
            b.extend_from_slice(&512u32.to_le_bytes());
            b
        }
        5 => {
            // FILE_FS_ATTRIBUTE_INFORMATION: FAT32
            let name = utf16("FAT32");
            let mut b = 0x0000_0006u32.to_le_bytes().to_vec(); // case preserved + unicode names
            b.extend_from_slice(&255u32.to_le_bytes());
            b.extend_from_slice(&(name.len() as u32).to_le_bytes());
            b.extend_from_slice(&name);
            b
        }
        _ => return STATUS_INVALID_INFO_CLASS,
    };
    let r = give(buf, len, 0, &b);
    iosb(io, r, b.len() as u64);
    r
}

/// NtFsControlFile(handle, event, apc, ctx, *iosb, code, in, inlen, out, outlen): named pipes.
/// A file's id (16 bytes), the same for every open of the same stick path.
fn file_id(path: &str) -> [u8; 16] {
    let mut out = [0u8; 16];
    for (k, seed) in [0xcbf2_9ce4_8422_2325u64, 0x8422_2325_cbf2_9ce4].into_iter().enumerate() {
        let h = path.bytes().fold(seed, |h, b| (h ^ u64::from(b.to_ascii_lowercase())).wrapping_mul(0x100_0000_01b3));
        out[k * 8..k * 8 + 8].copy_from_slice(&h.to_le_bytes());
    }
    out
}

pub fn fs_control_file(f: &mut NtFrame) -> Status {
    let (h, io, code, inb, inlen, outb, outlen) = (arg(f, 0), arg(f, 4), arg(f, 5) as u32, arg(f, 6), arg(f, 7) & 0xFFFF_FFFF, arg(f, 8), arg(f, 9) & 0xFFFF_FFFF);
    let a = super::afd::Async { handle: h, event: arg(f, 1), apc_ctx: arg(f, 3), iosb: io };
    super::starts(a.event);
    let s = match object(h) {
        Some(Object::Pipe { id, server }) => super::pipes::fs_control(id, server, &a, code, inb, inlen, outb, outlen),
        Some(Object::Directory(d)) if d.eq_ignore_ascii_case("\\Device\\NamedPipe") => super::pipes::fs_control(0, false, &a, code, inb, inlen, outb, outlen),
        // FSCTL_GET_OBJECT_ID: a file's lasting id. Wine's loader asks it at every
        // LoadLibrary to find a DLL that is already loaded; without it, it mapped the
        // whole DLL again each time (CryptoAPI: 5,000 times while checking certificates).
        Some(Object::File(file)) if code == 0x9_009C && !file.path.is_empty() => {
            let id = file_id(&file.path);
            let mut b = alloc::vec![0u8; 64];
            b[..16].copy_from_slice(&id);
            let s = give(outb, outlen, 0, &b);
            iosb(io, s, b.len().min(outlen as usize) as u64);
            s
        }
        Some(_) => STATUS_NOT_SUPPORTED,
        None => STATUS_INVALID_HANDLE,
    };
    if trace() {
        crate::cprint!(crate::framebuffer::colors::DIM, "  [nt] fsctl {code:#x} on {h:#x}: {s:#x}\n");
    }
    s
}

pub fn device_io_control_file(f: &mut NtFrame) -> Status {
    let (h, event, io, code, inb, inlen, outb, outlen) = (arg(f, 0), arg(f, 1), arg(f, 4), arg(f, 5) as u32, arg(f, 6), arg(f, 7) & 0xFFFF_FFFF, arg(f, 8), arg(f, 9) & 0xFFFF_FFFF);
    if let Some(Object::Socket(id)) = object(h) {
        let a = super::afd::Async { handle: h, event, apc_ctx: arg(f, 3), iosb: io };
        super::starts(a.event);
        let (s, info) = super::afd::ioctl(id, code, inb, inlen, outb, outlen, &a);
        if s != STATUS_PENDING {
            super::afd::finished(id, &a, s, info, true);
        }
        if trace() {
            crate::cprint!(crate::framebuffer::colors::DIM, "  [nt] socket request {code:#x}: {s:#x} ({info} bytes)\n");
        }
        return s;
    }
    if let Some(Object::Gpu(id)) = object(h) {
        // The 3D driver's requests: Linux's errno in Information on failure.
        let r = crate::gpu::drm::ioctl(id, code, inb, inlen);
        let (s, info) = match r {
            Ok(()) => (0, inlen),
            Err(e) => (0xC000_0001, e as u64), // STATUS_UNSUCCESSFUL
        };
        iosb(io, s, info);
        let _ = (outb, outlen, event);
        return s;
    }
    let s = match file_of(h) {
        Some(file) if file.console != 0 && code >> 16 == 0x50 => console_ioctl(file.console, (code >> 2) & 0xFFF, io, inb, inlen, outb, outlen),
        Some(_) => STATUS_NOT_SUPPORTED,
        None => STATUS_INVALID_HANDLE,
    };
    if trace() {
        crate::cprint!(crate::framebuffer::colors::DIM, "  [nt] ioctl {code:#x} on {h:#x}: {s:#x}\n");
    }
    s
}

/// The console driver's requests (Wine's condrv.h) that kernelbase uses for
/// GetConsoleMode / WriteConsole and friends.
fn console_ioctl(kind: u8, func: u32, io: u64, inb: u64, inlen: u64, outb: u64, outlen: u64) -> Status {
    match func {
        0 => {
            // GET_MODE: input = processed + line + echo; output = processed + wrap
            if outlen < 4 {
                return STATUS_BUFFER_TOO_SMALL;
            }
            write_u32(outb, if kind == 1 { 7 } else { 3 });
            iosb(io, 0, 4);
            0
        }
        1 | 18 | 21 => {
            iosb(io, 0, 0); // SET_MODE, SET_TITLE, FLUSH: nothing to keep
            0
        }
        30 | 31 if kind == 2 => {
            // WRITE_CONSOLE (UTF-16) / WRITE_FILE (bytes)
            let Some(b) = crate::user::read_user(inb, inlen.min(1 << 20)) else { return STATUS_ACCESS_VIOLATION };
            let text: String = if func == 30 {
                let units: Vec<u16> = b.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
                char::decode_utf16(units).map(|c| c.unwrap_or('?')).collect()
            } else {
                String::from_utf8_lossy(&b).into_owned()
            };
            let text: String = text.chars().filter(|&c| c != '\r').collect();
            crate::term::program_text(&text);
            // WRITE_CONSOLE answers with how many characters were written.
            if func == 30 && outlen >= 4 {
                write_u32(outb, (inlen / 2) as u32);
                iosb(io, 0, 4);
            } else {
                iosb(io, 0, inlen);
            }
            0
        }
        _ => STATUS_NOT_SUPPORTED,
    }
}

// ---- Sections -------------------------------------------------------------------------------

/// NtCreateSection(*handle, access, attr, *size, protect, attributes, file)
pub fn create_section(f: &mut NtFrame) -> Status {
    let (out, psize, attrs, fh) = (arg(f, 0), arg(f, 3), arg(f, 5) as u32, arg(f, 6));
    let access = section_access(arg(f, 1) as u32);
    let s = if fh != 0 {
        let Some(mut file) = file_of(fh) else { return STATUS_INVALID_HANDLE };
        let image = attrs & 0x0100_0000 != 0;
        if let Some(l) = &file.live {
            if !image {
                // A handle that may not write the file gives no way to write it.
                let protect = arg(f, 4) as u32 & 0xFF;
                if matches!(protect, 0x04 | 0x40) && !file.writable {
                    return STATUS_ACCESS_DENIED;
                }
                let access = if matches!(protect, 0x04 | 0x40) { access } else { access & !2 };
                // Its own pages: every view, and every program that has it open, shares them.
                let want = if psize != 0 { read_u64(psize).unwrap_or(0) } else { 0 };
                let size = l.size();
                if want.max(size) == 0 {
                    return 0xC000_011E; // STATUS_MAPPED_FILE_SIZE_ZERO
                }
                if want > size && !(file.writable && l.set_size(want)) {
                    return 0xC000_0040; // STATUS_SECTION_TOO_BIG
                }
                let s = Section { data: Arc::new(Vec::new()), shared: Some(l.pages.clone()), access, big: 0, path: l.path(), image, size: if want != 0 { want } else { size }, nt_name: file.nt_name.clone(), no_exec: false };
                write_u64(out, new_handle(Object::Section(s)));
                return 0;
            }
            if l.size() > BIG {
                // A big DLL just written: load it from the disk like any other.
                l.save();
                file.big = l.size();
                file.path = l.path();
                file.data = match head_of(&file.path) {
                    Ok(d) => d,
                    Err(e) => return e,
                };
            } else {
                file.data = Arc::new(l.whole());
            }
            file.live = None;
        }
        if image && file.data.get(0..2) != Some(b"MZ") {
            return 0xC000_007B; // STATUS_INVALID_IMAGE_FORMAT
        }
        // Google's Widevine module (Netflix's copy protection, which a browser downloads
        // itself) faults while it starts on our layer, and the browser runs as one
        // process: it took Brave down with it, and Brave then crashed at every start.
        // It isn't loaded; the browser carries on and the site says protected video
        // isn't available. (Nothing of the module is changed or looked into.)
        if image && file.path.rsplit(['\\', '/']).next().is_some_and(|n| n.eq_ignore_ascii_case("widevinecdm.dll")) {
            crate::println!("[wine] widevinecdm.dll isn't loaded: Widevine doesn't run on Zarus OS yet, so protected video (Netflix) can't play");
            return 0xC000_007B; // STATUS_INVALID_IMAGE_FORMAT
        }
        let no_exec = image && attrs & 0x1000_0000 != 0;
        // A DLL (or program) about to be mapped to run: check it first. Big files
        // (only their head is in memory) aren't checked here yet.
        if image && !no_exec && file.big == 0 && crate::malscan::guard_cached(&file.path, &file.data).is_err() {
            return crate::malscan::STATUS_VIRUS_INFECTED;
        }
        Section { size: file.size(), data: file.data.clone(), shared: None, access, big: file.big, path: file.path.clone(), image, nt_name: file.nt_name.clone(), no_exec }
    } else {
        let size = if psize != 0 { read_u64(psize).unwrap_or(0) } else { 0 };
        if size == 0 {
            return STATUS_INVALID_PARAMETER;
        }
        if size > 4 << 30 {
            return 0xC000_0017; // STATUS_NO_MEMORY
        }
        let shared = Some(Arc::new(SharedPages::new(size.div_ceil(4096) as usize)));
        Section { data: Arc::new(Vec::new()), shared, access, big: 0, path: String::new(), image: false, size, nt_name: String::new(), no_exec: false }
    };
    write_u64(out, new_handle(Object::Section(s)));
    0
}

fn section_of(h: u64) -> Option<Section> {
    match object(h)? {
        Object::Section(s) => Some(s),
        _ => None,
    }
}

pub(super) fn u16_at(d: &[u8], o: usize) -> u16 {
    d.get(o..o + 2).map_or(0, |b| u16::from_le_bytes([b[0], b[1]]))
}
pub(super) fn u32_at(d: &[u8], o: usize) -> u32 {
    d.get(o..o + 4).map_or(0, |b| u32::from_le_bytes(b.try_into().unwrap()))
}
fn u64_at(d: &[u8], o: usize) -> u64 {
    d.get(o..o + 8).map_or(0, |b| u64::from_le_bytes(b.try_into().unwrap()))
}

/// SECTION_IMAGE_INFORMATION from a PE file's headers.
pub fn image_information(d: &[u8], base: u64) -> Vec<u8> {
    let pe = u32_at(d, 0x3C) as usize;
    let opt = pe + 24;
    let pe32 = u16_at(d, opt) == 0x10B;
    let mut b = alloc::vec![0u8; 0x40];
    let preferred = if base != 0 { base } else if pe32 { u32_at(d, opt + 28) as u64 } else { u64_at(d, opt + 24) };
    let entry = u32_at(d, opt + 16) as u64;
    b[0..8].copy_from_slice(&(if entry != 0 { preferred + entry } else { 0 }).to_le_bytes());
    let (reserve, commit) = if pe32 { (u32_at(d, opt + 72) as u64, u32_at(d, opt + 76) as u64) } else { (u64_at(d, opt + 72), u64_at(d, opt + 80)) };
    b[0x10..0x18].copy_from_slice(&reserve.to_le_bytes()); // stack reserve
    b[0x18..0x20].copy_from_slice(&commit.to_le_bytes()); // stack commit
    b[0x20..0x24].copy_from_slice(&(u16_at(d, opt + 68) as u32).to_le_bytes()); // subsystem
    b[0x24..0x26].copy_from_slice(&u16_at(d, opt + 50).to_le_bytes()); // minor subsystem version
    b[0x26..0x28].copy_from_slice(&u16_at(d, opt + 48).to_le_bytes()); // major
    b[0x28..0x2A].copy_from_slice(&u16_at(d, opt + 40).to_le_bytes()); // major OS version
    b[0x2A..0x2C].copy_from_slice(&u16_at(d, opt + 42).to_le_bytes());
    b[0x2C..0x2E].copy_from_slice(&u16_at(d, pe + 22).to_le_bytes()); // characteristics
    b[0x2E..0x30].copy_from_slice(&u16_at(d, opt + 70).to_le_bytes()); // dll characteristics
    b[0x30..0x32].copy_from_slice(&u16_at(d, pe + 4).to_le_bytes()); // machine
    b[0x32] = 1; // contains code
    b[0x34..0x38].copy_from_slice(&u32_at(d, opt + if pe32 { 88 } else { 104 }).to_le_bytes()); // loader flags
    b[0x38..0x3C].copy_from_slice(&(d.len() as u32).to_le_bytes());
    b[0x3C..0x40].copy_from_slice(&u32_at(d, opt + 64).to_le_bytes()); // checksum
    b
}

/// Write an image's new address into its header (so ntdll sees it is in place).
pub fn set_header_base(pml4: u64, base: u64, d: &[u8]) {
    let pe = u32_at(d, 0x3C) as u64;
    let pe32 = u16_at(d, pe as usize + 24) == 0x10B;
    let at = base + pe + 24 + if pe32 { 28 } else { 24 };
    if let Some(phys) = crate::memory::paging::user_phys(pml4, at) {
        // SAFETY: the image's own header page, just mapped; physical memory is identity mapped.
        unsafe {
            if pe32 {
                (phys as *mut u32).write_unaligned(base as u32)
            } else {
                (phys as *mut u64).write_unaligned(base)
            }
        };
    }
}

pub fn image_information_of_exe(buf: u64, len: u64, pret: u64) -> Status {
    let base = crate::user::with_process(|p| p.image_base).unwrap_or(0);
    let Some(head) = crate::user::read_user(base, 0x1000) else { return STATUS_INVALID_PARAMETER };
    give(buf, len, pret, &image_information(&head, base))
}

/// NtQuerySection(handle, class, buf, len, *returned)
pub fn query_section(f: &mut NtFrame) -> Status {
    let (h, class, buf, len, pret) = (arg(f, 0), arg(f, 1) as u32, arg(f, 2), arg(f, 3), arg(f, 4));
    let Some(s) = section_of(h) else { return STATUS_INVALID_HANDLE };
    match class {
        0 => {
            let mut b = alloc::vec![0u8; 0x18];
            b[8..12].copy_from_slice(&(if s.image { 0x0100_0000u32 } else { 0x0800_0000 }).to_le_bytes());
            b[16..24].copy_from_slice(&s.size.to_le_bytes());
            give(buf, len, pret, &b)
        }
        1 if s.image => give(buf, len, pret, &image_information(&s.data, 0)),
        _ => STATUS_INVALID_PARAMETER,
    }
}

/// Map a PE image (Windows' way: sections in place, relocated); returns (base, size).
pub fn map_image(data: &[u8], nt_name: &str, top_down: bool) -> Result<(u64, u64, bool), Status> {
    let mut read_at = |off: u64, dst: &mut [u8]| -> Result<(), String> {
        let src = data.get(off as usize..off as usize + dst.len()).ok_or_else(|| String::from("cut short"))?;
        dst.copy_from_slice(src);
        Ok(())
    };
    map_image_from(data, &mut read_at, nt_name, top_down, None)
}

/// map_image with the file's bytes from `read_at`; `head` holds every header (for a
/// big file only its start is in memory). 32-bit images (WoW64) are handled too.
/// `place`: the address to use if it's free.
pub(super) fn map_image_from(head: &[u8], read_at: &mut dyn FnMut(u64, &mut [u8]) -> Result<(), String>, nt_name: &str, top_down: bool, place: Option<u64>) -> Result<(u64, u64, bool), Status> {
    let pml4 = pml4();
    let pe = u32_at(head, 0x3C) as usize;
    let size = (u32_at(head, pe + 24 + 56) as u64).next_multiple_of(4096);
    let pe32 = u16_at(head, pe + 24) == 0x10B;
    // Room after it for exports Wine's copy lacks (extras.rs).
    let room = if !pe32 && super::extras::wants(nt_name) { super::extras::ROOM } else { 0 };
    let size_with_room = size + room;
    let preferred = if pe32 { u32_at(head, pe + 24 + 28) as u64 } else { u64_at(head, pe + 24 + 24) };
    // A 32-bit image goes where it asks when that's free (some have no relocations).
    // The range is claimed before the (slow) load, so other threads can't get it.
    let at_preferred = pe32
        && preferred % vm::GRANULARITY == 0
        && with_nt(|p| p.mem.claim_at(preferred, size, 0x80, vm::MEM_IMAGE, 0x80)).unwrap_or(false);
    let placed = place.filter(|&b| !at_preferred && with_nt(|p| p.mem.claim_at(b, size_with_room, 0x80, vm::MEM_IMAGE, 0x80)).unwrap_or(false));
    let base = if at_preferred { Some(preferred) } else if placed.is_some() { placed } else { with_nt(|p| p.mem.claim(size_with_room, top_down, 0x80, vm::MEM_IMAGE, 0x80)).flatten() }.ok_or(STATUS_NO_MEMORY)?;
    let loaded = super::super::user::pe::load_from(head, read_at, pml4, base, true, &mut |_, _| u64::MAX).map_err(|e| {
        crate::println!("[wine] can't map {nt_name}: {e}");
        with_nt(|p| p.mem.areas.remove(&base));
        0xC000_007Bu32
    })?;
    // The header now says where it is, so ntdll doesn't relocate it a second time.
    set_header_base(pml4, loaded.base, head);
    let extra = if room != 0 && loaded.size <= size { super::extras::add(pml4, loaded.base, loaded.size, nt_name) } else { 0 };
    with_nt(|p| {
        p.mem.add_image(loaded.base, loaded.size + extra, head);
        p.images.insert(loaded.base, String::from(nt_name));
    });
    Ok((loaded.base, loaded.size, loaded.base != preferred))
}

/// map_data for a view of a big file: read from the stick into the new pages.
fn map_big_data(s: &Section, off: u64, size: u64, writable: bool) -> Result<u64, Status> {
    let pml4 = pml4();
    let pages = size.next_multiple_of(4096);
    let base = with_nt(|p| p.mem.claim(pages, true, if writable { 4 } else { 2 }, vm::MEM_MAPPED, if writable { 4 } else { 2 })).flatten().ok_or(STATUS_NO_MEMORY)?;
    if crate::memory::paging::map_user(pml4, base, pages, true, false).is_err() {
        with_nt(|p| p.mem.areas.remove(&base));
        return Err(STATUS_NO_MEMORY);
    }
    let n = size.min(s.big.saturating_sub(off));
    if n > 0 {
        if let Err(e) = stream_to_user(&s.path, off, base, n) {
            crate::memory::paging::unmap_user(pml4, base, pages);
            with_nt(|p| p.mem.areas.remove(&base));
            return Err(e);
        }
    }
    if !writable {
        crate::memory::paging::protect_user(pml4, base, pages, false, false);
    }
    with_nt(|p| p.mem.add(base, pages, if writable { 4 } else { 2 }, vm::MEM_MAPPED, if writable { 4 } else { 2 }));
    Ok(base)
}

/// Map plain data (a file view or new shared memory) read-only or writable.
pub fn map_data(data: &[u8], size: u64, writable: bool) -> Result<u64, Status> {
    let pml4 = pml4();
    let size = size.next_multiple_of(4096);
    let base = with_nt(|p| p.mem.claim(size, true, if writable { 4 } else { 2 }, vm::MEM_MAPPED, if writable { 4 } else { 2 })).flatten().ok_or(STATUS_NO_MEMORY)?;
    if crate::memory::paging::map_user(pml4, base, size, true, false).is_err() {
        with_nt(|p| p.mem.areas.remove(&base));
        return Err(STATUS_NO_MEMORY);
    }
    if !data.is_empty() && !crate::user::write_user(base, &data[..data.len().min(size as usize)]) {
        crate::memory::paging::unmap_user(pml4, base, size);
        with_nt(|p| p.mem.areas.remove(&base));
        return Err(STATUS_NO_MEMORY);
    }
    if !writable {
        crate::memory::paging::protect_user(pml4, base, size, false, false);
    }
    with_nt(|p| p.mem.add(base, size, if writable { 4 } else { 2 }, vm::MEM_MAPPED, if writable { 4 } else { 2 }));
    Ok(base)
}

/// Map `size` bytes of a shared section from page `first` (at `at`, a placeholder's
/// place, or anywhere when 0); the view keeps the pages alive.
fn map_shared(sh: &Arc<SharedPages>, first: usize, size: u64, writable: bool, at: u64) -> Result<u64, Status> {
    let pml4 = pml4();
    let n = (size / 4096) as usize;
    let pages = sh.get(first, n).ok_or(STATUS_NO_MEMORY)?;
    let prot = if writable { 4 } else { 2 };
    let base = if at != 0 {
        with_nt(|p| p.mem.claim_at(at, size, prot, vm::MEM_MAPPED, prot as u16).then_some(at)).flatten().ok_or(STATUS_CONFLICTING_ADDRESSES)?
    } else {
        with_nt(|p| p.mem.claim(size, true, prot, vm::MEM_MAPPED, prot as u16)).flatten().ok_or(STATUS_NO_MEMORY)?
    };
    if crate::memory::paging::map_user_frames(pml4, base, &pages, writable, false).is_err() {
        crate::memory::paging::unmap_user(pml4, base, size);
        with_nt(|p| p.mem.areas.remove(&base));
        return Err(STATUS_NO_MEMORY);
    }
    with_nt(|p| {
        p.mem.add(base, size, prot, vm::MEM_MAPPED, prot as u16);
        p.views.insert(base, sh.clone());
    });
    Ok(base)
}

/// NtMapViewOfSectionEx(section, process, *base, *offset, *size, type, protect, params, count):
/// MapViewOfFile3. Only shared memory into a placeholder (V8's sandbox) or anywhere.
pub fn map_view_of_section_ex(f: &mut NtFrame) -> Status {
    let (h, pbase, poff, psize, kind, protect) = (arg(f, 0), arg(f, 2), arg(f, 3), arg(f, 4), arg(f, 5) as u32, arg(f, 6) as u32);
    if kind & vm::MEM_REPLACE_PLACEHOLDER == 0 {
        return map_view(h, pbase, poff, psize, protect);
    }
    let Some(s) = section_of(h) else { return STATUS_INVALID_HANDLE };
    let Some(sh) = s.shared.clone() else { return STATUS_NOT_IMPLEMENTED };
    let (at, off, size) = (read_u64(pbase).unwrap_or(0), if poff != 0 { read_u64(poff).unwrap_or(0) } else { 0 }, read_u64(psize).unwrap_or(0));
    let size = if size != 0 { size } else { s.size.saturating_sub(off) }.next_multiple_of(4096);
    let writable = matches!(protect & 0xFF, 0x04 | 0x08 | 0x40 | 0x80);
    if off % 4096 != 0 || off.checked_add(size).is_none_or(|end| end > s.size.next_multiple_of(4096)) || s.access & if writable { 2 } else { 4 } == 0 {
        return if off % 4096 != 0 { STATUS_INVALID_PARAMETER } else { 0xC000_0022 };
    }
    // The placeholder must be exactly this range; it makes way for the view.
    let ok = with_nt(|p| match p.mem.areas.get(&at) {
        Some(a) if a.placeholder && a.size == size => {
            p.mem.areas.remove(&at);
            true
        }
        _ => false,
    })
    .unwrap_or(false);
    if !ok {
        return STATUS_CONFLICTING_ADDRESSES;
    }
    match map_shared(&sh, (off / 4096) as usize, size, writable, at) {
        Ok(base) => {
            write_u64(psize, size);
            let _ = base;
            0
        }
        Err(e) => {
            with_nt(|p| {
                p.mem.add(at, size, 1, vm::MEM_PRIVATE, 0);
                if let Some(a) = p.mem.areas.get_mut(&at) {
                    a.placeholder = true;
                }
            });
            e
        }
    }
}

/// NtUnmapViewOfSectionEx(process, base, flags): MEM_PRESERVE_PLACEHOLDER leaves a
/// placeholder where the view was.
pub fn unmap_view_of_section_ex(f: &mut NtFrame) -> Status {
    let (base, flags) = (arg(f, 1), arg(f, 2) as u32);
    let size = with_nt(|p| p.mem.area_of(base).map(|a| (a.base, a.size))).flatten();
    let s = unmap_view_of_section(f);
    if s == 0 && flags & vm::MEM_PRESERVE_PLACEHOLDER != 0 {
        if let Some((b, sz)) = size {
            with_nt(|p| {
                p.mem.add(b, sz, 1, vm::MEM_PRIVATE, 0);
                if let Some(a) = p.mem.areas.get_mut(&b) {
                    a.placeholder = true;
                }
            });
        }
    }
    s
}

/// NtMapViewOfSection(section, process, *base, zero_bits, commit, *offset, *size, inherit, type, protect)
pub fn map_view_of_section(f: &mut NtFrame) -> Status {
    let (h, pbase, poff, psize, protect) = (arg(f, 0), arg(f, 2), arg(f, 5), arg(f, 6), arg(f, 9) as u32);
    map_view(h, pbase, poff, psize, protect)
}

fn map_view(h: u64, pbase: u64, poff: u64, psize: u64, protect: u32) -> Status {
    let Some(s) = section_of(h) else { return STATUS_INVALID_HANDLE };
    if s.image {
        match image::map(&s) {
            Ok((base, size, moved)) => {
                write_u64(pbase, base);
                write_u64(psize, size);
                if moved { STATUS_IMAGE_NOT_AT_BASE } else { 0 }
            }
            Err(e) => e,
        }
    } else {
        let off = if poff != 0 { read_u64(poff).unwrap_or(0) } else { 0 };
        let want = read_u64(psize).unwrap_or(0);
        let size = if want != 0 { want } else { s.size.saturating_sub(off) };
        let writable = matches!(protect & 0xFF, 0x04 | 0x08 | 0x40 | 0x80);
        if s.shared.is_none() && protect & 0xFF == 2 && off == 0 && size.next_multiple_of(4096) == s.size.next_multiple_of(4096) {
            // All of a file, only to read: one copy for every program that does.
            if let Some(base) = image::map_file(&s) {
                write_u64(pbase, base);
                write_u64(psize, size.next_multiple_of(4096));
                return 0;
            }
        }
        if s.big != 0 {
            return match map_big_data(&s, off, size, writable) {
                Ok(base) => {
                    write_u64(pbase, base);
                    write_u64(psize, size.next_multiple_of(4096));
                    0
                }
                Err(e) => e,
            };
        }
        if let Some(sh) = &s.shared {
            // Shared memory: every view maps the same pages.
            if off % 4096 != 0 || off >= s.size {
                return STATUS_INVALID_PARAMETER;
            }
            let size = size.min(s.size - off).next_multiple_of(4096);
            if protect & 0xFF == 0x08 && sh.file.is_some() {
                // PAGE_WRITECOPY: the program's changes stay its own.
                let mut data = alloc::vec![0u8; size as usize];
                if let Some(l) = sh.file.as_ref().and_then(|f| f.upgrade()) {
                    l.read(off, &mut data);
                }
                return match map_data(&data, size, true) {
                    Ok(base) => {
                        write_u64(pbase, base);
                        write_u64(psize, size);
                        0
                    }
                    Err(e) => e,
                };
            }
            let want = if writable { 2 } else { 4 }; // SECTION_MAP_WRITE / READ
            if s.access & want == 0 {
                return 0xC000_0022; // STATUS_ACCESS_DENIED
            }
            return match map_shared(sh, (off / 4096) as usize, size, writable, 0) {
                Ok(base) => {
                    write_u64(pbase, base);
                    write_u64(psize, size);
                    0
                }
                Err(e) => e,
            };
        }
        let data = s.data.get(off as usize..).unwrap_or(&[]);
        match map_data(&data[..data.len().min(size as usize)], size, writable) {
            Ok(base) => {
                write_u64(pbase, base);
                write_u64(psize, size.next_multiple_of(4096));
                0
            }
            Err(e) => e,
        }
    }
}

/// NtUnmapViewOfSection(process, base)
pub fn unmap_view_of_section(f: &mut NtFrame) -> Status {
    let base = arg(f, 1);
    let p_pml4 = pml4();
    let Some(Some(size)) = with_nt(|p| {
        let a = p.mem.area_of(base)?;
        if a.kind == vm::MEM_PRIVATE {
            return None;
        }
        Some((a.base, a.size))
    }) else {
        return 0xC000_0019; // STATUS_NOT_MAPPED_VIEW
    };
    // What was written to a view of a file must reach the file.
    if let Some(v) = with_nt(|p| p.written_view(base)).flatten() {
        v.written();
    }
    // Unmapped while still taken in the books, then let go (see vm::free).
    crate::memory::paging::unmap_user(p_pml4, size.0, size.1);
    if with_nt(|p| p.views.contains_key(&size.0) || p.shared_images.contains_key(&size.0)).unwrap_or(false) {
        // Shared pages may be freed below: no processor may still reach them.
        crate::smp::shootdown(p_pml4);
    }
    with_nt(|p| {
        p.mem.areas.remove(&size.0);
        p.images.remove(&size.0);
        p.views.remove(&size.0);
        p.shared_images.remove(&size.0);
    });
    0
}

/// MemorySectionName for NtQueryVirtualMemory: the NT path of the image at `addr`.
pub fn section_name(addr: u64, buf: u64, len: u64, pret: u64) -> Status {
    let Some(Some(name)) = with_nt(|p| {
        let a = p.mem.area_of(addr)?;
        p.images.get(&a.base).cloned()
    }) else {
        return 0xC000_0141; // STATUS_INVALID_ADDRESS
    };
    let dos = name.trim_start_matches("\\??\\");
    let full = alloc::format!("\\Device\\HarddiskVolume1{}", dos.get(2..).unwrap_or(dos));
    let text = utf16(&full);
    let mut b = alloc::vec![0u8; 16];
    b[0..2].copy_from_slice(&(text.len() as u16).to_le_bytes());
    b[2..4].copy_from_slice(&(text.len() as u16 + 2).to_le_bytes());
    b[8..16].copy_from_slice(&(buf + 16).to_le_bytes());
    b.extend_from_slice(&text);
    b.extend_from_slice(&[0, 0]);
    if pret != 0 {
        write_u64(pret, b.len() as u64);
    }
    if (len as usize) < b.len() {
        return STATUS_BUFFER_OVERFLOW;
    }
    if crate::user::write_user(buf, &b) { 0 } else { STATUS_ACCESS_VIOLATION }
}

// ---- National language support files -----------------------------------------------------------

fn map_nls(name: &str) -> Result<(u64, u64), Status> {
    let path = alloc::format!("{}\\NLS\\{name}", wine_dir());
    let data = crate::user::files::read_file(&path).ok().flatten().ok_or(STATUS_OBJECT_NAME_NOT_FOUND)?;
    let size = data.len() as u64;
    Ok((map_data(&data, size, false)?, size))
}

/// NtInitializeNlsFiles(*ptr, *lcid, *size): locale.nls
pub fn initialize_nls_files(f: &mut NtFrame) -> Status {
    match map_nls("locale.nls") {
        Ok((base, size)) => {
            write_u64(arg(f, 0), base);
            if arg(f, 1) != 0 {
                write_u32(arg(f, 1), 0x0409);
            }
            if arg(f, 2) != 0 {
                write_u64(arg(f, 2), size);
            }
            0
        }
        Err(e) => e,
    }
}

/// NtGetNlsSectionPtr(type, id, unknown, *ptr, *size)
pub fn get_nls_section_ptr(f: &mut NtFrame) -> Status {
    let (kind, id) = (arg(f, 0) as u32, arg(f, 1) as u32);
    let name = match kind {
        9 => String::from("sortdefault.nls"),
        10 => String::from("l_intl.nls"),
        11 => alloc::format!("c_{id:03}.nls"),
        12 => String::from(match id {
            1 => "normnfc.nls",
            2 => "normnfd.nls",
            5 => "normnfkc.nls",
            6 => "normnfkd.nls",
            13 => "normidna.nls",
            _ => return STATUS_OBJECT_NAME_NOT_FOUND,
        }),
        _ => return STATUS_INVALID_PARAMETER,
    };
    match map_nls(&name) {
        Ok((base, size)) => {
            write_u64(arg(f, 3), base);
            if arg(f, 4) != 0 {
                write_u64(arg(f, 4), size);
            }
            0
        }
        Err(e) => e,
    }
}
