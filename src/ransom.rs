//! Ransomware guard (like Windows' Controlled folder access, plus a watch on what
//! programs do there).
//!
//! 1. Protected folders: Documents, Pictures, Desktop, Music, Videos and the Camera's
//!    folder, at the top of the stick. A Windows program may change, rename or delete
//!    files there only if the person allowed it (Settings > Privacy > Protected
//!    folders: Always, Ask, Denied; asked the first time, like the camera). Zarus OS's
//!    own apps aren't programs and aren't asked.
//! 2. Even an allowed program is watched: a program that scrambles files (writes random
//!    looking data over a file that held a picture or a document), deletes them or
//!    renames them to other kinds, many in a short time, is what ransomware does. At
//!    10 such changes within a minute it is stopped, it loses the protected folders,
//!    and the person is told which files it touched (they may want them from a backup).

use alloc::string::String;
use alloc::vec::Vec;
use spin::Mutex;
use x86_64::instructions::interrupts;

/// The guard on: Settings > Antivirus > Protection, kept in prefs.rs.
pub static ON: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(1);
/// Programs stopped since start-up.
pub static STOPPED: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

pub fn on() -> bool {
    ON.load(core::sync::atomic::Ordering::Relaxed) != 0
}

/// The protected folders (top-level names on the stick).
const FOLDERS: [&str; 5] = ["Documents", "Pictures", "Desktop", "Music", "Videos"];
/// Changes within WINDOW_MS that stop a program.
const LIMIT: usize = 10;
const WINDOW_MS: u64 = 60_000;

/// For the permission question: "Documents, Pictures, Desktop, Music, Videos and Camera".
pub fn folder_list() -> String {
    let mut v: Vec<String> = FOLDERS.iter().map(|s| String::from(*s)).collect();
    let cam = camera_folder();
    if !v.iter().any(|f| f.eq_ignore_ascii_case(&cam)) {
        v.push(cam);
    }
    let last = v.pop().unwrap_or_default();
    alloc::format!("{} and {last}", v.join(", "))
}

fn camera_folder() -> String {
    let f = crate::camera::folder();
    String::from(f.split('\\').find(|s| !s.is_empty()).unwrap_or("Camera"))
}

/// Is this stick path (no drive, '\'-separated) inside a protected folder?
pub fn protected(path: &str) -> bool {
    if !on() {
        return false;
    }
    let Some(top) = path.split(['\\', '/']).find(|s| !s.is_empty()) else { return false };
    if path.trim_matches(['\\', '/']).eq_ignore_ascii_case(top) {
        return false; // the folder itself (listing it, making it) is not a file change
    }
    FOLDERS.iter().any(|f| f.eq_ignore_ascii_case(top)) || top.eq_ignore_ascii_case(&camera_folder())
}

/// The gate (user/files.rs stick_path): may the calling program change `path`?
/// Not a program, or not a protected folder: yes.
pub fn may_change(path: &str) -> bool {
    if !protected(path) || crate::user::with_process(|p| p.pid).is_none() {
        return true;
    }
    if crate::user::sandbox::protected() {
        return true;
    }
    let name = crate::user::with_process(|p| p.name.clone()).unwrap_or_default();
    note_block(&name, path);
    false
}

fn note_block(app: &str, path: &str) {
    // One notice per program and minute (a program may try hundreds of files).
    static LAST: Mutex<Option<(String, u64)>> = Mutex::new(None);
    let now = crate::time::uptime_ms();
    let show = interrupts::without_interrupts(|| {
        let mut l = LAST.lock();
        let fresh = !matches!(&*l, Some((a, t)) if a == app && now.saturating_sub(*t) < 60_000);
        if fresh {
            *l = Some((String::from(app), now));
        }
        fresh
    });
    crate::println!("[guard] {app} may not change \\{path} (protected folder)");
    if show {
        crate::desktop::notify(None, "Ransomware protection", &alloc::format!("Blocked {app} from changing \\{path}. Allow it in Settings > Privacy if you trust it."));
    }
}

