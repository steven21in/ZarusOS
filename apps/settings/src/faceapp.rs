//! The Face ID window (approved mockup, 2026-12-22): a header with the state and the
//! main action, the infrared camera on the left with an oval guide that shows where
//! to place the face (live hints, distance / facing / centre meters), and tabs of
//! cards on the right: People, Security (how strict, anti-photo checks, when Face ID
//! is used, learning), Recognition (the face's looks, the networks) and Diagnostics
//! (recent attempts, timings).
//!
//! The camera picture and its guide are drawn by face.rs while the camera runs
//! (`crate::desktop::face_view` tells it where); this module draws everything else and
//! keeps its hands off the picture. Taps are `Target::Net` codes (netapps.rs passes
//! them here). Long jobs (set-up, check, preview) run as shell commands.

use super::netapps::Ui;
use super::*;
use crate::at_face::{TAB_NOW};
use crate::face::{self, Opts};
use core::sync::atomic::AtomicU64;
use crate::codes::faceapp::{HDR_TOGGLE, HDR_MAIN, TAB, PREVIEW, CHECK, MIRROR, STOP, STRICT, OPT, SET_UP, IMPROVE, REMOVE, UNLEARN, SHOT, DEBUG_LOG};

const TABS: [&str; 4] = ["People", "Security", "Recognition", "Diagnostics"];

static LAST_DRAW: AtomicU64 = AtomicU64::new(0);
/// The window it was laid out for, and its camera area (x, y, w, h).
static VIEW: Mutex<Option<((usize, usize, usize, usize), (usize, usize, usize, usize))>> = Mutex::new(None);

const PURPLE: Color = Color(0x8E, 0x5C, 0xE0);
const GREEN: Color = Color(0x30, 0xD1, 0x58);
const ORANGE: Color = Color(0xFF, 0x9F, 0x0A);
const RED: Color = Color(0xFF, 0x45, 0x3A);
const TEAL: Color = Color(0x40, 0xC8, 0xE0);
const VIOLET: Color = Color(0xBF, 0x5A, 0xF2);
const BTN_BLUE: Color = Color(0x16, 0x35, 0x5E);
const BTN_RED: Color = Color(0x4A, 0x1E, 0x22);
const CAM_BG: Color = Color(0x0C, 0x0E, 0x13);
/// The dots of the guide.
const GUIDE: Color = Color(0x5A, 0x5E, 0x6E);
const TRACK: Color = Color(0x3A, 0x3E, 0x4A);

/// The camera area for the window at `win` (None: not laid out yet, or another size).
pub(super) fn view_rect(win: (usize, usize, usize, usize)) -> Option<(usize, usize, usize, usize)> {
    VIEW.lock().filter(|(w, _)| *w == win).map(|(_, r)| r)
}

/// The camera is on for the window (not for the lock screen).
fn camera_on() -> bool {
    matches!(face::task(), face::TASK_PREVIEW | face::TASK_SETUP | face::TASK_CHECK)
}

/// Time for a redraw (every second, 4 times a second while the camera runs)? Counts
/// it as done.
pub(super) fn due() -> bool {
    let now = time::uptime_ms();
    let every = if camera_on() { 250 } else { 1000 };
    if now.saturating_sub(LAST_DRAW.load(Ordering::Relaxed)) < every {
        return false;
    }
    LAST_DRAW.store(now, Ordering::Relaxed);
    true
}

/// The Face ID page in `d.win`: clears it (keeping the live picture as it is) and
/// draws it.
pub(super) fn paint(d: &mut Desk, bgc: Color) {
    LAST_DRAW.store(time::uptime_ms(), Ordering::Relaxed);
    // The live picture stays as it is: kept aside and put back after drawing.
    let keep = if camera_on() {
        VIEW.lock().map(|(_, r)| (r, framebuffer::with_console(|c| c.grab(r.0, r.1, r.2, r.3)).unwrap_or_default()))
    } else {
        None
    };
    let a = d.win;
    framebuffer::with_console(|c| c.fill_rect(a.x, a.y, a.w, a.h, bgc));
    let mut ui = Ui::new(d, bgc);
    window(&mut ui, keep.is_some());
    let hits = core::mem::take(&mut ui.hits);
    d.app_hits.extend(hits);
    if let Some((r, px)) = keep {
        if !px.is_empty() {
            framebuffer::with_console(|c| c.put_part(&px, r.2, r.0, r.1, r.0, r.1, r.0 + r.2, r.1 + r.3));
        }
    }
}

