//! Settings > Apps: the App Manager, laid out like Windows 11's "Installed apps"
//! (approved mockups A, B, C): every app, built in and installed, with search, sort,
//! filter, list or grid, a "..." menu on each (Open, Advanced options, Uninstall),
//! Select mode to uninstall several at once, and an Advanced options page per
//! program (permissions, firewall, storage with Reset, Terminate, Uninstall).
//!
//! Installed programs come from `crate::install` (their install records); the list
//! and the folder sizes are read on their own thread, never while drawing.

use super::*;
use crate::app_lists::{self as lists, Entry};
use crate::install::State;
use crate::codes::apppage::{SEARCH, SORT, FILTER, VIEW_LIST, VIEW_GRID, SELECT, REMOVE, CLEAR, K_DEL, K_SPACE, K_DONE, K_KEY, ROW, MORE, M_OPEN, M_ADV, M_REMOVE, M_BG, A_RULES, A_RESET, A_TERM, A_REMOVE, A_OPEN};
pub(super) use crate::codes::apppage::{INSTALL, SDRAG};

const K_CHARS: &str = "1234567890qwertyuiopasdfghjklzxcvbnm-.";

const RED: Color = Color(0xFF, 0x5A, 0x50);
const ORANGE: Color = Color(0xFF, 0x9F, 0x0A);
const LINE_C: Color = Color(0x30, 0x34, 0x40);
const BTN: Color = Color(0x3C, 0x40, 0x4E);
const TICKED_BG: Color = Color(0x28, 0x34, 0x50);
const MENU_BG: Color = Color(0x2C, 0x2F, 0x3C);
const DIM: Color = Color(0x96, 0x9C, 0xAA);

const SORTS: [&str; 3] = ["Name", "Size", "Date installed"];
const FILTERS: [&str; 3] = ["All apps", "Built in", "Installed programs"];

/// What the kernel keeps of the page: the search, the ticks, the open menu...
#[derive(Clone, Default)]
struct Ui {
    query: Field,
    typing: bool,
    sort: usize,
    filter: usize,
    grid: bool,
    select: bool,
    ticked: Vec<String>,
    /// The "..." menu open: entry key.
    menu: Option<String>,
}

fn ui() -> Ui {
    let u = lists::ui();
    let mut query = Field::default();
    query.set(&u.query.0);
    query.put(u.query.1, u.query.2);
    Ui { query, typing: u.typing, sort: u.sort, filter: u.filter, grid: u.grid, select: u.select, ticked: u.ticked, menu: u.menu }
}

static SHOWN: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(u32::MAX);

fn generation() -> u32 {
    crate::install::GENERATION.load(Ordering::Relaxed)
}

/// Settings' tick: the list changed (an install or uninstall).
pub(super) fn wants_redraw() -> bool {
    generation() != SHOWN.load(Ordering::Relaxed)
}

fn text(x: usize, y: usize, t: &str, fg: Color, bg: Color, size: RasterHeight, bold: bool) {
    framebuffer::with_console(|c| c.draw_text_sized(x, y, t, fg, bg, size, bold));
}

fn width(t: &str, size: RasterHeight, bold: bool) -> usize {
    framebuffer::text_width(t, size, bold)
}

fn size_text(b: u64) -> String {
    crate::files::size_text(b)
}

/// A rounded button with its label; returns its width.
#[allow(clippy::too_many_arguments)]
fn button(d: &mut Desk, x: usize, y: usize, h: usize, label: &str, bg: Color, under: Color, code: u16) -> usize {
    let w = width(label, d.small, true) + d.bar * 2 / 3;
    aa_round(x, y, w, h, h / 4, bg, under);
    text(x + d.bar / 3, y + (h - d.small.val()) / 2, label, colors::TEXT, bg, d.small, true);
    d.app_hits.push((Rect { x, y, w, h }, Target::Set(code)));
    w
}

/// The "..." button: three dots.
fn dots(d: &mut Desk, x: usize, y: usize, s: usize, on: bool, under: Color, code: u16) {
    let bg = if on { BTN } else { under };
    aa_round(x, y, s, s, s / 4, bg, under);
    let r = (s / 14).max(2);
    for k in 0..3 {
        let cx = x + s / 2 + k * r * 3 - r * 3;
        aa_round(cx - r, y + s / 2 - r, 2 * r, 2 * r, r, colors::TEXT, bg);
    }
    d.app_hits.push((Rect { x, y, w: s, h: s }, Target::Set(code)));
}

