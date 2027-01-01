//! Settings > Storage: what takes the space on the drive Zarus OS runs from, its biggest
//! files, and what can go: programs' temporary files, saved logs, installers of programs
//! that are installed, and the Recycle Bin.

use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use spin::Mutex;

pub const KINDS: [&str; 5] = ["Windows programs", "Pictures and videos", "Zarus OS", "Recycle Bin", "Other files"];
pub const JUNK: [&str; 4] = ["Temporary files", "Saved logs", "Old installers", "Recycle Bin"];
const TEMP: usize = 0;
const LOGS: usize = 1;
const INSTALLERS: usize = 2;
const BIN: usize = 3;
const BIN_FOLDER: &str = "Zarus Bin";
const PICTURES: [&str; 8] = ["png", "jpg", "jpeg", "bmp", "gif", "avi", "mp4", "webp"];

/// A file that can go: its folder (names from the top) and name.
type Place = (Vec<String>, String);

#[derive(Clone, Default)]
pub struct Report {
    pub kinds: [u64; 5],
    /// The biggest files: path and size.
    pub biggest: Vec<(String, u64)>,
    /// Bytes and files of each JUNK.
    pub junk: [(u64, usize); 4],
    places: [Vec<Place>; 4],
}

static REPORT: Mutex<Option<Report>> = Mutex::new(None);
static BUSY: AtomicBool = AtomicBool::new(false);
/// Bit per JUNK: ticked. What can't be made again or fetched starts unticked.
static TICKED: AtomicU8 = AtomicU8::new(1 << TEMP | 1 << LOGS);

pub fn report() -> Option<Report> {
    REPORT.lock().clone()
}

pub fn busy() -> bool {
    BUSY.load(Ordering::Relaxed)
}

pub fn ticked(k: usize) -> bool {
    TICKED.load(Ordering::Relaxed) & (1 << k) != 0
}

pub fn tick(k: usize) {
    TICKED.fetch_xor(1 << k, Ordering::Relaxed);
}

/// What the ticked kinds would free.
pub fn to_free(r: &Report) -> u64 {
    (0..JUNK.len()).filter(|&k| ticked(k)).map(|k| r.junk[k].0).sum()
}

/// Look through the drive on a thread of its own.
pub fn start() {
    if BUSY.swap(true, Ordering::SeqCst) {
        return;
    }
    let _ = crate::sched::spawn_named("Storage look", move || {
        match look() {
            Ok(r) => *REPORT.lock() = Some(r),
            Err(e) => crate::println!("storage: {e}"),
        }
        BUSY.store(false, Ordering::SeqCst);
    });
}

/// File names of the packages installed programs came from.
fn installers() -> Vec<String> {
    let src = |a: &crate::install::App| a.first(crate::install::Rec::Source).and_then(|s| s.rsplit(['\\', '/']).next()).map(|s| s.to_ascii_lowercase());
    crate::install::installed().iter().filter_map(src).filter(|n| !n.is_empty()).collect()
}

fn look() -> Result<Report, String> {
    let v = crate::fat::stick_volume()?;
    let from = installers();
    let mut r = Report::default();
    let mut todo: Vec<(u32, Vec<String>)> = alloc::vec![(v.folder(0), Vec::new())];
    while let Some((dir, path)) = todo.pop() {
        // A folder that can't be read is left out, not the end of the look.
        for e in v.list_dir(dir).unwrap_or_default() {
            if e.name == "." || e.name == ".." {
                continue;
            }
            if e.is_dir {
                if e.first >= 2 && path.len() < 24 {
                    let mut p = path.clone();
                    p.push(e.name);
                    todo.push((e.first, p));
                }
                continue;
            }
            let size = e.size as u64;
            let ext = e.name.rsplit_once('.').map_or(String::new(), |x| x.1.to_ascii_lowercase());
            let top = path.first().map_or(String::new(), |t| t.to_ascii_lowercase());
            let kind = match top.as_str() {
                "apps" | "appdata" => 0,
                "zarus" | "efi" | "signin" | "system volume information" => 2,
                "" if matches!(ext.as_str(), "bin" | "txt") => 2,
                t if t.eq_ignore_ascii_case(BIN_FOLDER) => 3,
                _ if PICTURES.contains(&ext.as_str()) => 1,
                _ => 4,
            };
            r.kinds[kind] += size;
            // Only files straight in these places are ever offered.
            let junk = match top.as_str() {
                "appdata" if path.len() >= 3 && matches!(path[2].to_ascii_uppercase().as_str(), "TEMP" | "TMP") => Some(TEMP),
                "logs" if path.len() == 1 && ext == "txt" => Some(LOGS),
                "downloads" | "" if path.len() <= 1 && from.contains(&e.name.to_ascii_lowercase()) => Some(INSTALLERS),
                _ if kind == 3 && !e.name.eq_ignore_ascii_case("index.txt") => Some(BIN),
                _ => None,
            };
            if let Some(k) = junk {
                r.junk[k].0 += size;
                r.junk[k].1 += 1;
                r.places[k].push((path.clone(), e.name.clone()));
            }
            if kind != 2 && kind != 3 && size > 0 && (r.biggest.len() < 5 || r.biggest.last().is_some_and(|b| b.1 < size)) {
                let mut p = path.join("\\");
                if !p.is_empty() {
                    p.push('\\');
                }
                r.biggest.push((p + &e.name, size));
                r.biggest.sort_by(|a, b| b.1.cmp(&a.1));
                r.biggest.truncate(5);
            }
        }
        crate::sched::yield_now();
    }
    Ok(r)
}

/// Delete the ticked kinds for good. Returns bytes freed, and what was left and why.
pub fn free() -> Result<(u64, Option<String>), String> {
    let Some(r) = report() else { return Err(String::from("still looking through the drive")) };
    let v = crate::fat::stick_volume()?;
    let (disk, start) = (v.disk(), v.start_block());
    let (mut freed, mut left) = (0, None);
    // Any open program (or a setup, which runs under another name) may be using them.
    let running = !crate::user::list().is_empty();
    // As they are now, not as the look found them: something installed or removed since
    // must not lose its files.
    let from = installers();
    for k in (0..JUNK.len()).filter(|&k| ticked(k)) {
        if k == BIN {
            match crate::recycle::purge(disk, start, None) {
                Ok(_) => freed += r.junk[k].0,
                Err(e) => left = Some(e),
            }
            continue;
        }
        if k == TEMP && running {
            left = Some(String::from("Temporary files stay while a Windows program is open."));
            continue;
        }
        for (folder, name) in &r.places[k] {
            if k == INSTALLERS && !from.contains(&name.to_ascii_lowercase()) {
                continue;
            }
            let dir = v.dir_cluster(&folder.join("\\"))?;
            let size = v.find_name(dir, name)?.map_or(0, |e| e.size as u64);
            match crate::recycle::delete_forever(disk, start, folder, name) {
                Ok(_) => freed += size,
                Err(e) => left = Some(e),
            }
        }
    }
    Ok((freed, left))
}
