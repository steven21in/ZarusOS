//! Settings > Firewall, the advanced page from the approved mockups (A, B, C): what a tap on
//! it does, and its Add Rule sheet, which lies over the window. The page itself is drawn by
//! SETTINGS.EXE (apps/settings).
//!
//! The firewall itself lives in `crate::firewall`; `eng` below is the one place that talks
//! to the engine.

use super::*;
use alloc::vec;
use super::codes::fwpage::{DEL, UP, FEED_UPDATE, LOG_CLEAR, BLOCK_NEW, CUT};
pub(super) use super::codes::fwpage::{MODE, PROFILE, OPT, NOTIFY, ADD};


const S_BG: u16 = 760;
const S_CANCEL: u16 = 761;
const S_SAVE: u16 = 762;
const S_ACTION: u16 = 765; // + 0 allow / 1 block
const S_DIR: u16 = 768; // + Dir
const S_PROTO: u16 = 772; // + Proto
const S_EXPIRES: u16 = 776; // + Expiry
const S_FIELD: u16 = 780; // + field (host, port)
const S_APP: u16 = 783; // tap: next app
const S_DEL: u16 = 790;
const S_SHIFT: u16 = 791;
const S_KEY: u16 = 800; // + index into KEYS
// Touch codes, inside `Target::Set` (600..900 is this page's).
pub(super) const FIRST: u16 = 600;
pub(super) const LAST: u16 = 899;

const KEYS: &str = "1234567890qwertyuiopasdfghjklzxcvbnm.-*/:";

const MAX_RULES: usize = 10;
const MAX_ROWS: usize = 20;

const RED: Color = Color(0xFF, 0x5A, 0x50);
const SEG_BG: Color = Color(0x37, 0x39, 0x44);
const SEG_ON: Color = Color(0x5F, 0x62, 0x6E);
const FIELD_BG: Color = Color(0x16, 0x18, 0x20);
const SHEET_C: Color = Color(0x22, 0x24, 0x2E);
const KEY_BG: Color = Color(0x3A, 0x3D, 0x4A);

pub(crate) static TAB_NOW: AtomicU8 = AtomicU8::new(0);

/// The engine, in one place: every call the page makes into `crate::firewall`.
mod eng {
    pub use crate::firewall::*;
}

// ---- the Add Rule sheet ----

#[derive(Clone)]
struct Sheet {
    allow: bool,
    /// Index into `app_choices()` (0 = every app).
    app: usize,
    dir: u8,
    proto: u8,
    expires: u8,
    /// Host / IP / range, and port or port range.
    fields: [Field; 2],
    focus: usize,
    caps: bool,
    error: Option<String>,
}

static SHEET: Mutex<Option<Sheet>> = Mutex::new(None);

pub(super) fn sheet_open() -> bool {
    SHEET.lock().is_some()
}

fn app_choices() -> Vec<String> {
    let mut v = vec![String::from("*")];
    for a in eng::apps() {
        if !v.contains(&a.app) {
            v.push(a.app);
        }
    }
    for a in crate::privacy::apps(crate::privacy::NETWORK) {
        if !v.contains(&a.app) {
            v.push(a.app);
        }
    }
    v
}

fn app_name(a: &str) -> &str {
    if a == "*" { "Every app" } else { crate::desktop::shown_app(a) }
}

/// "443" or "6000-6100" (or empty = any).
fn parse_ports(t: &str) -> Result<Option<(u16, u16)>, String> {
    let t = t.trim();
    if t.is_empty() || t == "any" {
        return Ok(None);
    }
    let bad = || format!("Port \"{t}\": use a number like 443 or a range like 6000-6100");
    let (a, b) = match t.split_once('-') {
        Some((a, b)) => (a.trim().parse::<u16>().map_err(|_| bad())?, b.trim().parse::<u16>().map_err(|_| bad())?),
        None => {
            let p = t.parse::<u16>().map_err(|_| bad())?;
            (p, p)
        }
    };
    if a == 0 || b < a {
        return Err(bad());
    }
    Ok(Some((a, b)))
}

