//! Icons on the desktop (This PC, Network, USB Stick and the person's own shortcuts
//! to apps and folders), and which apps the dock keeps. Saved on the stick in
//! DESKTOP.BIN.
//!
//! Tap selects an icon, a double tap opens it, a long press gives its menu.

use super::*;
use core::sync::atomic::AtomicU32;

const FILE: &[u8; 11] = b"DESKTOP BIN";
const MAGIC: &str = "LZDSK001";

#[derive(Clone, PartialEq)]
pub(super) enum Item {
    Pc,
    Net,
    Stick,
    /// The Recycle Bin.
    Bin,
    /// A shortcut to an app (`TILES` index).
    App(u8),
    /// A shortcut to a folder: its path bar names, drive first.
    Folder(Vec<String>),
    /// An installed Windows program (its name in `crate::install`).
    Program(String),
}

/// Dock entries for installed programs are kept with the folders: [PROGRAM, name].
const PROGRAM: &str = "*program";
/// Dock entries for the desktop's system icons (This PC, Network, USB Stick, Recycle
/// Bin) too: [SYSTEM, key].
const SYSTEM: &str = "*system";
/// The colour of an installed Windows program's icon.
pub(super) const PROGRAM_COLOR: Color = Color(0x8E, 0x5C, 0xE0);

/// The person's shortcuts, in order.
static SHORTCUTS: Mutex<Vec<Item>> = Mutex::new(Vec::new());
/// Apps taken off the dock (bit per `TILES` index). Open apps still show there.
/// The System Log's bit means the opposite (kept there), so settings saved before
/// there was one leave it off.
static DOCK_HIDDEN: AtomicU32 = AtomicU32::new(0);
/// The selected icon, as an index into `items()` (u8::MAX: none).
static SELECTED: AtomicU8 = AtomicU8::new(u8::MAX);
/// Last tap: icon and time, for double taps.
static LAST_TAP: Mutex<(u8, u64)> = Mutex::new((u8::MAX, 0));
/// When each finger went down on an icon.
static DOWN_AT: Mutex<[u64; 16]> = Mutex::new([0; 16]);
/// Where each icon is on screen (index into `items()`).
static RECTS: Mutex<Vec<Rect>> = Mutex::new(Vec::new());
/// The icon whose menu is open.
pub(super) static MENU_ICON: AtomicU8 = AtomicU8::new(0);
/// Where the person put icons: (key, column, row). Icons not listed take the first
/// free place, down the first column, then the next.
static PLACES: Mutex<Vec<(String, u16, u16)>> = Mutex::new(Vec::new());
/// Folders kept on the dock, right of the apps (their path bar names).
static DOCK_FOLDERS: Mutex<Vec<Vec<String>>> = Mutex::new(Vec::new());
/// Dock entry numbers from here up are folders (`DOCK_FOLDER + n`), below are apps.
pub(super) const DOCK_FOLDER: usize = 64;
/// Where each finger went down on an icon.
static DOWN_POS: Mutex<[(i32, i32); 16]> = Mutex::new([(0, 0); 16]);
/// An icon being dragged.
struct IconDrag {
    slot: usize,
    k: usize,
    /// The icon's picture and where it is now.
    pic: Vec<u32>,
    at: Rect,
    /// Finger offset inside the picture.
    grab: (i32, i32),
    /// The wallpaper and other icons, without the dragged one (from d.top down).
    backdrop: Vec<u32>,
    /// Which pixels of `pic` are the icon.
    solid: Vec<bool>,
}
static DRAG: Mutex<Option<IconDrag>> = Mutex::new(None);

/// Everything on the desktop, in order.
/// Icons always on the desktop, before the shortcuts (This PC, Network, USB Stick, Recycle Bin).
const FIXED: usize = 4;

/// A shortcut to an app that isn't on this computer now is kept, but not shown.
fn shown(it: &Item) -> bool {
    !matches!(it, Item::App(t) if !app_there(*t as usize))
}

pub(super) fn items() -> Vec<Item> {
    let mut v = alloc::vec![Item::Pc, Item::Net, Item::Stick, Item::Bin];
    debug_assert_eq!(v.len(), FIXED);
    v.extend(SHORTCUTS.lock().iter().filter(|i| shown(i)).cloned());
    v
}

