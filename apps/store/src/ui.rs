//! zStore's window: Home, All apps, Updates, the page of an app.

use crate::Host;
use crate::canvas::{Canvas, Fonts, Icon, Rect, Seg, rect};
use crate::fetch::{Done, Fetcher};
use crate::field::{self, Clip, Field};
use crate::keys::{self, Cap, Key};
use crate::model::{self, Apps, Item, Shot};
use crate::pics::{self, Pic};
use std::collections::HashMap;
use std::fmt::Write;

pub const ACCENT: u32 = 0x0A84FF;
const WHITE: u32 = 0xFFFFFF;
const BG: u32 = 0x101218;
const SIDE: u32 = 0x1A1D25;
const CARD: u32 = 0x1D2029;
const FIELD: u32 = 0x272B35;
const GREY: u32 = 0x31353F;
const EDGE: u32 = 0x2C303B;
const TEXT: u32 = 0xEDEFF4;
const DIM: u32 = 0x9BA1AF;
const GREEN: u32 = 0x34C759;
const RED: u32 = 0xFF453A;

const HOME: [Seg; 7] = [(4., 11.5, 12., 4.5), (12., 4.5, 20., 11.5), (6., 10., 6., 19.5), (6., 19.5, 18., 19.5), (18., 19.5, 18., 10.), (10., 19.5, 10., 14.), (14., 19.5, 14., 14.)];
#[rustfmt::skip]
const GRID: [Seg; 16] = [
    (4., 4., 10., 4.), (10., 4., 10., 10.), (10., 10., 4., 10.), (4., 10., 4., 4.), (14., 4., 20., 4.), (20., 4., 20., 10.), (20., 10., 14., 10.), (14., 10., 14., 4.),
    (4., 14., 10., 14.), (10., 14., 10., 20.), (10., 20., 4., 20.), (4., 20., 4., 14.), (14., 14., 20., 14.), (20., 14., 20., 20.), (20., 20., 14., 20.), (14., 20., 14., 14.),
];
const ARROW: [Seg; 4] = [(5., 4., 19., 4.), (12., 8., 12., 20.), (12., 8., 7., 13.), (12., 8., 17., 13.)];
const PAGES: [(&str, &[Seg]); 3] = [("Home", &HOME), ("All apps", &GRID), ("Updates", &ARROW)];

