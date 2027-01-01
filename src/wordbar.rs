//! Word suggestions beside the text box being typed in, in every app and with every
//! keyboard: a small bar over everything with up to three words. A tap takes one, or Alt
//! with its number on a real keyboard.
//!
//! Whoever draws a text box says where its caret is and what stands before it: fieldui.rs
//! for the desktop's own, Zarus OS's programs in their reports ("spot ..." lines), the
//! browser and Wine's display driver with LzWords (typing.rs). Never for a password. The bar
//! comes only when that text grows or shrinks by typing, not when a box opens.
//!
//! The word taken is typed: Backspaces and letters go the way of a real keyboard's keys, so
//! no app needs to know of the bar. (The on-screen keys of the Text Editor and the browser
//! have a row of words of their own, apps/editor/src/suggest.rs.)

use super::*;
use crate::typing;
use crate::xhci::{Key, MOD_ALT};
use words::{Helper, LOOK};

/// How long the bar stays after the last letter, and after a finger went down elsewhere (it
/// may have been on a letter of the on-screen keys).
const STAY_MS: u64 = 8000;
const TAPPED_MS: u64 = 500;
/// The longest wait for a word taken to stand in the text.
const TAKEN_MS: u64 = 1000;
const LOOK_MS: u64 = 30;
/// Fewer letters say too little.
const LETTERS: usize = 2;
/// The most letters typed between two looks.
const BURST: usize = 6;

/// Whose text box it is, which says what its place is measured from.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Whose {
    Desktop,
    /// One of our programs (its number in `progwin::ALL`).
    Program(u8),
    /// A Windows program's window. It tells of typing only.
    Window(u64),
}

/// The caret in a text box.
#[derive(Clone, PartialEq)]
pub(crate) struct Spot {
    pub whose: Whose,
    /// The caret's top, and how tall it is.
    pub x: i32,
    pub y: i32,
    pub h: i32,
    /// The bar goes over it (what is below matters more).
    pub over: bool,
    /// Sentences, not a name or a search: a space follows the word taken.
    pub prose: bool,
    /// Words typed here may be learned.
    pub learn: bool,
    pub before: String,
    pub after: Option<char>,
}

impl Spot {
    /// "X Y H OVER PROSE LEARN\tBEFORE\tAFTER", as programs write it.
    pub(crate) fn read(whose: Whose, t: &str) -> Option<Spot> {
        let mut p = t.splitn(3, '\t');
        let n: Vec<i32> = p.next()?.split(' ').map(str::parse).collect::<Result<_, _>>().ok()?;
        let [x, y, h, over, prose, learn] = n[..] else { return None };
        Some(Spot { whose, x, y, h, over: over != 0, prose: prose != 0, learn: learn != 0, before: tail(p.next()?), after: p.next().and_then(|t| t.chars().next()) })
    }
}

/// The last letters of `t`, all the suggestions look at (cut at a space: a cut word looks
/// like a whole one).
fn tail(t: &str) -> String {
    let Some((from, _)) = t.char_indices().rev().nth(LOOK) else { return String::from(t) };
    String::from(t[from..].split_once(' ').map_or("", |(_, t)| t))
}

struct State {
    /// What was said since the last look (Some(None): no text box has the caret).
    new: Option<Option<Spot>>,
    on: Option<Spot>,
    /// What was in front then.
    front: (View, bool),
    /// The words on screen, and where.
    shown: Vec<(Rect, String)>,
    until: u64,
    /// A sign was just typed for the person: the text changes by more than a letter.
    expect: bool,
    /// The word just taken, and how long to wait until the text ends with it: it is typed
    /// letter by letter, which asks for no new words.
    taken: Option<(String, u64)>,
    /// The space after it gives way to a sign.
    spaced: bool,
    /// A key was pressed whose letter no text box has shown yet.
    owed: bool,
    pressed: Option<(usize, usize)>,
    watching: bool,
}

