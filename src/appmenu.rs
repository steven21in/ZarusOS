//! The top bar's menus for the app in front (Windows-style File, Edit, View...).
//!
//! While an app is open the bar reads "GO!  Files  File  Edit  View"; Control
//! Panel and Applications move into GO!. Each row may carry its keyboard shortcut
//! after a tab ("Copy\tCtrl+C"); rows that can't be used right now are greyed.

use super::*;
use crate::xhci::{MOD_ALT, MOD_CTRL, MOD_SHIFT, MOD_WIN};

/// (title, rows (label, shortcut), rows a separator follows)
type Menu = (&'static str, &'static [(&'static str, &'static str)], &'static [usize]);

const WINDOW: Menu = ("Window", &[("Minimize", "Win+Down"), ("Maximize", "Win+Up"), ("Close", "Ctrl+W")], &[1]);

const FILES: [Menu; 4] = [
    ("File", &[("New Tab", "Ctrl+T"), ("Close Tab", "Ctrl+W"), ("New Folder", "Ctrl+Shift+N"), ("Open", "Enter"), ("Add to Desktop", ""), ("Close Window", "")], &[1, 4]),
    (
        "Edit",
        &[
            ("Undo Delete", "Ctrl+Z"),
            ("Cut", "Ctrl+X"),
            ("Copy", "Ctrl+C"),
            ("Paste", "Ctrl+V"),
            ("Delete", "Del"),
            ("Delete Permanently", "Shift+Del"),
            ("Rename", "F2"),
            ("Select All", "Ctrl+A"),
            ("Select None", "Esc"),
            ("Invert Selection", ""),
        ],
        &[0, 3, 6],
    ),
    // No "Go" menu: it read like the GO! button beside it.
    (
        "View",
        &[
            ("Icons", ""),
            ("Details", ""),
            ("Preview Pane", ""),
            ("Sort by Name", ""),
            ("Sort by Date", ""),
            ("Sort by Type", ""),
            ("Sort by Size", ""),
            ("Refresh", "F5"),
            ("Back", "Alt+Left"),
            ("Forward", "Alt+Right"),
            ("Up", "Alt+Up"),
            ("This PC", ""),
            ("USB Stick", ""),
            ("Recycle Bin", ""),
        ],
        &[2, 6, 7, 10],
    ),
    (
        "Tools",
        &[
            ("Split View", "Ctrl+\\"),
            ("Copy to Other Side", "F5"),
            ("Move to Other Side", "F6"),
            ("Rename Many...", ""),
            ("Look for Drives Again", ""),
        ],
        &[0, 2, 3],
    ),
];
const TERMINAL: [Menu; 3] = [
    ("Edit", &[("Cut Line", ""), ("Copy", "Ctrl+Shift+C"), ("Paste", "Ctrl+V"), ("Clear", "Ctrl+L")], &[2]),
    ("View", &[("On-Screen Keyboard", "")], &[]),
    WINDOW,
];
const DRAW: [Menu; 7] = [
    ("File", &[("New...", "Ctrl+N"), ("Open...", "Ctrl+O"), ("Save", "Ctrl+S"), ("Save As...", ""), ("Close Window", "")], &[1, 3]),
    ("Edit", &[("Undo", "Ctrl+Z"), ("Redo", "Ctrl+Y"), ("Cut", "Ctrl+X"), ("Copy Picture", "Ctrl+C"), ("Paste", "Ctrl+V"), ("Clear Layer", ""), ("Find...", "Ctrl+F")], &[1, 4, 5]),
    (
        "Image",
        &[
            ("Crop and Straighten", "C"),
            ("Resize...", ""),
            ("Rotate Right", ""),
            ("Rotate Left", ""),
            ("Flip Left to Right", ""),
            ("Flip Top to Bottom", ""),
            ("Light and Colour", ""),
            ("Curves", ""),
            ("Levels", ""),
        ],
        &[1, 3, 5],
    ),
    (
        "Layer",
        &[("New Layer", ""), ("Duplicate Layer", ""), ("Merge Down", ""), ("Add Mask", ""), ("Move Up", ""), ("Move Down", ""), ("Delete Layer", "")],
        &[2, 3, 5],
    ),
    (
        "Select",
        &[
            ("Select All", "Ctrl+A"),
            ("Deselect", "Ctrl+D"),
            ("Invert Selection", "Ctrl+Shift+I"),
            ("Copy to New Layer", "Ctrl+J"),
            ("Cut to New Layer", ""),
            ("Mask from Selection", ""),
            ("Fill with Colour", ""),
            ("Erase Selected", "Del"),
        ],
        &[2, 5],
    ),
    ("View", &[("Zoom In", "+"), ("Zoom Out", "-"), ("Fit to Window", "0"), ("Actual Size", "1")], &[1]),
    WINDOW,
];
const EDITOR: [Menu; 6] = [
    (
        "File",
        &[
            ("New Tab", "Ctrl+N"),
            ("Open...", "Ctrl+O"),
            ("Save", "Ctrl+S"),
            ("Save As...", "Ctrl+Shift+S"),
            ("Save All", ""),
            ("Close Tab", "Ctrl+W"),
            ("Close Window", ""),
        ],
        &[1, 4],
    ),
    (
        "Edit",
        &[
            ("Undo", "Ctrl+Z"),
            ("Redo", "Ctrl+Y"),
            ("Cut", "Ctrl+X"),
            ("Copy", "Ctrl+C"),
            ("Paste", "Ctrl+V"),
            ("Select All", "Ctrl+A"),
            ("Column Selection", "Alt+Shift+Arrows"),
            ("Upper Case", "Ctrl+Shift+U"),
            ("Lower Case", "Ctrl+U"),
            ("Title Case", ""),
        ],
        &[1, 4, 6],
    ),
    (
        "Search",
        &[
            ("Find...", "Ctrl+F"),
            ("Replace...", "Ctrl+H"),
            ("Find Next", "F3"),
            ("Find Previous", "Shift+F3"),
            ("Find in Files...", "Ctrl+Shift+F"),
            ("Go to Line...", "Ctrl+G"),
            ("Matching Bracket", "Ctrl+M"),
            ("Bookmark", "Ctrl+F2"),
            ("Next Bookmark", "F2"),
            ("Previous Bookmark", "Shift+F2"),
            ("Clear Bookmarks", ""),
            ("Pattern Help", ""),
        ],
        &[1, 3, 4, 6, 10],
    ),
    (
        "View",
        &[("Word Wrap", ""), ("Side Panel", "Ctrl+B"), ("Split View", ""), ("Other Side", "F6"), ("Zoom In", "Ctrl++"), ("Zoom Out", "Ctrl+-"), ("Actual Size", "Ctrl+0")],
        &[1, 3],
    ),
    (
        "Tools",
        &[("Sort Lines A to Z", ""), ("Sort Lines Z to A", ""), ("Remove Duplicate Lines", ""), ("Windows Line Ends", ""), ("Unix Line Ends", ""), ("Save as UTF-8", "")],
        &[2, 4],
    ),
    WINDOW,
];
const VIDEO: [Menu; 4] = [
    ("File", &[("All Videos", ""), ("Look for Videos Again", ""), ("Close Window", "")], &[1]),
    ("Playback", &[("Play or Pause", "Space"), ("10 Seconds Back", "Left"), ("10 Seconds Forward", "Right"), ("From the Start", ""), ("Slower", "-"), ("Faster", "+"), ("Normal Speed", "")], &[0, 3]),
    ("View", &[("Full Screen", "F11"), ("Picture in Picture", "P"), ("Subtitles", "C"), ("Lock Touch", ""), ("Zoom In", "Ctrl++"), ("Zoom Out", "Ctrl+-"), ("Whole Picture", "Ctrl+0")], &[3]),
    WINDOW,
];
const MUSIC: [Menu; 4] = [
    ("File", &[("New Playlist...", "Ctrl+N"), ("Look for Music Again", ""), ("Close Window", "")], &[0, 1]),
    ("Playback", &[("Play or Pause", ""), ("Next Song", ""), ("Previous Song", ""), ("Shuffle", ""), ("Repeat", ""), ("Favourite", ""), ("Clear the Queue", "")], &[2, 4]),
    ("View", &[("Songs", ""), ("Albums", ""), ("Artists", ""), ("Folders", ""), ("Favourites", ""), ("Radio", ""), ("Queue", ""), ("Search...", "Ctrl+F")], &[5, 6]),
    WINDOW,
];
const STORE: [Menu; 2] = [("View", &[("Home", ""), ("All Apps", ""), ("Updates", ""), ("Search...", "Ctrl+F"), ("Check for Updates", "F5")], &[2, 3]), WINDOW];
const SETTINGS: [Menu; 2] = [
    (
        "View",
        &[
            ("Account", ""),
            ("Wi-Fi", ""),
            ("Bluetooth", ""),
            ("Display", ""),
            ("Wallpaper & Themes", ""),
            ("Keyboard", ""),
            ("Battery & Sleep", ""),
            ("Face ID & PIN", ""),
            ("Lock Screen", ""),
            ("Storage", ""),
            ("About", ""),
        ],
        &[2, 6, 8],
    ),
    WINDOW,
];
const ACTIVITY: [Menu; 2] = [("View", &[("Apps", ""), ("Processes", ""), ("Threads", "")], &[]), WINDOW];
const CAMERA: [Menu; 2] = [("Tools", &[("Smart Tune", ""), ("Reset Settings", ""), ("Forget What It Learnt...", "")], &[1]), WINDOW];
const GALLERY: [Menu; 4] = [
    ("Photo", &[("Favourite", ""), ("Edit in Draw", ""), ("Use as Wallpaper", ""), ("Make Collage", ""), ("Make GIF", ""), ("Make Video", ""), ("Move to Album...", ""), ("Copy to Album...", ""), ("Move to Private Album...", "")], &[3, 6]),
    ("Edit", &[("Undo Delete", "Ctrl+Z"), ("Delete", "Del"), ("Select All", "Ctrl+A"), ("Select None", "Esc")], &[0, 1]),
    ("View", &[("Slide Show", "F11"), ("Details", ""), ("Search...", "Ctrl+F"), ("Stories", ""), ("Clean Up", ""), ("Recycle Bin", ""), ("Private Album", "")], &[1]),
    WINDOW,
];
const OTHER: [Menu; 1] = [WINDOW];

/// The menus of screen `v` (none on the desktop and the lock screen).
pub(super) fn menus(v: View) -> &'static [Menu] {
    match v {
        View::Home | View::Lock => &[],
        View::Files => &FILES,
        View::Terminal => &TERMINAL,
        View::Draw => &DRAW,
        View::Editor => &EDITOR,
        View::Music => &MUSIC,
        View::Video => &VIDEO,
        View::Store => &STORE,
        View::Settings => &SETTINGS,
        View::Activity => &ACTIVITY,
        View::App if APP.load(Ordering::Relaxed) == 2 => &CAMERA,
        View::Gallery => &GALLERY,
        _ => &OTHER,
    }
}

