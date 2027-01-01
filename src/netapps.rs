//! Wi-Fi and Bluetooth in Settings (approved mockups, 2026-12-21): what is picked there and
//! what a tap does. The window itself is drawn by SETTINGS.EXE (apps/settings).
//!
//! Every tap is one of the codes below. Changes to the drivers go through shell commands
//! (`wifi ...`, `bt ...`), like the rest of the apps; looks (tab, filter, selection) stay here.

use super::*;
use super::settings::TextPurpose;
use crate::user::settingscalls::wire::Take;
use super::settings::codes::netapps::{HDR_TOGGLE, HDR_A, HDR_B, TAB, FILTER, SORT, SEARCH, ROW, SAVED_AUTO, SAVED_FORGET, ACT_AUTO, ACT_IP, ACT_DNS, ACT_COPY, ACT_FORGET, ACT_CONNECT, ACT_HIDDEN, ACT_TEST, ACT_RENAME, ACT_PAIR, ACT_BACK, OPT};

/// Per app (0 Wi-Fi, 1 Bluetooth): tab and list filter.
pub(crate) static TABS: [AtomicU8; 2] = [AtomicU8::new(0), AtomicU8::new(0)];
pub(crate) static FILTERS: [AtomicU8; 2] = [AtomicU8::new(0), AtomicU8::new(0)];
pub(crate) static SORT_BY_NAME: AtomicBool = AtomicBool::new(false);
pub(crate) static QUERY: Mutex<String> = Mutex::new(String::new());
/// Wi-Fi: the network picked in the list (None: the joined one). Bluetooth: None is
/// the paired keyboard, Some(address) a nearby device.
pub(crate) static WIFI_PICK: Mutex<Option<String>> = Mutex::new(None);
pub(crate) static BT_PICK: Mutex<Option<[u8; 6]>> = Mutex::new(None);
/// What the rows of the drawn list are (for taps): network names / device addresses.
static WIFI_ROWS: Mutex<Vec<String>> = Mutex::new(Vec::new());
static SAVED_ROWS: Mutex<Vec<(String, bool)>> = Mutex::new(Vec::new());
static BT_ROWS: Mutex<Vec<Option<[u8; 6]>>> = Mutex::new(Vec::new());

/// What the rows of a list in the window are (settings.rs `rows`).
pub(super) fn rows(which: u8, from: &mut &[u8]) -> Option<()> {
    match which {
        0 => *WIFI_ROWS.lock() = Take::take(from)?,
        1 => *SAVED_ROWS.lock() = Take::take(from)?,
        _ => *BT_ROWS.lock() = Take::take(from)?,
    }
    Some(())
}

fn run(cmd: &str) {
    ui::type_line(cmd);
}

fn ip(a: &[u8; 4]) -> String {
    if *a == [0; 4] { String::from("-") } else { format!("{}.{}.{}.{}", a[0], a[1], a[2], a[3]) }
}

fn mac(m: &[u8; 6]) -> String {
    format!("{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}", m[0], m[1], m[2], m[3], m[4], m[5])
}

fn band(mhz: u32) -> &'static str {
    if mhz >= 5000 { "5 GHz" } else { "2.4 GHz" }
}

fn security_name(s: &str) -> &'static str {
    match s {
        "WPA2" => "WPA2-Personal",
        "WPA" => "WPA (old, not supported)",
        "WEP" => "WEP (old, not supported)",
        _ => "Open (not secured)",
    }
}

fn addr_text(a: &[u8; 6]) -> String {
    format!("{:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X}", a[5], a[4], a[3], a[2], a[1], a[0])
}

/// Sound over classic Bluetooth, which speakers and headphones use.
fn is_speaker(n: &crate::bluetooth::Nearby) -> bool {
    n.kind == "Audio" && !n.le
}

/// The paired speaker shown on the right, if that is what is picked.
fn picked_speaker() -> Option<crate::bluetooth::speaker::Speaker> {
    let pick = *BT_PICK.lock();
    pick.and_then(|p| crate::bluetooth::speaker::speakers().into_iter().find(|s| s.addr == p))
}

// ---- taps ----

