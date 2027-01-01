//! Time zones: places with their offset from GMT and summer time, or a plain offset.
//!
//! The clock chip keeps the local time of whatever zone Windows is set to, and Windows
//! reads it so. Zarus OS never writes it, or Windows would be wrong: it remembers how
//! far the chip is from GMT. The internet says that (`nettime`), or the time set by
//! hand. Until then the first zone picked is taken as the chip's.

use alloc::format;
use alloc::string::String;
use core::sync::atomic::{AtomicI64, AtomicU16, Ordering::Relaxed};

/// Summer time (one hour) from `start` to `end`: month, weekday (0 = Sunday) on or after
/// which day of the month, and the minute of that day, in GMT or in winter local time.
struct Summer {
    start: (u8, u8, u8, i64),
    end: (u8, u8, u8, i64),
    gmt: bool,
}

static EU: Summer = Summer { start: (3, 0, 25, 60), end: (10, 0, 25, 60), gmt: true };
static US: Summer = Summer { start: (3, 0, 8, 120), end: (11, 0, 1, 60), gmt: false };
static CHILE: Summer = Summer { start: (9, 0, 2, 240), end: (4, 0, 2, 180), gmt: true };
static EGYPT: Summer = Summer { start: (4, 5, 24, 0), end: (10, 4, 25, 1380), gmt: false };
static ISRAEL: Summer = Summer { start: (3, 5, 23, 120), end: (10, 0, 25, 60), gmt: false };
static AUSTRALIA: Summer = Summer { start: (10, 0, 1, 120), end: (4, 0, 1, 120), gmt: false };
static ZEALAND: Summer = Summer { start: (9, 0, 24, 120), end: (4, 0, 1, 120), gmt: false };

pub struct Zone {
    pub name: &'static str,
    /// Other places with the same time.
    pub also: &'static str,
    /// Minutes ahead of GMT in winter.
    base: i32,
    summer: Option<&'static Summer>,
}

const fn z(name: &'static str, also: &'static str, base: i32, summer: Option<&'static Summer>) -> Zone {
    Zone { name, also, base, summer }
}

/// From west to east. PREFS.TXT keeps the name, so one can be added anywhere.
pub static ZONES: [Zone; 50] = [
    z("Honolulu", "Hawaii", -600, None),
    z("Anchorage", "Alaska", -540, Some(&US)),
    z("Los Angeles", "San Francisco, Seattle", -480, Some(&US)),
    z("Phoenix", "Arizona", -420, None),
    z("Denver", "Salt Lake City", -420, Some(&US)),
    z("Mexico City", "Guatemala, Costa Rica", -360, None),
    z("Chicago", "Dallas, Houston", -360, Some(&US)),
    z("Bogota", "Lima, Quito", -300, None),
    z("New York", "Toronto, Miami", -300, Some(&US)),
    z("Caracas", "La Paz, Puerto Rico", -240, None),
    z("Halifax", "Atlantic Canada", -240, Some(&US)),
    z("Santiago", "Chile", -240, Some(&CHILE)),
    z("St. John's", "Newfoundland", -210, Some(&US)),
    z("Buenos Aires", "Rio de Janeiro, Brasilia", -180, None),
    z("Azores", "Ponta Delgada", -60, Some(&EU)),
    z("Reykjavik", "Accra, Dakar", 0, None),
    z("London", "Dublin, Lisbon", 0, Some(&EU)),
    z("Lagos", "Algiers, Kinshasa", 60, None),
    z("Paris", "Berlin, Madrid, Rome", 60, Some(&EU)),
    z("Cairo", "Alexandria", 120, Some(&EGYPT)),
    z("Johannesburg", "Harare, Maputo", 120, None),
    z("Athens", "Helsinki, Kyiv", 120, Some(&EU)),
    z("Jerusalem", "Tel Aviv", 120, Some(&ISRAEL)),
    z("Istanbul", "Ankara", 180, None),
    z("Moscow", "St. Petersburg", 180, None),
    z("Nairobi", "Addis Ababa", 180, None),
    z("Riyadh", "Kuwait, Doha, Baghdad", 180, None),
    z("Tehran", "Iran", 210, None),
    z("Dubai", "Abu Dhabi, Muscat", 240, None),
    z("Kabul", "Afghanistan", 270, None),
    z("Karachi", "Tashkent, Maldives", 300, None),
    z("India", "New Delhi, Mumbai, Bengaluru", 330, None),
    z("Colombo", "Sri Lanka", 330, None),
    z("Kathmandu", "Nepal", 345, None),
    z("Dhaka", "Bangladesh, Bhutan", 360, None),
    z("Yangon", "Myanmar", 390, None),
    z("Bangkok", "Jakarta, Hanoi", 420, None),
    z("Beijing", "Shanghai, Hong Kong", 480, None),
    z("Singapore", "Kuala Lumpur", 480, None),
    z("Manila", "Philippines", 480, None),
    z("Perth", "Western Australia", 480, None),
    z("Tokyo", "Osaka", 540, None),
    z("Seoul", "South Korea", 540, None),
    z("Darwin", "Northern Territory", 570, None),
    z("Adelaide", "South Australia", 570, Some(&AUSTRALIA)),
    z("Brisbane", "Queensland", 600, None),
    z("Sydney", "Melbourne, Canberra", 600, Some(&AUSTRALIA)),
    z("Noumea", "Solomon Islands", 660, None),
    z("Auckland", "Wellington", 720, Some(&ZEALAND)),
    z("Nuku'alofa", "Tonga, Samoa", 780, None),
];

