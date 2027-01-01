//! Settings > Wi-Fi: the password sheet for a secured network (instead of the Terminal).
//! The same sheet types other short texts for the Wi-Fi and Bluetooth windows: a hidden
//! network's name, a search, a manual address, a DNS server, a keyboard's new name.
//!
//! Typing comes from the sheet's own keys or a physical keyboard (and Paste). Join hands
//! the password to the Wi-Fi driver, which keeps only the derived key; the Wi-Fi page
//! then shows each step of connecting.

use super::*;

pub(super) const FIRST: u16 = 900;
pub(super) const LAST: u16 = 999;
const BG: u16 = 900;
const CANCEL: u16 = 901;
const JOIN: u16 = 902;
const SHOW: u16 = 903;
const SHIFT: u16 = 904;
const SYMS: u16 = 905;
const DEL: u16 = 906;
const SPACE: u16 = 907;
const KEYCODE: u16 = 910; // + index into ALL

const LETTER_ROWS: [&str; 4] = ["1234567890", "qwertyuiop", "asdfghjkl", "zxcvbnm"];
const SYMBOL_ROWS: [&str; 4] = ["1234567890", "-/:;()$&@\"", ".,?!'[]{}#", "%^*+=_\\|~<>"];
const ALL: &str = "1234567890qwertyuiopasdfghjklzxcvbnm-/:;()$&@\".,?!'[]{}#%^*+=_\\|~<>";

/// What the typed text is for.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(in super::super) enum Purpose {
    Password,
    Hidden,
    Search,
    Address,
    Dns,
    Rename,
    /// The lock screen's message.
    LockMessage,
    /// A new album's name in the Gallery, and its search.
    Album,
    Photos,
    /// The Gallery's private album: its password; a new one, and that once more.
    PrivateOpen,
    PrivateNew,
    PrivateAgain,
}

impl Purpose {
    /// Is the text a password (shown as dots, taken as it is)?
    fn secret(self) -> bool {
        matches!(self, Purpose::Password | Purpose::PrivateOpen | Purpose::PrivateNew | Purpose::PrivateAgain)
    }
}

#[derive(Clone)]
struct Pw {
    purpose: Purpose,
    ssid: String,
    text: Field,
    show: bool,
    caps: bool,
    syms: bool,
    error: Option<String>,
}

static PW: Mutex<Option<Pw>> = Mutex::new(None);

pub(super) fn open() -> bool {
    PW.lock().is_some()
}

pub(super) fn start(ssid: &str) {
    *PW.lock() = Some(Pw { purpose: Purpose::Password, ssid: String::from(ssid), text: Field::new(63).allow(typed).secret(), show: false, caps: false, syms: false, error: None });
}

/// Open the sheet for `purpose` about `ctx` (a network's name), starting with `text`.
pub(in super::super) fn start_text(purpose: Purpose, ctx: &str, text: &str) {
    let mut f = Field::new(if purpose == Purpose::Address { 70 } else { 63 }).allow(typed).wordless();
    if purpose.secret() {
        f = f.secret();
    }
    f.set(text);
    *PW.lock() = Some(Pw { purpose, ssid: String::from(ctx), text: f, show: !purpose.secret(), caps: false, syms: purpose == Purpose::Address || purpose == Purpose::Dns, error: None });
}

/// Only letters every network and device takes.
fn typed(_: &str, c: char) -> Option<char> {
    Some(c).filter(|c| (' '..='~').contains(c))
}

pub(super) fn set_error(why: String) {
    if let Some(s) = PW.lock().as_mut() {
        s.error = Some(why);
    }
}