/// How long a list is good before zStore asks again by itself.
const FRESH_MS: u64 = 6 * 3600 * 1000;
/// How often it looks whether an app was opened or closed.
const LOOK_MS: u64 = 1000;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Act {
    Nothing,
    Search,
    ClearSearch,
    Page(u8),
    /// The page of app n, and back from it.
    App(usize),
    Leave,
    /// Open, update or install app n; stop that; go back to the version before.
    Main(usize),
    Stop(usize),
    Before(usize),
    UpdateAll,
    Check,
    /// The row of pictures.
    Shots,
    Key(Key),
    Close,
    Again,
    /// Take app n away: ask first, then do it.
    Remove(usize),
    Gone,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Drag {
    Tap,
    Rows,
    Shots,
    Field,
    Done,
}

struct Press {
    slot: u32,
    act: Act,
    drag: Drag,
    from: (i32, i32),
    last: (i32, i32),
    moved: u64,
    speed: f32,
    again: u64,
}

/// Said over the window: an app wasn't what it should be, or shall it be removed?
struct Sheet {
    id: String,
    title: String,
    text: Vec<String>,
    remove: bool,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Cmd {
    Home,
    All,
    Updates,
    Search,
    Check,
    /// The page of the app the desktop names.
    Page,
}
impl Cmd {
    /// (The order of `command` in src/storeapp.rs.)
    pub const ALL: [Cmd; 6] = [Cmd::Home, Cmd::All, Cmd::Updates, Cmd::Search, Cmd::Check, Cmd::Page];
}

pub struct App {
    w: i32,
    h: i32,
    /// The screen's shorter side: everything is sized by it.
    short: i32,
    fonts: Fonts,
    raw: String,
    apps: Apps,
    fetch: Fetcher,
    page: u8,
    /// The app whose page is open.
    open: Option<String>,
    search: Field,
    typing: bool,
    keys: bool,
    keys_page: u8,
    shift: bool,
    box_text: i32,
    spot: String,
    scroll: i32,
    scroll_max: i32,
    shots: i32,
    shots_max: i32,
    fling: Option<(Drag, f32, u64)>,
    press: Option<Press>,
    hits: Vec<(Rect, Act)>,
    sheet: Option<Sheet>,
    /// The app whose page is wanted, until the list has it.
    wanted: String,
    /// Why something didn't work, by app; "" is the list.
    errors: HashMap<String, String>,
    checked: String,
    checked_at: u64,
    looked: u64,
    icons: HashMap<(String, i32), Option<Vec<u32>>>,
    /// Pictures by address: as they came (None: not good), and at the sizes shown.
    large: HashMap<String, Option<Pic>>,
    small: HashMap<(String, i32, i32), Pic>,
    percent: u64,
    pace: Pace,
    /// Apps that brought along what they need: (app, what, its size).
    brought: Vec<(String, String, u64)>,
    dirty: bool,
}

/// An app on its way, with what comes before it because it needs that.
pub(crate) struct Coming {
    /// What is fetched right now, and the how-manyth of two it is (0: there is only one).
    pub name: String,
    pub step: u8,
    /// Bytes of all of it (0 of 0: it waits for other apps).
    pub at: u64,
    pub size: u64,
    /// What is fetched right now has come and is looked at.
    pub checks: bool,
}
impl Coming {
    pub fn percent(&self) -> u64 {
        self.at.min(self.size) * 100 / self.size.max(1)
    }
}

/// How fast bytes come: measured about once a second.
#[derive(Default)]
struct Pace {
    id: String,
    since: u64,
    time: u64,
    at: u64,
    /// Bytes a second.
    speed: f32,
}

struct Board<'a>(&'a mut dyn Host);
impl Clip for Board<'_> {
    fn get(&mut self) -> Option<String> {
        self.0.paste()
    }
    fn set(&mut self, t: &str) {
        self.0.copy(t);
    }
}

impl App {
    pub fn new(host: &mut dyn Host, short: i32) -> App {
        let mut a = App {
            w: 1,
            h: 1,
            short,
            fonts: Fonts::new(),
            raw: String::new(),
            apps: Apps::default(),
            fetch: Fetcher::default(),
            page: 0,
            open: None,
            search: Field::default(),
            typing: false,
            keys: false,
            keys_page: 0,
            shift: false,
            box_text: 0,
            spot: String::new(),
            scroll: 0,
            scroll_max: 0,
            shots: 0,
            shots_max: 0,
            fling: None,
            press: None,
            hits: vec![],
            sheet: None,
            wanted: String::new(),
            errors: HashMap::new(),
            checked: String::new(),
            checked_at: 0,
            looked: 0,
            icons: HashMap::new(),
            large: HashMap::new(),
            small: HashMap::new(),
            percent: 0,
            pace: Pace::default(),
            brought: vec![],
            dirty: true,
        };
        a.wanted = host.page();
        a.look(host);
        a.check();
        a
    }

    fn s(&self, v: i32) -> i32 {
        v * self.short / 1200
    }

    /// What there is now.
    fn look(&mut self, host: &mut dyn Host) {
        self.looked = host.now();
        let t = host.apps();
        if t != self.raw {
            self.apps = model::read(&t);
            self.raw = t;
            self.dirty = true;
        }
        if let Some(n) = self.apps.items.iter().position(|i| i.id == self.wanted) {
            self.wanted.clear();
            self.search.clear();
            self.act(host, Act::App(n));
        }
    }

    fn check(&mut self) {
        if self.apps.open && !self.fetch.list_coming() {
            self.errors.remove("");
            self.fetch.want_list();
            self.dirty = true;
        }
    }