fn title(it: &Item) -> String {
    match it {
        Item::Pc => String::from("This PC"),
        Item::Net => String::from("Network"),
        Item::Stick => String::from("USB Stick"),
        Item::Bin => String::from("Recycle Bin"),
        Item::App(t) => String::from(TILES[*t as usize].title),
        Item::Folder(p) => p.last().cloned().unwrap_or_else(|| String::from("Folder")),
        Item::Program(n) => n.clone(),
    }
}

/// The desktop icon at (x, y): where it is and its whole name (tips.rs).
pub(super) fn name_at(x: i32, y: i32) -> Option<(Rect, String)> {
    let (k, r) = RECTS.lock().iter().copied().enumerate().find(|(_, r)| r.contains(x, y))?;
    Some((r, title(items().get(k)?)))
}

/// One line about an icon, for the shell.
pub(super) fn describe(it: &Item) -> String {
    match it {
        Item::Folder(p) => format!("{} (folder {})", title(it), p.join("/")),
        Item::App(_) => format!("{} (app)", title(it)),
        Item::Program(_) => format!("{} (Windows program)", title(it)),
        _ => title(it),
    }
}

/// What an icon is saved as, for its place.
fn key(it: &Item) -> String {
    match it {
        Item::Pc => String::from("pc"),
        Item::Net => String::from("net"),
        Item::Stick => String::from("stick"),
        Item::Bin => String::from("bin"),
        Item::App(a) => format!("A {a}"),
        Item::Folder(p) => format!("F {}", p.join("/")),
        Item::Program(n) => format!("W {n}"),
    }
}

/// Symbol and colour of its icon (see icons.rs).
fn look(it: &Item) -> (usize, Color) {
    match it {
        Item::Pc => (26, Color(0x0A, 0x84, 0xFF)),
        Item::Net => (3, TILES[3].color),
        Item::Stick => (27, Color(0x8E, 0x8E, 0x93)),
        Item::Bin => (27, Color(0x3A, 0x3F, 0x4E)),
        Item::App(t) => (*t as usize, TILES[*t as usize].color),
        Item::Folder(_) => (10, TILES[10].color),
        Item::Program(_) => (11, PROGRAM_COLOR),
    }
}

// ---- the dock's apps ----

/// Apps that aren't in the dock unless put there (their bit in `DOCK_HIDDEN` says the opposite).
fn asked_for(tile: usize) -> bool {
    matches!(tile, super::logapp::TILE | super::videoapp::TILE | super::storeapp::TILE)
}

pub(super) fn in_dock(tile: usize) -> bool {
    (DOCK_HIDDEN.load(Ordering::Relaxed) & (1 << tile) == 0) != asked_for(tile)
}

pub(super) fn set_in_dock(tile: usize, on: bool) {
    if on != asked_for(tile) {
        DOCK_HIDDEN.fetch_and(!(1u32 << tile), Ordering::Relaxed);
    } else {
        DOCK_HIDDEN.fetch_or(1u32 << tile, Ordering::Relaxed);
    }
    save();
}

// ---- folders on the dock ----

pub(super) fn dock_folders() -> usize {
    DOCK_FOLDERS.lock().len()
}

/// The name a dock folder shows.
pub(super) fn dock_folder_title(n: usize) -> String {
    if let Some(it) = dock_system(n) {
        return title(&it);
    }
    DOCK_FOLDERS.lock().get(n).and_then(|p| p.last().cloned()).unwrap_or_else(|| String::from("Folder"))
}

/// The system icon dock entry `n` (of the folders) stands for, if it is one.
pub(super) fn dock_system(n: usize) -> Option<Item> {
    let f = DOCK_FOLDERS.lock();
    let p = f.get(n).filter(|p| p.len() == 2 && p[0] == SYSTEM)?;
    [Item::Pc, Item::Net, Item::Stick, Item::Bin].into_iter().find(|it| key(it) == p[1])
}

fn system_path(it: &Item) -> Option<[String; 2]> {
    matches!(it, Item::Pc | Item::Net | Item::Stick | Item::Bin).then(|| [String::from(SYSTEM), key(it)])
}

/// Draw a system icon on the dock (`bg`: the colour around it).
pub(super) fn draw_dock_system(it: &Item, x: usize, y: usize, size: usize, down: bool, bg: Color) {
    let (sym, color) = look(it);
    if *it == Item::Bin {
        let color = if down { Color(color.0 / 2, color.1 / 2, color.2 / 2) } else { color };
        if crate::icons::style() == 0 {
            aa_round(x, y, size, size, size / 4, color, bg);
        } else {
            crate::icons::draw_over(crate::icons::BLANK, color, x, y, size, false);
        }
        let s = size * 3 / 4;
        filesapp::bin_icon(x + (size - s) / 2, y + (size - s) / 2, s, filesapp::bin_full(), color);
    } else {
        crate::icons::draw_over(sym, color, x, y, size, down);
    }
}

