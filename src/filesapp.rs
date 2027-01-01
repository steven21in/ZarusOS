//! Files (`View::Files`): the folders on the USB stick and on the SSD's readable partitions.
//!
//! Its window is a program, FILES.EXE (apps/files): the folder as icons or a list, the
//! sidebar, tabs, split view, what is picked, the Rename sheet. It sees names, sizes and
//! dates; the drives stay here. files.rs knows which folder is open, and what is to be done
//! with files is done below, on the kernel's own threads, after the same checks whoever asks.
//! Deleting for good asks the person first, from here. progwin.rs copies the window to the
//! screen; the program's system calls are in user/filescalls.rs.
//!
//! The Install sheet (installui.rs) is the desktop's own and lies over the window.

use super::*;
use crate::clipboard::{self, Clip};
use crate::files::{self, FileRef, Picked};
use crate::recycle;
use crate::user::applink::{self, Event};
use alloc::boxed::Box;
use alloc::collections::VecDeque;
use progwin::ProgWin;

pub(super) const TILE: usize = 10;

pub(crate) static WIN: ProgWin = ProgWin::new(progwin::Def {
    index: 6,
    view: View::Files,
    tile: TILE,
    exe: "FILES.EXE",
    file: crate::sysfiles::FILES,
    word: "files",
    stopped: "Files stopped working. Your files are as they were.",
    quit: || COMMANDS.lock().clear(),
    ending: || {
        crate::user::filescalls::ended();
        if let Some(d) = DESK.try_lock().as_mut().and_then(|g| g.as_mut()).filter(|d| d.panel.is_some() && d.menu == MENU_FILECTX) {
            close_menu_now(d);
        }
    },
    put_by: || true, // (the folder is kept here, how it was shown in `KEPT`)
});

/// Menu commands on their way.
static COMMANDS: Mutex<VecDeque<String>> = Mutex::new(VecDeque::new());
/// How it was shown (icons or list, their size...), for its next start.
static KEPT: Mutex<String> = Mutex::new(String::new());
/// The menu bar's height (`Desk::bar`).
static BAR: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

fn say(text: &str) {
    notify(Some(TILE), "Files", text);
}

// ---- the window ----

/// The window's inside, with the Install sheet over it if it is open.
pub(super) fn draw(d: &mut Desk) {
    BAR.store(d.bar, Ordering::Relaxed);
    // (A closed sheet's keys would take the touches meant for the folder.)
    d.app_hits.retain(|(_, t)| matches!(t, Target::WinClose | Target::WinMin | Target::WinZoom | Target::WinDrag | Target::WinResize(_)));
    if !installui::open() {
        return WIN.draw(d);
    }
    // The dimmed window and the sheet appear together.
    framebuffer::with_console(|c| c.freeze());
    WIN.draw(d);
    installui::draw(d);
    let a = d.win;
    framebuffer::with_console(|c| {
        c.thaw();
        c.show_rect(a.x, a.y, a.w, a.h);
    });
}

