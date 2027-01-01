//! The windows of Zarus OS's own programs that need more memory or faster maths than
//! the kernel has: Draw (drawapp.rs), the Text Editor (editapp.rs), Music
//! (musicapp.rs), Video (videoapp.rs), the Gallery (galleryapp.rs), zStore (storeapp.rs),
//! Files (filesapp.rs) and Settings (settings.rs).
//!
//! Such a program draws the whole inside of its window into a surface that never becomes
//! a window (user/gui.rs) and presents the parts it changed; this copies them to the
//! screen, and hands the program fingers, the wheel and menu commands. In return it says
//! what can be done and what is where ("undo 1", "hit x y w h Name"... lines).

use super::*;
use crate::user::applink::{self, Event, Link};
use crate::user::gui;
use core::sync::atomic::AtomicU64;

/// What sets one program apart.
pub(crate) struct Def {
    /// Its place in `ALL`, and the number in its `Target::Prog`.
    pub index: u8,
    pub view: View,
    /// The dock / `TILES` index.
    pub tile: usize,
    pub exe: &'static str,
    /// The program's file (sysfiles.rs).
    pub file: usize,
    /// Its name in the log and in Activity Monitor.
    pub word: &'static str,
    /// Told when it crashed.
    pub stopped: &'static str,
    /// Forget what waited for the program (it was quit).
    pub quit: fn(),
    /// The program ended, however that came; its last report is still there.
    pub ending: fn(),
    /// It is about to be ended for its memory and opened again later: note what is open.
    /// False: something would be lost.
    pub put_by: fn() -> bool,
}

pub(crate) struct ProgWin {
    def: Def,
    pub link: Link,
    /// The program's surface (0: it hasn't shown anything yet).
    surface: AtomicU64,
    /// The size last asked of it (w << 32 | h).
    asked: AtomicU64,
    /// A part couldn't be shown when it was drawn (a menu was over it...): show it all.
    later: AtomicBool,
    watching: AtomicBool,
    /// Close was asked and the program may have a question.
    closing: AtomicBool,
    /// Ended for its memory: what `put_by` noted waits for its next start.
    was_put_by: AtomicBool,
    /// What the program said last.
    report: Mutex<String>,
}

pub(crate) static ALL: [&ProgWin; 8] = [&drawapp::WIN, &editapp::WIN, &musicapp::WIN, &videoapp::WIN, &galleryapp::WIN, &storeapp::WIN, &filesapp::WIN, &settings::WIN];

/// Another theme: the programs draw their windows again.
pub(crate) fn look_changed() {
    for p in ALL {
        p.link.push(Event { kind: applink::EV_LOOK, ..Default::default() });
    }
}

/// The program of screen `v`.
pub(super) fn of_view(v: View) -> Option<&'static ProgWin> {
    ALL.into_iter().find(|p| p.def.view == v)
}

/// The program of dock icon `i`.
pub(super) fn of_tile(i: usize) -> Option<&'static ProgWin> {
    ALL.into_iter().find(|p| p.def.tile == i)
}

pub(crate) fn swapped() -> bool {
    framebuffer::with_console(|c| c.encode_rgb(0xFF0000) != 0xFF0000).unwrap_or(false)
}

/// The surface's pixel in the screen's byte order (or back).
pub(super) fn turned(p: u32) -> u32 {
    (p & 0xFF) << 16 | (p & 0xFF00) | (p >> 16 & 0xFF)
}

impl ProgWin {
    pub const fn new(def: Def) -> ProgWin {
        ProgWin {
            def,
            link: Link::new(),
            surface: AtomicU64::new(0),
            asked: AtomicU64::new(0),
            later: AtomicBool::new(false),
            watching: AtomicBool::new(false),
            closing: AtomicBool::new(false),
            was_put_by: AtomicBool::new(false),
            report: Mutex::new(String::new()),
        }
    }

    pub fn send(&self, kind: u32, a: i32) {
        self.link.push(Event { kind, a, ..Default::default() });
    }