/// Is dock entry `n` (of the folders) an installed program?
pub(super) fn dock_is_program(n: usize) -> bool {
    DOCK_FOLDERS.lock().get(n).is_some_and(|p| p.len() == 2 && p[0] == PROGRAM)
}

/// Is program `name` kept on the dock?
pub(super) fn program_in_dock(name: &str) -> bool {
    folder_in_dock(&[String::from(PROGRAM), String::from(name)])
}

pub(super) fn set_program_in_dock(name: &str, on: bool) {
    set_folder_in_dock(&[String::from(PROGRAM), String::from(name)], on);
}

pub(super) fn has_program(name: &str) -> bool {
    SHORTCUTS.lock().iter().any(|i| matches!(i, Item::Program(n) if n.eq_ignore_ascii_case(name)))
}

/// Program `name` was uninstalled: its desktop icon and dock entry go. Returns how many.
pub(super) fn forget_program(name: &str) -> usize {
    let mut n = 0;
    {
        let mut s = SHORTCUTS.lock();
        let before = s.len();
        s.retain(|i| !matches!(i, Item::Program(p) if p.eq_ignore_ascii_case(name)));
        n += before - s.len();
        let gone = format!("W {name}");
        PLACES.lock().retain(|p| !p.0.eq_ignore_ascii_case(&gone));
    }
    {
        let mut f = DOCK_FOLDERS.lock();
        let before = f.len();
        f.retain(|p| !(p.len() == 2 && p[0] == PROGRAM && p[1].eq_ignore_ascii_case(name)));
        n += before - f.len();
    }
    if n > 0 {
        SELECTED.store(u8::MAX, Ordering::Relaxed);
        save();
    }
    n
}

fn folder_in_dock(p: &[String]) -> bool {
    DOCK_FOLDERS.lock().iter().any(|f| f.as_slice() == p)
}

fn set_folder_in_dock(p: &[String], on: bool) {
    let mut f = DOCK_FOLDERS.lock();
    f.retain(|x| x.as_slice() != p);
    if on {
        f.push(p.to_vec());
    }
    drop(f);
    save();
}

pub(super) fn remove_dock_folder(n: usize) {
    let mut f = DOCK_FOLDERS.lock();
    if n < f.len() {
        f.remove(n);
    }
    drop(f);
    save();
}

/// Open dock folder `n` in Files. Returns the screen to show.
pub(super) fn open_dock_folder(n: usize) -> Option<View> {
    if let Some(it) = dock_system(n) {
        return open_item(it);
    }
    let p = DOCK_FOLDERS.lock().get(n)?.clone();
    if p.len() == 2 && p[0] == PROGRAM {
        return open_item(Item::Program(p[1].clone()));
    }
    open_item(Item::Folder(p))
}

/// Add a shortcut (once) and save. Returns false if it was there already.
pub(super) fn add(it: Item) -> bool {
    let mut s = SHORTCUTS.lock();
    if s.contains(&it) {
        return false;
    }
    s.push(it);
    drop(s);
    save();
    true
}

pub(super) fn has_app(tile: usize) -> bool {
    SHORTCUTS.lock().contains(&Item::App(tile as u8))
}

/// Put shortcut `it` on the desktop, or take it away.
pub(super) fn set_on_desktop(it: Item, on: bool) {
    if on {
        add(it);
    } else if let Some(k) = items().iter().position(|i| *i == it) {
        remove(k);
    }
}

/// Remove desktop icon `k` (only shortcuts can go).
pub(super) fn remove(k: usize) {
    if let Some(it) = items().get(k).filter(|_| k >= FIXED) {
        SHORTCUTS.lock().retain(|i| i != it);
        let gone = key(it);
        PLACES.lock().retain(|p| p.0 != gone);
    }
    SELECTED.store(u8::MAX, Ordering::Relaxed);
    save();
}

// ---- saved on the stick ----