/// Draw it again soon: the Install sheet changed.
pub(super) fn redraw() {
    let _ = crate::sched::spawn(|| {
        let mut g = DESK.lock();
        if let Some(d) = g.as_mut().filter(|_| view() == View::Files) {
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
    WIN.send(applink::EV_FRONT, 1);
}

/// Another app is in front now.
pub(super) fn left() {
    WIN.send(applink::EV_FRONT, 0);
}

/// The folder, the drives, the bin or the clipboard changed.
pub(super) fn changed() {
    WIN.send(applink::EV_CHANGED, 0);
}

/// The menu bar's height and the screen's. (Not from the desktop, which may be waiting for
/// the program right now.)
pub(crate) fn sizes() -> (usize, usize) {
    (BAR.load(Ordering::Relaxed), framebuffer::with_console(|c| c.height()).unwrap_or(0))
}

pub(crate) fn keep(t: &str) {
    *KEPT.lock() = String::from(t);
}

pub(crate) fn kept() -> String {
    KEPT.lock().clone()
}

// ---- keys and commands ----

/// Text is being typed in its window (a path, a name).
pub(super) fn typing() -> bool {
    WIN.line("typing ") == "1"
}

pub(super) fn picked_any() -> bool {
    !matches!(WIN.line("selected ").as_str(), "" | "0")
}

/// A key. True: used.
pub(super) fn key(key: crate::xhci::Key) -> bool {
    use crate::xhci::Key;
    if view() != View::Files {
        return false;
    }
    if installui::key(key) {
        return true;
    }
    let typing = typing();
    let c = match key {
        Key::Shortcut(mods, code) => {
            if !typing || crate::input::edit_of(key).is_none() {
                return false;
            }
            WIN.send_edit(mods, code);
            return true;
        }
        Key::Char(c) => c,
        Key::Enter => '\r',
        Key::Escape => '\u{1b}',
        Key::Backspace => '\u{8}',
        Key::Tab => '\t',
        Key::Left => '\u{2190}',
        Key::Up => '\u{2191}',
        Key::Right => '\u{2192}',
        Key::Down => '\u{2193}',
        Key::Media(_) => return false,
    };
    // (Held a moment too long it would come again, and delete the next file.)
    if !typing && (c == '\u{1b}' || c == '\u{8}' && picked_any()) {
        crate::xhci::release_keys();
    }
    let mods = crate::xhci::MODS_HELD.load(Ordering::Relaxed);
    let event = Event { kind: applink::EV_KEY, a: c as i32, b: (mods as i32) << 8, ..Default::default() };
    if typing || matches!(key, Key::Char(_)) {
        WIN.link.push(event); // (right here: letters keep their order)
        return true;
    }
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
        WIN.link.push(event);
    });
    true
}

/// A menu command by its label. (It waits for the program, should that only just start.)
pub(super) fn command(label: &str) {
    if WIN.ensure() {
        COMMANDS.lock().push_back(String::from(label));
        WIN.send(applink::EV_COMMAND, 0);
    }
}

pub(crate) fn next_command() -> Option<String> {
    COMMANDS.lock().pop_front()
}

/// Can `label` of its menus be used now?
pub(super) fn can(label: &str) -> bool {
    WIN.lines("can ").iter().any(|l| l == label)
}

// ---- its own menus ----

type Rows = (&'static [(&'static str, Action)], &'static [usize]);
/// The menu of a long press or right click, and where it opens.
static MENU: Mutex<(Rows, (usize, usize))> = Mutex::new(((&[], &[]), (0, 0)));

/// One row the program wants in its menu.
pub(crate) struct Row {
    pub label: String,
    pub key: String,
    pub on: bool,
    /// A line under it.
    pub line: bool,
}

/// Rows stay in memory for good (the desktop's menus are made of constants): each text once.
fn constant(t: &str) -> &'static str {
    static KNOWN: Mutex<alloc::collections::BTreeSet<&'static str>> = Mutex::new(alloc::collections::BTreeSet::new());
    let t: String = t.chars().take(100).map(|c| if c.is_control() { ' ' } else { c }).collect();
    let mut known = KNOWN.lock();
    match known.get(t.as_str()) {
        Some(k) => k,
        None => {
            let k: &'static str = Box::leak(t.into_boxed_str());
            known.insert(k);
            k
        }
    }
}

/// Open a menu of `rows` at (x, y) of the window.
pub(crate) fn open_menu(x: i32, y: i32, rows: &[Row]) {
    static LINES: Mutex<Vec<&'static [usize]>> = Mutex::new(Vec::new());
    let made: Vec<_> = rows.iter().map(|r| (constant(&r.label), constant(&r.key), r.on)).collect();
    let lines: Vec<usize> = (0..rows.len()).filter(|&k| rows[k].line).collect();
    let lines = {
        let mut known = LINES.lock();
        known.iter().find(|l| ***l == *lines).copied().unwrap_or_else(|| {
            let l: &'static [usize] = Box::leak(lines.into_boxed_slice());
            known.push(l);
            l
        })
    };
    let mut g = DESK.lock();
    let Some(d) = g.as_mut().filter(|d| view() == View::Files && no_menu_over(d) && !installui::open()) else { return };
    let at = |from: usize, v: i32| (from as i32 + v).max(0) as usize;
    *MENU.lock() = ((appmenu::leak_rows(&made), lines), (at(d.win.x, x), at(d.win.y, y)));
    d.menu = MENU_FILECTX;
    draw_panel(d);
}