/// `wifi`: on the Wi-Fi page, else on one of Bluetooth's.
pub(super) fn tap(d: &mut Desk, wifi: bool, code: u16) {
    let app = if wifi { 0 } else { 1 };
    match code {
        HDR_TOGGLE if wifi => {
            let on = crate::wifi::started() && !crate::wifi::is_off();
            run(if on { "wifi off" } else { "wifi on" });
        }
        HDR_A if wifi => {
            if crate::wifi::link_info().is_some() {
                run("wifi disconnect");
            } else {
                run("wifi scan");
            }
        }
        HDR_B if wifi => {
            TABS[0].store(3, Ordering::Relaxed);
            *WIFI_PICK.lock() = None;
            run("wifi test");
        }
        // With a keyboard paired, look around and let the person pick: pairing at once
        // would replace that keyboard.
        HDR_A => run(if crate::bluetooth::device().is_some() { "bt scan" } else { "bt pair" }),
        HDR_B => run("bt scan"),
        c if (TAB..TAB + 4).contains(&c) => {
            TABS[app].store((c - TAB) as u8, Ordering::Relaxed);
            if wifi {
                *WIFI_PICK.lock() = None;
            } else {
                *BT_PICK.lock() = None;
            }
        }
        c if (FILTER..FILTER + 4).contains(&c) => FILTERS[app].store((c - FILTER) as u8, Ordering::Relaxed),
        SORT => {
            SORT_BY_NAME.fetch_xor(true, Ordering::Relaxed);
        }
        SEARCH => settings::text_sheet(TextPurpose::Search, "", &QUERY.lock()),
        c if (ROW..ROW + 100).contains(&c) => {
            let k = (c - ROW) as usize;
            if wifi {
                let name = WIFI_ROWS.lock().get(k).cloned();
                let joined = crate::wifi::link_info().map(|l| l.ssid);
                *WIFI_PICK.lock() = name.filter(|n| Some(n) != joined.as_ref());
            } else {
                *BT_PICK.lock() = BT_ROWS.lock().get(k).copied().flatten();
            }
        }
        c if (SAVED_AUTO..SAVED_AUTO + 10).contains(&c) => {
            if let Some((name, on)) = SAVED_ROWS.lock().get((c - SAVED_AUTO) as usize).cloned() {
                run(&format!("wifi auto {name} {}", if on { "off" } else { "on" }));
            }
        }
        c if (SAVED_FORGET..SAVED_FORGET + 10).contains(&c) => {
            if let Some((name, _)) = SAVED_ROWS.lock().get((c - SAVED_FORGET) as usize).cloned() {
                run(&format!("wifi forget {name}"));
            }
        }
        ACT_AUTO if wifi => {
            if let Some(n) = picked_network() {
                let on = crate::wifi::options(&n).auto;
                run(&format!("wifi auto {n} {}", if on { "off" } else { "on" }));
            }
        }
        ACT_AUTO => run(&format!("bt auto {}", if crate::bluetooth::bt_options().auto { "off" } else { "on" })),
        ACT_IP => {
            if let Some(n) = picked_network() {
                let cur = crate::wifi::options(&n).static_ip.map(|a| a.iter().map(ip).collect::<Vec<_>>().join(" ")).unwrap_or_else(|| String::from("auto"));
                settings::text_sheet(TextPurpose::Address, &n, &cur);
            }
        }
        ACT_DNS => {
            if let Some(n) = picked_network() {
                let cur = crate::wifi::options(&n).dns.map(|d| ip(&d)).unwrap_or_else(|| String::from("auto"));
                settings::text_sheet(TextPurpose::Dns, &n, &cur);
            }
        }
        ACT_COPY => {
            let text = if wifi { wifi_details_text() } else { bt_details_text() };
            crate::clipboard::set_text(&text);
            crate::desktop::notify(None, if wifi { "Wi-Fi" } else { "Bluetooth" }, "Details copied");
        }
        ACT_FORGET if wifi => {
            if let Some(n) = picked_network() {
                run(&format!("wifi forget {n}"));
                *WIFI_PICK.lock() = None;
            }
        }
        ACT_FORGET => match picked_speaker() {
            Some(s) => {
                *BT_PICK.lock() = None;
                run(&format!("bt speaker forget {}", addr_text(&s.addr)));
            }
            None => run("bt forget"),
        },
        ACT_CONNECT if wifi => {
            // take(): the lock must be let go before the body (if-let keeps it held there).
            let picked = WIFI_PICK.lock().take();
            if let Some(n) = picked {
                run(&format!("wifi connect {n}"));
            }
        }
        ACT_CONNECT if picked_speaker().is_some() => {
            if let Some(s) = picked_speaker() {
                let to = if s.connected || s.connecting { String::from("disconnect") } else { format!("connect {}", addr_text(&s.addr)) };
                run(&format!("bt speaker {to}"));
            }
        }
        ACT_CONNECT => {
            let connected = crate::bluetooth::device().is_some_and(|d| d.connected);
            run(if connected { "bt disconnect" } else { "bt connect" });
        }
        ACT_HIDDEN => settings::text_sheet(TextPurpose::Hidden, "", ""),
        ACT_TEST => run("wifi test"),
        ACT_RENAME => {
            if let Some(dv) = crate::bluetooth::device() {
                settings::text_sheet(TextPurpose::Rename, &dv.own_name, &crate::bluetooth::bt_options().alias);
            }
        }
        ACT_BACK => *WIFI_PICK.lock() = None,
        ACT_PAIR => {
            let pick = *BT_PICK.lock();
            let near = pick.and_then(|p| crate::bluetooth::nearby().0.into_iter().find(|n| n.addr == p));
            match near.filter(is_speaker) {
                // (It stays picked: its own card shows once it is paired.)
                Some(n) => run(&format!("bt speaker pair {}", addr_text(&n.addr))),
                None => {
                    *BT_PICK.lock() = None;
                    run("bt pair");
                }
            }
        }
        c if (OPT..OPT + 50).contains(&c) => {
            let k = (c - OPT) as usize;
            let cmd = match k / 10 {
                0 => format!("bt set delay {}", DELAYS[(k % 10).min(2)]),
                1 => format!("bt set every {}", RATES_MS[(k % 10).min(2)]),
                2 => format!("bt set speed {}", SPEEDS[(k % 10).min(3)]),
                3 => format!("bt set tap {}", if k % 10 == 0 { "on" } else { "off" }),
                _ => format!("bt set natural {}", if k % 10 == 1 { "on" } else { "off" }),
            };
            run(&cmd);
        }
        _ => return,
    }
    // Commands run in the shell thread: draw now, and again once they have acted.
    settings::draw(d);
    settings::changed_soon();
}