fn save() {
    let mut t = String::from(MAGIC);
    t.push('\n');
    t.push_str(&format!("H {}\n", DOCK_HIDDEN.load(Ordering::Relaxed)));
    for it in SHORTCUTS.lock().iter() {
        match it {
            Item::App(a) => t.push_str(&format!("A {a}\n")),
            // Names can't hold "/" on FAT, so it separates them.
            Item::Folder(p) => t.push_str(&format!("F {}\n", p.join("/"))),
            Item::Program(n) => t.push_str(&format!("W {n}\n")),
            _ => {}
        }
    }
    for f in DOCK_FOLDERS.lock().iter() {
        t.push_str(&format!("D {}\n", f.join("/")));
    }
    for (k, c, r) in PLACES.lock().iter() {
        t.push_str(&format!("P {c} {r} {k}\n"));
    }
    crate::sched::spawn(move || {
        if let Err(e) = crate::fat::boot_volume().and_then(|(v, _)| v.write_root_file(FILE, t.as_bytes())) {
            crate::println!("desktop: shortcuts not saved: {e}");
        }
    });
}

/// Read DESKTOP.BIN (at start, after the settings).
pub(super) fn load() {
    let r = crate::fat::boot_volume().and_then(|(v, _)| match v.root_file(FILE)? {
        Some(e) => v.read_file(&e).map(Some),
        None => Ok(None),
    });
    let Ok(Some(b)) = r else {
        // A new system that came without some of its apps: zStore, which has them, is in the dock.
        if matches!(r, Ok(None)) && lacks_apps() {
            set_in_dock(super::storeapp::TILE, true);
        }
        return;
    };
    let Ok(text) = core::str::from_utf8(&b) else { return };
    let text = crate::oldnames::shortcuts(text);
    let mut lines = text.lines();
    if lines.next() != Some(MAGIC) {
        crate::println!("desktop: DESKTOP.BIN not understood");
        return;
    }
    let mut list = Vec::new();
    let mut places = Vec::new();
    let mut docked = Vec::new();
    for l in lines {
        let (k, v) = l.split_once(' ').unwrap_or((l, ""));
        match k {
            "H" => DOCK_HIDDEN.store(v.parse().unwrap_or(0), Ordering::Relaxed),
            "A" => {
                if let Some(a) = v.parse::<u8>().ok().filter(|a| (*a as usize) < TILES.len()) {
                    list.push(Item::App(a));
                }
            }
            "F" if !v.is_empty() => list.push(Item::Folder(v.split('/').map(String::from).collect())),
            "W" if !v.is_empty() => list.push(Item::Program(String::from(v))),
            "D" if !v.is_empty() => docked.push(v.split('/').map(String::from).collect()),
            "P" => {
                let mut w = v.splitn(3, ' ');
                if let (Some(Ok(c)), Some(Ok(r)), Some(k)) = (w.next().map(str::parse), w.next().map(str::parse), w.next()) {
                    places.push((String::from(k), c, r));
                }
            }
            _ => {}
        }
    }
    *SHORTCUTS.lock() = list;
    *PLACES.lock() = places;
    *DOCK_FOLDERS.lock() = docked;
}

// ---- drawing ----

/// Icon size, cell width and cell height.
fn metrics(d: &Desk) -> (usize, usize, usize) {
    let icon = d.bar * 5 / 4;
    (icon, icon * 2, icon + d.small.val() + d.bar * 2 / 3)
}

/// The grid: first cell's corner, cell size, columns and rows.
fn grid(d: &Desk) -> (usize, usize, usize, usize, usize, usize) {
    let (_, cw, ch) = metrics(d);
    let (x0, y0) = (d.bar / 4, d.top + d.bar / 3);
    let rows = ((d.h.saturating_sub(y0 + d.bar / 2)) / ch).max(1);
    let cols = (d.w.saturating_sub(x0) / cw).max(1);
    (x0, y0, cw, ch, cols, rows)
}

/// The grid place of every icon: where it was put, else the first free place down
/// the columns from the top left.
fn places(d: &Desk) -> Vec<(usize, usize)> {
    let (_, _, _, _, cols, rows) = grid(d);
    let its = items();
    let saved = PLACES.lock();
    let mut taken = alloc::vec![false; cols * rows];
    let mut out: Vec<Option<(usize, usize)>> = its
        .iter()
        .map(|it| {
            let k = key(it);
            let p = saved.iter().find(|p| p.0 == k).map(|p| (p.1 as usize, p.2 as usize))?;
            // A smaller screen (turned to portrait) may not have that place.
            if p.0 >= cols || p.1 >= rows || taken[p.0 * rows + p.1] {
                return None;
            }
            taken[p.0 * rows + p.1] = true;
            Some(p)
        })
        .collect();
    let mut free = 0;
    for o in out.iter_mut().filter(|o| o.is_none()) {
        while free < taken.len() && taken[free] {
            free += 1;
        }
        if free < taken.len() {
            taken[free] = true;
            *o = Some((free / rows, free % rows));
        } else {
            // No room: off the screen, not drawn.
            *o = Some((cols, 0));
        }
    }
    out.into_iter().map(|o| o.unwrap_or((cols, 0))).collect()
}

