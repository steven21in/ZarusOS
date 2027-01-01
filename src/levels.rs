//! Sliders for volume, brightness and the microphone's level: the pill that drops down
//! under the volume buttons and Control Centre's wide sliders. The ones in Settings are drawn
//! by its program; `slid` is what a finger does there.
//!
//! [`volume_step`], [`toggle_mute`] and [`brightness_step`] are for buttons and keys: they
//! change the value, show the pill for a moment and keep the new value.

use super::*;
use crate::sound::{MIC_LEVEL, MUTED, VOLUME, loudest, volume};

/// Where each slider is; the index is in `Target::Level`.
static SPOTS: Mutex<[Rect; 2]> = Mutex::new([Rect { x: 0, y: 0, w: 0, h: 0 }; 2]);
pub(super) const CC_VOLUME: u8 = 0;
/// The pill shows volume or brightness (`WHAT`).
pub(super) const PILL: u8 = 1;
/// The Sound page's in Settings.
const PAGE_VOLUME: u8 = 2;
const PAGE_MIC: u8 = 3;

const ICON_SUN: usize = 20;
const ICON_SPEAKER: usize = 30;
const ICON_MUTED: usize = 33;

/// How long the pill stays after the last change.
const STAY_MS: u64 = 1600;
static BRIGHTNESS: AtomicBool = AtomicBool::new(false);
static CHANGED_AT: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
/// `uitest hold`: the pill stays, for a picture of it, until `uitest go` or `uitest reset`.
pub(super) static HOLD: AtomicBool = AtomicBool::new(false);
/// A thread is waiting to take the pill away (changed with the desktop held).
static WAITING: AtomicBool = AtomicBool::new(false);

const LIT: Color = Color(0xF2, 0xF2, 0xF5);
const TRACK: Color = Color(0x3A, 0x3D, 0x48);
const DARK: Color = Color(0x1C, 0x1C, 0x1E);
/// The volume above 100%, with the booster.
const LOUD: Color = Color(0xFF, 0x9F, 0x0A);

// ---- for buttons and keys ----

/// One step up or down in tenths; under 10%, finer (5% and the minimum).
fn step(now: u32, up: bool, min: u32, max: u32) -> u32 {
    match (up, now) {
        (true, 0..=4) => 5,
        (true, _) => (now / 10 * 10 + 10).min(max),
        (false, 11..) => (now - 1) / 10 * 10,
        (false, 6..=10) => 5,
        (false, _) => min,
    }
}

/// Louder also ends mute.
pub fn volume_step(up: bool) {
    let v = step(volume() as u32, up, 0, loudest() as u32);
    VOLUME.store(v as u8, Ordering::Relaxed);
    if up {
        MUTED.store(0, Ordering::Relaxed);
    }
    crate::println!("volume {v}%");
    show(false);
}

pub fn toggle_mute() {
    let was = MUTED.fetch_xor(1, Ordering::Relaxed);
    crate::println!("sound {}", if was == 0 { "muted" } else { "on" });
    show(false);
}

/// Somebody turned the volume on the Bluetooth speaker.
pub fn speaker_volume(v: u8) {
    VOLUME.store(v, Ordering::Relaxed);
    MUTED.store(0, Ordering::Relaxed);
    crate::println!("volume {v}%, on the speaker");
    show(false);
}

/// Headphones were plugged in: what the speakers needed can hurt right at the ear, so the
/// boost ends, and the slider shows it.
pub fn headphones_in() {
    if volume() > 100 {
        VOLUME.store(100, Ordering::Relaxed);
        crate::println!("volume 100%, for the headphones");
        show(false);
    }
}

/// The volume, from a program's own slider. It is kept once the slider rests.
pub fn set_volume(v: u8, muted: bool) {
    VOLUME.store(v, Ordering::Relaxed);
    MUTED.store(muted as u8, Ordering::Relaxed);
    keep_soon();
}

/// The brightness, from a finger on a film: Auto goes off, as with the slider.
pub fn set_brightness(v: u8) {
    AUTO_BRIGHT.store(false, Ordering::Relaxed);
    power::set_brightness(v.max(5) as u32);
    keep_soon();
}