    /// Why the program can't run here: its file is missing, or doesn't fit this system.
    pub(super) fn why_not(&self) -> String {
        let name = self.def.view.title();
        match crate::sysfiles::get(self.def.file).map(lzapp::check) {
            Some(Err(lzapp::Misfit::TooNew)) => format!("{name} needs a newer Zarus OS. Update Zarus OS to use it."),
            Some(Err(lzapp::Misfit::TooOld)) => format!("This {name} is too old for this Zarus OS. Update Zarus OS to get the one that fits."),
            None if crate::store::there(self.def.file) => format!("{name} is damaged. Remove it in zStore and install it again."),
            None if crate::store::id(self.def.file).is_some() => format!("{name} isn't on this computer. Get it in zStore."),
            _ => format!("{name}'s program file (\\ZARUS\\{}) is missing. Update Zarus OS to get it.", self.def.exe),
        }
    }

    /// Start the program if it isn't running. False: it can't run (`why_not`).
    pub(super) fn ensure(&'static self) -> bool {
        if self.link.pid() != 0 {
            return true;
        }
        // The copy from zStore, if there is a newer one. (It is compared with the signed list
        // and checked for malware at every start.)
        let stored = crate::store::program(self.def.file);
        let exe = if stored.is_some() { &[] } else {
            let Some(exe) = crate::sysfiles::get(self.def.file).filter(|e| lzapp::check(e).is_ok()) else { return false };
            exe
        };
        self.surface.store(0, Ordering::Relaxed);
        self.asked.store(0, Ordering::Relaxed);
        self.report.lock().clear();
        let word = String::from(self.def.word);
        self.link.set_pid(match stored {
            Some(exe) => crate::user::start_exe(self.def.exe, exe, word),
            None => crate::user::start_own(self.def.exe, exe, word),
        });
        if !self.watching.swap(true, Ordering::Relaxed) {
            crate::sched::spawn_named(self.def.word, || self.watch());
        }
        true
    }

    /// Draw the window's inside (`d.win`), and take touches there.
    pub(super) fn draw(&'static self, d: &mut Desk) {
        d.app_hits.retain(|(_, t)| !matches!(t, Target::Prog(_)));
        let a = d.win;
        if self.def.view == View::Video {
            pip::end(); // (the film is back in its window)
        }
        let running = self.ensure();
        if running {
            d.app_hits.push((a, Target::Prog(self.def.index)));
            let want = (a.w as u64) << 32 | a.h as u64;
            if self.asked.swap(want, Ordering::Relaxed) != want {
                self.link.push(Event { kind: applink::EV_SIZE, x: a.w as i32, y: a.h as i32, ..Default::default() });
                // Its picture of that size, for the window's animation.
                let id = self.surface.load(Ordering::Relaxed);
                if id != 0 {
                    gui::wait_drawn(id, (a.w, a.h), winapp::WAIT_MS);
                }
            }
            if self.was_put_by.swap(false, Ordering::SeqCst) {
                self.send(applink::EV_GIVEN, 0);
            }
        }
        if self.paint_now(d, a) || self.paint_last(d, a) {
            return;
        }
        // Nothing of that size to show yet: the program draws it in a moment.
        let bg = Color(0x0B, 0x0D, 0x12);
        framebuffer::with_console(|c| c.fill_rect(a.x, a.y, a.w, a.h, bg));
        if !running {
            let msg = self.why_not();
            let w = framebuffer::text_width(&msg, d.small, false);
            framebuffer::with_console(|c| c.draw_text_sized(a.x + a.w.saturating_sub(w) / 2, a.y + a.h / 2, &msg, colors::TEXT, bg, d.small, false));
        }
    }

    /// `paint`, and nothing has to wait any more. The note goes first: what the program
    /// presents during the copy sets it again, and is shown by the next look round.
    fn paint_now(&self, d: &mut Desk, a: Rect) -> bool {
        let waited = self.later.swap(false, Ordering::AcqRel);
        let done = self.paint(d, a);
        if !done && waited {
            self.later.store(true, Ordering::Release);
        }
        done
    }

    /// Its picture into the window as it is now. False: there is none of that size.
    pub(super) fn paint_again(&self, d: &mut Desk) -> bool {
        let a = d.win;
        self.paint_now(d, a)
    }

    /// Its picture isn't shown again until it draws a new one.
    pub(super) fn forget_picture(&self) {
        self.surface.store(0, Ordering::Relaxed);
    }

