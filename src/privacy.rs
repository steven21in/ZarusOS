//! Privacy: who may use the camera and the microphone, a record of every use, and the
//! signs on screen while they are on (a dot in the top bar, a short notice).
//!
//! Each app has a setting per device: Always, Ask (a question when it wants the device:
//! Allow Once, Allow Always, Don't Allow) or Denied. Kept in PRIVACY.BIN on the stick
//! as text lines: `P app dev mode count date time` per app and `H app dev date time
//! secs outcome` per use (the newest 60), tab-separated.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use spin::Mutex;

pub const CAMERA: u8 = 0;
pub const MIC: u8 = 1;
/// Windows programs: the internet (sockets, DNS), and files on the stick outside the
/// program's own private folder (see user/sandbox.rs).
pub const NETWORK: u8 = 2;
pub const FILES: u8 = 3;
/// Windows programs: changing, renaming or deleting files in the protected folders
/// (Documents, Pictures, ...), the ransomware guard (ransom.rs).
pub const PROTECTED: u8 = 4;
pub const DEVICES: [&str; 5] = ["camera", "microphone", "internet", "files on the USB stick", "protected folders"];

pub const ALWAYS: u8 = 0;
pub const ASK: u8 = 1;
pub const DENIED: u8 = 2;
pub const MODES: [&str; 3] = ["Always", "Ask", "Denied"];

/// Outcomes in the history.
pub const ALLOWED: u8 = 0;
pub const ONCE: u8 = 1;
pub const BLOCKED: u8 = 2;

/// Built-in apps: Always unless changed.
const BUILT_IN: [&str; 4] = ["Camera", "Face ID", "Terminal", "Settings"];
const HISTORY_KEEP: usize = 60;
const FILE: &str = "PRIVACY.BIN";

#[derive(Clone)]
pub struct App {
    pub app: String,
    pub dev: u8,
    pub mode: u8,
    pub count: u32,
    /// FAT date and time of the last use (0: never).
    pub last: (u16, u16),
}

#[derive(Clone)]
pub struct Event {
    pub app: String,
    pub dev: u8,
    pub at: (u16, u16),
    pub secs: u32,
    pub outcome: u8,
}

struct Store {
    loaded: bool,
    apps: Vec<App>,
    history: Vec<Event>,
}

static STORE: Mutex<Store> = Mutex::new(Store { loaded: false, apps: Vec::new(), history: Vec::new() });
/// Show the dot (and the notice) while a device is on.
pub static DOT: AtomicBool = AtomicBool::new(true);
/// How many users each device has right now.
static IN_USE: [AtomicU32; 5] = [const { AtomicU32::new(0) }; 5];
/// Bumped on every change (the Settings page redraws when it moves).
pub static GENERATION: AtomicU32 = AtomicU32::new(0);

fn changed() {
    GENERATION.fetch_add(1, Ordering::Relaxed);
}

/// Read PRIVACY.BIN once (when the stick is there).
fn load() {
    if STORE.lock().loaded {
        return;
    }
    let data = crate::files::stick().and_then(|(disk, start)| crate::fat::Volume::open_at(disk, start).ok()).and_then(|v| v.read_path(FILE).ok().flatten());
    let mut s = STORE.lock();
    if s.loaded {
        return;
    }
    s.loaded = true;
    let Some(data) = data else { return };
    let text = String::from_utf8_lossy(&data);
    for line in text.lines() {
        let f: Vec<&str> = line.split('\t').collect();
        let num = |k: usize| f.get(k).and_then(|v| v.parse::<u32>().ok()).unwrap_or(0);
        match f.first() {
            Some(&"P") if f.len() >= 7 => s.apps.push(App {
                app: String::from(f[1]),
                dev: (num(2) as u8).min(DEVICES.len() as u8 - 1),
                mode: (num(3) as u8).min(2),
                count: num(4),
                last: (num(5) as u16, num(6) as u16),
            }),
            Some(&"H") if f.len() >= 7 => s.history.push(Event {
                app: String::from(f[1]),
                dev: (num(2) as u8).min(DEVICES.len() as u8 - 1),
                at: (num(3) as u16, num(4) as u16),
                secs: num(5),
                outcome: (num(6) as u8).min(2),
            }),
            Some(&"D") => DOT.store(num(1) != 0, Ordering::Relaxed),
            _ => {}
        }
    }
}

