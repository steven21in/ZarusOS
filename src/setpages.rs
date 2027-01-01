//! What a tap on the cards of Settings' pages does, and what is picked there. The pages
//! themselves are drawn by SETTINGS.EXE (apps/settings, where this file's other half is).

use super::*;
use alloc::vec;
use crate::{cleanup, nettime, prefs, signins, zones};
use super::codes::setpages::{TAB, PICK, CMD, LEVEL, TRIES, KEEP, CAM, FWMODE, SLEEP, LOOK, TRIED, MODE, PREF, MESSAGE, RELEASE, ZONES_BY, MONTH, SET_DATE, TYPING, AUTO_TIME, CLOCK, DAY, FORGET, TICK, CLEAN, SOUND, GPU_USE, INSTALL, RESTART, REMOVE, TO_WINDOWS, UPDATE};
pub(super) use super::codes::setpages::SHORTCUT;

#[path = "lookpage.rs"]
pub(super) mod lookpage;
#[path = "avpage.rs"]
pub(super) mod avpage;
#[path = "notepage.rs"]
pub(super) mod notepage;
#[path = "advpage.rs"]
pub(super) mod advpage;

// Touch codes inside `Target::Set` (20000.. is these pages').
pub(super) const FIRST: u16 = 20000;
pub(super) const LAST: u16 = 20739;

/// Choices kept in prefs.rs: PREF + 10 * the line here + the new value.
static PREFS: [&AtomicU8; 10] = [
    &prefs::CLOCK12,
    &prefs::DATE,
    &prefs::LOCK_STYLE,
    &prefs::LOCK_BATTERY,
    &prefs::LOCK_WIFI,
    &prefs::NIGHT,
    &prefs::NIGHT_HOURS,
    &prefs::NIGHT_WARMTH,
    &prefs::NIGHT_FROM,
    &prefs::NIGHT_UNTIL,
];

/// About > Update: every change of the new version, not only the first.
pub(crate) static ALL_NEWS: AtomicBool = AtomicBool::new(false);
/// Shell commands behind buttons.
const CMDS: [&str; 3] = ["acttab 3 open", "snip", "open 5"];
/// Brightness levels in the list on the Display page.
const LEVELS: [(&str, &str, u32); 4] = [("Dark room", "20%", 20), ("Indoors", "50%", 50), ("Bright room", "75%", 75), ("Outdoors", "100%", 100)];

/// The tab and the picked row of each page.
pub(crate) static TABS: [AtomicU8; NAMES.len()] = [const { AtomicU8::new(0) }; NAMES.len()];
pub(crate) static PICKS: [AtomicU8; NAMES.len()] = [const { AtomicU8::new(0) }; NAMES.len()];
/// Privacy: the app list as last drawn, and the app whose cards are shown. The list is
/// sorted by use and Face ID's count grows at every lock, so a row number alone can
/// name a different app by the time a tap comes: taps go by these names.
static PV_NAMES: spin::Mutex<Vec<String>> = spin::Mutex::new(Vec::new());
pub(crate) static PV_PICKED: spin::Mutex<String> = spin::Mutex::new(String::new());
/// The version What's new is about (0: the one running).
pub(crate) static NEWS: AtomicU8 = AtomicU8::new(0);
/// The time zone list shows plain offsets instead of places.
pub(crate) static BY_OFFSET: AtomicBool = AtomicBool::new(false);
/// The calendar's month (year * 12 + month - 1, 0 = this month) and day picked (0 = none).
pub(crate) static CAL_MONTH: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
pub(crate) static CAL_DAY: AtomicU8 = AtomicU8::new(0);
const CLOCK_STEPS: [(&str, i64); 4] = [("Hour -", -3600), ("Hour +", 3600), ("Minute -", -60), ("Minute +", 60)];

fn tab(page: u8) -> usize {
    TABS[page as usize].load(Ordering::Relaxed) as usize
}

fn pick(page: u8, rows: usize) -> usize {
    (PICKS[page as usize].load(Ordering::Relaxed) as usize).min(rows.saturating_sub(1))
}

/// Privacy: the names of the apps in the list as the window shows it, and the picked one.
pub(super) fn privacy_rows(sel: usize, names: Vec<String>) {
    PICKS[P_PRIVACY as usize].store(sel as u8, Ordering::Relaxed);
    *PV_PICKED.lock() = names.get(sel).cloned().unwrap_or_default();
    *PV_NAMES.lock() = names;
}