    /// Copy the program's whole picture into `a`. False: it has none of that size.
    fn paint(&self, d: &mut Desk, a: Rect) -> bool {
        let id = self.surface.load(Ordering::Relaxed);
        if id == 0 || !gui::drawn_at(id, (a.w, a.h)) {
            return false;
        }
        let mut buf = Vec::with_capacity(a.w * a.h);
        // A piece at a time: interrupts are off while one is copied.
        for y in (0..a.h).step_by(64) {
            if !gui::read_rows(id, y, 64.min(a.h - y), &mut buf) {
                return false;
            }
        }
        if buf.len() != a.w * a.h {
            return false;
        }
        if swapped() {
            buf.iter_mut().for_each(|p| *p = turned(*p));
        }
        self.keep_camera(d, &mut buf, (0, 0, a.w, a.h));
        put_beneath(d, &buf, a.w, (a.x, a.y), (a.x, a.y, a.x + a.w, a.y + a.h));
        true
    }

    /// `part` (x, y, w, h) of the window's inside goes to the screen: where the camera shows
    /// its picture in it (Settings > Face ID), that stays.
    fn keep_camera(&self, d: &Desk, part: &mut [u32], (x, y, w, h): (usize, usize, usize, usize)) {
        if self.def.view != View::Settings {
            return;
        }
        let Some(r) = settings::live_spot((d.win.w, d.win.h)) else { return };
        let (x0, y0, x1, y1) = (r.x.max(x), r.y.max(y), (r.x + r.w).min(x + w), (r.y + r.h).min(y + h));
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let Some(live) = framebuffer::with_console(|c| c.grab(d.win.x + x0, d.win.y + y0, x1 - x0, y1 - y0)) else { return };
        for (row, line) in live.chunks_exact(x1 - x0).enumerate() {
            let at = (y0 - y + row) * w + x0 - x;
            part[at..at + line.len()].copy_from_slice(line);
        }
    }

    /// It hasn't drawn its new size yet: its last picture, stretched into `a`.
    fn paint_last(&self, d: &mut Desk, a: Rect) -> bool {
        let id = self.surface.load(Ordering::Relaxed);
        let Some(p) = Some(id).filter(|&id| id != 0).and_then(gui::picture) else { return false };
        let mut buf = winapp::stretch(&p.px, p.w, p.h, a.w, a.h);
        if swapped() {
            buf.iter_mut().for_each(|p| *p = turned(*p));
        }
        put_beneath(d, &buf, a.w, (a.x, a.y), (a.x, a.y, a.x + a.w, a.y + a.h));
        true
    }

    /// May the program's picture go to the screen now? Not over an open menu, a dragged
    /// window or the full-screen bars. (Beneath the volume box or a notification's card it
    /// goes on.)
    fn clear_view(&self, d: &Desk) -> bool {
        self.uncovered(d) && !self.under_sheet()
    }

    fn uncovered(&self, d: &Desk) -> bool {
        view() == self.def.view && !dragging() && no_menu_over(d) && d.mag.is_none() && !(floating::full() && floating::revealed())
    }

    /// Its window is dimmed, with the name, password or Install sheet over it.
    fn under_sheet(&self) -> bool {
        match self.def.view {
            View::Gallery => settings::text_sheet_open(),
            View::Files => installui::open(),
            View::Settings => settings::sheet_over(),
            _ => false,
        }
    }

    /// Lz...Present, on the program's own thread: part (x, y, w, h) of surface `id`
    /// changed. True: it is on the screen.
    pub(crate) fn present(&self, id: u64, x: usize, y: usize, w: usize, h: usize) -> bool {
        let Some((sw, sh)) = gui::size(id) else { return false };
        if w == 0 || h == 0 || x.saturating_add(w) > sw || y.saturating_add(h) > sh {
            return false;
        }
        self.surface.store(id, Ordering::Relaxed);
        gui::shown_now(id);
        if self.def.view == View::Video && pip::on() {
            return pip::present(id, (sw, sh), x, y, w, h);
        }
        let camera = self.def.view == View::Settings && settings::live_spot((sw, sh)).is_some();
        if !camera && !swapped() && crate::gpu::progpic::usable() && self.put_by_gpu(id, x, y, w, h) {
            return true;
        }
        let Some(mut part) = gui::own_part(id, x, y, w, h) else { return false };
        if swapped() {
            part.iter_mut().for_each(|p| *p = turned(*p));
        }
        // The desktop is busy for a moment at most (a touch, the clock): try again a
        // few times rather than hold up the paint until the next look round.
        for _ in 0..8 {
            if let Some(mut g) = DESK.try_lock() {
                let Some(d) = g.as_mut().filter(|d| self.clear_view(d) && (d.win.w, d.win.h) == (sw, sh)) else { break };
                let (ax, ay) = (d.win.x + x, d.win.y + y);
                self.keep_camera(d, &mut part, (x, y, w, h));
                put_beneath(d, &part, w, (ax, ay), (ax, ay, ax + w, ay + h));
                return true;
            }
            crate::sched::yield_now();
        }
        self.later.store(true, Ordering::Release);
        false
    }