fn save_sheet(s: &Sheet) -> Result<(), String> {
    let host = s.fields[0].trim().to_ascii_lowercase();
    if host.is_empty() {
        return Err(String::from("Type a site, address or range (or * for any address)"));
    }
    if host.contains(' ') {
        return Err(String::from("The host can't contain spaces"));
    }
    let ports = parse_ports(&s.fields[1])?;
    let apps = app_choices();
    let app = apps.get(s.app).cloned().unwrap_or_else(|| String::from("*"));
    let mut r = eng::Rule::new(s.allow, &app, &host, ports);
    r.dir = eng::Dir::ALL[s.dir as usize % 3];
    r.proto = eng::Proto::ALL[s.proto as usize % 3];
    r.expires = match s.expires {
        1 => eng::Expiry::Hour(crate::time::uptime_ms() + 3_600_000),
        2 => eng::Expiry::Restart,
        _ => eng::Expiry::Never,
    };
    eng::add_rule(r);
    Ok(())
}

// ---- drawing helpers ----

fn text(x: usize, y: usize, t: &str, fg: Color, bg: Color, size: RasterHeight, bold: bool) {
    framebuffer::with_console(|c| c.draw_text_sized(x, y, t, fg, bg, size, bold));
}

fn width(t: &str, size: RasterHeight, bold: bool) -> usize {
    framebuffer::text_width(t, size, bold)
}

/// `t` cut with "..." to fit `w` pixels.
fn fit(t: &str, size: RasterHeight, w: usize) -> String {
    if width(t, size, false) <= w {
        return String::from(t);
    }
    let mut s = String::from(t);
    while !s.is_empty() && width(&s, size, false) + width("...", size, false) > w {
        s.pop();
    }
    s.push_str("...");
    s
}

/// A segmented control ending at `x1`; returns its left edge. Each segment taps
/// `code + k`; `colors` (if any) fill the chosen one.
fn segmented(d: &mut Desk, x1: usize, y: usize, h: usize, opts: &[&str], sel: usize, code: u16, colors: Option<&[Color]>, under: Color) -> usize {
    let small = d.small;
    let pad = d.bar / 2;
    let sw = opts.iter().map(|o| width(o, small, true)).max().unwrap_or(0) + 2 * pad;
    let x0 = x1.saturating_sub(sw * opts.len());
    aa_round(x0, y, sw * opts.len(), h, h / 4, SEG_BG, under);
    for (k, o) in opts.iter().enumerate() {
        let sx = x0 + k * sw;
        let bg = if k == sel { colors.and_then(|c| c.get(k).copied()).unwrap_or(SEG_ON) } else { SEG_BG };
        if k == sel {
            aa_round(sx + 3, y + 3, sw - 6, h - 6, h / 5, bg, SEG_BG);
        }
        let tw = width(o, small, true);
        text(sx + (sw - tw) / 2, y + (h - small.val()) / 2, o, colors::TEXT, bg, small, true);
        d.app_hits.push((Rect { x: sx, y, w: sw, h }, Target::Set(code + k as u16)));
    }
    x0
}

// ---- the page ----

/// Settings went to tab `k` of the page (0 and 1 are cards, setpages.rs).
pub(super) fn set_tab(k: u8) {
    TAB_NOW.store(k, Ordering::Relaxed);
    reset_list(sl::FIREWALL);
}