/// Write PRIVACY.BIN (on its own thread: callers may hold locks).
fn save() {
    let _ = crate::sched::spawn(|| {
        let text = {
            let s = STORE.lock();
            let mut t = format!("D\t{}\n", DOT.load(Ordering::Relaxed) as u8);
            for a in &s.apps {
                t.push_str(&format!("P\t{}\t{}\t{}\t{}\t{}\t{}\n", a.app, a.dev, a.mode, a.count, a.last.0, a.last.1));
            }
            for e in &s.history {
                t.push_str(&format!("H\t{}\t{}\t{}\t{}\t{}\t{}\n", e.app, e.dev, e.at.0, e.at.1, e.secs, e.outcome));
            }
            t
        };
        static ONE: Mutex<()> = Mutex::new(());
        let _one = ONE.lock();
        if let Some((disk, start)) = crate::files::stick() {
            if let Ok(v) = crate::fat::Volume::open_at(disk, start) {
                if let Err(e) = v.write_path(FILE, text.as_bytes()) {
                    crate::println!("privacy: couldn't save: {e}");
                }
            }
        }
    });
}

/// (Windows file names: PROBE.EXE and probe.exe are the same program.)
fn find(s: &mut Store, app: &str, dev: u8) -> usize {
    if let Some(k) = s.apps.iter().position(|a| a.app.eq_ignore_ascii_case(app) && a.dev == dev) {
        return k;
    }
    // Browsers with a launch profile keep their files in their private folder without
    // a question at every start (Settings > Privacy can still open the whole stick).
    let mode = if BUILT_IN.contains(&app) {
        ALWAYS
    } else if dev == FILES && crate::nt::profiles::private_files(app) {
        DENIED
    } else {
        ASK
    };
    s.apps.push(App { app: String::from(app), dev, mode, count: 0, last: (0, 0) });
    s.apps.len() - 1
}

fn log(s: &mut Store, app: &str, dev: u8, secs: u32, outcome: u8) {
    s.history.push(Event { app: String::from(app), dev, at: crate::fat::now_fat(), secs, outcome });
    if s.history.len() > HISTORY_KEEP {
        let extra = s.history.len() - HISTORY_KEEP;
        s.history.drain(..extra);
    }
}

/// The setting for `app` on `dev`.
pub fn mode(app: &str, dev: u8) -> u8 {
    load();
    let mut s = STORE.lock();
    let k = find(&mut s, app, dev);
    s.apps[k].mode
}

pub fn set_mode(app: &str, dev: u8, mode: u8) {
    load();
    {
        let mut s = STORE.lock();
        let k = find(&mut s, app, dev);
        s.apps[k].mode = mode.min(2);
    }
    // Logged: a setting turned off by a stray tap is otherwise hard to find later.
    crate::println!("privacy: {app} {} set to {}", DEVICES.get(dev as usize).copied().unwrap_or("?"), ["Always", "Ask", "Denied"].get(mode.min(2) as usize).copied().unwrap_or("?"));
    changed();
    save();
}

/// May `app` use `dev` now? Asks the person when the setting is Ask (waits up to a
/// minute; no answer = no). Call from the app's own thread, never with the desktop held.
/// Returns whether it was allowed and how (ALLOWED, ONCE).
pub fn request(app: &str, dev: u8) -> Result<u8, String> {
    let shown = crate::desktop::shown_app(app);
    let refused = || format!("{shown} isn't allowed to use the {}. Change it in Settings > Privacy.", DEVICES[dev as usize]);
    match mode(app, dev) {
        ALWAYS => Ok(ALLOWED),
        DENIED => {
            {
                let mut s = STORE.lock();
                log(&mut s, app, dev, 0, BLOCKED);
            }
            changed();
            save();
            Err(refused())
        }
        _ => {
            // 0 once, 1 always, 2 don't allow; none yet: 9.
            static ANSWER: AtomicU32 = AtomicU32::new(9);
            static ASKING: Mutex<()> = Mutex::new(());
            let _one = ASKING.lock();
            // Answered while we waited for the question before ours? (A browser asks
            // from many threads at once; each would ask again after "Always Allow".)
            match mode(app, dev) {
                ALWAYS => return Ok(ALLOWED),
                DENIED => return Err(refused()),
                _ => {}
            }
            ANSWER.store(9, Ordering::SeqCst);
            let first = !STORE.lock().history.iter().any(|e| e.app == app && e.dev == dev);
            let body = if dev == PROTECTED {
                format!("Ransomware protection: only apps you allow may change or delete files in {}.", crate::ransom::folder_list())
            } else if first {
                format!("It has not used the {} before.", DEVICES[dev as usize])
            } else {
                String::from("You can change this later in Settings > Privacy.")
            };
            let title = if dev == PROTECTED { format!("\"{shown}\" wants to change your documents and pictures") } else { format!("\"{shown}\" wants to use the {}", DEVICES[dev as usize]) };
            // The question must be seen: wake a sleeping or dimmed screen first (a
            // program asked while the Surface slept and nobody saw it).
            if crate::power::asleep() {
                crate::power::wake_soon();
                let t = crate::time::uptime_ms() + 3000;
                while crate::power::asleep() && crate::time::uptime_ms() < t {
                    crate::sched::sleep_ms(50);
                }
            }
            crate::idle::activity();
            crate::desktop::ask_permission(&title, &body, dev, |k| ANSWER.store(k as u32, Ordering::SeqCst));
            // Two minutes to answer, then Don't Allow.
            let until = crate::time::uptime_ms() + 120_000;
            let mut k = 9;
            while crate::time::uptime_ms() < until {
                k = ANSWER.load(Ordering::SeqCst);
                // (A program that ends meanwhile takes its question along.)
                if k != 9 || crate::user::asked_to_end() {
                    break;
                }
                crate::sched::sleep_ms(50);
            }
            match k {
                0 => Ok(ONCE),
                1 => {
                    set_mode(app, dev, ALWAYS);
                    Ok(ALLOWED)
                }
                _ => {
                    if k == 2 {
                        set_mode(app, dev, DENIED);
                    } else {
                        crate::desktop::close_permission();
                    }
                    let mut s = STORE.lock();
                    log(&mut s, app, dev, 0, BLOCKED);
                    drop(s);
                    changed();
                    save();
                    Err(refused())
                }
            }
        }
    }
}

