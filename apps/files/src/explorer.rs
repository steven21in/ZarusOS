//! Files: an Explorer-style window (Windows 11 layout, touch-first look).
//!
//! Toolbar (back, forward, up, path bar, grid/list), a sidebar with the drives, the
//! folder in a scrolling grid or list (an optional preview pane), and a status
//! line. files.rs has what the kernel said about the folder, and asks it to do things
//! (the SSD can only be read; Paste writes to the USB stick).

use super::*;
use alloc::vec;
use core::sync::atomic::Ordering::SeqCst;
use crate::files::{self, Item, Place, Preview};
use crate::host::Op;
use crate::kernel::recycle::BinItem;

// Touch codes inside `Target::Exp`.
const ITEM: u16 = 0; // 0..1000: item k of the folder
const BACK: u16 = 1000;
const FWD: u16 = 1001;
const UP: u16 = 1002;
const VIEW_TOGGLE: u16 = 1003;
const REFRESH: u16 = 1004;
const PANE_CLOSE: u16 = 1005;
const PANE_INSTALL: u16 = 1008;
const CRUMB: u16 = 1100; // + segment (0 = This PC)
const SIDE: u16 = 1200; // + location; SIDE_HOME for This PC
const SIDE_HOME: u16 = 1199;
const CARD: u16 = 1300; // + location, on the This PC page
const MAIN_BG: u16 = 1500;
const SORT_COL: u16 = 1010; // + column (Name, Date, Type, Size) in the list heading
const CHECK: u16 = 2000; // + item: its tick box in the list
const TAB: u16 = 3000; // + tab
const TAB_CLOSE: u16 = 3100; // + tab: its x
const TAB_NEW: u16 = 1011;
const SPLIT_BTN: u16 = 1012;
const OTHER_SIDE: u16 = 1013;

const TOOL_BG: Color = Color(0x1B, 0x1F, 0x29);
const SIDE_BG: Color = Color(0x16, 0x19, 0x22);
const MAIN_BG_C: Color = Color(0x10, 0x13, 0x1A);
const PANE_BG: Color = Color(0x17, 0x1B, 0x24);
const SEL_BG: Color = Color(0x1F, 0x3B, 0x66);
const FOLDER_BACK: Color = Color(0xE0, 0x9A, 0x22);
const FOLDER_FRONT: Color = Color(0xFF, 0xC5, 0x45);
const LINE: Color = Color(0x2A, 0x2F, 0x3B);

struct Drag {
    slot: usize,
    x0: i32,
    y0: i32,
    off0: i32,
    moved: bool,
    /// When the finger went down (a long press on a folder puts it on the desktop).
    t0: u64,
    /// The item it went down on (a file drag starts from it).
    item: Option<usize>,
    /// It landed while the folder was still moving (or just after a scroll): it
    /// only stops the scroll, its lift taps nothing.
    stop: bool,
}

/// When the last finger scroll ended (ms): a touch right after it (the panel
/// briefly losing a slow-scrolling finger) is still the scroll, not a tap.
static SCROLL_END: AtomicU64 = AtomicU64::new(0);

/// Files being dragged (split view: to the other side): which, where the finger is,
/// and the screen under the ghost label (put back as it moves).
struct FileDrag {
    slot: usize,
    ks: Vec<usize>,
    at: (i32, i32),
    under: Option<(usize, usize, usize, usize, Vec<u32>)>,
}
static FDRAG: Mutex<Option<FileDrag>> = Mutex::new(None);

/// Put back the screen under the ghost label.
fn ghost_clear(f: &mut FileDrag) {
    if let Some((x, y, w, h, px)) = f.under.take() {
        framebuffer::with_console(|c| {
            c.put_part(&px, w, x, y, x, y, x + w, y + h);
            c.show_rect(x, y, w, h);
        });
    }
}

/// The ghost label under the finger: "3 items > Move" (blue over the other side).
fn ghost_draw(d: &Desk, f: &mut FileDrag) {
    ghost_clear(f);
    let over = geo(d, false).other.is_some_and(|o| o.contains(f.at.0, f.at.1));
    let n = f.ks.len();
    let what = if !over {
        "drop on the other side"
    } else if copy_on_drop() {
        "Copy"
    } else {
        "Move"
    };
    let label = format!("{n} item{}  >  {what}", if n == 1 { "" } else { "s" });
    let small = d.small;
    let pad = d.bar / 3;
    let w = framebuffer::text_width(&label, small, true) + 2 * pad;
    let h = small.val() + pad * 3 / 2;
    let x = (f.at.0 + d.bar as i32 / 3).clamp(0, (d.sw.saturating_sub(w)) as i32) as usize;
    let y = (f.at.1 - h as i32 - d.bar as i32 / 3).clamp(0, (d.h.saturating_sub(h)) as i32) as usize;
    let bg = if over { tint(Color(0x2D, 0x6C, 0xDF)) } else { Color(0x3A, 0x3D, 0x4A) };
    let under = framebuffer::with_console(|c| c.grab(x, y, w, h)).unwrap_or_default();
    framebuffer::with_console(|c| {
        c.fill_rect(x, y, w, h, bg);
        c.draw_text_sized(x + pad, y + (h - small.val()) / 2, &label, colors::TEXT, bg, small, true);
        c.show_rect(x, y, w, h);
    });
    f.under = Some((x, y, w, h, under));
}

/// A drop copies (Ctrl held, or the sides are on different drives) or moves (Shift
/// held, or the same drive), as in Windows.
fn copy_on_drop() -> bool {
    use crate::xhci::{MOD_CTRL, MOD_SHIFT};
    let mods = crate::xhci::MODS_HELD.load(Relaxed);
    if mods & MOD_CTRL != 0 {
        return true;
    }
    if mods & MOD_SHIFT != 0 {
        return false;
    }
    !files::view().v.other.as_ref().is_some_and(|o| o.same_drive)
}

struct Ui {
    scroll: i32,
    /// Height of everything in the main area (for scrolling).
    content_h: i32,
    /// Height of the main area as last drawn.
    main_h: i32,
    list: bool,
    sel: Option<usize>,
    preview: Option<(usize, Preview)>,
    drag: Option<Drag>,
    /// Where we were last drawn (the folder's number), to reset scrolling on navigation.
    seen: u64,
    /// The whole folder drawn once (key, width, height, pixels): scrolling slides it.
    cache: Option<(String, usize, usize, Vec<u32>)>,
    /// While building the cache: no scroll bar in the pictures.
    caching: bool,
    /// Finger speed (pixels per ms, + = content moves up) for momentum, and the last
    /// movement (y, time).
    vel: f32,
    last: (i32, u64),
    /// A fling under way: the scroll offset it started from, and its curve.
    fling: Option<(i32, crate::gesture::Fling)>,
}

/// Where the finger wants the folder scrolled: frames glide there (half the way per
/// frame) instead of jumping with each touch report.
static WANT: Mutex<Option<i32>> = Mutex::new(None);
/// The scroll follows the finger frame by frame (gesture::Follow).
static FOLLOW: Mutex<crate::gesture::Follow> = Mutex::new(crate::gesture::Follow::new(0.0));

static UI: Mutex<Ui> = Mutex::new(Ui { cache: None, caching: false, vel: 0.0, last: (0, 0), fling: None, scroll: 0, content_h: 0, main_h: 0, list: false, sel: None, preview: None, drag: None, seen: 0 });

/// The preview pane stays hidden while files are being picked with Shift or Ctrl
/// (it would squeeze the grid and move the files under the pointer); a plain click
/// or plain arrow shows it again.
static NO_PANE: AtomicBool = AtomicBool::new(false);

/// The preview pane is off unless asked for (View > Preview Pane): the file's
/// type, size and date sit in the bottom bar instead.
static SHOW_PANE: AtomicBool = AtomicBool::new(false);

/// The preview pane is shown: one file (not a folder) selected, not being picked.
fn pane_for(sel: Option<usize>, items: &[Item]) -> bool {
    let mods = crate::xhci::MODS_HELD.load(Relaxed) & (crate::xhci::MOD_CTRL | crate::xhci::MOD_SHIFT);
    SHOW_PANE.load(Relaxed) && mods == 0 && !NO_PANE.load(Relaxed) && sel.is_some_and(|k| items.get(k).is_some_and(|i| !i.dir))
}

/// Height of a split-view side's title strip.
fn side_title_h(d: &Desk) -> usize {
    d.small.val() + d.bar / 3
}

/// Height of the tab row.
fn tab_row_h(d: &Desk) -> usize {
    // Tall enough for a fingertip (the x on each tab is tapped).
    d.small.val() + d.bar * 3 / 4
}

struct Geo {
    tool: Rect,
    side: Rect,
    main: Rect,
    pane: Option<Rect>,
    status: Rect,
    /// Split view: the side not in front.
    other: Option<Rect>,
}

fn geo(d: &Desk, pane: bool) -> Geo {
    let w = d.win;
    // The tab row on top, then the tool bar.
    let tabs_h = tab_row_h(d);
    let a = Rect { x: w.x, y: w.y + tabs_h, w: w.w, h: w.h.saturating_sub(tabs_h) };
    let th = d.bar * 5 / 4;
    let sh = d.small.val() + d.bar / 3;
    let sw = (a.w / 5).clamp(d.bar * 3, d.bar * 5);
    let body_y = a.y + th;
    let body_h = a.h.saturating_sub(th + sh);
    let mx = a.x + sw;
    let mw = a.w - sw;
    let split = !in_bin() && files::split().is_some();
    let pw = if pane && !split && mw > d.bar * 12 { (mw * 2 / 5).max(d.bar * 6) } else { 0 };
    // Split view: the side in front is the main area, the other half is drawn from
    // its tab's last reading.
    let (main, other) = if split {
        let half = mw / 2;
        let left = Rect { x: mx, y: body_y, w: half, h: body_h };
        let right = Rect { x: mx + half, y: body_y, w: mw - half, h: body_h };
        let (front, other) = if files::view().v.left { (left, right) } else { (right, left) };
        // Each side has a title strip with its path; the main area starts below it.
        let hh = side_title_h(d);
        (Rect { x: front.x, y: front.y + hh, w: front.w, h: front.h.saturating_sub(hh) }, Some(other))
    } else {
        (Rect { x: mx, y: body_y, w: mw - pw, h: body_h }, None)
    };
    Geo {
        tool: Rect { x: a.x, y: a.y, w: a.w, h: th },
        side: Rect { x: a.x, y: body_y, w: sw, h: body_h },
        main,
        pane: (pw > 0).then_some(Rect { x: mx + mw - pw, y: body_y, w: pw, h: body_h }),
        status: Rect { x: a.x, y: body_y + body_h, w: a.w, h: sh },
        other,
    }
}

fn text(x: usize, y: usize, t: &str, fg: Color, size: RasterHeight, bold: bool) {
    framebuffer::with_console(|c| c.draw_text_over(x, y, t, fg, size, bold));
}

/// A thick line (for the toolbar's arrows).
fn line(x0: f32, y0: f32, x1: f32, y1: f32, t: usize, c: Color) {
    let n = ((x1 - x0).abs().max((y1 - y0).abs()) as usize).max(1);
    framebuffer::with_console(|con| {
        for i in 0..=n {
            let f = i as f32 / n as f32;
            let (x, y) = (x0 + (x1 - x0) * f, y0 + (y1 - y0) * f);
            con.fill_rect((x - t as f32 / 2.0) as usize, (y - t as f32 / 2.0) as usize, t, t, c);
        }
    });
}

// ---- icons ----

fn folder_icon(x: usize, y: usize, s: usize, bg: Color) {
    let f = |v: f32| (s as f32 * v) as usize;
    let r = (s / 12).max(2);
    aa_round_own(x + f(0.06), y + f(0.16), f(0.38), f(0.2), r, FOLDER_BACK, bg);
    aa_round_own(x + f(0.06), y + f(0.24), f(0.88), f(0.62), r, FOLDER_BACK, bg);
    aa_round_own(x + f(0.06), y + f(0.34), f(0.88), f(0.52), r, FOLDER_FRONT, FOLDER_BACK);
    // A light edge along the front flap's top.
    framebuffer::with_console(|c| c.fill_as_is(x + f(0.06) + r, y + f(0.34), f(0.88).saturating_sub(2 * r), (s / 40).max(1), Color(0xFF, 0xDC, 0x8A)));
}

fn badge_color(ext: &str) -> Color {
    match ext {
        "efi" | "exe" | "dll" | "sys" => Color(0x7B, 0x5C, 0xE6),
        "txt" | "log" | "md" | "ini" | "cfg" | "conf" | "inf" | "json" | "xml" | "nsh" | "csv" => Color(0x5A, 0x6A, 0x82),
        "bmp" | "png" | "jpg" | "jpeg" | "gif" | "ora" => Color(0x2F, 0xA8, 0x5C),
        "zip" | "cab" | "gz" | "7z" => Color(0xE0, 0x7A, 0x2A),
        "bin" | "dat" => Color(0x3A, 0x6E, 0xC8),
        _ => Color(0x4A, 0x7F, 0xD8),
    }
}

fn file_icon(d: &Desk, x: usize, y: usize, s: usize, item: &Item, bg: Color) {
    if item.dir {
        return folder_icon(x, y, s, bg);
    }
    let f = |v: f32| (s as f32 * v) as usize;
    let page = Color(0xEE, 0xF1, 0xF6);
    let (px, py, pw, ph) = (x + f(0.2), y + f(0.08), f(0.6), f(0.84));
    // White paper on a light window: a thin grey edge around it.
    let light = crate::lightlook::ON.load(Relaxed);
    let bg = if light { framebuffer::with_console(|c| c.read_rect(px, py, 1, 1)[0]).unwrap_or(bg) } else { bg };
    let e = if light { (s / 50).max(1) } else { 0 };
    if light {
        aa_round_own(px - e, py - e, pw + 2 * e, ph + 2 * e, (s / 14).max(2) + e, Color(0xB4, 0xBA, 0xC8), bg);
    }
    aa_round_own(px, py, pw, ph, (s / 14).max(2), page, bg);
    // Folded corner.
    let k = f(0.16);
    framebuffer::with_console(|c| {
        for i in 0..k {
            c.fill_as_is(px + pw - k + i, (py + i).saturating_sub(e), k - i + e, 1 + e, bg);
            c.fill_as_is(px + pw - k, py + i, i + 1, 1, Color(0xC9, 0xCF, 0xDA));
        }
    });
    let ext = item.ext();
    let bc = badge_color(&ext);
    if s >= d.bar {
        let label: String = ext.to_uppercase().chars().take(4).collect();
        let (bx, by, bw, bh) = (x + f(0.1), y + f(0.52), f(0.6), f(0.22));
        aa_round_own(bx, by, bw, bh, (bh / 4).max(2), bc, page);
        if !label.is_empty() {
            let tw = framebuffer::text_width(&label, d.small, true);
            text(bx + bw.saturating_sub(tw) / 2, by + bh.saturating_sub(d.small.val()) / 2, &label, Color(0xFF, 0xFF, 0xFF), d.small, true);
        }
        // Text lines on the page.
        framebuffer::with_console(|c| {
            for i in 0..3 {
                c.fill_as_is(px + f(0.1), py + f(0.12) + i * f(0.09), pw.saturating_sub(f(0.3)), (s / 40).max(1), Color(0xC9, 0xCF, 0xDA));
            }
        });
    } else {
        aa_round_own(x + f(0.28), y + f(0.56), f(0.44), f(0.14), 2, bc, page);
    }
}

fn padlock(x: usize, y: usize, s: usize, fg: Color, bg: Color) {
    let f = |v: f32| (s as f32 * v) as usize;
    aa_round_own(x + f(0.25), y + f(0.05), f(0.5), f(0.6), f(0.25), fg, bg);
    aa_round_own(x + f(0.35), y + f(0.15), f(0.3), f(0.5), f(0.15), bg, fg);
    aa_round_own(x + f(0.15), y + f(0.42), f(0.7), f(0.52), f(0.1), fg, bg);
}