/// What Windows calls the zones of ZONES (its keys, by which programs find the place).
static WINDOWS: [&str; ZONES.len()] = [
    "Hawaiian Standard Time",
    "Alaskan Standard Time",
    "Pacific Standard Time",
    "US Mountain Standard Time",
    "Mountain Standard Time",
    "Central Standard Time (Mexico)",
    "Central Standard Time",
    "SA Pacific Standard Time",
    "Eastern Standard Time",
    "Venezuela Standard Time",
    "Atlantic Standard Time",
    "Pacific SA Standard Time",
    "Newfoundland Standard Time",
    "Argentina Standard Time",
    "Azores Standard Time",
    "Greenwich Standard Time",
    "GMT Standard Time",
    "W. Central Africa Standard Time",
    "Romance Standard Time",
    "Egypt Standard Time",
    "South Africa Standard Time",
    "GTB Standard Time",
    "Israel Standard Time",
    "Turkey Standard Time",
    "Russian Standard Time",
    "E. Africa Standard Time",
    "Arab Standard Time",
    "Iran Standard Time",
    "Arabian Standard Time",
    "Afghanistan Standard Time",
    "Pakistan Standard Time",
    "India Standard Time",
    "Sri Lanka Standard Time",
    "Nepal Standard Time",
    "Bangladesh Standard Time",
    "Myanmar Standard Time",
    "SE Asia Standard Time",
    "China Standard Time",
    "Singapore Standard Time",
    "Singapore Standard Time",
    "W. Australia Standard Time",
    "Tokyo Standard Time",
    "Korea Standard Time",
    "AUS Central Standard Time",
    "Cen. Australia Standard Time",
    "E. Australia Standard Time",
    "AUS Eastern Standard Time",
    "Central Pacific Standard Time",
    "New Zealand Standard Time",
    "Tonga Standard Time",
];

/// Every offset in use somewhere in winter or summer, in minutes.
pub const OFFSETS: [i16; 38] = [
    -720, -660, -600, -570, -540, -480, -420, -360, -300, -240, -210, -180, -150, -120, -60, 0, 60, 120, 180, 210, 240, 270, 300, 330, 345, 360, 390, 420, 480, 525, 540, 570, 600, 630, 660, 720, 765, 780,
];

/// A chosen zone: 0 none yet, 1.. a place (ZONES index + 1), OFFSET.. a plain offset.
pub type Id = u16;
const OFFSET: u16 = 1000;
/// The zone shown.
static SHOWN: AtomicU16 = AtomicU16::new(0);
/// Seconds to add to the clock chip's time for GMT.
static TO_GMT: AtomicI64 = AtomicI64::new(UNKNOWN);
const UNKNOWN: i64 = i64::MIN;

pub fn place(k: usize) -> Id {
    k as u16 + 1
}

pub fn offset(minutes: i16) -> Id {
    (OFFSET as i16 + 900 + minutes) as u16
}

/// Days since 1970-01-01 of the first `weekday` on or after a date.
fn weekday_from(y: i64, m: u8, weekday: u8, day: u8) -> i64 {
    let d = crate::time::days_from_civil(y, m as i64, day as i64);
    // 1970-01-01 was a Thursday.
    d + (weekday as i64 - (d + 4)).rem_euclid(7)
}