pub(super) fn menu_rows() -> Rows {
    MENU.lock().0
}

pub(super) fn menu_spot() -> (usize, usize) {
    MENU.lock().1
}

pub(super) fn menu_pick(row: u8) {
    WIN.send(applink::EV_PICKED, row as i32);
}

// ---- what is done with files ----

/// Do something with the drives on a thread of its own; then the folder is shown again.
fn background(f: impl FnOnce() + Send + 'static) {
    let _ = crate::sched::spawn(move || {
        f();
        changed();
    });
}

/// Do something to the stick, then read the folder and the bin again, and say how it went.
fn on_stick(f: impl FnOnce() -> Result<String, String> + Send + 'static) {
    let _ = crate::sched::spawn(move || {
        let r = f();
        files::refresh_here();
        let _ = bin();
        changed();
        match r {
            Ok(m) if m.is_empty() => {}
            Ok(m) | Err(m) => say(&m),
        }
    });
}

/// Ctrl+C / Ctrl+X: files on the clipboard.
pub(crate) fn copy(p: Picked, cut: bool) {
    if p.refs.len() > 1 {
        say(&format!("{} {} items", if cut { "Cut" } else { "Copied" }, p.refs.len()));
    }
    clipboard::set_file(p.refs);
}

/// Ctrl+V: copy or move the files on the clipboard into the open folder.
pub(crate) fn paste() {
    if let Some(Clip::File(f)) = clipboard::get() {
        paste_files(f);
    }
}

pub(super) fn paste_files(rs: Vec<FileRef>) {
    if let Err(e) = files::paste_target() {
        return say(&e);
    }
    background(move || {
        let Some(first) = rs.first() else { return };
        let cut = first.cut;
        if rs.len() > 1 {
            say(&format!("{} {} items...", if cut { "Moving" } else { "Copying" }, rs.len()));
        } else if first.dir || first.size > 8 << 20 {
            say(&format!("{} \"{}\"...", if cut { "Moving" } else { "Copying" }, first.name));
        }
        let mut done = Ok(String::new());
        for r in &rs {
            done = files::paste(r);
            if done.is_err() {
                break;
            }
        }
        match done {
            Ok(m) => {
                if cut {
                    clipboard::clear();
                }
                say(&if rs.len() > 1 { format!("{} {} items", if cut { "Moved" } else { "Copied" }, rs.len()) } else { m });
            }
            Err(e) => say(&e),
        }
    });
}

/// Open folder `p`, then paste there (as Windows does, but you see where it went).
pub(crate) fn paste_into(p: Picked) {
    if let Some(Clip::File(f)) = clipboard::get() {
        let _ = crate::sched::spawn(move || {
            if files::go_into(p.ks[0]) {
                changed();
                paste_files(f);
            }
        });
    }
}

/// Split view: copy (or move) files into the folder on the other side.
pub(crate) fn to_other(p: Picked, cut: bool) {
    if files::split().is_none() {
        return;
    }
    background(move || {
        let n = p.refs.len();
        say(&format!("{} {n} item{} to the other side...", if cut { "Moving" } else { "Copying" }, if n == 1 { "" } else { "s" }));
        match files::paste_to_other(&p.refs) {
            Ok(m) => say(&if n > 1 { format!("{} {n} items", if cut { "Moved" } else { "Copied" }) } else { m }),
            Err(e) => say(&e),
        }
    });
}

pub(crate) fn new_folder() {
    on_stick(|| files::new_folder().map(|n| format!("Made \"{n}\"")));
}

pub(crate) fn undo() {
    on_stick(recycle::undo);
}