/// The network the right side is about: the picked one, else the joined one.
fn picked_network() -> Option<String> {
    WIFI_PICK.lock().clone().or_else(|| crate::wifi::link_info().map(|l| l.ssid))
}

/// A typed text from the sheet (wifipw.rs).
pub(super) fn text_entered(p: TextPurpose, ctx: String, text: String) {
    match p {
        TextPurpose::Search => *QUERY.lock() = text,
        TextPurpose::Hidden => run(&format!("wifi hidden {text}")),
        TextPurpose::Address => run(&format!("wifi ip {ctx} | {text}")),
        TextPurpose::Dns => run(&format!("wifi dns {ctx} | {text}")),
        TextPurpose::Rename => run(&format!("bt rename {text}")),
        TextPurpose::LockMessage => crate::prefs::set_message(&text),
        TextPurpose::Album | TextPurpose::Photos | TextPurpose::PrivateOpen | TextPurpose::PrivateNew | TextPurpose::PrivateAgain => return galleryapp::typed(p, text),
        TextPurpose::Password => {}
    }
    settings::changed_soon();
}

fn wifi_details_text() -> String {
    match crate::wifi::link_info() {
        Some(l) => format!(
            "Network: {}\nAccess point: {}\nBand: {} channel {} ({} MHz)\nSecurity: {}\nIP address: {}\nSubnet mask: {}\nRouter: {}\nDNS: {}\nMAC: {}\n",
            l.ssid,
            mac(&l.bssid),
            band(l.mhz),
            l.channel,
            l.mhz,
            security_name(l.security),
            ip(&l.ip),
            ip(&l.mask),
            ip(&l.router),
            ip(&l.dns),
            crate::wifi::mac().map(|m| mac(&m)).unwrap_or_default()
        ),
        None => String::from("Wi-Fi: not connected\n"),
    }
}

fn bt_details_text() -> String {
    match crate::bluetooth::device() {
        Some(d) => format!(
            "Device: {}\nType: {}\nAddress: {} ({})\nConnected: {}\nBattery: {}\nMaker/model: {} {}\nFirmware: {}\n",
            d.name,
            if d.touchpad { "Keyboard + touchpad" } else { "Keyboard" },
            d.addr,
            d.addr_kind,
            if d.connected { "yes" } else { "no" },
            d.battery.map(|b| format!("{b}%")).unwrap_or_else(|| String::from("-")),
            d.maker,
            d.model,
            d.firmware
        ),
        None => String::from("Bluetooth: nothing paired\n"),
    }
}

/// What the choices on the keyboard's page stand for: ms until a held key repeats, ms between
/// its repeats, the pointer's speed in percent.
const DELAYS: [u64; 3] = [250, 500, 900];
const RATES_MS: [u64; 3] = [80, 40, 20];
const SPEEDS: [i32; 4] = [60, 100, 150, 220];