fn keep_soon() {
    static KEEPING: AtomicBool = AtomicBool::new(false);
    if !KEEPING.swap(true, Ordering::SeqCst) {
        let _ = crate::sched::spawn(|| {
            crate::sched::sleep_ms(1000);
            KEEPING.store(false, Ordering::SeqCst);
            keep();
        });
    }
}

/// Brightness set by hand, as with the slider: Auto goes off.
pub fn brightness_step(up: bool) {
    let Some(now) = power::brightness() else {
        crate::println!("this screen's brightness can't be changed");
        return;
    };
    let v = step(now, up, 2, 100);
    AUTO_BRIGHT.store(false, Ordering::Relaxed);
    power::set_brightness(v);
    crate::println!("brightness {v}%");
    show(true);
}

/// Show the pill, or the new value in what is open.
fn show(brightness: bool) {
    BRIGHTNESS.store(brightness, Ordering::Relaxed);
    CHANGED_AT.store(time::uptime_ms(), Ordering::Relaxed);
    if !STARTED.load(Ordering::Relaxed) {
        return;
    }
    let _ = crate::sched::spawn(|| {
        {
            let mut g = DESK.lock();
            let Some(d) = g.as_mut() else { return };
            let free = d.panel.is_none() || d.menu == MENU_LEVEL || d.menu == MENU_BANNER;
            if view() != View::Lock && free && DRAG.lock().is_none() {
                d.panel_armed = None;
                d.menu = MENU_LEVEL;
                draw_panel(d);
            } else if d.panel.is_some() && d.menu == MENU_CC {
                draw_panel(d);
            }
            if WAITING.swap(true, Ordering::SeqCst) {
                return;
            }
        }
        loop {
            crate::sched::sleep_ms(100);
            let mut g = DESK.lock();
            let Some(d) = g.as_mut() else { return };
            if d.pressed.iter().any(|p| matches!(p, Some(Target::Level(PILL)))) {
                CHANGED_AT.store(time::uptime_ms(), Ordering::Relaxed);
            }
            let open = d.panel.is_some() && d.menu == MENU_LEVEL;
            if time::uptime_ms() < CHANGED_AT.load(Ordering::Relaxed) + STAY_MS || (open && HOLD.load(Ordering::Relaxed)) {
                continue;
            }
            if d.panel.is_some() && d.menu == MENU_LEVEL {
                close_menu(d);
            }
            WAITING.store(false, Ordering::SeqCst);
            break;
        }
        keep();
    });
}

/// Save every level.
fn keep() {
    crate::prefs::save();
    let _ = crate::sched::spawn(save_settings);
}

// ---- drawing ----

fn volume_icon() -> usize {
    if MUTED.load(Ordering::Relaxed) != 0 { ICON_MUTED } else { ICON_SPEAKER }
}

/// What of the volume is heard: 0 when muted.
fn heard() -> usize {
    if MUTED.load(Ordering::Relaxed) != 0 { 0 } else { volume() as usize }
}

/// The pill under the volume buttons (at the left of the Surface's top edge).
pub(super) fn draw_pill(d: &mut Desk) {
    let edge = (d.bar / 6).max(6);
    let (w, h) = (d.bar * 7, d.bar * 9 / 8);
    let r = Rect { x: d.bar * 5 / 2, y: d.top + d.bar / 4, w, h: h + edge };
    let first = menu_begin(d, r);
    d.bar_hits.retain(|(_, t)| !in_menu(t));
    let s = Rect { x: r.x + edge, y: r.y + edge, w: r.w - 2 * edge, h: r.h - 2 * edge };
    SPOTS.lock()[PILL as usize] = s;
    draw_wide(d, PILL);
    d.bar_hits.push((r, Target::Level(PILL)));
    menu_end(d, first);
}

/// Control Centre's volume slider.
pub(super) fn draw_cc(d: &mut Desk, r: Rect) {
    SPOTS.lock()[CC_VOLUME as usize] = r;
    draw_wide(d, CC_VOLUME);
    d.bar_hits.push((r, Target::Level(CC_VOLUME)));
}