/// Record one use that has no "in use" period (a Windows program going online or
/// opening files outside its folder): counted and in the history, no notice.
pub fn note_use(app: &str, dev: u8, outcome: u8) {
    load();
    {
        let mut s = STORE.lock();
        let k = find(&mut s, app, dev);
        s.apps[k].count += 1;
        s.apps[k].last = crate::fat::now_fat();
        log(&mut s, app, dev, 0, outcome);
    }
    changed();
    save();
}

/// Is the device on (for the top bar's dot)?
pub fn in_use(dev: u8) -> bool {
    DOT.load(Ordering::Relaxed) && IN_USE[dev as usize].load(Ordering::Relaxed) > 0
}

/// A device in use: counted, shown, and written to the history when dropped.
pub struct Use {
    app: String,
    dev: u8,
    t0: u64,
    outcome: u8,
}

/// `app` turns `dev` on (after `request`, or for apps that may always).
pub fn begin(app: &str, dev: u8, outcome: u8) -> Use {
    load();
    let was = IN_USE[dev as usize].fetch_add(1, Ordering::SeqCst);
    // The notice: once per app and device in half a minute (switching cameras or
    // coming back from the gallery restarts the camera; one notice is enough).
    static LAST: Mutex<Option<(String, u8, u64)>> = Mutex::new(None);
    let now = crate::time::uptime_ms();
    let fresh = {
        let mut l = LAST.lock();
        let same = l.as_ref().is_some_and(|(a, d, t)| a == app && *d == dev && now - *t < 30_000);
        *l = Some((String::from(app), dev, now));
        !same
    };
    if DOT.load(Ordering::Relaxed) {
        if was == 0 {
            crate::desktop::refresh_bar_soon();
        }
        if fresh {
            let how = match outcome {
                ONCE => " (allowed once)",
                _ => "",
            };
            let title = if dev == CAMERA { "Camera on" } else { "Microphone on" };
            crate::desktop::notify(Some(1), title, &format!("{app} is using the {}{how}", DEVICES[dev as usize]));
        }
    }
    Use { app: String::from(app), dev, t0: now, outcome }
}

impl Drop for Use {
    fn drop(&mut self) {
        let secs = ((crate::time::uptime_ms() - self.t0) / 1000) as u32;
        {
            let mut s = STORE.lock();
            let k = find(&mut s, &self.app, self.dev);
            s.apps[k].last = crate::fat::now_fat();
            // Back-to-back runs by the same app (a camera switch: front off, back on)
            // make one entry.
            static LAST_END: Mutex<Option<(String, u8, u64)>> = Mutex::new(None);
            let now = crate::time::uptime_ms();
            let joined = LAST_END.lock().as_ref().is_some_and(|(a, d, t)| *a == self.app && *d == self.dev && self.t0.saturating_sub(*t) < 5_000);
            match s.history.last_mut() {
                Some(e) if joined && e.app == self.app && e.dev == self.dev && e.outcome == self.outcome => e.secs += secs,
                _ => {
                    // A use counts once, however often it switched cameras.
                    s.apps[k].count += 1;
                    log(&mut s, &self.app, self.dev, secs, self.outcome);
                }
            }
            *LAST_END.lock() = Some((self.app.clone(), self.dev, now));
        }
        if IN_USE[self.dev as usize].fetch_sub(1, Ordering::SeqCst) == 1 {
            crate::desktop::refresh_bar_soon();
        }
        changed();
        save();
    }
}

