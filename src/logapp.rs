//! System Log (Control Panel): what Zarus OS's drivers, network and programs report
//! (syslog.rs), newest first. Chips choose which, a tap shows a line in full, and the
//! list can be copied, saved as a text file or cleared.

use super::*;
use crate::syslog::{self, Area, Line};

pub(super) const TILE: usize = 12;

// Hit codes (`Target::Log`): chips 0.., buttons, rows from ROW on.
const COPY: u16 = 20;
const SAVE: u16 = 21;
const CLEAR: u16 = 22;
const CLOSE: u16 = 23;
const ROW: u16 = 100;
const CHIPS: [&str; 5] = ["All", "Warnings", "System", "Network", "Programs"];

/// The list on show. Kept, because it is drawn again for every scroll frame and
/// copying thousands of lines each time would be slow.
struct Shown {
    chip: u16,
    lines: Vec<Line>,
    /// Newest line of the log when `lines` was read.
    newest: u64,
    /// The line shown in full below the list.
    open: Option<Line>,
    /// The list is scrolled: it stays as it is while new lines come.
    scrolled: bool,
}
static SHOWN: Mutex<Shown> = Mutex::new(Shown { chip: 0, lines: Vec::new(), newest: 0, open: None, scrolled: false });

fn wanted(chip: u16, l: &Line) -> bool {
    match chip {
        1 => l.warning,
        2 => l.area == Area::System,
        3 => l.area == Area::Network,
        4 => l.area == Area::Programs,
        _ => true,
    }
}

fn read(s: &mut Shown) {
    s.newest = syslog::newest();
    let chip = s.chip;
    s.lines = syslog::lines(|l| wanted(chip, l));
    s.lines.reverse();
}

/// New lines came and the list is at its top: show them (every second at most).
pub(super) fn tick(d: &mut Desk) {
    let due = {
        let s = SHOWN.lock();
        !s.scrolled && s.newest != syslog::newest()
    };
    if due {
        draw(d);
    }
}

pub(super) fn draw(d: &mut Desk) {
    let was = framebuffer::with_console(|c| c.set_hidden(true)).unwrap_or(false);
    clear_content(d);
    d.app_hits.retain(|(_, t)| !matches!(t, Target::Log(_) | Target::Scroll(_)));
    draw_inner(d);
    let a = d.win;
    framebuffer::with_console(|c| {
        c.set_hidden(was);
        c.show_rect(a.x, a.y, a.w, a.h);
    });
}

fn text(x: usize, y: usize, t: &str, fg: Color, bg: Color, size: RasterHeight, bold: bool) {
    framebuffer::with_console(|c| c.draw_text_sized(x, y, t, fg, bg, size, bold));
}

/// Cut into lines that fit `w` pixels, at spaces where there are some.
fn wrap(t: &str, w: usize, size: RasterHeight, most: usize) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut line = String::new();
    for word in t.split_inclusive(' ') {
        if !line.is_empty() && framebuffer::text_width(&format!("{line}{}", word.trim_end()), size, false) > w {
            out.push(core::mem::take(&mut line));
        }
        for ch in word.chars() {
            if framebuffer::text_width(&line, size, false) + size.val() > w {
                out.push(core::mem::take(&mut line));
            }
            line.push(ch);
        }
    }
    out.push(line);
    if out.len() > most {
        out.truncate(most);
        out[most - 1].push_str("...");
    }
    out
}

