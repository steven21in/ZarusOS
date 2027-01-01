//! The Wi-Fi and Bluetooth windows (approved mockups, 2026-12-21): a header with the
//! state and the main actions, a list on the left (networks / devices, with filters),
//! and tabs of cards on the right for the chosen network or device.
//!
//! Every tap is a `Target::Net` code below. Changes to the drivers go through shell
//! commands (`wifi ...`, `bt ...`), like the rest of the apps; looks (tab, filter,
//! selection) stay here. Redrawn every second while open.

use super::scrolllist as sl;
use super::*;
use crate::at_net::{TABS, FILTERS, SORT_BY_NAME, QUERY, WIFI_PICK, BT_PICK};
use alloc::collections::VecDeque;
use core::sync::atomic::AtomicU64;
use crate::codes::netapps::{HDR_TOGGLE, HDR_A, HDR_B, TAB, FILTER, SORT, SEARCH, ROW, SAVED_AUTO, SAVED_FORGET, ACT_AUTO, ACT_IP, ACT_DNS, ACT_COPY, ACT_FORGET, ACT_CONNECT, ACT_HIDDEN, ACT_TEST, ACT_RENAME, ACT_PAIR, ACT_BACK, OPT};

const WIFI_TABS: [&str; 4] = ["Details", "Signal", "Traffic", "Advanced"];
const BT_TABS: [&str; 4] = ["Details", "Keyboard", "Touchpad", "Advanced"];
const WIFI_FILTERS: [&str; 4] = ["All", "5 GHz", "2.4 GHz", "Secured"];
const BT_FILTERS: [&str; 4] = ["All", "Keyboards & mice", "Audio", "Phones"];

static LAST_DRAW: AtomicU64 = AtomicU64::new(0);
static REDRAW: AtomicBool = AtomicBool::new(false);
/// Wi-Fi bytes per second (received, sent), one per second, for the Traffic tab.
static RATES: Mutex<(u64, u64, u64, VecDeque<(u32, u32)>)> = Mutex::new((0, 0, 0, VecDeque::new()));

const GREEN: Color = Color(0x30, 0xD1, 0x58);
const RED: Color = Color(0xFF, 0x45, 0x3A);
const ORANGE: Color = Color(0xFF, 0x9F, 0x0A);
const PURPLE: Color = Color(0xBF, 0x5A, 0xF2);
const TEAL: Color = Color(0x40, 0xC8, 0xE0);
/// Rows that can be tapped: as many as there are codes from ROW on.
const ROWS: usize = 100;
const PICKED: Color = Color(0x1E, 0x3E, 0x6E);
const BTN_BLUE: Color = Color(0x16, 0x35, 0x5E);
const BTN_RED: Color = Color(0x4A, 0x1E, 0x22);

/// Time for the once-a-second redraw (or one was asked for)? Counts it as done.
pub(super) fn due() -> bool {
    let now = time::uptime_ms();
    if !REDRAW.swap(false, Ordering::Relaxed) && now.saturating_sub(LAST_DRAW.load(Ordering::Relaxed)) < 1000 {
        return false;
    }
    LAST_DRAW.store(now, Ordering::Relaxed);
    true
}

/// The Wi-Fi or Bluetooth page (`app` 0, 1) in `d.win`, which is already cleared.
pub(super) fn paint(d: &mut Desk, app: u8, bgc: Color) {
    LAST_DRAW.store(time::uptime_ms(), Ordering::Relaxed);
    let mut ui = Ui::new(d, bgc);
    if app == 0 {
        sample_rates();
        wifi(d, &mut ui);
    } else {
        crate::bluetooth::refresh();
        bluetooth(d, &mut ui);
    }
    let hits = core::mem::take(&mut ui.hits);
    // The list's own hits after the window buttons, so those still win.
    d.app_hits.extend(hits);
}

/// The list of networks or devices heard, from `y` to `bottom` in the card at `x`, `w` wide:
/// `total` rows `step` apart. `view`: another page, search or filter starts at the top;
/// `looks`: what the rows say, so that a picture kept for scrolling isn't shown too long.
/// Rows go from `y - frac`; `sl::end` after them, and then the card's other parts.
fn heard(d: &mut Desk, u: &mut Ui, x: usize, y: usize, w: usize, bottom: usize, total: usize, step: usize, view: String, looks: String) -> sl::Shown {
    static LAST: Mutex<(String, String)> = Mutex::new((String::new(), String::new()));
    let mut last = LAST.lock();
    if last.0 != view {
        sl::reset(sl::RADIO);
    }
    if last.0 != view || last.1 != looks {
        sl::forget(sl::RADIO);
    }
    *last = (view, looks);
    drop(last);
    // (What is above the list keeps its touch areas: `end` cuts only those that follow.)
    d.app_hits.append(&mut u.hits);
    sl::layout(d, sl::RADIO, x + u.pad() / 4, y, w - u.pad() / 2, bottom.saturating_sub(y), total, step, 1, CELL_BG)
}

fn sample_rates() {
    let (_, tx, _, _, rx) = crate::wifi::traffic();
    let now = time::uptime_ms();
    let mut r = RATES.lock();
    let dt = now.saturating_sub(r.2);
    if dt < 900 {
        return;
    }
    if r.2 != 0 {
        let rxr = (rx.saturating_sub(r.0) * 1000 / dt.max(1)) as u32;
        let txr = (tx.saturating_sub(r.1) * 1000 / dt.max(1)) as u32;
        if r.3.len() >= 120 {
            r.3.pop_front();
        }
        r.3.push_back((rxr, txr));
    }
    (r.0, r.1, r.2) = (rx, tx, now);
}

// ---- drawing helpers ----

pub(super) struct Ui {
    pub(super) big: RasterHeight,
    pub(super) small: RasterHeight,
    pub(super) bar: usize,
    pub(super) bg: Color,
    pub(super) win: Rect,
    pub(super) hits: Vec<(Rect, Target)>,
}

impl Ui {
    pub(super) fn new(d: &Desk, bg: Color) -> Ui {
        Ui { big: d.big, small: d.small, bar: d.bar, bg, win: d.win, hits: Vec::new() }
    }

    pub(super) fn pad(&self) -> usize {
        self.bar / 2
    }

    pub(super) fn line_h(&self) -> usize {
        self.small.val() + self.bar / 7
    }

    pub(super) fn text(&self, x: usize, y: usize, t: &str, fg: Color, bg: Color, big: bool, bold: bool) {
        let size = if big { self.big } else { self.small };
        framebuffer::with_console(|c| c.draw_text_sized(x, y, t, fg, bg, size, bold));
    }

    pub(super) fn width(&self, t: &str, big: bool, bold: bool) -> usize {
        framebuffer::text_width(t, if big { self.big } else { self.small }, bold)
    }

    /// `t` cut to `w` pixels (with "...").
    pub(super) fn fit(&self, t: &str, w: usize, big: bool, bold: bool) -> String {
        if self.width(t, big, bold) <= w {
            return String::from(t);
        }
        let mut s = String::from(t);
        while !s.is_empty() && self.width(&s, big, bold) + self.width("...", big, bold) > w {
            s.pop();
        }
        s + "..."
    }

    /// Text wrapped to `w` pixels, at most `max` lines. Returns the lines used.
    pub(super) fn para(&self, x: usize, y: usize, w: usize, t: &str, fg: Color, max: usize) -> usize {
        let mut lines: Vec<String> = Vec::new();
        let mut line = String::new();
        for word in t.split(' ') {
            let tryl = if line.is_empty() { String::from(word) } else { format!("{line} {word}") };
            if self.width(&tryl, false, false) > w && !line.is_empty() {
                lines.push(core::mem::replace(&mut line, String::from(word)));
            } else {
                line = tryl;
            }
        }
        lines.push(line);
        for (k, l) in lines.iter().take(max).enumerate() {
            self.text(x, y + k * self.line_h(), &self.fit(l, w, false, false), fg, CELL_BG, false, false);
        }
        lines.len().min(max)
    }

    pub(super) fn hit(&mut self, x: usize, y: usize, w: usize, h: usize, code: u16) {
        self.hits.push((Rect { x, y, w, h }, Target::Net(code)));
    }

    /// A rounded card with a coloured square and a title. Returns the y of its content.
    pub(super) fn card(&self, x: usize, y: usize, w: usize, h: usize, title: &str, color: Color) -> usize {
        aa_round(x, y, w, h, self.bar / 3, CELL_BG, self.bg);
        let p = self.pad() * 2 / 3;
        let isz = self.small.val() + 2;
        aa_round(x + p, y + p - 1, isz, isz, isz / 4, color, CELL_BG);
        self.text(x + p + isz + 8, y + p, title, colors::DIM, CELL_BG, false, false);
        y + p + self.small.val() + self.bar / 5
    }

    /// A small button at the right end of a card's title line.
    pub(super) fn card_button(&mut self, x: usize, y: usize, w: usize, label: &str, fg: Color, fill: Color, code: u16) {
        let p = self.pad() * 2 / 3;
        let bw = self.button_w(label);
        let by = (y + p + self.small.val() / 2).saturating_sub(self.button_h() / 2);
        self.button(x + w - p - bw, by.max(y + 4), label, fg, fill, CELL_BG, code);
    }

    /// Label on the left, value on the right (cut to fit), on a card.
    pub(super) fn kv(&self, x: usize, y: usize, w: usize, k: &str, v: &str, vc: Color) {
        self.text(x, y, k, colors::DIM, CELL_BG, false, false);
        let kw = self.width(k, false, false) + self.bar / 3;
        let v = self.fit(v, w.saturating_sub(kw), false, false);
        let vw = self.width(&v, false, false);
        self.text(x + w - vw, y, &v, vc, CELL_BG, false, false);
    }

    /// A pill button. Returns its width.
    pub(super) fn button(&mut self, x: usize, y: usize, label: &str, fg: Color, fill: Color, under: Color, code: u16) -> usize {
        let h = self.button_h();
        let w = self.width(label, false, true) + self.bar * 2 / 3;
        aa_round(x, y, w, h, h / 4, fill, under);
        self.text(x + self.bar / 3, y + (h - self.small.val()) / 2, label, fg, fill, false, true);
        self.hit(x, y, w, h, code);
        w
    }

    pub(super) fn button_h(&self) -> usize {
        self.small.val() + self.bar / 3
    }

    pub(super) fn button_w(&self, label: &str) -> usize {
        self.width(label, false, true) + self.bar * 2 / 3
    }

    /// The height of a header with a switch and buttons under it, a gap between them. `icon`:
    /// what its left half needs.
    pub(super) fn head_h(&self, icon: usize) -> usize {
        icon.max(self.switch_h() + self.bar / 4 + self.button_h())
    }

    /// The space under such a header: a taller one takes up to half of it, so lists keep their rows.
    pub(super) fn head_gap(&self, icon: usize, pad: usize) -> usize {
        pad - (self.head_h(icon) - icon).min(pad / 2)
    }

    fn switch_h(&self) -> usize {
        self.small.val() + 8
    }

