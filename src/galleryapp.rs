//! The Gallery (`View::Gallery`): the Camera's photos and videos.
//!
//! Everything it shows is a program, GALLERY.EXE (apps/gallery), so a photo that upsets it
//! closes the Gallery and nothing else. progwin.rs copies its window to the screen and hands
//! it fingers; its system calls are in user/gallery.rs. This adds keys, menu commands,
//! questions and sheets, the whole screen for a slide show, and the shell's `gallery`.
//!
//! The Camera's Gallery button shows the newest photo; that small picture is made here too.

use super::settings::{self, TextPurpose};
use super::*;
use crate::camera;
use crate::fat::{DirEntry, Volume};
use crate::user::applink::{self, Event};
use alloc::collections::VecDeque;
use progwin::ProgWin;

// Events of the Gallery's own. Keep in step with apps/gallery/src/host.rs.

pub(crate) static WIN: ProgWin = ProgWin::new(progwin::Def {
    index: 4,
    view: View::Gallery,
    tile: GALLERY_TILE,
    exe: "GALLERY.EXE",
    file: crate::sysfiles::GALLERY,
    word: "gallery",
    stopped: "The Gallery stopped working. Your photos are as they were.",
    quit: || {
        COMMANDS.lock().clear();
    },
    ending: || {
        crate::user::gallery::ended();
        FULL.store(false, Ordering::Relaxed);
        if let Some(mut t) = TYPED.lock().take() {
            wipe(&mut t);
        }
    },
    put_by: || true, // (it opens on its photos again)
});

/// Menu commands on their way.
static COMMANDS: Mutex<VecDeque<String>> = Mutex::new(VecDeque::new());
/// A sheet's text on its way.
static TYPED: Mutex<Option<String>> = Mutex::new(None);
/// The menu bar's height (`Desk::bar`).
static BAR: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);
/// The slide show has the screen.
static FULL: AtomicBool = AtomicBool::new(false);
/// What the program wants to find again if it is started again before the next restart (its
/// made-up photos).
static KEPT: Mutex<String> = Mutex::new(String::new());
/// The shell's request, and the answer to it.
static ASKED: Mutex<Option<String>> = Mutex::new(None);
static REPLY: Mutex<Option<String>> = Mutex::new(None);
/// The longest one takes (many made-up photos).
const REPLY_MS: u64 = 120_000;

/// The menu behind the toolbar's More. The names are commands.
pub(super) const MENU: (&[(&str, Action)], &[usize]) =
    (&[("Stories", Action::Lock), ("Clean Up", Action::Lock), ("Private Album", Action::Lock), ("Recycle Bin", Action::Lock), ("Undo Delete", Action::Lock)], &[2]);
/// Where it opens: its right top corner, under the button.
static SPOT: Mutex<(usize, usize)> = Mutex::new((0, 0));

pub(super) fn menu_spot() -> (usize, usize) {
    *SPOT.lock()
}

fn push(kind: u32, a: i32) {
    WIN.send(kind, a);
}

/// Is the Gallery on screen?
pub(super) fn shown() -> bool {
    STARTED.load(Ordering::Relaxed) && view() == View::Gallery && !crate::power::asleep()
}

// ---- the window ----

/// The window's inside without a sheet. The keys of one that was open go: they would take
/// the touches meant for the photos.
pub(super) fn draw_under(d: &mut Desk) {
    d.app_hits.retain(|(_, t)| matches!(t, Target::WinClose | Target::WinMin | Target::WinZoom | Target::WinDrag | Target::WinResize(_)));
    WIN.draw(d);
}

/// The window's inside, with the sheet over it if one is open.
pub(super) fn draw(d: &mut Desk) {
    BAR.store(d.bar, Ordering::Relaxed);
    if !settings::text_sheet_open() {
        return draw_under(d);
    }
    // The dimmed window and the sheet appear together (dimming alone shows nothing).
    framebuffer::with_console(|c| c.freeze());
    draw_under(d);
    settings::text_sheet_draw(d);
    let a = d.win;
    framebuffer::with_console(|c| {
        c.thaw();
        c.show_rect(a.x, a.y, a.w, a.h);
    });
}