    pub fn redraw(&mut self) {
        self.dirty = true;
        self.icons.clear();
    }

    pub fn resize(&mut self, w: i32, h: i32) {
        (self.w, self.h, self.dirty) = (w, h, true);
    }

    fn item(&self, n: usize) -> Option<&Item> {
        self.apps.items.get(n)
    }

    fn updates(&self) -> Vec<usize> {
        (0..self.apps.items.len()).filter(|&n| self.apps.items[n].can_update()).collect()
    }

    fn go(&mut self, page: u8) {
        (self.page, self.open, self.scroll, self.shots, self.fling) = (page, None, 0, 0, None);
        self.dirty = true;
        // (An app opened from here: its pictures are wanted first.)
        self.want_shots();
    }

    fn want_shots(&mut self) {
        let item = match &self.open {
            Some(id) => self.apps.items.iter().find(|i| i.id == *id),
            None if self.page == 0 => self.apps.items.first(),
            None => None,
        };
        let all: Vec<Shot> = item.map(|i| i.shots.clone()).unwrap_or_default();
        let most = if self.open.is_some() { all.len() } else { 1 };
        self.fetch.want_shots(all.into_iter().take(most).filter(|s| !self.large.contains_key(&s.url)).collect());
    }

    pub fn command(&mut self, host: &mut dyn Host, c: Cmd) {
        match c {
            Cmd::Home => self.go(0),
            Cmd::All => self.go(1),
            Cmd::Updates => self.go(2),
            Cmd::Search => (self.typing, self.dirty) = (true, true),
            Cmd::Check => self.check(),
            Cmd::Page => {
                self.wanted = host.page();
                self.look(host);
            }
        }
    }

    // ---- what happens ----

    fn act(&mut self, host: &mut dyn Host, a: Act) {
        self.dirty = true;
        match a {
            Act::Page(p) => {
                self.search.clear();
                self.go(p);
            }
            Act::App(n) => {
                (self.open, self.scroll, self.shots) = (self.item(n).map(|i| i.id.clone()), 0, 0);
                self.want_shots();
            }
            Act::Leave => self.go(self.page),
            Act::ClearSearch => {
                self.search.clear();
                self.scroll = 0;
            }
            Act::Main(n) => {
                let Some(i) = self.item(n).cloned() else { return };
                if i.can_update() || i.can_install() {
                    self.errors.remove(&i.id);
                    self.brought.retain(|b| b.0 != i.id);
                    if !i.needs.is_empty() {
                        self.errors.remove(&i.needs);
                        let size = self.apps.items.iter().find(|o| o.id == i.needs).map_or(0, |o| o.size);
                        // (One that the person asked for before goes on when this app is stopped.)
                        if self.fetch.app(&i.needs).is_none() {
                            self.brought.push((i.id.clone(), i.needs.clone(), size));
                        }
                        self.fetch.want_app(&i.needs);
                    }
                    self.fetch.want_app(&i.id);
                } else if !i.here.is_empty() && !i.addon {
                    host.open(&i.id);
                }
            }
            Act::Stop(n) => {
                if let Some(id) = self.item(n).map(|i| i.id.clone()) {
                    // What it brought along isn't wanted then either, and what needs it can't come.
                    let with: Vec<String> = self.brought.iter().filter(|b| b.0 == id || b.1 == id).map(|b| if b.0 == id { b.1.clone() } else { b.0.clone() }).collect();
                    for o in with.iter().chain([&id]) {
                        self.fetch.stop(host, o);
                    }
                    self.brought.retain(|b| b.0 != id && b.1 != id);
                }
            }
            Act::Before(n) => {
                let Some(id) = self.item(n).map(|i| i.id.clone()) else { return };
                match host.back(&id) {
                    Ok(()) => self.errors.remove(&id),
                    Err(e) => self.errors.insert(id, e),
                };
                self.look(host);
            }
            Act::UpdateAll => {
                for n in self.updates() {
                    self.act(host, Act::Main(n));
                }
            }
            Act::Check => self.check(),
            Act::Close => self.sheet = None,
            Act::Again => {
                if let Some(r) = self.sheet.take() {
                    self.fetch.want_app(&r.id);
                }
            }
            Act::Remove(n) => {
                let Some(i) = self.item(n).cloned() else { return };
                let text = vec!["Its files are deleted from this computer. What you saved in it stays, and zStore can bring it back.".into()];
                self.sheet = Some(Sheet { id: i.id, title: format!("Remove {}?", i.name), text, remove: true });
            }
            Act::Gone => {
                let Some(s) = self.sheet.take() else { return };
                match host.remove(&s.id) {
                    Ok(()) => self.errors.remove(&s.id),
                    Err(e) => self.errors.insert(s.id, e),
                };
                self.look(host);
            }
            Act::Nothing | Act::Search | Act::Shots | Act::Key(_) => {}
        }
    }