    /// An on/off switch with its code.
    pub(super) fn switch(&mut self, x: usize, y: usize, on: bool, under: Color, code: u16) -> usize {
        let h = self.switch_h();
        let r = toggle(x, y, h, on, under);
        self.hits.push((Rect { x: r.x.saturating_sub(6), y: r.y.saturating_sub(6), w: r.w + 12, h: r.h + 12 }, Target::Net(code)));
        r.w
    }

    /// A segmented control (tabs, choices). Returns its height.
    pub(super) fn segments(&mut self, x: usize, y: usize, names: &[&str], sel: usize, under: Color, code: u16) -> usize {
        self.segments_in(x, y, names, sel, under, code, usize::MAX)
    }

    /// `segments` kept within `max_w` (less room round each name when it is narrow).
    pub(super) fn segments_in(&mut self, x: usize, y: usize, names: &[&str], sel: usize, under: Color, code: u16, max_w: usize) -> usize {
        let h = self.small.val() + self.bar / 2;
        let texts: usize = names.iter().map(|n| self.width(n, false, true)).sum();
        let n = names.len().max(1);
        let room = (max_w.saturating_sub(8 + texts) / n).clamp(8, self.bar * 2 / 3);
        let ws: Vec<usize> = names.iter().map(|n| self.width(n, false, true) + room).collect();
        let total = ws.iter().sum::<usize>() + 8;
        aa_round(x, y, total, h, h / 4, IOS_FILL, under);
        let mut xx = x + 4;
        for (i, n) in names.iter().enumerate() {
            let on = i == sel;
            if on {
                aa_round(xx, y + 4, ws[i], h - 8, (h - 8) / 4, Color(0x5A, 0x5E, 0x6E), IOS_FILL);
            }
            let bg = if on { Color(0x5A, 0x5E, 0x6E) } else { IOS_FILL };
            self.text(xx + room / 2, y + (h - self.small.val()) / 2, n, if on { colors::TEXT } else { colors::DIM }, bg, false, on);
            self.hit(xx, y, ws[i], h, code + i as u16);
            xx += ws[i];
        }
        h
    }

    /// Filter chips. Returns the x after the last one.
    pub(super) fn chips(&mut self, x: usize, y: usize, names: &[&str], sel: usize, code: u16) -> usize {
        let h = self.small.val() + self.bar / 4;
        let mut xx = x;
        for (i, n) in names.iter().enumerate() {
            let w = self.width(n, false, false) + self.bar / 2;
            let fill = if i == sel { accent() } else { IOS_FILL };
            aa_round(xx, y, w, h, h / 2, fill, CELL_BG);
            self.text(xx + self.bar / 4, y + (h - self.small.val()) / 2, n, colors::TEXT, fill, false, false);
            self.hit(xx, y, w, h, code + i as u16);
            xx += w + self.bar / 6;
        }
        xx
    }

    /// Signal bars (0-4 lit), `h` tall.
    pub(super) fn bars(&self, x: usize, y: usize, h: usize, lit: usize, color: Color, under: Color) -> usize {
        let bw = (h / 5).max(3);
        for i in 0..4 {
            let bh = h * (i + 2) / 5;
            let c = if i < lit { color } else { Color(0x50, 0x54, 0x60) };
            aa_round(x + i * (bw + bw / 2 + 1), y + h - bh, bw, bh, bw / 3, c, under);
        }
        4 * (bw + bw / 2 + 1)
    }

    /// A filled line graph of `vals` (0..=top), newest on the right.
    pub(super) fn graph(&self, x: usize, y: usize, w: usize, h: usize, vals: &[u32], top: u32, col: Color) {
        let fill = Color(
            ((col.0 as u32 * 60 + CELL_BG.0 as u32 * 196) >> 8) as u8,
            ((col.1 as u32 * 60 + CELL_BG.1 as u32 * 196) >> 8) as u8,
            ((col.2 as u32 * 60 + CELL_BG.2 as u32 * 196) >> 8) as u8,
        );
        framebuffer::with_console(|c| c.fill_rect(x, y + h - 1, w, 1, Color(0x3A, 0x3E, 0x4A)));
        if vals.len() < 2 {
            return;
        }
        let n = vals.len();
        for px in 0..w {
            let pos = px * (n - 1) * 16 / w.max(1);
            let (i, f) = (pos / 16, pos % 16);
            let v0 = vals[i] as usize;
            let v1 = vals[(i + 1).min(n - 1)] as usize;
            let v = (v0 * (16 - f) + v1 * f) / 16;
            let hgt = (v.min(top as usize) * h / (top as usize).max(1)).max(1);
            framebuffer::with_console(|c| {
                c.fill_rect(x + px, y + h - hgt, 1, hgt, fill);
                c.fill_rect(x + px, y + h - hgt, 1, 2, col);
            });
        }
    }

    /// A small device picture (keyboard, mouse, phone, audio, other) in a rounded square.
    pub(super) fn device_icon(&self, x: usize, y: usize, s: usize, kind: &str, fg: Color, under: Color) {
        aa_round(x, y, s, s, s / 4, IOS_FILL, under);
        let line = (s / 16).max(2);
        let outline = |rx: usize, ry: usize, rw: usize, rh: usize, r: usize| {
            aa_round(rx, ry, rw, rh, r, fg, IOS_FILL);
            aa_round(rx + line, ry + line, rw - 2 * line, rh - 2 * line, r.saturating_sub(line), IOS_FILL, fg);
        };
        if kind.starts_with("Keyboard") || kind == "Input device" {
            let (kx, ky, kw, kh) = (x + s / 6, y + s * 3 / 10, s * 2 / 3, s * 2 / 5);
            outline(kx, ky, kw, kh, s / 16);
            let k = (s / 12).max(2);
            framebuffer::with_console(|c| {
                for i in 0..4 {
                    c.fill_rect(kx + kw / 6 + i * kw / 5, ky + kh / 3, k, k, fg);
                }
                c.fill_rect(kx + kw / 4, ky + kh * 2 / 3, kw / 2, k.max(2) - 1, fg);
            });
        } else if kind == "Mouse" {
            outline(x + s * 7 / 20, y + s / 5, s * 3 / 10, s * 3 / 5, s * 3 / 20);
            framebuffer::with_console(|c| c.fill_rect(x + s / 2 - line / 2, y + s / 4, line, s / 6, fg));
        } else if kind == "Phone" {
            outline(x + s * 7 / 20, y + s / 6, s * 3 / 10, s * 2 / 3, s / 14);
            aa_round(x + s / 2 - line, y + s * 2 / 3, 2 * line, 2 * line, line, fg, IOS_FILL);
        } else if kind == "Audio" {
            outline(x + s / 4, y + s / 5, s / 2, s / 2, s / 4);
            framebuffer::with_console(|c| c.fill_rect(x + s / 4 + line, y + s * 9 / 20, s / 2 - 2 * line, s / 4, IOS_FILL));
            aa_round(x + s / 5, y + s / 2, s / 6, s / 4, s / 20, fg, IOS_FILL);
            aa_round(x + s * 19 / 30, y + s / 2, s / 6, s / 4, s / 20, fg, IOS_FILL);
        } else {
            crate::icons::glyph(4, x + s / 5, y + s / 5, s * 3 / 5, fg, IOS_FILL);
        }
    }

    /// The big header: app icon, title, status line (with a dot), right-hand controls.
    /// Returns the height used.
    pub(super) fn header(&self, x: usize, y: usize, symbol: usize, color: Color, title: &str, dot: Option<Color>, status: &str, room: usize) -> usize {
        let title_size = RasterHeight::Size32;
        let ih = title_size.val() + self.small.val() + self.bar / 3;
        if crate::theme::ICONS.load(Ordering::Relaxed) == 0 {
            aa_round(x, y, ih, ih, ih / 4, color, self.bg);
            crate::icons::glyph(symbol, x + ih / 5, y + ih / 5, ih * 3 / 5, Color(0xFF, 0xFF, 0xFF), color);
        } else {
            crate::icons::badge(symbol, color, x, y, ih, self.bg);
        }
        let tx = x + ih + self.pad();
        let t = self.fit(title, room.saturating_sub(ih + self.pad()), true, true);
        framebuffer::with_console(|c| c.draw_text_sized(tx, y, &t, colors::TEXT, self.bg, title_size, true));
        let sy = y + title_size.val() + self.bar / 6;
        let mut sx = tx;
        if let Some(dc) = dot {
            let ds = self.small.val() * 2 / 3;
            aa_round(sx, sy + (self.small.val() - ds) / 2, ds, ds, ds / 2, dc, self.bg);
            sx += ds + 8;
        }
        let st = self.fit(status, (x + room).saturating_sub(sx), false, false);
        self.text(sx, sy, &st, colors::DIM, self.bg, false, false);
        ih
    }
}

fn signal_word(dbm: i32) -> &'static str {
    match dbm {
        d if d >= -55 => "Excellent",
        d if d >= -67 => "Good",
        d if d >= -78 => "Fair",
        _ => "Weak",
    }
}

fn signal_bars(dbm: i32) -> usize {
    match dbm {
        d if d >= -55 => 4,
        d if d >= -67 => 3,
        d if d >= -78 => 2,
        _ => 1,
    }
}

fn band(mhz: u32) -> &'static str {
    if mhz >= 5000 { "5 GHz" } else { "2.4 GHz" }
}

fn ip(a: &[u8; 4]) -> String {
    if *a == [0; 4] { String::from("-") } else { format!("{}.{}.{}.{}", a[0], a[1], a[2], a[3]) }
}

fn mac(m: &[u8; 6]) -> String {
    format!("{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}", m[0], m[1], m[2], m[3], m[4], m[5])
}

fn duration(ms: u64) -> String {
    let s = ms / 1000;
    match s {
        s if s >= 86400 => format!("{} d {} h", s / 86400, s / 3600 % 24),
        s if s >= 3600 => format!("{} h {} min", s / 3600, s / 60 % 60),
        s if s >= 60 => format!("{} min", s / 60),
        s => format!("{s} s"),
    }
}

fn bytes(b: u64) -> String {
    match b {
        b if b >= 1 << 30 => format!("{}.{} GB", b >> 30, (b % (1 << 30)) * 10 >> 30),
        b if b >= 1 << 20 => format!("{}.{} MB", b >> 20, (b % (1 << 20)) * 10 >> 20),
        b if b >= 1 << 10 => format!("{} KB", b >> 10),
        b => format!("{b} B"),
    }
}

fn thousands(n: u64) -> String {
    match n {
        n if n >= 1_000_000 => format!("{}.{}M", n / 1_000_000, n % 1_000_000 / 100_000),
        n if n >= 10_000 => format!("{}k", n / 1000),
        n => format!("{n}"),
    }
}

// ---- Wi-Fi ----