pub(super) fn draw_sheet(d: &mut Desk, dim: bool) {
    let Some(s) = SHEET.lock().clone() else { return };
    let a = d.win;
    // Dim the window; nothing behind the sheet answers taps.
    framebuffer::with_console(|c| {
        if !dim {
            return;
        }
        let mut px = c.grab(a.x, a.y, a.w, a.h);
        for p in px.iter_mut() {
            *p = (*p >> 1) & 0x7F7F7F;
        }
        c.put_part(&px, a.w, a.x, a.y, a.x, a.y, a.x + a.w, a.y + a.h);
    });
    d.app_hits.retain(|(_, t)| matches!(t, Target::WinClose | Target::WinMin | Target::WinZoom | Target::WinDrag | Target::WinResize(_)));
    let (big, small) = (d.big, d.small);
    let pad = d.bar / 2;
    let sw = (a.w * 3 / 5).max(d.bar * 14).min(a.w - 2 * pad);
    let kh = small.val() * 7 / 4;
    // Rows shrink to leave the keys room in a short window.
    let fixed = big.val() + pad * 3 + small.val() + pad / 2 + kh * 4;
    let rh = (small.val() * 2 + small.val() / 2).min(a.h.saturating_sub(pad + fixed) / 7).max(small.val() + 8);
    let sh = (fixed + rh * 7).min(a.h - pad);
    let sx = a.x + (a.w - sw) / 2;
    let sy = a.y + (a.h - sh) / 2;
    let under = Color(0x08, 0x0A, 0x0E);
    aa_round(sx, sy, sw, sh, d.bar / 2, SHEET_C, under);
    // Title row.
    let ty = sy + pad;
    let title = "Add Rule";
    let tw = width(title, big, true);
    text(sx + (sw - tw) / 2, ty, title, colors::TEXT, SHEET_C, big, true);
    text(sx + pad, ty, "Cancel", accent(), SHEET_C, small, false);
    d.app_hits.push((Rect { x: sx, y: sy, w: d.bar * 3, h: big.val() + pad * 2 }, Target::Set(S_CANCEL)));
    let sv = "Save";
    let svw = width(sv, small, true);
    text(sx + sw - pad - svw, ty, sv, accent(), SHEET_C, small, true);
    d.app_hits.push((Rect { x: sx + sw - d.bar * 3, y: sy, w: d.bar * 3, h: big.val() + pad * 2 }, Target::Set(S_SAVE)));
    let mut y = ty + big.val() + pad;
    let segh = rh - pad / 2;
    let x1 = sx + sw - pad / 2;
    let label = |y: usize, t: &str| text(sx + pad, y + (rh - small.val()) / 2, t, colors::TEXT, SHEET_C, small, false);
    label(y, "Action");
    segmented(d, x1, y + pad / 4, segh, &["Allow", "Block"], if s.allow { 0 } else { 1 }, S_ACTION, Some(&[Color(0x3C, 0x8C, 0x5A), Color(0xC8, 0x46, 0x3C)]), SHEET_C);
    y += rh;
    label(y, "Direction");
    segmented(d, x1, y + pad / 4, segh, &["Outgoing", "Incoming", "Both"], s.dir as usize, S_DIR, None, SHEET_C);
    y += rh;
    // App: tap to go through the apps the system knows.
    label(y, "App");
    let fx = sx + sw / 3;
    let fw = sx + sw - pad - fx;
    let apps = app_choices();
    let app = apps.get(s.app).map_or("Every app", |a| app_name(a));
    aa_round(fx, y + pad / 4, fw, segh, segh / 4, FIELD_BG, SHEET_C);
    text(fx + pad / 2, y + (rh - small.val()) / 2, &format!("{app}   (tap for the next app)"), colors::TEXT, FIELD_BG, small, false);
    d.app_hits.push((Rect { x: fx, y, w: fw, h: rh }, Target::Set(S_APP)));
    y += rh;
    for (k, (name, hint)) in [("Host, IP or range", "e.g. ads.example.com, *.example.com, 10.0.0.0/8, *"), ("Port", "any, 443 or 6000-6100")].iter().enumerate() {
        label(y, name);
        let focus = s.focus == k;
        aa_round(fx, y + pad / 4, fw, segh, segh / 4, if focus { Color(0x1C, 0x2A, 0x44) } else { FIELD_BG }, SHEET_C);
        let bg = if focus { Color(0x1C, 0x2A, 0x44) } else { FIELD_BG };
        let v = &s.fields[k];
        if v.is_empty() {
            text(fx + pad / 2, y + (rh - small.val()) / 2, hint, colors::DIM, bg, small, false);
        } else {
            let ty = y + (rh - small.val()) / 2;
            let look = fieldui::Look { size: small, fg: colors::TEXT, bg: Some(bg), caret: focus.then_some((ty, small.val(), 2, accent())) };
            framebuffer::with_console(|c| fieldui::draw(c, (fx + pad / 2, ty), fw - pad, v, false, &look));
        }
        d.app_hits.push((Rect { x: fx, y, w: fw, h: rh }, Target::Set(S_FIELD + k as u16)));
        y += rh;
    }
    label(y, "Protocol");
    segmented(d, x1, y + pad / 4, segh, &["TCP", "UDP", "Any"], s.proto as usize, S_PROTO, None, SHEET_C);
    y += rh;
    label(y, "Expires");
    segmented(d, x1, y + pad / 4, segh, &["Never", "1 hour", "Restart"], s.expires as usize, S_EXPIRES, None, SHEET_C);
    y += rh;
    if let Some(e) = &s.error {
        text(sx + pad, y, &fit(e, small, sw - 2 * pad), RED, SHEET_C, small, false);
    }
    y += small.val() + pad / 2;
    // Keys for typing without a keyboard: 4 rows.
    let rows: [&str; 4] = ["1234567890", "qwertyuiop", "asdfghjkl.", "zxcvbnm-*/:"];
    let kw = (sw - 2 * pad) / 11;
    for (r, row) in rows.iter().enumerate() {
        let ky = y + r * kh;
        if ky + kh > sy + sh {
            break;
        }
        for (i, ch) in row.chars().enumerate() {
            let kx = sx + pad + i * kw;
            aa_round(kx + 2, ky + 2, kw - 4, kh - 4, kh / 5, KEY_BG, SHEET_C);
            let t = String::from(ch);
            let w = width(&t, small, false);
            text(kx + (kw - w) / 2, ky + (kh - small.val()) / 2, &t, colors::TEXT, KEY_BG, small, false);
            let idx = KEYS.find(ch).unwrap_or(0) as u16;
            d.app_hits.push((Rect { x: kx, y: ky, w: kw, h: kh }, Target::Set(S_KEY + idx)));
        }
        if r == 0 {
            let kx = sx + pad + 10 * kw;
            aa_round(kx + 2, ky + 2, kw - 4, kh - 4, kh / 5, KEY_BG, SHEET_C);
            let w = width("Del", small, false);
            text(kx + (kw - w) / 2, ky + (kh - small.val()) / 2, "Del", colors::TEXT, KEY_BG, small, false);
            d.app_hits.push((Rect { x: kx, y: ky, w: kw, h: kh }, Target::Set(S_DEL)));
        }
    }
    // Last: the first area under a finger takes it (this one was first, and swallowed
    // every button of the sheet).
    d.app_hits.push((a, Target::Set(S_BG)));
}