/// Minutes zone `id` is ahead of GMT at `gmt` (seconds since 1970).
pub fn ahead(id: Id, gmt: i64) -> i32 {
    if id >= OFFSET {
        return id as i32 - OFFSET as i32 - 900;
    }
    let Some(z) = (id as usize).checked_sub(1).and_then(|k| ZONES.get(k)) else { return 0 };
    let Some(s) = z.summer else { return z.base };
    let base = z.base as i64 * 60;
    let y = crate::time::civil_from_days((gmt + base).div_euclid(86_400)).0;
    let at = |(m, wd, day, minute): (u8, u8, u8, i64)| weekday_from(y, m, wd, day) * 86_400 + minute * 60 - if s.gmt { 0 } else { base };
    let (a, b) = (at(s.start), at(s.end));
    // South of the equator summer goes over New Year.
    let summer = if a < b { gmt >= a && gmt < b } else { gmt >= a || gmt < b };
    z.base + if summer { 60 } else { 0 }
}

/// Seconds to add to the clock chip's time (seconds since 1970, as if it were GMT) for
/// the time to show.
pub fn shift(chip: i64) -> i64 {
    match (SHOWN.load(Relaxed), TO_GMT.load(Relaxed)) {
        (0, _) | (_, UNKNOWN) => 0,
        (to, fix) => fix + ahead(to, chip + fix) as i64 * 60,
    }
}

/// GMT of a local time in zone `id`.
fn to_gmt(id: Id, local: i64) -> i64 {
    let first = local - ahead(id, local) as i64 * 60;
    local - ahead(id, first) as i64 * 60
}

/// The time is `gmt` (seconds since 1970). Some(seconds) when the clock was off by more
/// than a second.
pub fn set_gmt(gmt: i64) -> Option<i64> {
    let chip = crate::time::chip_seconds()?;
    let old = TO_GMT.load(Relaxed);
    let moved = gmt - chip - if old == UNKNOWN { 0 } else { old };
    if old != UNKNOWN && moved.abs() < 2 {
        return None;
    }
    TO_GMT.store(gmt - chip, Relaxed);
    crate::time::changed();
    Some(moved)
}

/// The time in the zone shown is `local`. Nothing happens before a zone is picked.
pub fn set_local(local: i64) {
    let to = SHOWN.load(Relaxed);
    if to != 0 {
        set_gmt(to_gmt(to, local));
    }
}

pub fn chosen() -> Id {
    SHOWN.load(Relaxed)
}

/// Show the time of zone `id` from now on.
pub fn choose(id: Id) {
    // Without a better source the chip is taken to be in the first zone picked, or in
    // the one shown so far.
    if TO_GMT.load(Relaxed) == UNKNOWN
        && let Some(chip) = crate::time::chip_seconds()
    {
        let from = match SHOWN.load(Relaxed) {
            0 => id,
            z => z,
        };
        TO_GMT.store(to_gmt(from, chip) - chip, Relaxed);
    }
    SHOWN.store(id, Relaxed);
    crate::time::changed();
}

/// As before the first zone was picked.
pub fn forget() {
    SHOWN.store(0, Relaxed);
    TO_GMT.store(UNKNOWN, Relaxed);
    crate::time::changed();
}

/// GMT now, in seconds since 1970, as well as it is known.
pub fn gmt_now() -> Option<i64> {
    let chip = crate::time::chip_seconds()?;
    Some(match TO_GMT.load(Relaxed) {
        UNKNOWN => chip,
        fix => chip + fix,
    })
}

/// Minutes ahead of GMT now, for the lists.
pub fn ahead_now(id: Id) -> i32 {
    ahead(id, gmt_now().unwrap_or(0))
}

/// "GMT", "GMT+5:30", "GMT-3".
pub fn gmt_text(minutes: i32) -> String {
    let (h, m) = (minutes.abs() / 60, minutes.abs() % 60);
    match (minutes, m) {
        (0, _) => String::from("GMT"),
        (_, 0) => format!("GMT{}{h}", if minutes < 0 { '-' } else { '+' }),
        _ => format!("GMT{}{h}:{m:02}", if minutes < 0 { '-' } else { '+' }),
    }
}

/// The place's name, or the offset.
pub fn name(id: Id) -> String {
    match (id as usize).checked_sub(1).and_then(|k| ZONES.get(k)) {
        Some(z) => String::from(z.name),
        None if id >= OFFSET => gmt_text(ahead(id, 0)),
        None => String::from("Not chosen"),
    }
}