/// A tap with a code of this file's.
pub(super) fn tap(d: &mut Desk, code: u16) {
    let page = PAGE.load(Ordering::Relaxed);
    match code {
        c if (TAB..TAB + 10).contains(&c) => {
            TABS[page as usize].store((c - TAB) as u8, Ordering::Relaxed);
            if page == P_FIREWALL {
                fwpage::set_tab((c - TAB) as u8);
            }
            reset_list(sl::CARDS);
            if page == P_ABOUT {
                // Hardware or time zones on the left.
                reset_list(sl::SIDE);
                CAL_MONTH.store(0, Ordering::Relaxed);
                CAL_DAY.store(0, Ordering::Relaxed);
            }
        }
        c if page == P_ABOUT && (PICK..PICK + 200).contains(&c) => {
            // A guest changes nothing for the others.
            if let Some(id) = zone_list().get((c - PICK) as usize).filter(|_| !crate::accounts::current_account().guest) {
                prefs::set_zone(*id);
                CAL_DAY.store(0, Ordering::Relaxed);
                reset_list(sl::SIDE);
            }
        }
        c if (ZONES_BY..ZONES_BY + 2).contains(&c) => {
            BY_OFFSET.store(c != ZONES_BY, Ordering::Relaxed);
            reset_list(sl::SIDE);
        }
        c if (MONTH..MONTH + 3).contains(&c) => {
            let (y, m) = cal_month();
            CAL_MONTH.store(match c - MONTH {
                0 => (y * 12 + m as u32 - 2).max(2024 * 12),
                1 => 0,
                _ => (y * 12 + m as u32).min(2099 * 12 + 11),
            }, Ordering::Relaxed);
            CAL_DAY.store(0, Ordering::Relaxed);
        }
        c if (DAY + 1..DAY + 32).contains(&c) => CAL_DAY.store((c - DAY) as u8, Ordering::Relaxed),
        AUTO_TIME => {
            if crate::accounts::current_account().admin {
                let on = nettime::AUTO.load(Ordering::Relaxed) == 0;
                prefs::set(&nettime::AUTO, on as u8);
                nettime::check_now();
            }
        }
        SET_DATE => {
            let ((y, m), d) = (cal_month(), CAL_DAY.load(Ordering::Relaxed));
            let day = crate::time::days_from_civil(y as i64, m as i64, d as i64);
            if d != 0 && by_hand() {
                let _ = crate::sched::spawn(move || {
                    ask(&format!("Set the date to {d} {} {y}?", crate::time::MONTHS[m as usize - 1]), "The time of day stays. Windows keeps its own date.", "Set the date", move || {
                        prefs::set_time(day * 86_400 + crate::time::seconds_today().unwrap_or(0) as i64);
                        CAL_MONTH.store(0, Ordering::Relaxed);
                        CAL_DAY.store(0, Ordering::Relaxed);
                        redraw_soon();
                    });
                });
            }
            return;
        }
        c if (CLOCK..CLOCK + CLOCK_STEPS.len() as u16).contains(&c) => {
            if let Some(t) = crate::time::local_seconds().filter(|_| by_hand()) {
                prefs::set_time(t + CLOCK_STEPS[(c - CLOCK) as usize].1);
            }
        }
        c if (PICK..PICK + 200).contains(&c) => {
            PICKS[page as usize].store((c - PICK) as u8, Ordering::Relaxed);
            if page == P_PRIVACY {
                if let Some(n) = PV_NAMES.lock().get((c - PICK) as usize) {
                    *PV_PICKED.lock() = n.clone();
                }
            }
            reset_list(sl::CARDS);
            // Picking an app goes to its cards.
            if page == P_FIREWALL {
                TABS[page as usize].store(1, Ordering::Relaxed);
                fwpage::set_tab(1);
            }
            if page == P_APPS && tab(page) == 3 {
                TABS[page as usize].store(0, Ordering::Relaxed);
            }
            if page == P_ANTIVIRUS {
                TABS[page as usize].store(3, Ordering::Relaxed);
            }
        }
        c if (CMD..CMD + CMDS.len() as u16).contains(&c) => {
            ui::type_line(CMDS[(c - CMD) as usize]);
            return;
        }
        c if (LEVEL..LEVEL + LEVELS.len() as u16).contains(&c) => {
            AUTO_BRIGHT.store(false, Ordering::Relaxed);
            crate::power::set_brightness(LEVELS[(c - LEVEL) as usize].2);
            let _ = crate::sched::spawn(save_settings);
        }
        c if (TRIES..TRIES + 3).contains(&c) => {
            let mut o = crate::photos::sign_opts();
            o.tries = (c - TRIES) as u8 + 1;
            crate::photos::set_sign_opts(o);
        }
        c if (KEEP..KEEP + 3).contains(&c) => {
            let mut o = crate::photos::sign_opts();
            o.keep_days = crate::photos::KEEP_CHOICES[(c - KEEP) as usize];
            crate::photos::set_sign_opts(o);
        }
        c if (CAM..CAM + 2).contains(&c) => {
            let mut o = crate::photos::sign_opts();
            o.ir = c == CAM + 1;
            crate::photos::set_sign_opts(o);
        }
        c if (FWMODE..FWMODE + 3).contains(&c) => {
            use crate::firewall as fw;
            let apps = fw::apps();
            if let Some(a) = apps.get(pick(page, apps.len())) {
                fw::set_app_mode(&a.app, [fw::AppMode::Allow, fw::AppMode::Ask, fw::AppMode::Block][(c - FWMODE) as usize]);
            }
        }
        c if (SOUND..SOUND + 5).contains(&c) => {
            use crate::sound::{CHIME, MUTED};
            match c - SOUND {
                0 => prefs::set(&MUTED, 1 - MUTED.load(Ordering::Relaxed).min(1)),
                1 => prefs::set(&CHIME, 1 - CHIME.load(Ordering::Relaxed).min(1)),
                2 => {
                    let _ = crate::sched::spawn(|| crate::sound::command("chime"));
                    return;
                }
                4 => crate::sound::boost(crate::sound::loudest() == 100),
                _ => levels::try_mic(),
            }
        }
        c if (TYPING..TYPING + 3).contains(&c) => crate::typing::turn(c - TYPING),
        c if c == TYPING + 3 => {
            let _ = crate::sched::spawn(|| {
                ask("Forget the learned words?", "The words the on-screen keyboard learned from you are erased. Suggestions start over.", "Forget", || {
                    let _ = crate::sched::spawn(|| {
                        crate::typing::forget();
                        redraw_soon();
                    });
                });
            });
            return;
        }
        SLEEP => {
            ui::type_line("sleep");
            return;
        }
        TRIED => {
            TABS[P_ACCOUNT as usize].store(1, Ordering::Relaxed);
            set_page(P_ACCOUNT);
        }
        LOOK => {
            let _ = crate::sched::spawn(|| {
                look_for_room();
                cleanup::start();
                crate::files::ensure_locations();
                open_settings("storage");
            });
            return;
        }
        INSTALL => {
            if crate::accounts::is_admin() {
                ask_install(d);
            }
            return;
        }
        c if (UPDATE..UPDATE + 7).contains(&c) => {
            if !update_tap(d, c - UPDATE) {
                return;
            }
        }
        REMOVE => {
            if crate::accounts::is_admin() {
                ask_remove(d);
            }
            return;
        }
        TO_WINDOWS => {
            crate::ui::type_line("windows");
            return;
        }
        RESTART => {
            super::power_action("reboot");
            return;
        }
        c if (MODE..MODE + 50).contains(&c) => {
            let k = c - MODE;
            let app = if page == P_APPS {
                apppage::picked_exe()
            } else {
                Some(PV_PICKED.lock().clone()).filter(|a| !a.is_empty())
            };
            if let Some(app) = app {
                let (dev, m) = ((k / 10) as u8, (k % 10) as u8);
                crate::println!("settings: privacy {app} {} -> {} tapped", crate::privacy::DEVICES[dev as usize], crate::privacy::MODES[m as usize]);
                // Face ID or Camera losing the camera breaks a feature (unlock on the lock
                // screen): never on one stray tap.
                if m == crate::privacy::DENIED && dev == 0 && matches!(app.as_str(), "Face ID" | "Camera") && crate::privacy::mode(&app, dev) != m {
                    let body = if app == "Face ID" { "Face unlock on the lock screen will stop working until you allow it again." } else { "The Camera app won't be able to take pictures until you allow it again." };
                    super::super::ask_in(d, &format!("Turn off the camera for {app}?"), body, "Turn Off", move || {
                        crate::privacy::set_mode(&app, dev, m);
                        if let Some(d) = super::super::DESK.lock().as_mut() {
                            if super::super::view() == super::super::View::Settings {
                                super::draw(d);
                            }
                        }
                    });
                    return;
                }
                crate::privacy::set_mode(&app, dev, m);
            }
        }
        c if (GPU_USE..GPU_USE + 2 * crate::gpu::uses::USES.len() as u16).contains(&c) => {
            crate::gpu::uses::set(((c - GPU_USE) / 2) as usize, (c - GPU_USE) % 2 == 1);
            // The pointer and the screen change on a thread of their own: look again soon.
            redraw_soon();
        }
        c if (PREF..PREF + 10 * PREFS.len() as u16).contains(&c) => {
            prefs::set(PREFS[((c - PREF) / 10) as usize], ((c - PREF) % 10) as u8);
            if page == P_DISPLAY {
                let _ = crate::sched::spawn(prefs::apply_night);
            }
        }
        MESSAGE => {
            // Not a guest's to write.
            if !crate::accounts::current_account().guest {
                text_sheet(TextPurpose::LockMessage, "", &prefs::message());
            }
        }
        c if c == MESSAGE + 1 => prefs::set_message(""),
        FORGET => {
            let _ = crate::sched::spawn(|| {
                ask("Clear the sign-in history?", "The list of past sign-ins on this Surface is emptied. Photos of failed ones stay.", "Clear", || {
                    signins::clear();
                    redraw_soon();
                });
            });
            return;
        }
        c if (TICK..TICK + cleanup::JUNK.len() as u16).contains(&c) => cleanup::tick((c - TICK) as usize),
        CLEAN => {
            let _ = crate::sched::spawn(clean);
            return;
        }
        c if (RELEASE..RELEASE + 3).contains(&c) => {
            NEWS.store((c - RELEASE) as u8, Ordering::Relaxed);
            reset_list(sl::CARDS);
        }
        c if (SHORTCUT..SHORTCUT + 2).contains(&c) => apppage::toggle_shortcut(c - SHORTCUT),
        _ => return,
    }
    super::draw(d);
}