/// "\"name\"" for one, "These N items" for several.
fn what(names: &[(&str, bool)]) -> String {
    match names {
        [(n, true)] => format!("\"{n}\" and everything in it"),
        [(n, false)] => format!("\"{n}\""),
        many => format!("These {} items", many.len()),
    }
}

/// Ask the person before `act`, which can't be undone.
fn ask_first(title: &str, body: &str, button: &'static str, act: impl FnOnce() -> Result<String, String> + Send + 'static) {
    if view() == View::Files {
        super::ask(title, body, button, move || {
            WIN.send(applink::EV_ANSWERED, 0);
            on_stick(act);
        });
    }
}

fn ask_for_good(names: &[(&str, bool)], act: impl FnOnce() -> Result<String, String> + Send + 'static) {
    ask_first("Delete permanently?", &format!("{} will be gone for good. This can't be undone.", what(names)), "Delete", act);
}

/// Delete files: to the bin (true: under way), or for good (asks first).
pub(crate) fn delete(p: Picked, forever: bool) -> Result<bool, String> {
    let (disk, start) = p.drive?;
    // System files (settings, keys...) are never deleted; with Select All the rest go.
    let (kept, go): (Vec<FileRef>, Vec<FileRef>) = p.refs.into_iter().partition(|r| recycle::protected(&p.path, &r.name));
    match (kept.as_slice(), go.is_empty()) {
        ([one], true) => return Err(format!("\"{}\" is needed by Zarus OS and can't be deleted", one.name)),
        (_, true) => return Err(String::from("These files are needed by Zarus OS and can't be deleted")),
        ([], false) => {}
        ([_], false) => say("1 system file needed by Zarus OS stays"),
        (k, false) => say(&format!("{} system files needed by Zarus OS stay", k.len())),
    }
    let (folder, names): (Vec<String>, Vec<String>) = (p.path, go.iter().map(|r| r.name.clone()).collect());
    if forever {
        ask_for_good(&go.iter().map(|r| (r.name.as_str(), r.dir)).collect::<Vec<_>>(), move || {
            for name in &names {
                recycle::delete_forever(disk, start, &folder, name)?;
            }
            Ok(String::new())
        });
        return Ok(false);
    }
    on_stick(move || {
        recycle::delete_many(disk, start, &folder, &names)?;
        Ok(if names.len() > 1 { format!("Moved {} items to the Recycle Bin", names.len()) } else { String::new() })
    });
    Ok(true)
}

// ---- the Recycle Bin ----

/// Whether the bin held anything when last read (the desktop icon's dot), and whether it has
/// been read since the start.
static BIN_FULL: AtomicBool = AtomicBool::new(false);
static BIN_READ: AtomicBool = AtomicBool::new(false);

/// What the bin holds. (Reads the disk: never with the desktop held.)
pub(crate) fn bin() -> Result<Vec<recycle::BinItem>, String> {
    let r = files::stick().ok_or_else(|| String::from("No USB stick")).and_then(|(d, s)| recycle::list(d, s));
    let full = r.as_ref().is_ok_and(|v| !v.is_empty());
    BIN_READ.store(true, Ordering::Relaxed);
    if BIN_FULL.swap(full, Ordering::Relaxed) != full {
        deskicons::refresh();
        changed();
    }
    r
}

/// Is anything in it, as far as is known?
pub(crate) fn bin_known_full() -> bool {
    BIN_FULL.load(Ordering::Relaxed)
}

/// The desktop icon: is anything in the bin? (Read once in the background at first.)
pub(super) fn bin_full() -> bool {
    if !BIN_READ.swap(true, Ordering::Relaxed) {
        let _ = crate::sched::spawn(|| _ = bin());
    }
    bin_known_full()
}

/// Open the Recycle Bin page (the desktop's icon).
pub(super) fn open_bin() {
    command("Recycle Bin");
}