fn place_rect(d: &Desk, (col, row): (usize, usize)) -> Rect {
    let (x0, y0, cw, ch, _, _) = grid(d);
    Rect { x: x0 + col * cw, y: y0 + row * ch, w: cw, h: ch }
}

/// Where icon `k` is.
fn cell(d: &Desk, k: usize) -> Rect {
    let p = places(d).get(k).copied().unwrap_or((0, 0));
    place_rect(d, p)
}

/// Draw the desktop icons on the wallpaper (before the floating windows), and set
/// their touch areas.
pub(super) fn draw(d: &Desk) {
    let mut rects = Vec::new();
    let (icon, _, _) = metrics(d);
    let small = d.small;
    let sel = SELECTED.load(Ordering::Relaxed) as usize;
    let h = d.h;
    let (picture, bright) = wallpaper::now().map_or((false, false), |p| (true, p.bright));
    let spots = places(d);
    let dragged = DRAG.lock().as_ref().map(|g| g.k);
    for (k, it) in items().iter().enumerate() {
        let c = place_rect(d, spots[k]);
        if c.y + c.h > d.h || c.x + c.w > d.w {
            rects.push(Rect { x: 0, y: 0, w: 0, h: 0 });
            continue;
        }
        if dragged == Some(k) {
            rects.push(c);
            continue;
        }
        let ix = c.x + (c.w - icon) / 2;
        let iy = c.y + d.bar / 6;
        if k == sel {
            // Selected: a soft light square behind icon and name.
            let bg = wall_color(c.y + c.h / 2, h);
            let lit = Color(bg.0 / 2 + 0x40, bg.1 / 2 + 0x40, bg.2 / 2 + 0x50);
            aa_round_wall(c.x + 4, c.y, c.w - 8, c.h - d.bar / 6, d.bar / 4, lit, bg, 256);
        }
        let (sym, color) = look(it);
        let key = 1u64 << 27 | 1 << 25 | (h as u64) << 12 | (TILT.load(Ordering::Relaxed) + 2048) as u64 & 0xFFF;
        let under = |yy: usize| {
            let w = wall_color(yy, h);
            if k == sel { Color(w.0 / 2 + 0x40, w.1 / 2 + 0x40, w.2 / 2 + 0x50) } else { w }
        };
        if *it == Item::Bin {
            // Drawn here: a dark tile with the bin (and its "something inside" dot).
            let bg = under(iy + icon / 2);
            if crate::icons::style() != 0 {
                crate::icons::draw_over(crate::icons::BLANK, color, ix, iy, icon, false);
            } else if k == sel {
                aa_round(ix, iy, icon, icon, icon / 4, color, bg);
            } else {
                aa_round_wall(ix, iy, icon, icon, icon / 4, color, bg, 256);
            }
            let s = icon * 3 / 4;
            filesapp::bin_icon(ix + (icon - s) / 2, iy + (icon - s) / 2, s, filesapp::bin_full(), color);
        } else if picture && k != sel {
            let near = icon / 10;
            shade_wall(Rect { x: ix + near, y: iy + near * 2, w: icon - 2 * near, h: icon - 2 * near }, near * 2, 130);
            crate::icons::draw_over(sym, color, ix, iy, icon, false);
        } else {
            crate::icons::draw(sym, color, ix, iy, icon, &under, key | ((k == sel) as u64) << 24, false, k != sel);
        }
        if matches!(it, Item::App(_) | Item::Folder(_)) {
            shortcut_arrow(ix, iy + icon - icon / 3, icon / 3, k == sel);
        }
        // The name, cut to the cell.
        let mut name = title(it);
        while name.len() > 1 && framebuffer::text_width(&name, small, false) > c.w - 6 {
            name.pop();
        }
        let lw = framebuffer::text_width(&name, small, false);
        let ly = iy + icon + d.bar / 8;
        let bg = if k == sel {
            let w = wall_color(ly + small.val() / 2, h);
            Color(w.0 / 2 + 0x40, w.1 / 2 + 0x40, w.2 / 2 + 0x50)
        } else {
            wall_color(ly + small.val() / 2, h)
        };
        let lx = c.x + (c.w - lw) / 2;
        if picture && k != sel {
            // White writing on any picture: a soft dark ground, and a shadow of its own.
            shade_wall(Rect { x: lx, y: ly, w: lw, h: small.val() }, small.val() / 2, if bright { 120 } else { 70 });
            framebuffer::with_console(|con| {
                con.draw_text_over(lx + 1, ly + 1, &name, Color(0, 0, 0), small, false);
                con.draw_text_over(lx, ly, &name, Color(0xFF, 0xFF, 0xFF), small, false);
            });
        } else {
            framebuffer::with_console(|con| con.draw_text_sized(lx, ly, &name, colors::TEXT, bg, small, false));
        }
        if picture {
            framebuffer::with_console(|con| con.show_rect(c.x, c.y, c.w, c.h));
        }
        rects.push(c);
    }
    *RECTS.lock() = rects;
}