/// The networks the list shows: filter, search, sort. The joined one first.
fn wifi_list(joined: Option<&str>) -> Vec<crate::wifi::Network> {
    let f = FILTERS[0].load(Ordering::Relaxed);
    let q = QUERY.lock().to_ascii_lowercase();
    let mut v: Vec<crate::wifi::Network> = crate::wifi::networks_full()
        .into_iter()
        .filter(|n| match f {
            1 => n.mhz >= 5000,
            2 => n.mhz < 5000,
            3 => n.security != "open",
            _ => true,
        })
        .filter(|n| q.is_empty() || n.ssid.to_ascii_lowercase().contains(&q))
        .collect();
    if SORT_BY_NAME.load(Ordering::Relaxed) {
        v.sort_by(|a, b| (a.ssid.is_empty(), a.ssid.to_ascii_lowercase()).cmp(&(b.ssid.is_empty(), b.ssid.to_ascii_lowercase())));
    }
    if let Some(j) = joined {
        if let Some(i) = v.iter().position(|n| n.ssid == j) {
            let n = v.remove(i);
            v.insert(0, n);
        }
    }
    v
}

fn security_name(s: &str) -> &'static str {
    match s {
        "WPA2" => "WPA2-Personal",
        "WPA" => "WPA (old, not supported)",
        "WEP" => "WEP (old, not supported)",
        _ => "Open (not secured)",
    }
}

fn wifi(d: &mut Desk, u: &mut Ui) {
    let a = u.win;
    let pad = u.pad();
    let (x0, x1) = (a.x + pad, a.x + a.w - pad);
    let bottom = a.y + a.h - pad;
    let mut y = a.y + pad;
    let started = crate::wifi::started();
    let off = !started || crate::wifi::is_off();
    let link = crate::wifi::link_info();
    let step = crate::wifi::join_step();
    let busy = step.ends_with("...");

    // Header.
    let (title, dot, status) = match (&link, off) {
        (_, true) => (String::from("Wi-Fi is off"), None, String::from(if started { "Turn it on to see networks" } else { "Turn it on to start the Wi-Fi chip" })),
        (Some(l), _) => {
            let (s, _) = crate::wifi::signal();
            let mut t = format!("Connected{}    {} channel {}", if l.security == "open" { "" } else { ", secured" }, band(l.mhz), l.channel);
            if l.ip != [0; 4] {
                t += &format!("    {}", ip(&l.ip));
            }
            if let Some(s) = s {
                t += &format!("    {}", signal_word(s));
            }
            (l.ssid.clone(), Some(GREEN), t)
        }
        (None, _) if busy => (String::from("Connecting"), Some(ORANGE), step.clone()),
        (None, _) => (String::from("Not connected"), None, if step.is_empty() { String::from("Pick a network to join") } else { step.clone() }),
    };
    // Right-hand controls: "Wi-Fi" + switch, then up to two buttons.
    let (ba, bb) = match (&link, off) {
        (_, true) => (None, None),
        (Some(_), _) => (Some("Disconnect"), Some("Test network")),
        (None, _) => (Some("Scan"), None),
    };
    let bw = ba.map_or(0, |t| u.button_w(t)) + bb.map_or(0, |t| u.button_w(t) + pad / 2);
    let right_w = bw.max(u.width("Wi-Fi", false, true) + u.bar * 2);
    let hh = u.header(x0, y, 3, IOS_BLUE, &title, dot, &status, (x1 - x0).saturating_sub(right_w + pad));
    let (hh, gap) = (u.head_h(hh), u.head_gap(hh, pad));
    let rx = x1 - right_w;
    u.text(rx, y + 4, "Wi-Fi", colors::TEXT, u.bg, false, true);
    let sw = u.small.val() * 13 / 8 + 13;
    u.switch(x1 - sw, y, !off, u.bg, HDR_TOGGLE);
    let by = y + hh - u.button_h();
    let mut bx = x1 - bw;
    if let Some(t) = ba {
        bx += u.button(bx, by, t, accent(), tint(BTN_BLUE), u.bg, HDR_A) + pad / 2;
    }
    if let Some(t) = bb {
        u.button(bx, by, t, colors::TEXT, IOS_FILL, u.bg, HDR_B);
    }
    y += hh + gap;

    // Left: the network list.
    let cw = x1 - x0;
    let lw = (cw * 9 / 25).max(u.bar * 9).min(cw / 2);
    let gap = pad / 2 + 4;
    wifi_list_card(d, u, x0, y, lw, bottom - y, link.as_ref(), off);

    // Right: tabs and cards.
    let rx = x0 + lw + gap;
    let rw = x1 - rx;
    let tab = TABS[0].load(Ordering::Relaxed) as usize;
    let pick = WIFI_PICK.lock().clone();
    let nets = crate::wifi::networks_full();
    let picked_other = pick.as_ref().filter(|p| link.as_ref().is_none_or(|l| &l.ssid != *p)).and_then(|p| nets.iter().find(|n| &n.ssid == p).cloned());
    // Another network picked: its cards, and a way back to the joined one's tabs.
    let th = match (&picked_other, &link) {
        (Some(_), Some(l)) => {
            let label = format!("<  Back to {}", l.ssid);
            u.button(rx, y, &u.fit(&label, rw / 2, false, true), accent(), tint(BTN_BLUE), u.bg, ACT_BACK);
            u.button_h()
        }
        (Some(_), None) => 0,
        _ => u.segments(rx, y, &WIFI_TABS, tab, u.bg, TAB),
    };
    let cy = if th == 0 { y } else { y + th + gap };
    if off {
        let h = u.line_h() * 3 + pad * 2;
        let iy = u.card(rx, cy, rw, h, "WI-FI", IOS_BLUE);
        u.text(rx + pad * 2 / 3, iy, "Wi-Fi is off. Turn it on with the switch above.", colors::TEXT, CELL_BG, false, false);
        return;
    }
    match (&link, picked_other) {
        (_, Some(n)) => network_cards(u, rx, cy, rw, bottom, &n),
        (Some(l), None) => match tab {
            1 => signal_tab(u, rx, cy, rw, bottom, l, &nets),
            2 => traffic_tab(u, rx, cy, rw, bottom),
            3 => wifi_advanced(u, rx, cy, rw, bottom, Some(l)),
            _ => details_tab(u, rx, cy, rw, bottom, l),
        },
        (None, None) => match tab {
            3 => wifi_advanced(u, rx, cy, rw, bottom, None),
            1 => {
                let h = channels_card_h(u, &nets);
                channels_card(u, rx, cy, rw, h, &nets);
            }
            _ => {
                let h = u.line_h() * 4 + pad * 2;
                let iy = u.card(rx, cy, rw, h, "NOT CONNECTED", IOS_BLUE);
                let lines = [
                    "Tap a network on the left to see its details and join it.",
                    "Saved networks join by themselves when they are in range.",
                    "A network that hides its name: Join other network.",
                ];
                for (k, l) in lines.iter().enumerate() {
                    u.text(rx + pad * 2 / 3, iy + k * u.line_h(), &u.fit(l, rw - pad * 4 / 3, false, false), colors::TEXT, CELL_BG, false, false);
                }
            }
        },
    }
}

fn wifi_list_card(d: &mut Desk, u: &mut Ui, x: usize, y: usize, w: usize, h: usize, link: Option<&crate::wifi::LinkInfo>, off: bool) {
    let pad = u.pad();
    aa_round(x, y, w, h, u.bar / 3, CELL_BG, u.bg);
    let ix = x + pad * 2 / 3;
    let iw = w - pad * 4 / 3;
    let bottom = y + h - pad / 2;
    let mut yy = y + pad * 2 / 3;
    u.text(ix, yy, "Networks", colors::TEXT, CELL_BG, true, true);
    let age = match crate::wifi::scan_age_ms() {
        _ if off => String::new(),
        _ if crate::wifi::scanning() => String::from("Scanning..."),
        Some(ms) if ms < 60_000 => format!("Scanned {} s ago", ms / 1000),
        Some(ms) => format!("Scanned {} min ago", ms / 60_000),
        None => String::from("Not scanned yet"),
    };
    let aw = u.width(&age, false, false);
    u.text(ix + iw - aw, yy + u.big.val() - u.small.val(), &age, colors::DIM, CELL_BG, false, false);
    yy += u.big.val() + pad / 2;
    if off {
        tell_rows(Rows::Wifi, Vec::<String>::new());
        tell_rows(Rows::Saved, Vec::<(String, bool)>::new());
        return;
    }
    // Search field.
    let fh = u.small.val() + u.bar / 3;
    aa_round(ix, yy, iw, fh, fh / 4, IOS_FILL, CELL_BG);
    let q = QUERY.lock().clone();
    let (qt, qc) = if q.is_empty() { (String::from("Search networks"), colors::DIM) } else { (format!("Search: {q}"), colors::TEXT) };
    u.text(ix + pad / 2, yy + (fh - u.small.val()) / 2, &u.fit(&qt, iw - pad, false, false), qc, IOS_FILL, false, false);
    u.hit(ix, yy, iw, fh, SEARCH);
    yy += fh + pad / 3;
    // Filters and sort.
    let after = u.chips(ix, yy, &WIFI_FILTERS, FILTERS[0].load(Ordering::Relaxed) as usize, FILTER);
    let st = if SORT_BY_NAME.load(Ordering::Relaxed) { "Sort: Name" } else { "Sort: Signal" };
    let stw = u.width(st, false, false);
    if after + pad / 2 + stw <= ix + iw {
        u.text(ix + iw - stw, yy + u.bar / 8, st, accent(), CELL_BG, false, false);
        u.hit(ix + iw - stw - 6, yy, stw + 12, u.small.val() + u.bar / 4, SORT);
    }
    yy += u.small.val() + u.bar / 4 + pad / 2;

    // Saved networks at the bottom.
    let saved = crate::wifi::saved_networks();
    let srh = u.small.val() + u.bar / 3;
    let saved_h = if saved.is_empty() { 0 } else { u.small.val() + pad / 2 + saved.len().min(3) * srh };
    let join_h = u.small.val() + pad;
    let list_bottom = bottom.saturating_sub(saved_h + join_h);

    let joined = link.map(|l| l.ssid.as_str());
    let list = wifi_list(joined);
    let pick = WIFI_PICK.lock().clone();
    let rh = u.small.val() * 2 + u.bar / 3;
    let icon = u.small.val() + 4;
    if list.is_empty() {
        let t = match () {
            _ if crate::wifi::scanning() => "Looking for networks...",
            _ if !crate::wifi::networks_full().is_empty() => "No networks match.",
            _ if crate::wifi::scan_age_ms().is_none() => "Tap Scan to look for networks.",
            _ => "No networks heard. Tap Scan to look again.",
        };
        u.text(ix, yy, t, colors::DIM, CELL_BG, false, false);
    }
    let view = format!("wifi {} {} {q}", FILTERS[0].load(Ordering::Relaxed), SORT_BY_NAME.load(Ordering::Relaxed));
    let looks = list.iter().fold(format!("{pick:?} {joined:?}"), |t, n| t + &format!("{} {} {} {};", n.ssid, n.rssi, n.channel, n.aps.len()));
    let sh = heard(d, u, x, yy, w, list_bottom, list.len(), rh + 2, view, looks);
    let riw = iw.min((x + pad / 4 + sh.w + 2).saturating_sub(ix + pad * 5 / 12));
    yy -= sh.frac;
    for (k, n) in list.iter().enumerate().skip(sh.first).take(sh.count) {
        let is_joined = joined == Some(n.ssid.as_str()) && !n.ssid.is_empty();
        let picked = match &pick {
            Some(p) => *p == n.ssid,
            None => is_joined,
        };
        let row_bg = if picked { tint(PICKED) } else { CELL_BG };
        if picked {
            aa_round(x + pad / 4, yy, sh.w, rh, u.bar / 5, tint(PICKED), CELL_BG);
        }
        let ty = yy + (rh - 2 * u.small.val() - 4) / 2;
        u.bars(ix, ty + 2, icon, signal_bars(n.rssi), if is_joined { accent() } else { colors::TEXT }, row_bg);
        let nx = ix + icon * 3 / 2 + pad / 2;
        let dbm = format!("{} dBm", n.rssi);
        let dw = u.width(&dbm, false, false);
        let name = if n.ssid.is_empty() { String::from("Hidden network") } else { n.ssid.clone() };
        let nw = (ix + riw).saturating_sub(nx + dw + pad / 2);
        u.text(nx, ty, &u.fit(&name, nw, false, true), if n.ssid.is_empty() { colors::DIM } else { colors::TEXT }, row_bg, false, true);
        u.text(ix + riw - dw, ty, &dbm, colors::DIM, row_bg, false, false);
        let mut sub = format!("{}    {}    ch {}", if n.security == "open" { "Open" } else { n.security }, band(n.mhz), n.channel);
        if n.aps.len() > 1 {
            sub += &format!("    {} APs", n.aps.len());
        }
        let sy = ty + u.small.val() + 4;
        let tag = if is_joined { "Connected" } else if crate::wifi::saved_networks().iter().any(|s| s.0 == n.ssid) { "Saved" } else { "" };
        let tw = u.width(tag, false, true);
        u.text(nx, sy, &u.fit(&sub, (ix + riw).saturating_sub(nx + tw + pad / 2), false, false), colors::DIM, row_bg, false, false);
        if !tag.is_empty() {
            u.text(ix + riw - tw, sy, tag, if is_joined { GREEN } else { colors::DIM }, row_bg, false, true);
        }
        if k < ROWS {
            u.hit(x + pad / 4, yy, sh.w, rh, ROW + k as u16);
        }
        yy += rh + 2;
    }
    d.app_hits.append(&mut u.hits);
    sl::end(d);
    let rows: Vec<String> = list.iter().take(ROWS).map(|n| n.ssid.clone()).collect();
    tell_rows(Rows::Wifi, &rows);

    // Join other network.
    let jy = list_bottom + pad / 4;
    framebuffer::with_console(|c| c.fill_rect(ix, jy, iw, 1, Color(0x3A, 0x3E, 0x4A)));
    u.text(ix, jy + pad / 3, "+  Join other network (hidden name)...", accent(), CELL_BG, false, false);
    u.hit(x, jy, w, join_h, ACT_HIDDEN);

    // Saved networks.
    let mut srows = Vec::new();
    if !saved.is_empty() {
        let mut sy = jy + join_h;
        u.text(ix, sy, "SAVED NETWORKS", colors::DIM, CELL_BG, false, false);
        sy += u.small.val() + pad / 2;
        for (k, (name, o)) in saved.iter().take(3).enumerate() {
            let sw = u.small.val() * 13 / 8 + 13;
            let fw = u.width("Forget", false, false);
            let label = "Auto-join";
            let lw = u.width(label, false, false);
            u.text(ix, sy, &u.fit(name, iw.saturating_sub(sw + fw + lw + pad * 2), false, false), colors::TEXT, CELL_BG, false, false);
            let fx = ix + iw - sw - pad / 2 - lw - pad / 2 - fw;
            u.text(fx, sy, "Forget", RED, CELL_BG, false, false);
            u.hit(fx - 6, sy - 4, fw + 12, srh, SAVED_FORGET + k as u16);
            u.text(ix + iw - sw - pad / 2 - lw, sy, label, colors::DIM, CELL_BG, false, false);
            u.switch(ix + iw - sw, sy - 4, o.auto, CELL_BG, SAVED_AUTO + k as u16);
            srows.push((name.clone(), o.auto));
            sy += srh;
        }
    }
    tell_rows(Rows::Saved, &srows);
}

