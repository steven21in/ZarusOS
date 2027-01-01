//! The System app: a header (Zarus OS, version, the device, start-up), cards for the
//! processor, memory, storage, display, battery, power, network, protection and
//! graphics, and a hardware list with each part's status. Redrawn every 2 s.

use super::*;
use alloc::collections::VecDeque;

/// Busy share of all processors (percent), one per redraw, for the processor card.
static CPU_HIST: Mutex<VecDeque<u8>> = Mutex::new(VecDeque::new());

/// The SSD's partitions as (size in blocks, ours?), read once.
static PARTS: Mutex<Option<Vec<(u64, bool, String)>>> = Mutex::new(None);

fn cpu_now() -> u8 {
    static PREV: Mutex<(u64, u64)> = Mutex::new((0, 0));
    let (_, t, i) = crate::more::processors();
    let mut p = PREV.lock();
    let (dt, di) = (t.saturating_sub(p.0), i.saturating_sub(p.1));
    *p = (t, i);
    if dt == 0 { 0 } else { (100 - di.min(dt) * 100 / dt) as u8 }
}

fn cpu_detail() -> String {
    use core::arch::x86_64::__cpuid;
    let threads = crate::more::processors().0;
    let max = __cpuid(0).eax;
    let cores = if max >= 4 { ((__cpuid(4).eax >> 26) + 1) as usize } else { threads };
    let mhz = if max >= 0x16 { __cpuid(0x16).eax } else { 0 };
    let cores = cores.min(threads);
    let mut s = format!("{} core{}, {} threads", cores, if cores == 1 { "" } else { "s" }, threads);
    if mhz > 0 {
        s += &format!("    {}.{} GHz", mhz / 1000, mhz % 1000 / 100);
    }
    s
}

fn gb(bytes: u64) -> String {
    let t = bytes * 10 / 1_000_000_000;
    if t >= 100 { format!("{} GB", t / 10) } else { format!("{}.{} GB", t / 10, t % 10) }
}

fn ip_text(ip: [u8; 4]) -> String {
    format!("{}.{}.{}.{}", ip[0], ip[1], ip[2], ip[3])
}

/// The partitions changed: read them again when next shown.
pub(super) fn forget_parts() {
    *PARTS.lock() = None;
}

pub(super) fn parts() -> Option<Vec<(u64, bool, String)>> {
    let mut g = PARTS.lock();
    if g.is_none() {
        let ours = crate::nvme::our_partition().map(|f| f.first);
        let list = crate::nvme::partitions().ok()?;
        *g = Some(
            list.iter()
                .map(|p| {
                    let name = if Some(p.first) == ours {
                        String::from("Zarus OS")
                    } else if p.kind.contains("Windows") || p.kind.contains("Microsoft") || p.format.contains("NTFS") || p.format.contains("BitLocker") {
                        String::from("Windows")
                    } else {
                        String::from(p.kind)
                    };
                    (p.last + 1 - p.first, Some(p.first) == ours, name)
                })
                .collect(),
        );
    }
    g.clone()
}

/// What a card shows.
pub(super) struct Card {
    pub(super) title: &'static str,
    pub(super) color: Color,
    pub(super) big: String,
    pub(super) after: String,
    /// Coloured parts of a bar, in tenths of a percent.
    pub(super) bar: Vec<(u32, Color)>,
    pub(super) spark: Option<(Vec<u32>, u32, Color)>,
    pub(super) lines: Vec<String>,
    pub(super) cmd: Option<&'static str>,
}

fn card(title: &'static str, color: Color, big: String) -> Card {
    Card { title, color, big, after: String::new(), bar: Vec::new(), spark: None, lines: Vec::new(), cmd: None }
}