fn window(u: &mut Ui, live: bool) {
    let a = u.win;
    let pad = u.pad();
    let (x0, x1) = (a.x + pad, a.x + a.w - pad);
    let bottom = a.y + a.h - pad;
    let mut y = a.y + pad;
    let o = face::opts();
    let looks = face::looks();
    let ready = face::models_ready();
    let people = crate::accounts::list();
    let me = face::signed_in_slot() as usize;
    let name = people.get(me).map_or(String::from("you"), |p| p.name.clone());

    // Header.
    let (dot, status) = match (looks, ready) {
        (_, false) => (Some(ORANGE), String::from("Face models are missing: on the PC run zarus.py models, then update")),
        (None, _) => (None, format!("Not set up for {name} yet: set it up to unlock with your face")),
        (Some((n, e)), _) => {
            let mut t = format!("{} for {name}    {} looks ({} learnt)", if o.lock_screen { "On" } else { "Set up, off on the lock screen" }, n, n.saturating_sub(e));
            if let Some(at) = face::attempts().iter().find(|t| !t.check && t.who.is_some()) {
                t += &format!("    Last unlock {} ({:.1} s)", ago(at.at), at.ms as f32 / 1000.0);
            }
            (Some(if o.lock_screen { GREEN } else { ORANGE }), t)
        }
    };
    let main = if looks.is_some() { "Improve recognition" } else { "Set up Face ID" };
    let right_w = u.button_w(main).max(u.width("Face unlock", false, true) + u.bar * 2);
    let hh = u.header(x0, y, 6, PURPLE, "Face ID", dot, &status, (x1 - x0).saturating_sub(right_w + pad));
    let (hh, gap) = (u.head_h(hh), u.head_gap(hh, pad));
    u.text(x1 - right_w, y + 4, "Face unlock", colors::TEXT, u.bg, false, true);
    let sw = u.small.val() * 13 / 8 + 13;
    u.switch(x1 - sw, y, o.lock_screen && looks.is_some(), u.bg, HDR_TOGGLE);
    let by = y + hh - u.button_h();
    let bw = u.button_w(main);
    u.button(x1 - bw, by, main, accent(), tint(BTN_BLUE), u.bg, HDR_MAIN);
    y += hh + gap;

    // Left: the camera card. Full-size picture when it fits, else half size.
    let cw = x1 - x0;
    let p = pad * 2 / 3;
    // Room under the picture: title, meters, buttons.
    let below = u.line_h() * 3 + u.button_h() + pad * 2;
    // Full size only if the tabs still get room beside it.
    let full = cw * 46 / 100 >= face::OVAL_PIC.0 + 2 * p
        && cw.saturating_sub(face::OVAL_PIC.0 + 2 * p + pad) >= u.bar * 11
        && bottom.saturating_sub(y) >= face::OVAL_PIC.1 + below;
    let (pw, ph) = if full { face::OVAL_PIC } else { (face::OVAL_PIC.0 * 3 / 4, face::OVAL_PIC.1 * 3 / 4) };
    let lw = (pw + 2 * p).max(u.bar * 8);
    let gap = pad / 2 + 4;
    camera_card(u, x0, y, lw, bottom - y, (pw, ph), full, live);

    // Right: set-up steps while setting up, else tabs and cards.
    let rx = x0 + lw + gap;
    let rw = x1.saturating_sub(rx);
    if rw < u.bar * 6 {
        return;
    }
    if face::task() == face::TASK_SETUP {
        return setup_card(u, rx, y, rw);
    }
    let tab = TAB_NOW.load(Ordering::Relaxed) as usize;
    let th = u.segments(rx, y, &TABS, tab, u.bg, TAB);
    let cy = y + th + gap;
    match tab {
        1 => security_tab(u, rx, cy, rw, bottom, &o),
        2 => recognition_tab(u, rx, cy, rw, bottom, looks, ready),
        3 => diagnostics_tab(u, rx, cy, rw, bottom, &people),
        _ => people_tab(u, rx, cy, rw, bottom, &people, me),
    }
}

/// "just now", "40 s ago", "3 min ago", "2 h ago".
fn ago(at: u64) -> String {
    let s = time::uptime_ms().saturating_sub(at) / 1000;
    match s {
        0..=4 => String::from("just now"),
        5..=59 => format!("{s} s ago"),
        60..=3599 => format!("{} min ago", s / 60),
        _ => format!("{} h ago", s / 3600),
    }
}