/// The desktop icon at (x, y), if any (the caller checks nothing covers it).
pub(super) fn hit(x: i32, y: i32) -> Option<u8> {
    RECTS.lock().iter().position(|r| r.contains(x, y)).map(|k| k as u8)
}

/// The little arrow in a white square that marks a shortcut.
fn shortcut_arrow(x: usize, y: usize, s: usize, selected: bool) {
    let s = s.max(12);
    let (white, wall) = (Color(0xFF, 0xFF, 0xFF), wall_color(y + s / 2, WALL_H.load(Ordering::Relaxed)));
    if selected { aa_round(x, y, s, s, s / 5, white, wall) } else { aa_round_wall(x, y, s, s, s / 5, white, wall, 256) }
    let ink = Color(0x1C, 0x1C, 0x1E);
    let t = (s / 10).max(2);
    let (a, b) = (s / 4, s - s / 4);
    framebuffer::with_console(|c| {
        // Diagonal from bottom left to top right, then the head along the top and side.
        for k in 0..(b - a) {
            c.fill_rect(x + a + k, y + b - k - t / 2, t, t, ink);
        }
        let head = (b - a) * 3 / 5;
        c.fill_rect(x + b - head, y + a - t / 2, head + t / 2, t, ink);
        c.fill_rect(x + b - t / 2, y + a - t / 2, t, head + t / 2, ink);
    });
}

// ---- touch ----

pub(super) fn down(d: &mut Desk, slot: usize, k: u8, x: i32, y: i32) {
    DOWN_AT.lock()[slot.min(15)] = time::uptime_ms();
    DOWN_POS.lock()[slot.min(15)] = (x, y);
    if SELECTED.swap(k, Ordering::Relaxed) != k {
        redraw(d);
    }
}

/// The finger lifted from icon `k`: a long press opens its menu, a second tap opens
/// it. Returns the screen to show.
pub(super) fn up(d: &mut Desk, slot: usize, k: u8) -> Option<View> {
    if DRAG.lock().as_ref().is_some_and(|g| g.slot == slot) {
        drop_icon(d);
        return None;
    }
    let now = time::uptime_ms();
    let held = now.saturating_sub(DOWN_AT.lock()[slot.min(15)]);
    if held >= LONG_PRESS_MS {
        MENU_ICON.store(k, Ordering::Relaxed);
        d.menu = MENU_DESKICON;
        draw_panel(d);
        return None;
    }
    let double = {
        let mut last = LAST_TAP.lock();
        let double = last.0 == k && now.saturating_sub(last.1) < 500;
        *last = if double { (u8::MAX, 0) } else { (k, now) };
        double
    };
    if double { open(k as usize) } else { None }
}

/// Open desktop icon `k`. Returns the screen to show.
pub(super) fn open(k: usize) -> Option<View> {
    let it = items().get(k)?.clone();
    SELECTED.store(u8::MAX, Ordering::Relaxed);
    open_item(it)
}