fn app_icon(e: &Entry, x: usize, y: usize, s: usize, under: Color, dim: bool) {
    let key = 5 << 27 | (under.0 as u64) << 16 | (under.1 as u64) << 8 | under.2 as u64;
    crate::icons::draw(e.icon, e.color, x, y, s, &|_| under, key, dim, false);
}

/// The Manage tab: every app with search, sort, filter and Select.
pub(super) fn manage(d: &mut Desk, x0: usize, cw: usize, y: usize, bottom: usize, bgc: Color) {
    installed(d, x0, cw, y, bottom, bgc);
}

/// An app in the page's list on the left.
pub(super) struct Item {
    pub name: String,
    pub sub: String,
    pub size: String,
    pub icon: usize,
    pub color: Color,
    pub program: bool,
    key: String,
}

/// Every app by name, for the list on the left.
pub(super) fn list() -> Vec<Item> {
    SHOWN.store(generation(), Ordering::Relaxed);
    lists::entries(false)
        .1
        .into_iter()
        .map(|e| {
            let program = e.prog.is_some();
            Item { key: e.key, sub: if program { e.sub } else { String::from("Built in") }, name: e.name, size: if program { size_text(e.size) } else { String::new() }, icon: e.icon, color: e.color, program }
        })
        .collect()
}

/// The buttons on the cards act on this app.
pub(super) fn set_picked(it: Option<&Item>) {
    tell_rows(Rows::App, it.map(|i| i.key.as_str()));
}

fn shortcuts(it: &Item) -> setpages::Card {
    let items = match entry_by_key(&it.key).and_then(|e| e.places) {
        Some((dock, desk)) => vec![
            setpages::It::Switch(String::from("In the dock"), dock, Target::Set(setpages::SHORTCUT)),
            setpages::It::Switch(String::from("On the desktop"), desk, Target::Set(setpages::SHORTCUT + 1)),
        ],
        None => vec![setpages::note("Opens from Settings only.")],
    };
    setpages::card("SHORTCUTS", Color(0xBF, 0x5A, 0xF2), items)
}