/// A thin bar, `frac` of it lit.
fn bar(x: usize, y: usize, w: usize, h: usize, frac: f32, c: Color) {
    aa_round(x, y, w, h, h / 2, TRACK, CELL_BG);
    let lw = ((w as f32) * frac.clamp(0.0, 1.0)) as usize;
    if lw >= h {
        aa_round(x, y, lw, h, h / 2, c, TRACK);
    }
}

fn camera_card(u: &mut Ui, x: usize, y: usize, w: usize, h: usize, pic: (usize, usize), full: bool, live: bool) {
    let pad = u.pad();
    let p = pad * 2 / 3;
    let on = camera_on();
    let iy = u.card(x, y, w, h, "INFRARED CAMERA", PURPLE);
    if on {
        let t = match face::task() {
            face::TASK_SETUP => "SETTING UP",
            face::TASK_CHECK => "CHECKING",
            _ => "LIVE",
        };
        let tw = u.width(t, false, true);
        let ds = u.small.val() * 2 / 3;
        let tx = x + w - p - tw;
        aa_round(tx - ds - 8, y + p + (u.small.val() - ds) / 2, ds, ds, ds / 2, RED, CELL_BG);
        u.text(tx, y + p, t, RED, CELL_BG, false, true);
    }
    // The picture area: the camera draws there while it runs.
    let (pw, ph) = pic;
    let px = x + (w - pw) / 2;
    let py = iy;
    let win = (u.win.x, u.win.y, u.win.w, u.win.h);
    *VIEW.lock() = Some((win, (px, py, pw, ph)));
    if !on || !live {
        framebuffer::with_console(|c| c.fill_rect(px, py, pw, ph, CAM_BG));
        let (dot, dots) = crate::more::face_guide(full as usize);
        framebuffer::with_console(|c| dots.iter().for_each(|(x, y)| c.fill_rect(px + x, py + y, dot, dot, GUIDE)));
        // Below the oval: what the camera is doing.
        let msg = if on { "Starting the camera..." } else { "Camera off: tap Preview to place your face" };
        let s = u.fit(msg, pw.saturating_sub(16), false, false);
        let sw = u.width(&s, false, false);
        let cy = py + ph - u.line_h() - u.bar / 4;
        framebuffer::with_console(|c| c.draw_text_over(px + pw.saturating_sub(sw) / 2, cy, &s, colors::DIM, u.small, false));
    }
    // Meters: distance, facing, centre (from the newest face seen).
    let my = py + ph + pad / 2;
    let fit = if on { crate::more::face_fit() } else { None };
    let mw = (w - 2 * p - 2 * (pad / 2)) / 3;
    let meters: [(&str, String, f32, bool); 3] = match fit {
        Some(f) => {
            let near_ok = (0.30..=0.82).contains(&f.near);
            let dist = if f.near < 0.30 { "Too far" } else if f.near > 0.82 { "Too close" } else { "Good" };
            let face_ok = f.facing > 0.4;
            [
                ("Distance", String::from(dist), f.near, near_ok),
                ("Facing", String::from(if f.facing > 0.75 { "Straight" } else if face_ok { "Turned a little" } else { "Turned away" }), f.facing, face_ok),
                ("Centre", if f.off < 0.25 { String::from("Good") } else { String::from("Off") }, 1.0 - f.off.min(1.0), f.off < 0.25),
            ]
        }
        None => [("Distance", String::from("-"), 0.0, true), ("Facing", String::from("-"), 0.0, true), ("Centre", String::from("-"), 0.0, true)],
    };
    for (i, (label, val, frac, good)) in meters.iter().enumerate() {
        let mx = x + p + i * (mw + pad / 2);
        u.text(mx, my, label, colors::DIM, CELL_BG, false, false);
        let vc = if val == "-" { colors::DIM } else if *good { GREEN } else { ORANGE };
        let v = u.fit(val, mw.saturating_sub(u.width(label, false, false) + 8), false, true);
        let vw = u.width(&v, false, true);
        u.text(mx + mw - vw, my, &v, vc, CELL_BG, false, true);
        bar(mx, my + u.line_h() + 2, mw, (u.bar / 8).max(5), *frac, vc);
    }
    // Buttons.
    let by = my + u.line_h() + u.bar / 8 + pad / 2 + 6;
    let mut bx = x + p;
    if on {
        bx += u.button(bx, by, "Stop", RED, BTN_RED, CELL_BG, STOP) + pad / 3;
    } else {
        bx += u.button(bx, by, "Preview", accent(), tint(BTN_BLUE), CELL_BG, PREVIEW) + pad / 3;
        if face::looks().is_some() {
            bx += u.button(bx, by, "Check my face", colors::TEXT, IOS_FILL, CELL_BG, CHECK) + pad / 3;
        }
    }
    let mirror = if face::opts().mirror { "Mirror: on" } else { "Mirror: off" };
    if bx + u.button_w(mirror) <= x + w - p {
        u.button(bx, by, mirror, colors::TEXT, IOS_FILL, CELL_BG, MIRROR);
    }
    // The last result (set-up, check) for a minute, else tips.
    let ty = by + u.button_h() + pad / 2;
    let recent = face::outcome().filter(|(_, _, at)| time::uptime_ms().saturating_sub(*at) < 60_000 && !on);
    if let Some((t, good, _)) = recent {
        if ty + u.line_h() < y + h {
            u.para(x + p, ty, w - 2 * p, &t, if good { GREEN } else { ORANGE }, 2);
        }
    } else if ty + u.line_h() * 2 < y + h {
        let tips = "Best results: hold the Surface 30 to 50 cm away, look at the screen, and keep your face inside the oval. Glasses are fine.";
        let lines = (y + h - ty - p) / u.line_h();
        u.para(x + p, ty, w - 2 * p, tips, colors::DIM, lines.min(4));
    }
}