fn drive_icon(x: usize, y: usize, s: usize, usb: bool, locked: bool, bg: Color) {
    let f = |v: f32| (s as f32 * v) as usize;
    let body = if locked { Color(0x4A, 0x50, 0x5E) } else { Color(0x8C, 0x96, 0xA8) };
    if usb {
        aa_round_own(x + f(0.05), y + f(0.36), f(0.2), f(0.28), 2, Color(0xB8, 0xBE, 0xCA), bg);
        aa_round_own(x + f(0.22), y + f(0.26), f(0.72), f(0.48), f(0.1), body, bg);
        aa_round_own(x + f(0.72), y + f(0.44), f(0.1), f(0.12), f(0.05), Color(0x34, 0xC7, 0x59), body);
    } else {
        aa_round_own(x + f(0.06), y + f(0.28), f(0.88), f(0.44), f(0.1), body, bg);
        framebuffer::with_console(|c| c.fill_as_is(x + f(0.12), y + f(0.5), f(0.76), (s / 30).max(1), Color(0x5E, 0x66, 0x76)));
        aa_round_own(x + f(0.74), y + f(0.56), f(0.09), f(0.09), f(0.045), if locked { Color(0x7A, 0x80, 0x8E) } else { IOS_GREEN }, body);
    }
    if locked {
        padlock(x + f(0.5), y + f(0.5), f(0.5), Color(0xF2, 0xC1, 0x4E), bg);
    }
}

// ---- drawing ----

// ---- copy, cut, paste ----

/// Ctrl+C / Ctrl+X (or the long-press menu): the selected file or folder goes on
/// the clipboard.
pub(super) fn copy_selected(cut: bool) {
    if in_bin() {
        return;
    }
    let v = files::view();
    let ks = chosen(v.items.len());
    if ks.is_empty() {
        notify("Files", "Select a file or folder first (long press a folder).");
        return;
    }
    done(v.with(Op::Copy, cut, &ks));
}

/// Say why something couldn't be done.
fn done(r: Result<u64, String>) {
    if let Err(e) = r {
        notify("Files", &e);
    }
}

/// `sel` when Ctrl+A selected everything in the folder.
const ALL: usize = usize::MAX;
/// `sel` when Ctrl+click or Shift+click picked several: they are in SET.
const MULTI: usize = usize::MAX - 1;
static SET: Mutex<Vec<usize>> = Mutex::new(Vec::new());
/// Where a Shift+click or Shift+arrow range starts (the last plain pick).
static ANCHOR: Mutex<usize> = Mutex::new(0);
/// How the items were last laid out: columns, row height, space above the first row.
static LAYOUT: Mutex<(usize, usize, usize)> = Mutex::new((1, 1, 0));

fn is_sel(sel: Option<usize>, k: usize) -> bool {
    sel == Some(k) || sel == Some(ALL) || (sel == Some(MULTI) && SET.lock().contains(&k))
}

/// The selected items (of `n`): one, several (Ctrl/Shift), all of them (Ctrl+A), or none.
fn chosen(n: usize) -> Vec<usize> {
    let sel = UI.lock().sel;
    match sel {
        Some(ALL) => (0..n).collect(),
        Some(MULTI) => SET.lock().iter().copied().filter(|&k| k < n).collect(),
        Some(k) if k < n => alloc::vec![k],
        _ => Vec::new(),
    }
}

/// The chosen items of `n`, from a held UI lock.
fn chosen_in(ui: &Ui, n: usize) -> Vec<usize> {
    match ui.sel {
        Some(ALL) => (0..n).collect(),
        Some(MULTI) => SET.lock().iter().copied().filter(|&k| k < n).collect(),
        Some(k) if k < n => alloc::vec![k],
        _ => Vec::new(),
    }
}

/// Put `ks` as the selection (one item: a plain one).
fn select_set(ui: &mut Ui, mut ks: Vec<usize>) {
    ks.sort_unstable();
    ks.dedup();
    ui.sel = match ks.len() {
        0 => None,
        1 => Some(ks[0]),
        _ => {
            *SET.lock() = ks;
            Some(MULTI)
        }
    };
    ui.preview = None;
}

/// A click on item `k` of `n` with Ctrl or Shift held (Windows Explorer's way): Ctrl
/// adds or takes away one item, Shift selects from the anchor to it. False: no
/// modifier, an ordinary click.
fn modified_click(ui: &mut Ui, k: usize, n: usize) -> bool {
    use crate::xhci::{MOD_CTRL, MOD_SHIFT};
    let mods = crate::xhci::MODS_HELD.load(Relaxed);
    let current = |ui: &Ui| -> Vec<usize> {
        match ui.sel {
            Some(ALL) => (0..n).collect(),
            Some(MULTI) => SET.lock().clone(),
            Some(j) if j < n => alloc::vec![j],
            _ => Vec::new(),
        }
    };
    NO_PANE.store(mods & (MOD_SHIFT | MOD_CTRL) != 0, Relaxed);
    if mods & MOD_SHIFT != 0 {
        let a = (*ANCHOR.lock()).min(n.saturating_sub(1));
        let range: Vec<usize> = (a.min(k)..=a.max(k)).collect();
        let ks = if mods & MOD_CTRL != 0 { current(ui).into_iter().chain(range).collect() } else { range };
        select_set(ui, ks);
        return true;
    }
    if mods & MOD_CTRL != 0 {
        toggle_pick(ui, k, n);
        return true;
    }
    *ANCHOR.lock() = k;
    false
}

/// Add item `k` to the selection or take it away (Ctrl+click, or its tick box).
fn toggle_pick(ui: &mut Ui, k: usize, n: usize) {
    let mut ks: Vec<usize> = match ui.sel {
        Some(ALL) => (0..n).collect(),
        Some(MULTI) => SET.lock().clone(),
        Some(j) if j < n => alloc::vec![j],
        _ => Vec::new(),
    };
    match ks.iter().position(|&j| j == k) {
        Some(i) => {
            ks.remove(i);
        }
        None => ks.push(k),
    }
    *ANCHOR.lock() = k;
    select_set(ui, ks);
}

/// Arrow keys in Files: move the selection (Shift: extend it from the anchor), keep
/// it in view. Enter opens it.
pub(super) fn arrow(key: crate::xhci::Key) {
    use crate::xhci::Key;
    let n = if in_bin() { BIN.lock().0.len() } else { files::view().items.len() };
    if n == 0 {
        return;
    }
    if key == Key::Enter {
        if !in_bin() && UI.lock().sel.is_some_and(|k| k < n) {
            menu_command("Open");
        }
        return;
    }
    let (cols, row_h, pad) = *LAYOUT.lock();
    let shift = crate::xhci::MODS_HELD.load(Relaxed) & crate::xhci::MOD_SHIFT != 0;
    NO_PANE.store(shift, Relaxed);
    {
        let mut ui = UI.lock();
        // Where the cursor is: the single pick, or the end of a range.
        let at = match ui.sel {
            Some(k) if k < n => Some(k),
            Some(MULTI) => SET.lock().last().copied(),
            Some(ALL) => Some(n - 1),
            _ => None,
        };
        let next = match (at, key) {
            (None, _) => 0,
            (Some(k), Key::Down) => (k + cols).min(n - 1),
            (Some(k), Key::Up) => k.saturating_sub(cols),
            (Some(k), Key::Right) => (k + 1).min(n - 1),
            (Some(k), Key::Left) => k.saturating_sub(1),
            (Some(k), _) => k,
        };
        if shift && at.is_some() {
            let a = (*ANCHOR.lock()).min(n - 1);
            let mut ks: Vec<usize> = (a.min(next)..=a.max(next)).collect();
            // Keep the moving end last, so the next arrow continues from it.
            if next < a {
                ks.reverse();
            }
            ui.sel = if ks.len() == 1 { Some(next) } else { Some(MULTI) };
            *SET.lock() = ks;
            ui.preview = None;
        } else {
            ui.sel = Some(next);
            ui.preview = None;
            *ANCHOR.lock() = next;
        }
        // Scroll so the row is on screen (list rows sit below date headings).
        let y = match LIST_Y.lock().get(next) {
            Some(&ly) if cols == 1 => (pad + ly) as i32,
            _ => (pad + next / cols.max(1) * row_h) as i32,
        };
        let h = ui.main_h;
        if y < ui.scroll {
            ui.scroll = y.saturating_sub(pad as i32);
        } else if y + row_h as i32 > ui.scroll + h {
            ui.scroll = (y + row_h as i32 - h + pad as i32).min((ui.content_h - h).max(0));
        }
    }
    redraw();
}

/// Ctrl+A: select everything in the folder (or the bin).
pub(super) fn select_all() {
    let n = if in_bin() { BIN.lock().0.len() } else { files::view().items.len() };
    if n == 0 {
        return;
    }
    {
        let mut ui = UI.lock();
        ui.sel = Some(ALL);
        ui.preview = None;
    }
    redraw();
}

/// The long-press menu: which item (None = empty space) it is about, and its rows.
static MENU: Mutex<(Option<usize>, Vec<String>)> = Mutex::new((None, Vec::new()));