    /// `present` by the graphics chip, straight from the program's memory (see
    /// gpu::progpic). False: nothing done, the processor copies it.
    fn put_by_gpu(&self, id: u64, x: usize, y: usize, w: usize, h: usize) -> bool {
        let Some((pml4, va, sw, sh)) = gui::own_place(id) else { return false };
        for _ in 0..8 {
            if let Some(g) = DESK.try_lock() {
                // (Not with the volume box or a card over it: `put_beneath` knows how.)
                let Some(d) = g.as_ref().filter(|d| d.panel.is_none() && self.clear_view(d) && (d.win.w, d.win.h) == (sw, sh)) else { return false };
                let (ax, ay) = (d.win.x + x, d.win.y + y);
                let plain = |c: &framebuffer::Console| c.gpu_put_ok(ax, ay, ax + w, ay + h);
                return framebuffer::with_console(|c| plain(c)) == Some(true)
                    && crate::gpu::progpic::put(pml4, va, sw, x, y, w, h, ax, ay)
                    && framebuffer::with_console(|c| plain(c).then(|| c.gpu_put_done(ax, ay, ax + w, ay + h)).is_some()) == Some(true);
            }
            crate::sched::yield_now();
        }
        false
    }

    /// Shows what had to wait, and tidies up when the program ends.
    fn watch(&'static self) {
        let mut covered = false;
        loop {
            crate::sched::sleep_lazy(30, 32);
            let pid = self.link.pid();
            if pid == 0 {
                crate::sched::sleep_lazy(200, 256);
                continue;
            }
            if let Some(code) = crate::user::finished_code(pid) {
                self.ended(pid, code);
                continue;
            }
            if view() != self.def.view {
                // Its question about unsaved work must be seen.
                if self.line("sheet ") == "unsaved" && self.closing.swap(false, Ordering::Relaxed) {
                    show(self.def.view);
                }
                if self.def.view == View::Video && pip::on() {
                    pip::look_after();
                } else {
                    crate::sched::sleep_lazy(120, 128);
                }
                continue;
            }
            if let Some(g) = DESK.try_lock() {
                let now = g.as_ref().is_some_and(|d| !self.clear_view(d));
                if covered && !now {
                    self.later.store(true, Ordering::Relaxed);
                }
                covered = now;
            }
            // Behind the sheet too, the page is the newest one.
            if self.under_sheet() && self.later.load(Ordering::Relaxed) {
                if let Some(d) = DESK.lock().as_mut().filter(|d| self.uncovered(d)) {
                    self.later.store(false, Ordering::Relaxed);
                    match self.def.view {
                        View::Files => filesapp::draw(d),
                        View::Settings => settings::paint(d),
                        _ => galleryapp::draw(d),
                    }
                }
                continue;
            }
            if covered || !self.later.load(Ordering::Relaxed) {
                continue;
            }
            let mut g = DESK.lock();
            if let Some(d) = g.as_mut().filter(|d| self.clear_view(d)) {
                if d.panel.is_none() {
                    settle_menu_fade();
                }
                let a = d.win;
                self.paint_now(d, a);
            }
        }
    }

    /// Nothing of the program is left.
    fn gone(&self) {
        (self.def.ending)();
        self.surface.store(0, Ordering::Relaxed);
        self.report.lock().clear();
        self.closing.store(false, Ordering::Relaxed);
    }

    /// The program ended: by itself (`code` 0), or it crashed.
    fn ended(&self, pid: u64, code: u32) {
        if !self.link.release(pid) {
            return; // `quit` came first
        }
        let _ = crate::user::wait(pid);
        self.gone();
        if !is_running(self.def.tile) {
            return; // it was quit from the desktop
        }
        crate::println!("[{}] ended with code {code:#x}", self.def.word);
        if view() == self.def.view {
            close_front();
        } else {
            quit_app(self.def.tile);
        }
        if code != 0 {
            notify(Some(self.def.tile), self.def.view.title(), self.def.stopped);
        }
    }