fn draw_inner(d: &mut Desk) {
    let mut s = SHOWN.lock();
    if !s.scrolled && s.newest != syslog::newest() || s.lines.is_empty() {
        read(&mut s);
    }
    let bgc = framebuffer::with_console(|c| c.background()).unwrap_or(colors::BACKGROUND);
    let (a, small) = (d.win, d.small);
    let pad = d.bar / 2;
    let (x0, cw) = (a.x + pad, a.w.saturating_sub(2 * pad));
    let down = |d: &Desk, t: u16| d.pressed.iter().any(|p| *p == Some(Target::Log(t)));

    // Chips on the left, buttons on the right (under them in a narrow window).
    let ph = small.val() + d.bar / 2;
    let mut y = a.y + pad;
    let mut x = x0;
    for (k, name) in CHIPS.iter().enumerate() {
        let w = framebuffer::text_width(name, small, true) + ph;
        let on = s.chip == k as u16;
        let fill = if on { accent() } else if down(d, k as u16) { PRESSED } else { IOS_FILL };
        aa_round(x, y, w, ph, ph / 2, fill, bgc);
        text(x + ph / 2, y + (ph - small.val()) / 2, name, colors::TEXT, fill, small, true);
        d.app_hits.push((Rect { x, y: a.y, w, h: ph + 2 * pad }, Target::Log(k as u16)));
        x += w + pad / 2;
    }
    let buttons = [("Copy", COPY), ("Save", SAVE), ("Clear", CLEAR)];
    let widths = buttons.map(|(n, _)| framebuffer::text_width(n, small, true) + ph);
    let all: usize = widths.iter().sum::<usize>() + pad;
    if x + all > x0 + cw {
        y += ph + pad / 2;
    }
    let mut x = x0 + cw - all.min(cw);
    for ((name, code), w) in buttons.into_iter().zip(widths) {
        let fill = if down(d, code) { PRESSED } else { CELL_BG };
        aa_round(x, y, w, ph, ph / 3, fill, bgc);
        text(x + ph / 2, y + (ph - small.val()) / 2, name, if code == CLEAR { IOS_RED } else { colors::ACCENT }, fill, small, true);
        d.app_hits.push((Rect { x, y: y - pad / 4, w, h: ph + pad / 2 }, Target::Log(code)));
        x += w + pad / 2;
    }
    y += ph + pad;

    // The open line in full, at the bottom.
    let mut bottom = a.y + a.h - pad;
    let lh = small.val() * 4 / 3;
    let today = crate::time::seconds_today();
    if let Some(l) = s.open.clone() {
        let rows = wrap(&l.text, cw.saturating_sub(2 * pad), small, 8);
        let h = (rows.len() + 1) * lh + pad * 2;
        let top = bottom.saturating_sub(h);
        aa_round(x0, top, cw, h, d.bar / 3, CELL_BG, bgc);
        let head = format!("{}   {}{}", syslog::clock_text(l.ms, today), l.area.name(), if l.warning { "   Warning" } else { "" });
        text(x0 + pad, top + pad, &head, if l.warning { colors::WARN } else { colors::DIM }, CELL_BG, small, true);
        for (k, r) in rows.iter().enumerate() {
            text(x0 + pad, top + pad + (k + 1) * lh, r, colors::TEXT, CELL_BG, small, false);
        }
        let cx = framebuffer::text_width("Close", small, true);
        text(x0 + cw - pad - cx, top + pad, "Close", colors::ACCENT, CELL_BG, small, true);
        d.app_hits.push((Rect { x: x0, y: top, w: cw, h }, Target::Log(CLOSE)));
        bottom = top.saturating_sub(pad);
    }

    if s.lines.is_empty() {
        let t = if s.chip == 1 { "No warnings." } else { "Nothing here yet." };
        let tw = framebuffer::text_width(t, small, false);
        text(a.x + a.w.saturating_sub(tw) / 2, y + (bottom.saturating_sub(y)) / 2, t, colors::DIM, bgc, small, false);
        return;
    }
    let rh = (small.val() + d.bar / 2).max(d.bar * 3 / 4);
    let room = bottom.saturating_sub(y);
    let sh = scrolllist::layout(d, scrolllist::LOG, x0, y, cw, room, s.lines.len(), rh, 1, bgc);
    s.scrolled = sh.first > 0 || sh.frac > 0;
    let from = sh.first.min(s.lines.len());
    let rows = &s.lines[from..s.lines.len().min(from + sh.count)];
    let ry0 = y - sh.frac;
    aa_round(x0, ry0, sh.w, rh * rows.len(), d.bar / 3, CELL_BG, bgc);
    let time_w = framebuffer::text_width("00:00:00", small, false) + pad;
    let area_w = framebuffer::text_width("Programs", small, false) + pad;
    let open = s.open.as_ref().map(|l| l.id);
    for (k, l) in rows.iter().enumerate() {
        let ry = ry0 + k * rh;
        let code = ROW + k as u16;
        let bg = if open == Some(l.id) || down(d, code) { tint(Color(0x2C, 0x44, 0x70)) } else { CELL_BG };
        if bg != CELL_BG {
            framebuffer::with_console(|c| c.fill_rect(x0, ry + 1, sh.w, rh - 1, bg));
        }
        if k > 0 {
            framebuffer::with_console(|c| c.fill_rect(x0 + pad, ry, sh.w - pad, 1, Color(0x33, 0x37, 0x42)));
        }
        let ty = ry + (rh - small.val()) / 2;
        let mut x = x0 + pad;
        if l.warning {
            framebuffer::with_console(|c| c.fill_rect(x0 + pad / 3, ry + rh / 4, (pad / 6).max(3), rh / 2, colors::WARN));
        }
        text(x, ty, &syslog::clock_text(l.ms, today), colors::DIM, bg, small, false);
        x += time_w;
        text(x, ty, l.area.name(), colors::DIM, bg, small, false);
        x += area_w;
        let t = explorer_fit(l.text.trim_start(), small, (x0 + sh.w).saturating_sub(x + pad));
        text(x, ty, &t, if l.warning { colors::WARN } else { colors::TEXT }, bg, small, false);
        d.app_hits.push((Rect { x: x0, y: ry, w: sh.w, h: rh }, Target::Log(code)));
    }
    *TOP.lock() = from;
    scrolllist::end(d);
}