/// While setting up: the step, progress and a Stop button.
fn setup_card(u: &mut Ui, x: usize, y: usize, w: usize) {
    let pad = u.pad();
    let p = pad * 2 / 3;
    let (got, want, stage) = face::progress();
    let h = u.line_h() * 9 + u.big.val() + pad * 2;
    let iy = u.card(x, y, w, h, "SETTING UP FACE ID", PURPLE);
    framebuffer::with_console(|c| c.draw_text_sized(x + p, iy, &u.fit(face::SETUP_STEPS[stage.min(2)], w - 2 * p, true, true), colors::TEXT, CELL_BG, u.big, true));
    let ly = iy + u.big.val() + pad / 2;
    u.text(x + p, ly, &format!("{got} of {want} looks"), colors::DIM, CELL_BG, false, false);
    bar(x + p, ly + u.line_h() + 4, w - 2 * p, (u.bar / 7).max(6), got as f32 / want.max(1) as f32, GREEN);
    let sy = ly + u.line_h() * 2 + pad / 2;
    let names = ["Look straight", "Turn left and right", "Tilt up and down"];
    for (i, n) in names.iter().enumerate() {
        let c = if i < stage { GREEN } else if i == stage { accent() } else { TRACK };
        let ds = u.small.val() * 3 / 4;
        let yy = sy + i * (u.line_h() + 6);
        aa_round(x + p, yy + (u.small.val() - ds) / 2, ds, ds, ds / 2, c, CELL_BG);
        u.text(x + p + ds + 12, yy, n, if i <= stage { colors::TEXT } else { colors::DIM }, CELL_BG, false, i == stage);
    }
    let tip = "Keep your face inside the oval. The ticks around it fill as each angle is taken.";
    u.para(x + p, sy + 3 * (u.line_h() + 6) + pad / 3, w - 2 * p, tip, colors::DIM, 2);
    u.card_button(x, y, w, "Stop", RED, BTN_RED, STOP);
}

/// A label with a switch at the right end.
fn switch_row(u: &mut Ui, x: usize, y: usize, w: usize, label: &str, on: bool, code: u16) -> usize {
    // "Long label|Short label": the short one when the card is narrow (Surface screen).
    let room = w.saturating_sub(u.bar * 2);
    let (long, short) = label.split_once('|').unwrap_or((label, label));
    let label = if u.width(long, false, false) <= room { long } else { short };
    u.text(x, y + 4, &u.fit(label, room, false, false), colors::TEXT, CELL_BG, false, false);
    let sw = u.small.val() * 13 / 8 + 13;
    u.switch(x + w - sw, y, on, CELL_BG, code);
    u.small.val() + 8 + u.bar / 4
}

/// Two columns of cards: their width and the gap.
fn cols(u: &Ui, w: usize) -> (usize, usize) {
    let gap = u.pad() / 2 + 4;
    ((w - gap) / 2, gap)
}