/// Delete what is ticked on Storage > Clean up, after asking.
fn clean() {
    let Some(r) = cleanup::report() else { return };
    let what: Vec<&str> = (0..cleanup::JUNK.len()).filter(|&k| cleanup::ticked(k) && r.junk[k].1 > 0).map(|k| cleanup::JUNK[k]).collect();
    if what.is_empty() || !crate::accounts::current_account().admin {
        return;
    }
    let body = format!("{}. They are deleted for good, not put in the Recycle Bin.", what.join(", "));
    ask(&format!("Free {}?", crate::files::size_text(cleanup::to_free(&r))), &body, "Delete", || {
        let _ = crate::sched::spawn(|| {
            let text = match cleanup::free() {
                Ok((n, None)) => format!("{} freed.", crate::files::size_text(n)),
                Ok((n, Some(why))) => format!("{} freed. {why}", crate::files::size_text(n)),
                Err(e) => e,
            };
            notify(None, "Storage", &text);
            cleanup::start();
            crate::files::ensure_locations();
        });
    });
}

/// Display & Brightness at its Graphics tab (`settings graphics`, the battery menu).
pub(super) fn show_graphics() {
    TABS[P_DISPLAY as usize].store(4, Ordering::Relaxed);
}

/// Storage at its Partitions tab, which has the installer (`settings install`).
pub(super) fn show_partitions() {
    TABS[P_STORAGE as usize].store(1, Ordering::Relaxed);
}