/// The cards of app `it` on tab `tab` (0 Details, 1 Permissions, 2 Storage).
pub(super) fn cards(it: &Item, tab: usize, permission: fn(&str, u8) -> setpages::It) -> Vec<setpages::Card> {
    use setpages::{button, card, kv, kvc, note, It, Look};
    use crate::privacy as pv;
    let Some(e) = entry_by_key(&it.key) else { return Vec::new() };
    let Some(p) = e.prog else {
        // Built in.
        let uses: Vec<u8> = (0..4).filter(|&dev| pv::apps(dev).iter().any(|a| a.app == e.name)).collect();
        return match tab {
            1 if uses.is_empty() => vec![card("PERMISSIONS", ORANGE, vec![note("It hasn't used the camera, microphone, internet or your files.")])],
            1 => uses.into_iter().map(|dev| card(&pv::DEVICES[dev as usize].to_ascii_uppercase(), IOS_BLUE, vec![permission(&e.name, dev)])).collect(),
            2 => vec![card("STORAGE", IOS_BLUE, vec![note("Part of Zarus OS itself: it takes no space of its own.")])],
            _ => vec![card("APP", IOS_BLUE, vec![kv("Name", e.name.clone()), kv("Made by", "Zarus OS"), kv("Kind", "Built in"), It::Buttons(vec![button("Open", Look::Blue, A_OPEN)])]), shortcuts(it), card("UNINSTALL", RED, vec![note("Built-in apps are part of the system and stay.")])],
        };
    };
    match tab {
        1 => {
            let rules = crate::firewall::rules().into_iter().filter(|r| r.app.eq_ignore_ascii_case(&p.exe)).count();
            vec![
                card("INTERNET", IOS_BLUE, vec![permission(&p.exe, pv::NETWORK)]),
                card("FILES", Color(0xBF, 0x5A, 0xF2), vec![permission(&p.exe, pv::FILES), note("Its own folder is always open to it.")]),
                card("CAMERA", Color(0x30, 0xD1, 0x58), vec![permission(&p.exe, pv::CAMERA)]),
                card("FIREWALL", ORANGE, vec![kv("Rules", format!("{rules}")), It::Buttons(vec![button("Open Firewall", Look::Plain, A_RULES)])]),
            ]
        }
        2 => {
                        let data = p.data_folder.as_ref().map_or(String::from("None"), |d| format!("\\{d}"));
            let mut v = vec![
                card("PROGRAM FILES", IOS_BLUE, vec![It::Big(size_text(p.bytes), format!("{} files", p.files)), kv("Folder", format!("\\{}", p.dir))]),
                card("SAVED DATA", ORANGE, vec![It::Big(size_text(p.data), String::new()), kv("Folder", data), kv("Registry keys", format!("{}", p.keys)), It::Buttons(vec![button("Reset", Look::Plain, A_RESET)])]),
            ];
            let left: Vec<It> = p.left.iter().map(|l| note(l)).collect();
            if !left.is_empty() {
                v.push(card("LEFT BY THE LAST UNINSTALL", RED, left));
            }
            v
        }
        _ => {
            let running = lists::running(&e.name);
            let mut about = vec![kv("Name", e.name.clone())];
            if let Some(v) = &p.version {
                about.push(kv("Version", v.clone()));
            }
            if let Some(m) = &p.publisher {
                about.push(kv("Made by", m.clone()));
            }
            about.push(kv("Installed", pv::when(e.when)));
            let mut open = Vec::new();
            if p.state == State::Ok {
                open.push(button("Open", Look::Blue, A_OPEN));
            }
            if running {
                open.push(button("End it", Look::Plain, A_TERM));
            }
            let mut now = vec![if running { kvc("Now", "Running", Color(0x30, 0xD1, 0x58)) } else { kvc("Now", "Not running", DIM) }, kv("Size", size_text(p.bytes + p.data))];
            if !open.is_empty() {
                now.push(It::Buttons(open));
            }
            vec![card("APP", IOS_BLUE, about), card("STATUS", Color(0x30, 0xD1, 0x58), now), shortcuts(it), card("UNINSTALL", RED, vec![note("Removes its files, settings and shortcuts."), It::Buttons(vec![button("Uninstall", Look::Red, A_REMOVE)])])]
        }
    }
}