/// Windows' DYNAMIC_TIME_ZONE_INFORMATION for the zone shown: minutes to add to local time
/// for GMT, when summer time starts and ends, and Windows' name of the zone. (Its first
/// 172 bytes are a TIME_ZONE_INFORMATION.)
pub fn windows() -> [u8; 432] {
    let id = SHOWN.load(Relaxed);
    let minutes = ahead(id, 0);
    // A plain offset has the name of a place without summer time there, if there is one.
    let place = match (id as usize).checked_sub(1).filter(|&k| k < ZONES.len()) {
        None if minutes != 0 => ZONES.iter().position(|z| z.base == minutes && z.summer.is_none()),
        k => k,
    };
    let (key, base, summer) = match place {
        Some(k) => (WINDOWS[k], ZONES[k].base, ZONES[k].summer),
        None => ("UTC", minutes, None),
    };
    information(key, base, summer)
}

/// Every zone as Windows' registry lists it (programs look the one from `windows` up
/// there): its key, its name in Settings, and its TZI value.
pub fn windows_list() -> impl Iterator<Item = (&'static str, String, [u8; 44])> {
    let utc = ("UTC", String::from("GMT"), [0u8; 44]);
    let all = ZONES.iter().zip(WINDOWS).map(|(z, key)| {
        let i = information(key, z.base, z.summer);
        let mut tzi = [0u8; 44];
        // Bias, StandardBias, DaylightBias, StandardDate, DaylightDate
        for (to, from, n) in [(0, 0, 4), (4, 0x54, 4), (8, 0xA8, 4), (12, 0x44, 16), (28, 0x98, 16)] {
            tzi[to..to + n].copy_from_slice(&i[from..from + n]);
        }
        (key, format!("({}) {}", gmt_text(z.base), z.name), tzi)
    });
    core::iter::once(utc).chain(all)
}

fn information(key: &str, base: i32, summer: Option<&Summer>) -> [u8; 432] {
    let mut b = [0u8; 432];
    let mut text = |at: usize, s: &str| {
        for (i, c) in s.encode_utf16().enumerate() {
            b[at + 2 * i..at + 2 * i + 2].copy_from_slice(&c.to_le_bytes());
        }
    };
    text(0x04, key);
    text(0x58, &key.replace("Standard", "Daylight"));
    text(0xAC, key);
    b[0..4].copy_from_slice(&(-base).to_le_bytes());
    let Some(s) = summer else { return b };
    // SYSTEMTIMEs without a year: month, weekday, which one of the month (5: the last), hour,
    // minute, in the local time that ends there.
    let mut change = |at: usize, (month, weekday, day, minute): (u8, u8, u8, i64), summer: i64| {
        let minute = minute + summer + if s.gmt { base as i64 } else { 0 };
        let last = if matches!(month, 4 | 6 | 9 | 11) { 30 } else { 31 };
        let nth = if day > last - 7 { 5 } else { (day - 1) / 7 + 1 };
        // (Midnight at the end of a day is its last moment.)
        let (minute, second, ms) = if minute >= 1440 { (1439, 59, 999) } else { (minute, 0, 0) };
        for (i, v) in [0, month as i64, weekday as i64, nth as i64, minute / 60, minute % 60, second, ms].into_iter().enumerate() {
            b[at + 2 * i..at + 2 * i + 2].copy_from_slice(&(v as u16).to_le_bytes());
        }
    };
    change(0x44, s.end, 60);
    change(0x98, s.start, 0);
    b[0xA8..0xAC].copy_from_slice(&(-60i32).to_le_bytes());
    b
}

// ---- PREFS.TXT ----

/// The lines to keep: `zone=India` (or a plain offset in minutes), `clock-to-gmt=-19800`
/// (seconds). Older files have a `clock-zone`, which could be a mistaken first pick.
pub fn save_text() -> String {
    let mut t = String::new();
    let id = SHOWN.load(Relaxed);
    if id != 0 {
        t += &if id >= OFFSET { format!("zone={}\n", ahead(id, 0)) } else { format!("zone={}\n", name(id)) };
    }
    let fix = TO_GMT.load(Relaxed);
    if fix != UNKNOWN {
        t += &format!("clock-to-gmt={fix}\n");
    }
    t
}

/// A line of PREFS.TXT. False when it isn't one of these.
pub fn load_line(key: &str, value: &str) -> bool {
    let value = value.trim();
    match key {
        "zone" => {
            let id = match value.parse::<i16>() {
                Ok(m) if OFFSETS.contains(&m) => offset(m),
                _ => ZONES.iter().position(|z| z.name == value).map_or(0, place),
            };
            SHOWN.store(id, Relaxed);
        }
        "clock-to-gmt" => TO_GMT.store(value.parse().unwrap_or(UNKNOWN), Relaxed),
        "clock-zone" => {}
        _ => return false,
    }
    true
}