/// Draw the window again soon (not on the program's own thread, which the desktop may be
/// waiting for).
fn redraw_soon() {
    let _ = crate::sched::spawn(|| {
        let mut g = DESK.lock();
        if let Some(d) = g.as_mut().filter(|_| view() == View::Gallery) {
            let menu = d.panel.is_some();
            draw(d);
            if menu {
                draw_panel(d);
            }
        }
    });
}

/// It came to the front.
pub(super) fn opened() {
    push(applink::EV_FRONT, 1);
}

/// Another app is in front now.
pub(super) fn left() {
    settings::text_sheet_cancel();
    push(applink::EV_FRONT, 0);
}

/// The window is about to leave the screen, and a picture of it may be taken: the private
/// album is locked and covered first. The desktop is held.
pub(super) fn cover(d: &mut Desk) {
    if WIN.line("private ") != "1" {
        return;
    }
    let open = settings::text_sheet_open();
    settings::text_sheet_cancel();
    push(applink::EV_COVER, 0);
    // (A few ms as a rule; a second only when it hangs or the machine is very busy.)
    let until = time::uptime_ms() + 1000;
    while WIN.line("private ") == "1" && time::uptime_ms() < until {
        crate::sched::sleep_ms(2);
    }
    let hidden = WIN.line("private ") != "1";
    if !(hidden && WIN.paint_again(d)) {
        // Too slow: nothing of its picture is shown or kept.
        WIN.forget_picture();
        clear_content(d);
    }
    if open {
        d.app_hits.retain(|(_, t)| !matches!(t, Target::Set(_)));
    }
}

/// Should the window have the whole screen?
pub(super) fn full() -> bool {
    FULL.load(Ordering::Relaxed)
}

/// The program wants the whole screen for a slide show, or its window back. True: the
/// window's size changes for that.
pub(crate) fn set_full(on: bool) -> bool {
    let changes = view() == View::Gallery && FULL.load(Ordering::Relaxed) != on && !SPLIT.lock().is_some();
    FULL.store(on, Ordering::Relaxed);
    if changes {
        let _ = crate::sched::spawn(|| {
            *NEXT_ANIM.lock() = Anim::None;
            show(View::Gallery);
        });
    }
    changes
}

/// A slide show runs.
pub(super) fn show_open() -> bool {
    WIN.line("show ") == "1"
}

/// The person ends it with the desktop's own gesture or button.
pub(super) fn end_show() -> bool {
    let on = view() == View::Gallery && show_open();
    if on {
        push(applink::EV_KEY, 0x1B);
    }
    on
}

// ---- keys and commands ----

/// A key without a shortcut of its own. True: used. (F11 comes as a shortcut.)
pub(super) fn key(key: crate::xhci::Key) -> bool {
    use crate::xhci::Key;
    if view() != View::Gallery {
        return false;
    }
    let show = show_open();
    let c = match key {
        Key::Left => '\u{2190}',
        Key::Up => '\u{2191}',
        Key::Right => '\u{2192}',
        Key::Down => '\u{2193}',
        Key::Enter => '\r',
        Key::Escape => '\u{1b}',
        Key::Backspace => '\u{8}',
        Key::Char(' ') => ' ',
        // During a show every key means something, if only its end.
        Key::Shortcut(0, 0x44) if show => '\u{E044}',
        Key::Char(c) if show => c,
        _ => return false,
    };
    if matches!(c, '\r' | '\u{1b}' | '\u{8}' | ' ') {
        crate::xhci::release_keys(); // (held a moment too long it would come again)
    }
    let mods = crate::xhci::MODS_HELD.load(Ordering::Relaxed);
    let _ = crate::sched::spawn(move || {
        // An open menu: Esc closes it, the other keys wait. A banner is no menu.
        if let Some(d) = DESK.lock().as_mut().filter(|d| d.panel.is_some()) {
            let menu = d.menu != MENU_BANNER && d.menu != MENU_LEVEL;
            if c == '\u{1b}' || !menu {
                close_menu(d);
            }
            if menu {
                return;
            }
        }
        WIN.link.push(Event { kind: applink::EV_KEY, a: c as i32, b: (mods as i32) << 8, ..Default::default() });
    });
    true
}