/// The App Manager's "Advanced options": program `k` of the list, its first tab.
pub(super) fn show_app(k: usize) {
    PICKS[P_APPS as usize].store(k as u8, Ordering::Relaxed);
    TABS[P_APPS as usize].store(0, Ordering::Relaxed);
}

// ---- Storage ----

/// Where an install could go, as the page shows it: what Install... asks about and uses
/// (None: not looked yet).
static PLACE: spin::Mutex<Option<crate::ssdinstall::Place>> = spin::Mutex::new(None);

/// Look at the SSD, and what is there. (The page asks for this one.)
pub(crate) fn look_for_room() -> Option<crate::ssdinstall::Place> {
    if !crate::bootdev::booted().0 && !crate::ssdinstall::working() {
        let p = crate::ssdinstall::find();
        *PLACE.lock() = Some(p);
    }
    PLACE.lock().clone()
}

fn ask_install(d: &mut Desk) {
    use crate::OS_NAME;
    use crate::ssdinstall::Place;
    let Some(place) = PLACE.lock().clone() else { return };
    let (title, body) = match &place {
        Place::Free(r) => (
            format!("Install {OS_NAME} on the SSD?"),
            format!("It gets the {} of free space for itself. What deleted partitions left there is lost for good. Windows stays, and the Surface then starts with {OS_NAME}. To go back, choose Restart into Windows.", crate::files::size_text(r.blocks() * 512)),
        ),
        Place::Ours(_) => (format!("Install {OS_NAME} again?"), String::from("The system on the SSD is replaced by this stick's version. Files and settings there stay.")),
        _ => return,
    };
    super::super::ask_in(d, &title, &body, "Install", move || {
        crate::ssdinstall::run(place);
        look_for_room();
        *PLACE.lock() = Some(crate::ssdinstall::find());
        crate::files::refresh_drives();
        redraw_soon();
    });
}