fn open_item(it: Item) -> Option<View> {
    let files = |f: fn(&Item) -> bool, it: Item| {
        crate::sched::spawn(move || {
            if !f(&it) {
                notify(Some(10), "Files", "That folder isn't there any more");
            }
            files_changed();
        });
        Some(View::Files)
    };
    match it {
        Item::Pc => files(|_| {
            crate::files::ensure_locations();
            crate::files::go_home();
            true
        }, it),
        Item::Stick => files(|_| crate::files::open_stick(), it),
        Item::Bin => {
            filesapp::open_bin();
            Some(View::Files)
        }
        Item::Folder(_) => files(|i| if let Item::Folder(p) = i { crate::files::open_path(p) } else { false }, it),
        Item::Net => {
            let mut none = None;
            run_action(TILES[3].action, 3, &mut none)
        }
        Item::App(t) => {
            let mut none = None;
            run_action(TILES[t as usize].action, t, &mut none)
        }
        Item::Program(n) => {
            run_program(&n);
            None
        }
    }
}

/// A tap on the bare wallpaper: nothing selected any more.
pub(super) fn clear_selection(d: &mut Desk) {
    if SELECTED.swap(u8::MAX, Ordering::Relaxed) != u8::MAX {
        redraw(d);
    }
}

/// Draw the desktop again if it's showing (the bin filled or emptied).
pub(super) fn refresh() {
    if view() == View::Home {
        let mut g = DESK.lock();
        if let Some(d) = g.as_mut().filter(|_| view() == View::Home) {
            redraw(d);
        }
    }
}

fn redraw(d: &mut Desk) {
    if view() == View::Home {
        draw_home(d);
        framebuffer::with_console(|c| c.show_rect(0, d.top, d.w, d.h - d.top));
    }
}

/// The long-press menu of desktop icon `k`: "Open", for folders "Add to Dock" (or
/// "Remove from Dock"), and "Remove from Desktop" for shortcuts.
pub(super) fn menu_items() -> &'static [(&'static str, Action)] {
    const SHORTCUT: [(&str, Action); 2] = [("Open", Action::Lock), ("Remove from Desktop", Action::Lock)];
    const FOLDER: [(&str, Action); 3] = [("Open", Action::Lock), ("Add to Dock", Action::Lock), ("Remove from Desktop", Action::Lock)];
    const DOCKED: [(&str, Action); 3] = [("Open", Action::Lock), ("Remove from Dock", Action::Lock), ("Remove from Desktop", Action::Lock)];
    const SYS: [(&str, Action); 2] = [("Open", Action::Lock), ("Add to Dock", Action::Lock)];
    const SYS_DOCKED: [(&str, Action); 2] = [("Open", Action::Lock), ("Remove from Dock", Action::Lock)];
    let k = MENU_ICON.load(Ordering::Relaxed) as usize;
    match items().get(k) {
        Some(it) if system_path(it).is_some_and(|p| folder_in_dock(&p)) => &SYS_DOCKED,
        Some(it) if system_path(it).is_some() => &SYS,
        Some(Item::Folder(p)) if folder_in_dock(p) => &DOCKED,
        Some(Item::Folder(_)) => &FOLDER,
        Some(Item::App(_) | Item::Program(_)) => &SHORTCUT,
        _ => &SHORTCUT[..1],
    }
}

/// Do row `label` of desktop icon `k`'s menu. Returns the screen to show, and
/// whether the dock changed.
pub(super) fn menu_pick(k: usize, label: &str) -> (Option<View>, bool) {
    match label {
        "Open" => (open(k), false),
        "Add to Dock" | "Remove from Dock" => {
            match items().get(k) {
                Some(Item::Folder(p)) => set_folder_in_dock(p, label == "Add to Dock"),
                Some(it) => {
                    if let Some(p) = system_path(it) {
                        set_folder_in_dock(&p, label == "Add to Dock");
                    }
                }
                None => {}
            }
            (None, true)
        }
        "Remove from Desktop" => {
            remove(k);
            (None, false)
        }
        _ => (None, false),
    }
}

/// Where the long-press menu goes: beside the icon.
pub(super) fn menu_spot(d: &Desk) -> (usize, usize) {
    let c = cell(d, MENU_ICON.load(Ordering::Relaxed) as usize);
    (c.x + c.w, c.y + d.bar / 4)
}

// ---- dragging an icon to a new place ----

