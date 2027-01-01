//! Small choices of Settings that no other file keeps: how times and dates are written,
//! what the lock screen shows, and Night light. Kept in PREFS.TXT on the stick, one
//! `name=value` a line.

use alloc::format;
use alloc::string::String;
use core::sync::atomic::{AtomicU8, Ordering::Relaxed};
use spin::Mutex;

pub const FILE: &str = "PREFS.TXT";

/// 0: 24-hour clock, 1: 12-hour.
pub static CLOCK12: AtomicU8 = AtomicU8::new(0);
/// 0: "22 Dec", 1: "22/12", 2: "12/22".
pub static DATE: AtomicU8 = AtomicU8::new(0);
/// The lock screen's clock (LOCK_*).
pub static LOCK_STYLE: AtomicU8 = AtomicU8::new(0);
pub const LOCK_SMALL: u8 = 1;
pub const LOCK_TWO: u8 = 2;
pub static LOCK_BATTERY: AtomicU8 = AtomicU8::new(1);
pub static LOCK_WIFI: AtomicU8 = AtomicU8::new(1);
/// Night light: on, by the hour (else all day), warmth (WARMTH index), first and last
/// hour (index into FROM and UNTIL).
pub static NIGHT: AtomicU8 = AtomicU8::new(0);
pub static NIGHT_HOURS: AtomicU8 = AtomicU8::new(1);
pub static NIGHT_WARMTH: AtomicU8 = AtomicU8::new(1);
pub static NIGHT_FROM: AtomicU8 = AtomicU8::new(1);
pub static NIGHT_UNTIL: AtomicU8 = AtomicU8::new(1);
/// The Gallery: the oldest photos first; how large they are (0 small, 1 middle, 2 large).
pub static GALLERY_OLDEST: AtomicU8 = AtomicU8::new(0);
pub static GALLERY_SIZE: AtomicU8 = AtomicU8::new(1);
/// Written under the clock on the lock screen.
static MESSAGE: Mutex<String> = Mutex::new(String::new());

pub const FROM: [u8; 4] = [19, 20, 21, 22];
pub const UNTIL: [u8; 4] = [5, 6, 7, 8];
/// How much of red, green and blue is left, of 256: about 5000, 4000, 3200 and 2500 K.
const WARMTH: [[u32; 3]; 4] = [[256, 230, 200], [256, 208, 160], [256, 184, 116], [256, 160, 72]];

/// Name in the file, the value, how many choices it has.
static ALL: [(&str, &AtomicU8, u8); 37] = [
    ("clock12", &CLOCK12, 2),
    ("date", &DATE, 3),
    ("lock-clock", &LOCK_STYLE, 3),
    ("lock-battery", &LOCK_BATTERY, 2),
    ("lock-wifi", &LOCK_WIFI, 2),
    ("night", &NIGHT, 2),
    ("night-hours", &NIGHT_HOURS, 2),
    ("night-warmth", &NIGHT_WARMTH, 4),
    ("night-from", &NIGHT_FROM, 4),
    ("night-until", &NIGHT_UNTIL, 4),
    ("volume", &crate::sound::VOLUME, 201),
    ("volume-booster", &crate::sound::BOOSTER, 2),
    ("muted", &crate::sound::MUTED, 2),
    ("microphone", &crate::sound::MIC_LEVEL, 101),
    ("start-up-tune", &crate::sound::CHIME, 2),
    ("internet-time", &crate::nettime::AUTO, 2),
    ("gallery-oldest", &GALLERY_OLDEST, 2),
    ("gallery-size", &GALLERY_SIZE, 3),
    ("wallpaper", &crate::wallpaper::CHOICE, crate::wallpaper::CHOICES),
    ("wallpaper-fit", &crate::wallpaper::FIT, 3),
    ("wallpaper-lock", &crate::wallpaper::LOCK, 2),
    ("wallpaper-daily", &crate::wallpaper::DAILY, 2),
    ("accent", &crate::theme::ACCENT, crate::theme::ACCENTS.len() as u8),
    ("font", &crate::theme::FONT, crate::theme::FONTS.len() as u8),
    ("look", &crate::theme::LOOK, crate::theme::LOOKS.len() as u8),
    ("icons", &crate::theme::ICONS, crate::theme::STYLES.len() as u8),
    ("malware-check", &crate::malscan::ON, 2),
    ("ransomware-guard", &crate::ransom::ON, 2),
    ("malware-notify", &crate::avscan::NOTIFY, 2),
    ("malware-daily", &crate::listsync::DAILY, 2),
    ("suggest-words", &crate::typing::SUGGEST, 2),
    ("correct-words", &crate::typing::CORRECT, 2),
    ("learn-words", &crate::typing::LEARN, 2),
    ("system-look", &crate::sysupdate::LOOK, 2),
    ("system-night", &crate::sysupdate::NIGHT, 2),
    ("graphics-off", &crate::gpu::uses::OFF, crate::gpu::uses::OFF_VALUES),
    ("graphics-on", &crate::gpu::uses::ON, crate::gpu::uses::OFF_VALUES),
];