fn draw_wide(d: &Desk, k: u8) {
    let r = SPOTS.lock()[k as usize];
    let bright = k == PILL && BRIGHTNESS.load(Ordering::Relaxed);
    let (icon, v) = if bright { (ICON_SUN, power::brightness().unwrap_or(100).min(100) as usize) } else { (volume_icon(), heard()) };
    let label = match (k == PILL, MUTED.load(Ordering::Relaxed) != 0) {
        (true, _) => String::new(),
        (_, true) => String::from("Muted"),
        _ => format!("Volume {v}%"),
    };
    wide(d, r, v, if bright { 100 } else { loudest() as usize }, icon, &label);
}

/// A wide slider on a menu's glass: filled from the left, its icon in the round end.
/// It goes to `top`; above 100 it has another colour, and a mark shows where 100 is.
pub(super) fn wide(d: &Desk, r: Rect, percent: usize, top: usize, icon: usize, label: &str) {
    let small = d.small;
    let under = menu_frost_at(d, r.x + r.w / 2, r.y);
    // The glass under the slider first (its rounded ends show it).
    if let Some((a, _, frost)) = d.under.as_ref()
        && a.contains(r.x as i32, r.y as i32)
    {
        framebuffer::with_console(|c| {
            for y in r.y..r.y + r.h {
                let row = (y - a.y) * a.w + (r.x - a.x);
                c.write_rect(r.x, y, r.w, 1, &frost[row..row + r.w], false);
            }
        });
    }
    aa_round(r.x, r.y, r.w, r.h, r.h / 2, TRACK, under);
    // From one round end to the whole width, so every step of it shows.
    let full = if percent == 0 { 0 } else { r.h + (r.w - r.h) * percent.min(top) / top };
    let lit = if percent > 100 { LOUD } else { LIT };
    aa_round(r.x, r.y, full, r.h, r.h / 2, lit, under);
    if top > 100 {
        let (x, w, h) = (r.x + r.h + (r.w - r.h) * 100 / top, (r.h / 24).max(2), r.h / 5);
        let c = if percent >= 100 { DARK } else { colors::DIM };
        framebuffer::with_console(|con| {
            con.fill_rect(x - w, r.y, w, h, c);
            con.fill_rect(x - w, r.y + r.h - h, w, h, c);
        });
    }
    let s = r.h / 2;
    let (fg, bg) = if full > 0 { (DARK, lit) } else { (colors::TEXT, TRACK) };
    crate::icons::glyph(icon, r.x + r.h / 3, r.y + (r.h - s) / 2, s, fg, bg);
    let tx = r.x + r.h / 3 + s + r.h / 5;
    // The label may be half on the filled part: each half in the colour that shows there.
    framebuffer::with_console(|c| c.draw_text_split(tx, r.y + (r.h - small.val()) / 2, label, r.x + full, DARK, colors::TEXT, small, true));
}

// ---- touch ----

/// The value of slider `r` with a finger at `x` (its end is round, and as wide as high).
pub(super) fn percent_at(r: Rect, x: i32) -> i32 {
    ((x - (r.x + r.h / 2) as i32) * 100 / r.w.saturating_sub(r.h).max(1) as i32).clamp(0, 100)
}

/// The volume there: with the booster the slider holds on to 100% for a little way, so that
/// it is easy to find and nobody goes past it by a hair.
fn volume_at(r: Rect, x: i32) -> u8 {
    let v = percent_at(r, x) * loudest() as i32 / 100;
    if loudest() > 100 && (95..=105).contains(&v) { 100 } else { v as u8 }
}

/// On the pill or just beside it: the panel's heights come in ~8 mm steps, so a finger on
/// the pill can read as a little above or below it.
pub(super) fn near_pill(d: &Desk, x: i32, y: i32) -> bool {
    let Some(r) = d.panel.filter(|_| d.menu == MENU_LEVEL) else { return false };
    let b = d.bar as i32;
    let (x0, y0) = (r.x as i32, r.y as i32);
    (x0 - b / 2..x0 + r.w as i32 + b / 2).contains(&x) && (y0 - b / 2..y0 + r.h as i32 + b).contains(&y)
}