/// Can row `label` of screen `v` be used now?
fn usable(v: View, label: &str) -> bool {
    match (v, label) {
        (View::Files, "Paste") => crate::clipboard::has_file(),
        (View::Files, "Undo Delete") => crate::recycle::can_undo(),
        (View::Files, "Cut" | "Copy" | "Delete" | "Delete Permanently" | "Open" | "Rename" | "Rename Many..." | "Add to Desktop" | "New Folder" | "Back" | "Forward" | "Up" | "Copy to Other Side" | "Move to Other Side") => filesapp::can(label),
        (View::Gallery, "Undo Delete") => crate::recycle::can_undo(),
        (View::Gallery, "Delete" | "Select All" | "Select None" | "Slide Show" | "Favourite" | "Edit in Draw" | "Use as Wallpaper" | "Move to Album..." | "Copy to Album..." | "Details" | "Search..." | "Clean Up" | "Recycle Bin" | "Private Album" | "Stories" | "Make Collage" | "Make GIF" | "Make Video" | "Move to Private Album...") => galleryapp::can(label),
        (View::App, "Forget What It Learnt...") => crate::camsmart::taken() > 0,
        (View::App, "Reset Settings") => crate::camsmart::changed_by_hand(),
        (View::Draw, "Paste") => crate::clipboard::has_picture(),
        (View::Draw, "Undo") => drawapp::can(true),
        (View::Draw, "Redo") => drawapp::can(false),
        (View::Draw, "Cut" | "Deselect" | "Invert Selection" | "Copy to New Layer" | "Cut to New Layer" | "Mask from Selection" | "Erase Selected") => {
            drawapp::selected()
        }
        (View::Draw, "Find...") => drawapp::reading(),
        // (What only pictures have.)
        (
            View::Draw,
            "Clear Layer" | "Crop and Straighten" | "Resize..." | "Flip Left to Right" | "Flip Top to Bottom" | "Light and Colour" | "Curves" | "Levels" | "New Layer"
            | "Duplicate Layer" | "Merge Down" | "Add Mask" | "Move Up" | "Move Down" | "Delete Layer" | "Fill with Colour",
        ) => !drawapp::reading(),
        (View::Editor, l) => editapp::can(l),
        (View::Music, l) => musicapp::can(l),
        (View::Video, l) => videoapp::can(l),
        _ => true,
    }
}