/// A text box for a site, an address or ports.
fn rule_box() -> Field {
    Field::new(80).wordless().allow(|_, c| Some(c.to_ascii_lowercase()).filter(char::is_ascii_graphic))
}

fn type_char(s: &mut Sheet, ch: Option<char>) {
    s.error = None;
    let f = &mut s.fields[s.focus];
    match ch {
        Some(c) => f.insert(c),
        None => f.back(),
    }
}

// ---- taps and keys ----

/// A tap with a code in FIRST..=LAST.
pub(super) fn tap(d: &mut Desk, code: u16) {
    match code {
        c if (MODE..MODE + 3).contains(&c) => eng::set_mode(eng::Mode::ALL[(c - MODE) as usize]),
        c if (PROFILE..PROFILE + 2).contains(&c) => {
            let net = eng::profile().0;
            eng::set_profile(&net, if c == PROFILE { eng::Profile::Trusted } else { eng::Profile::Public });
        }
        c if (OPT..OPT + 5).contains(&c) => {
            let o = eng::Opt::ALL[(c - OPT) as usize];
            eng::set_option(o, !eng::option(o));
        }
        NOTIFY => eng::set_notify(!eng::notify_on()),
        ADD => {
            *SHEET.lock() = Some(Sheet { allow: false, app: 0, dir: 0, proto: 2, expires: 0, fields: [rule_box(), rule_box()], focus: 0, caps: false, error: None });
        }
        c if (DEL..DEL + MAX_RULES as u16).contains(&c) => {
            let _ = eng::remove_rule((c - DEL) as usize);
        }
        c if (UP + 1..UP + MAX_RULES as u16).contains(&c) => {
            let k = (c - UP) as usize;
            let _ = eng::move_rule(k, k - 1);
        }
        // Progress and the outcome show under THREAT LISTS (net::lists_status).
        FEED_UPDATE => {
            let _ = eng::update_now();
        }
        LOG_CLEAR => eng::clear_log(),
        // The panic button: no new connections (open ones are cut); again = off.
        BLOCK_NEW => eng::block_new_all(!eng::blocking_new()),
        c if (CUT..CUT + MAX_ROWS as u16).contains(&c) => {
            if let Some(conn) = eng::connections().get((c - CUT) as usize) {
                let _ = eng::cut(conn.id);
            }
        }
        c if (S_BG..=LAST).contains(&c) => {
            let typing = c == S_DEL || (S_KEY..S_KEY + KEYS.len() as u16).contains(&c) || (S_FIELD..S_FIELD + 2).contains(&c) || c == S_APP || (S_ACTION..S_ACTION + 2).contains(&c) || (S_DIR..S_EXPIRES + 3).contains(&c);
            sheet_tap(c);
            if typing && SHEET.lock().is_some() {
                draw_sheet(d, false);
                let a = d.win;
                framebuffer::with_console(|c| c.show_rect(a.x, a.y, a.w, a.h));
                return;
            }
        }
        _ => {}
    }
    super::draw(d);
}