/// A finger in Control Centre. When it lands, the panel can report a height that is a whole
/// row off, and puts it right only once the finger moves (Surface, 2026-12-24: landed at
/// 356, really at 486), and the right height can come well after it began to slide. So until the height has settled, the finger
/// belongs to the slider it is over now, whatever it landed on (settled is: known to the
/// panel, `touch::blind`, and steady for a moment); then it stays with that one
/// while it drifts, and changes only when the height jumps (`cc_jumped`).
struct CcFinger {
    slot: usize,
    from: (i32, i32),
    at: (i32, i32),
    /// When it first moved (uptime ms), and the height last taken as steady, since when.
    moved: Option<u64>,
    steady: (i32, u64),
    settled: bool,
    /// The panel couldn't tell its height at the last move.
    blind: bool,
    /// Its latest heights (uptime ms, y), to tell a jump from a drift.
    heights: Vec<(u64, i32)>,
    /// Its slider follows it already.
    set: bool,
    before: Before,
}

/// Both values as the finger landed, to put back the one it didn't mean.
#[derive(Clone, Copy)]
struct Before {
    auto: bool,
    brightness: Option<u32>,
    volume: u8,
    muted: u8,
}

static CC_FINGER: Mutex<Option<CcFinger>> = Mutex::new(None);
/// The slider let go last: when (uptime) and where. The panel can lose a finger for a
/// moment; back right after, near there, it goes on with the same slider.
static CC_LAST: Mutex<Option<(u64, (i32, i32), Target)>> = Mutex::new(None);
const CC_BACK_MS: u64 = 250;
/// Steady for this long, a height counts as settled.
const CC_SETTLE_MS: u64 = 250;
/// Nothing follows the finger in its first moment: the height is still on its way.
const CC_HOLD_MS: u64 = 80;
/// A corrected height glides to its place within this time.
const CC_JUMP_MS: u64 = 500;

/// This far up or down is another row: more than one of the panel's ~69 px steps, less than
/// from one slider's middle to the other's.
fn cc_row(bar: i32) -> i32 {
    bar * 9 / 8
}

/// The menu bar's height while Control Centre is open, else 0 (the touch reader asks this
/// without waiting for the desktop).
static CC_OPEN: AtomicU32 = AtomicU32::new(0);

pub(super) fn cc_open(bar: usize) {
    CC_OPEN.store(bar as u32, Ordering::Relaxed);
}

/// The panel said the finger lifted, and one landed `dy` further up or down before that was
/// believed: is it a new touch? In Control Centre one that far away is on another slider.
/// Joined with the last, it went on moving that one (Surface, 2026-12-24).
pub fn new_touch(dy: i32) -> bool {
    let bar = CC_OPEN.load(Ordering::Relaxed) as i32;
    bar != 0 && dy.abs() >= cc_row(bar)
}

/// The height changed by most of a row (more than one of the panel's ~69 px steps) in a
/// moment: the panel put it right. A finger sliding sideways drifts slower than that.
fn cc_jumped(heights: &mut Vec<(u64, i32)>, now: u64, y: i32, bar: i32) -> bool {
    heights.push((now, y));
    // The newest one from before that time stays, to compare with.
    while heights.len() > 2 && heights[1].0 + CC_JUMP_MS <= now {
        heights.remove(0);
    }
    heights.iter().any(|(_, was)| (y - was).abs() >= cc_row(bar))
}

/// The slider nearest to `y`, up to `reach` above or below it.
fn cc_nearest(d: &Desk, x: i32, y: i32, reach: i32) -> Option<Target> {
    d.bar_hits
        .iter()
        .filter(|(r, t)| matches!(t, Target::CcSlider | Target::Level(CC_VOLUME)) && x >= r.x as i32 && x < (r.x + r.w) as i32)
        .map(|(r, t)| ((r.y as i32 - y).max(y - (r.y + r.h) as i32 + 1).max(0), *t))
        .filter(|(far, _)| *far <= reach)
        .min_by_key(|(far, _)| *far)
        .map(|(_, t)| t)
}

