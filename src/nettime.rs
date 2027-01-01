//! The time from the internet (SNTP, RFC 4330), so that the clock is right whatever
//! zone Windows keeps the clock chip in. Asked soon after the network comes up, then
//! every six hours. The chip isn't written: `zones` keeps how far it is from GMT.

use alloc::format;
use alloc::string::String;
use core::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering::Relaxed};

use crate::inet::{self, Iface};
use crate::sched;
use crate::time::uptime_ms;

const SERVER: &str = "time.cloudflare.com";
const AGAIN_MS: u64 = 6 * 3_600_000;
/// Seconds from 1900 (NTP) to 1970.
const NTP_1970: u64 = 2_208_988_800;

/// Settings: set the time automatically.
pub static AUTO: AtomicU8 = AtomicU8::new(1);
/// Uptime of the last answer, 0 = none since the start.
static LAST: AtomicU64 = AtomicU64::new(0);
static NOW: AtomicBool = AtomicBool::new(false);

pub fn start() {
    sched::spawn_named("Internet time", || {
        let mut next = 0;
        let mut pause = 15_000;
        loop {
            sched::sleep_ms(2_000);
            if NOW.swap(false, Relaxed) {
                (next, pause) = (0, 15_000);
            }
            let online = [Iface::Wifi, Iface::Usb].into_iter().any(|i| inet::address(i).is_some());
            if AUTO.load(Relaxed) == 0 || !online || crate::power::asleep() || uptime_ms() < next {
                continue;
            }
            match ask() {
                // Switched off while waiting for the answer: the hand-set time stays.
                Ok(_) if AUTO.load(Relaxed) == 0 => {}
                Ok(gmt) => {
                    LAST.store(uptime_ms().max(1), Relaxed);
                    if let Some(moved) = crate::zones::set_gmt(gmt) {
                        crate::println!("clock: moved {moved} s to the time of {SERVER}");
                        crate::prefs::save();
                    }
                    (next, pause) = (uptime_ms() + AGAIN_MS, 15_000);
                }
                Err(_) => {
                    next = uptime_ms() + pause;
                    pause = (pause * 2).min(600_000);
                }
            }
        }
    });
}

/// Ask again now (switched on, or the Surface woke up).
pub fn check_now() {
    NOW.store(true, Relaxed);
}

/// For Settings: how fresh the time is.
pub fn status() -> String {
    match LAST.load(Relaxed) {
        0 => String::from("Not yet since the start"),
        t => match (uptime_ms() - t) / 60_000 {
            0 => String::from("Just now"),
            m if m < 60 => format!("{m} min ago"),
            m => format!("{} h ago", m / 60),
        },
    }
}

/// Shell: clock [forget | zone NAME]. What the time shown is made of; `zone` picks a time
/// zone by its name in Settings (until the next start); `forget` goes back to no time
/// zone and the clock chip's own time (the UI tests, which must not leave the time moved).
pub fn command(line: &str) {
    if line.split_whitespace().nth(1) == Some("forget") {
        crate::zones::forget();
        AUTO.store(1, Relaxed);
        crate::prefs::save();
    }
    if let Some(name) = line.trim().strip_prefix("clock zone ") {
        match crate::zones::ZONES.iter().position(|z| z.name == name.trim()) {
            Some(k) => crate::zones::choose(crate::zones::place(k)),
            None => crate::println!("no such place"),
        }
    }
    let text = |t: Option<i64>| {
        t.map_or(String::from("not set"), |t| {
            let (y, m, d) = crate::time::civil_from_days(t.div_euclid(86_400));
            let s = t.rem_euclid(86_400);
            format!("{y}-{m:02}-{d:02} {:02}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
        })
    };
    crate::println!("shown {}, clock chip {}", text(crate::time::local_seconds()), text(crate::time::chip_seconds()));
    crate::println!("zone {}, internet time {}, checked: {}", crate::zones::name(crate::zones::chosen()), if AUTO.load(Relaxed) != 0 { "on" } else { "off" }, status());
    for l in crate::zones::save_text().lines() {
        crate::println!("  {l}");
    }
}

/// GMT now, in seconds since 1970.
fn ask() -> Result<i64, &'static str> {
    let ip = *inet::resolve(SERVER, &|| {}).map_err(|_| "no address")?.first().ok_or("no address")?;
    let sock = inet::udp_open(0).map_err(|_| "no socket")?;
    let answer = exchange(sock, ip);
    inet::udp_close(sock);
    answer
}

fn exchange(sock: u64, ip: [u8; 4]) -> Result<i64, &'static str> {
    let mut q = [0u8; 48];
    q[0] = 4 << 3 | 3; // version 4, client
    // Our time stamp comes back in the answer; a random one only proves it is ours.
    let mark = crate::time::rdtsc().wrapping_mul(0x9E37_79B9_7F4A_7C15).to_be_bytes();
    q[40..48].copy_from_slice(&mark);
    let sent = uptime_ms();
    inet::udp_send(sock, ip, 123, &q).map_err(|_| "not sent")?;
    while uptime_ms() < sent + 3_000 {
        while let Some((from, port, a)) = inet::udp_recv(sock, false) {
            if from == ip && port == 123 {
                if let Some(t) = read(&a, &mark) {
                    return Ok(t + ((uptime_ms() - sent) / 2 + 500) as i64 / 1000);
                }
            }
        }
        sched::sleep_ms(10);
    }
    Err("no answer")
}

/// The seconds since 1970 in a server's answer, if it is one to `mark` and usable.
fn read(a: &[u8], mark: &[u8; 8]) -> Option<i64> {
    // Leap 3 = the server's clock isn't set; stratum 0 = "go away".
    if a.len() < 48 || a[0] & 7 != 4 || a[0] >> 6 == 3 || !(1..=15).contains(&a[1]) || a[24..32] != *mark {
        return None;
    }
    let s = u32::from_be_bytes([a[40], a[41], a[42], a[43]]) as u64;
    // The count starts again in 2036.
    let s = if s < NTP_1970 { s + (1 << 32) } else { s };
    let t = (s - NTP_1970) as i64;
    (2024..2100).contains(&crate::time::civil_from_days(t.div_euclid(86_400)).0).then_some(t)
}