/// Heights for a 2 x 2 grid of cards with `lines` rows each, and the actions card.
fn grid(u: &Ui, top: usize, bottom: usize, lines: usize) -> (usize, usize) {
    let pad = u.pad();
    let head = pad * 2 / 3 + u.small.val() + u.bar / 5;
    let card_h = head + lines * u.line_h() + pad / 2;
    let act_h = u.button_h();
    let room = bottom.saturating_sub(top);
    let card_h = card_h.min(room.saturating_sub(act_h + 2 * (pad / 2 + 4)) / 2).max(head + u.line_h());
    (card_h, act_h)
}

fn kv_lines(u: &Ui, x: usize, y: usize, w: usize, h: usize, rows: &[(&str, String, Color)]) {
    let lh = u.line_h();
    for (k, (key, v, c)) in rows.iter().enumerate() {
        let ly = y + k * lh;
        if ly + u.small.val() + u.bar / 6 > y + h {
            break;
        }
        u.kv(x, ly, w, key, v, *c);
    }
}

fn details_tab(u: &mut Ui, x: usize, y: usize, w: usize, bottom: usize, l: &crate::wifi::LinkInfo) {
    let pad = u.pad();
    let gap = pad / 2 + 4;
    let (ch, ah) = grid(u, y, bottom, 6);
    let hw = (w - gap) / 2;
    let p = pad * 2 / 3;
    let t = colors::TEXT;
    // Connection.
    let iy = u.card(x, y, hw, ch, "CONNECTION", IOS_BLUE);
    let rows = [
        ("Band / channel", format!("{} / {} ({} MHz)", band(l.mhz), l.channel, l.mhz), t),
        ("Link speed", String::from("up to 54 Mbps"), t),
        ("Connected for", duration(l.up_ms), t),
        ("Access point", mac(&l.bssid), t),
        ("Wi-Fi standard", String::from(if l.mhz >= 5000 { "802.11a" } else { "802.11g" }), t),
        ("Network name", l.ssid.clone(), t),
    ];
    kv_lines(u, x + p, iy, hw - 2 * p, y + ch - iy, &rows);
    // Signal.
    let sx = x + hw + gap;
    let iy = u.card(sx, y, hw, ch, "SIGNAL", GREEN);
    let (now, hist) = crate::wifi::signal();
    match now {
        Some(s) => {
            let big = format!("{s} dBm");
            u.text(sx + p, iy, &big, colors::TEXT, CELL_BG, true, true);
            let bw = u.width(&big, true, true);
            u.text(sx + p + bw + pad / 2, iy + u.big.val() - u.small.val(), signal_word(s), colors::DIM, CELL_BG, false, false);
        }
        None => u.text(sx + p, iy, "Not measured yet", colors::DIM, CELL_BG, true, false),
    }
    let gy = iy + u.big.val() + pad / 2;
    let gh = (y + ch).saturating_sub(gy + u.line_h() + p / 2);
    let vals: Vec<u32> = hist.iter().map(|&v| (v as i32 + 100).clamp(0, 70) as u32).collect();
    if gh > 8 {
        u.graph(sx + p, gy, hw - 2 * p, gh, &vals, 70, GREEN);
    }
    let weakest = hist.iter().min().map(|m| format!("Weakest {m} dBm")).unwrap_or_default();
    u.text(sx + p, y + ch - p / 2 - u.small.val(), "Last 5 minutes", colors::DIM, CELL_BG, false, false);
    let ww = u.width(&weakest, false, false);
    u.text(sx + hw - p - ww, y + ch - p / 2 - u.small.val(), &weakest, colors::DIM, CELL_BG, false, false);
    // Address.
    let y2 = y + ch + gap;
    let iy = u.card(x, y2, hw, ch, "ADDRESS", PURPLE);
    let from = match (l.manual, l.lease_left_s) {
        (true, _) => String::from("set by hand"),
        (false, Some(s)) if s >= 3600 => format!("DHCP, renews in {} h", s / 3600),
        (false, Some(s)) => format!("DHCP, {} min left", s / 60),
        (false, None) => String::from("DHCP"),
    };
    let rows = [
        ("IPv4 address", ip(&l.ip), t),
        ("Router", ip(&l.router), t),
        ("DNS server", ip(&l.dns), t),
        ("Address from", from, t),
        ("Subnet mask", ip(&l.mask), t),
        ("This Surface (MAC)", crate::wifi::mac().map(|m| mac(&m)).unwrap_or_default(), t),
    ];
    kv_lines(u, x + p, iy, hw - 2 * p, y2 + ch - iy, &rows);
    // Security and traffic.
    let iy = u.card(sx, y2, hw, ch, "SECURITY & TRAFFIC", ORANGE);
    let (tp, tb, tf, rp, rb) = crate::wifi::traffic();
    let fw = match crate::firewall::mode() {
        crate::firewall::Mode::Allow => ("Allow all", colors::DIM),
        crate::firewall::Mode::Ask => ("On (Ask)", GREEN),
        crate::firewall::Mode::Lockdown => ("On (Lockdown)", GREEN),
    };
    let rows = [
        ("Security", String::from(security_name(l.security)), t),
        ("Received", format!("{}    {} packets", bytes(rb), thousands(rp)), t),
        ("Sent", format!("{}    {} packets", bytes(tb), thousands(tp)), t),
        ("Encryption", String::from(if l.security == "open" { "None" } else { "AES-CCMP" }), if l.security == "open" { ORANGE } else { t }),
        ("Firewall", String::from(fw.0), fw.1),
        ("Not acknowledged", if tp == 0 { String::from("0") } else { format!("{}.{}%", tf * 100 / tp, tf * 1000 / tp % 10) }, t),
    ];
    kv_lines(u, sx + p, iy, hw - 2 * p, y2 + ch - iy, &rows);
    // This network.
    network_actions(u, x, bottom.saturating_sub(ah), w, ah, &l.ssid, true);
}

/// The row of controls under the cards: auto-join, address and DNS settings, copy,
/// forget (and Connect for a network that isn't joined).
fn network_actions(u: &mut Ui, x: usize, y: usize, w: usize, h: usize, ssid: &str, joined: bool) {
    if h < u.button_h() {
        return;
    }
    let pad = u.pad();
    let saved = crate::wifi::saved_networks().into_iter().any(|s| s.0 == ssid);
    let o = crate::wifi::options(ssid);
    let end = x + w;
    let fw = if saved { u.button_w("Forget network") + pad / 3 } else { 0 };
    let mut bx = x;
    if !joined {
        bx += u.button(bx, y, "Connect", accent(), tint(BTN_BLUE), u.bg, ACT_CONNECT) + pad / 3;
    }
    if saved {
        let lw = u.width("Auto-join", false, false);
        u.text(bx, y + (u.button_h() - u.small.val()) / 2, "Auto-join", colors::TEXT, u.bg, false, false);
        bx += lw + pad / 3;
        bx += u.switch(bx, y + (u.button_h() - u.small.val() - 8) / 2, o.auto, u.bg, ACT_AUTO) + pad / 2;
    }
    let ipt = if o.static_ip.is_some() { "IP: Manual  >" } else { "IP: Automatic  >" };
    let dnst = match o.dns {
        Some(d) => format!("DNS: {}  >", ip(&d)),
        None => String::from("DNS: Automatic  >"),
    };
    for (label, code) in [(String::from(ipt), ACT_IP), (dnst, ACT_DNS), (String::from("Copy details"), ACT_COPY)] {
        if code == ACT_COPY && !joined {
            continue;
        }
        if bx + u.button_w(&label) + fw > end {
            break;
        }
        bx += u.button(bx, y, &label, colors::TEXT, IOS_FILL, u.bg, code) + pad / 3;
    }
    if saved {
        let bw = u.button_w("Forget network");
        u.button(end - bw, y, "Forget network", RED, BTN_RED, u.bg, ACT_FORGET);
    }
}