fn installed(d: &mut Desk, x0: usize, cw: usize, mut y: usize, bottom: usize, bgc: Color) {
    let (big, small) = (d.big, d.small);
    let pad = d.bar / 2;
    let ui = ui();
    let (read, list) = lists::entries(true);
    let bh = small.val() + pad;
    // Search, sort, filter, view.
    let th = small.val() * 2 + 4;
    let vw = th;
    let sort_l = format!("Sort by: {}", SORTS[ui.sort]);
    let filt_l = format!("Filter by: {}", FILTERS[ui.filter]);
    let sw_ = width(&sort_l, small, false) + pad + small.val();
    let fw_ = width(&filt_l, small, false) + pad + small.val();
    let gap = pad / 3;
    // Beside the list of apps there's no room for everything on one line: the search
    // box gets its own.
    let rest = sw_ + fw_ + 2 * vw + 4 * gap;
    let two = cw < rest + d.bar * 4;
    let search_w = if two { cw } else { cw - rest };
    aa_round(x0, y, search_w, th, th / 5, CELL_BG, bgc);
    framebuffer::with_console(|c| c.fill_rect(x0 + th / 5, y + th - 2, search_w - 2 * (th / 5), 2, if ui.typing { accent() } else { Color(0x5A, 0x5E, 0x6C) }));
    let (tx, ty, room) = (x0 + pad / 2, y + (th - small.val()) / 2, search_w.saturating_sub(th * 2));
    if ui.query.is_empty() && !ui.typing {
        text(tx, ty, &super::explorer_fit("Search apps", small, room), DIM, CELL_BG, small, false);
    } else {
        let look = fieldui::Look { size: small, fg: colors::TEXT, bg: Some(CELL_BG), caret: ui.typing.then_some((y + th / 5, th * 3 / 5, 2, accent())) };
        framebuffer::with_console(|c| fieldui::draw(c, (tx, ty), room, &ui.query, false, &look));
    }
    d.app_hits.push((Rect { x: x0, y, w: search_w.saturating_sub(th), h: th }, Target::Set(SEARCH)));
    if !ui.query.is_empty() {
        let cx = x0 + search_w - th;
        text(cx + (th - width("x", small, true)) / 2, y + (th - small.val()) / 2, "x", DIM, CELL_BG, small, true);
        d.app_hits.push((Rect { x: cx, y, w: th, h: th }, Target::Set(CLEAR)));
    } else {
        // A magnifier.
        let (mx, my, r) = (x0 + search_w - th / 2 - 2, y + th / 2 - 2, th / 6);
        aa_round(mx - r, my - r, 2 * r, 2 * r, r, DIM, CELL_BG);
        aa_round(mx - r + 2, my - r + 2, 2 * r - 4, 2 * r - 4, r - 2, CELL_BG, DIM);
        framebuffer::with_console(|c| {
            for i in 0..r {
                c.fill_rect(mx + r * 2 / 3 + i, my + r * 2 / 3 + i, 3, 3, DIM);
            }
        });
    }
    let mut bx = x0 + search_w + gap;
    if two {
        y += th + pad / 2;
        bx = x0;
    }
    for (label, code, w) in [(sort_l.as_str(), SORT, sw_), (filt_l.as_str(), FILTER, fw_)] {
        aa_round(bx, y, w, th, th / 5, CELL_BG, bgc);
        text(bx + pad / 2, y + (th - small.val()) / 2, label, colors::TEXT, CELL_BG, small, false);
        chev(bx + w - pad / 2 - small.val(), y + (th - small.val()) / 2, small.val(), false, DIM);
        d.app_hits.push((Rect { x: bx, y, w, h: th }, Target::Set(code)));
        bx += w + gap;
    }
    for (k, code) in [VIEW_LIST, VIEW_GRID].iter().enumerate() {
        let on = (k == 1) == ui.grid;
        let vx = x0 + cw - vw * (2 - k) - gap * (1 - k);
        let bg = if on { BTN } else { CELL_BG };
        aa_round(vx, y, vw, th, th / 5, bg, bgc);
        let s = vw / 2;
        let (ix, iy) = (vx + (vw - s) / 2, y + (th - s) / 2);
        framebuffer::with_console(|c| {
            if k == 0 {
                for r in 0..3 {
                    c.fill_rect(ix, iy + r * s / 3 + s / 12, s, (s / 8).max(2), colors::TEXT);
                }
            } else {
                for a in 0..2 {
                    for b in 0..2 {
                        c.fill_rect(ix + a * (s / 2 + 1), iy + b * (s / 2 + 1), s / 2 - 1, s / 2 - 1, colors::TEXT);
                    }
                }
            }
        });
        d.app_hits.push((Rect { x: vx, y, w: vw, h: th }, Target::Set(*code)));
    }
    y += th + pad / 2;
    // "N apps found", scrolling, Select / Done.
    let found = if !read { String::from("Reading the list...") } else { format!("{} app{} found", list.len(), if list.len() == 1 { "" } else { "s" }) };
    text(x0, y + (bh - small.val()) / 2, &found, DIM, bgc, small, false);
    let sel_l = if ui.select { "Done" } else { "Select" };
    let sw2 = width(sel_l, small, true) + d.bar * 2 / 3;
    button(d, x0 + cw - sw2, y, bh, sel_l, if ui.select { accent() } else { CELL_BG }, bgc, SELECT);
    let arrows_x = x0 + cw - sw2 - pad / 2 - 2 * (bh + gap);
    let arrows_y = y;
    y += bh + pad / 2;
    // Select mode: the bar at the bottom.
    let bar_h = if ui.select { bh + pad } else { 0 };
    let list_bottom = bottom.saturating_sub(if ui.select { bar_h + pad / 2 } else { 0 });
    // The list or grid, from the scroll position.
    let rh = big.val() + small.val() + pad;
    let cols = if ui.grid { 3 } else { 1 };
    let gisz = big.val() * 2;
    let ch = if ui.grid { pad + gisz + pad / 3 + big.val() + small.val() + 6 } else { rh };
    let step = if ui.grid { ch + gap } else { rh };
    let _ = (arrows_x, arrows_y, LINE_C);
    // The list scrolls like every list (scrolllist.rs): drag it, flick it, the thin
    // bar at the right, or the wheel.
    let sh = super::super::scrolllist::layout(d, super::super::scrolllist::APPS, x0, y, cw, list_bottom.saturating_sub(y), list.len(), step, cols, bgc);
    let cw = sh.w;
    let shown: Vec<&Entry> = list.iter().skip(sh.first).take(sh.count).collect();
    // Rows move by pixels: the first one starts a little above the list's top.
    let list_top = y;
    let y = y - sh.frac;
    tell_rows(Rows::Apps, shown.iter().map(|e| e.key.as_str()).collect::<Vec<_>>());
    let mut menu_at: Option<(Rect, bool)> = None;
    if shown.is_empty() && read {
        text(x0, list_top + pad, if ui.query.is_empty() { "No apps here" } else { "No apps match the search" }, DIM, bgc, small, false);
    }
    if !ui.grid && !shown.is_empty() {
        aa_round(x0, y, cw, rh * shown.len(), d.bar / 4, CELL_BG, bgc);
    }
    let cell_w = (cw - gap * (cols - 1)) / cols;
    for (k, e) in shown.iter().enumerate() {
        let program = e.prog.is_some();
        let on = program && ui.ticked.iter().any(|n| n.eq_ignore_ascii_case(&e.name));
        let r = if ui.grid { Rect { x: x0 + (k % cols) * (cell_w + gap), y: y + (k / cols) * step, w: cell_w, h: ch } } else { Rect { x: x0, y: y + k * rh, w: cw, h: rh } };
        let card = if on { TICKED_BG } else { CELL_BG };
        if ui.grid {
            aa_round(r.x, r.y, r.w, r.h, d.bar / 4, card, bgc);
        } else {
            if on {
                framebuffer::with_console(|c| c.fill_rect(r.x + 2, r.y + 1, r.w - 4, r.h - 2, TICKED_BG));
            }
            if k > 0 {
                framebuffer::with_console(|c| c.fill_rect(r.x + d.bar * 3 / 2, r.y, r.w - d.bar * 3 / 2 - pad / 2, 1, LINE_C));
            }
        }
        let tick = small.val() + 6;
        // Select mode: a tick circle on programs (built-in apps can't be picked).
        if ui.select && program {
            let (tx, ty) = if ui.grid { (r.x + r.w - pad / 2 - tick, r.y + pad / 2) } else { (r.x + pad / 2, r.y + (r.h - tick) / 2) };
            if on {
                aa_round(tx, ty, tick, tick, tick / 2, accent(), card);
                tick_mark(tx, ty, tick, colors::TEXT);
            } else {
                aa_round(tx, ty, tick, tick, tick / 2, Color(0x6E, 0x72, 0x80), card);
                aa_round(tx + 2, ty + 2, tick - 4, tick - 4, (tick - 4) / 2, card, Color(0x6E, 0x72, 0x80));
            }
        }
        let isz = if ui.grid { gisz } else { r.h - pad * 4 / 5 };
        let icx = if ui.grid || !ui.select { r.x + pad / 2 } else { r.x + pad + tick };
        let icy = if ui.grid { r.y + pad / 2 } else { r.y + (r.h - isz) / 2 };
        app_icon(e, icx, icy, isz, card, e.sub == "Uninstalling...");
        let ds = small.val() + pad / 2;
        let dx = r.x + r.w - pad / 2 - ds;
        let dy = if ui.grid { r.y + pad / 2 } else { r.y + (r.h - ds) / 2 };
        if !ui.select {
            let open_menu = ui.menu.as_deref() == Some(e.key.as_str());
            dots(d, dx, dy, ds, open_menu, card, MORE + k as u16);
            if open_menu {
                menu_at = Some((Rect { x: dx, y: dy, w: ds, h: ds }, program));
            }
        }
        let size = if program { size_text(e.size) } else { String::new() };
        let szw = if size.is_empty() { 0 } else { width(&size, small, false) };
        let (nx, ny, room) = if ui.grid {
            (r.x + pad / 2, r.y + pad / 2 + isz + pad / 3, r.w - pad)
        } else {
            let nx = icx + isz + pad / 2;
            (nx, r.y + (r.h - big.val() - small.val() - 3) / 2, dx.saturating_sub(szw + pad).saturating_sub(nx + pad / 2))
        };
        let name = super::explorer_fit(&e.name, big, room);
        let sub = super::explorer_fit(&e.sub, small, if ui.grid { room.saturating_sub(szw + pad / 2) } else { room });
        let sub_c = if e.prog.as_ref().is_some_and(|p| p.state != State::Ok) || e.sub == "Uninstalling..." { ORANGE } else { DIM };
        text(nx, ny, &name, colors::TEXT, card, big, false);
        text(nx, ny + big.val() + 3, &sub, sub_c, card, small, false);
        if !size.is_empty() {
            let (sx, sy) = if ui.grid { (r.x + r.w - pad / 2 - szw, ny + big.val() + 3) } else { (dx - pad / 2 - szw, r.y + (r.h - small.val()) / 2) };
            text(sx, sy, &size, DIM, card, small, false);
        }
        d.app_hits.push((r, Target::Set(ROW + k as u16)));
    }
    super::super::scrolllist::end(d);
    // Select mode: what's picked, and Uninstall.
    if ui.select {
        let by = bottom - bar_h;
        aa_round(x0, by, cw, bar_h, d.bar / 4, MENU_BG, bgc);
        let ticked = lists::ticked();
        let (picked, total) = (ticked.0, ticked.1);
        let t = if picked == 0 { String::from("Tick the programs to uninstall") } else { format!("{} selected  -  {}", picked, size_text(total)) };
        text(x0 + pad, by + (bar_h - small.val()) / 2, &t, colors::TEXT, MENU_BG, small, true);
        let note = "Built-in apps can't be selected";
        let nx = x0 + pad * 2 + width(&t, small, true);
        let rl = if picked == 0 { String::from("Uninstall") } else { format!("Uninstall {}", picked) };
        let rw = width(&rl, small, true) + d.bar * 2 / 3;
        if nx + width(note, small, false) + rw + pad * 2 < x0 + cw {
            text(nx, by + (bar_h - small.val()) / 2, note, DIM, MENU_BG, small, false);
        }
        button(d, x0 + cw - pad / 2 - rw, by + (bar_h - bh) / 2, bh, &rl, if picked == 0 { BTN } else { RED }, MENU_BG, REMOVE);
    }
    // The "..." menu, over everything; it takes the taps first.
    if let Some((at, program)) = menu_at {
        let items = [("Open", M_OPEN, true), ("Advanced options", M_ADV, program), ("Uninstall", M_REMOVE, program)];
        let ih = small.val() + pad * 3 / 4;
        let mw = items.iter().map(|i| width(i.0, small, false)).max().unwrap_or(0) + d.bar * 2;
        let mh = ih * items.len() + pad / 2;
        let mx = (at.x + at.w).saturating_sub(mw);
        let my = if at.y + at.h + mh + pad / 4 < bottom { at.y + at.h + pad / 4 } else { at.y.saturating_sub(mh + pad / 4) };
        aa_round(mx + 4, my + 6, mw, mh, d.bar / 4, Color(0x08, 0x09, 0x0E), bgc);
        aa_round(mx, my, mw, mh, d.bar / 4, MENU_BG, bgc);
        let mut hits = Vec::new();
        for (k, (t, code, ok)) in items.iter().enumerate() {
            let iy = my + pad / 4 + k * ih;
            if k == 2 {
                framebuffer::with_console(|c| c.fill_rect(mx + pad / 2, iy, mw - pad, 1, LINE_C));
            }
            text(mx + pad * 2 / 3, iy + (ih - small.val()) / 2, t, if *ok { colors::TEXT } else { Color(0x6E, 0x72, 0x80) }, MENU_BG, small, false);
            if *ok {
                hits.push((Rect { x: mx, y: iy, w: mw, h: ih }, Target::Set(*code)));
            }
        }
        // Anywhere else on the page closes it.
        hits.push((Rect { x: x0.saturating_sub(pad), y: 0, w: cw + 2 * pad, h: bottom + pad }, Target::Set(M_BG)));
        for (n, h) in hits.into_iter().enumerate() {
            d.app_hits.insert(n, h);
        }
    }
    // Typing in the search box by touch: on-screen keys over the bottom of the page.
    if ui.typing && !crate::more::physical_keyboard() {
        search_keys(d, x0, cw, bottom, bgc);
    }
}