/// Rows of menu `k` of screen `v` for the menu drawing: "label\tshortcut", greyed rows
/// marked `Action::Cancel`. Built once per combination and kept (menus take
/// `'static` rows).
pub(super) fn rows(v: View, k: usize) -> (&'static [(&'static str, Action)], &'static [usize]) {
    type Built = (u8, usize, u32, &'static [(&'static str, Action)]);
    static BUILT: Mutex<Vec<Built>> = Mutex::new(Vec::new());
    let Some(&(_, list, seps)) = menus(v).get(k) else { return (&[], &[]) };
    let mut off = 0u32;
    for (n, (label, _)) in list.iter().enumerate() {
        if !usable(v, label) {
            off |= 1 << n;
        }
    }
    // Rows whose wording follows a setting (kept apart in the cache by the top bit).
    let pane = v == View::Files && filesapp::WIN.line("pane ") == "1";
    let camera = v == View::App && APP.load(Ordering::Relaxed) == 2;
    let smart = camera && crate::camsmart::on();
    if pane || smart {
        off |= 1 << 31;
    }
    if camera {
        off |= 1 << 30; // (other apps share `View::App` but not these menus)
    }
    let mut built = BUILT.lock();
    if let Some(b) = built.iter().find(|b| b.0 == v as u8 && b.1 == k && b.2 == off) {
        return (b.3, seps);
    }
    let made: Vec<(&'static str, Action)> = list
        .iter()
        .enumerate()
        .map(|(n, (label, key))| {
            let label: &'static str = match *label {
                "Preview Pane" if pane => "Hide Preview Pane",
                "Preview Pane" => "Show Preview Pane",
                "Smart Tune" if smart => "Turn Smart Tune Off",
                "Smart Tune" => "Turn Smart Tune On",
                l => l,
            };
            let text: &'static str = if key.is_empty() { label } else { alloc::boxed::Box::leak(format!("{label}\t{key}").into_boxed_str()) };
            (text, if off & (1 << n) != 0 { Action::Cancel } else { Action::Lock })
        })
        .collect();
    let rows: &'static [(&'static str, Action)] = alloc::boxed::Box::leak(made.into_boxed_slice());
    built.push((v as u8, k, off, rows));
    (rows, seps)
}