/// (title, line under it, placeholder, hint, button).
fn words(s: &Pw) -> (&'static str, String, &'static str, &'static str, &'static str) {
    match s.purpose {
        Purpose::Password => ("Enter Password", format!("for \"{}\"", s.ssid), "Password", "A Wi-Fi password has 8 to 63 characters.", "Join"),
        Purpose::Hidden => ("Other Network", String::from("A network that doesn't show its name"), "Network name", "Type the name exactly, capitals included.", "Next"),
        Purpose::Search => ("Search Networks", String::from("Shows the networks whose name has this text"), "Name", "Leave it empty to see every network.", "Done"),
        Purpose::Address => ("IP Settings", format!("for \"{}\"", s.ssid), "auto", "auto, or: address  mask  router  DNS (spaces between)", "Save"),
        Purpose::Dns => ("DNS Server", format!("for \"{}\"", s.ssid), "auto", "auto, or a server like 1.1.1.1", "Save"),
        Purpose::Rename => ("Rename", format!("now \"{}\"", s.ssid), "Name", "Leave it empty to use the device's own name.", "Save"),
        Purpose::LockMessage => ("Lock Screen Message", String::from("Anyone who picks up the Surface can read it"), "If found, call...", "Leave it empty for no message.", "Save"),
        Purpose::Album => ("New Album", String::from("A folder for photos, in Pictures"), "Name", "Holiday, Family, Work...", "Create"),
        Purpose::Photos => ("Search Photos", String::from("By name, album, date or kind"), "Search", "july 2025, sunday, video, screenshot, holiday", "Search"),
        Purpose::PrivateOpen => ("Private Album", s.ssid.clone(), "Password", "The private album's own password.", "Open"),
        Purpose::PrivateNew => ("Choose a Password", String::from("For the private album. If you forget it, its photos are lost."), "Password", "At least 8 characters. A few words are good.", "Next"),
        Purpose::PrivateAgain => ("Type It Again", String::from("Without this password nobody can open the photos, not even you."), "Password", "The same password once more.", "Save"),
    }
}

fn ready(s: &Pw) -> bool {
    match s.purpose {
        Purpose::Password | Purpose::PrivateNew => s.text.len() >= 8,
        Purpose::PrivateOpen | Purpose::PrivateAgain => !s.text.is_empty(),
        Purpose::Hidden | Purpose::Address | Purpose::Dns | Purpose::Album => !s.text.trim().is_empty(),
        Purpose::Search | Purpose::Rename | Purpose::LockMessage | Purpose::Photos => true,
    }
}

/// Draw the window under the sheet again.
fn redraw_under(d: &mut Desk) {
    if view() == View::Gallery {
        super::super::galleryapp::draw_under(d);
    } else {
        super::draw(d);
    }
}

pub(super) fn close() {
    if let Some(mut p) = PW.lock().take() {
        // Don't leave the password lying in freed memory.
        p.text.wipe();
    }
}

pub(super) fn draw(d: &mut Desk) {
    let a = d.win;
    framebuffer::with_console(|c| {
        let mut px = c.grab(a.x, a.y, a.w, a.h);
        for p in px.iter_mut() {
            *p = (*p >> 1) & 0x7F7F7F;
        }
        c.put_part(&px, a.w, a.x, a.y, a.x, a.y, a.x + a.w, a.y + a.h);
    });
    sheet(d);
}

/// The sheet alone, over the window already dimmed: a letter was typed. (Drawing the
/// window under it for every letter held the keyboard up, so letters came twice.)
fn retype(d: &mut Desk) {
    if !open() {
        return redraw_under(d);
    }
    let was = framebuffer::with_console(|c| c.set_hidden(true)).unwrap_or(false);
    let r = sheet(d);
    framebuffer::with_console(|c| {
        c.set_hidden(was);
        if let Some(r) = r {
            c.show_rect(r.x, r.y, r.w, r.h);
        }
    });
}