/// This start is for an update at night: no tune, and to sleep again when it is done.
/// (The next `write` leaves the line out: it is for one start.)
pub static QUIET: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// The next start is such a one.
pub fn quiet_start() {
    let add = |v: &crate::fat::Volume| -> Result<(), String> {
        let mut t = v.read_path(FILE)?.unwrap_or_default();
        t.extend_from_slice(b"quiet-start=1\n");
        v.write_path(FILE, &t)
    };
    if let Err(e) = crate::fat::stick_volume().and_then(|v| add(&v)) {
        crate::println!("settings: PREFS.TXT not saved: {e}");
    }
}

/// PREFS.TXT has been read (or there was none).
pub static LOADED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

fn take(file: &[u8]) {
    for line in String::from_utf8_lossy(file).lines() {
        let Some((k, v)) = line.split_once('=') else { continue };
        if k == "lock-message" {
            *MESSAGE.lock() = String::from(v);
        } else if k == "quiet-start" {
            QUIET.store(true, Relaxed);
        } else if crate::notices::load_line(k, v) {
            // Kept there.
        } else if crate::advanced::load_line(k, v) {
            // Kept there.
        } else if crate::zones::load_line(k, v) {
            crate::time::changed();
        } else if let Some((_, a, n)) = ALL.iter().find(|x| x.0 == k)
            && let Some(v) = v.trim().parse::<u8>().ok().filter(|v| v < n)
        {
            a.store(v, Relaxed);
        }
    }
}

/// The choices as the firmware read them, before our own drivers run: the start-up tune
/// needs its volume at once.
pub fn load_early() {
    take(crate::sysfiles::prefs());
}

/// Read PREFS.TXT (at start) and start what goes by the clock: Night
/// light, and a wallpaper that changes every day.
pub fn load() {
    if let Ok(Some(b)) = crate::fat::boot_volume().and_then(|(v, _)| v.read_path(FILE)) {
        take(&b);
    }
    crate::gpu::uses::apply_flags();
    LOADED.store(true, Relaxed);
    if QUIET.load(Relaxed) {
        save();
    }
    crate::nettime::start();
    crate::sched::spawn_named("By the hour", || loop {
        apply_night();
        crate::theme::hourly();
        if crate::wallpaper::daily() {
            crate::wallpaper::refresh();
        }
        crate::sched::sleep_ms(15_000);
    });
}

/// Show the time of another zone, and keep it.
pub fn set_zone(id: crate::zones::Id) {
    crate::zones::choose(id);
    save();
}

/// The time was set by hand (in the zone shown).
pub fn set_time(local: i64) {
    crate::zones::set_local(local);
    save();
}