/// Restore the bin's items `ids` (none named: all).
pub(crate) fn restore(ids: Vec<String>) -> Result<(), String> {
    let (disk, start) = files::stick().ok_or("No USB stick")?;
    on_stick(move || {
        let ids = if ids.is_empty() { recycle::list(disk, start)?.into_iter().map(|i| i.id).collect() } else { ids };
        let mut last = String::new();
        for id in &ids {
            last = recycle::restore(disk, start, id)?;
        }
        Ok(if ids.len() == 1 { format!("Restored \"{last}\"") } else { format!("Restored {} items", ids.len()) })
    });
    Ok(())
}

/// Delete the bin's items `ids` for good (asks first).
pub(crate) fn purge(ids: &[String]) -> Result<(), String> {
    let (disk, start) = files::stick().ok_or("No USB stick")?;
    let its: Vec<_> = recycle::list(disk, start)?.into_iter().filter(|i| ids.contains(&i.id)).collect();
    if its.is_empty() {
        return Err(String::from("That isn't in the Recycle Bin any more"));
    }
    let names: Vec<_> = its.iter().map(|i| (i.name.clone(), i.dir)).collect();
    ask_for_good(&names.iter().map(|n| (n.0.as_str(), n.1)).collect::<Vec<_>>(), move || {
        for it in &its {
            recycle::purge(disk, start, Some(&it.id))?;
        }
        Ok(String::new())
    });
    Ok(())
}

/// Empty the bin (asks first).
pub(crate) fn empty_bin() -> Result<(), String> {
    let (disk, start) = files::stick().ok_or("No USB stick")?;
    let n = recycle::list(disk, start)?.len();
    let body = format!("{n} item{} will be gone for good. This can't be undone.", if n == 1 { "" } else { "s" });
    ask_first("Empty the Recycle Bin?", &body, "Empty Bin", move || recycle::purge(disk, start, None).map(|_| String::new()));
    Ok(())
}

/// A recycle-bin icon: lid, can with ribs, a blue dot when something is in it. (The one in
/// Files' sidebar is in apps/files/src/explorer.rs.)
pub(super) fn bin_icon(x: usize, y: usize, s: usize, full: bool, bg: Color) {
    let f = |v: f32| (s as f32 * v) as usize;
    let (body, lid, rib) = (Color(0xAA, 0xB4, 0xC4), Color(0xD0, 0xD6, 0xE0), Color(0x74, 0x7C, 0x8C));
    aa_round_own(x + f(0.2), y + f(0.24), f(0.6), f(0.7), f(0.08).max(2), body, bg);
    aa_round_own(x + f(0.38), y + f(0.04), f(0.24), f(0.14), f(0.04).max(1), lid, bg);
    aa_round_own(x + f(0.1), y + f(0.13), f(0.8), f(0.12), f(0.05).max(1), lid, bg);
    let w = (s / 18).max(1);
    framebuffer::with_console(|c| {
        for k in [0.36, 0.5, 0.64] {
            c.fill_as_is(x + f(k) - w / 2, y + f(0.36), w, f(0.48), rib);
        }
    });
    if full {
        aa_round_own(x + f(0.66), y, f(0.3), f(0.3), f(0.15), accent(), bg);
    }
}

// ---- other apps ----

/// Open a file with what opens its kind. False: nothing does.
pub(crate) fn open(p: Picked) -> bool {
    let (k, name) = (p.ks[0], p.refs[0].name.clone());
    if name.to_ascii_lowercase().ends_with(".exe") {
        // A Windows program on the USB stick: run it (Enter or Open, as in Windows). The
        // sandbox asks before it touches files or the internet.
        if p.drive.is_err() {
            say("Programs run from the USB stick only (the SSD is read-only).");
            return true;
        }
        let mut path = p.path;
        path.push(name.clone());
        let line = format!("\"{}\"", path.join("\\"));
        say(&format!("Starting {name}"));
        let _ = crate::sched::spawn(move || crate::user::shell_command(&line));
    } else if drawapp::layered_name(&name) {
        in_draw(p);
    } else if musicapp::can_play(&name) {
        let _ = crate::sched::spawn(move || musicapp::open(k));
    } else if videoapp::can_play(&name) {
        let _ = crate::sched::spawn(move || videoapp::open(k));
    } else if editapp::is_text(&name) {
        in_editor(p);
    } else {
        return false;
    }
    true
}