    fn done(&mut self, host: &mut dyn Host, d: Done) {
        self.dirty = true;
        match d {
            Done::List(r) => {
                match r {
                    Ok(()) => self.checked = host.time_of_day(),
                    Err(e) => {
                        self.errors.insert(String::new(), e);
                    }
                }
                self.checked_at = host.now();
                self.look(host);
                self.want_shots();
            }
            Done::App { id, refused, r } => {
                self.look(host);
                let Err(e) = r else { return };
                let i = self.apps.items.iter().find(|i| i.id == id).cloned().unwrap_or_default();
                if refused {
                    let had = !i.here.is_empty();
                    let rest = if had && i.room > 0 { format!("{} {} is still here and works as before.", i.name, i.here) } else if had { format!("The file was deleted. {} {} is still here and works as before.", i.name, i.here) } else { "The file was deleted.".into() };
                    self.sheet = Some(Sheet { id, remove: false, title: format!("{} wasn't {}", i.name, if had { "updated" } else { "installed" }), text: vec![e, rest] });
                } else {
                    self.errors.insert(id, e);
                }
            }
            Done::Shot(s, d) => {
                self.large.insert(s.url, d.and_then(|d| pics::read(&d)));
            }
        }
    }

    /// How far app `id` is, with what it brought along.
    pub(crate) fn coming(&self, id: &str) -> Option<Coming> {
        let own = self.fetch.app(id)?;
        let name = |id: &str| self.apps.items.iter().find(|i| i.id == id).map_or(String::new(), |i| i.name.clone());
        let c = |id: &str, step, at, size, part: (u64, u64)| Some(Coming { name: name(id), step, at, size, checks: part.1 > 0 && part.0 >= part.1 });
        let Some((_, first, size)) = self.brought.iter().find(|b| b.0 == id) else { return c(id, 0, own.0, own.1, own) };
        let all = |own: u64, first: u64| first + if own > 0 { own } else { self.apps.items.iter().find(|i| i.id == id).map_or(0, |i| i.size) };
        match self.fetch.app(first) {
            Some((0, 0)) => c(first, 1, 0, 0, (0, 0)),
            Some(f) => c(first, 1, f.0, all(0, f.1), f),
            None => c(id, 2, size + own.0, all(own.1, *size), own),
        }
    }

    /// "about 3 min left", once it is known how fast it comes.
    pub(crate) fn time_left(&self, c: &Coming) -> Option<String> {
        if self.pace.speed < 1.0 || self.pace.time < self.pace.since + 4000 || c.size == 0 {
            return None;
        }
        let s = (c.size.saturating_sub(c.at)) as f32 / self.pace.speed;
        Some(match s as u64 {
            0..=50 => "less than a minute left".into(),
            s @ 51..=3599 => format!("about {} min left", (s + 30) / 60),
            s => format!("about {} h left", (s + 1800) / 3600),
        })
    }