/// Row `label` of menu `m` was picked (on its own thread: nothing is held).
pub(super) fn pick(v: View, m: u8, label: &str) {
    let label = label.split('\t').next().unwrap_or("");
    let title = menus(v).get(m as usize).map_or("", |m| m.0);
    match (title, label) {
        ("Window", "Minimize") => shortcut(MOD_WIN, 0x51),
        ("Window", "Maximize") => shortcut(MOD_WIN, 0x52),
        ("Window", "Close") | ("File", "Close Window") => shortcut(MOD_ALT, 0x3D),
        _ => match v {
            View::Files => filesapp::command(label),
            View::Terminal => match label {
                "Cut Line" => clipui::copy(true),
                "Copy" => clipui::copy(false),
                "Clear" => crate::term::clear(),
                "Paste" => clipui::paste(),
                "On-Screen Keyboard" => {
                    ui::toggle_keyboard();
                    if let Some(d) = DESK.lock().as_mut() {
                        draw_bar(d);
                    }
                }
                _ => {}
            },
            View::Draw => drawapp::command(label),
            View::Editor => editapp::command(label),
            View::Music => musicapp::command(label),
            View::Video => videoapp::command(label),
            View::Store => storeapp::command(label),
            View::Settings => {
                let names = ["account", "wifi", "bluetooth", "display", "themes", "keyboard", "battery", "face", "lock", "storage", "about"];
                let list = menus(v).first().map_or(&[][..], |m| m.1);
                if let Some(n) = list.iter().position(|r| r.0 == label) {
                    open_settings(names[n]);
                }
            }
            View::App => match label {
                "Turn Smart Tune Off" => crate::camsmart::set_on(false),
                "Turn Smart Tune On" => crate::camsmart::set_on(true),
                "Reset Settings" => crate::camsmart::reset(),
                "Forget What It Learnt..." => camapp::ask_forget(),
                _ => {}
            },
            View::Gallery => galleryapp::command(label),
            View::Activity => match label {
                "Apps" => set_activity_tab(0),
                "Processes" => set_activity_tab(1),
                "Threads" => set_activity_tab(2),
                _ => {}
            },
            _ => {}
        },
    }
}