fn security_tab(u: &mut Ui, x: usize, y: usize, w: usize, bottom: usize, o: &Opts) {
    let pad = u.pad();
    let p = pad * 2 / 3;
    let (cw, gap) = cols(u, w);
    let row = u.small.val() + 8 + u.bar / 4;
    let ch = u.line_h() + p * 2 + row * 3 + pad / 3;
    // How strict.
    let iy = u.card(x, y, cw, ch, "HOW STRICT", IOS_BLUE);
    let names: &[&str] = if o.strict == 3 { &["Relaxed", "Balanced", "Strict", "Custom"] } else { &["Relaxed", "Balanced", "Strict"] };
    let sh = u.segments_in(x + p, iy, names, o.strict as usize, CELL_BG, STRICT, cw - 2 * p);
    let lines = [
        (format!("Match needed: {:.2} of 1.00", o.limit as f32 / 1000.0), colors::TEXT),
        (String::from(match o.strict {
            0 => "Fewer PIN prompts; a look-alike gets in more easily.",
            2 => "Hardest to fool; asks for your PIN more often.",
            3 => "Set in the Terminal: face limit N.",
            _ => "Recommended balance of safety and speed.",
        }), colors::DIM),
    ];
    u.text(x + p, iy + sh + pad / 3, &u.fit(&lines[0].0, cw - 2 * p, false, false), lines[0].1, CELL_BG, false, false);
    u.para(x + p, iy + sh + pad / 3 + u.line_h(), cw - 2 * p, &lines[1].0, lines[1].1, 2);
    // Liveness.
    let x2 = x + cw + gap;
    let iy = u.card(x2, y, cw, ch, "ANTI-PHOTO CHECKS", GREEN);
    let mut yy = iy;
    yy += switch_row(u, x2 + p, yy, cw - 2 * p, "Infrared depth check|Depth check", o.depth, OPT);
    yy += switch_row(u, x2 + p, yy, cw - 2 * p, "Must face the screen|Face the screen", o.facing, OPT + 1);
    u.para(x2 + p, yy + 4, cw - 2 * p, "A photo or a screen looks flat or black to the IR camera.", colors::DIM, 2);
    // When to use.
    let y2 = y + ch + gap;
    if y2 + ch > bottom {
        return;
    }
    let iy = u.card(x, y2, cw, ch, "WHEN TO USE", ORANGE);
    let mut yy = iy;
    yy += switch_row(u, x + p, yy, cw - 2 * p, "Unlock on the lock screen|On lock screen", o.lock_screen, OPT + 2);
    yy += switch_row(u, x + p, yy, cw - 2 * p, "Say \"Welcome back\"|Welcome back", o.welcome, OPT + 3);
    u.para(x + p, yy + 4, cw - 2 * p, "Tap your picture on the lock screen to look again.", colors::DIM, 2);
    // Learning.
    let iy = u.card(x2, y2, cw, ch, "KEEP LEARNING", VIOLET);
    let mut yy = iy;
    yy += switch_row(u, x2 + p, yy, cw - 2 * p, "Learn from good unlocks|Good unlocks", o.learn_good, OPT + 4);
    yy += switch_row(u, x2 + p, yy, cw - 2 * p, "Learn after a PIN unlock|After a PIN", o.learn_pin, OPT + 5);
    if let Some((n, e)) = face::looks() {
        let label = format!("Learnt {} of {}", n.saturating_sub(e), face::max_looks().saturating_sub(e));
        u.text(x2 + p, yy + 4, &label, colors::DIM, CELL_BG, false, false);
        let lx = x2 + p + u.width(&label, false, false) + pad / 2;
        let bw = u.button_w("Forget learnt");
        let fw = (x2 + cw - p).saturating_sub(lx + bw + pad / 2);
        if fw > 20 {
            bar(lx, yy + 4 + u.small.val() / 2 - 3, fw, 6, n.saturating_sub(e) as f32 / face::max_looks().saturating_sub(e).max(1) as f32, VIOLET);
        }
        u.button(x2 + cw - p - bw, yy, "Forget learnt", colors::TEXT, IOS_FILL, CELL_BG, UNLEARN);
    }
}