/// Take the system off the SSD: only when the page has found ours there.
fn ask_remove(d: &mut Desk) {
    use crate::OS_NAME;
    let Some(crate::ssdinstall::Place::Ours(n)) = PLACE.lock().clone() else { return };
    let body = format!("Its partition of {} is deleted, with all files, accounts and settings in it. Windows and every other partition stay, and so does this USB stick. This can't be undone.", crate::files::size_text(n * 512));
    super::super::ask_in(d, &format!("Remove {OS_NAME} from the SSD?"), &body, "Remove", || {
        crate::ssdinstall::remove();
        *PLACE.lock() = Some(crate::ssdinstall::find());
        crate::files::refresh_drives();
        redraw_soon();
    });
}

fn zone_list() -> Vec<zones::Id> {
    let now = zones::chosen();
    let mut v: Vec<zones::Id> = if now == 0 { Vec::new() } else { vec![now] };
    if BY_OFFSET.load(Ordering::Relaxed) {
        v.extend(zones::OFFSETS.iter().map(|&m| zones::offset(m)).filter(|&z| z != now));
    } else {
        v.extend((0..zones::ZONES.len()).map(zones::place).filter(|&z| z != now));
    }
    v
}

/// Year and month the calendar shows.
fn cal_month() -> (u32, u8) {
    match CAL_MONTH.load(Ordering::Relaxed) {
        0 => crate::time::date().map_or((2026, 1), |(y, m, ..)| (y as u32, m)),
        n => (n / 12, (n % 12) as u8 + 1),
    }
}

/// The time and date can be set here: by an administrator, once a zone is picked and
/// while the internet doesn't set them.
fn by_hand() -> bool {
    crate::accounts::current_account().admin && zones::chosen() != 0 && nettime::AUTO.load(Ordering::Relaxed) == 0
}

/// A tap on About > Update. True: the page is to be drawn again.
fn update_tap(d: &mut Desk, what: u16) -> bool {
    use crate::sysupdate as su;
    if what == 4 {
        ALL_NEWS.fetch_xor(true, Ordering::Relaxed);
        return true;
    }
    // (Whose system it is decides: the page says so instead of its buttons.)
    if !crate::accounts::is_admin() {
        return false;
    }
    match what {
        0 => drop(su::look_now()),
        1 => drop(su::download_now()),
        2 => su::stop(),
        3 => {
            let new = su::now().new.map_or(String::new(), |r| r.version.clone());
            super::super::ask_in(d, &format!("Restart into {} {new}?", crate::OS_NAME), "Save what you have open first: every app is closed. It takes about a minute.", "Restart", || drop(su::restart_now()));
            return false;
        }
        k => {
            let p = if k == 5 { &su::LOOK } else { &su::NIGHT };
            prefs::set(p, 1 - p.load(Ordering::Relaxed).min(1));
        }
    }
    true
}