fn sheet(d: &mut Desk) -> Option<Rect> {
    let s = PW.lock().clone()?;
    let a = d.win;
    d.app_hits.retain(|(_, t)| matches!(t, Target::WinClose | Target::WinMin | Target::WinZoom | Target::WinDrag | Target::WinResize(_)));
    let (big, small) = (d.big, d.small);
    let m = d.bar / 2;
    let gap = (d.bar / 10).max(3);
    let kh = d.bar * 4 / 5;
    let fh = d.bar;
    let w = (d.bar * 14).min(a.w.saturating_sub(d.bar));
    let h = (m + big.val() + m + small.val() + m / 2 + fh + m / 2 + small.val() + m / 2 + 5 * (kh + gap) + m).min(a.h.saturating_sub(d.bar / 4));
    let r = Rect { x: a.x + (a.w - w) / 2, y: a.y + (a.h - h) / 2, w, h };
    aa_round(r.x, r.y, r.w, r.h, d.bar / 3, SHEET_BG, Color(0x0A, 0x0C, 0x10));
    let mut hits: Vec<(Rect, Target)> = Vec::new();
    // Top row: Cancel, title, Join (iOS style).
    let mut y = r.y + m;
    let ok = ready(&s);
    let (title, sub, placeholder, hint0, button) = words(&s);
    let secret = s.purpose.secret();
    framebuffer::with_console(|c| {
        c.draw_text_sized(r.x + m, y, "Cancel", accent(), SHEET_BG, big, false);
        let tw = framebuffer::text_width(title, big, true);
        c.draw_text_sized(r.x + (r.w - tw) / 2, y, title, colors::TEXT, SHEET_BG, big, true);
        let jw = framebuffer::text_width(button, big, true);
        c.draw_text_sized(r.x + r.w - m - jw, y, button, if ok { accent() } else { colors::DIM }, SHEET_BG, big, true);
    });
    let cw = framebuffer::text_width("Cancel", big, false);
    hits.push((Rect { x: r.x, y: r.y, w: cw + 2 * m, h: big.val() + 2 * m }, Target::Set(CANCEL)));
    let jw = framebuffer::text_width(button, big, true);
    hits.push((Rect { x: r.x + r.w - jw - 2 * m, y: r.y, w: jw + 2 * m, h: big.val() + 2 * m }, Target::Set(JOIN)));
    y += big.val() + m;
    let sw = framebuffer::text_width(&sub, small, false);
    framebuffer::with_console(|c| c.draw_text_sized(r.x + r.w.saturating_sub(sw) / 2, y, &sub, colors::DIM, SHEET_BG, small, false));
    y += small.val() + m / 2;
    // The field, with Show / Hide.
    let (fx, fw) = (r.x + m, r.w - 2 * m);
    aa_round(fx, y, fw, fh, fh / 5, FIELD, SHEET_BG);
    let toggle_t = if !secret { "" } else if s.show { "Hide" } else { "Show" };
    let tw = framebuffer::text_width(toggle_t, small, false);
    let room = fw.saturating_sub(tw + 2 * m);
    let look = fieldui::Look { size: small, fg: colors::TEXT, bg: Some(FIELD), caret: Some((y + fh / 5, fh * 3 / 5, 2, accent())) };
    framebuffer::with_console(|c| {
        let ty = y + (fh - small.val()) / 2;
        if s.text.is_empty() {
            c.draw_text_sized(fx + m / 2, ty, &super::super::explorer_fit(placeholder, small, room), colors::DIM, FIELD, small, false);
        } else {
            fieldui::draw(c, (fx + m / 2, ty), room, &s.text, secret && !s.show, &look);
        }
        c.draw_text_sized(fx + fw - m / 2 - tw, ty, toggle_t, accent(), FIELD, small, false);
    });
    if secret {
        hits.push((Rect { x: fx + fw - tw - m, y, w: tw + m, h: fh }, Target::Set(SHOW)));
    }
    y += fh + m / 2;
    let hint = s.error.as_deref().unwrap_or(hint0);
    framebuffer::with_console(|c| c.draw_text_sized(r.x + m, y, hint, if s.error.is_some() { IOS_RED } else { colors::DIM }, SHEET_BG, small, false));
    y += small.val() + m / 2;
    // Keys.
    let kw = (fw - 9 * gap) / 10;
    for row in if s.syms { SYMBOL_ROWS } else { LETTER_ROWS } {
        let n = row.chars().count();
        let x0 = r.x + (r.w - (n * kw + (n - 1) * gap)) / 2;
        for (k, ch) in row.chars().enumerate() {
            let kx = x0 + k * (kw + gap);
            aa_round(kx, y, kw, kh, kh / 5, KEY, SHEET_BG);
            let t: String = if s.caps { ch.to_uppercase().collect() } else { String::from(ch) };
            let tw = framebuffer::text_width(&t, small, false);
            framebuffer::with_console(|c| c.draw_text_sized(kx + (kw - tw) / 2, y + (kh - small.val()) / 2, &t, colors::TEXT, KEY, small, false));
            hits.push((Rect { x: kx, y, w: kw, h: kh }, Target::Set(KEYCODE + ALL.find(ch).unwrap_or(0) as u16)));
        }
        y += kh + gap;
    }
    // Bottom row: shift, 123 / ABC, space, delete.
    let row = [("shift", SHIFT, 2), (if s.syms { "ABC" } else { "#+=" }, SYMS, 2), ("space", SPACE, 4), ("delete", DEL, 2)];
    let total = row.iter().map(|r| r.2).sum::<usize>() * kw + (row.iter().map(|r| r.2).sum::<usize>() - 1) * gap;
    let mut x = r.x + (r.w - total) / 2;
    for (t, code, units) in row {
        let bw = units * kw + (units - 1) * gap;
        let bg = if (code == SHIFT && s.caps) || (code == SYMS && s.syms) { accent() } else { KEY };
        aa_round(x, y, bw, kh, kh / 5, bg, SHEET_BG);
        let tw = framebuffer::text_width(t, small, false);
        framebuffer::with_console(|c| c.draw_text_sized(x + (bw - tw) / 2, y + (kh - small.val()) / 2, t, colors::TEXT, bg, small, false));
        hits.push((Rect { x, y, w: bw, h: kh }, Target::Set(code)));
        x += bw + gap;
    }
    // Card hits first; the dimmed area only catches what misses them.
    d.app_hits.extend(hits);
    d.app_hits.push((a, Target::Set(BG)));
    Some(r)
}