/// Apps known for `dev`, most used first.
pub fn apps(dev: u8) -> Vec<App> {
    load();
    let s = STORE.lock();
    let mut v: Vec<App> = s.apps.iter().filter(|a| a.dev == dev).cloned().collect();
    v.sort_by(|a, b| b.count.cmp(&a.count));
    v
}

/// The history, newest first.
pub fn history() -> Vec<Event> {
    load();
    STORE.lock().history.iter().rev().cloned().collect()
}

pub fn clear_history() {
    STORE.lock().history.clear();
    changed();
    save();
}

pub fn set_dot(on: bool) {
    DOT.store(on, Ordering::Relaxed);
    changed();
    save();
    crate::desktop::refresh_bar_soon();
}

/// An uninstalled program: drop its settings and history. Returns how many entries went.
pub fn forget(app: &str) -> usize {
    load();
    let n = {
        let mut s = STORE.lock();
        let before = s.apps.len() + s.history.len();
        s.apps.retain(|a| !a.app.eq_ignore_ascii_case(app));
        s.history.retain(|e| !e.app.eq_ignore_ascii_case(app));
        before - s.apps.len() - s.history.len()
    };
    if n > 0 {
        changed();
        save();
    }
    n
}

/// "today 20:29", "yesterday 18:02", "12 Dec 09:15".
pub fn when(at: (u16, u16)) -> String {
    if at.0 == 0 {
        return String::from("never");
    }
    let (d, t) = at;
    let (day, month) = ((d & 31) as u8, ((d >> 5) & 15) as u8);
    let (h, m) = (t >> 11, (t >> 5) & 63);
    let today = crate::fat::now_fat().0;
    let day_text = if d == today {
        String::from("today")
    } else if d + 1 == today {
        String::from("yesterday")
    } else {
        crate::prefs::day_text(month, day)
    };
    format!("{day_text} {}", crate::prefs::time_text(h as u8, m as u8))
}

/// "2 s", "3 min", "1 h 5 min".
pub fn duration(secs: u32) -> String {
    match secs {
        0..=59 => format!("{secs} s"),
        60..=3599 => format!("{} min", secs / 60),
        _ => format!("{} h {} min", secs / 3600, secs % 3600 / 60),
    }
}

/// Shell: `privacy` (settings + history), `privacy ask APP` (the question, as a Windows
/// app would get it), `privacy set APP always|ask|denied`, `privacy clear`, `privacy dot on|off`.
pub fn command(rest: &str) {
    let rest = rest.trim();
    let (word, arg) = rest.split_once(' ').map_or((rest, ""), |(a, b)| (a, b.trim()));
    match word {
        "ask" => {
            let app = if arg.is_empty() { "TestApp.exe" } else { arg };
            let app = String::from(app);
            let _ = crate::sched::spawn(move || match request(&app, CAMERA) {
                Ok(how) => {
                    crate::println!("privacy: {app} allowed ({})", if how == ONCE { "once" } else { "always" });
                    let _u = begin(&app, CAMERA, how);
                    crate::sched::sleep_ms(3000);
                }
                Err(e) => crate::println!("privacy: {e}"),
            });
        }
        "set" => {
            // privacy set APP [camera|microphone|internet|files] always|ask|denied
            let (rest, m) = arg.rsplit_once(' ').unwrap_or((arg, ""));
            let (app, dev) = match rest.rsplit_once(' ') {
                Some((a, d)) => match DEVICES.iter().position(|x| x.split(' ').next().is_some_and(|w| w.eq_ignore_ascii_case(d))) {
                    Some(k) => (a, k as u8),
                    None => (rest, CAMERA),
                },
                None => (rest, CAMERA),
            };
            match MODES.iter().position(|x| x.eq_ignore_ascii_case(m)) {
                Some(k) if !app.is_empty() => {
                    set_mode(app, dev, k as u8);
                    crate::println!("privacy: {app} {} = {}", DEVICES[dev as usize], MODES[k]);
                }
                _ => crate::println!("privacy set APP [camera|microphone|internet|files] always|ask|denied"),
            }
        }
        "clear" => {
            clear_history();
            crate::println!("privacy: history cleared");
        }
        "forget" => {
            let n = forget(arg);
            crate::println!("privacy: {n} entries of {arg} forgotten");
        }
        "dot" => set_dot(arg != "off"),
        _ => {
            for dev in 0..DEVICES.len() as u8 {
                for a in apps(dev) {
                    crate::println!("{} {}: {} ({} use{}, last {})", a.app, DEVICES[dev as usize], MODES[a.mode as usize], a.count, if a.count == 1 { "" } else { "s" }, when(a.last));
                }
            }
            for e in history().iter().take(10) {
                crate::println!("  {} {} {} {} {}", when(e.at), e.app, DEVICES[e.dev as usize], duration(e.secs), ["allowed", "allowed once", "blocked"][e.outcome as usize]);
            }
        }
    }
}