/// A network that isn't joined (picked in the list).
fn network_cards(u: &mut Ui, x: usize, y: usize, w: usize, bottom: usize, n: &crate::wifi::Network) {
    let pad = u.pad();
    let gap = pad / 2 + 4;
    let (ch, ah) = grid(u, y, bottom, 6);
    let hw = (w - gap) / 2;
    let p = pad * 2 / 3;
    let t = colors::TEXT;
    let name = if n.ssid.is_empty() { String::from("Hidden network") } else { n.ssid.clone() };
    let iy = u.card(x, y, hw, ch, "NETWORK", IOS_BLUE);
    let saved = crate::wifi::saved_networks().iter().any(|s| s.0 == n.ssid);
    let supported = matches!(n.security, "WPA2" | "open");
    let rows = [
        ("Name", name, t),
        ("Security", String::from(security_name(n.security)), if supported { t } else { ORANGE }),
        ("Band / channel", format!("{} / {} ({} MHz)", band(n.mhz), n.channel, n.mhz), t),
        ("Signal", format!("{} dBm, {}", n.rssi, signal_word(n.rssi)), t),
        ("Access points", format!("{}", n.aps.len()), t),
        ("Saved", String::from(if saved { "Yes, joins by itself" } else { "No" }), t),
    ];
    kv_lines(u, x + p, iy, hw - 2 * p, y + ch - iy, &rows);
    let sx = x + hw + gap;
    let iy = u.card(sx, y, hw, ch, "ACCESS POINTS", GREEN);
    let lh = u.line_h();
    for (k, (b, r, c)) in n.aps.iter().enumerate() {
        if iy + (k + 1) * lh > y + ch {
            break;
        }
        u.kv(sx + p, iy + k * lh, hw - 2 * p, &mac(b), &format!("ch {c}    {r} dBm"), t);
    }
    let y2 = y + ch + gap;
    let tip_h = (ch / 2).max(u.line_h() + pad * 2 + u.small.val()).min(ch);
    let iy = u.card(x, y2, w, tip_h, "BEFORE YOU JOIN", ORANGE);
    let tip = if !supported {
        "Zarus OS joins WPA2 and open networks. This network uses an older security type."
    } else if n.security == "open" {
        "This network is not secured: others nearby can see what is sent. The firewall stays on."
    } else if saved {
        "The password is saved (only a key made from it). Tap Connect to join now."
    } else {
        "Tap Connect and type the network's password. Only a key made from it is saved."
    };
    u.para(x + p, iy, w - 2 * p, tip, colors::TEXT, ((y2 + tip_h).saturating_sub(iy) / u.line_h()).max(1));
    let y3 = bottom.saturating_sub(ah);
    if !n.ssid.is_empty() && supported && y3 >= y2 + tip_h {
        network_actions(u, x, y3, w, ah, &n.ssid, false);
    }
}

fn signal_tab(u: &mut Ui, x: usize, y: usize, w: usize, bottom: usize, l: &crate::wifi::LinkInfo, nets: &[crate::wifi::Network]) {
    let pad = u.pad();
    let gap = pad / 2 + 4;
    let p = pad * 2 / 3;
    let room = bottom.saturating_sub(y);
    let gh = room * 2 / 5;
    let iy = u.card(x, y, w, gh, "SIGNAL OF THIS NETWORK", GREEN);
    let (now, hist) = crate::wifi::signal();
    let head = match now {
        Some(s) => format!("{s} dBm    {}", signal_word(s)),
        None => String::from("Not measured yet"),
    };
    u.text(x + p, iy, &head, colors::TEXT, CELL_BG, true, true);
    let vals: Vec<u32> = hist.iter().map(|&v| (v as i32 + 100).clamp(0, 70) as u32).collect();
    let gy = iy + u.big.val() + pad / 2;
    let gheight = (y + gh).saturating_sub(gy + u.line_h() + p / 2);
    if gheight > 8 {
        u.graph(x + p, gy, w - 2 * p, gheight, &vals, 70, GREEN);
    }
    let note = "Last 5 minutes, one reading every 5 s.  -30 dBm is very strong, -80 dBm is weak.";
    u.text(x + p, y + gh - p / 2 - u.small.val(), &u.fit(note, w - 2 * p, false, false), colors::DIM, CELL_BG, false, false);
    let y2 = y + gh + gap;
    let hw = (w - gap) / 2;
    let h2 = bottom.saturating_sub(y2);
    let iy = u.card(x, y2, hw, h2, "ACCESS POINTS WITH THIS NAME", IOS_BLUE);
    let lh = u.line_h();
    let mine = nets.iter().find(|n| n.ssid == l.ssid);
    for (k, (b, r, c)) in mine.map(|n| n.aps.clone()).unwrap_or_default().iter().enumerate() {
        if iy + (k + 1) * lh > y2 + h2 {
            break;
        }
        let used = *b == l.bssid;
        u.kv(x + p, iy + k * lh, hw - 2 * p, &mac(b), &format!("{}ch {c}   {r} dBm", if used { "in use   " } else { "" }), if used { GREEN } else { colors::TEXT });
    }
    channels_card(u, x + hw + gap, y2, hw, h2, nets);
}

fn channels_card_h(u: &Ui, nets: &[crate::wifi::Network]) -> usize {
    let mut chans: Vec<u32> = nets.iter().flat_map(|n| n.aps.iter().map(|a| a.2)).collect();
    chans.sort();
    chans.dedup();
    u.pad() * 2 + u.small.val() + chans.len().max(1) * u.line_h() + u.bar / 4
}

/// How busy each channel is: networks heard on it and the strongest signal.
fn channels_card(u: &mut Ui, x: usize, y: usize, w: usize, h: usize, nets: &[crate::wifi::Network]) {
    let p = u.pad() * 2 / 3;
    let iy = u.card(x, y, w, h, "CHANNELS NEARBY", PURPLE);
    let mut chans: Vec<(u32, usize, i32)> = Vec::new();
    for n in nets {
        for &(_, r, c) in &n.aps {
            match chans.iter_mut().find(|e| e.0 == c) {
                Some(e) => {
                    e.1 += 1;
                    e.2 = e.2.max(r);
                }
                None => chans.push((c, 1, r)),
            }
        }
    }
    chans.sort();
    if chans.is_empty() {
        u.text(x + p, iy, "Scan to see which channels are busy.", colors::DIM, CELL_BG, false, false);
        return;
    }
    let lh = u.line_h();
    let most = chans.iter().map(|c| c.1).max().unwrap_or(1).max(1);
    let lw = u.width("ch 165", false, false) + u.bar / 4;
    let cw = u.width("9 nets  -100 dBm", false, false);
    let bw = w.saturating_sub(2 * p + lw + cw + u.bar / 4);
    for (k, (c, n, r)) in chans.iter().enumerate() {
        let ly = iy + k * lh;
        if ly + lh > y + h {
            break;
        }
        u.text(x + p, ly, &format!("ch {c}"), colors::DIM, CELL_BG, false, false);
        let bh = u.small.val() * 2 / 3;
        let len = (bw * n / most).max(bh);
        aa_round(x + p + lw, ly + (u.small.val() - bh) / 2, len, bh, bh / 2, if *c > 14 { accent() } else { ORANGE }, CELL_BG);
        let t = format!("{n} net{}  {r} dBm", if *n == 1 { "" } else { "s" });
        let tw = u.width(&t, false, false);
        u.text(x + w - p - tw, ly, &t, colors::TEXT, CELL_BG, false, false);
    }
}

fn traffic_tab(u: &mut Ui, x: usize, y: usize, w: usize, bottom: usize) {
    let pad = u.pad();
    let gap = pad / 2 + 4;
    let p = pad * 2 / 3;
    let hw = (w - gap) / 2;
    let (tp, tb, tf, rp, rb) = crate::wifi::traffic();
    let ch = pad * 2 + u.small.val() + u.big.val() + 2 * u.line_h();
    let iy = u.card(x, y, hw, ch, "RECEIVED", IOS_BLUE);
    u.text(x + p, iy, &bytes(rb), colors::TEXT, CELL_BG, true, true);
    u.text(x + p, iy + u.big.val() + pad / 3, &format!("{} packets since start-up", thousands(rp)), colors::DIM, CELL_BG, false, false);
    let sx = x + hw + gap;
    let iy = u.card(sx, y, hw, ch, "SENT", GREEN);
    u.text(sx + p, iy, &bytes(tb), colors::TEXT, CELL_BG, true, true);
    let lost = if tp == 0 { String::new() } else { format!(",  {} not acknowledged", thousands(tf)) };
    u.text(sx + p, iy + u.big.val() + pad / 3, &u.fit(&format!("{} packets{lost}", thousands(tp)), hw - 2 * p, false, false), colors::DIM, CELL_BG, false, false);
    let y2 = y + ch + gap;
    let h2 = bottom.saturating_sub(y2);
    let iy = u.card(x, y2, w, h2, "SPEED NOW (LAST 2 MINUTES)", TEAL);
    let r = RATES.lock().3.clone();
    let (rxn, txn) = r.back().copied().unwrap_or((0, 0));
    u.text(x + p, iy, &format!("Down {}/s    Up {}/s", bytes(rxn as u64), bytes(txn as u64)), colors::TEXT, CELL_BG, false, true);
    let gy = iy + u.line_h() + pad / 3;
    let gh = (y2 + h2).saturating_sub(gy + p + u.line_h());
    if gh > 16 {
        let top = r.iter().map(|v| v.0.max(v.1)).max().unwrap_or(1).max(1024);
        let down: Vec<u32> = r.iter().map(|v| v.0).collect();
        let up: Vec<u32> = r.iter().map(|v| v.1).collect();
        u.graph(x + p, gy, w - 2 * p, gh / 2 - 4, &down, top, accent());
        u.graph(x + p, gy + gh / 2 + 4, w - 2 * p, gh / 2 - 4, &up, top, GREEN);
        u.text(x + p, y2 + h2 - p / 2 - u.small.val(), &format!("Blue: down    Green: up    Top of graph: {}/s", bytes(top as u64)), colors::DIM, CELL_BG, false, false);
    }
}