/// A menu command by its label.
pub(super) fn command(label: &str) {
    if WIN.link.pid() != 0 {
        COMMANDS.lock().push_back(String::from(label));
        push(applink::EV_COMMAND, 0);
    }
}

pub(crate) fn next_command() -> Option<String> {
    COMMANDS.lock().pop_front()
}

/// Can `label` of its menus be used now?
pub(super) fn can(label: &str) -> bool {
    WIN.lines("can ").iter().any(|l| l == label)
}

/// `More` was tapped: its menu under the button, whose right bottom corner is at (x, y) of
/// the window.
pub(crate) fn open_menu(x: usize, y: usize) {
    let mut g = DESK.lock();
    let Some(d) = g.as_mut().filter(|d| view() == View::Gallery && no_menu_over(d)) else { return };
    *SPOT.lock() = (d.win.x + x.min(d.win.w), d.win.y + y.min(d.win.h));
    d.menu = MENU_GALLERY;
    draw_panel(d);
}

// ---- what the program asks of the desktop ----

/// The menu bar's height and the screen's.
pub(crate) fn sizes() -> (usize, usize) {
    // (Not from the desktop, which may be waiting for the program right now.)
    (BAR.load(Ordering::Relaxed), framebuffer::with_console(|c| c.height()).unwrap_or(0))
}

/// How things are this moment, in bits. Keep in step with apps/gallery/src/kernel.rs.
pub(crate) fn now() -> u64 {
    let lifting = LIFTS_WAITING.load(Ordering::SeqCst) != 0 || WIN.link.lift_waits();
    shown() as u64 | (crate::power::asleep() as u64) << 1 | (asking_permission() as u64) << 2 | (settings::text_sheet_open() as u64) << 3 | (lifting as u64) << 4
}

pub(crate) fn say(title: &str, body: &str) {
    let short = |t: &str, n: usize| t.chars().take(n).collect::<String>();
    notify(Some(GALLERY_TILE), &short(title, 60), &short(body, 300));
}

/// Its question `n`, with Delete or Cancel.
pub(crate) fn ask(n: i32, title: &str, body: &str) {
    if view() == View::Gallery {
        super::ask(title, body, "Delete", move || push(applink::EV_ANSWERED, n));
    }
}

/// The sheets it uses, in its order.
const SHEETS: [TextPurpose; 5] = [TextPurpose::Album, TextPurpose::Photos, TextPurpose::PrivateOpen, TextPurpose::PrivateNew, TextPurpose::PrivateAgain];

/// Its sheet `n` about `about`, starting with `text`.
pub(crate) fn sheet(n: i32, about: &str, text: &str) -> Result<(), String> {
    let p = *SHEETS.get(n as usize).ok_or("no such sheet")?;
    if view() != View::Gallery {
        return Err(String::from("The Gallery isn't in front."));
    }
    settings::text_sheet(p, about, text);
    redraw_soon();
    Ok(())
}

/// What was wrong with the text (Some), or away with the sheet.
pub(crate) fn sheet_says(wrong: Option<String>) {
    if view() != View::Gallery || !settings::text_sheet_open() {
        return;
    }
    match wrong {
        Some(t) => settings::text_sheet_error(t),
        None => settings::text_sheet_cancel(),
    }
    redraw_soon();
}