/// Recent suspicious changes per program: (pid, uptime ms, path).
static RECENT: Mutex<Vec<(u64, u64, String)>> = Mutex::new(Vec::new());

/// Kinds of change the watch counts.
#[derive(Clone, Copy)]
pub enum Change {
    /// A file's start was overwritten with random-looking data.
    Scrambled,
    Deleted,
    /// Renamed to another extension (photo.jpg -> photo.jpg.locked).
    Renamed,
}

/// New random-looking files programs wrote lately: (pid, uptime ms, path).
static WRITTEN: Mutex<Vec<(u64, u64, String)>> = Mutex::new(Vec::new());

/// A program wrote `new` at the start of `path`, which began with `old` before
/// (empty: a new or emptied file).
pub fn overwrite(path: &str, old: &[u8], new: &[u8]) {
    if new.len() < 512 || !protected(path) {
        return;
    }
    let random = !known_kind(new) && entropy(new) > 7.2;
    if !random {
        return;
    }
    if old.is_empty() {
        // Perhaps the encrypted copy of a file it is about to delete: remember it.
        let Some(pid) = crate::user::with_process(|p| p.pid) else { return };
        let now = crate::time::uptime_ms();
        interrupts::without_interrupts(|| {
            let mut w = WRITTEN.lock();
            w.retain(|(_, t, _)| now.saturating_sub(*t) < WINDOW_MS);
            if w.len() < 512 {
                w.push((pid, now, String::from(path)));
            }
        });
        return;
    }
    // Was something readable (a known file kind, or plain text) and now looks random
    // with no known kind: what encryption leaves behind. Compressed formats (JPEG,
    // ZIP, ...) are random-looking too, but they keep their header.
    if known_kind(old) || entropy(old) < 6.0 {
        changed(path, Change::Scrambled);
    }
}

/// A program deleted a file. Counted only when the same program just wrote a
/// random-looking file named like it (photo.jpg -> photo.jpg.locked, then photo.jpg
/// deleted): deleting many files on purpose is not ransomware.
pub fn removed(path: &str) {
    if !protected(path) {
        return;
    }
    let Some(pid) = crate::user::with_process(|p| p.pid) else { return };
    let stem = path.rsplit_once('.').map_or(path, |(s, _)| s).to_ascii_lowercase();
    let now = crate::time::uptime_ms();
    let copy = interrupts::without_interrupts(|| WRITTEN.lock().iter().any(|(p, t, f)| *p == pid && now.saturating_sub(*t) < WINDOW_MS && !f.eq_ignore_ascii_case(path) && f.to_ascii_lowercase().starts_with(&stem)));
    if copy {
        changed(path, Change::Deleted);
    }
}

/// A program renamed a file: counted when a document, picture or song gets another
/// kind (photo.jpg -> photo.jpg.locked). Saving through a temporary file
/// (doc.tmp -> doc.docx) isn't.
pub fn renamed(from: &str, to: &str) {
    const KINDS: [&str; 30] = [
        "jpg", "jpeg", "png", "gif", "bmp", "heic", "webp", "tif", "tiff", "psd", "pdf", "doc", "docx", "xls", "xlsx", "ppt", "pptx", "odt", "ods", "rtf", "txt", "csv", "md",
        "mp3", "wav", "flac", "m4a", "mp4", "mov", "mkv",
    ];
    let ext = |p: &str| p.rsplit(['\\', '/']).next().and_then(|n| n.rsplit_once('.')).map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default();
    let (a, b) = (ext(from), ext(to));
    if protected(from) && a != b && KINDS.contains(&a.as_str()) {
        changed(from, Change::Renamed);
    }
}