/// A finger lands in Control Centre, on `t`: what it presses.
pub(super) fn cc_down(d: &Desk, slot: usize, x: i32, y: i32, t: Option<Target>) -> Option<Target> {
    let back = CC_LAST.lock().take().filter(|(ms, (x0, y0), _)| {
        // Less than from one slider's middle to the other's: that is a new touch.
        let b = d.bar as i32;
        time::uptime_ms() < ms + CC_BACK_MS && (x - x0).abs() < 2 * b && (y - y0).abs() < cc_row(b)
    });
    let on = |(r, h): &(Rect, Target)| r.contains(x, y) && in_menu(h);
    let t = match back {
        Some((_, _, slider)) => Some(slider),
        // Between two things: a slider, if one is right there.
        None if !d.bar_hits.iter().any(on) => cc_nearest(d, x, y, d.bar as i32 / 2).or(t),
        None => t,
    };
    let now = time::uptime_ms();
    let back = back.is_some();
    *CC_FINGER.lock() = Some(CcFinger {
        slot,
        from: (x, y),
        at: (x, y),
        moved: None,
        steady: (y, now),
        settled: back,
        blind: false,
        heights: alloc::vec![(now, y)],
        set: back,
        before: Before {
            auto: AUTO_BRIGHT.load(Ordering::Relaxed),
            brightness: power::brightness(),
            volume: VOLUME.load(Ordering::Relaxed),
            muted: MUTED.load(Ordering::Relaxed),
        },
    });
    t
}

/// Where the finger in Control Centre landed and is now, for the log.
pub(super) fn cc_finger(slot: usize) -> String {
    CC_FINGER.lock().as_ref().filter(|f| f.slot == slot).map(|f| format!(", finger from {:?} to {:?}", f.from, f.at)).unwrap_or_default()
}

/// A finger landed elsewhere.
pub(super) fn cc_forget(slot: usize) {
    CC_FINGER.lock().take_if(|f| f.slot == slot);
}

fn is_cc_slider(t: Option<Target>) -> bool {
    matches!(t, Some(Target::CcSlider | Target::Level(CC_VOLUME)))
}

/// A finger that landed in Control Centre moves. False when it isn't on a slider.
pub(super) fn cc_move(d: &mut Desk, slot: usize, x: i32, y: i32) -> bool {
    let was = d.pressed[slot];
    let now = time::uptime_ms();
    let (follow, before) = {
        let mut g = CC_FINGER.lock();
        let Some(f) = g.as_mut().filter(|f| f.slot == slot) else { return is_cc_slider(was) };
        f.at = (x, y);
        let moved = *f.moved.get_or_insert(now);
        let blind = crate::touch::blind(slot);
        if blind || f.blind {
            f.settled = false;
            f.steady = (y, now);
        }
        f.blind = blind;
        let jumped = cc_jumped(&mut f.heights, now, y, d.bar as i32);
        if !f.settled || (jumped && is_cc_slider(was)) {
            if (y - f.steady.0).abs() > d.bar as i32 / 4 {
                f.steady = (y, now);
            }
            // From a button only when it slides sideways: a tap's wobble stays a tap.
            if is_cc_slider(was) || (x - f.from.0).abs() > d.bar as i32 / 2 {
                if let Some(t) = cc_nearest(d, x, y, 0) {
                    d.pressed[slot] = Some(t);
                    if Some(t) != was {
                        f.heights = alloc::vec![(now, y)];
                    }
                }
            }
            f.settled = is_cc_slider(d.pressed[slot]) && now >= f.steady.1.max(moved) + CC_SETTLE_MS;
        }
        f.set |= now >= moved + CC_HOLD_MS;
        (f.set, f.before)
    };
    let t = d.pressed[slot];
    if t != was {
        // The slider it seemed to be on gets its value back, a button isn't pressed.
        match was {
            Some(Target::CcSlider) => {
                if let Some(b) = before.brightness {
                    power::set_brightness(b);
                }
                AUTO_BRIGHT.store(before.auto, Ordering::Relaxed);
            }
            Some(Target::Level(_)) => {
                VOLUME.store(before.volume, Ordering::Relaxed);
                MUTED.store(before.muted, Ordering::Relaxed);
            }
            _ => {}
        }
        draw_panel(d);
    }
    if !is_cc_slider(t) {
        return false;
    }
    if let Some(t) = t.filter(|_| follow) {
        cc_set(d, t, x);
    }
    true
}

/// The finger has gone; `t` is what it pressed.
pub(super) fn cc_up(d: &mut Desk, slot: usize, t: Target) {
    let Some(f) = CC_FINGER.lock().take_if(|f| f.slot == slot) else { return };
    if !f.set {
        // A tap, or a very short slide: the value there.
        cc_set(d, t, f.at.0);
    }
    // For telling a mixed-up slider from a missed one on the real panel.
    let what = if t == Target::CcSlider { "brightness" } else { "volume" };
    crate::println!("control centre: {what} slider, finger from {:?} to {:?}", f.from, f.at);
    *CC_LAST.lock() = Some((time::uptime_ms(), f.at, t));
    keep();
}