pub(super) fn cards() -> Vec<Card> {
    let mut v = Vec::new();

    // Processor.
    let pct = cpu_now();
    let hist: Vec<u32> = {
        let mut h = CPU_HIST.lock();
        if h.len() >= 60 {
            h.pop_front();
        }
        h.push_back(pct);
        h.iter().map(|&x| x as u32).collect()
    };
    let mut c = card("PROCESSOR", IOS_BLUE, crate::more::system().cpu);
    c.lines.push(format!("{}    busy {}%", cpu_detail(), pct));
    c.spark = Some((hist, 100, IOS_BLUE));
    v.push(c);

    // Memory.
    let (total, managed, used) = crate::more::memory();
    let progs = crate::more::programs_memory().min(used);
    let mut c = card("MEMORY", IOS_GREEN, format!("{} GB", (total + (1 << 29)) >> 30));
    let m = managed.max(1);
    c.bar = alloc::vec![(((used - progs) * 1000 / m) as u32, IOS_GREEN), ((progs * 1000 / m) as u32, Color(0x2A, 0x8A, 0x48))];
    let free = (managed - used) * 10 >> 30;
    c.lines.push(format!("Zarus OS {} MiB   programs {} MiB   free {}.{} GB", (used - progs) >> 20, progs >> 20, free / 10, free % 10));
    v.push(c);

    // Storage.
    let orange = Color(0xFF, 0x9F, 0x0A);
    match parts() {
        Some(p) if !p.is_empty() => {
            let bs = crate::nvme::block_size().max(512) as u64;
            let disk: u64 = p.iter().map(|x| x.0).sum::<u64>().max(1);
            let mut c = card("STORAGE", orange, format!("{} SSD", gb(disk * bs)));
            c.bar = p.iter().map(|(n, ours, _)| ((n * 1000 / disk) as u32, if *ours { orange } else { Color(0x5A, 0x60, 0x70) })).collect();
            let win: u64 = p.iter().filter(|x| x.2 == "Windows").map(|x| x.0).sum();
            let ours: u64 = p.iter().filter(|x| x.1).map(|x| x.0).sum();
            if win > 0 {
                c.lines.push(format!("Windows {} (left untouched)", gb(win * bs)));
            }
            if ours > 0 {
                c.lines.push(format!("Zarus OS {}", gb(ours * bs)));
            }
            v.push(c);
        }
        _ => {
            let mut c = card("STORAGE", orange, String::from("USB stick"));
            c.lines.push(String::from("No internal SSD found"));
            v.push(c);
        }
    }

    // Display.
    let (w, h) = framebuffer::with_console(|c| (c.width(), c.height())).unwrap_or((0, 0));
    let mut c = card("DISPLAY", Color(0x30, 0xB0, 0xC7), format!("{w} x {h}"));
    let mut l = format!("Windows programs at {}%", crate::at_settings::WINE_SCALE.load(Ordering::Relaxed));
    if let Some(b) = crate::power::brightness() {
        l += &format!("    brightness {b}%");
    }
    c.lines.push(l);
    v.push(c);

    // Battery.
    match crate::battery::state() {
        Some(b) => {
            let mut c = card("BATTERY", if b.percent <= 20 && !b.ac { IOS_RED } else { IOS_GREEN }, format!("{}%", b.percent));
            c.after = String::from(if b.ac && b.current > 0 { "charging" } else if b.ac { "on charger" } else { "on battery" });
            c.bar = alloc::vec![(b.percent as u32 * 10, if b.percent <= 20 { IOS_RED } else { IOS_GREEN })];
            c.lines.push(b.time_text().unwrap_or_else(|| String::from(if b.ac { "Plugged in" } else { "Working out the time left" })));
            v.push(c);
        }
        None => {
            let mut c = card("BATTERY", IOS_GREEN, String::from("Not found"));
            c.lines.push(String::from("The battery controller hasn't answered"));
            v.push(c);
        }
    }

    // Power.
    let yellow = Color(0xFF, 0xD6, 0x0A);
    if crate::power::meter_present() {
        let r: Vec<u32> = crate::more::power_history().0;
        let now = r.last().copied().unwrap_or(0);
        let top = r.iter().copied().max().unwrap_or(0).max(2000);
        let mut c = card("POWER", yellow, format!("{}.{} W", now / 1000, now % 1000 / 100));
        c.after = String::from("now");
        c.spark = Some((r, top, yellow));
        c.lines.push(String::from("Tap for the graph and what used it"));
        c.cmd = Some("acttab 3 open");
        v.push(c);
    } else {
        let mut c = card("POWER", yellow, String::from("No meter"));
        c.lines.push(String::from("This processor doesn't report its power"));
        v.push(c);
    }

    // Network.
    let wifi_ip = crate::inet::address(crate::inet::Iface::Wifi);
    let usb_ip = crate::inet::address(crate::inet::Iface::Usb);
    let ssid = crate::wifi::current_ssid();
    let big = match (&ssid, wifi_ip) {
        (Some(_), Some(_)) => String::from("Wi-Fi connected"),
        (Some(_), None) => String::from("Wi-Fi joining"),
        _ if usb_ip.is_some() => String::from("Ethernet"),
        _ => String::from("Not connected"),
    };
    let mut c = card("NETWORK", Color(0x5E, 0x5C, 0xE6), big);
    if let Some(s) = ssid {
        c.lines.push(match wifi_ip {
            Some(ip) => format!("{s}    {}", ip_text(ip)),
            None => s,
        });
    }
    if let Some(ip) = usb_ip {
        c.lines.push(format!("USB Ethernet    {}", ip_text(ip)));
    }
    v.push(c);

    // Protection.
    let mode = match crate::firewall::mode() {
        crate::firewall::Mode::Allow => "Allow",
        crate::firewall::Mode::Ask => "Ask",
        crate::firewall::Mode::Lockdown => "Lockdown",
    };
    let mut c = card("PROTECTION", IOS_RED, format!("Firewall: {mode}"));
    c.lines.push(String::from("Windows programs run in a sandbox"));
    let f = crate::malscan::feed();
    c.lines.push(if f.ok { format!("Malware scanner: {} known files", f.entries) } else { String::from("Malware list not downloaded yet") });
    let [_, r] = crate::malscan::feeds();
    if r.ok {
        c.lines.push(format!("Malware patterns: {} rules", r.entries));
    }
    v.push(c);

    // Graphics.
    let id = crate::more::graphics_id();
    let name = match (id & 0xFFFF, id >> 16) {
        (0x8086, 0x591E) => String::from("Intel HD Graphics 615"),
        (0x8086, _) => String::from("Intel graphics"),
        _ => String::from("Basic display"),
    };
    let mut c = card("GRAPHICS", Color(0x8E, 0x5C, 0xE0), name);
    c.lines.push(String::from("Drawing on the processor for now"));
    v.push(c);
    v
}

/// The hardware list: (name, status, working?).
pub(super) fn hardware() -> Vec<(&'static str, String, bool)> {
    let touch = crate::touch::health();
    let wifi = if !crate::wifi::started() {
        (String::from("off"), false)
    } else if crate::wifi::current_ssid().is_some() {
        (String::from("connected"), true)
    } else {
        (String::from("on"), true)
    };
    let kb = crate::bluetooth::keyboard_connected();
    let sound = crate::sound::health();
    alloc::vec![
        ("Touch screen", String::from(touch), touch.starts_with("working")),
        ("Wi-Fi", wifi.0, wifi.1),
        ("Bluetooth", String::from(if kb { "keyboard connected" } else { "on" }), true),
        ("Cameras", String::from(if crate::camera::live_running() { "in use" } else { "ready" }), true),
        ("Battery", String::from(if crate::battery::state().is_some() { "reporting" } else { "not found" }), crate::battery::state().is_some()),
        ("Sound", String::from(sound), sound == "ready"),
    ]
}