static STATE: Mutex<State> = Mutex::new(State { new: None, on: None, front: (View::Home, false), shown: Vec::new(), until: 0, expect: false, taken: None, spaced: false, owed: false, pressed: None, watching: false });
/// Finds the words; its offers are those of `State::on`. Locked before `STATE`, never after.
static HELP: Mutex<Option<(u32, Helper<'static>)>> = Mutex::new(None);
/// The keys being typed now are ours: no sign that a real keyboard is in use.
static OURS: AtomicBool = AtomicBool::new(false);

pub(super) fn ours() -> bool {
    OURS.load(Ordering::Relaxed)
}

// ---- where the caret is ----

/// The desktop draws text box `f` with its caret at (x, y), `h` tall. (The screen is locked.)
pub(super) fn on_screen(f: &Field, x: usize, y: usize, h: usize) {
    let Some((before, after)) = f.around() else { return nowhere() };
    say(Some(Spot { whose: Whose::Desktop, x: x as i32, y: y as i32, h: h as i32, over: true, prose: false, learn: false, before: tail(before), after }));
}

pub(super) fn nowhere() {
    say(None);
}

/// `whose` text box lost the caret.
pub(crate) fn gone(whose: Whose) {
    if STATE.lock().on.as_ref().is_some_and(|s| s.whose == whose) {
        say(None);
    }
}

pub(crate) fn say(spot: Option<Spot>) {
    let mut s = STATE.lock();
    if s.new.is_none() && s.on == spot {
        return;
    }
    s.new = Some(spot);
    wake(s);
}

fn wake(mut s: spin::MutexGuard<State>) {
    if !core::mem::replace(&mut s.watching, true) {
        drop(s);
        crate::sched::spawn_named("Word suggestions", watch);
    }
}

/// While there is something to show or to wait for.
fn watch() {
    loop {
        look();
        let mut s = STATE.lock();
        if s.new.is_none() && s.shown.is_empty() {
            s.watching = false;
            return;
        }
        drop(s);
        crate::sched::sleep_ms(LOOK_MS);
    }
}

fn front() -> (View, bool) {
    (view(), SPOT_SHOWN.load(Ordering::Relaxed))
}

fn look() {
    let mut help = HELP.lock();
    let (new, was, expect) = {
        let mut s = STATE.lock();
        let Some(new) = s.new.take() else {
            let over = time::uptime_ms() >= s.until || s.front != front() || crate::power::asleep();
            drop(s);
            if over {
                hide();
            }
            return;
        };
        (s.front, s.owed) = (front(), false);
        if let Some((word, until)) = &s.taken {
            let there = new.as_ref().is_none_or(|n| n.before.ends_with(word.as_str()));
            if there || time::uptime_ms() < *until {
                if there {
                    s.taken = None;
                }
                s.on = new;
                drop(s);
                return hide();
            }
            s.taken = None;
        }
        (new.clone(), core::mem::replace(&mut s.on, new), core::mem::take(&mut s.expect))
    };
    let Some(new) = new else { return hide() };
    let was = was.filter(|w| w.whose == new.whose);
    if was.as_ref().is_some_and(|w| w.before == new.before && w.after == new.after && !expect) {
        // (Drawn again. Elsewhere: it was scrolled or moved.)
        if was.is_some_and(|w| (w.x, w.y) != (new.x, new.y)) {
            hide();
        }
        return;
    }
    let typed = expect || matches!(new.whose, Whose::Window(_)) || was.as_ref().is_some_and(|w| near(&w.before, &new.before));
    let Some((wants, version)) = typing::wants().filter(|_| typed) else { return hide() };
    if help.as_ref().is_none_or(|h| h.0 != version) {
        let mut h = Helper::new(crate::sysfiles::get(crate::sysfiles::WORDS).unwrap_or(&[]));
        (h.learned, h.others) = (typing::words(), true);
        *help = Some((version, h));
    }
    let Some((_, h)) = help.as_mut() else { return };
    h.wants = wants & !words::CORRECT;
    // A word was finished: it may be one to learn.
    if let (true, Some(w)) = (new.learn, &was)
        && let Some(c) = new.before.strip_prefix(w.before.as_str()).and_then(|t| Some(t.chars().next()?).filter(|c| t.len() == c.len_utf8()))
    {
        h.typed(&w.before, w.after, c);
        typing::keep(&h.lessons());
    }
    let word = new.before.chars().rev().take_while(|c| c.is_ascii_alphabetic() || *c == '\'').count();
    let offers: Vec<String> = if word < LETTERS || wants & words::SUGGEST == 0 { Vec::new() } else { h.look(&new.before, new.after).iter().map(|o| o.text.clone()).collect() };
    if offers.is_empty() { hide() } else { show(&new, offers) }
}

/// Is `b` what `a` becomes by a few letters or Backspaces? (Either may have lost its
/// beginning.)
fn near(a: &str, b: &str) -> bool {
    let grew = |a: &str, b: &str| {
        let mut ends = b.char_indices().rev().map(|c| &b[..c.0]).take(BURST);
        ends.any(|t| if t.len() < LOOK / 2 || a.len() < LOOK / 2 { t == a } else { t.ends_with(a) || a.ends_with(t) })
    };
    grew(a, b) || grew(b, a)
}

// ---- the bar ----

fn hide() {
    let was = core::mem::take(&mut STATE.lock().shown);
    if !was.is_empty() {
        framebuffer::with_console(|c| c.set_words(None));
    }
}

fn show(spot: &Spot, words: Vec<String>) {
    let Some((small, bar, sw, sh, at)) = DESK.lock().as_ref().map(|d| (d.small, d.bar, d.sw, d.sh, on_desk(d, spot))) else { return };
    let Some((x, y, tall)) = at else { return hide() };
    let (h, gap, pad) = (small.val() + bar * 2 / 5, bar / 6, bar / 3);
    // The number to press with Alt, where there are keys to press.
    let numbers = ui::physical_keyboard_in_use();
    let room = sw.saturating_sub(2 * gap);
    let mut cells: Vec<framebuffer::WordCell> = Vec::new();
    let mut w = 0;
    for (k, text) in words.into_iter().enumerate() {
        let number = numbers.then_some((b'1' + k as u8) as char);
        let one = 2 * pad + framebuffer::text_width(&text, small, false) + number.map_or(0, |_| framebuffer::text_width("1", small, false) + pad / 2);
        if w + one > room {
            break;
        }
        cells.push(framebuffer::WordCell { x: w, w: one, number, text });
        w += one;
    }
    let low = ui::keyboard_top().unwrap_or(sh) as i32;
    let (over, under) = (y - (gap + h) as i32, y + tall + gap as i32);
    let top = if over >= 0 && (spot.over || under + h as i32 > low) { over } else { under };
    let (left, top) = ((x - pad as i32).clamp(gap as i32, (sw - w - gap).max(gap) as i32) as usize, top.clamp(0, (sh - h) as i32) as usize);
    let hits = cells.iter().map(|c| (Rect { x: left + c.x, y: top, w: c.w, h }, c.text.clone())).collect();
    {
        let mut s = STATE.lock();
        // More was typed meanwhile: those words are on their way.
        if s.new.is_some() && !s.shown.is_empty() {
            return;
        }
        (s.shown, s.until) = (hits, time::uptime_ms() + STAY_MS);
    }
    framebuffer::with_console(|c| c.set_words(Some((&cells, left, top, w, h, pad, small))));
}

/// Where the caret is on the screen. None: its window isn't in front.
fn on_desk(d: &Desk, s: &Spot) -> Option<(i32, i32, i32)> {
    match s.whose {
        Whose::Desktop => Some((s.x, s.y, s.h)),
        Whose::Program(k) => progwin::of_view(view()).filter(|p| core::ptr::eq(*p, progwin::ALL[k as usize])).map(|_| (s.x + d.win.x as i32, s.y + d.win.y as i32, s.h)),
        Whose::Window(id) => winapp::on_desk(d, id, s.x, s.y, s.h),
    }
}

/// The words on screen (for tests).
pub(super) fn shown() -> Vec<(Rect, String)> {
    STATE.lock().shown.clone()
}

/// `uitest reset`: nothing was typed.
pub(super) fn reset() {
    let mut s = STATE.lock();
    (s.new, s.on, s.until, s.expect, s.taken, s.spaced, s.owed) = (None, None, 0, false, None, false, false);
}

// ---- taking a word ----

/// Type word `k` in place of the one begun.
fn take(k: usize) {
    let e = {
        let mut help = HELP.lock();
        let mut s = STATE.lock();
        let (Some((_, h)), Some(on)) = (help.as_mut(), s.on.clone()) else { return };
        if s.new.is_some() || s.owed || k >= s.shown.len() {
            return; // (more was typed since those words were shown)
        }
        let Some(mut e) = h.pick(&on.before, k) else { return };
        if on.learn {
            typing::keep_soon(h.lessons());
        }
        h.lessons();
        if !on.prose {
            e.text.truncate(e.text.trim_end().len());
        }
        (s.until, s.taken, s.spaced) = (0, Some((e.text.clone(), time::uptime_ms() + TAKEN_MS)), on.prose);
        e
    };
    (0..e.back).for_each(|_| press(Key::Backspace));
    e.text.chars().for_each(|c| press(Key::Char(c)));
}

/// A key for whatever is typed in now.
fn press(key: Key) {
    OURS.store(true, Ordering::Relaxed);
    if !spotlight_key(key) {
        sheet_key(key);
    }
    OURS.store(false, Ordering::Relaxed);
}

/// A key of a real keyboard, before anything else gets it. True: it was for the bar.
pub fn key(key: Key) -> bool {
    let mut s = STATE.lock();
    let spaced = core::mem::take(&mut s.spaced);
    s.taken = None;
    match key {
        Key::Shortcut(MOD_ALT, code @ 0x1E..=0x20) if !s.shown.is_empty() => {
            drop(s);
            take(code as usize - 0x1E);
            return true;
        }
        Key::Char('.' | ',' | '!' | '?' | ';' | ':' | ')') if spaced => {
            (s.expect, s.owed) = (true, true);
            drop(s);
            press(Key::Backspace);
        }
        // (What these do to the text shows when it is drawn.)
        Key::Char(_) | Key::Backspace => s.owed = true,
        Key::Media(_) => {}
        _ => s.until = 0,
    }
    false
}

/// Fingers and the pointer's button go here first. True: taken.
pub fn touch(event: TouchEvent) -> bool {
    let mut s = STATE.lock();
    match event {
        TouchEvent::Down { slot, x, y } => {
            let hit = s.shown.iter().position(|(r, _)| r.contains(x, y));
            if let Some(k) = hit {
                s.pressed = Some((slot, k));
                return true;
            }
            s.spaced = false;
            s.until = s.until.min(time::uptime_ms() + TAPPED_MS);
            false
        }
        TouchEvent::Move { slot, .. } => s.pressed.is_some_and(|p| p.0 == slot),
        TouchEvent::Up { slot } => {
            let Some((_, k)) = s.pressed.take_if(|p| p.0 == slot) else { return false };
            drop(s);
            take(k);
            true
        }
    }
}