/// A finger on icon `k` moved. Past a few millimetres the icon follows it (on the
/// home screen; in front of an app the icons stay put).
pub(super) fn moved(d: &mut Desk, slot: usize, k: u8, x: i32, y: i32) {
    let mut g = DRAG.lock();
    if let Some(dr) = g.as_mut() {
        if dr.slot != slot {
            return;
        }
        let old = dr.at;
        let (w, h) = (old.w as i32, old.h as i32);
        let nx = (x - dr.grab.0).clamp(0, d.w as i32 - w) as usize;
        let ny = (y - dr.grab.1).clamp(d.top as i32, d.h as i32 - h) as usize;
        if (nx, ny) == (old.x, old.y) {
            return;
        }
        let new = Rect { x: nx, y: ny, w: old.w, h: old.h };
        let top = d.top;
        framebuffer::with_console(|c| {
            // Put back what was under the old spot, then the icon at the new one.
            c.put_part(&dr.backdrop, d.w, 0, top, old.x, old.y, old.x + old.w, old.y + old.h);
            let mut pic = dr.pic.clone();
            for (k, p) in pic.iter_mut().enumerate().filter(|(k, _)| !dr.solid[*k]) {
                let at = (new.y - top + k / new.w) * d.w + new.x + k % new.w;
                *p = dr.backdrop.get(at).copied().unwrap_or(*p);
            }
            c.put_part(&pic, new.w, new.x, new.y, new.x, new.y, new.x + new.w, new.y + new.h);
            let (x0, y0) = (old.x.min(new.x), old.y.min(new.y));
            let (x1, y1) = ((old.x + old.w).max(new.x + new.w), (old.y + old.h).max(new.y + new.h));
            c.show_rect(x0, y0, x1 - x0, y1 - y0);
        });
        dr.at = new;
        return;
    }
    if view() != View::Home {
        return;
    }
    let (sx, sy) = DOWN_POS.lock()[slot.min(15)];
    if (x - sx).abs().max((y - sy).abs()) < (d.bar / 3) as i32 {
        return;
    }
    settle_menu_fade();
    let k = k as usize;
    let c = cell(d, k);
    // The icon as it looks now (selected), then the desktop without it.
    let Some(pic) = framebuffer::with_console(|con| con.grab(c.x, c.y, c.w, c.h)) else { return };
    *g = Some(IconDrag { slot, k, pic, at: c, grab: (sx - c.x as i32, sy - c.y as i32), backdrop: Vec::new(), solid: Vec::new() });
    drop(g);
    let was = framebuffer::with_console(|con| con.set_hidden(true)).unwrap_or(false);
    draw_home(d);
    let backdrop = framebuffer::with_console(|con| con.grab(0, d.top, d.w, d.h - d.top)).unwrap_or_default();
    framebuffer::with_console(|con| {
        con.put_part(&pic_of(), c.w, c.x, c.y, c.x, c.y, c.x + c.w, c.y + c.h);
        con.set_hidden(was);
        con.show_rect(0, d.top, d.w, d.h - d.top);
    });
    if let Some(dr) = DRAG.lock().as_mut() {
        // What of the cell is the icon, and what only wallpaper that doesn't move along.
        dr.solid = dr.pic.iter().enumerate().map(|(k, p)| backdrop.get((c.y - d.top + k / c.w) * d.w + c.x + k % c.w) != Some(p)).collect();
        dr.backdrop = backdrop;
    }
    moved(d, slot, k as u8, x, y);
}

fn pic_of() -> Vec<u32> {
    DRAG.lock().as_ref().map(|g| g.pic.clone()).unwrap_or_default()
}

/// The finger lifted: the icon goes to the grid place nearest to where it is. An
/// icon already there trades places with it.
fn drop_icon(d: &mut Desk) {
    let Some(dr) = DRAG.lock().take() else { return };
    let (x0, y0, cw, ch, cols, rows) = grid(d);
    let cx = (dr.at.x + dr.at.w / 2).saturating_sub(x0) / cw;
    let cy = (dr.at.y + dr.at.h / 2).saturating_sub(y0) / ch;
    let to = (cx.min(cols - 1), cy.min(rows - 1));
    let spots = places(d);
    let its = items();
    let from = spots[dr.k];
    let mut saved = PLACES.lock();
    // Every icon keeps the place it has now, so nothing else moves around.
    saved.clear();
    for (k, it) in its.iter().enumerate() {
        let p = if k == dr.k {
            to
        } else if spots[k] == to {
            from
        } else {
            spots[k]
        };
        if p.0 < cols {
            saved.push((key(it), p.0 as u16, p.1 as u16));
        }
    }
    drop(saved);
    save();
    redraw(d);
}