fn type_char(s: &mut Pw, ch: Option<char>) {
    s.error = None;
    match ch {
        Some(c) => s.text.insert(c),
        None => s.text.back(),
    }
}

/// A tap on the sheet.
pub(super) fn tap(d: &mut Desk, code: u16) {
    {
        let mut g = PW.lock();
        let Some(s) = g.as_mut() else { return };
        match code {
            CANCEL => {
                drop(g);
                close();
            }
            JOIN if s.purpose != Purpose::Password => {
                if !ready(s) {
                    s.error = Some(String::from(if s.purpose == Purpose::PrivateNew { "Too short: at least 8 characters." } else { "Type something first." }));
                } else {
                    let (p, ctx, text) = (s.purpose, s.ssid.clone(), String::from(if s.purpose.secret() { &*s.text } else { s.text.trim() }));
                    drop(g);
                    close();
                    super::super::netapps::text_entered(p, ctx, text);
                }
            }
            JOIN => {
                if s.text.len() < 8 {
                    s.error = Some(String::from("Too short: a Wi-Fi password has at least 8 characters."));
                } else {
                    let (ssid, pass) = (s.ssid.clone(), String::from(&*s.text));
                    drop(g);
                    close();
                    // Key derivation (PBKDF2) and the join take a while: not on the touch thread.
                    let _ = crate::sched::spawn(move || crate::wifi::join_with_password(ssid, pass));
                }
            }
            SHOW => s.show = !s.show,
            SHIFT => s.caps = !s.caps,
            SYMS => s.syms = !s.syms,
            DEL => type_char(s, None),
            SPACE => type_char(s, Some(' ')),
            c if (KEYCODE..KEYCODE + ALL.len() as u16).contains(&c) => {
                let ch = ALL.as_bytes()[(c - KEYCODE) as usize] as char;
                let ch = if s.caps { ch.to_ascii_uppercase() } else { ch };
                s.caps = false;
                type_char(s, Some(ch));
            }
            _ => return,
        }
    }
    // The page, then the sheet over it (if still open).
    retype(d);
}

/// A key from a physical keyboard (or Paste) while the sheet is open. True: it was used.
pub(super) fn key(key: crate::xhci::Key) -> bool {
    use crate::xhci::Key;
    let code = {
        let mut g = PW.lock();
        let Some(s) = g.as_mut() else { return false };
        match key {
            Key::Enter => Some(JOIN),
            Key::Escape => Some(CANCEL),
            _ if fieldui::press(&mut s.text, key) => {
                s.error = None;
                None
            }
            _ => return true,
        }
    };
    // Quick typing: one drawing shows every letter typed until it starts.
    static WAITING: AtomicBool = AtomicBool::new(false);
    if code.is_none() && WAITING.swap(true, Ordering::SeqCst) {
        return true;
    }
    let _ = crate::sched::spawn(move || {
        let mut g = DESK.lock();
        if code.is_none() {
            WAITING.store(false, Ordering::SeqCst);
        }
        if let Some(d) = g.as_mut().filter(|_| matches!(view(), View::Settings | View::Gallery)) {
            match code {
                Some(c) => tap(d, c),
                None => retype(d),
            }
        }
    });
    true
}