/// Index of the first row drawn (rows' hit codes count from it).
static TOP: Mutex<usize> = Mutex::new(0);

pub(super) fn tap(d: &mut Desk, code: u16) {
    match code {
        COPY => {
            let mut l = SHOWN.lock().lines.clone();
            l.reverse();
            crate::clipboard::set_text(&syslog::text(&l));
            say("System Log", format!("{} lines copied.", l.len()));
        }
        SAVE => {
            let mut l = SHOWN.lock().lines.clone();
            l.reverse();
            // Writing takes a while: not while the desktop is held.
            crate::sched::spawn(move || match save(&syslog::text(&l)) {
                Ok(p) => {
                    crate::files::refresh_here();
                    notify(Some(TILE), "System Log", &format!("Saved as {p}"));
                }
                Err(e) => notify(Some(TILE), "System Log", &format!("Couldn't save: {e}")),
            });
        }
        CLEAR => {
            syslog::clear();
            let mut s = SHOWN.lock();
            s.lines.clear();
            s.open = None;
            s.scrolled = false;
            drop(s);
            scrolllist::reset(scrolllist::LOG);
        }
        CLOSE => SHOWN.lock().open = None,
        c if (c as usize) < CHIPS.len() => {
            let mut s = SHOWN.lock();
            s.chip = c;
            s.open = None;
            s.scrolled = false;
            read(&mut s);
            drop(s);
            scrolllist::reset(scrolllist::LOG);
            scrolllist::forget(scrolllist::LOG);
        }
        c if c >= ROW => {
            let k = *TOP.lock() + (c - ROW) as usize;
            let mut s = SHOWN.lock();
            let l = s.lines.get(k).cloned();
            // A second tap closes it again.
            s.open = l.filter(|l| s.open.as_ref().is_none_or(|o| o.id != l.id));
            drop(s);
            scrolllist::forget(scrolllist::LOG);
        }
        _ => {}
    }
    draw(d);
}

/// A notification takes the desktop's lock, which a tap holds.
fn say(title: &'static str, t: String) {
    crate::sched::spawn(move || notify(Some(TILE), title, &t));
}

/// Save as \Logs\Log 2026-12-22 14.05.30.txt.
fn save(t: &str) -> Result<String, String> {
    let v = crate::fat::stick_volume()?;
    let top = v.folder(0);
    if v.find_name(top, "Logs")?.is_none() {
        v.create_dir_in(top, "Logs")?;
    }
    let (y, m, d, _) = crate::time::date().unwrap_or((2026, 1, 1, 0));
    let s = crate::time::seconds_today().unwrap_or((time::uptime_ms() / 1000) as u32);
    let p = format!("Logs\\Log {y}-{m:02}-{d:02} {:02}.{:02}.{:02}.txt", s / 3600, s / 60 % 60, s % 60);
    v.write_path(&p, t.as_bytes())?;
    Ok(p)
}