fn wifi_advanced(u: &mut Ui, x: usize, y: usize, w: usize, bottom: usize, l: Option<&crate::wifi::LinkInfo>) {
    let pad = u.pad();
    let gap = pad / 2 + 4;
    let p = pad * 2 / 3;
    let hw = (w - gap) / 2;
    let t = colors::TEXT;
    let ch = pad * 2 + u.small.val() + 6 * u.line_h();
    let iy = u.card(x, y, hw, ch, "ADAPTER", IOS_BLUE);
    let rows = [
        ("Chip", String::from("Qualcomm QCA6174 (built in)"), t),
        ("Driver", String::from("Zarus OS, written in Rust"), t),
        ("Address (MAC)", crate::wifi::mac().map(|m| mac(&m)).unwrap_or_else(|| String::from("-")), t),
        ("Bands", String::from("5 GHz and 2.4 GHz"), t),
        ("Security", String::from("WPA2-Personal, open"), t),
        ("Saved networks", format!("{}", crate::wifi::saved_networks().len()), t),
    ];
    kv_lines(u, x + p, iy, hw - 2 * p, y + ch - iy, &rows);
    // Diagnostics.
    let sx = x + hw + gap;
    let iy = u.card(sx, y, hw, ch, "NETWORK TEST", GREEN);
    let (running, lines) = crate::wifi::test_result();
    let lh = u.line_h();
    if lines.is_empty() && !running {
        u.text(sx + p, iy, &u.fit("Checks the link, address, router, names and internet.", hw - 2 * p, false, false), colors::DIM, CELL_BG, false, false);
    }
    for (k, (ok, text)) in lines.iter().enumerate() {
        let ly = iy + k * lh;
        if ly + lh > y + ch {
            break;
        }
        let ds = u.small.val() / 2;
        aa_round(sx + p, ly + (u.small.val() - ds) / 2, ds, ds, ds / 2, if *ok { GREEN } else { RED }, CELL_BG);
        u.text(sx + p + ds + 8, ly, &u.fit(text, hw - 2 * p - ds - 8, false, false), colors::TEXT, CELL_BG, false, false);
    }
    if running {
        u.card_button(sx, y, hw, "Testing...", colors::DIM, IOS_FILL, 0);
    } else if l.is_some() {
        u.card_button(sx, y, hw, "Run test", accent(), tint(BTN_BLUE), ACT_TEST);
    } else if lines.is_empty() {
        u.text(sx + p, iy + lh, "Join a network to test it.", colors::DIM, CELL_BG, false, false);
    }
    // Address settings of the joined network.
    let y2 = y + ch + gap;
    if let Some(l) = l {
        let o = crate::wifi::options(&l.ssid);
        let h2 = (pad * 2 + u.small.val() + 3 * u.line_h()).min(bottom.saturating_sub(y2));
        let iy = u.card(x, y2, w, h2, "ADDRESS SETTINGS FOR THIS NETWORK", PURPLE);
        let bw = u.button_w("Change DNS");
        u.card_button(x, y2, w, "Change DNS", colors::TEXT, IOS_FILL, ACT_DNS);
        u.card_button(x, y2, w - bw - pad / 3, "Change IP", colors::TEXT, IOS_FILL, ACT_IP);
        let ipv = match o.static_ip {
            Some([a, m, r, d]) => format!("Manual: {}  mask {}  router {}  DNS {}", ip(&a), ip(&m), ip(&r), ip(&d)),
            None => String::from("Automatic (DHCP)"),
        };
        u.kv(x + p, iy, w - 2 * p, "IP address", &ipv, t);
        u.kv(x + p, iy + lh, w - 2 * p, "DNS server", &o.dns.map(|d| ip(&d)).unwrap_or_else(|| String::from("Automatic (from the router)")), t);
        u.text(x + p, iy + 2 * lh, &u.fit("Changes are used the next time you join this network.", w - 2 * p, false, false), colors::DIM, CELL_BG, false, false);
    }
}

// ---- Bluetooth ----

fn bt_matches(kind: &str, f: u8) -> bool {
    match f {
        1 => kind.starts_with("Keyboard") || kind == "Mouse" || kind == "Input device",
        2 => kind == "Audio",
        3 => kind == "Phone" || kind == "Watch",
        _ => true,
    }
}

fn pairable(kind: &str) -> bool {
    kind.starts_with("Keyboard") || kind == "Input device"
}

/// Whether Zarus OS can pair it.
fn pairs(n: &crate::bluetooth::Nearby) -> bool {
    pairable(n.kind) && n.le || is_speaker(n)
}

fn short_addr(a: &[u8; 6]) -> String {
    format!("{:02X}:{:02X}:..:{:02X}", a[5], a[4], a[0])
}

fn bluetooth(d: &mut Desk, u: &mut Ui) {
    let a = u.win;
    let pad = u.pad();
    let (x0, x1) = (a.x + pad, a.x + a.w - pad);
    let bottom = a.y + a.h - pad;
    let mut y = a.y + pad;
    let running = crate::bluetooth::running();
    let dev = crate::bluetooth::device();
    let (_, scan_left) = crate::bluetooth::nearby();
    let status = if !running {
        String::from("The Bluetooth chip wasn't found at start-up")
    } else {
        let mut s = String::from("On");
        match &dev {
            Some(d) if d.connected => s += &format!("    {} connected", d.name),
            Some(d) => s += &format!("    {} not connected", d.name),
            None => s += "    no devices paired",
        }
        for sp in crate::speaker::speakers().iter().filter(|s| s.connected || s.connecting) {
            s += &format!("    {} {}", sp.name, if sp.connected { "connected" } else { "connecting..." });
        }
        if crate::bluetooth::busy_now() {
            s += "    busy";
        }
        s
    };
    let ba = if running { Some("Add device") } else { None };
    let bb = if running && scan_left.is_none() { Some("Scan") } else { None };
    let bw = ba.map_or(0, |t| u.button_w(t)) + bb.map_or(0, |t| u.button_w(t) + pad / 2);
    let dot = if !running { Some(RED) } else if dev.as_ref().is_some_and(|d| d.connected) { Some(GREEN) } else { Some(colors::DIM) };
    let hh = u.header(x0, y, 4, Color(0x14, 0x5A, 0xE6), "Bluetooth", dot, &status, (x1 - x0).saturating_sub(bw + pad));
    let by = y + hh - u.button_h();
    let mut bx = x1 - bw;
    if let Some(t) = ba {
        bx += u.button(bx, by, t, accent(), tint(BTN_BLUE), u.bg, HDR_A) + pad / 2;
    }
    if let Some(t) = bb {
        u.button(bx, by, t, colors::TEXT, IOS_FILL, u.bg, HDR_B);
    }
    y += hh + pad;

    let cw = x1 - x0;
    let lw = (cw * 9 / 25).max(u.bar * 9).min(cw / 2);
    let gap = pad / 2 + 4;
    bt_list_card(d, u, x0, y, lw, bottom - y, dev.as_ref());
    let rx = x0 + lw + gap;
    let rw = x1 - rx;
    let pick = *BT_PICK.lock();
    let (near, _) = crate::bluetooth::nearby();
    if let Some(s) = pick.and_then(|p| crate::speaker::speakers().into_iter().find(|s| s.addr == p)) {
        speaker_card(u, rx, y, rw, bottom, &s);
        return;
    }
    if let Some(n) = pick.and_then(|p| near.iter().find(|n| n.addr == p).cloned()) {
        nearby_cards(u, rx, y, rw, bottom, &n);
        return;
    }
    let tab = TABS[1].load(Ordering::Relaxed) as usize;
    let th = u.segments(rx, y, &BT_TABS, tab, u.bg, TAB);
    let cy = y + th + gap;
    match tab {
        1 => keyboard_tab(u, rx, cy, rw, bottom),
        2 => touchpad_tab(u, rx, cy, rw, bottom, dev.as_ref()),
        3 => bt_advanced(u, rx, cy, rw, bottom),
        _ => match &dev {
            Some(d) => device_tab(u, rx, cy, rw, bottom, d),
            None => {
                let h = u.line_h() * 4 + pad * 2;
                let iy = u.card(rx, cy, rw, h, "NO DEVICES YET", IOS_BLUE);
                for (k, l) in [
                    "Put the keyboard in pairing mode, then tap Add device.",
                    "For a speaker, tap Scan, pick it in the list and tap Pair.",
                    "Once paired, it reconnects by itself after a restart.",
                ]
                .iter()
                .enumerate()
                {
                    u.text(rx + pad * 2 / 3, iy + k * u.line_h(), &u.fit(l, rw - pad * 4 / 3, false, false), colors::TEXT, CELL_BG, false, false);
                }
            }
        },
    }
}