/// The search box's keys: four rows of letters and numbers, then space, delete and
/// Done. Their touch areas go first.
fn search_keys(d: &mut Desk, x0: usize, cw: usize, bottom: usize, bgc: Color) {
    let small = d.small;
    let gap = (d.bar / 10).max(3);
    let kh = d.bar * 4 / 5;
    let pad = d.bar / 3;
    let ph = pad * 2 + 5 * kh + 4 * gap;
    let py = bottom.saturating_sub(ph);
    aa_round(x0, py, cw, ph, d.bar / 4, MENU_BG, bgc);
    let mut hits = Vec::new();
    let kw = (cw - 2 * pad - 9 * gap) / 10;
    let mut y = py + pad;
    for row in ["1234567890", "qwertyuiop", "asdfghjkl", "zxcvbnm-."] {
        let n = row.chars().count();
        let rx = x0 + (cw - (n * kw + (n - 1) * gap)) / 2;
        for (k, ch) in row.chars().enumerate() {
            let kx = rx + k * (kw + gap);
            aa_round(kx, y, kw, kh, kh / 5, BTN, MENU_BG);
            let t = String::from(ch);
            let tw = width(&t, small, false);
            text(kx + (kw - tw) / 2, y + (kh - small.val()) / 2, &t, colors::TEXT, BTN, small, false);
            hits.push((Rect { x: kx, y, w: kw, h: kh }, Target::Set(K_KEY + K_CHARS.find(ch).unwrap_or(0) as u16)));
        }
        y += kh + gap;
    }
    let w3 = (cw - 2 * pad - 2 * gap) / 3;
    for (k, (t, code, bg)) in [("space", K_SPACE, BTN), ("delete", K_DEL, BTN), ("Done", K_DONE, accent())].into_iter().enumerate() {
        let kx = x0 + pad + k * (w3 + gap);
        aa_round(kx, y, w3, kh, kh / 5, bg, MENU_BG);
        let tw = width(t, small, true);
        text(kx + (w3 - tw) / 2, y + (kh - small.val()) / 2, t, colors::TEXT, bg, small, true);
        hits.push((Rect { x: kx, y, w: w3, h: kh }, Target::Set(code)));
    }
    // The panel itself swallows taps between its keys, and the list scrolls only
    // above it.
    hits.push((Rect { x: x0, y: py, w: cw, h: ph }, Target::Set(SDRAG)));
    for (r, t) in d.app_hits.iter_mut() {
        if matches!(t, Target::Scroll(_)) && r.y + r.h > py {
            r.h = py.saturating_sub(r.y);
        }
    }
    for (n, h) in hits.into_iter().enumerate() {
        d.app_hits.insert(n, h);
    }
}