fn cc_set(d: &mut Desk, t: Target, x: i32) {
    match t {
        Target::CcSlider => cc_slider_set(d, x),
        Target::Level(k) => touch(d, k, x, false),
        _ => {}
    }
}

/// A finger on slider `k` at `x`; `lift`: it has gone.
pub(super) fn touch(d: &mut Desk, k: u8, x: i32, lift: bool) {
    let r = SPOTS.lock()[(k as usize).min(1)];
    if lift {
        CHANGED_AT.store(time::uptime_ms(), Ordering::Relaxed);
        keep();
        return;
    }
    if r.w == 0 {
        return;
    }
    let v = percent_at(r, x);
    if k == PILL && BRIGHTNESS.load(Ordering::Relaxed) {
        AUTO_BRIGHT.store(false, Ordering::Relaxed);
        power::set_brightness(v.max(5) as u32);
    } else {
        MUTED.store(0, Ordering::Relaxed);
        VOLUME.store(volume_at(r, x), Ordering::Relaxed);
    }
    // Only the slider changes: draw it alone.
    framebuffer::with_console(|c| c.set_hidden(true));
    framebuffer::with_console(|c| c.set_over(true));
    draw_wide(d, k);
    framebuffer::with_console(|c| c.set_over(false));
    framebuffer::with_console(|c| {
        c.set_hidden(false);
        c.show_rect(r.x, r.y, r.w, r.h + 2);
    });
}

/// The same for a slider of Settings' Sound page, which draws itself: it is `r`.
pub(super) fn slid(k: u8, r: Rect, x: i32, lift: bool) {
    match k {
        _ if lift => keep(),
        PAGE_MIC => MIC_LEVEL.store(percent_at(r, x) as u8, Ordering::Relaxed),
        PAGE_VOLUME => {
            // The Mute switch goes off too.
            MUTED.store(0, Ordering::Relaxed);
            VOLUME.store(volume_at(r, x), Ordering::Relaxed);
        }
        _ => {}
    }
}

// ---- trying the microphone (Settings > Sound) ----

pub(crate) static LISTENING: AtomicBool = AtomicBool::new(false);
pub(crate) static NOW: AtomicU8 = AtomicU8::new(0);
pub(crate) static WHY_NOT: Mutex<String> = Mutex::new(String::new());

fn listening() -> bool {
    LISTENING.load(Ordering::Relaxed)
}

/// Loudness for the meter: 0 at -54 dB and below, 100 at full level.
fn loudness(sound: &[[i16; 2]]) -> u8 {
    let peak = sound.iter().flatten().map(|v| v.unsigned_abs() as u32).max().unwrap_or(0).max(1);
    let l = peak.ilog2();
    // Sixteenths of a doubling (6 dB).
    let fine = (l * 16 + (((peak as u64) << 4 >> l) as u32 & 15)) as i32;
    ((fine - 6 * 16) * 100 / (9 * 16)).clamp(0, 100) as u8
}

/// Show the microphone's level on the Sound page for a while, or stop doing so.
pub(super) fn try_mic() {
    if LISTENING.swap(true, Ordering::SeqCst) {
        LISTENING.store(false, Ordering::SeqCst);
        return;
    }
    WHY_NOT.lock().clear();
    crate::sched::spawn_named("Microphone test", || {
        match crate::sound::Mic::open("Settings") {
            Err(e) => *WHY_NOT.lock() = e,
            Ok(mut mic) => {
                let until = time::uptime_ms() + 20_000;
                let mut heard = Vec::new();
                while listening() && time::uptime_ms() < until {
                    crate::sched::sleep_ms(60);
                    heard.clear();
                    mic.read(&mut heard);
                    // Up at once, down gently.
                    let now = loudness(&heard).max(NOW.load(Ordering::Relaxed).saturating_sub(6));
                    NOW.store(now, Ordering::Relaxed);
                    if view() != View::Settings || !settings::on_sound_page() {
                        break;
                    }
                }
            }
        }
        LISTENING.store(false, Ordering::SeqCst);
        NOW.store(0, Ordering::Relaxed);
        settings::redraw_soon();
    });
}