pub(crate) fn in_editor(p: Picked) {
    let _ = crate::sched::spawn(move || editapp::edit(p.ks[0]));
}

pub(crate) fn editor_opens(name: &str) -> bool {
    editapp::can_open(name)
}

pub(crate) fn in_draw(mut p: Picked) {
    let _ = crate::sched::spawn(move || drawapp::edit(p.refs.swap_remove(0)));
}

pub(crate) fn as_wallpaper(p: Picked) {
    crate::wallpaper::use_photo(move || files::picture(&p.refs[0]));
}

pub(crate) fn as_profile_photo(p: Picked) {
    // (PNG reading needs a big stack.)
    let _ = crate::sched::spawn_sized(512 * 1024, move || {
        let text = match files::picture(&p.refs[0]) {
            Some((w, h, px)) => {
                let i = crate::photos::use_picked(w, h, &px);
                format!("Now {}'s profile photo", crate::accounts::get(i).map(|a| a.name).unwrap_or_default())
            }
            None => String::from("This picture can't be read (PNG, JPEG and BMP work)"),
        };
        notify(Some(0), "Profile photo", &text);
    });
}

/// The Install sheet for a program package.
pub(crate) fn install(p: &Picked) {
    match files::boot_stick_path(p) {
        Ok(path) => {
            let _ = crate::sched::spawn(move || {
                installui::start(path);
                redraw();
            });
        }
        Err(e) => notify(Some(TILE), "Install", &e),
    }
}

/// A folder as an icon on the desktop.
pub(crate) fn to_desktop(p: &Picked) {
    let name = &p.refs[0].name;
    let mut path = files::crumbs();
    path.push(name.clone());
    let added = deskicons::add(deskicons::Item::Folder(path));
    say(&if added { format!("\"{name}\" added to the desktop") } else { format!("\"{name}\" is on the desktop already") });
}

pub(crate) fn tell(title: &str, body: &str) {
    let short = |t: &str, n: usize| t.chars().take(n).collect::<String>();
    notify(Some(TILE), &short(title, 60), &short(body, 300));
}

/// Show file `name` of \\Downloads picked in Files, and `open` it as a double tap there would.
/// (A web page's file: a program is only shown, starting it takes a tap of its own.)
pub(super) fn show_download(name: &str, open: bool) -> bool {
    let Ok(v) = crate::fat::stick_volume() else { return false };
    let Some(drive) = files::drive_name(v.disk(), v.start_block()) else { return false };
    if !files::open_path(&[drive, String::from("Downloads")]) {
        return false;
    }
    if !files::view().3.iter().any(|i| !i.dir && i.name.eq_ignore_ascii_case(name)) {
        return false;
    }
    show(View::Files);
    changed();
    command(&format!("Pick {name}"));
    if open && !crate::avscan::runs(name) {
        command("Open");
    }
    true
}

// ---- the shell ----

/// The shell's request, and the answer to it.
static ASKED: Mutex<Option<String>> = Mutex::new(None);
static REPLY: Mutex<Option<String>> = Mutex::new(None);
const REPLY_MS: u64 = 10_000;

/// `files select ...` and so on: the program does it. (The shell waits.)
pub(super) fn shell(what: &str) -> String {
    if !WIN.ensure() {
        return WIN.why_not();
    }
    let pid = WIN.link.pid();
    *REPLY.lock() = None;
    *ASKED.lock() = Some(String::from(what));
    WIN.send(applink::EV_GIVEN, 0);
    let until = time::uptime_ms() + REPLY_MS;
    let said = loop {
        if let Some(t) = REPLY.lock().take() {
            break t;
        }
        if WIN.link.pid() != pid || time::uptime_ms() > until {
            break String::from("Files didn't answer");
        }
        crate::sched::sleep_ms(10);
    };
    // It was only started for this.
    if !is_running(TILE) && WIN.link.pid() == pid {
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