fn bt_list_card(d: &mut Desk, u: &mut Ui, x: usize, y: usize, w: usize, h: usize, dev: Option<&crate::bluetooth::PairedDevice>) {
    let pad = u.pad();
    aa_round(x, y, w, h, u.bar / 3, CELL_BG, u.bg);
    let ix = x + pad * 2 / 3;
    let iw = w - pad * 4 / 3;
    let bottom = y + h - pad / 2;
    let mut yy = y + pad * 2 / 3;
    u.text(ix, yy, "My devices", colors::TEXT, CELL_BG, true, true);
    yy += u.big.val() + pad / 2;
    let rh = u.small.val() * 2 + u.bar / 3;
    let icon = rh - u.bar / 5;
    let pick = *BT_PICK.lock();
    let mut rows: Vec<Option<[u8; 6]>> = Vec::new();
    match dev {
        Some(d) => {
            let picked = pick.is_none();
            let row_bg = if picked { tint(PICKED) } else { CELL_BG };
            if picked {
                aa_round(x + pad / 4, yy, w - pad / 2, rh, u.bar / 5, tint(PICKED), CELL_BG);
            }
            u.device_icon(ix, yy + (rh - icon) / 2, icon, "Keyboard", colors::TEXT, row_bg);
            let nx = ix + icon + pad / 2;
            let st = if d.connected { "Connected" } else if crate::bluetooth::held() { "Disconnected" } else { "Not connected" };
            let sw = u.width(st, false, true);
            let ty = yy + (rh - 2 * u.small.val() - 4) / 2;
            u.text(nx, ty, &u.fit(&d.name, (ix + iw).saturating_sub(nx + sw + pad / 2), false, true), colors::TEXT, row_bg, false, true);
            u.text(ix + iw - sw, ty, st, if d.connected { GREEN } else { colors::DIM }, row_bg, false, true);
            let mut sub = String::from(if d.touchpad { "Keyboard + touchpad" } else { "Keyboard" });
            if let Some(b) = d.battery {
                sub += &format!("    battery {b}%");
            }
            u.text(nx, ty + u.small.val() + 4, &u.fit(&sub, (ix + iw).saturating_sub(nx), false, false), colors::DIM, row_bg, false, false);
            u.hit(x, yy, w, rh, ROW);
            rows.push(None);
            yy += rh + 2;
        }
        None => {
            u.text(ix, yy, "No keyboard paired yet.", colors::DIM, CELL_BG, false, false);
            rows.push(None); // row 0 is always the keyboard's
            yy += u.line_h();
        }
    }
    let speakers = crate::speaker::speakers();
    for s in &speakers {
        let picked = pick == Some(s.addr);
        let row_bg = if picked { tint(PICKED) } else { CELL_BG };
        if picked {
            aa_round(x + pad / 4, yy, w - pad / 2, rh, u.bar / 5, tint(PICKED), CELL_BG);
        }
        u.device_icon(ix, yy + (rh - icon) / 2, icon, "Audio", colors::TEXT, row_bg);
        let nx = ix + icon + pad / 2;
        let st = speaker_state(s);
        let sw = u.width(st, false, true);
        let ty = yy + (rh - 2 * u.small.val() - 4) / 2;
        u.text(nx, ty, &u.fit(&s.name, (ix + iw).saturating_sub(nx + sw + pad / 2), false, true), colors::TEXT, row_bg, false, true);
        u.text(ix + iw - sw, ty, st, if s.connected { GREEN } else { colors::DIM }, row_bg, false, true);
        u.text(nx, ty + u.small.val() + 4, "Speaker or headphones", colors::DIM, row_bg, false, false);
        u.hit(x, yy, w, rh, ROW + rows.len() as u16);
        rows.push(Some(s.addr));
        yy += rh + 2;
    }
    yy += pad / 3;
    framebuffer::with_console(|c| c.fill_rect(ix, yy, iw, 1, Color(0x3A, 0x3E, 0x4A)));
    yy += pad / 2;
    let (near, left) = crate::bluetooth::nearby();
    u.text(ix, yy, "Nearby devices", colors::TEXT, CELL_BG, true, true);
    let st = match left {
        Some(s) => format!("Searching...  {s} s left"),
        None if near.is_empty() => String::from("Tap Scan to look"),
        None => format!("{} found", near.len()),
    };
    let stw = u.width(&st, false, false);
    u.text(ix + iw - stw, yy + u.big.val() - u.small.val(), &st, if left.is_some() { accent() } else { colors::DIM }, CELL_BG, false, false);
    yy += u.big.val() + pad / 2;
    let f = FILTERS[1].load(Ordering::Relaxed);
    u.chips(ix, yy, &BT_FILTERS, f as usize, FILTER);
    yy += u.small.val() + u.bar / 4 + pad / 2;
    // What can be paired comes first, devices without a name last; the strongest first in each.
    let mut list: Vec<&crate::bluetooth::Nearby> = near.iter().filter(|n| bt_matches(n.kind, f) && !speakers.iter().any(|s| s.addr == n.addr)).collect();
    list.sort_by_key(|n| match () {
        _ if pairs(n) => 0,
        _ if pairable(n.kind) || n.kind == "Mouse" => 1,
        _ if !n.name.is_empty() => 2,
        _ => 3,
    });
    let looks = list.iter().fold(format!("{pick:?}"), |t, n| t + &format!("{} {:?} {} {};", n.name, n.addr, n.kind, n.rssi));
    let scan = left.is_some();
    let sh = heard(d, u, x, yy, w, bottom, list.len(), rh + 2, format!("bt {f} {scan}"), looks);
    let riw = iw.min((x + pad / 4 + sh.w + 2).saturating_sub(ix + pad * 5 / 12));
    yy -= sh.frac;
    let first = rows.len();
    for (k, n) in list.iter().enumerate().skip(sh.first).take(sh.count) {
        let picked = pick == Some(n.addr);
        let row_bg = if picked { tint(PICKED) } else { CELL_BG };
        if picked {
            aa_round(x + pad / 4, yy, sh.w, rh, u.bar / 5, tint(PICKED), CELL_BG);
        }
        let usable = pairable(n.kind) || n.kind == "Mouse" || is_speaker(n);
        u.device_icon(ix, yy + (rh - icon) / 2, icon, n.kind, if usable { colors::TEXT } else { colors::DIM }, row_bg);
        let nx = ix + icon + pad / 2;
        let dbm = format!("{} dBm", n.rssi);
        let dw = u.width(&dbm, false, false);
        let bars_w = u.small.val();
        let ty = yy + (rh - 2 * u.small.val() - 4) / 2;
        let name = if n.name.is_empty() { String::from("(no name)") } else { n.name.clone() };
        u.text(nx, ty, &u.fit(&name, (ix + riw).saturating_sub(nx + dw + bars_w + pad), false, true), colors::TEXT, row_bg, false, true);
        u.bars(ix + riw - dw - bars_w - pad / 3, ty, u.small.val(), signal_bars(n.rssi), colors::TEXT, row_bg);
        u.text(ix + riw - dw, ty, &dbm, colors::DIM, row_bg, false, false);
        let sub = format!("{}    {}    {}", n.kind, if n.le { "LE" } else { "classic" }, short_addr(&n.addr));
        u.text(nx, ty + u.small.val() + 4, &u.fit(&sub, (ix + riw).saturating_sub(nx), false, false), colors::DIM, row_bg, false, false);
        if first + k < ROWS {
            u.hit(x + pad / 4, yy, sh.w, rh, ROW + (first + k) as u16);
        }
        yy += rh + 2;
    }
    d.app_hits.append(&mut u.hits);
    sl::end(d);
    rows.extend(list.iter().take(ROWS - first).map(|n| Some(n.addr)));
    tell_rows(Rows::Bluetooth, &rows);
}

fn device_tab(u: &mut Ui, x: usize, y: usize, w: usize, bottom: usize, d: &crate::bluetooth::PairedDevice) {
    let pad = u.pad();
    let gap = pad / 2 + 4;
    let (ch, ah) = grid(u, y, bottom, 6);
    let hw = (w - gap) / 2;
    let p = pad * 2 / 3;
    let t = colors::TEXT;
    let unknown = || String::from("not read yet");
    let iy = u.card(x, y, hw, ch, "DEVICE", IOS_BLUE);
    let model = match (d.maker.is_empty(), d.model.is_empty()) {
        (true, true) => unknown(),
        (false, true) => d.maker.clone(),
        (true, false) => d.model.clone(),
        (false, false) => format!("{} {}", d.maker, d.model),
    };
    let rows = [
        ("Name", d.name.clone(), t),
        ("Type", String::from(if d.touchpad { "Keyboard + touchpad" } else { "Keyboard" }), t),
        ("Maker / model", model, t),
        ("Firmware", if d.firmware.is_empty() { unknown() } else { d.firmware.clone() }, t),
        ("Address", d.addr.clone(), t),
        ("Address type", String::from(d.addr_kind), t),
    ];
    kv_lines(u, x + p, iy, hw - 2 * p, y + ch - iy, &rows);
    // Battery and signal.
    let sx = x + hw + gap;
    let iy = u.card(sx, y, hw, ch, "BATTERY & SIGNAL", GREEN);
    match d.battery {
        Some(b) => {
            let big = format!("{b}%");
            u.text(sx + p, iy, &big, colors::TEXT, CELL_BG, true, true);
            let bh = (u.bar / 6).max(6);
            let by = iy + u.big.val() + pad / 3;
            let bw = hw - 2 * p;
            aa_round(sx + p, by, bw, bh, bh / 2, IOS_FILL, CELL_BG);
            aa_round(sx + p, by, (bw * b as usize / 100).max(bh), bh, bh / 2, if b <= 20 { RED } else { GREEN }, IOS_FILL);
        }
        None => u.text(sx + p, iy, if d.connected { "Battery: reading..." } else { "Battery: connect to read" }, colors::DIM, CELL_BG, true, false),
    }
    let gy = iy + u.big.val() + pad;
    let gh = (y + ch).saturating_sub(gy + u.line_h() + p / 2);
    let vals: Vec<u32> = d.rssi_hist.iter().map(|&v| (v as i32 + 100).clamp(0, 70) as u32).collect();
    if gh > 8 {
        u.graph(sx + p, gy, hw - 2 * p, gh, &vals, 70, TEAL);
    }
    let sig = match d.rssi {
        Some(r) => format!("Signal {r} dBm    {}", signal_word(r)),
        None => String::from("Signal: not connected"),
    };
    u.text(sx + p, y + ch - p / 2 - u.small.val(), &sig, colors::DIM, CELL_BG, false, false);
    // Connection.
    let y2 = y + ch + gap;
    let iy = u.card(x, y2, hw, ch, "CONNECTION", PURPLE);
    let status = if d.connected { format!("Connected {}", duration(d.connected_ms)) } else if crate::bluetooth::held() { String::from("Disconnected by you") } else { String::from("Waiting for it to wake up") };
    let rows = [
        ("Status", status, if d.connected { GREEN } else { t }),
        ("Last key pressed", d.last_key_ago_ms.map(|ms| format!("{} ago", duration(ms))).unwrap_or_else(|| String::from("-")), t),
        ("Reports", format!("{} keys    {} touchpad", thousands(d.key_reports), thousands(d.pointer_reports)), t),
        ("Interval / latency", if d.interval_us > 0 { format!("{}.{} ms / {}", d.interval_us / 1000, d.interval_us % 1000 / 100, d.latency) } else { String::from("-") }, t),
        ("Link timeout", if d.timeout_ms > 0 { format!("{} ms", d.timeout_ms) } else { String::from("-") }, t),
        ("Kind", String::from("Bluetooth Low Energy"), t),
        ("Reconnects", String::from(if d.auto { "by itself" } else { "only when you connect" }), t),
    ];
    kv_lines(u, x + p, iy, hw - 2 * p, y2 + ch - iy, &rows);
    let iy = u.card(sx, y2, hw, ch, "SECURITY", ORANGE);
    let rows = [
        ("Encryption", if d.connected { format!("AES-CCM, {}-bit key", d.key_bits) } else { format!("{}-bit key saved", d.key_bits) }, if d.connected { GREEN } else { t }),
        ("Pairing", String::from("Bonded (keys saved)"), t),
        ("Pairing method", String::from("LE legacy (Just Works)"), t),
        ("Privacy address", String::from(if d.addr_kind.starts_with("private") { "resolved with its key" } else { "not used" }), t),
        ("Allowed to", String::from(if d.touchpad { "type, move the pointer" } else { "type" }), t),
        ("Saved in", String::from("BTKEYS.BIN on the system disk"), t),
    ];
    kv_lines(u, sx + p, iy, hw - 2 * p, y2 + ch - iy, &rows);
    // This device: a row of controls.
    let by = bottom.saturating_sub(ah);
    if by < y2 + ch {
        return;
    }
    let mut bx = x;
    u.text(bx, by + (u.button_h() - u.small.val()) / 2, "Connect automatically", colors::TEXT, u.bg, false, false);
    bx += u.width("Connect automatically", false, false) + pad / 3;
    bx += u.switch(bx, by + (u.button_h() - u.small.val() - 8) / 2, d.auto, u.bg, ACT_AUTO) + pad / 2;
    let fw = u.button_w("Forget device");
    let conn_label = if d.connected { "Disconnect" } else { "Connect" };
    for (label, code) in [(conn_label, ACT_CONNECT), ("Rename", ACT_RENAME), ("Copy details", ACT_COPY)] {
        if bx + u.button_w(label) + fw + pad / 3 > x + w {
            break;
        }
        bx += u.button(bx, by, label, colors::TEXT, IOS_FILL, u.bg, code) + pad / 3;
    }
    u.button(x + w - fw, by, "Forget device", RED, BTN_RED, u.bg, ACT_FORGET);
}

/// Sound over classic Bluetooth, which speakers and headphones use.
fn is_speaker(n: &crate::bluetooth::Nearby) -> bool {
    n.kind == "Audio" && !n.le
}