    /// Why the memory manager (memkeep.rs) leaves it open, if it does.
    pub(super) fn needed(&self) -> Option<&'static str> {
        let is = |key: &str| !matches!(self.line(key).as_str(), "" | "0" | "none");
        if self.report.lock().is_empty() {
            Some("is starting")
        } else if self.in_small_window() {
            Some("is on screen in its small window")
        } else if self.dirty() {
            Some("has unsaved work")
        } else if self.playing() {
            Some("plays")
        } else if is("sheet ") || self.closing.load(Ordering::Relaxed) {
            Some("has a question or a sheet open")
        } else if is("busy ") {
            Some("is working")
        } else {
            None
        }
    }

    /// End the program for its memory. The app stays open for the person: its dot in the
    /// dock and its picture among the open apps; shown again, it starts again with what was
    /// open. False: something would be lost.
    pub(super) fn put_away(&'static self) -> bool {
        let pid = self.link.pid();
        if pid == 0 || !(self.def.put_by)() {
            return false;
        }
        if self.needed().is_some() || !self.link.release(pid) {
            (self.def.quit)();
            return false;
        }
        self.was_put_by.store(true, Ordering::SeqCst);
        crate::user::kill(pid);
        self.gone();
        crate::sched::spawn_named(self.def.word, move || {
            crate::user::wait(pid);
        });
        // (Opened in this very moment: it starts right away.)
        if view() == self.def.view {
            show(self.def.view);
        }
        true
    }

    /// What was noted isn't wanted any more.
    pub(super) fn put_by_no_more(&self) {
        self.was_put_by.store(false, Ordering::SeqCst);
    }

    /// The program's file (sysfiles.rs), and its screen.
    pub(super) fn file(&self) -> usize {
        self.def.file
    }
    pub(super) fn view(&self) -> View {
        self.def.view
    }

    /// Its dock icon.
    pub(super) fn tile(&self) -> usize {
        self.def.tile
    }

    /// Is its window on screen, by the desktop's `seen(tile)`?
    pub(super) fn shown(&self, seen: &dyn Fn(usize) -> bool) -> bool {
        seen(self.def.tile) || self.in_small_window()
    }

    /// Video's film over the other apps (pip.rs).
    fn in_small_window(&self) -> bool {
        self.def.view == View::Video && pip::on()
    }

    /// Does it play a song or a film?
    pub(super) fn playing(&self) -> bool {
        self.link.pid() != 0 && self.line("playing ") == "1"
    }

    /// Unsaved work?
    pub(super) fn dirty(&self) -> bool {
        self.link.pid() != 0 && !matches!(self.line("dirty ").as_str(), "" | "0")
    }

    /// The app is being closed. True: it has unsaved work, so it asks first (and comes to
    /// the front to do so).
    pub(super) fn asks_first(&self) -> bool {
        if !self.dirty() {
            return false;
        }
        self.closing.store(true, Ordering::Relaxed);
        self.send(applink::EV_CLOSE, 0);
        true
    }

    /// What a finger on its window means.
    pub(super) fn target(&self) -> Target {
        Target::Prog(self.def.index)
    }

    /// The window's size is asked for again when it is drawn.
    pub(super) fn forget_size(&self) {
        self.asked.store(0, Ordering::Relaxed);
    }

    /// Unsaved work doesn't matter any more (`uitest reset`).
    pub(super) fn forget(&self) {
        self.report.lock().clear();
    }

    /// The app was quit: the program goes too.
    pub(super) fn quit(&self) {
        let pid = self.link.pid();
        // Not ours any more: the app opened again right away gets a program of its own, not
        // the one that is going.
        if pid != 0 && self.link.release(pid) {
            crate::user::kill(pid);
            self.gone();
            crate::sched::spawn_named(self.def.word, move || {
                crate::user::wait(pid);
            });
        }
        self.put_by_no_more();
        (self.def.quit)();
    }

    /// A finger (or the touchpad button): `what` 0 down, 1 moved, 2 up. With it go whether
    /// a keyboard is there to type on, and whether it is a right click.
    pub(super) fn touch(&self, d: &Desk, slot: usize, x: i32, y: i32, what: u8) {
        let kind = [applink::EV_DOWN, applink::EV_MOVE, applink::EV_UP][what.min(2) as usize];
        let right = slot == ui::POINTER_SLOT && ui::RIGHT_CLICK.load(Ordering::SeqCst);
        // The Gallery, Files and Settings want to know where on the screen it is, what is held with it, and
        // when it really was (a tap that waited for the desktop is no long press).
        let (a, held, t) = if matches!(self.def.view, View::Gallery | View::Files | View::Settings) {
            (d.win.y as i32, crate::xhci::MODS_HELD.load(Ordering::Relaxed), CAME_AT[slot % 32].load(Ordering::Relaxed))
        } else {
            (ui::physical_keyboard_in_use() as i32, 0, 0)
        };
        self.link.push(Event { kind, slot: slot as u32, x: x - d.win.x as i32, y: y - d.win.y as i32, a, b: right as i32 | (held as i32) << 8, t, ..Default::default() });
    }

    /// The fingers turned out to be one of the desktop's own gestures.
    pub(super) fn cancel(&self) {
        self.send(applink::EV_CANCEL, 0);
    }

    pub(super) fn wheel(&self, d: &Desk, x: i32, y: i32, steps: i32) {
        let ctrl = crate::xhci::MODS_HELD.load(Ordering::Relaxed) & crate::xhci::MOD_CTRL != 0;
        self.link.push(Event { kind: applink::EV_WHEEL, x: x - d.win.x as i32, y: y - d.win.y as i32, a: steps, b: ctrl as i32, ..Default::default() });
    }

    /// Sideways: `steps` to the right.
    pub(super) fn pan(&self, d: &Desk, x: i32, y: i32, steps: i32) {
        self.link.push(Event { kind: applink::EV_WHEEL, x: x - d.win.x as i32, y: y - d.win.y as i32, a: steps, b: 2, ..Default::default() });
    }

    /// A shortcut's key, with Ctrl (1) and Shift as the keyboard sends them.
    pub(super) fn send_edit(&self, mods: u8, code: u8) {
        self.link.push(Event { kind: applink::EV_KEY, b: 1 << 16 | (mods as i32) << 8 | code as i32, ..Default::default() });
    }

    pub(crate) fn report(&self, t: String) {
        let whose = wordbar::Whose::Program(self.def.index);
        match t.lines().find_map(|l| wordbar::Spot::read(whose, l.strip_prefix("spot ")?)) {
            Some(s) => wordbar::say(Some(s)),
            None => wordbar::gone(whose),
        }
        *self.report.lock() = t;
    }

    /// The rest of the report's line starting with `key`.
    pub(crate) fn line(&self, key: &str) -> String {
        self.report.lock().lines().find_map(|l| l.strip_prefix(key)).map(String::from).unwrap_or_default()
    }

    /// The rests of all its lines starting with `key`.
    pub(super) fn lines(&self, key: &str) -> Vec<String> {
        self.report.lock().lines().filter_map(|l| l.strip_prefix(key)).map(String::from).collect()
    }

    /// For the UI tests: what can be tapped inside the window (`win`), by name.
    pub(super) fn targets(&self, win: Rect) -> Vec<(Rect, String)> {
        self.report
            .lock()
            .lines()
            .filter_map(|l| {
                let mut p = l.strip_prefix("hit ")?.splitn(5, ' ');
                let mut n = || p.next()?.parse::<usize>().ok();
                let r = Rect { x: win.x + n()?, y: win.y + n()?, w: n()?, h: n()? };
                Some((r, String::from(p.next()?)))
            })
            .collect()
    }

    /// The program's icon at (x, y) of the screen: where it is there, and its name.
    pub(super) fn tip_at(&self, win: Rect, x: i32, y: i32) -> Option<(Rect, String)> {
        let (px, py) = (x - win.x as i32, y - win.y as i32);
        let r = self.report.lock();
        let ([l, t, w, h], name) = r.lines().filter_map(|l| gui::tip_line(l.strip_prefix("tip ")?)).find(|([l, t, w, h], _)| px >= *l && py >= *t && px - l < *w && py - t < *h)?;
        let at = |from: usize, v: i32| (from as i32 + v).max(0) as usize;
        Some((Rect { x: at(win.x, l), y: at(win.y, t), w: w.max(0) as usize, h: h.max(0) as usize }, String::from(name)))
    }

    /// The rest of what the program said ("dirty 1", "sheet none"...): name, value.
    pub(super) fn state(&self) -> Vec<(String, String)> {
        self.report.lock().lines().filter(|l| !l.starts_with("hit ") && !l.starts_with("tip ") && !l.starts_with("tab ")).filter_map(|l| l.split_once(' ')).map(|(k, v)| (String::from(k), String::from(v))).collect()
    }
}