// ---- GO!: Force Quit ----

pub(super) const FORCE_QUIT: &str = "force quit";

/// The program behind the app in front: a Windows program, the browser or one of our own
/// (0: the app is a part of the desktop).
fn front_program() -> u64 {
    match view() {
        View::Win => winapp::front_pid(),
        v => progwin::of_view(v).map_or(0, |p| p.link.pid()),
    }
}

/// The programs that the app in front started, and those that they started. The Terminal's
/// is the one that runs in it.
fn front_children() -> Vec<u64> {
    let (top, mut all) = match view() {
        View::Terminal => {
            let pid = crate::user::foreground_pid();
            (pid, Vec::from_iter((pid != 0).then_some(pid)))
        }
        _ => (front_program(), Vec::new()),
    };
    if top != 0 {
        all.extend(crate::user::children(top));
    }
    all
}

/// End the app in front and the programs that it started. Nobody is asked
/// (the row took two taps): this is for an app that no longer answers.
pub(super) fn force_quit() {
    let (v, pid, children) = (view(), front_program(), front_children());
    crate::println!("[end] force quit: program {pid}, started {children:?}");
    if v == View::Win {
        crate::user::kill(pid); // (first, so that it doesn't start its helpers again)
    }
    for &c in &children {
        crate::user::kill(c);
    }
    crate::sched::spawn(move || {
        // (A Windows program's window goes with it: winapp's pump sees that.)
        if v != View::Win && view() == v {
            close_front_as(true);
        }
        // One that was just being started wasn't in the list yet.
        for _ in 0..10 {
            crate::sched::sleep_ms(100);
            for c in crate::user::children(pid).into_iter().filter(|_| pid != 0) {
                crate::user::kill(c);
            }
        }
    });
}