/// The rows of a menu (name, key, can it be used), and after which there is a line.
type Rows = (Vec<(String, &'static str, bool)>, &'static [usize]);

/// The right-click (long press) menu, like Windows Explorer's: rows and the rows a
/// separator follows. Rows that can't be used now are greyed.
fn menu_rows(k: Option<usize>) -> Rows {
    if let Some((_, kids)) = CRUMB_MENU.lock().as_ref() {
        return (kids.iter().map(|n| (n.clone(), "", true)).collect(), &[]);
    }
    let rows = |r: &[(&str, &'static str, bool)]| r.iter().map(|r| (String::from(r.0), r.1, r.2)).collect::<Vec<_>>();
    let v = files::view();
    let paste = v.v.paste;
    let rw = v.v.fixed.is_empty();
    let it = k.and_then(|k| v.items.get(k));
    if in_bin() {
        return match k {
            Some(_) => (rows(&[("Restore", "", true), ("Delete Permanently", "Del", true), ("Properties", "", true)]), &[0, 1]),
            None => {
                let any = !BIN.lock().0.is_empty();
                (rows(&[("Restore All", "", any), ("Empty Bin", "", any), ("Refresh", "F5", true)]), &[1])
            }
        };
    }
    match it.map(|it| it.dir) {
        Some(true) => (
            rows(&[
                ("Open", "", true),
                ("Cut", "Ctrl+X", rw),
                ("Copy", "Ctrl+C", true),
                ("Paste into Folder", "", paste && rw),
                ("Add to Desktop", "", true),
                ("Delete", "Del", rw),
                ("Delete Permanently", "Shift+Del", rw),
                ("Rename", "F2", rw),
                ("Properties", "", true),
            ]),
            &[0, 3, 4, 7],
        ),
        Some(false) if it.is_some_and(|it| files::installable(&it.name)) => (
            rows(&[
                ("Open", "", true),
                ("Install...", "", rw),
                ("Cut", "Ctrl+X", rw),
                ("Copy", "Ctrl+C", true),
                ("Paste", "Ctrl+V", paste && rw),
                ("Delete", "Del", rw),
                ("Delete Permanently", "Shift+Del", rw),
                ("Rename", "F2", rw),
                ("Properties", "", true),
            ]),
            &[1, 4, 7],
        ),
        Some(false) if it.is_some_and(|it| is_picture(&it.name)) => (
            rows(&[
                ("Open", "", true),
                ("Edit in Draw", "", true),
                ("Use as Profile Photo", "", true),
                ("Use as Wallpaper", "", true),
                ("Cut", "Ctrl+X", rw),
                ("Copy", "Ctrl+C", true),
                ("Paste", "Ctrl+V", paste && rw),
                ("Delete", "Del", rw),
                ("Delete Permanently", "Shift+Del", rw),
                ("Rename", "F2", rw),
                ("Properties", "", true),
            ]),
            &[3, 6, 9],
        ),
        Some(false) => (
            rows(&[
                ("Open", "", true),
                ("Edit in Text Editor", "", k.is_some_and(|k| v.is_text(k))),
                ("Cut", "Ctrl+X", rw),
                ("Copy", "Ctrl+C", true),
                ("Paste", "Ctrl+V", paste && rw),
                ("Delete", "Del", rw),
                ("Delete Permanently", "Shift+Del", rw),
                ("Rename", "F2", rw),
                ("Properties", "", true),
            ]),
            &[1, 4, 7],
        ),
        None => {
            let list = UI.lock().list;
            (
                rows(&[
                    ("Icons", "", list),
                    ("Details", "", !list),
                    ("Refresh", "F5", true),
                    ("Paste", "Ctrl+V", paste && rw),
                    ("Undo Delete", "Ctrl+Z", v.v.undo),
                    ("New Folder", "Ctrl+Shift+N", rw),
                    ("Select All", "Ctrl+A", true),
                ]),
                &[1, 2, 4, 5],
            )
        }
    }
}

/// Long press at (x, y) on item `k` (None: empty space): its menu.
fn open_menu(d: &mut Desk, k: Option<usize>, x: i32, y: i32) {
    *CRUMB_MENU.lock() = None;
    // Everything selected (Ctrl+A) stays selected, as in Windows.
    // A long press on one of several selected keeps them all (as in Windows).
    if let Some(j) = k {
        let sel = UI.lock().sel;
        if !(matches!(sel, Some(ALL | MULTI)) && is_sel(sel, j)) {
            UI.lock().sel = k;
            draw(d);
        }
    }
    show_menu(k, x, y);
}

/// The desktop draws it, and says which row was picked (`picked`).
fn show_menu(k: Option<usize>, x: i32, y: i32) {
    let (rows, lines) = menu_rows(k);
    *MENU.lock() = (k, rows.iter().map(|r| r.0.clone()).collect());
    let mut parts = vec![format!("{x}"), format!("{y}")];
    for (n, (label, key, on)) in rows.into_iter().enumerate() {
        parts.extend([label, String::from(key), format!("{}", on as u8 | (lines.contains(&n) as u8) << 1)]);
    }
    // (It waits for the desktop, which may be waiting for us.)
    crate::sched::spawn(move || crate::host::tell(Op::Menu, &parts.iter().map(String::as_str).collect::<Vec<_>>()));
}

/// Row `n` of the menu was picked.
pub(super) fn picked(n: usize) {
    let label = MENU.lock().1.get(n).cloned();
    if let Some(l) = label {
        menu_pick(&l);
    }
}

fn is_picture(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    n.ends_with(".png") || n.ends_with(".jpg") || n.ends_with(".jpeg") || n.ends_with(".bmp")
}

fn menu_pick(label: &str) {
    if let Some((j, kids)) = CRUMB_MENU.lock().take() {
        if kids.iter().any(|n| n == label) {
            to_top();
            let name = String::from(label);
            background(move || files::go_child(j, &name));
        }
        return;
    }
    let k = MENU.lock().0;
    let v = files::view();
    // Done with one item, whatever else is selected.
    let one = |op: Op| {
        if let Some(k) = k {
            done(v.one(op, k));
        }
    };
    match label {
        "Properties" => properties(k),
        "Edit in Text Editor" => one(Op::Edit),
        "Edit in Draw" => one(Op::Draw),
        "Use as Wallpaper" => one(Op::Wallpaper),
        "Use as Profile Photo" => one(Op::ProfilePhoto),
        "Paste into Folder" => one(Op::PasteInto),
        "Add to Desktop" => one(Op::ToDesktop),
        "Install..." => {
            if let Some(k) = k {
                UI.lock().sel = Some(k);
                start_install(k);
            }
        }
        "Rename" => {
            if let Some(k) = k {
                let mut ui = UI.lock();
                if !chosen_in(&ui, v.items.len()).contains(&k) {
                    ui.sel = Some(k);
                }
            }
            start_rename();
        }
        "Restore All" => {
            UI.lock().sel = None;
            bin_restore();
        }
        "Restore" => bin_restore(),
        "Empty Bin" => empty_bin(),
        // (Copy and Delete are for all that is selected.)
        _ => {
            if label == "Open" && k.is_some() {
                UI.lock().sel = k;
            }
            return menu_command(label);
        }
    }
    redraw();
}

/// The folder is shown from its start again.
fn to_top() {
    let mut ui = UI.lock();
    ui.scroll = 0;
    ui.fling = None;
}

/// Properties of item `k` (or of the folder shown): a notification with its kind,
/// size, date and where it is.
fn properties(k: Option<usize>) {
    let place = if in_bin() { String::from("Recycle Bin") } else { files::crumbs().join(" > ") };
    let place = if place.is_empty() { String::from("This PC") } else { place };
    let text = if in_bin() {
        let items = BIN.lock().0.clone();
        match k.and_then(|k| items.get(k).cloned()) {
            Some(it) => format!("{}: {}, deleted from {}", it.name, files::size_text(it.size), if it.folder.is_empty() { String::from("USB Stick") } else { it.folder.join(" > ") }),
            None => return,
        }
    } else {
        match k.and_then(|k| files::view().items.get(k).cloned()) {
            Some(it) if it.dir => format!("{}: folder in {place}, modified {}", it.name, it.when()),
            Some(it) => format!("{}: {}, {}, modified {}, in {place}", it.name, it.kind(), files::size_text(it.size), it.when()),
            None => return,
        }
    };
    notify("Properties", &text);
}

/// The drives were looked for (once, if there are none).
static LOOKED: AtomicBool = AtomicBool::new(false);

pub(super) fn draw(d: &mut Desk) {
    let v = files::view();
    // Disk reads never happen here: touch waits for this.
    if v.v.places.is_empty() && !LOOKED.swap(true, Relaxed) {
        background(files::ensure_locations);
    }
    crate::kernel::wordbar::nowhere();
    let was = framebuffer::with_console(|c| c.set_hidden(true)).unwrap_or(false);
    let a = d.win;
    framebuffer::with_console(|c| c.fill_rect(a.x, a.y, a.w, a.h, colors::BACKGROUND));
    d.app_hits.clear();
    let (locs, at, items, err) = v.parts();
    let mut ui = UI.lock();
    if ui.seen != v.v.folder && !in_bin() {
        ui.seen = v.v.folder;
        ui.scroll = 0;
        ui.fling = None;
        ui.sel = None;
        ui.preview = None;
    }
    let count = if in_bin() { BIN.lock().0.len() } else { items.len() };
    if ui.sel.is_some_and(|k| k >= count && ((k != ALL && k != MULTI) || count == 0)) {
        ui.sel = None;
    }
    let pane = !in_bin() && pane_for(ui.sel, items);
    drop(ui);
    let g = geo(d, pane);
    draw_side(d, &g, locs, at);
    if let Some(o) = g.other {
        draw_other(d, o, g.main);
    }
    draw_main(d, &g, locs, at, items, err);
    if g.other.is_some() {
        // The side in front: its path on a blue-edged title strip.
        let hh = side_title_h(d);
        let (x, y, w) = (g.main.x, g.main.y - hh, g.main.w);
        framebuffer::with_console(|c| {
            c.fill_rect(x, y, w, hh, Color(0x1C, 0x2A, 0x44));
            c.fill_rect(x, y, w, 3, tint(Color(0x3C, 0x8C, 0xFF)));
        });
        let mut title = files::crumbs().join(" > ");
        if title.is_empty() {
            title = String::from("This PC");
        }
        let small = d.small;
        let t = fit(&title, small, w.saturating_sub(d.bar));
        text(x + d.bar / 3, y + (hh - small.val()) / 2, &t, colors::TEXT, small, true);
    }
    if let Some(p) = g.pane {
        draw_pane(d, p, items);
    }
    draw_tool(d, &g, at);
    draw_tabs(d);
    draw_status(d, &g, locs, at, items);
    start_build();
    if super::renameui::open() {
        super::renameui::draw(d);
    }
    framebuffer::with_console(|c| {
        c.set_hidden(was);
        c.show_rect(d.win.x, d.win.y, d.win.w, d.win.h);
    });
}

/// Split view: the side not in front, from its tab's last reading, under a title
/// bar with its path. A tap anywhere on it brings it to the front. The side in front
/// gets a blue line on top.
fn draw_other(d: &mut Desk, o: Rect, main: Rect) {
    let v = files::view();
    let Some((title, items)) = v.other() else { return };
    let small = d.small;
    let hh = side_title_h(d);
    framebuffer::with_console(|c| {
        c.fill_rect(o.x, o.y, o.w, o.h, Color(0x0D, 0x10, 0x16));
        c.fill_rect(o.x, o.y, o.w, hh, Color(0x18, 0x1C, 0x25));
        let line_x = if o.x < main.x { main.x } else { o.x };
        c.fill_rect(line_x, o.y, 2, o.h, LINE);
    });
    let t = fit(title, small, o.w.saturating_sub(d.bar));
    text(o.x + d.bar / 3, o.y + (hh - small.val()) / 2, &t, colors::DIM, small, false);
    // Its rows with the list or grid look, but none of their taps or layout: the
    // whole side is one tap target.
    let saved = d.app_hits.clone();
    let layout = *LAYOUT.lock();
    let list_y = LIST_Y.lock().clone();
    let body = Rect { x: o.x, y: o.y + hh, w: o.w, h: o.h.saturating_sub(hh) };
    if UI.lock().list {
        draw_list(d, body, items, 0, None);
    } else {
        draw_grid(d, body, items, 0, None);
    }
    d.app_hits = saved;
    *LAYOUT.lock() = layout;
    *LIST_Y.lock() = list_y;
    // Rows drawn past the bottom are covered again.
    d.app_hits.push((o, Target::Exp(OTHER_SIDE)));
}

/// The tab row: one tab per open folder, the front one joined to the tool bar, an x
/// on each (when there are several) and + for a new tab.
fn draw_tabs(d: &mut Desk) {
    let w = d.win;
    let h = tab_row_h(d);
    let row_bg = Color(0x12, 0x15, 0x1C);
    framebuffer::with_console(|c| c.fill_rect(w.x, w.y, w.w, h, row_bg));
    let (names, cur) = if in_bin() { (alloc::vec![String::from("Recycle Bin")], 0) } else { files::tabs() };
    let small = d.small;
    let pad = d.bar / 3;
    let n = names.len();
    let plus = h;
    let avail = w.w.saturating_sub(pad * 2 + plus + pad);
    let tw = (avail / n.max(1)).min(d.bar * 6);
    let mut x = w.x + pad;
    let ty = w.y + h / 6;
    let th = h - h / 6;
    for (k, name) in names.iter().enumerate() {
        let front = k == cur;
        // The front tab joins the tool bar below; the others are plain text with a
        // thin line between them.
        let bg = if front { TOOL_BG } else { row_bg };
        if front {
            aa_round(x, ty, tw - pad / 3, th, th / 3, bg, row_bg);
            framebuffer::with_console(|c| c.fill_rect(x, ty + th / 2, tw - pad / 3, th - th / 2, bg));
        } else if k + 1 != cur && k + 1 < n {
            framebuffer::with_console(|c| c.fill_rect(x + tw - pad / 6 - 1, ty + th / 4, 1, th / 2, LINE));
        }
        // Folder mark, name, x.
        let fs = small.val() * 3 / 4;
        let fy = ty + (th - fs) / 2;
        aa_round(x + pad / 2, fy, fs, fs * 3 / 4, fs / 6, FOLDER_FRONT, bg);
        // The x: drawn in a round button, tapped anywhere in a finger-sized box
        // (the right part of the tab, the full row height).
        let xw = if n > 1 { th * 3 / 4 + pad / 3 } else { 0 };
        let label = fit(name, small, (tw - pad / 3).saturating_sub(fs + pad * 2 + xw));
        text(x + pad / 2 + fs + pad / 2, ty + (th - small.val()) / 2, &label, if front { colors::TEXT } else { colors::DIM }, small, front);
        if n > 1 {
            let bs = th * 3 / 4;
            let bx = x + tw - pad / 3 - pad / 3 - bs;
            let by = ty + (th - bs) / 2;
            aa_round(bx, by, bs, bs, bs / 2, if front { Color(0x2C, 0x31, 0x3E) } else { Color(0x22, 0x26, 0x30) }, bg);
            let xt = framebuffer::text_width("x", small, true);
            text(bx + (bs - xt) / 2, by + (bs - small.val()) / 2, "x", colors::TEXT, small, true);
            let hit_w = (d.bar).min(tw / 2);
            d.app_hits.push((Rect { x: (bx + bs).saturating_sub(hit_w).max(x), y: w.y, w: hit_w.max(bs) + pad / 3, h }, Target::Exp(TAB_CLOSE + k as u16)));
        }
        d.app_hits.push((Rect { x, y: w.y, w: tw - pad / 3, h }, Target::Exp(TAB + k as u16)));
        x += tw;
    }
    if n < files::MAX_TABS && !in_bin() {
        let px = x + pad / 2;
        let t = "+";
        let pw = framebuffer::text_width(t, small, true);
        text(px + (plus - pw) / 2, ty + (th - small.val()) / 2, t, colors::DIM, small, true);
        d.app_hits.push((Rect { x: px, y: w.y, w: plus, h }, Target::Exp(TAB_NEW)));
    }
}

/// Open the Rename sheet for the selection (several: Rename many).
fn start_rename() {
    if in_bin() {
        return;
    }
    let v = files::view();
    let ks = chosen(v.items.len());
    if ks.is_empty() {
        return notify("Files", "Select the items to rename first");
    }
    if !v.v.fixed.is_empty() {
        return notify("Files", &v.v.fixed);
    }
    super::renameui::start(v.v.folder, ks.iter().map(|&k| v.items[k].name.clone()).collect());
}

/// Install item `k` (a program package): the Install sheet.
fn start_install(k: usize) {
    done(files::view().one(Op::Install, k));
}

/// Split view: copy (or move) the selection into the folder on the other side.
fn send_to_other(cut: bool) {
    send_items_to_other(&chosen(files::view().items.len()), cut);
}

/// Copy (or move) items `ks` of the folder in front to the other side's folder.
fn send_items_to_other(ks: &[usize], cut: bool) {
    if ks.is_empty() || files::split().is_none() {
        return;
    }
    let r = files::view().with(Op::ToOther, cut, ks);
    if r.is_ok() {
        UI.lock().sel = None;
    }
    done(r);
}

/// New tab, switch, close (Ctrl+T, Ctrl+Tab, Ctrl+W and the tab row): on their own
/// thread (they read the disk).
pub(super) fn tab_command(what: &'static str, k: usize) {
    leave_bin();
    {
        let mut ui = UI.lock();
        ui.sel = None;
        ui.scroll = 0;
        ui.fling = None;
        ui.preview = None;
    }
    background(move || match what {
        "new" => {
            if !files::new_tab() {
                notify("Files", &format!("At most {} tabs", files::MAX_TABS));
            }
        }
        "next" => files::step_tab(false),
        "split" => files::toggle_split(),
        "prev" => files::step_tab(true),
        "close" => {
            files::close_tab((k != usize::MAX).then_some(k));
        }
        _ => files::switch_tab(k),
    });
}

fn draw_tool(d: &mut Desk, g: &Geo, at: Option<usize>) {
    let t = g.tool;
    framebuffer::with_console(|c| {
        c.fill_rect(t.x, t.y, t.w, t.h, TOOL_BG);
        c.fill_rect(t.x, t.y + t.h - 1, t.w, 1, LINE);
    });
    let [can_back, can_fwd, can_up] = files::view().v.can;
    let (can_back, can_fwd, can_up) = if in_bin() { (true, false, false) } else { (can_back, can_fwd, can_up) };
    let b = t.h * 7 / 10;
    let by = t.y + (t.h - b) / 2;
    let gap = d.bar / 6;
    let mut x = t.x + d.bar / 3;
    let th = (d.bar / 18).max(2);
    for (code, on) in [(BACK, can_back), (FWD, can_fwd), (UP, can_up)] {
        let fg = if on { colors::TEXT } else { Color(0x50, 0x56, 0x64) };
        aa_round(x, by, b, b, b / 2, Color(0x24, 0x29, 0x35), TOOL_BG);
        let (cx, cy, r) = (x as f32 + b as f32 / 2.0, by as f32 + b as f32 / 2.0, b as f32 / 6.0);
        match code {
            BACK => {
                line(cx + r * 0.5, cy - r, cx - r * 0.5, cy, th, fg);
                line(cx - r * 0.5, cy, cx + r * 0.5, cy + r, th, fg);
            }
            FWD => {
                line(cx - r * 0.5, cy - r, cx + r * 0.5, cy, th, fg);
                line(cx + r * 0.5, cy, cx - r * 0.5, cy + r, th, fg);
            }
            _ => {
                line(cx - r, cy + r * 0.5, cx, cy - r * 0.5, th, fg);
                line(cx, cy - r * 0.5, cx + r, cy + r * 0.5, th, fg);
            }
        }
        d.app_hits.push((Rect { x, y: t.y, w: b + gap, h: t.h }, Target::Exp(code)));
        x += b + gap;
    }
    // Right: refresh, then grid / list.
    let list = UI.lock().list;
    let vx = t.x + t.w - d.bar / 3 - b;
    aa_round(vx, by, b, b, b / 4, Color(0x24, 0x29, 0x35), TOOL_BG);
    framebuffer::with_console(|c| {
        let u = b / 6;
        if list {
            // Showing a list: the button offers the grid.
            for (i, j) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                c.fill_rect(vx + u + i * (u * 2 + u / 2), by + u + j * (u * 2 + u / 2), u * 2, u * 2, colors::TEXT);
            }
        } else {
            for i in 0..3 {
                c.fill_rect(vx + u, by + u + i * (u * 3 / 2) + u / 2, b - 2 * u, (u / 2).max(2), colors::TEXT);
            }
        }
    });
    d.app_hits.push((Rect { x: vx - gap / 2, y: t.y, w: b + gap, h: t.h }, Target::Exp(VIEW_TOGGLE)));
    let rx = vx - gap - b;
    aa_round(rx, by, b, b, b / 2, Color(0x24, 0x29, 0x35), TOOL_BG);
    {
        // Refresh: a ring with a gap and an arrow tip.
        let (cx, cy, r) = (rx as f32 + b as f32 / 2.0, by as f32 + b as f32 / 2.0, b as f32 / 4.5);
        let steps = 28;
        for i in 0..steps {
            let a0 = 0.5 + i as f32 * 5.3 / steps as f32;
            let a1 = 0.5 + (i + 1) as f32 * 5.3 / steps as f32;
            line(cx + r * cos(a0), cy + r * sin(a0), cx + r * cos(a1), cy + r * sin(a1), th, colors::TEXT);
        }
        let (ex, ey) = (cx + r * cos(0.5), cy + r * sin(0.5));
        line(ex, ey, ex + r * 0.5, ey - r * 0.1, th, colors::TEXT);
        line(ex, ey, ex - r * 0.05, ey - r * 0.55, th, colors::TEXT);
    }
    d.app_hits.push((Rect { x: rx - gap / 2, y: t.y, w: b + gap, h: t.h }, Target::Exp(REFRESH)));
    // Split view: two panes side by side (lit while on).
    let sx = rx - gap - b;
    let on = files::split().is_some();
    aa_round(sx, by, b, b, b / 4, if on { tint(Color(0x2A, 0x5C, 0xB8)) } else { Color(0x24, 0x29, 0x35) }, TOOL_BG);
    framebuffer::with_console(|c| {
        let u = b / 5;
        let (w2, h2) = ((b - 3 * u) / 2, b - 2 * u);
        c.fill_rect(sx + u, by + u, w2, h2, colors::TEXT);
        c.fill_rect(sx + 2 * u + w2, by + u, w2, h2, colors::TEXT);
    });
    d.app_hits.push((Rect { x: sx - gap / 2, y: t.y, w: b + gap, h: t.h }, Target::Exp(SPLIT_BTN)));
    let rx = sx;

    // The path bar between them.
    let px = x + gap;
    let pw = rx.saturating_sub(px + gap * 2);
    aa_round(px, by, pw, b, b / 4, Color(0x22, 0x26, 0x31), TOOL_BG);
    if in_bin() {
        return draw_bin_tool(d, px, by, pw, b);
    }
    let small = d.small;
    let ty = by + (b - small.val()) / 2;
    // Typing a path: the bar is a text field.
    if let Some(e) = PATH_EDIT.lock().as_ref() {
        aa_round(px, by, pw, b, b / 4, tint(Color(0x3C, 0x7D, 0xE8)), TOOL_BG);
        let l = (d.bar / 20).max(2);
        aa_round(px + l, by + l, pw - 2 * l, b - 2 * l, b / 4, Color(0x12, 0x15, 0x1C), tint(Color(0x3C, 0x7D, 0xE8)));
        let room = pw.saturating_sub(d.bar);
        let look = fieldui::Look { size: small, fg: colors::TEXT, bg: None, caret: Some((by + b / 5, b - 2 * (b / 5), (d.bar / 24).max(2), tint(Color(0x3C, 0x7D, 0xE8)))) };
        framebuffer::with_console(|c| fieldui::draw(c, (px + d.bar / 3, ty), room, e, false, &look));
        d.app_hits.push((Rect { x: px, y: by, w: pw, h: b }, Target::Exp(PATH_BAR)));
        return;
    }
    let mut segs: Vec<(u16, String)> = vec![(CRUMB, String::from("This PC"))];
    if at.is_some() {
        for (i, c) in files::crumbs().into_iter().enumerate() {
            segs.push((CRUMB + 1 + i as u16, c));
        }
    }
    let sep_w = d.bar * 2 / 3;
    let widths: Vec<usize> = segs.iter().map(|(_, s)| framebuffer::text_width(s, small, false).min(d.bar * 5)).collect();
    // Leave out the first segments if they don't fit.
    let mut first = 0;
    while first + 1 < segs.len() && widths[first..].iter().sum::<usize>() + sep_w * (segs.len() - first) + d.bar * 2 > pw {
        first += 1;
    }
    let mut sx = px + d.bar / 3;
    if first > 0 {
        // "..." goes to the folder before the first one shown.
        let w = framebuffer::text_width("...", small, false);
        text(sx, ty, "...", colors::DIM, small, false);
        d.app_hits.push((Rect { x: sx.saturating_sub(4), y: by, w: w + 8, h: b }, Target::Exp(segs[first - 1].0)));
        sx += w;
        chevron(d, sx, by, b, sep_w, th, CHEV + first as u16 - 1);
        sx += sep_w;
    }
    for (n, (code, s)) in segs.iter().enumerate().skip(first) {
        let last = n + 1 == segs.len();
        let s = fit(s, small, d.bar * 5);
        let w = framebuffer::text_width(&s, small, false);
        text(sx, ty, &s, if last { colors::TEXT } else { colors::DIM }, small, last);
        d.app_hits.push((Rect { x: sx.saturating_sub(4), y: by, w: w + 8, h: b }, Target::Exp(*code)));
        sx += w;
        // The arrow after each folder lists the folders in it.
        if sx + sep_w <= px + pw {
            chevron(d, sx, by, b, sep_w, th, CHEV + n as u16);
            sx += sep_w;
        }
    }
    // The rest of the bar: tap to type a path.
    d.app_hits.push((Rect { x: px, y: by, w: pw, h: b }, Target::Exp(PATH_BAR)));
}

/// A ">" in the path bar at `sx` (`w` wide) that opens the folder list `code`.
fn chevron(d: &mut Desk, sx: usize, by: usize, b: usize, w: usize, th: usize, code: u16) {
    let (cx, cy) = (sx as f32 + w as f32 / 2.0, by as f32 + b as f32 / 2.0);
    let r = b as f32 / 9.0;
    line(cx - r * 0.45, cy - r, cx + r * 0.45, cy, th.max(2) - 1, colors::DIM);
    line(cx + r * 0.45, cy, cx - r * 0.45, cy + r, th.max(2) - 1, colors::DIM);
    d.app_hits.push((Rect { x: sx + 2, y: by, w: w.saturating_sub(4), h: b }, Target::Exp(code)));
}

/// The path being typed in the path bar (Ctrl+L, Alt+D, or a tap on its empty part).
static PATH_EDIT: Mutex<Option<Field>> = Mutex::new(None);
/// The folder list of a path bar arrow: after which segment, and its folders.
static CRUMB_MENU: Mutex<Option<(usize, Vec<String>)>> = Mutex::new(None);
/// Where the last press in Files was (the arrow menus open there).
static DOWN_AT: Mutex<(i32, i32)> = Mutex::new((0, 0));
const CHEV: u16 = 1400; // + segment: the ">" after it
const PATH_BAR: u16 = 1450;

/// The path as typed: "Drive\folder\sub" ("This PC" at the top).
fn path_text() -> String {
    let c = files::crumbs();
    if c.is_empty() { String::from("This PC") } else { c.join("\\") }
}

/// The path bar becomes a text box: all of it selected, so typing replaces it.
fn type_path() {
    let mut f = Field::new(1000).wordless().with(&path_text());
    f.select_all();
    *PATH_EDIT.lock() = Some(f);
}

/// Start typing a path in the path bar.
pub(super) fn edit_path() {
    if in_bin() {
        return;
    }
    type_path();
    redraw();
}

pub(super) fn editing_path() -> bool {
    PATH_EDIT.lock().is_some()
}

/// A key while the path bar is a text field. Enter goes there, Esc puts the path back.
pub(super) fn path_key(key: crate::xhci::Key) -> bool {
    use crate::xhci::Key;
    let go = {
        let mut g = PATH_EDIT.lock();
        let Some(e) = g.as_mut() else { return false };
        match key {
            Key::Enter => Some(String::from(&**e)),
            Key::Escape => {
                *g = None;
                None
            }
            _ => {
                fieldui::press(e, key);
                None
            }
        }
    };
    match go {
        Some(t) => background(move || match files::go_typed(&t) {
            Ok(()) => {
                *PATH_EDIT.lock() = None;
                to_top();
            }
            Err(e) => notify("Can't find that folder", &e),
        }),
        None => redraw(),
    }
    true
}

/// A path bar arrow: list the folders after segment `j` as a menu (or say there are none).
fn open_crumb_menu(d: &Desk, j: usize) {
    let (x, y) = *DOWN_AT.lock();
    let half = d.bar as i32 / 2;
    crate::sched::spawn(move || {
        let mut kids = files::crumb_children(j);
        if kids.is_empty() {
            return notify("Files", "No folders in here");
        }
        kids.truncate(18);
        *CRUMB_MENU.lock() = Some((j, kids));
        show_menu(None, x - half, y + half);
    });
}

fn cos(a: f32) -> f32 {
    sin(a + core::f32::consts::FRAC_PI_2)
}

fn sin(a: f32) -> f32 {
    // Range-reduce to -pi..pi, then a short series (accurate enough for drawing).
    let pi = core::f32::consts::PI;
    let mut x = a;
    while x > pi {
        x -= 2.0 * pi;
    }
    while x < -pi {
        x += 2.0 * pi;
    }
    let x2 = x * x;
    x * (1.0 - x2 / 6.0 * (1.0 - x2 / 20.0 * (1.0 - x2 / 42.0 * (1.0 - x2 / 72.0))))
}

fn draw_side(d: &mut Desk, g: &Geo, locs: &[Place], at: Option<usize>) {
    let s = g.side;
    framebuffer::with_console(|c| {
        c.fill_rect(s.x, s.y, s.w, s.h, SIDE_BG);
        c.fill_rect(s.x + s.w - 1, s.y, 1, s.h, LINE);
    });
    let small = d.small;
    let rh = d.bar;
    let pad = d.bar / 4;
    let isz = rh * 3 / 5;
    let mut y = s.y + pad;
    let row = |d: &mut Desk, y: usize, code: u16, selected: bool| -> Rect {
        let r = Rect { x: s.x + pad / 2, y, w: s.w - pad, h: rh };
        if selected {
            aa_round(r.x, r.y, r.w, r.h, rh / 5, tint(SEL_BG), SIDE_BG);
        }
        d.app_hits.push((r, Target::Exp(code)));
        r
    };
    let home = at.is_none() && !in_bin();
    let r = row(d, y, SIDE_HOME, home);
    let bg = if home { tint(SEL_BG) } else { SIDE_BG };
    // This PC: a small screen.
    {
        let (ix, iy) = (r.x + pad, r.y + (rh - isz) / 2);
        aa_round(ix, iy + isz / 8, isz, isz * 5 / 8, isz / 10, Color(0x4A, 0x9C, 0xF0), bg);
        framebuffer::with_console(|c| c.fill_rect(ix + isz / 3, iy + isz * 6 / 8, isz / 3, (isz / 10).max(2), Color(0x8C, 0x96, 0xA8)));
    }
    text(r.x + pad * 2 + isz, r.y + (rh - small.val()) / 2, "This PC", colors::TEXT, small, home);
    y += rh + pad;
    text(s.x + pad, y, "DRIVES", Color(0x7A, 0x82, 0x92), small, false);
    y += small.val() + pad / 2;
    for (k, l) in locs.iter().enumerate() {
        if y + rh > s.y + s.h {
            break;
        }
        let locked = !l.locked.is_empty();
        let selected = at == Some(k) && !in_bin();
        let r = row(d, y, SIDE + k as u16, selected);
        let bg = if selected { tint(SEL_BG) } else { SIDE_BG };
        drive_icon(r.x + pad, r.y + (rh - isz) / 2, isz, l.usb, locked, bg);
        let tx = r.x + pad * 2 + isz;
        let tw = r.x + r.w - tx - pad / 2;
        let name = fit(&l.name, small, tw);
        text(tx, r.y + (rh - small.val()) / 2, &name, if locked { colors::DIM } else { colors::TEXT }, small, selected);
        y += rh + pad / 3;
    }
    draw_side_bin(d, s, y + pad);
}

/// Icon size in the grid, percent (two-finger pinch, after Android's
/// ScaleGestureDetector): 60-250, 100 = normal.
static ZOOM: AtomicU32 = AtomicU32::new(100);
/// The zoom when the current pinch started (None: no pinch), and whether fingers of a
/// pinch are still down (their lifts tap nothing).
static PINCH: Mutex<Option<u32>> = Mutex::new(None);
static PINCHING: AtomicBool = AtomicBool::new(false);
const ZOOM_MIN: u32 = 60;
const ZOOM_MAX: u32 = 250;

/// A finger on this part of Files can be one of a pinch (the folder's contents).
pub(super) fn pinchable(code: u16) -> bool {
    code < 1000 || code == MAIN_BG || (CARD..CARD + 100).contains(&code) || (CHECK..CHECK + 1000).contains(&code)
}

fn zoom() -> u32 {
    ZOOM.load(Relaxed)
}

/// Two fingers on the folder: the icons grow or shrink with their spread. True while
/// a pinch is on (the touch is taken).
fn pinch(d: &mut Desk) -> bool {
    if crate::gesture::fingers_down() < 2 {
        return PINCHING.load(Relaxed);
    }
    if UI.lock().list {
        return false; // the Details list has no icons to size
    }
    let Some((scale, _, _)) = crate::gesture::multi() else { return PINCHING.load(Relaxed) };
    let z0 = {
        let mut p = PINCH.lock();
        if p.is_none() {
            *p = Some(zoom());
            PINCHING.store(true, Relaxed);
            // The first finger's scroll (or file pick) is called off.
            let mut ui = UI.lock();
            ui.drag = None;
            ui.vel = 0.0;
            ui.fling = None;
            WANT.lock().take();
        }
        p.unwrap()
    };
    let z = ((z0 as f32 * scale) as u32).clamp(ZOOM_MIN, ZOOM_MAX);
    // Steps of 5%: each one redraws the folder.
    let z = (z + 2) / 5 * 5;
    if z != zoom() {
        // Keep the row at the top of the view in sight as the cells change size.
        let (_, ch0, cols0) = grid(d, geo(d, false).main);
        ZOOM.store(z, Relaxed);
        let (_, ch1, cols1) = grid(d, geo(d, false).main);
        {
            let mut ui = UI.lock();
            let first = (ui.scroll.max(0) as usize / ch0.max(1)) * cols0;
            ui.scroll = ((first / cols1.max(1)) * ch1) as i32;
        }
        draw(d);
    }
    true
}

/// Grid cell size and columns for the main area.
fn grid(d: &Desk, main: Rect) -> (usize, usize, usize) {
    let z = zoom() as usize;
    let cw = d.bar * 5 / 2 * z / 100;
    let ch = d.bar * 3 / 2 * z / 100 + d.small.val() * 2 + d.bar / 2;
    let cols = ((main.w - d.bar / 2) / cw).max(1);
    (cw, ch, cols)
}

fn draw_main(d: &mut Desk, g: &Geo, locs: &[Place], at: Option<usize>, items: &[Item], err: Option<&str>) {
    let m = g.main;
    let (_, ch, _) = grid(d, m);
    let strip = ch.max(d.bar * 3);
    // Whatever the scrolled content draws outside the main area is put back after.
    let above_y = m.y.saturating_sub(strip);
    let above = framebuffer::with_console(|c| c.grab(m.x, above_y, m.w, m.y - above_y)).unwrap_or_default();
    let below = framebuffer::with_console(|c| c.grab(m.x, m.y + m.h, m.w, strip)).unwrap_or_default();
    framebuffer::with_console(|c| c.fill_rect(m.x, m.y, m.w, m.h, MAIN_BG_C));
    d.app_hits.retain(|(_, t)| !matches!(t, Target::Exp(c) if *c < 1000 || (CARD..MAIN_BG + 1).contains(c)));
    let mut ui = UI.lock();
    let scroll = ui.scroll;
    let content_h = match at {
        _ if in_bin() => draw_bin(d, m, scroll, ui.sel),
        None => draw_this_pc(d, m, locs, scroll),
        Some(_) => {
            if let Some(e) = err {
                let t = format!("Can't open: {e}");
                text(m.x + d.bar / 2, m.y + d.bar / 2, &t, colors::DIM, d.big, false);
                d.bar
            } else if items.is_empty() {
                let t = "This folder is empty.";
                let tw = framebuffer::text_width(t, d.big, false);
                text(m.x + (m.w.saturating_sub(tw)) / 2, m.y + m.h / 3, t, colors::DIM, d.big, false);
                d.bar
            } else if ui.list {
                draw_list(d, m, items, scroll, ui.sel)
            } else {
                draw_grid(d, m, items, scroll, ui.sel)
            }
        }
    } as i32;
    ui.content_h = content_h;
    ui.main_h = m.h as i32;
    let max = (content_h - m.h as i32).max(0);
    // Scroll bar while the content is taller than the area.
    if max > 0 && !ui.caching {
        let bar_h = ((m.h * m.h) as i32 / content_h).max(d.bar as i32) as usize;
        let by = m.y + ((m.h - bar_h) as i32 * scroll.clamp(0, max) / max) as usize;
        aa_round(m.x + m.w - d.bar / 6 - 4, by + 2, d.bar / 9, bar_h.saturating_sub(4), d.bar / 18, Color(0x5A, 0x60, 0x6E), MAIN_BG_C);
    }
    drop(ui);
    framebuffer::with_console(|c| {
        c.put_part(&above, m.w, m.x, above_y, m.x, above_y, m.x + m.w, m.y);
        c.put_part(&below, m.w, m.x, m.y + m.h, m.x, m.y + m.h, m.x + m.w, m.y + m.h + strip);
    });
    // Empty space scrolls too.
    d.app_hits.push((m, Target::Exp(MAIN_BG)));
}

/// Hit area clipped to the main area (None if not visible).
fn clip(r: Rect, m: Rect) -> Option<Rect> {
    let y0 = r.y.max(m.y);
    let y1 = (r.y + r.h).min(m.y + m.h);
    (y1 > y0 + 4).then_some(Rect { x: r.x, y: y0, w: r.w, h: y1 - y0 })
}

fn draw_this_pc(d: &mut Desk, m: Rect, locs: &[Place], scroll: i32) -> usize {
    let pad = d.bar / 2;
    let top = m.y as i32 + pad as i32 - scroll;
    let (big, small) = (d.big, d.small);
    let mut y = top;
    if y > m.y as i32 - big.val() as i32 * 2 {
        text(m.x + pad, y.max(0) as usize, "Drives", colors::TEXT, big, true);
    }
    y += big.val() as i32 + pad as i32;
    let cw = (d.bar * 7).min(m.w - 2 * pad);
    let chh = d.bar * 2;
    let cols = ((m.w - pad) / (cw + pad)).max(1);
    for (k, l) in locs.iter().enumerate() {
        let (col, row) = (k % cols, k / cols);
        let cx = m.x + pad + col * (cw + pad);
        let cy = y + (row * (chh + pad)) as i32;
        if cy + (chh as i32) <= m.y as i32 || cy > (m.y + m.h) as i32 {
            continue;
        }
        let cy = cy.max(0) as usize;
        let locked = !l.locked.is_empty();
        aa_round(cx, cy, cw, chh, d.bar / 4, CELL_BG, MAIN_BG_C);
        let isz = chh * 3 / 5;
        drive_icon(cx + pad / 2, cy + (chh - isz) / 2, isz, l.usb, locked, CELL_BG);
        let tx = cx + pad + isz;
        let tw = cx + cw - tx - pad / 2;
        let name = fit(&format!("{} ({})", l.name, l.detail), small, tw);
        text(tx, cy + chh / 6, &name, if locked { colors::DIM } else { colors::TEXT }, small, true);
        // Fill bar and space.
        let (bx, by, bw, bh) = (tx, cy + chh / 2 - 2, tw, (d.bar / 10).max(5));
        let note = match l.free {
            _ if locked => l.locked.clone(),
            Some(free) => format!("{} free of {}", files::size_text(free), files::size_text(l.total)),
            None => files::size_text(l.total),
        };
        aa_round(bx, by, bw, bh, bh / 2, Color(0x33, 0x38, 0x45), CELL_BG);
        if let Some(free) = l.free.filter(|_| !locked) {
            let used = l.total.saturating_sub(free);
            let fw = ((bw as u64 * used) / l.total.max(1)) as usize;
            let full = used * 10 > l.total * 9;
            if fw > bh {
                aa_round(bx, by, fw, bh, bh / 2, if full { IOS_RED } else { accent() }, Color(0x33, 0x38, 0x45));
            }
        }
        let note = fit(&note, small, tw);
        text(tx, by + bh + d.bar / 6, &note, colors::DIM, small, false);
        if !locked {
            if let Some(r) = clip(Rect { x: cx, y: cy, w: cw, h: chh }, m) {
                d.app_hits.push((r, Target::Exp(CARD + k as u16)));
            }
        }
    }
    let rows = locs.len().div_ceil(cols);
    (y - top) as usize + rows * (chh + pad) + pad * 2
}

fn draw_grid(d: &mut Desk, m: Rect, items: &[Item], scroll: i32, sel: Option<usize>) -> usize {
    let (cw, ch, cols) = grid(d, m);
    *LAYOUT.lock() = (cols, ch, d.bar / 3);
    let x0 = m.x + (m.w - cols * cw) / 2;
    let top = m.y as i32 + (d.bar / 3) as i32 - scroll;
    let small = d.small;
    let isz = d.bar * 3 / 2 * zoom() as usize / 100;
    for (k, it) in items.iter().enumerate() {
        let (col, row) = (k % cols, k / cols);
        let cx = x0 + col * cw;
        let cy = top + (row * ch) as i32;
        // Rows wholly above the area must not be drawn: only a strip of one row above
        // it is put back after, so they stayed in the title bar (seen once another
        // window came in front).
        if cy + (ch as i32) <= m.y as i32 || cy > (m.y + m.h) as i32 {
            continue;
        }
        let cy = cy.max(0) as usize;
        let selected = is_sel(sel, k);
        let bg = if selected { tint(SEL_BG) } else { MAIN_BG_C };
        if selected {
            aa_round(cx + 4, cy + 2, cw - 8, ch - 4, d.bar / 5, tint(SEL_BG), MAIN_BG_C);
        }
        file_icon(d, cx + (cw - isz) / 2, cy + d.bar / 6, isz, it, bg);
        // Name: up to two lines, centred.
        let maxw = cw - d.bar / 4;
        let (l1, l2) = split_name(&it.name, small, maxw);
        let ty = cy + d.bar / 6 + isz + d.bar / 8;
        for (n, l) in [l1, l2].iter().enumerate() {
            if l.is_empty() {
                continue;
            }
            let w = framebuffer::text_width(l, small, false);
            text(cx + (cw.saturating_sub(w)) / 2, ty + n * (small.val() + 2), l, colors::TEXT, small, false);
        }
        if let Some(r) = clip(Rect { x: cx, y: cy, w: cw, h: ch }, m) {
            d.app_hits.push((r, Target::Exp(ITEM + k as u16)));
        }
    }
    items.len().div_ceil(cols) * ch + d.bar
}

/// A file name over two lines: break at a space or dot if possible, cut the rest.
fn split_name(name: &str, size: RasterHeight, w: usize) -> (String, String) {
    if framebuffer::text_width(name, size, false) <= w {
        return (String::from(name), String::new());
    }
    let chars: Vec<char> = name.chars().collect();
    let (mut lo, mut hi) = (0usize, chars.len());
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        let s: String = chars[..mid].iter().collect();
        if framebuffer::text_width(&s, size, false) <= w {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    let cut = lo;
    // Prefer a break after a space, dash, underscore or dot in the second half.
    let soft = (cut / 2..cut).rev().find(|&i| matches!(chars[i - 1], ' ' | '-' | '_' | '.'));
    let at = soft.unwrap_or(cut).max(1);
    let a: String = chars[..at].iter().collect();
    let b: String = chars[at..].iter().collect();
    (a, fit(b.trim_start(), size, w))
}

/// Days since 1 Jan 1970 of a FAT date (for "Today", "Yesterday", ... headings).
fn fat_days(date: u16) -> i64 {
    let (y, m, d) = (1980 + (date >> 9) as i64, ((date >> 5) & 15) as i64, (date & 31) as i64);
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// The date heading an item goes under when the list is sorted by date.
fn date_group(it: &Item, today: i64) -> &'static str {
    if it.dir {
        return "Folders";
    }
    if it.date == 0 {
        return "No date";
    }
    match today - fat_days(it.date) {
        i64::MIN..=0 => "Today",
        1 => "Yesterday",
        2..=6 => "Earlier this week",
        7..=30 => "Earlier this month",
        31..=365 => "Earlier this year",
        _ => "A long time ago",
    }
}

/// Where each list row starts (from the top of the rows), for arrow-key scrolling.
static LIST_Y: Mutex<Vec<usize>> = Mutex::new(Vec::new());

/// A tick box at (x, y), `s` wide: ticked = blue with a white tick.
fn tick_box(x: usize, y: usize, s: usize, ticked: bool, bg: Color) {
    let blue = tint(Color(0x3C, 0x8C, 0xFF));
    if ticked {
        aa_round(x, y, s, s, s / 4, blue, bg);
        // The tick: a short stroke down-right, then a long one up-right.
        let t = (s / 9).max(2);
        framebuffer::with_console(|c| {
            let (x0, y0) = (x + s * 2 / 9, y + s / 2);
            let k1 = s * 2 / 9;
            for i in 0..k1 {
                c.fill_rect(x0 + i, y0 + i - t / 2, t, t, Color(255, 255, 255));
            }
            let (x1, y1) = (x0 + k1, y0 + k1);
            let k2 = s * 4 / 9;
            for i in 0..k2 {
                c.fill_rect(x1 + i, y1 - i - t / 2, t, t, Color(255, 255, 255));
            }
        });
    } else {
        aa_round(x, y, s, s, s / 4, Color(0x5A, 0x60, 0x70), bg);
        let b = (s / 10).max(2);
        aa_round(x + b, y + b, s - 2 * b, s - 2 * b, (s / 4).saturating_sub(b), bg, Color(0x5A, 0x60, 0x70));
    }
}

fn draw_list(d: &mut Desk, m: Rect, items: &[Item], scroll: i32, sel: Option<usize>) -> usize {
    let small = d.small;
    let rh = d.bar;
    let pad = d.bar / 3;
    let head = small.val() + pad;
    *LAYOUT.lock() = (1, rh, head);
    let top = m.y as i32 + head as i32 - scroll;
    let (sort_by, desc) = files::sort();
    // Sorted by date: rows go under "Today", "Yesterday", ... headings.
    let grouped = sort_by == files::SortBy::Date;
    let today = fat_days(crate::fat::now_fat().0);
    let gh = small.val() + pad * 2;
    let mut ys = Vec::with_capacity(items.len());
    let mut heads: Vec<(usize, &'static str)> = Vec::new();
    let mut yy = 0;
    for it in items {
        if grouped {
            let g = date_group(it, today);
            if heads.last().is_none_or(|h| h.1 != g) {
                heads.push((yy, g));
                yy += gh;
            }
        }
        ys.push(yy);
        yy += rh;
    }
    let rows_h = yy;
    // Columns: tick | name | modified | type | size.
    let wide = m.w > d.bar * 14;
    // Narrow (a split-view side): name and size only.
    let dated = m.w > d.bar * 11;
    let size_w = d.bar * 2;
    let type_w = if wide { d.bar * 3 } else { 0 };
    let date_w = if wide { d.bar * 4 } else if dated { d.bar * 3 } else { 0 };
    let cb = small.val() * 9 / 10;
    let tick_w = cb + pad;
    let name_w = m.w.saturating_sub(size_w + type_w + date_w + 2 * pad + tick_w);
    let x_name = m.x + pad + tick_w;
    let xs = [x_name, x_name + name_w, x_name + name_w + date_w, x_name + name_w + date_w + type_w];
    let isz = rh * 3 / 5;
    let visible = |y: i32, h: usize| y + (h as i32) >= m.y as i32 - rh as i32 && y <= (m.y + m.h) as i32;
    for &(gy, g) in &heads {
        let y = top + gy as i32;
        if visible(y, gh) {
            let y = y.max(0) as usize;
            text(m.x + pad, y + gh - small.val() - pad / 2, g, Color(0x7A, 0x82, 0x92), small, true);
        }
    }
    for (k, it) in items.iter().enumerate() {
        let y = top + ys[k] as i32;
        if !visible(y, rh) {
            continue;
        }
        let y = y.max(0) as usize;
        let selected = is_sel(sel, k);
        let bg = if selected { tint(SEL_BG) } else if k % 2 == 1 && !grouped { Color(0x13, 0x16, 0x1E) } else { MAIN_BG_C };
        if bg != MAIN_BG_C {
            aa_round(m.x + pad / 2, y, m.w - pad, rh, rh / 5, bg, MAIN_BG_C);
        }
        tick_box(m.x + pad, y + (rh - cb) / 2, cb, selected, bg);
        file_icon(d, xs[0], y + (rh - isz) / 2, isz, it, bg);
        let ty = y + (rh - small.val()) / 2;
        let name = fit(&it.name, small, name_w.saturating_sub(isz + pad * 2));
        text(xs[0] + isz + pad, ty, &name, colors::TEXT, small, false);
        if dated {
            text(xs[1], ty, &fit(&it.when(), small, date_w - pad), colors::DIM, small, false);
        }
        if wide {
            text(xs[2], ty, &fit(&it.kind(), small, type_w - pad), colors::DIM, small, false);
        }
        if !it.dir {
            let s = files::size_text(it.size);
            let w = framebuffer::text_width(&s, small, false);
            text(xs[3] + size_w - w - pad, ty, &s, colors::DIM, small, false);
        }
        // The tick box (with room around it for a finger) picks without opening.
        if let Some(r) = clip(Rect { x: m.x, y, w: tick_w + pad, h: rh }, m) {
            d.app_hits.push((r, Target::Exp(CHECK + k as u16)));
        }
        if let Some(r) = clip(Rect { x: m.x, y, w: m.w, h: rh }, m) {
            d.app_hits.push((r, Target::Exp(ITEM + k as u16)));
        }
    }
    *LIST_Y.lock() = ys;
    // Column headings stay on top; tapping one sorts by it (again: the other way).
    framebuffer::with_console(|c| {
        c.fill_rect(m.x, m.y, m.w, head, MAIN_BG_C);
        c.fill_rect(m.x + pad / 2, m.y + head - 1, m.w - pad, 1, LINE);
    });
    let hy = m.y + pad / 3;
    let hc = Color(0x7A, 0x82, 0x92);
    let arrow = if desc { " v" } else { " ^" };
    let mut col = |k: u16, x: usize, w: usize, label: &str, right: bool| {
        let on = [files::SortBy::Name, files::SortBy::Date, files::SortBy::Type, files::SortBy::Size][k as usize] == sort_by;
        let t = if on { format!("{label}{arrow}") } else { String::from(label) };
        let tw = framebuffer::text_width(&t, small, on);
        let tx = if right { x + w - tw - pad } else { x };
        text(tx, hy, &t, if on { colors::TEXT } else { hc }, small, on);
        let hx = if right { x } else { x.saturating_sub(pad / 2) };
        d.app_hits.insert(0, (Rect { x: hx, y: m.y, w: w.max(tw + pad), h: head }, Target::Exp(SORT_COL + k)));
    };
    col(0, xs[0] + isz + pad, name_w.saturating_sub(isz + pad), "Name", false);
    if dated {
        col(1, xs[1], date_w, "Date modified", false);
    }
    if wide {
        col(2, xs[2], type_w, "Type", false);
    }
    col(3, xs[3], size_w, "Size", true);
    rows_h + head + d.bar
}

fn draw_pane(d: &mut Desk, p: Rect, items: &[Item]) {
    framebuffer::with_console(|c| {
        c.fill_rect(p.x, p.y, p.w, p.h, PANE_BG);
        c.fill_rect(p.x, p.y, 1, p.h, LINE);
    });
    let mut ui = UI.lock();
    let Some(k) = ui.sel else { return };
    let Some(it) = items.get(k) else { return };
    let (big, small) = (d.big, d.small);
    let pad = d.bar / 2;
    // Close.
    let b = d.bar * 3 / 5;
    let (bx, by) = (p.x + p.w - pad / 2 - b, p.y + pad / 2);
    aa_round(bx, by, b, b, b / 2, Color(0x2C, 0x31, 0x3D), PANE_BG);
    let (cx, cy, r) = (bx as f32 + b as f32 / 2.0, by as f32 + b as f32 / 2.0, b as f32 / 5.0);
    line(cx - r, cy - r, cx + r, cy + r, 2, colors::TEXT);
    line(cx - r, cy + r, cx + r, cy - r, 2, colors::TEXT);
    d.app_hits.insert(0, (Rect { x: bx - pad / 2, y: p.y, w: b + pad, h: b + pad }, Target::Exp(PANE_CLOSE)));
    // Icon, name.
    let isz = d.bar * 2;
    file_icon(d, p.x + (p.w - isz) / 2, p.y + pad, isz, it, PANE_BG);
    let mut y = p.y + pad + isz + pad / 2;
    let (l1, l2) = split_name(&it.name, big, p.w - pad * 2);
    for l in [l1, l2] {
        if l.is_empty() {
            continue;
        }
        let w = framebuffer::text_width(&l, big, false);
        text(p.x + (p.w.saturating_sub(w)) / 2, y, &l, colors::TEXT, big, true);
        y += big.val() + 4;
    }
    y += pad / 2;
    for (label, value) in [("Type", it.kind()), ("Size", files::size_text(it.size)), ("Modified", it.when())] {
        if value.is_empty() {
            continue;
        }
        text(p.x + pad, y, label, colors::DIM, small, false);
        let v = fit(&value, small, p.w - pad * 3 - d.bar * 2);
        let w = framebuffer::text_width(&v, small, false);
        text(p.x + p.w - pad - w, y, &v, colors::TEXT, small, false);
        y += small.val() + pad / 2;
    }
    y += pad / 2;
    // A program package: the Install button (mockup A).
    if !it.dir && files::installable(&it.name) && !in_bin() {
        let bh = d.bar;
        let bw = p.w - 2 * pad;
        aa_round(p.x + pad, y, bw, bh, bh / 4, Color(0x0A, 0x84, 0xFF), PANE_BG);
        let t = "Install";
        let tw = framebuffer::text_width(t, big, true);
        text(p.x + pad + (bw.saturating_sub(tw)) / 2, y + (bh - big.val()) / 2, t, colors::TEXT, big, true);
        d.app_hits.insert(0, (Rect { x: p.x + pad, y, w: bw, h: bh }, Target::Exp(PANE_INSTALL)));
        y += bh + pad / 3;
        let n = "Runs in its own sandbox";
        let nw = framebuffer::text_width(n, small, false);
        text(p.x + (p.w.saturating_sub(nw)) / 2, y, n, colors::DIM, small, false);
        y += small.val() + pad;
    }
    // The preview itself (read once per selection).
    if ui.preview.as_ref().is_none_or(|(s, _)| *s != k) {
        ui.preview = Some((k, Preview::Note("Loading...")));
        crate::sched::spawn(move || {
            let v = files::view();
            let pv = files::preview(&v, k);
            {
                let mut ui = UI.lock();
                if ui.sel != Some(k) || ui.seen != v.v.folder {
                    return;
                }
                ui.preview = Some((k, pv));
            }
            redraw();
        });
    }
    let area = Rect { x: p.x + pad, y, w: p.w - 2 * pad, h: (p.y + p.h).saturating_sub(y + pad) };
    if area.h < d.bar {
        return;
    }
    match ui.preview.as_ref().map(|(_, pv)| pv) {
        Some(Preview::Text(lines)) => {
            aa_round(area.x, area.y, area.w, area.h, d.bar / 5, Color(0x0E, 0x11, 0x17), PANE_BG);
            let lh = small.val() + 3;
            for (n, l) in lines.iter().enumerate() {
                let ly = area.y + pad / 2 + n * lh;
                if ly + lh > area.y + area.h - pad / 3 {
                    break;
                }
                let t = fit(l, small, area.w - pad);
                text(area.x + pad / 2, ly, &t, Color(0xC8, 0xCE, 0xDA), small, false);
            }
        }
        Some(Preview::Picture(w, h, px)) => {
            // Fit, keeping the shape.
            let (w, h) = (*w, *h);
            let scale_w = area.w as f32 / w as f32;
            let scale_h = area.h as f32 / h as f32;
            let s = scale_w.min(scale_h).min(4.0);
            let (dw, dh) = (((w as f32 * s) as usize).max(1), ((h as f32 * s) as usize).max(1));
            let (dx, dy) = (area.x + (area.w - dw) / 2, area.y);
            // The picture is 0x00RRGGBB; the screen may want the other byte order.
            let pic: Vec<u32> = framebuffer::with_console(|c| px.iter().map(|&v| c.encode_rgb(v)).collect()).unwrap_or_default();
            framebuffer::with_console(|c| c.put_scaled(&pic, w, h, dx as i32, dy as i32, dw, dh, (area.x, area.y, area.x + area.w, area.y + area.h)));
        }
        Some(Preview::Note(n)) => {
            let t = fit(n, small, area.w);
            let w = framebuffer::text_width(&t, small, false);
            text(area.x + (area.w.saturating_sub(w)) / 2, area.y + pad, &t, colors::DIM, small, false);
        }
        _ => {
            let t = "No preview for this kind of file";
            let t = fit(t, small, area.w);
            let w = framebuffer::text_width(&t, small, false);
            text(area.x + (area.w.saturating_sub(w)) / 2, area.y + pad, &t, colors::DIM, small, false);
        }
    }
}

fn draw_status(d: &mut Desk, g: &Geo, locs: &[Place], at: Option<usize>, items: &[Item]) {
    let s = g.status;
    framebuffer::with_console(|c| {
        c.fill_rect(s.x, s.y, s.w, s.h, TOOL_BG);
        c.fill_rect(s.x, s.y, s.w, 1, LINE);
    });
    let small = d.small;
    let bin = in_bin().then(|| BIN.lock().0.clone());
    let mut t = match at {
        _ if bin.is_some() => {
            let n = bin.as_ref().map_or(0, |b| b.len());
            format!("{n} item{}", if n == 1 { "" } else { "s" })
        }
        None => format!("{} drive{}", locs.len(), if locs.len() == 1 { "" } else { "s" }),
        Some(_) => format!("{} item{}", items.len(), if items.len() == 1 { "" } else { "s" }),
    };
    if let Some(b) = bin.as_ref() {
        if matches!(UI.lock().sel, Some(ALL | MULTI)) {
            t.push_str(&format!("    {} selected", chosen(b.len()).len()));
        } else if let Some(it) = UI.lock().sel.and_then(|k| b.get(k)) {
            t.push_str(&format!("    1 selected, {}", files::size_text(it.size)));
        }
        t.push_str("    Items stay until you empty the Bin");
    } else if matches!(UI.lock().sel, Some(ALL | MULTI)) {
        let ks = chosen(items.len());
        let folders = ks.iter().filter(|&&k| items[k].dir).count();
        let bytes: u64 = ks.iter().filter(|&&k| !items[k].dir).map(|&k| items[k].size).sum();
        t.push_str(&format!("    {} selected ({}", ks.len(), files::size_text(bytes)));
        if folders > 0 {
            t.push_str(&format!(" + {folders} folder{}", if folders == 1 { "" } else { "s" }));
        }
        t.push(')');
    }
    // One item picked: its name, type, size and date (the old details pane).
    let one = if bin.is_none() && !matches!(UI.lock().sel, Some(ALL | MULTI)) { UI.lock().sel.and_then(|k| items.get(k)) } else { None };
    let ty = s.y + (s.h - small.val()) / 2;
    // The SSD is only read; folders on the stick take pasted files.
    let r = match at.and_then(|a| locs.get(a)) {
        _ if in_bin() => "",
        Some(l) if l.usb => "",
        _ => "Read-only",
    };
    let mut right = s.x + s.w - d.bar / 3;
    // A program package: Install sits at the right of the bar.
    if one.is_some_and(|it| !it.dir && files::installable(&it.name)) {
        let bh = s.h.saturating_sub(s.h / 4).max(small.val() + 4);
        let label = "Install";
        let bw = framebuffer::text_width(label, small, true) + d.bar / 2;
        let bx = right - bw;
        let by = s.y + (s.h - bh) / 2;
        aa_round(bx, by, bw, bh, bh / 3, Color(0x0A, 0x84, 0xFF), TOOL_BG);
        text(bx + d.bar / 4, s.y + (s.h - small.val()) / 2, label, colors::TEXT, small, true);
        d.app_hits.insert(0, (Rect { x: bx, y: s.y, w: bw, h: s.h }, Target::Exp(PANE_INSTALL)));
        right = bx.saturating_sub(d.bar / 3);
    } else {
        let w = framebuffer::text_width(r, small, false);
        text(right - w, ty, r, Color(0x6A, 0x72, 0x82), small, false);
        right = right.saturating_sub(w + d.bar / 2);
    }
    let left = s.x + d.bar / 3;
    if let Some(it) = one {
        // Count dim, then the picked item: name bright, its facts dim.
        let count = format!("{t}    ");
        text(left, ty, &count, colors::DIM, small, false);
        let mut x = left + framebuffer::text_width(&count, small, false);
        let mut facts = vec![if it.dir { String::from("Folder") } else { it.kind() }];
        if !it.dir {
            facts.push(files::size_text(it.size));
        }
        let when = it.when();
        if !when.is_empty() {
            facts.push(format!("Modified {when}"));
        }
        let facts = format!("    {}", facts.into_iter().filter(|f| !f.is_empty()).collect::<Vec<_>>().join("   |   "));
        let room = right.saturating_sub(x);
        let fw = framebuffer::text_width(&facts, small, false).min(room / 2 + room / 4);
        let name = fit(&it.name, small, room.saturating_sub(fw));
        text(x, ty, &name, colors::TEXT, small, true);
        x += framebuffer::text_width(&name, small, true);
        text(x, ty, &fit(&facts, small, right.saturating_sub(x)), colors::DIM, small, false);
    } else {
        text(left, ty, &fit(&t, small, right.saturating_sub(left)), colors::DIM, small, false);
    }
}

/// Only the scrolled main area again (while a finger drags it).
fn redraw_main(d: &mut Desk) {
    let v = files::view();
    let (locs, at, items, err) = v.parts();
    let pane = !in_bin() && pane_for(UI.lock().sel, items);
    let g = geo(d, pane);
    let was = framebuffer::with_console(|c| c.set_hidden(true)).unwrap_or(false);
    draw_main(d, &g, locs, at, items, err);
    framebuffer::with_console(|c| {
        c.set_hidden(was);
        c.show_rect(g.main.x, g.main.y, g.main.w, g.main.h);
    });
}

// ---- touch ----

pub(super) fn down(d: &mut Desk, slot: usize, code: u16, x: i32, y: i32) {
    if super::renameui::open() {
        return;
    }
    if crate::gesture::fingers_down() >= 2 && slot != crate::ui::POINTER_SLOT && pinch(d) {
        return;
    }
    *DOWN_AT.lock() = (x, y);
    // A touch anywhere but the path being typed: the path bar shows the path again.
    if code != PATH_BAR && PATH_EDIT.lock().take().is_some() {
        draw(d);
    }
    let mut ui = UI.lock();
    if code < 1000 || code == MAIN_BG || (CARD..CARD + 100).contains(&code) || (CHECK..CHECK + 1000).contains(&code) {
        if let Some(w) = WANT.lock().take() {
            ui.scroll = w;
        }
        let off0 = ui.scroll;
        let now = super::event_ms();
        let max = (ui.content_h - ui.main_h).max(0);
        let recent = now.saturating_sub(SCROLL_END.load(Relaxed)) < 250;
        let stop = ui.fling.is_some() || ui.vel != 0.0 || !(0..=max).contains(&ui.scroll) || recent;
        ui.vel = 0.0;
        ui.fling = None;
        ui.last = (y, super::event_ms());
        // Right after a scroll (the panel lost the finger for a moment), the
        // touch carries on scrolling with no distance to cross first.
        ui.drag = Some(Drag { slot, x0: x, y0: y, off0, moved: recent, t0: super::event_ms(), item: (code < 1000).then_some(code as usize).or_else(|| (CHECK..CHECK + 1000).contains(&code).then(|| (code - CHECK) as usize)), stop });
    }
}

pub(super) fn moved(d: &mut Desk, slot: usize, x: i32, y: i32) {
    if slot != crate::ui::POINTER_SLOT && pinch(d) {
        return;
    }
    // A file drag under way: the ghost follows.
    {
        let mut fd = FDRAG.lock();
        if let Some(f) = fd.as_mut().filter(|f| f.slot == slot) {
            f.at = (x, y);
            ghost_draw(d, f);
            return;
        }
    }
    let mut ui = UI.lock();
    let Some(drag) = ui.drag.as_mut().filter(|g| g.slot == slot) else { return };
    // Split view: dragging an item (mouse: any way; finger: sideways, or after a
    // short hold) picks the files up instead of scrolling.
    if !drag.moved && files::split().is_some() && !in_bin() {
        if let Some(k) = drag.item {
            let (dx, dy) = (x - drag.x0, y - drag.y0);
            let far = dx.abs().max(dy.abs()) > (d.bar as i32) / 4;
            let held = super::event_ms().saturating_sub(drag.t0) > 350;
            let mouse = slot == crate::ui::POINTER_SLOT;
            if far && (mouse || held || dx.abs() > dy.abs() * 2) {
                drag.moved = true;
                let n = files::view().items.len();
                let mut ks = chosen_in(&ui, n);
                if !ks.contains(&k) {
                    ks = alloc::vec![k];
                    ui.sel = Some(k);
                }
                ui.drag = None;
                drop(ui);
                let mut f = FileDrag { slot, ks, at: (x, y), under: None };
                ghost_draw(d, &mut f);
                *FDRAG.lock() = Some(f);
                return;
            }
        }
    }
    let Some(drag) = ui.drag.as_mut().filter(|g| g.slot == slot) else { return };
    let dy = y - drag.y0;
    // The same small distance as every list (a slow scroll that never got past a
    // bigger one lifted as a tap and selected the file under it).
    if !drag.moved && dy.abs() < crate::gesture::touch_slop().max(8) {
        return;
    }
    if !drag.moved {
        FOLLOW.lock().reset(ui.scroll as f32);
    }
    let drag = ui.drag.as_mut().unwrap();
    drag.moved = true;
    let main_h = geo(d, false).main.h as i32;
    let max = (ui.content_h - main_h).max(0);
    // Past either end the content follows the finger at a third of the speed and
    // springs back when it lifts (like iOS).
    let now = super::event_ms();
    let (ly, lt) = ui.last;
    if now > lt {
        let v = (ly - y) as f32 / (now - lt) as f32;
        ui.vel = ui.vel * 0.4 + v * 0.6;
    }
    ui.last = (y, now);
    let raw = ui.drag.as_ref().unwrap().off0 - dy;
    let new = if raw < 0 { raw / 3 } else if raw > max { max + (raw - max) / 3 } else { raw };
    FOLLOW.lock().aim(new as f32, crate::time::uptime_us());
    if new != ui.scroll {
        *WANT.lock() = Some(new);
        drop(ui);
        render_soon();
    }
}

/// A mouse wheel or two-finger touchpad scroll over the files: `steps` notches,
/// positive = up (towards the top of the folder). Returns true if it scrolled.
pub(super) fn wheel(d: &mut Desk, x: i32, y: i32, steps: i32) -> bool {
    let m = geo(d, false).main;
    if !(x >= m.x as i32 && y >= m.y as i32 && y < (m.y + m.h) as i32 && x < (d.win.x + d.win.w) as i32) {
        return false;
    }
    let mut ui = UI.lock();
    if ui.drag.is_some() {
        return false;
    }
    let max = (ui.content_h - ui.main_h).max(0);
    // About a third of a grid row per notch, like Windows' three lines.
    let step = (d.bar as i32 * 3 / 2).max(8);
    let new = (ui.scroll.clamp(0, max) - steps * step).clamp(0, max);
    ui.vel = 0.0;
    ui.fling = None;
    if new == ui.scroll {
        return false;
    }
    ui.scroll = new;
    drop(ui);
    render_soon();
    true
}

/// Redraw the scrolled area at most once per frame, on its own thread (the touch
/// thread must keep reading the panel; drawing every movement there lagged).
static RENDERING: AtomicBool = AtomicBool::new(false);
static RENDER_AGAIN: AtomicBool = AtomicBool::new(false);

fn render_soon() {
    RENDER_AGAIN.store(true, SeqCst);
    if RENDERING.swap(true, SeqCst) {
        return;
    }
    crate::sched::spawn(|| {
        loop {
            // Glide towards the finger.
            let want = *WANT.lock();
            if let Some(w) = want {
                let mut ui = UI.lock();
                if ui.drag.as_ref().is_some_and(|g| g.moved) {
                    // Eased towards the finger each frame, leading it by its speed.
                    let now = crate::time::uptime_us();
                    let max = (ui.content_h - ui.main_h).max(0) as f32;
                    let mut f = FOLLOW.lock();
                    if (f.pos - ui.scroll as f32).abs() > 1.5 {
                        f.reset(ui.scroll as f32); // something else moved it
                        f.aim(w as f32, now);
                    }
                    let p = f.step(now, 0.0, max);
                    let s = if p >= 0.0 { (p + 0.5) as i32 } else { (p - 0.5) as i32 };
                    if s != ui.scroll {
                        ui.scroll = s;
                        RENDER_AGAIN.store(true, SeqCst);
                    }
                    if !f.settled() {
                        RENDER_AGAIN.store(true, SeqCst);
                    }
                } else {
                    let gap = w - ui.scroll;
                    if gap != 0 {
                        ui.scroll += if gap.abs() <= 2 { gap } else { gap / 2 + gap.signum() };
                        RENDER_AGAIN.store(true, SeqCst);
                    }
                }
            }
            if !RENDER_AGAIN.swap(false, SeqCst) {
                // Lifted past an end: spring back over a few frames.
                let settle = {
                    let mut ui = UI.lock();
                    let dragging = ui.drag.as_ref().is_some_and(|g| g.moved);
                    let max = ui.content_h.saturating_sub(ui.main_h).max(0);
                    if dragging {
                        false
                    } else if (ui.vel != 0.0 || ui.fling.is_some()) && (0..=max).contains(&ui.scroll) {
                        // Momentum on Android's fling curve: the speed at lift sets how
                        // far and how long; it eases out to a stop.
                        let now = crate::time::uptime_us();
                        if ui.vel != 0.0 {
                            ui.fling = Some((ui.scroll, crate::gesture::Fling::new(ui.vel * 1000.0, now)));
                            ui.vel = 0.0;
                        }
                        let (s0, f) = ui.fling.unwrap();
                        let (off, done) = f.offset(now);
                        ui.scroll = (s0 + off as i32).clamp(-(ui.main_h / 8), max + ui.main_h / 8);
                        if done {
                            ui.fling = None;
                        }
                        true
                    } else {
                        ui.vel = 0.0;
                        ui.fling = None;
                        let target = ui.scroll.clamp(0, max);
                        if ui.scroll != target {
                            let step = (target - ui.scroll) / 3;
                            ui.scroll += if step == 0 { target - ui.scroll } else { step };
                            true
                        } else {
                            false
                        }
                    }
                };
                if !settle {
                    break;
                }
            }
            {
                let mut g = DESK.lock();
                if let Some(d) = g.as_mut() {
                    slide(d);
                }
            }
            crate::sched::sleep_ms(16);
        }
        RENDERING.store(false, SeqCst);
        // Settled: one real draw, so taps hit what is shown.
        if UI.lock().drag.is_none() {
            let mut g = DESK.lock();
            if let Some(d) = g.as_mut() {
                redraw_main(d);
            }
        }
        // A movement that came in just as we stopped.
        if RENDER_AGAIN.load(SeqCst) {
            render_soon();
        }
    });
}

/// A finger lifted on `code`. Returns true if it was a tap (not a scroll).
pub(super) fn up(d: &mut Desk, slot: usize, code: u16) {
    // The fingers of a pinch lift: nothing is tapped; the last one ends it.
    if PINCHING.load(Relaxed) {
        if crate::gesture::fingers_down() == 0 {
            PINCHING.store(false, Relaxed);
            *PINCH.lock() = None;
            draw(d);
        }
        let _ = (slot, code);
        return;
    }
    if super::renameui::open() {
        if super::renameui::tap(code) {
            draw(d);
        }
        return;
    }
    if code == PANE_INSTALL {
        let sel = UI.lock().sel;
        if let Some(k) = sel {
            start_install(k);
            draw(d);
        }
        return;
    }
    // A file drag ends: dropped on the other side of the split, or nowhere.
    let fd = FDRAG.lock().take_if(|f| f.slot == slot);
    if let Some(mut f) = fd {
        ghost_clear(&mut f);
        let over = geo(d, false).other.is_some_and(|o| o.contains(f.at.0, f.at.1));
        if over {
            let copy = copy_on_drop();
            send_items_to_other(&f.ks, !copy);
        }
        return draw(d);
    }
    let mut ui = UI.lock();
    let dragged = ui.drag.as_ref().is_some_and(|g| g.slot == slot && g.moved);
    let stop = ui.drag.as_ref().is_some_and(|g| g.slot == slot && g.stop);
    // A finger that travelled (even below the scroll distance) is no tap either.
    let travelled = super::TAP_MOVED[slot & 15].load(Relaxed);
    let on_list = code < 1000 || code == MAIN_BG || (CHECK..CHECK + 1000).contains(&code) || (CARD..CARD + 100).contains(&code);
    let held = ui.drag.as_ref().filter(|g| g.slot == slot).map_or(0, |g| super::event_ms().saturating_sub(g.t0));
    let at = ui.drag.as_ref().filter(|g| g.slot == slot).map_or((0, 0), |g| (g.x0, g.y0));
    if ui.drag.as_ref().is_some_and(|g| g.slot == slot) {
        ui.drag = None;
    }
    if let Some(w) = WANT.lock().take() {
        ui.scroll = w;
    }
    if dragged {
        SCROLL_END.store(super::event_ms(), Relaxed);
    }
    if !dragged && on_list && (stop || travelled) {
        // It only stopped the folder moving, or wandered: nothing is picked.
        drop(ui);
        render_soon(); // spring back if it stopped past an end
        return;
    }
    if dragged {
        // A finger that stopped before lifting leaves no momentum.
        if super::event_ms().saturating_sub(ui.last.1).saturating_sub(crate::gesture::up_late_ms(slot)) > 80 {
            ui.vel = 0.0;
        } else {
            // The finger's speed from a fit over its last 100 ms (as Android does),
            // not the last two points: steadier flings.
            let vy = crate::gesture::velocity(slot).1;
            let max = crate::gesture::max_fling_px_s();
            ui.vel = if vy.abs() < crate::gesture::min_fling_px_s() { 0.0 } else { -vy.clamp(-max, max) / 1000.0 };
        }
        drop(ui);
        render_soon(); // momentum, and springs back if pulled past an end
        return;
    }
    if code == SIDE_BIN {
        drop(ui);
        return open_bin();
    }
    if in_bin() {
        match code {
            BACK | UP => {
                drop(ui);
                leave_bin();
                return draw(d);
            }
            BIN_RESTORE => {
                drop(ui);
                return bin_restore();
            }
            BIN_EMPTY => {
                drop(ui);
                return empty_bin();
            }
            REFRESH => {
                drop(ui);
                return background(|| {});
            }
            MAIN_BG => {
                ui.sel = None;
                drop(ui);
                return draw(d);
            }
            c if c < 1000 => {
                let k = c as usize;
                if held >= LONG_PRESS_MS {
                    drop(ui);
                    return open_menu(d, Some(k), at.0, at.1);
                }
                let n = BIN.lock().0.len();
                if !modified_click(&mut ui, k, n) {
                    ui.sel = if ui.sel == Some(k) { None } else { Some(k) };
                }
                drop(ui);
                return draw(d);
            }
            _ => {
                // Anywhere else (sidebar, path bar): off the bin page, then as usual.
                ui.sel = None;
                BIN_ON.store(false, Relaxed);
            }
        }
    }
    match code {
        OTHER_SIDE => {
            drop(ui);
            if let Some(k) = files::view().v.other.as_ref().map(|o| o.tab) {
                return tab_command("switch", k as usize);
            }
            return draw(d);
        }
        SPLIT_BTN => {
            drop(ui);
            return tab_command("split", 0);
        }
        TAB_NEW => {
            drop(ui);
            return tab_command("new", 0);
        }
        c if (TAB_CLOSE..TAB_CLOSE + 16).contains(&c) => {
            drop(ui);
            return tab_command("close", (c - TAB_CLOSE) as usize);
        }
        c if (TAB..TAB + 16).contains(&c) => {
            drop(ui);
            return tab_command("switch", (c - TAB) as usize);
        }
        BACK => {
            drop(ui);
            return background(|| {
                files::go_back();
            });
        }
        FWD => {
            drop(ui);
            return background(|| {
                files::go_forward();
            });
        }
        UP => {
            drop(ui);
            return background(files::go_up);
        }
        REFRESH => {
            drop(ui);
            return background(files::refresh);
        }
        VIEW_TOGGLE => {
            ui.list = !ui.list;
            ui.scroll = 0;
            ui.fling = None;
            drop(ui);
        }
        PANE_CLOSE => {
            SHOW_PANE.store(false, Relaxed);
            ui.sel = None;
            ui.preview = None;
            drop(ui);
        }
        SIDE_HOME | CRUMB => {
            drop(ui);
            return background(files::go_home);
        }
        c if (CHEV..CHEV + 50).contains(&c) => {
            drop(ui);
            return open_crumb_menu(d, (c - CHEV) as usize);
        }
        PATH_BAR => {
            drop(ui);
            if !editing_path() && !in_bin() {
                type_path();
            }
            return draw(d);
        }
        c if c > CRUMB && c < CRUMB + 100 => {
            drop(ui);
            return background(move || files::go_crumb((c - CRUMB - 1) as usize));
        }
        c if (SIDE..SIDE + 100).contains(&c) => {
            drop(ui);
            return background(move || {
                let k = (c - SIDE) as usize;
                if !files::go_location(k) {
                    let v = files::view();
                    let why = v.v.places.get(k).map_or("", |l| &l.locked);
                    notify("Files", if why.is_empty() { "Can't be opened" } else { why });
                }
            });
        }
        c if (CARD..CARD + 100).contains(&c) => {
            drop(ui);
            return background(move || {
                files::go_location((c - CARD) as usize);
            });
        }
        MAIN_BG if held >= LONG_PRESS_MS => {
            drop(ui);
            return open_menu(d, None, at.0, at.1);
        }
        MAIN_BG => {
            ui.sel = None;
            drop(ui);
        }
        c if (CHECK..CHECK + 1000).contains(&c) => {
            let k = (c - CHECK) as usize;
            let n = files::view().items.len();
            if k < n {
                NO_PANE.store(true, Relaxed);
                toggle_pick(&mut ui, k, n);
            }
            drop(ui);
        }
        c if (SORT_COL..SORT_COL + 4).contains(&c) => {
            use files::SortBy::*;
            ui.sel = None;
            ui.scroll = 0;
            ui.fling = None;
            drop(ui);
            let by = [Name, Date, Type, Size][(c - SORT_COL) as usize];
            return background(move || files::set_sort(by));
        }
        c if c < 1000 => {
            let k = c as usize;
            let v = files::view();
            let items = &v.items;
            if items.get(k).is_some() && held < LONG_PRESS_MS && modified_click(&mut ui, k, items.len()) {
                drop(ui);
                return draw(d);
            }
            match items.get(k) {
                Some(_) if held >= LONG_PRESS_MS => {
                    // Long press: Copy, Cut, Paste (and Add to Desktop for folders).
                    drop(ui);
                    return open_menu(d, Some(k), at.0, at.1);
                }
                Some(it) if it.dir => {
                    drop(ui);
                    return background(move || {
                        files::go_into(k);
                    });
                }
                Some(_) => {
                    ui.sel = if ui.sel == Some(k) { None } else { Some(k) };
                    drop(ui);
                }
                None => drop(ui),
            }
        }
        _ => drop(ui),
    }
    draw(d);
}

/// Shell: `files select N`, `files list`, `files grid`, `files copy N`, `files cut N`,
/// `files paste`, `files zoom N`: what it answers.
pub(super) fn shell(line: &str) -> String {
    let (word, arg) = line.split_once(' ').unwrap_or((line, ""));
    let v = files::view();
    let pick = |k: Option<usize>| {
        let mut ui = UI.lock();
        ui.sel = k;
        ui.preview = None;
        // Keep the selection when the folder is drawn next.
        ui.seen = v.v.folder;
    };
    match word {
        "copy" | "cut" => {
            pick(arg.parse().ok());
            copy_selected(word == "cut");
        }
        "paste" if v.v.paste => done(crate::host::ask(Op::Paste, &[])),
        "paste" => return String::from("no file on the clipboard"),
        "install" => {
            if let Ok(k) = arg.parse() {
                pick(Some(k));
                start_install(k);
            }
        }
        "select" => pick(if arg == "all" { Some(ALL) } else { arg.parse().ok() }),
        "list" => UI.lock().list = true,
        "grid" => UI.lock().list = false,
        "zoom" => {
            if let Ok(n) = arg.parse::<u32>() {
                ZOOM.store(n.clamp(ZOOM_MIN, ZOOM_MAX), Relaxed);
                redraw();
            }
            return format!("{}", zoom());
        }
        _ => {}
    }
    redraw();
    String::new()
}

/// Run `f` (which reads the disk) on its own thread, then redraw Files.
fn background(f: impl FnOnce() + Send + 'static) {
    crate::sched::spawn(move || {
        f();
        files_changed();
    });
}

/// What the main area shows; the cache is rebuilt when this changes.
fn cache_key(d: &Desk, m: Rect) -> String {
    let v = files::view();
    let (_, at, items, err) = v.parts();
    let ui = UI.lock();
    let bin = if in_bin() { BIN.lock().0.len() as isize } else { -1 };
    format!("{at:?}|{:?}|{}|{:?}|{}x{}|{}|{}|{}|{bin}|{:?}|{:?}", files::crumbs(), ui.list, ui.sel, m.w, m.h, items.len(), err.is_some(), d.bar, files::sort(), (ui.sel == Some(MULTI)).then(|| SET.lock().clone()))
}

/// Show the main area at `UI.scroll` by sliding the cached picture of the folder.
fn slide(d: &mut Desk) {
    let pane = !in_bin() && pane_for(UI.lock().sel, &files::view().items);
    let m = geo(d, pane).main;
    let key = cache_key(d, m);
    if UI.lock().cache.as_ref().is_none_or(|c| c.0 != key) {
        // Picture not ready (or folder too long to keep): draw directly.
        start_build();
        redraw_main(d);
        return;
    }
    let ui = UI.lock();
    let Some((_, cw, ch, px)) = ui.cache.as_ref() else { return };
    let (cw, ch) = (*cw, *ch);
    let scroll = ui.scroll;
    let max = (ui.content_h - m.h as i32).max(0);
    let was = framebuffer::with_console(|c| c.set_hidden(true)).unwrap_or(false);
    framebuffer::with_console(|c| {
        // Rows of the picture on screen: picture row = scroll + screen row.
        let first = scroll.max(0) as usize;
        let top_gap = (-scroll).max(0) as usize;
        let rows = (ch.saturating_sub(first)).min(m.h.saturating_sub(top_gap));
        if top_gap > 0 {
            c.fill_rect(m.x, m.y, m.w, top_gap.min(m.h), MAIN_BG_C);
        }
        if rows > 0 && cw == m.w {
            let y0 = m.y + top_gap;
            c.put_part(&px[first * cw..], cw, m.x, y0, m.x, y0, m.x + m.w, y0 + rows);
        }
        let shown = top_gap + rows;
        if shown < m.h {
            c.fill_rect(m.x, m.y + shown, m.w, m.h - shown, MAIN_BG_C);
        }
    });
    if max > 0 {
        let content_h = ui.content_h;
        let bar_h = ((m.h * m.h) as i32 / content_h).max(d.bar as i32) as usize;
        let by = m.y + ((m.h - bar_h) as i32 * scroll.clamp(0, max) / max) as usize;
        aa_round(m.x + m.w - d.bar / 6 - 4, by + 2, d.bar / 9, bar_h.saturating_sub(4), d.bar / 18, Color(0x5A, 0x60, 0x6E), MAIN_BG_C);
    }
    drop(ui);
    framebuffer::with_console(|c| {
        c.set_hidden(was);
        c.show_rect(m.x, m.y, m.w, m.h);
    });
}

/// Most screens of a folder kept as a picture (8 screens is about 45 MB); longer
/// folders scroll by drawing.
const CACHE_SCREENS: usize = 8;

/// The folder picture being built: key, width, screen height, pixels so far, total height.
static BUILDING: Mutex<Option<(String, usize, usize, Vec<u32>, usize)>> = Mutex::new(None);
static BUILDER: AtomicBool = AtomicBool::new(false);

/// Build the folder picture in the background, one screen per step, letting go of
/// the desktop between steps (so touch keeps flowing).
fn start_build() {
    if BUILDER.swap(true, SeqCst) {
        return;
    }
    crate::sched::spawn(|| {
        loop {
            crate::sched::sleep_ms(30);
            let more = {
                let mut g = DESK.lock();
                match g.as_mut() {
                    Some(d) if front() => build_step(d),
                    _ => false,
                }
            };
            if !more {
                break;
            }
        }
        BUILDER.store(false, SeqCst);
    });
}

/// One screen of the folder picture. Returns false when done (or not needed).
fn build_step(d: &mut Desk) -> bool {
    let v = files::view();
    let (locs, at, items, err) = v.parts();
    let pane = !in_bin() && pane_for(UI.lock().sel, items);
    let g = geo(d, pane);
    let m = g.main;
    let key = cache_key(d, m);
    if UI.lock().cache.as_ref().is_some_and(|c| c.0 == key) {
        return false;
    }
    let (content, main_h) = {
        let ui = UI.lock();
        (ui.content_h.max(m.h as i32) as usize, m.h)
    };
    if content <= main_h || content > main_h * CACHE_SCREENS {
        return false; // nothing to scroll, or too long to keep
    }
    let mut b = BUILDING.lock();
    if b.as_ref().is_none_or(|x| x.0 != key) {
        let mut px = Vec::new();
        if px.try_reserve_exact(content * m.w).is_err() {
            return false;
        }
        *b = Some((key.clone(), m.w, main_h, px, content));
    }
    let (_, w, sh, px, total) = b.as_mut().unwrap();
    let page = px.len() / (*w * *sh).max(1);
    // Draw that screen hidden, keep it, and put back what was on screen.
    let was = framebuffer::with_console(|c| c.set_hidden(true)).unwrap_or(false);
    let shown = framebuffer::with_console(|c| c.grab(m.x, m.y.saturating_sub(m.h), m.w, m.h * 3)).unwrap_or_default();
    let hits = d.app_hits.clone();
    let saved = {
        let mut ui = UI.lock();
        ui.caching = true;
        core::mem::replace(&mut ui.scroll, (page * m.h) as i32)
    };
    draw_main(d, &g, locs, at, items, err);
    let pic = framebuffer::with_console(|c| c.grab(m.x, m.y, m.w, m.h)).unwrap_or_default();
    {
        let mut ui = UI.lock();
        ui.caching = false;
        ui.scroll = saved;
    }
    d.app_hits = hits;
    let top = m.y.saturating_sub(m.h);
    framebuffer::with_console(|c| {
        c.put_part(&shown, m.w, m.x, top, m.x, top, m.x + m.w, top + m.h * 3);
        c.set_hidden(was);
    });
    let rows = (*total - page * m.h).min(m.h);
    px.extend_from_slice(&pic[..rows * m.w]);
    if px.len() >= *total * *w {
        let (k, w, _, px, total) = b.take().unwrap();
        UI.lock().cache = Some((k, w, total, px));
        return false;
    }
    true
}

// ---- Recycle Bin page, Delete, and the menu-bar commands ----

const SIDE_BIN: u16 = 1198;
const BIN_RESTORE: u16 = 1006;
const BIN_EMPTY: u16 = 1007;

static BIN_ON: AtomicBool = AtomicBool::new(false);
/// What the bin holds (newest first), or why it can't be read.
static BIN: Mutex<(Vec<BinItem>, Option<String>)> = Mutex::new((Vec::new(), None));
pub(super) fn in_bin() -> bool {
    BIN_ON.load(Relaxed)
}

fn leave_bin() {
    BIN_ON.store(false, Relaxed);
    UI.lock().sel = None;
}

/// Read the bin again (disk: never with the desktop held).
pub(super) fn load_bin() {
    *BIN.lock() = files::bin();
}

/// Open the Recycle Bin page (sidebar, Go menu, desktop icon).
pub(super) fn open_bin() {
    BIN_ON.store(true, Relaxed);
    {
        let mut ui = UI.lock();
        ui.sel = None;
        ui.scroll = 0;
        ui.fling = None;
        ui.preview = None;
    }
    background(|| {});
}

pub(super) fn has_selection() -> bool {
    let n = if in_bin() { BIN.lock().0.len() } else { files::view().items.len() };
    !chosen(n).is_empty()
}

pub(super) fn selected_folder() -> bool {
    !in_bin() && UI.lock().sel.and_then(|k| files::view().items.get(k).map(|i| i.dir)).unwrap_or(false)
}

/// A recycle-bin icon: lid, can with ribs, a blue dot when something is in it. (The
/// desktop's is in src/filesapp.rs.)
fn bin_icon(x: usize, y: usize, s: usize, full: bool, bg: Color) {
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

/// The sidebar's Recycle Bin row, below the drives.
fn draw_side_bin(d: &mut Desk, s: Rect, y: usize) {
    let (rh, pad, small) = (d.bar, d.bar / 4, d.small);
    if y + rh > s.y + s.h {
        return;
    }
    let on = in_bin();
    let r = Rect { x: s.x + pad / 2, y, w: s.w - pad, h: rh };
    let bg = if on { tint(SEL_BG) } else { SIDE_BG };
    if on {
        aa_round(r.x, r.y, r.w, r.h, rh / 5, tint(SEL_BG), SIDE_BG);
    }
    let isz = rh * 3 / 5;
    bin_icon(r.x + pad, r.y + (rh - isz) / 2, isz, files::view().v.bin, bg);
    text(r.x + pad * 2 + isz, r.y + (rh - small.val()) / 2, "Recycle Bin", colors::TEXT, small, on);
    d.app_hits.push((r, Target::Exp(SIDE_BIN)));
}

fn bin_item(b: &BinItem) -> Item {
    Item { name: b.name.clone(), dir: b.dir, size: b.size, first: 0, date: b.date, time: b.time }
}

/// The bin's list: name, where it came from, when it was deleted, size.
fn draw_bin(d: &mut Desk, m: Rect, scroll: i32, sel: Option<usize>) -> usize {
    let (items, err) = BIN.lock().clone();
    let small = d.small;
    if let Some(e) = err {
        text(m.x + d.bar / 2, m.y + d.bar / 2, &format!("Can't open the Recycle Bin: {e}"), colors::DIM, d.big, false);
        return d.bar;
    }
    if items.is_empty() {
        let t = "The Recycle Bin is empty.";
        let tw = framebuffer::text_width(t, d.big, false);
        text(m.x + (m.w.saturating_sub(tw)) / 2, m.y + m.h / 3, t, colors::DIM, d.big, false);
        return d.bar;
    }
    let rh = d.bar;
    let pad = d.bar / 3;
    let head = small.val() + pad;
    let top = m.y as i32 + head as i32 - scroll;
    let size_w = d.bar * 2;
    let date_w = d.bar * 4;
    let from_w = if m.w > d.bar * 14 { d.bar * 4 } else { 0 };
    let name_w = m.w.saturating_sub(size_w + date_w + from_w + 2 * pad);
    let xs = [m.x + pad, m.x + pad + name_w, m.x + pad + name_w + from_w, m.x + pad + name_w + from_w + date_w];
    let isz = rh * 3 / 5;
    for (k, b) in items.iter().enumerate() {
        let y = top + (k * rh) as i32;
        if y + (rh as i32) < m.y as i32 - rh as i32 || y > (m.y + m.h) as i32 {
            continue;
        }
        let y = y.max(0) as usize;
        let selected = is_sel(sel, k);
        let bg = if selected { tint(SEL_BG) } else if k % 2 == 1 { Color(0x13, 0x16, 0x1E) } else { MAIN_BG_C };
        if bg != MAIN_BG_C {
            aa_round(m.x + pad / 2, y, m.w - pad, rh, rh / 5, bg, MAIN_BG_C);
        }
        let it = bin_item(b);
        file_icon(d, xs[0], y + (rh - isz) / 2, isz, &it, bg);
        let ty = y + (rh - small.val()) / 2;
        text(xs[0] + isz + pad, ty, &fit(&b.name, small, name_w.saturating_sub(isz + pad * 2)), colors::TEXT, small, false);
        if from_w > 0 {
            let mut from = String::from("USB Stick");
            for f in &b.folder {
                from.push_str(" / ");
                from.push_str(f);
            }
            text(xs[1], ty, &fit(&from, small, from_w - pad), colors::DIM, small, false);
        }
        text(xs[2], ty, &fit(&it.when(), small, date_w - pad), colors::DIM, small, false);
        let s = files::size_text(b.size);
        let w = framebuffer::text_width(&s, small, false);
        text(xs[3] + size_w - w - pad, ty, &s, colors::DIM, small, false);
        if let Some(r) = clip(Rect { x: m.x, y, w: m.w, h: rh }, m) {
            d.app_hits.push((r, Target::Exp(ITEM + k as u16)));
        }
    }
    framebuffer::with_console(|c| {
        c.fill_rect(m.x, m.y, m.w, head, MAIN_BG_C);
        c.fill_rect(m.x + pad / 2, m.y + head - 1, m.w - pad, 1, LINE);
    });
    let hy = m.y + pad / 3;
    let hc = Color(0x7A, 0x82, 0x92);
    text(xs[0] + isz + pad, hy, "Name", hc, small, false);
    if from_w > 0 {
        text(xs[1], hy, "Original location", hc, small, false);
    }
    text(xs[2], hy, "Deleted", hc, small, false);
    let w = framebuffer::text_width("Size", small, false);
    text(xs[3] + size_w - w - pad, hy, "Size", hc, small, false);
    items.len() * rh + head + d.bar
}

/// The path bar on the bin page: its name, how much it holds, Restore and Empty Bin.
fn draw_bin_tool(d: &mut Desk, px: usize, by: usize, pw: usize, b: usize) {
    let small = d.small;
    let ty = by + (b - small.val()) / 2;
    let (items, _) = BIN.lock().clone();
    let total: u64 = items.iter().map(|i| i.size).sum();
    let mut x = px + d.bar / 3;
    text(x, ty, "Recycle Bin", colors::TEXT, small, true);
    x += framebuffer::text_width("Recycle Bin", small, true) + d.bar / 2;
    let note = format!("{} item{}, {}", items.len(), if items.len() == 1 { "" } else { "s" }, files::size_text(total));
    let restore = if UI.lock().sel.is_some() { "Restore" } else { "Restore All" };
    let bw = |t: &str| framebuffer::text_width(t, small, true) + d.bar;
    let (rw, ew) = (bw(restore), bw("Empty Bin"));
    let ex = px + pw - ew - b / 8;
    let rx = ex - rw - b / 6;
    if x + framebuffer::text_width(&note, small, false) < rx {
        text(x, ty, &note, colors::DIM, small, false);
    }
    if items.is_empty() {
        return;
    }
    let bh = b - b / 4;
    let byy = by + (b - bh) / 2;
    aa_round(rx, byy, rw, bh, bh / 3, accent(), Color(0x22, 0x26, 0x31));
    let tw = framebuffer::text_width(restore, small, true);
    text(rx + (rw - tw) / 2, ty, restore, colors::TEXT, small, true);
    d.app_hits.push((Rect { x: rx, y: by, w: rw, h: b }, Target::Exp(BIN_RESTORE)));
    aa_round(ex, byy, ew, bh, bh / 3, Color(0x3A, 0x1E, 0x22), Color(0x22, 0x26, 0x31));
    let tw = framebuffer::text_width("Empty Bin", small, true);
    text(ex + (ew - tw) / 2, ty, "Empty Bin", Color(0xFF, 0x69, 0x61), small, true);
    d.app_hits.push((Rect { x: ex, y: by, w: ew, h: b }, Target::Exp(BIN_EMPTY)));
}

/// Restore the selected bin items (all of them with nothing selected).
fn bin_restore() {
    let items = BIN.lock().0.clone();
    let ids: Vec<&str> = chosen(items.len()).iter().map(|&k| items[k].id.as_str()).collect();
    UI.lock().sel = None;
    done(files::send(Op::Restore, &[], &ids));
}

/// Delete the selection: to the bin, or for good (the desktop asks first). In the bin,
/// Delete always means for good.
fn delete_selected(forever: bool) {
    let r = if in_bin() {
        let items = BIN.lock().0.clone();
        let ids: Vec<&str> = chosen(items.len()).iter().map(|&k| items[k].id.as_str()).collect();
        if ids.is_empty() {
            return;
        }
        files::send(Op::Purge, &[], &ids).map(|_| 0)
    } else {
        let v = files::view();
        let ks = chosen(v.items.len());
        if ks.is_empty() {
            return;
        }
        v.with(if forever { Op::DeleteForGood } else { Op::Delete }, false, &ks)
    };
    // (Asked about, it stays selected until the answer.)
    if r == Ok(1) {
        UI.lock().sel = None;
    }
    done(r);
}

fn empty_bin() {
    // (It counts what is in there first.)
    crate::sched::spawn(|| done(crate::host::ask(Op::EmptyBin, &[])));
}

/// Deleting for good was agreed to.
pub(super) fn answered() {
    UI.lock().sel = None;
    redraw();
}

/// The preview pane is switched on (View > Show Preview Pane).
pub(super) fn pane_on() -> bool {
    SHOW_PANE.load(Relaxed)
}

/// A menu-bar or keyboard command (no locks held by the caller).
pub(super) fn menu_command(label: &str) {
    match label {
        "Edit Path" => edit_path(),
        "Next Tab" => tab_command("next", 0),
        "Previous Tab" => tab_command("prev", 0),
        // A file was just downloaded: it is picked.
        l if l.starts_with("Pick ") => {
            let v = files::view();
            let k = v.items.iter().position(|i| !i.dir && i.name.eq_ignore_ascii_case(&l[5..]));
            BIN_ON.store(false, Relaxed);
            {
                let mut ui = UI.lock();
                (ui.sel, ui.preview, ui.fling, ui.seen) = (k, None, None, v.v.folder);
            }
            redraw();
        }
        "Show Preview Pane" | "Hide Preview Pane" | "Preview Pane" => {
            SHOW_PANE.store(label != "Hide Preview Pane" && !(label == "Preview Pane" && pane_on()), Relaxed);
            {
                let mut ui = UI.lock();
                ui.preview = None;
                NO_PANE.store(false, Relaxed);
                drop(ui);
            }
            redraw();
        }
        "New Folder" => {
            if in_bin() {
                return;
            }
            done(crate::host::ask(Op::NewFolder, &[]));
        }
        "Open" => {
            let Some(k) = UI.lock().sel else { return };
            if in_bin() {
                return;
            }
            let v = files::view();
            if v.items.get(k).is_some_and(|i| i.dir) {
                background(move || {
                    files::go_into(k);
                });
            } else if k < v.items.len() {
                match v.one(Op::Open, k) {
                    // Nothing opens it: selected, with its preview beside the list.
                    Ok(0) => redraw(),
                    r => done(r),
                }
            }
        }
        "Copy" | "Cut" => copy_selected(label == "Cut"),
        "Paste" if !in_bin() => done(crate::host::ask(Op::Paste, &[])),
        "Add to Desktop" => {
            let v = files::view();
            if let Some(k) = UI.lock().sel.filter(|&k| !in_bin() && k < v.items.len()) {
                done(v.one(Op::ToDesktop, k));
            }
        }
        "Delete" | "Delete Permanently" => delete_selected(label == "Delete Permanently"),
        "Undo Delete" => done(crate::host::ask(Op::Undo, &[])),
        "Select All" => select_all(),
        "New Tab" => tab_command("new", 0),
        "Rename" | "Rename Many..." => {
            start_rename();
            redraw();
        }
        "Split View" => tab_command("split", 0),
        "Look for Drives Again" => background(files::refresh),
        "Copy to Other Side" | "Move to Other Side" => send_to_other(label.starts_with("Move")),
        "Close Tab" => tab_command("close", usize::MAX),
        "Icons" | "Details" => {
            UI.lock().list = label == "Details";
            redraw();
        }
        "Sort by Name" | "Sort by Date" | "Sort by Type" | "Sort by Size" => {
            use files::SortBy::*;
            {
                let mut ui = UI.lock();
                ui.sel = None;
                ui.scroll = 0;
                ui.fling = None;
            }
            let by = match label {
                "Sort by Name" => Name,
                "Sort by Date" => Date,
                "Sort by Type" => Type,
                _ => Size,
            };
            background(move || files::set_sort(by));
        }
        "Select None" => {
            UI.lock().sel = None;
            redraw();
        }
        "Invert Selection" => {
            let n = if in_bin() { BIN.lock().0.len() } else { files::view().items.len() };
            {
                let mut ui = UI.lock();
                let now = chosen_in(&ui, n);
                let ks: Vec<usize> = (0..n).filter(|k| !now.contains(k)).collect();
                NO_PANE.store(true, Relaxed);
                select_set(&mut ui, ks);
            }
            redraw();
        }
        "Refresh" => {
            if in_bin() {
                background(|| {});
            } else {
                background(files::refresh);
            }
        }
        "Back" => {
            if in_bin() {
                leave_bin();
                redraw();
            } else {
                background(|| {
                    files::go_back();
                });
            }
        }
        "Forward" => {
            leave_bin();
            background(|| {
                files::go_forward();
            });
        }
        "Up" => {
            leave_bin();
            background(files::go_up);
        }
        "This PC" => {
            leave_bin();
            background(files::go_home);
        }
        "USB Stick" => {
            leave_bin();
            background(|| {
                files::open_stick();
            });
        }
        "Recycle Bin" => open_bin(),
        _ => {}
    }
}

/// What the icon `code` does, or the whole name of a file or folder (tips.rs).
pub(super) fn tip(code: u16) -> Option<String> {
    Some(String::from(match code {
        BACK => "Back",
        FWD => "Forward",
        UP => "Up one folder",
        VIEW_TOGGLE if UI.lock().list => "Show as icons",
        VIEW_TOGGLE => "Show as a list",
        REFRESH => "Refresh",
        SPLIT_BTN => "Split view",
        PANE_CLOSE => "Close",
        TAB_NEW => "New tab",
        c if (TAB_CLOSE..TAB_CLOSE + 100).contains(&c) => "Close tab",
        c if (CHEV..PATH_BAR).contains(&c) => "Folders in here",
        c if c < BACK && !in_bin() => return files::view().items.get(c as usize).map(|i| i.name.clone()),
        _ => return None,
    }))
}

/// Can menu command `label` be used now?
pub(super) fn can(label: &str) -> bool {
    let v = files::view();
    match label {
        "Add to Desktop" => selected_folder(),
        "New Folder" => v.v.fixed.is_empty() && !in_bin(),
        "Back" => v.v.can[0] || in_bin(),
        "Forward" => v.v.can[1],
        "Up" => v.v.can[2],
        "Copy to Other Side" | "Move to Other Side" => v.v.split.is_some() && has_selection(),
        _ => has_selection(),
    }
}

/// The commands that can't always be used.
pub(super) const COMMANDS: [&str; 14] = ["Cut", "Copy", "Delete", "Delete Permanently", "Open", "Rename", "Rename Many...", "Add to Desktop", "New Folder", "Back", "Forward", "Up", "Copy to Other Side", "Move to Other Side"];

/// A key that isn't typed anywhere.
pub(super) fn key(key: Key) {
    match key {
        Key::Up | Key::Down | Key::Left | Key::Right | Key::Enter => arrow(key),
        // Backspace deletes the selection to the Recycle Bin (keyboards without a Delete
        // key, where Fn+Backspace may arrive as plain Backspace), with Shift for good.
        // Nothing selected: back one folder, as in Windows Explorer.
        Key::Backspace if has_selection() => {
            let forever = crate::xhci::MODS_HELD.load(Relaxed) & crate::xhci::MOD_SHIFT != 0;
            menu_command(if forever { "Delete Permanently" } else { "Delete" });
        }
        Key::Backspace => menu_command("Back"),
        Key::Escape if has_selection() => menu_command("Select None"),
        _ => {}
    }
}

/// How many are selected.
pub(super) fn selected() -> usize {
    chosen(if in_bin() { BIN.lock().0.len() } else { files::view().items.len() }).len()
}

/// How it is shown, for the next start of the program.
pub(super) fn kept() -> String {
    format!("{} {} {} {}", UI.lock().list as u8, zoom(), pane_on() as u8, in_bin() as u8)
}

pub(super) fn keep(t: &str) {
    let n: Vec<u32> = t.split(' ').filter_map(|n| n.parse().ok()).collect();
    if let [list, z, pane, bin] = n[..] {
        UI.lock().list = list != 0;
        ZOOM.store(z.clamp(ZOOM_MIN, ZOOM_MAX), Relaxed);
        SHOW_PANE.store(pane != 0, Relaxed);
        BIN_ON.store(bin != 0, Relaxed);
    }
}

/// The fingers turned out to be one of the desktop's own gestures: nothing is tapped.
pub(super) fn cancel() {
    if let Some(mut f) = FDRAG.lock().take() {
        ghost_clear(&mut f);
    }
    *PINCH.lock() = None;
    PINCHING.store(false, Relaxed);
    WANT.lock().take();
    let mut ui = UI.lock();
    if ui.drag.take().is_some() {
        ui.vel = 0.0;
        drop(ui);
        render_soon(); // spring back if it stopped past an end
    }
}
