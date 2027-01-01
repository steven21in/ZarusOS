//! The newest protection lists over the internet: the firewall's bad addresses and sites, the
//! malware scanner's fingerprints and rules. For Update Now (Settings > Antivirus, Firewall)
//! and, unless it is switched off, once a day.
//!
//! lists.txt, beside zStore's list, says which there are, and is signed with the same everyday
//! key (apps/zlist, lists.rs). A file counts only with the signed SHA-256, and a list older than
//! one seen before is refused. UPDATER.EXE fetches, and is believed nothing (sysupdate.rs).
//! LISTS.TXT in \ZARUS\, where no program may write, keeps what was seen.

use crate::fat::Volume;
use crate::net::{lists_in_use, set_lists_status};
use crate::sysfiles::{self, DIR};
use crate::{sched, sysupdate, time};
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU8, Ordering::Relaxed};
use zlist::lists::{self, File};
use zlist::{Key, Refused, Trust, hex, unhex};

/// Settings: once a day by itself.
pub static DAILY: AtomicU8 = AtomicU8::new(1);

const NOTES: &str = "ZARUS\\LISTS.TXT";
/// After a look that failed.
const AGAIN_MS: u64 = 3_600_000;

/// What LISTS.TXT says: the key and the highest number seen with it, and the day of the last look.
fn notes(v: &Volume) -> (Option<Trust>, String) {
    let t = v.read_path(NOTES).ok().flatten().unwrap_or_default();
    let (mut trust, mut looked) = (None, String::new());
    for l in String::from_utf8_lossy(&t).lines() {
        match l.split(' ').collect::<Vec<_>>()[..] {
            ["trust", n, key, list] => {
                if let (Ok(key_number), Some(key), Ok(list)) = (n.parse(), unhex(key), list.parse()) {
                    trust = Some(Trust { key_number, key, list });
                }
            }
            ["looked", day] => looked = day.into(),
            _ => {}
        }
    }
    (trust, looked)
}

/// The newer key of zStore's and the one named here; numbers count for their own key only.
fn trusted(here: Option<Trust>, store: Trust) -> Trust {
    match here {
        Some(t) if t.key_number > store.key_number || (t.key_number, t.key) == (store.key_number, store.key) => t,
        _ => Trust { list: 0, ..store },
    }
}

fn same(k: usize, f: &File) -> bool {
    sysfiles::get(k).is_some_and(|d| d.len() as u64 == f.size && crate::crypto::sha256(d) == f.sha256)
}

/// Fetch what changed and use it. Ok: what to tell.
fn refresh() -> Result<String, String> {
    let (reserve, store, url): (Key, Trust, String) = crate::store::signers().ok_or("There are no lists for this system.")?;
    let v = crate::fat::stick_volume()?;
    let d = match sysupdate::bytes(&url, 0, &mut |_| ()) {
        Err(e) if e == sysupdate::GONE => return Err(String::from("There are no lists to fetch yet.")),
        r => r?,
    };
    let (l, now) = lists::open(&d, &reserve, &trusted(notes(&v).0, store)).map_err(|e| {
        crate::println!("[lists] the list was refused: {e:?}");
        String::from(match e {
            Refused::Form => "What came can't be read, so the lists stay as they are.",
            Refused::Signature => "What came isn't signed for Zarus OS, so the lists stay as they are.",
            Refused::Old => "What came is older than the lists here, so they stay as they are.",
        })
    })?;
    crate::println!("[lists] number {} of {}: {} files", l.number, l.date, l.files.len());
    let of = |f: &File| sysfiles::NAMES.iter().position(|n| *n == f.name);
    let want: Vec<(&File, Option<usize>)> = l.files.iter().map(|f| (f, of(f))).filter(|(f, k)| match k {
        Some(k) => !same(*k, f),
        None => !v.read_path(&path(f)).ok().flatten().is_some_and(|d| crate::crypto::sha256(&d) == f.sha256),
    }).collect();
    let all: u64 = want.iter().map(|(f, _)| f.size).sum();
    let (mut before, mut changed) = (0, Vec::new());
    let mut all_of_them = || -> Result<(), String> {
        for (f, k) in &want {
            let d = sysupdate::bytes(&f.url, f.size, &mut |n| {
                set_lists_status(true, &format!("Downloading the newest lists: {} of {} MB", (before + n) >> 20, (all >> 20).max(1)), false);
            })?;
            if d.len() as u64 != f.size || crate::crypto::sha256(&d) != f.sha256 {
                crate::println!("[lists] {} isn't what was signed", f.name);
                return Err(String::from("What came is not what was signed, so it isn't used."));
            }
            before += f.size;
            crate::net::make_folders(&v, f.name)?;
            v.write_path(&path(f), &d)?;
            if let Some(k) = *k {
                sysfiles::replace(k, d);
                changed.push(k);
            }
        }
        Ok(())
    };
    let r = all_of_them();
    // (Those that came whole are good, whatever happened to the next one.)
    lists_in_use(&changed);
    r?;
    v.write_path(NOTES, format!("trust {} {} {}\nlooked {}\n", now.key_number, hex(&now.key), now.list, sysupdate::today()).as_bytes())?;
    crate::nvme::flush();
    Ok(if want.is_empty() { format!("Up to date: the lists of {}.", l.date) } else { format!("Updated to the lists of {}.", l.date) })
}

fn path(f: &File) -> String {
    format!("{DIR}\\{}", f.name.replace('/', "\\"))
}

/// Look now, on a thread of its own. False: something else is being fetched.
pub fn begin() -> bool {
    if !sysupdate::take_turn() {
        set_lists_status(false, "A new version of Zarus OS is being fetched: try again after it.", true);
        return false;
    }
    set_lists_status(true, "Looking for newer lists...", false);
    let _ = sched::spawn_named("Protection lists", || {
        let r = refresh();
        sysupdate::give_turn();
        let (ok, text) = match r {
            Ok(t) => (true, t),
            Err(e) => (false, e),
        };
        crate::println!("[lists] {text}");
        set_lists_status(false, &text, !ok);
    });
    true
}

pub fn start() {
    // ("none" in an emulator: nothing goes out by itself there.)
    if crate::store::signers().is_none() || !sysupdate::open() {
        return;
    }
    sched::spawn_named("Lists of the day", || {
        while crate::safeupdate::busy() || !crate::prefs::LOADED.load(Relaxed) {
            sched::sleep_ms(1000);
        }
        // (After the look for a new system, which a start also brings.)
        let mut next = time::uptime_ms() + 120_000;
        loop {
            sched::sleep_lazy(10_000, 60_000);
            if time::uptime_ms() < next || DAILY.load(Relaxed) == 0 || time::date().is_none() || crate::power::asleep() || !sysupdate::online() {
                continue;
            }
            // Nobody tapped anything, so the firewall isn't made to ask now.
            if crate::firewall::would_ask(crate::user::playnet::UPDATES, &crate::store::HOSTS) {
                continue;
            }
            next = time::uptime_ms() + AGAIN_MS;
            if crate::fat::stick_volume().is_ok_and(|v| notes(&v).1 != sysupdate::today()) {
                begin();
            }
        }
    });
}
