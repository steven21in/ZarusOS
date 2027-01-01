//! Settings > Antivirus, in four tabs like the Firewall page (the owner chose this look,
//! design A, 2026-12-25): Overview (protected or not, Scan Now, the malware lists and
//! their Update Now), Scan (quick, full or one folder, with progress), Protection (the
//! switches: checking programs, the ransomware guard, notices; protected folders and
//! trusted publishers) and History (blocked files, scans, list updates).
//! SETTINGS.EXE (apps/settings) draws them; here is what a tap does.
//! The scanning is avscan.rs; the checks malscan.rs, ransom.rs and, in a program of its own, apps/scanner.

use super::*;
use crate::{avscan, malscan, ransom};
use super::super::codes::avpage::{QUICK, FULL, STOP, UPDATE, CLEAR, SW_CHECK, SW_RANSOM, SW_NOTIFY, SW_DAILY, SHOW_HISTORY, DELETE, PRIVACY, FOLDER};

// Touch codes inside `Target::Set`.
pub(in super::super) const FIRST: u16 = 20920;
const FOLDERS_MAX: usize = 30;
pub(in super::super) const LAST: u16 = 20979;

const T_HISTORY: usize = 3;

/// Scan a folder: the folders as last drawn (a tap names one by its place).
static FOLDERS: spin::Mutex<Vec<String>> = spin::Mutex::new(Vec::new());

/// What "Scan a folder" shows.
pub(in super::super) fn folder_rows(names: Vec<String>) {
    *FOLDERS.lock() = names;
}

/// Line `k` of the History, newest first, as the window has it: the blocked file, if it is
/// about one. (Not one the ransomware guard stopped: that is a program, not a file.)
fn file_of_line(k: usize) -> Option<String> {
    let blocked = malscan::history().into_iter().map(|b| (b.at, Some(b).filter(|b| b.threat.sha256 != [0; 32]).map(|b| b.path)));
    let mut all: Vec<(u64, Option<String>)> = blocked.chain(avscan::events().into_iter().map(|e| (e.at, None))).collect();
    all.sort_by(|a, b| b.0.cmp(&a.0));
    let last = all.len().checked_sub(1)?;
    all.swap_remove(k.min(last)).1
}

fn set_tab(t: usize) {
    super::TABS[P_ANTIVIRUS as usize].store(t as u8, Ordering::Relaxed);
    reset_list(sl::CARDS);
}

fn start(kind: avscan::Kind) {
    if let Err(e) = avscan::start(kind) {
        crate::desktop::notify(None, "Antivirus", &e);
    }
}

fn flip(p: &'static AtomicU8) {
    prefs::set(p, (p.load(Ordering::Relaxed) == 0) as u8);
}

/// A tap with a code in FIRST..=LAST.
pub(in super::super) fn tap(d: &mut Desk, code: u16) {
    match code {
        QUICK => start(avscan::Kind::Quick),
        FULL => start(avscan::Kind::Full),
        STOP => avscan::stop(),
        UPDATE => {
            let _ = crate::net::request_lists_update();
        }
        SW_CHECK | SW_RANSOM => {
            // Turning protection off is an owner's choice, and asked first.
            if !crate::accounts::current_account().admin {
                return;
            }
            let p: &'static AtomicU8 = if code == SW_CHECK { &malscan::ON } else { &ransom::ON };
            if p.load(Ordering::Relaxed) == 0 {
                flip(p);
            } else {
                let (title, body) = if code == SW_CHECK {
                    ("Stop checking programs?", "Programs, installers and zips run without being checked for malware until you turn this on again.")
                } else {
                    ("Turn off the ransomware guard?", "Any program may then change or delete files in your protected folders, and nothing watches for scrambling.")
                };
                let _ = crate::sched::spawn(move || {
                    ask(title, body, "Turn Off", move || {
                        flip(p);
                        redraw_soon();
                    });
                });
                return;
            }
        }
        SW_NOTIFY => flip(&avscan::NOTIFY),
        SW_DAILY => flip(&crate::listsync::DAILY),
        SHOW_HISTORY => set_tab(T_HISTORY),
        PRIVACY => {
            super::super::set_page(P_PRIVACY);
            super::TABS[P_PRIVACY as usize].store(0, Ordering::Relaxed);
        }
        CLEAR => {
            let _ = crate::sched::spawn(|| {
                ask("Clear the antivirus history?", "The list of blocked files, scans and updates is emptied. Files stay where they are.", "Clear", || {
                    malscan::clear_log();
                    avscan::clear();
                    redraw_soon();
                });
            });
            return;
        }
        DELETE => {
            let Some(path) = file_of_line(pick(P_ANTIVIRUS, usize::MAX)) else { return };
            let _ = crate::sched::spawn(move || {
                let file = String::from(path.rsplit('\\').next().unwrap_or(&path));
                ask(&format!("Delete \"{file}\"?"), "It is deleted for good, not moved to the Recycle Bin, so it can't be put back.", "Delete", move || {
                    match malscan::delete_found(&path) {
                        Ok(()) => crate::desktop::notify(None, "Malware deleted", &path),
                        Err(e) => crate::desktop::notify(None, "Couldn't delete it", &e),
                    }
                    redraw_soon();
                });
            });
            return;
        }
        c if (FOLDER..FOLDER + FOLDERS_MAX as u16).contains(&c) => {
            let Some(f) = FOLDERS.lock().get((c - FOLDER) as usize).cloned() else { return };
            start(avscan::Kind::Folder(f));
        }
        _ => return,
    }
    super::super::draw(d);
}