/// Is `code` a key of the Add Rule sheet's?
pub(super) fn of_sheet(code: u16) -> bool {
    (S_BG..=LAST).contains(&code)
}

fn sheet_tap(code: u16) {
    let mut g = SHEET.lock();
    let Some(s) = g.as_mut() else { return };
    match code {
        S_CANCEL => *g = None,
        S_SAVE => match save_sheet(s) {
            Ok(()) => *g = None,
            Err(e) => s.error = Some(e),
        },
        S_ACTION => s.allow = true,
        c if c == S_ACTION + 1 => s.allow = false,
        c if (S_DIR..S_DIR + 3).contains(&c) => s.dir = (c - S_DIR) as u8,
        c if (S_PROTO..S_PROTO + 3).contains(&c) => s.proto = (c - S_PROTO) as u8,
        c if (S_EXPIRES..S_EXPIRES + 3).contains(&c) => s.expires = (c - S_EXPIRES) as u8,
        c if (S_FIELD..S_FIELD + 2).contains(&c) => s.focus = (c - S_FIELD) as usize,
        S_APP => s.app = (s.app + 1) % app_choices().len().max(1),
        S_DEL => type_char(s, None),
        S_SHIFT => s.caps = !s.caps,
        c if (S_KEY..S_KEY + KEYS.len() as u16).contains(&c) => {
            let ch = KEYS.as_bytes()[(c - S_KEY) as usize] as char;
            type_char(s, Some(ch));
        }
        _ => {}
    }
}

/// A key from a physical keyboard while the Add Rule sheet is open.
pub(super) fn key(key: crate::xhci::Key) -> bool {
    use crate::xhci::Key;
    let code = {
        let mut g = SHEET.lock();
        let Some(s) = g.as_mut() else { return false };
        match key {
            Key::Tab | Key::Down | Key::Up => {
                s.focus = (s.focus + 1) % 2;
                None
            }
            Key::Enter => Some(S_SAVE),
            Key::Escape => Some(S_CANCEL),
            _ => {
                if fieldui::press(&mut s.fields[s.focus], key) {
                    s.error = None;
                }
                None
            }
        }
    };
    // Drawing takes the desktop: not on the keyboard's thread.
    let _ = crate::sched::spawn(move || {
        let mut g = DESK.lock();
        if let Some(d) = g.as_mut().filter(|_| view() == View::Settings) {
            match code {
                Some(c) => tap(d, c),
                // Typing: only the sheet again (fast; the dimmed page stays).
                None => {
                    draw_sheet(d, false);
                    let a = d.win;
                    framebuffer::with_console(|c| c.show_rect(a.x, a.y, a.w, a.h));
                }
            }
        }
    });
    true
}