fn speaker_state(s: &crate::speaker::Speaker) -> &'static str {
    if s.connected { "Connected" } else if s.connecting { "Connecting..." } else { "Not connected" }
}

fn speaker_card(u: &mut Ui, x: usize, y: usize, w: usize, bottom: usize, s: &crate::speaker::Speaker) {
    let pad = u.pad();
    let p = pad * 2 / 3;
    let t = colors::TEXT;
    let ch = (pad * 2 + u.small.val() + 6 * u.line_h()).min(bottom.saturating_sub(y));
    let iy = u.card(x, y, w, ch, "SPEAKER", IOS_BLUE);
    let rows = [
        ("Name", s.name.clone(), t),
        ("Status", String::from(speaker_state(s)), if s.connected { GREEN } else { t }),
        ("Sound", String::from(if s.playing { "Playing here" } else if s.connected { "Plays here" } else { "Plays on this Surface" }), if s.connected { GREEN } else { t }),
        ("Takes", if s.takes.is_empty() { String::from("-") } else { s.takes.clone() }, t),
        ("Address", addr_text(&s.addr), t),
    ];
    kv_lines(u, x + p, iy, w - 2 * p, y + ch - iy - u.button_h() - p, &rows);
    let by = y + ch - p - u.button_h();
    let mut bx = x + p;
    if s.connected || s.connecting {
        bx += u.button(bx, by, "Disconnect", colors::TEXT, IOS_FILL, CELL_BG, ACT_CONNECT) + pad / 3;
    } else {
        bx += u.button(bx, by, "Connect", accent(), tint(BTN_BLUE), CELL_BG, ACT_CONNECT) + pad / 3;
    }
    u.button(bx, by, "Forget", RED, IOS_FILL, CELL_BG, ACT_FORGET);
}

fn addr_text(a: &[u8; 6]) -> String {
    format!("{:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X}", a[5], a[4], a[3], a[2], a[1], a[0])
}

fn nearby_cards(u: &mut Ui, x: usize, y: usize, w: usize, bottom: usize, n: &crate::bluetooth::Nearby) {
    let pad = u.pad();
    let p = pad * 2 / 3;
    let t = colors::TEXT;
    let ch = (pad * 2 + u.small.val() + 6 * u.line_h()).min(bottom.saturating_sub(y));
    let iy = u.card(x, y, w, ch, "NEARBY DEVICE", IOS_BLUE);
    let speaker = is_speaker(n);
    let usable = pairs(n);
    let rows = [
        ("Name", if n.name.is_empty() { String::from("(it didn't say)") } else { n.name.clone() }, t),
        ("Type", String::from(n.kind), t),
        ("Kind", String::from(if n.le { "Bluetooth Low Energy" } else { "Bluetooth classic" }), t),
        ("Address", addr_text(&n.addr), t),
        ("Signal", format!("{} dBm, {}", n.rssi, signal_word(n.rssi)), t),
        ("Works with Zarus OS", String::from(if usable { "Yes" } else if pairable(n.kind) { "Not yet (classic keyboards)" } else { "Not yet" }), if usable { GREEN } else { ORANGE }),
    ];
    kv_lines(u, x + p, iy, w - 2 * p, y + ch - iy - u.button_h() - p, &rows);
    let by = y + ch - p - u.button_h();
    let mut bx = x + p;
    if usable {
        bx += u.button(bx, by, "Pair", accent(), tint(BTN_BLUE), CELL_BG, ACT_PAIR) + pad / 3;
    }
    u.button(bx, by, "Back to my devices", colors::TEXT, IOS_FILL, CELL_BG, ROW);
    let y2 = y + ch + pad / 2 + 4;
    if y2 + u.line_h() * 3 < bottom {
        let iy = u.card(x, y2, w, (u.line_h() * 3 + pad * 2).min(bottom - y2), "ABOUT PAIRING", ORANGE);
        let tip = if speaker {
            "Put it in pairing mode first (often a long press of its Bluetooth button), then tap Pair. What the Surface plays is then heard there."
        } else if usable { "Put it in pairing mode first (often a long press of a Bluetooth key), then tap Pair." } else { "Zarus OS pairs Low Energy keyboards with touchpads, and speakers. Phones and file sharing come later." };
        u.para(x + p, iy, w - 2 * p, tip, colors::TEXT, 2);
    }
}

/// Choices shown as a row of segments with a label (Keyboard and Touchpad tabs).
fn choice_row(u: &mut Ui, x: usize, y: usize, w: usize, label: &str, names: &[&str], sel: usize, code: u16) -> usize {
    u.text(x, y + u.bar / 8, label, colors::TEXT, CELL_BG, false, false);
    let lw = u.width(label, false, false) + u.pad();
    let sx = x + lw.max(w / 3);
    let h = u.segments(sx, y, names, sel, CELL_BG, code);
    h + u.bar / 4
}

const DELAYS: [u64; 3] = [250, 500, 900];
const RATES_MS: [u64; 3] = [80, 40, 20];
const SPEEDS: [i32; 4] = [60, 100, 150, 220];

/// Key repeat for Settings > Keyboard: the chosen wait and speed, and the first code
/// of the wait's choices (the speed's are 10 after).
pub(super) fn key_repeat() -> (usize, usize, u16) {
    let o = crate::bluetooth::bt_options();
    (DELAYS.iter().position(|&v| v == o.delay_ms).unwrap_or(1), RATES_MS.iter().position(|&v| v == o.every_ms).unwrap_or(1), OPT)
}

fn keyboard_tab(u: &mut Ui, x: usize, y: usize, w: usize, bottom: usize) {
    let pad = u.pad();
    let p = pad * 2 / 3;
    let o = crate::bluetooth::bt_options();
    let seg_h = u.small.val() + u.bar / 2 + u.bar / 4;
    let h = (pad * 2 + u.small.val() + 2 * seg_h + 2 * u.line_h()).min(bottom.saturating_sub(y));
    let iy = u.card(x, y, w, h, "KEY REPEAT", IOS_BLUE);
    let di = DELAYS.iter().position(|&v| v == o.delay_ms).unwrap_or(1);
    let ri = RATES_MS.iter().position(|&v| v == o.every_ms).unwrap_or(1);
    let mut yy = iy;
    yy += choice_row(u, x + p, yy, w - 2 * p, "Wait before repeating", &["Short", "Medium", "Long"], di, OPT);
    yy += choice_row(u, x + p, yy, w - 2 * p, "Repeat speed", &["Slow", "Normal", "Fast"], ri, OPT + 10);
    u.text(x + p, yy, &u.fit("Hold a key to try it. These apply to every keyboard, USB too.", w - 2 * p, false, false), colors::DIM, CELL_BG, false, false);
    let y2 = y + h + pad / 2 + 4;
    if y2 + u.line_h() * 5 < bottom {
        let h2 = (pad * 2 + u.small.val() + 5 * u.line_h() + u.bar / 6).min(bottom - y2);
        let iy = u.card(x, y2, w, h2, "SHORTCUTS", PURPLE);
        let t = colors::TEXT;
        let rows = [
            ("Win or Win+Space", String::from("Spotlight search"), t),
            ("Alt+Tab", String::from("Switch between apps"), t),
            ("Win+D", String::from("Show the desktop"), t),
            ("Ctrl+C / Ctrl+V", String::from("Copy / paste"), t),
            ("Ctrl+Shift+Esc", String::from("Activity Monitor"), t),
        ];
        kv_lines(u, x + p, iy, w - 2 * p, y2 + h2 - iy, &rows);
    }
}

fn touchpad_tab(u: &mut Ui, x: usize, y: usize, w: usize, bottom: usize, d: Option<&crate::bluetooth::PairedDevice>) {
    let pad = u.pad();
    let p = pad * 2 / 3;
    let o = crate::bluetooth::bt_options();
    let seg_h = u.small.val() + u.bar / 2 + u.bar / 4;
    let h = (pad * 2 + u.small.val() + 3 * seg_h + u.line_h()).min(bottom.saturating_sub(y));
    let iy = u.card(x, y, w, h, "POINTER AND TAPS", IOS_BLUE);
    let si = SPEEDS.iter().position(|&v| v == o.speed).unwrap_or(1);
    let mut yy = iy;
    yy += choice_row(u, x + p, yy, w - 2 * p, "Pointer speed", &["Slow", "Normal", "Fast", "Fastest"], si, OPT + 20);
    yy += choice_row(u, x + p, yy, w - 2 * p, "Tap to click", &["On", "Off"], if o.tap { 0 } else { 1 }, OPT + 30);
    yy += choice_row(u, x + p, yy, w - 2 * p, "Scrolling", &["Standard", "Natural"], if o.natural { 1 } else { 0 }, OPT + 40);
    let _ = yy;
    let y2 = y + h + pad / 2 + 4;
    if y2 + u.line_h() * 3 < bottom {
        let h2 = (pad * 2 + u.small.val() + 3 * u.line_h() + u.bar / 6).min(bottom - y2);
        let iy = u.card(x, y2, w, h2, "GESTURES", PURPLE);
        let has = d.is_some_and(|d| d.touchpad);
        let t = colors::TEXT;
        let rows = [
            ("Click on the right half", String::from("Right click (item menus)"), t),
            ("Two fingers up or down", String::from("Scroll"), t),
            ("This touchpad", String::from(if has { "Found" } else { "None paired" }), t),
        ];
        kv_lines(u, x + p, iy, w - 2 * p, y2 + h2 - iy, &rows);
    }
}

fn bt_advanced(u: &mut Ui, x: usize, y: usize, w: usize, bottom: usize) {
    let pad = u.pad();
    let p = pad * 2 / 3;
    let lines = crate::bluetooth::chip_lines();
    let h = (pad * 2 + u.small.val() + (lines.len() + 2) * u.line_h()).min(bottom.saturating_sub(y));
    let iy = u.card(x, y, w, h, "ADAPTER", IOS_BLUE);
    u.kv(x + p, iy, w - 2 * p, "Chip", "Qualcomm QCA6174 (built in, on USB)", colors::TEXT);
    u.kv(x + p, iy + u.line_h(), w - 2 * p, "Driver", "Zarus OS, written in Rust", colors::TEXT);
    for (k, l) in lines.iter().enumerate() {
        u.text(x + p, iy + (k + 2) * u.line_h(), &u.fit(l, w - 2 * p, false, false), colors::DIM, CELL_BG, false, false);
    }
    let y2 = y + h + pad / 2 + 4;
    if y2 + u.line_h() * 4 < bottom {
        let h2 = (pad * 2 + u.small.val() + 4 * u.line_h() + u.bar / 6).min(bottom - y2);
        let iy = u.card(x, y2, w, h2, "WHAT WORKS", GREEN);
        let rows = [
            ("Keyboards and touchpads (Low Energy)", String::from("Yes"), GREEN),
            ("Mice", String::from("USB now, Bluetooth later"), ORANGE),
            ("Headphones and speakers", String::from("Pairing; sound comes next"), ORANGE),
            ("Phones, file sharing", String::from("Not yet"), ORANGE),
        ];
        kv_lines(u, x + p, iy, w - 2 * p, y2 + h2 - iy, &rows);
    }
}

// ---- taps ----