    fn keep_pace(&mut self, now: u64) {
        let Some((id, at)) = self.apps.items.iter().find_map(|i| self.fetch.app(&i.id).filter(|f| f.1 > 0).map(|f| (i.id.clone(), f.0))) else {
            return self.pace = Pace::default();
        };
        let p = &mut self.pace;
        if p.id != id || at < p.at {
            // (The next app comes as fast as the one before it.)
            *p = Pace { id, since: if p.speed > 0.0 { p.since } else { now }, time: now, at, speed: p.speed };
        } else if now >= p.time + 1000 {
            let speed = (at - p.at) as f32 * 1000.0 / (now - p.time) as f32;
            p.speed = if p.speed > 0.0 { p.speed * 0.85 + speed * 0.15 } else { speed };
            (p.time, p.at, self.dirty) = (now, at, true);
        }
    }

    pub fn tick(&mut self, host: &mut dyn Host) {
        let now = host.now();
        if now >= self.looked + LOOK_MS {
            self.look(host);
        }
        if self.checked_at != 0 && now >= self.checked_at + FRESH_MS {
            self.checked_at = now;
            self.check();
        }
        if let Some(d) = self.fetch.step(host) {
            self.done(host, d);
            self.brought.retain(|b| self.fetch.app(&b.0).is_some());
        }
        self.keep_pace(now);
        let percent = self.apps.items.iter().filter_map(|i| self.fetch.app(&i.id)).map(|(a, b)| a * 200 / b.max(1)).sum();
        if percent != self.percent {
            (self.percent, self.dirty) = (percent, true);
        }
        if let Some((d, v, t)) = self.fling {
            let dt = (now - t) as f32 / 1000.0;
            if dt > 0.0 {
                let on = self.scroll_by(d, (v * dt) as i32);
                let v = v * (1.0 - 2.2 * dt).max(0.0);
                self.fling = (on && v.abs() > 60.0).then_some((d, v, now));
            }
        }
        if let Some(p) = self.press.as_mut()
            && let Act::Key(k) = p.act
            && now >= p.again
            && !matches!(k, Key::Shift | Key::Page | Key::Hide | Key::Enter)
        {
            p.again = now + 60;
            self.press_key(host, k);
        }
        if self.dirty {
            self.draw(host);
        }
    }

    /// How long nothing needs to be done (ms).
    pub fn wait(&self) -> u32 {
        if self.dirty {
            0
        } else if self.fling.is_some() || self.fetch.busy() {
            4
        } else if self.press.is_some() || !self.fetch.idle() {
            20
        } else {
            LOOK_MS as u32
        }
    }

    // ---- fingers and keys ----

    fn scroll_by(&mut self, d: Drag, by: i32) -> bool {
        let (v, max) = match d {
            Drag::Rows => (&mut self.scroll, self.scroll_max),
            Drag::Shots => (&mut self.shots, self.shots_max),
            _ => return false,
        };
        let to = (*v + by).clamp(0, max);
        let changed = to != *v;
        *v = to;
        self.dirty |= changed;
        changed
    }

    fn find_hit(&self, x: i32, y: i32) -> Act {
        self.hits.iter().rev().find(|(r, _)| r.has(x, y)).map_or(Act::Nothing, |h| h.1)
    }

    pub fn down(&mut self, host: &mut dyn Host, slot: u32, x: i32, y: i32, keyboard: bool) {
        if self.press.is_some() {
            return; // (one finger at a time)
        }
        let now = host.now();
        self.dirty = true;
        let moving = self.fling.take().is_some();
        let act = self.find_hit(x, y);
        let mut drag = if moving { Drag::Done } else { Drag::Tap };
        if keyboard {
            self.keys = false;
        }
        match act {
            Act::Search => {
                (self.typing, self.keys, drag) = (true, !keyboard, Drag::Field);
                self.place_caret(x, false);
            }
            Act::Key(k) => {
                self.press_key(host, k);
                drag = Drag::Done;
            }
            Act::ClearSearch => drag = Drag::Tap,
            _ => (self.typing, self.keys) = (false, false),
        }
        self.press = Some(Press { slot, act, drag, from: (x, y), last: (x, y), moved: now, speed: 0.0, again: now + 500 });
    }