/// Change a choice and save it.
pub fn set(what: &AtomicU8, v: u8) {
    what.store(v, Relaxed);
    save();
}

pub fn message() -> String {
    MESSAGE.lock().clone()
}

pub fn set_message(t: &str) {
    *MESSAGE.lock() = t.chars().filter(|c| !c.is_control()).take(63).collect();
    save();
}

/// Write the choices to the disk, soon.
pub fn save() {
    // One writer at a time, each with the values of that moment: the last one wins.
    static SAVING: Mutex<()> = Mutex::new(());
    let _ = crate::sched::spawn(|| {
        while SAVING.try_lock().map(|_g| write()).is_none() {
            crate::sched::sleep_ms(20);
        }
    });
}

fn write() {
    let mut t = String::new();
    for (k, a, _) in ALL.iter() {
        t += &format!("{k}={}\n", a.load(Relaxed));
    }
    t += &format!("lock-message={}\n", message());
    t += &crate::zones::save_text();
    t += &crate::notices::save_text();
    t += &crate::advanced::save_text();
    if let Err(e) = crate::fat::boot_volume().and_then(|(v, _)| v.write_path(FILE, t.as_bytes())) {
        crate::println!("settings: PREFS.TXT not saved: {e}");
    }
}

// ---- times and dates ----

/// "17:05" or "5:05 pm".
pub fn time_text(h: u8, m: u8) -> String {
    if CLOCK12.load(Relaxed) == 0 {
        format!("{h:02}:{m:02}")
    } else {
        format!("{}:{m:02} {}", (h + 11) % 12 + 1, if h < 12 { "am" } else { "pm" })
    }
}

/// Day and month: "22 Dec", "22/12" or "12/22".
pub fn day_text(month: u8, day: u8) -> String {
    const MON: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    match DATE.load(Relaxed) {
        0 => format!("{day} {}", MON[(month as usize).clamp(1, 12) - 1]),
        1 => format!("{day}/{month}"),
        _ => format!("{month}/{day}"),
    }
}

// ---- Night light ----

/// Should the screen be warm at hour `h`?
fn warm_at(h: u8) -> bool {
    if NIGHT.load(Relaxed) == 0 {
        return false;
    }
    let (from, until) = (FROM[NIGHT_FROM.load(Relaxed) as usize], UNTIL[NIGHT_UNTIL.load(Relaxed) as usize]);
    NIGHT_HOURS.load(Relaxed) == 0 || h >= from || h < until
}

/// Is the screen meant to be warm now?
pub fn warm_now() -> bool {
    warm_at(crate::time::clock().map_or(12, |(h, _)| h))
}

/// Make the screen's colours what they should be now.
pub fn apply_night() {
    static LAST: Mutex<Option<[u32; 3]>> = Mutex::new(None);
    let want = if warm_now() { WARMTH[NIGHT_WARMTH.load(Relaxed) as usize] } else { [256; 3] };
    let mut last = LAST.lock();
    // Never touch the display before Night light is first used.
    if (last.is_none() && want == [256; 3]) || crate::power::asleep() {
        return;
    }
    if *last != Some(want) || !crate::gpu::tint_holds() {
        if crate::gpu::tint(want) {
            *last = Some(want);
        }
    }
}

/// Shell: `night` (state), `night check` (the hours, for tests).
pub fn command(rest: &str) {
    if rest.trim() == "check" {
        let warm: alloc::vec::Vec<String> = (0..24).filter(|&h| warm_at(h)).map(|h| format!("{h}")).collect();
        crate::println!("night: warm at {}", if warm.is_empty() { String::from("no hour") } else { warm.join(" ") });
        return;
    }
    crate::println!("night light: {}, warm now: {}, warmth {:?}; {}", if NIGHT.load(Relaxed) != 0 { "on" } else { "off" }, warm_now(), WARMTH[NIGHT_WARMTH.load(Relaxed) as usize], crate::gpu::tint_info());
}