/// The sheet's text was entered (netapps.rs).
pub(super) fn typed(p: TextPurpose, text: String) {
    let Some(n) = SHEETS.iter().position(|s| *s == p) else { return };
    if let Some(mut old) = TYPED.lock().replace(text) {
        wipe(&mut old);
    }
    push(applink::EV_TYPED, n as i32);
}

pub(crate) fn take_typed() -> Option<String> {
    TYPED.lock().take()
}

/// Leave nothing of a password in freed memory.
pub(crate) fn wipe(t: &mut String) {
    // SAFETY: zeros are letters too; written so that it isn't left out as useless.
    unsafe { t.as_bytes_mut() }.iter_mut().for_each(|b| unsafe { core::ptr::write_volatile(b, 0) });
}

pub(crate) fn open_camera() {
    let _ = crate::sched::spawn(|| open_tile(CAMERA_TILE));
}

/// The photo `e` becomes the wallpaper.
pub(crate) fn wallpaper(v: Volume, e: DirEntry) {
    crate::wallpaper::use_photo(move || picture(&v, &e));
}

/// Open the photo `e` of folder `parent` in Draw.
pub(crate) fn edit(v: &Volume, e: &DirEntry, parent: u32) {
    let f = crate::files::FileRef {
        source: crate::files::Source::Usb(v.disk()),
        start: v.start_block(),
        name: e.name.clone(),
        dir: false,
        size: e.size as u64,
        first: e.first,
        parent,
        cut: false,
    };
    let _ = crate::sched::spawn_sized(512 * 1024, move || drawapp::edit(f));
}

pub(crate) fn keep(t: &str) {
    *KEPT.lock() = String::from(t);
}

pub(crate) fn kept() -> String {
    KEPT.lock().clone()
}

// ---- the shell ----

/// `gallery ...` and `cam demo ...`: the program does it, also without its window. What it
/// says back. (The shell waits.)
pub(crate) fn shell(what: &str) -> String {
    if !WIN.ensure() {
        return WIN.why_not();
    }
    let pid = WIN.link.pid();
    *REPLY.lock() = None;
    *ASKED.lock() = Some(String::from(what));
    push(applink::EV_GIVEN, 0);
    let until = time::uptime_ms() + REPLY_MS;
    let said = loop {
        if let Some(t) = REPLY.lock().take() {
            break t;
        }
        if WIN.link.pid() != pid || time::uptime_ms() > until {
            break String::from("the Gallery didn't answer");
        }
        crate::sched::sleep_ms(10);
    };
    // It was only started for this.
    if !is_running(GALLERY_TILE) && WIN.link.pid() == pid {
        WIN.quit();
    }
    said
}

pub(crate) fn asked() -> Option<String> {
    ASKED.lock().take()
}

pub(crate) fn replied(t: &str) {
    *REPLY.lock() = Some(String::from(t));
}

// ---- the camera's folder and its newest photo ----

/// Where the camera saves is known: read from CAMERA.BIN, or the Gallery said it.
static FOLDER_KNOWN: AtomicBool = AtomicBool::new(false);
const FOLDER_FILE: &str = "CAMERA.BIN";

fn volume() -> Option<Volume> {
    let (disk, start) = crate::files::stick()?;
    Volume::open_at(disk, start).ok()
}

/// The camera saves in `folder` from now on ("": the usual one), until the next start.
pub(crate) fn use_folder(folder: &str) {
    FOLDER_KNOWN.store(true, Ordering::SeqCst);
    *camera::FOLDER.lock() = String::from(folder);
}

/// The same, for good.
pub(crate) fn keep_folder(folder: &str) -> Result<(), String> {
    use_folder(folder);
    volume().ok_or("No USB stick.")?.write_path(FOLDER_FILE, folder.as_bytes())
}