fn changed(path: &str, how: Change) {
    let Some((pid, name)) = crate::user::with_process(|p| (p.pid, p.name.clone())) else { return };
    let now = crate::time::uptime_ms();
    let (count, files) = interrupts::without_interrupts(|| {
        let mut r = RECENT.lock();
        r.retain(|(_, t, _)| now.saturating_sub(*t) < WINDOW_MS);
        if !r.iter().any(|(p, _, f)| *p == pid && f.eq_ignore_ascii_case(path)) {
            r.push((pid, now, String::from(path)));
        }
        let mine: Vec<String> = r.iter().filter(|(p, _, _)| *p == pid).map(|(_, _, f)| f.clone()).collect();
        (mine.len(), mine)
    });
    let what = match how {
        Change::Scrambled => "scrambled",
        Change::Deleted => "deleted",
        Change::Renamed => "renamed",
    };
    crate::println!("[guard] {name} {what} \\{path} ({count} in the last minute)");
    if count >= LIMIT {
        stop(pid, &name, &files);
    }
}

fn stop(pid: u64, name: &str, files: &[String]) {
    crate::user::sandbox::refuse_protected(pid);
    crate::privacy::set_mode(name, crate::privacy::PROTECTED, crate::privacy::DENIED);
    interrupts::without_interrupts(|| RECENT.lock().retain(|(p, _, _)| *p != pid));
    crate::println!("[guard] stopped {name}: it changed {} protected files within a minute, like ransomware does:", files.len());
    for f in files {
        crate::println!("[guard]   \\{f}");
    }
    STOPPED.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
    crate::malscan::note_guard(name, files.first().map(String::as_str).unwrap_or(""));
    crate::desktop::notify(None, "Ransomware protection", &alloc::format!("Stopped {name}: it was scrambling or deleting your files ({} of them). Check them in Files; a copy on your PC may be needed.", files.len()));
    crate::user::kill(pid);
}

/// Starts of common document, picture, music and archive files.
fn known_kind(b: &[u8]) -> bool {
    const MAGIC: [&[u8]; 16] = [
        b"\xFF\xD8\xFF",        // JPEG
        b"\x89PNG",             // PNG
        b"GIF8",                // GIF
        b"%PDF",                // PDF
        b"PK\x03\x04",          // ZIP, Office documents
        b"\xD0\xCF\x11\xE0",    // old Office documents
        b"RIFF",                // WAV, AVI, WebP
        b"ID3",                 // MP3
        b"\xFF\xFB",            // MP3 frame
        b"fLaC",                // FLAC
        b"OggS",                // Ogg
        b"\x1A\x45\xDF\xA3",    // MKV, WebM
        b"7z\xBC\xAF",          // 7-Zip
        b"Rar!",                // RAR
        b"8BPS",                // Photoshop
        b"BM",                  // BMP
    ];
    if MAGIC.iter().any(|m| b.starts_with(m)) {
        return true;
    }
    // MP4 / MOV / HEIC: "ftyp" at 4.
    b.get(4..8) == Some(b"ftyp")
}

/// Bits per byte (0 to 8) of the first 4 KiB.
fn entropy(b: &[u8]) -> f32 {
    let b = &b[..b.len().min(4096)];
    if b.is_empty() {
        return 0.0;
    }
    let mut n = [0u32; 256];
    for &x in b {
        n[x as usize] += 1;
    }
    let len = b.len() as f32;
    let mut e = 0.0f32;
    for &c in n.iter().filter(|&&c| c > 0) {
        let p = c as f32 / len;
        e -= p * log2(p);
    }
    e
}

/// log2 for 0 < x <= 1, without the float library (no_std): exponent + series.
fn log2(x: f32) -> f32 {
    let bits = x.to_bits();
    let exp = ((bits >> 23) & 0xFF) as i32 - 127;
    let m = f32::from_bits((bits & 0x007F_FFFF) | 0x3F80_0000); // 1 <= m < 2
    // ln(m) via atanh series on (m-1)/(m+1).
    let t = (m - 1.0) / (m + 1.0);
    let t2 = t * t;
    let ln = 2.0 * t * (1.0 + t2 / 3.0 + t2 * t2 / 5.0 + t2 * t2 * t2 / 7.0 + t2 * t2 * t2 * t2 / 9.0);
    exp as f32 + ln * core::f32::consts::LOG2_E
}