/// Keys for the app in front that aren't global shortcuts (Delete, F5, Ctrl+Z...).
/// True: used.
pub(super) fn key(mods: u8, code: u8) -> bool {
    // The Rename sheet is open: no Delete, Ctrl+A ... behind it.
    if view() == View::Files && (super::installui::open() || filesapp::WIN.line("sheet ") == "rename") {
        return true;
    }
    match (view(), mods, code) {
        // Typing a path (its own keys are taken before this): other shortcuts wait.
        (View::Files, m, c) if filesapp::typing() && m & (MOD_CTRL | MOD_ALT) != 0 && c != 0x1A => {}
        // Ctrl+L, Alt+D: type a path (as in Windows Explorer).
        (View::Files, MOD_CTRL, 0x0F) | (View::Files, MOD_ALT, 0x07) => filesapp::command("Edit Path"),
        (View::Files, MOD_CTRL, 0x17) => filesapp::command("New Tab"),
        (View::Files, MOD_CTRL, 0x2B) => filesapp::command("Next Tab"),
        (View::Files, m, 0x2B) if m == MOD_CTRL | MOD_SHIFT => filesapp::command("Previous Tab"),
        // Ctrl+W in Files closes the tab, the window only with one tab left.
        (View::Files, MOD_CTRL, 0x1A) if crate::files::tabs().0.len() > 1 => filesapp::command("Close Tab"),
        (_, MOD_CTRL, 0x1A) => shortcut(MOD_ALT, 0x3D), // Ctrl+W: close
        (View::Files, m, 0x4C) if m & !MOD_SHIFT == 0 => filesapp::command(if m & MOD_SHIFT != 0 { "Delete Permanently" } else { "Delete" }),
        (View::Files, MOD_CTRL, 0x04) => filesapp::command("Select All"),
        (View::Files, MOD_CTRL, 0x1D) => filesapp::command("Undo Delete"),
        (View::Files, m, 0x11) if m == MOD_CTRL | MOD_SHIFT => filesapp::command("New Folder"),
        (View::Files, 0, 0x3E) if filesapp::can("Copy to Other Side") => filesapp::command("Copy to Other Side"),
        (View::Files, 0, 0x3F) if filesapp::can("Move to Other Side") => filesapp::command("Move to Other Side"),
        (View::Files, 0, 0x3E) => filesapp::command("Refresh"),
        (View::Files, 0, 0x3B) => filesapp::command("Rename"),
        (View::Files, MOD_CTRL, 0x31) => filesapp::command("Split View"),
        (View::Files, MOD_ALT, 0x50) => filesapp::command("Back"),
        (View::Files, MOD_ALT, 0x4F) => filesapp::command("Forward"),
        (View::Files, MOD_ALT, 0x52) => filesapp::command("Up"),
        (View::Gallery, 0, 0x4C) => galleryapp::command("Delete"),
        (View::Gallery, 0, 0x44) => galleryapp::command("Slide Show"),
        (View::Gallery, MOD_CTRL, 0x09) => galleryapp::command("Search..."),
        (View::Gallery, MOD_CTRL, 0x04) => galleryapp::command("Select All"),
        (View::Gallery, MOD_CTRL, 0x1D) => galleryapp::command("Undo Delete"),
        (View::Video, 0, 0x44) => videoapp::command("Full Screen"),
        // (With Shift too: + is on the = key.)
        (View::Video, m, 0x2E | 0x57) if m & !MOD_SHIFT == MOD_CTRL => videoapp::command("Zoom In"),
        (View::Video, MOD_CTRL, 0x2D | 0x56) => videoapp::command("Zoom Out"),
        (View::Video, MOD_CTRL, 0x27 | 0x62) => videoapp::command("Whole Picture"),
        (View::Store, MOD_CTRL, 0x09) => storeapp::command("Search..."),
        (View::Store, 0, 0x3E) => storeapp::command("Check for Updates"),
        (View::Music, MOD_CTRL, 0x09) => musicapp::command("Search..."),
        (View::Music, MOD_CTRL, 0x11) => musicapp::command("New Playlist..."),
        (View::Draw, MOD_CTRL, 0x11) => drawapp::command("New..."),
        (View::Draw, MOD_CTRL, 0x12) => drawapp::command("Open..."),
        (View::Draw, MOD_CTRL, 0x16) => drawapp::command("Save"),
        (View::Draw, MOD_CTRL, 0x1D) => drawapp::command("Undo"),
        (View::Draw, MOD_CTRL, 0x1C) => drawapp::command("Redo"),
        (View::Draw, MOD_CTRL, 0x09) if drawapp::reading() => drawapp::command("Find..."),
        (View::Draw, MOD_CTRL, 0x04) => drawapp::command("Select All"),
        (View::Draw, MOD_CTRL, 0x07) => drawapp::command("Deselect"),
        (View::Draw, MOD_CTRL, 0x0D) => drawapp::command("Copy to New Layer"),
        (View::Draw, m, 0x0C) if m == MOD_CTRL | MOD_SHIFT => drawapp::command("Invert Selection"),
        (View::Draw, 0, 0x4C) if drawapp::selected() => drawapp::command("Erase Selected"),
        (View::Draw, m, 0x1D) if m == MOD_CTRL | MOD_SHIFT => drawapp::command("Redo"),
        _ => return false,
    }
    true
}

/// Rows for a right-click menu: (label, shortcut, usable). Unusable rows are greyed
/// (`Action::Cancel`). Built once per combination and kept (menus take `'static` rows).
pub(super) fn leak_rows(spec: &[(&'static str, &'static str, bool)]) -> &'static [(&'static str, Action)] {
    static BUILT: Mutex<Vec<(String, &'static [(&'static str, Action)])>> = Mutex::new(Vec::new());
    let key: String = spec.iter().map(|(l, _, on)| format!("{l}{}|", *on as u8)).collect();
    let mut built = BUILT.lock();
    if let Some(b) = built.iter().find(|b| b.0 == key) {
        return b.1;
    }
    let made: Vec<(&'static str, Action)> = spec
        .iter()
        .map(|(label, key, on)| {
            let text: &'static str = if key.is_empty() { label } else { alloc::boxed::Box::leak(format!("{label}\t{key}").into_boxed_str()) };
            (text, if *on { Action::Lock } else { Action::Cancel })
        })
        .collect();
    let rows: &'static [(&'static str, Action)] = alloc::boxed::Box::leak(made.into_boxed_slice());
    built.push((key, rows));
    rows
}