/// The Camera opened: the folder it saves in, what it learnt, and its button's picture
/// (once; reads the disk).
pub(super) fn camera_opened() {
    static DONE: AtomicBool = AtomicBool::new(false);
    if DONE.swap(true, Ordering::SeqCst) {
        return;
    }
    // (PNG reading needs a big stack.)
    let _ = crate::sched::spawn_sized(512 * 1024, || {
        if !FOLDER_KNOWN.swap(true, Ordering::SeqCst)
            && let Some(Ok(Some(data))) = volume().map(|v| v.read_path(FOLDER_FILE))
        {
            let t = String::from(String::from_utf8_lossy(&data).trim());
            if !t.is_empty() && t.len() < 200 {
                *camera::FOLDER.lock() = t;
            }
        }
        crate::camsmart::load();
        newest_thumb();
    });
}

pub(crate) fn newest_thumb_soon() {
    let _ = crate::sched::spawn_sized(512 * 1024, newest_thumb);
}

/// The newest photo or video for the Camera's Gallery button, unless it has one.
fn newest_thumb() {
    if camera::last_photo().is_some() {
        return;
    }
    let Some(v) = volume() else { return };
    let Ok((_, Some(dir))) = v.lookup(&camera::folder()) else { return };
    let Ok(all) = v.list_dir(v.folder(dir.first)) else { return };
    let is = |e: &DirEntry, ends: &[&str]| ends.iter().any(|x| e.name.to_ascii_uppercase().ends_with(x));
    let newest = all.into_iter().filter(|e| !e.is_dir && is(e, &[".PNG", ".JPG", ".JPEG", ".GIF", ".AVI"])).max_by_key(|e| (camera::media_number(&e.name).unwrap_or(0), e.name.to_ascii_uppercase()));
    let Some(e) = newest else { return };
    let pic = if is(&e, &[".AVI"]) {
        first_frame(&v, &e)
    } else if e.size <= 12_000_000 {
        picture(&v, &e)
    } else {
        None
    };
    if let Some((w, h, px)) = pic {
        camera::set_last_photo_if_none(e.name, shrink(&px, w, h, camera::THUMB_W, camera::THUMB_H));
    }
}

/// The photo in file `e`; of a GIF that moves its first picture.
fn picture(v: &Volume, e: &DirEntry) -> Option<(usize, usize, Vec<u32>)> {
    let data = v.read_file(&e.entry()).ok()?;
    let up = e.name.to_ascii_uppercase();
    if up.ends_with(".GIF") {
        crate::gif::first(data)
    } else if up.ends_with(".PNG") {
        crate::clipboard::read_png(&data)
    } else {
        crate::files::jpeg(&data)
    }
}

/// The first picture of a video (reads only the start of the file).
fn first_frame(v: &Volume, e: &DirEntry) -> Option<(usize, usize, Vec<u32>)> {
    let data = v.read_file_start(&e.entry(), 256 * 1024).ok()?;
    let (_, _, _, frames) = crate::mjpeg::avi_frames(&data)?;
    let &(off, len) = frames.first()?;
    crate::mjpeg::decode(&data[off..off + len], 1)
}

/// `px` (w x h) scaled to fill tw x th (cropped to keep its shape).
fn shrink(px: &[u32], w: usize, h: usize, tw: usize, th: usize) -> Vec<u32> {
    let (cw, ch) = if w * th > h * tw { (h * tw / th, h) } else { (w, w * th / tw) };
    let (cx, cy) = ((w - cw) / 2, (h - ch) / 2);
    let mut out = Vec::with_capacity(tw * th);
    for y in 0..th {
        for x in 0..tw {
            // (The mean of 2 x 2 points: less shimmer.)
            let (sx, sy) = (cx + x * cw / tw, cy + y * ch / th);
            let p = |dx: usize, dy: usize| px[(sy + dy).min(h - 1) * w + (sx + dx).min(w - 1)];
            let four = [p(0, 0), p(1, 0), p(0, 1), p(1, 1)];
            out.push([16, 8, 0].iter().fold(0, |v, s| v | (four.iter().map(|c| c >> s & 0xFF).sum::<u32>() / 4) << s));
        }
    }
    out
}