fn people_tab(u: &mut Ui, x: usize, y: usize, w: usize, bottom: usize, people: &[crate::accounts::Account], me: usize) {
    let pad = u.pad();
    let p = pad * 2 / 3;
    let rh = u.line_h() * 2 + pad / 2;
    let h = (u.line_h() + p * 2 + rh * people.len().min(8) + u.line_h() * 3).min(bottom - y);
    let iy = u.card(x, y, w, h, "PEOPLE ON THIS SURFACE", TEAL);
    let mut yy = iy;
    for (i, a) in people.iter().enumerate().take(8) {
        if yy + rh > y + h {
            break;
        }
        let s = u.line_h() * 2 - 4;
        let col = crate::accounts::COLORS[a.color as usize % crate::accounts::COLORS.len()];
        aa_round(x + p, yy, s, s, s / 2, col, CELL_BG);
        let initial: String = a.name.chars().next().map(|c| c.to_uppercase().collect()).unwrap_or_default();
        let iw = u.width(&initial, false, true);
        u.text(x + p + (s - iw) / 2, yy + (s - u.small.val()) / 2, &initial, Color(0xFF, 0xFF, 0xFF), col, false, true);
        let tx = x + p + s + pad / 2;
        let title = if i == me { format!("{} (you)", a.name) } else { a.name.clone() };
        u.text(tx, yy, &title, colors::TEXT, CELL_BG, false, true);
        let (status, sc) = match face::looks_in(i as u8) {
            Some((n, _)) => (format!("Face ID on    {n} looks"), GREEN),
            None => (String::from("Face ID not set up"), colors::DIM),
        };
        u.text(tx, yy + u.line_h(), &status, sc, CELL_BG, false, false);
        if i == me {
            let label = if face::looks().is_some() { "Improve" } else { "Set up" };
            let bw = u.button_w(label);
            u.button(x + w - p - bw, yy + (s - u.button_h()) / 2, label, accent(), tint(BTN_BLUE), CELL_BG, if face::looks().is_some() { IMPROVE } else { SET_UP });
        }
        yy += rh;
    }
    let note = "Each person sets up their own face while signed in. On the lock screen Face ID finds whoever is in front of the camera and opens their account.";
    u.para(x + p, yy + 4, w - 2 * p, note, colors::DIM, 3);
}

fn recognition_tab(u: &mut Ui, x: usize, y: usize, w: usize, bottom: usize, looks: Option<(usize, usize)>, ready: bool) {
    let pad = u.pad();
    let p = pad * 2 / 3;
    let (cw, gap) = cols(u, w);
    let ch = u.line_h() * 6 + p * 2 + u.button_h();
    let iy = u.card(x, y, cw, ch, "YOUR FACE", PURPLE);
    let rows: [(&str, String); 3] = match looks {
        Some((n, e)) => [
            ("From setting up", format!("{e} looks")),
            ("Learnt since", format!("{} looks", n.saturating_sub(e))),
            ("Kept at most", format!("{} looks", face::max_looks())),
        ],
        None => [("Status", String::from("Not set up")), ("", String::new()), ("", String::new())],
    };
    for (k, (a, b)) in rows.iter().enumerate() {
        if !a.is_empty() {
            u.kv(x + p, iy + k * u.line_h(), cw - 2 * p, a, b, colors::TEXT);
        }
    }
    let by = iy + 3 * u.line_h() + pad / 2;
    let mut bx = x + p;
    if looks.is_some() {
        bx += u.button(bx, by, "Improve", accent(), tint(BTN_BLUE), CELL_BG, IMPROVE) + pad / 3;
        bx += u.button(bx, by, "Set up again", colors::TEXT, IOS_FILL, CELL_BG, SET_UP) + pad / 3;
        if bx + u.button_w("Remove") <= x + cw - p {
            u.button(bx, by, "Remove", RED, BTN_RED, CELL_BG, REMOVE);
        } else {
            u.button(x + p, by + u.button_h() + pad / 3, "Remove", RED, BTN_RED, CELL_BG, REMOVE);
        }
    } else {
        u.button(bx, by, "Set up Face ID", accent(), tint(BTN_BLUE), CELL_BG, SET_UP);
    }
    let x2 = x + cw + gap;
    let iy = u.card(x2, y, cw, ch, "HOW IT RECOGNISES YOU", TEAL);
    let ok = if ready { GREEN } else { ORANGE };
    u.kv(x2 + p, iy, cw - 2 * p, "Face finder", if ready { "YuNet (MIT)" } else { "missing" }, ok);
    u.kv(x2 + p, iy + u.line_h(), cw - 2 * p, "Face matcher", if ready { "SFace (Apache-2.0)" } else { "missing" }, ok);
    u.kv(x2 + p, iy + 2 * u.line_h(), cw - 2 * p, "Per look", "128 numbers", colors::TEXT);
    u.para(x2 + p, iy + 3 * u.line_h() + pad / 3, cw - 2 * p, "Your face data stays on this Surface. Nothing is sent anywhere.", colors::DIM, 3);
    let _ = bottom;
}