    pub fn moved(&mut self, host: &mut dyn Host, slot: u32, x: i32, y: i32) {
        let slop = self.s(14);
        let now = host.now();
        let Some(p) = self.press.as_mut().filter(|p| p.slot == slot) else { return };
        let (from, last) = (p.from, p.last);
        let (dx, dy) = (x - from.0, y - from.1);
        // (After a glide was stopped, the finger may scroll on.)
        if p.drag == Drag::Tap || p.drag == Drag::Done && !matches!(p.act, Act::Key(_)) {
            if dx.abs() + dy.abs() >= slop {
                let row = self.hits.iter().any(|(r, a)| *a == Act::Shots && r.has(from.0, from.1));
                p.drag = if self.sheet.is_some() {
                    Drag::Done
                } else if row && dx.abs() > dy.abs() {
                    Drag::Shots
                } else {
                    Drag::Rows
                };
                (p.last, p.moved) = ((x, y), now);
                self.dirty = true;
            }
            return;
        }
        let by = if p.drag == Drag::Shots { x - last.0 } else { y - last.1 };
        let dt = (now - p.moved).max(1) as f32 / 1000.0;
        p.speed = p.speed * 0.6 - by as f32 / dt * 0.4;
        (p.last, p.moved) = ((x, y), now);
        match p.drag {
            Drag::Field => self.place_caret(x, true),
            d => {
                self.scroll_by(d, -by);
            }
        }
    }

    pub fn up(&mut self, host: &mut dyn Host, slot: u32) {
        let Some(p) = self.press.take_if(|p| p.slot == slot) else { return };
        self.dirty = true;
        match p.drag {
            Drag::Tap if self.find_hit(p.last.0, p.last.1) == p.act => self.act(host, p.act),
            Drag::Rows | Drag::Shots if host.now() - p.moved < 60 && p.speed.abs() > 150.0 => {
                self.fling = Some((p.drag, p.speed.clamp(-9000.0, 9000.0), host.now()));
            }
            _ => {}
        }
    }

    /// The fingers turned out to be one of the desktop's own gestures.
    pub fn cancel(&mut self) {
        (self.press, self.dirty) = (None, true);
    }

    pub fn wheel(&mut self, x: i32, y: i32, steps: i32, sideways: bool) {
        self.fling = None;
        let row = self.hits.iter().any(|(r, a)| *a == Act::Shots && r.has(x, y));
        self.scroll_by(if row && sideways { Drag::Shots } else { Drag::Rows }, steps * self.s(60));
    }

    pub fn key(&mut self, host: &mut dyn Host, c: char) {
        self.dirty = true;
        if self.sheet.is_some() {
            match c {
                '\u{1b}' => self.act(host, Act::Close),
                '\r' => self.act(host, if self.sheet.as_ref().is_some_and(|s| s.remove) { Act::Gone } else { Act::Again }),
                _ => {}
            }
            return;
        }
        let row = self.s(80);
        match c {
            '\u{1b}' if self.typing || !self.search.is_empty() => {
                self.search.clear();
                (self.typing, self.keys, self.scroll) = (false, false, 0);
            }
            '\u{1b}' if self.open.is_some() => self.act(host, Act::Leave),
            '\r' if self.typing => (self.typing, self.keys) = (false, false),
            '\u{8}' if self.typing => {
                self.search.back();
                self.typed();
            }
            '\u{8}' if self.open.is_some() => self.act(host, Act::Leave),
            '\u{2190}' if self.typing => self.edit_key(host, 0, 0x50),
            '\u{2192}' if self.typing => self.edit_key(host, 0, 0x4F),
            '\u{2191}' => {
                self.scroll_by(Drag::Rows, -row);
            }
            '\u{2193}' => {
                self.scroll_by(Drag::Rows, row);
            }
            // Typing without tapping the box first searches too.
            c if !c.is_control() && !('\u{2190}'..='\u{2193}').contains(&c) => {
                self.typing = true;
                self.search.insert(c);
                self.typed();
            }
            _ => {}
        }
    }