/// The entry with key `key` (built in or installed).
fn entry_by_key(key: &str) -> Option<Entry> {
    lists::entries(false).1.into_iter().find(|e| e.key == key)
}

/// A small chevron (down, or up when `up`), centred in a box of size `s` at (x, y).
fn chev(x: usize, y: usize, s: usize, up: bool, c: Color) {
    let half = (s / 4).max(3);
    let cx = x + s / 2;
    let cy = y + s / 2 - half / 2;
    framebuffer::with_console(|f| {
        for i in 0..=half {
            let yy = if up { cy + half - i } else { cy + i };
            f.fill_rect(cx - half + i - 1, yy, 3, 2, c);
            f.fill_rect(cx + half - i - 1, yy, 3, 2, c);
        }
    });
}

/// A tick mark in a box of size `s` at (x, y).
fn tick_mark(x: usize, y: usize, s: usize, c: Color) {
    let u = (s / 8).max(1);
    framebuffer::with_console(|f| {
        for i in 0..(2 * u + 1) {
            f.fill_rect(x + s / 4 + i, y + s / 2 + i - u, 2, 3, c);
        }
        for i in 0..(4 * u + 1) {
            f.fill_rect(x + s / 4 + 2 * u + i, y + s / 2 + u - i, 2, 3, c);
        }
    });
}

/// What the icon `code` does (tips.rs).
pub(super) fn tip(code: u16) -> Option<&'static str> {
    Some(match code {
        CLEAR => "Clear the search",
        VIEW_LIST => "Show as a list",
        VIEW_GRID => "Show as tiles",
        c if (MORE..M_OPEN).contains(&c) => "More",
        _ => return None,
    })
}