fn diagnostics_tab(u: &mut Ui, x: usize, y: usize, w: usize, bottom: usize, people: &[crate::accounts::Account]) {
    let pad = u.pad();
    let p = pad * 2 / 3;
    let list = face::attempts();
    let lim = face::opts().limit as f32 / 1000.0;
    let rows = list.len().clamp(1, 6);
    let ch = (u.line_h() + p * 2 + rows * (u.line_h() + 6) + u.line_h()).min(bottom.saturating_sub(y));
    let iy = u.card(x, y, w, ch, "RECENT ATTEMPTS", TEAL);
    if list.is_empty() {
        u.text(x + p, iy, "No unlocks or checks since start-up.", colors::DIM, CELL_BG, false, false);
    }
    let c_when = x + p;
    let c_who = c_when + u.width("59 min ago", false, false) + pad / 2;
    let c_bar = c_who + u.width("Check: Roberta", false, false) + pad / 2;
    let bw = (w / 5).max(40);
    let c_score = c_bar + bw + pad / 3;
    let c_res = c_score + u.width("0.00", false, false) + pad / 2;
    for (k, a) in list.iter().take(rows).enumerate() {
        let yy = iy + k * (u.line_h() + 6);
        if yy + u.line_h() > y + ch {
            break;
        }
        u.text(c_when, yy, &ago(a.at), colors::DIM, CELL_BG, false, false);
        let who = match a.who {
            Some(s) => people.get(s as usize).map_or(format!("account {s}"), |p| p.name.clone()),
            None => String::from(if a.score < 0.0 { "No face" } else { "Unknown" }),
        };
        let who = if a.check { format!("Check: {who}") } else { who };
        u.text(c_who, yy, &u.fit(&who, c_bar - c_who - 8, false, false), colors::TEXT, CELL_BG, false, false);
        let good = a.who.is_some();
        let c = if good { GREEN } else { RED };
        if a.score >= 0.0 {
            bar(c_bar, yy + u.small.val() / 2 - 3, bw, 6, a.score, c);
            u.text(c_score, yy, &format!("{:.2}", a.score), colors::TEXT, CELL_BG, false, false);
        }
        let res = match (good, a.check) {
            (true, false) => format!("Unlocked in {:.1} s ({} looks)", a.ms as f32 / 1000.0, a.looks),
            (true, true) => format!("Match in {:.1} s", a.ms as f32 / 1000.0),
            (false, _) if a.looks == 0 => format!("No picture: {}", a.why),
            (false, false) => String::from("Not recognised: PIN asked"),
            (false, true) => format!("No match (needs {lim:.2})"),
        };
        u.text(c_res, yy, &u.fit(&res, (x + w - p).saturating_sub(c_res), false, false), c, CELL_BG, false, false);
    }
    let y2 = y + ch + pad / 2 + 4;
    let ch2 = u.line_h() * 4 + p * 2;
    if y2 + ch2 > bottom {
        return;
    }
    let (cw, gap) = cols(u, w);
    let iy = u.card(x, y2, cw, ch2, "SPEED", ORANGE);
    let (find, vec) = face::times();
    let ms = |v: u32| if v == 0 { String::from("-") } else { format!("{v} ms") };
    u.kv(x + p, iy, cw - 2 * p, "Finding the face", &ms(find), colors::TEXT);
    u.kv(x + p, iy + u.line_h(), cw - 2 * p, "Face vector", &ms(vec), colors::TEXT);
    let x2 = x + cw + gap;
    let iy = u.card(x2, y2, cw, ch2, "TOOLS", IOS_BLUE);
    let yy = iy + switch_row(u, x2 + p, iy, cw - 2 * p, "Detailed log", face::DEBUG.load(Ordering::Relaxed), DEBUG_LOG);
    u.button(x2 + p, yy, "Save IR picture", colors::TEXT, IOS_FILL, CELL_BG, SHOT);
}