    fn typed(&mut self) {
        (self.open, self.scroll) = (None, 0);
    }

    /// A shortcut's key code, with Ctrl (1) and Shift (2).
    pub fn edit_key(&mut self, host: &mut dyn Host, mods: u8, code: u8) {
        self.dirty = true;
        if self.typing && let Some(e) = field::edit(mods, code) {
            self.search.edit(e, &mut Board(host));
            self.typed();
        }
    }

    fn press_key(&mut self, host: &mut dyn Host, k: Key) {
        self.dirty = true;
        match k {
            Key::Char(c) => {
                self.key(host, c);
                self.shift = false;
            }
            Key::Shift => self.shift = !self.shift,
            Key::Page => self.keys_page = (self.keys_page + 1) % 3,
            Key::Back => self.key(host, '\u{8}'),
            Key::Enter => self.key(host, '\r'),
            Key::Left => self.key(host, '\u{2190}'),
            Key::Right => self.key(host, '\u{2192}'),
            Key::Hide => self.keys = false,
            Key::Tab | Key::Up | Key::Down => {}
        }
    }

    fn place_caret(&mut self, x: i32, on: bool) {
        let size = self.s(22);
        let t = self.search.to_string();
        let mut at = t.len();
        for (i, c) in t.char_indices() {
            let to = self.box_text + self.fonts.width(&t[..i], size, false) + self.fonts.width(&t[i..i + c.len_utf8()], size, false) / 2;
            if x < to {
                at = i;
                break;
            }
        }
        let from = if on { self.search.from() } else { at };
        self.search.put(at, from);
        self.dirty = true;
    }

    /// What is open and where, for the desktop.
    pub fn report(&self) -> String {
        let mut o = format!(
            "page {}\nscroll {}\napps {}\nupdates {}\nbusy {}\nchecking {}\nkeys {}\nsheet {}\n",
            self.open.as_deref().unwrap_or(["home", "all", "updates"][self.page as usize]),
            self.scroll,
            self.apps.items.len(),
            self.updates().len(),
            self.fetch.busy() as u8,
            self.fetch.list_coming() as u8,
            self.keys as u8,
            if self.sheet.is_some() { "open" } else { "none" }
        );
        o.push_str(&self.spot);
        for (r, a) in &self.hits {
            if !matches!(a, Act::Nothing | Act::Shots) {
                let _ = writeln!(o, "hit {} {} {} {} {a:?}", r.x, r.y, r.w, r.h);
            }
        }
        for (r, _) in self.hits.iter().filter(|h| h.1 == Act::ClearSearch) {
            let _ = writeln!(o, "tip {} {} {} {} Clear the search", r.x, r.y, r.w, r.h);
        }
        o
    }

    /// A tap on `a`, wherever it is (for tests and the preview).
    pub fn tap(&mut self, host: &mut dyn Host, a: Act) {
        self.dirty = true;
        self.tick(host);
        let r = self.hits.iter().find(|h| h.1 == a).unwrap_or_else(|| panic!("{a:?} isn't on screen")).0;
        let (x, y) = (r.x + r.w / 2, r.y + r.h / 2);
        // (An app's card has its button at the right.)
        let x = if self.find_hit(x, y) == a { x } else { r.x + 5 };
        self.down(host, 0, x, y, false);
        self.up(host, 0);
    }

    /// `a` as if it had been tapped, on screen or not.
    #[cfg(test)]
    pub fn act_for_test(&mut self, host: &mut dyn Host, a: Act) {
        self.act(host, a);
    }

    /// Why something didn't work.
    pub fn error(&self, id: &str) -> Option<&str> {
        self.errors.get(id).map(String::as_str)
    }
}

#[path = "draw.rs"]
mod drawing;
