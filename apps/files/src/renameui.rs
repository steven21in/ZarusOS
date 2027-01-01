//! Files: the Rename sheet (one item, or many at once, as in the approved mockup B).
//!
//! Three ways for several items: Format ("Breakfast {n}" numbered from a start
//! number), Replace text (find / replace with) and Add text (to the end of the
//! name). Extensions are kept. Typing comes from a physical keyboard or the sheet's
//! own keys; the preview shows the new names before anything changes.

use super::*;
use crate::files;
use crate::host::Op;

// Touch codes inside `Target::Exp` (the sheet takes every tap while it is open).
const BG: u16 = 5000;
const CANCEL: u16 = 5001;
const APPLY: u16 = 5002;
const MODE: u16 = 5010; // + mode
const FIELD: u16 = 5020; // + field
const START_DOWN: u16 = 5030;
const START_UP: u16 = 5031;
const KEY: u16 = 5100; // + index into KEYS
const DEL: u16 = 5090;
const SPACE: u16 = 5091;
const SHIFT: u16 = 5092;

const KEYS: &str = "1234567890qwertyuiopasdfghjklzxcvbnm-_.()";
const SHEET_BG: Color = Color(0x22, 0x24, 0x2E);
const FIELD_BG: Color = Color(0x16, 0x18, 0x20);
const KEY_BG: Color = Color(0x3A, 0x3D, 0x4A);
const BLUE: Color = Color(0x2D, 0x6C, 0xDF);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Format,
    Replace,
    Add,
}

#[derive(Clone)]
struct Sheet {
    /// The folder, and the names of its items being renamed.
    folder: u64,
    names: Vec<String>,
    mode: Mode,
    /// Format: the name ({n} = number); Replace: find, replace with; Add: text.
    fields: [Field; 2],
    focus: usize,
    start: u32,
    error: Option<String>,
    /// The sheet's shift key: the next letter is a capital.
    caps: bool,
}

static SHEET: Mutex<Option<Sheet>> = Mutex::new(None);

pub(super) fn open() -> bool {
    SHEET.lock().is_some()
}

/// Open the sheet for the items `names` of the open folder. One item: its name to edit.
pub(super) fn start(folder: u64, names: Vec<String>) {
    if names.is_empty() {
        return;
    }
    let one = names.len() == 1;
    // Its name is selected at first: typing replaces it, as in Windows.
    let mut own = name_box().with(stem(&names[0]).0);
    own.select_all();
    *SHEET.lock() = Some(Sheet {
        folder,
        names,
        mode: if one { Mode::Add } else { Mode::Format },
        // One item: its own name, ready to change. Several: a pattern.
        fields: if one { [own, name_box()] } else { [name_box().with("Item {n}"), name_box()] },
        focus: 0,
        start: 1,
        error: None,
        caps: false,
    });
}

fn close() {
    *SHEET.lock() = None;
}

/// "photo.png" -> ("photo", ".png"); folders and names without a dot keep all.
fn stem(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    }
}

/// The new names, in the order of `names`.
fn new_names(s: &Sheet) -> Vec<String> {
    let one = s.names.len() == 1;
    s.names
        .iter()
        .enumerate()
        .map(|(i, old)| {
            let (base, ext) = stem(old);
            let n = s.start as usize + i;
            let b = match s.mode {
                // One item: the field is the whole new name (without extension).
                _ if one => String::from(&*s.fields[0]),
                Mode::Format => {
                    let f = s.fields[0].trim_end();
                    if f.contains("{n}") { f.replace("{n}", &format!("{n}")) } else { format!("{f} {n}") }
                }
                Mode::Replace if s.fields[0].is_empty() => String::from(base),
                Mode::Replace => base.replace(&*s.fields[0], &s.fields[1]),
                Mode::Add => format!("{base}{}", &*s.fields[0]),
            };
            format!("{b}{ext}")
        })
        .collect()
}

/// Draw the sheet over the Files window (the window behind is dimmed and takes no
/// taps).
pub(super) fn draw(d: &mut Desk) {
    let Some(s) = SHEET.lock().clone() else { return };
    let a = d.win;
    framebuffer::with_console(|c| {
        let mut px = c.grab(a.x, a.y, a.w, a.h);
        for p in px.iter_mut() {
            *p = (*p >> 1) & 0x7F7F7F;
        }
        c.put_part(&px, a.w, a.x, a.y, a.x, a.y, a.x + a.w, a.y + a.h);
    });
    d.app_hits.clear();
    d.app_hits.push((a, Target::Exp(BG)));
    let (big, small) = (d.big, d.small);
    let m = d.bar / 2;
    let one = s.names.len() == 1;
    let w = (d.bar * 14).min(a.w.saturating_sub(d.bar));
    let line = small.val() + small.val() / 2;
    let kh = d.bar * 4 / 5;
    let gap = (d.bar / 10).max(3);
    let fh = d.bar;
    let shown = s.names.len().min(4);
    let h = m + big.val() + m / 2 + if one { 0 } else { fh * 3 / 4 + m / 2 } + (fh + m / 3) * if !one && s.mode == Mode::Replace { 2 } else { 1 } + if !one && s.mode == Mode::Format { fh / 2 + m / 2 } else { 0 } + line * shown + m / 2 + 4 * (kh + gap) + m + fh + m;
    let h = h.min(a.h.saturating_sub(d.bar / 4));
    let r = Rect { x: a.x + (a.w - w) / 2, y: a.y + (a.h - h) / 2, w, h };
    let under = Color(0x0A, 0x0C, 0x10);
    aa_round(r.x, r.y, r.w, r.h, d.bar / 3, SHEET_BG, under);
    d.app_hits.push((r, Target::Exp(BG)));
    let mut y = r.y + m;
    let title = if one { String::from("Rename") } else { format!("Rename {} items", s.names.len()) };
    framebuffer::with_console(|c| c.draw_text_sized(r.x + m, y, &title, colors::TEXT, SHEET_BG, big, true));
    y += big.val() + m / 2;
    // Mode chips.
    if !one {
        let ch = fh * 3 / 4;
        let mut x = r.x + m;
        for (k, (label, mode)) in [("Format", Mode::Format), ("Replace text", Mode::Replace), ("Add text", Mode::Add)].iter().enumerate() {
            let tw = framebuffer::text_width(label, small, false) + m;
            let on = s.mode == *mode;
            aa_round(x, y, tw, ch, ch / 2, if on { tint(BLUE) } else { KEY_BG }, SHEET_BG);
            framebuffer::with_console(|c| c.draw_text_sized(x + m / 2, y + (ch - small.val()) / 2, label, colors::TEXT, if on { tint(BLUE) } else { KEY_BG }, small, on));
            d.app_hits.push((Rect { x, y, w: tw, h: ch }, Target::Exp(MODE + k as u16)));
            x += tw + m / 3;
        }
        y += ch + m / 2;
    }
    // Fields.
    let labels: &[&str] = match s.mode {
        _ if one => &["Name"],
        Mode::Format => &["Name"],
        Mode::Replace => &["Find", "Replace with"],
        Mode::Add => &["Add"],
    };
    let lw = d.bar * 3;
    for (k, label) in labels.iter().enumerate() {
        framebuffer::with_console(|c| c.draw_text_sized(r.x + m, y + (fh - small.val()) / 2, label, colors::DIM, SHEET_BG, small, false));
        let fx = r.x + m + lw;
        let fw = r.w.saturating_sub(2 * m + lw);
        aa_round(fx, y, fw, fh, fh / 5, FIELD_BG, SHEET_BG);
        if s.focus == k {
            framebuffer::with_console(|c| c.fill_rect(fx + fh / 5, y + fh - 3, fw - 2 * (fh / 5), 2, tint(BLUE)));
        }
        let look = fieldui::Look { size: small, fg: colors::TEXT, bg: Some(FIELD_BG), caret: (s.focus == k).then_some((y + fh / 5, fh * 3 / 5, 2, tint(BLUE))) };
        framebuffer::with_console(|c| fieldui::draw(c, (fx + m / 2, y + (fh - small.val()) / 2), fw.saturating_sub(m), &s.fields[k], false, &look));
        d.app_hits.push((Rect { x: fx, y, w: fw, h: fh }, Target::Exp(FIELD + k as u16)));
        y += fh + m / 3;
    }
    // Format: the start number with - and +.
    if !one && s.mode == Mode::Format {
        let bh = fh / 2 + m / 3;
        framebuffer::with_console(|c| c.draw_text_sized(r.x + m, y + (bh - small.val()) / 2, "Start at", colors::DIM, SHEET_BG, small, false));
        let mut x = r.x + m + lw;
        for (t, code) in [("-", START_DOWN), ("", 0), ("+", START_UP)] {
            if code == 0 {
                let n = format!("{}", s.start);
                let nw = framebuffer::text_width(&n, small, true).max(bh);
                framebuffer::with_console(|c| c.draw_text_sized(x + (nw - framebuffer::text_width(&n, small, true)) / 2, y + (bh - small.val()) / 2, &n, colors::TEXT, SHEET_BG, small, true));
                x += nw + m / 3;
                continue;
            }
            aa_round(x, y, bh * 3 / 2, bh, bh / 2, KEY_BG, SHEET_BG);
            let tw = framebuffer::text_width(t, small, true);
            framebuffer::with_console(|c| c.draw_text_sized(x + (bh * 3 / 2 - tw) / 2, y + (bh - small.val()) / 2, t, colors::TEXT, KEY_BG, small, true));
            d.app_hits.push((Rect { x, y, w: bh * 3 / 2, h: bh }, Target::Exp(code)));
            x += bh * 3 / 2 + m / 3;
        }
        y += bh + m / 2;
    }
    // Preview: old -> new (or the problem).
    let news = new_names(&s);
    let half = (r.w - 2 * m) / 2;
    for i in 0..shown {
        let old = fit(&s.names[i], small, half - m);
        let new = fit(&news[i], small, half - m);
        framebuffer::with_console(|c| {
            c.draw_text_sized(r.x + m, y, &old, colors::DIM, SHEET_BG, small, false);
            c.draw_text_sized(r.x + m + half - m / 2, y, ">", colors::DIM, SHEET_BG, small, false);
            c.draw_text_sized(r.x + m + half + m / 4, y, &new, colors::TEXT, SHEET_BG, small, true);
        });
        y += line;
    }
    if s.names.len() > shown {
        // "...and N more" would push the keys down: the count is in the title.
    }
    y += m / 2;
    // Keys: digits, three letter rows, then - _ . ( ) delete space.
    let rows = ["1234567890", "qwertyuiop", "asdfghjkl", "zxcvbnm-_."];
    let kw = (r.w - 2 * m - 9 * gap) / 10;
    for row in rows {
        let n = row.chars().count();
        let x0 = r.x + (r.w - (n * kw + (n - 1) * gap)) / 2;
        for (k, ch) in row.chars().enumerate() {
            let kx = x0 + k * (kw + gap);
            aa_round(kx, y, kw, kh, kh / 5, KEY_BG, SHEET_BG);
            let t: String = if s.caps { ch.to_uppercase().collect() } else { String::from(ch) };
            let tw = framebuffer::text_width(&t, small, false);
            framebuffer::with_console(|c| c.draw_text_sized(kx + (kw - tw) / 2, y + (kh - small.val()) / 2, &t, colors::TEXT, KEY_BG, small, false));
            d.app_hits.push((Rect { x: kx, y, w: kw, h: kh }, Target::Exp(KEY + KEYS.find(ch).unwrap_or(0) as u16)));
        }
        y += kh + gap;
    }
    // Bottom row: space, delete, then the buttons.
    let by = r.y + r.h - m - fh;
    let bw = d.bar * 5 / 2;
    let mut x = r.x + m;
    for (t, code, w) in [("shift", SHIFT, d.bar * 2), ("space", SPACE, d.bar * 3), ("delete", DEL, d.bar * 2)] {
        let bg = if code == SHIFT && s.caps { tint(BLUE) } else { KEY_BG };
        aa_round(x, by, w, fh, fh / 5, bg, SHEET_BG);
        let tw = framebuffer::text_width(t, small, false);
        framebuffer::with_console(|c| c.draw_text_sized(x + (w - tw) / 2, by + (fh - small.val()) / 2, t, colors::TEXT, bg, small, false));
        d.app_hits.push((Rect { x, y: by, w, h: fh }, Target::Exp(code)));
        x += w + gap;
    }
    let ok = s.error.is_none() && news.iter().all(|n| !stem(n).0.trim().is_empty());
    let mut bx = r.x + r.w - m - bw;
    for (t, code, bg) in [("Rename", APPLY, if ok { tint(BLUE) } else { KEY_BG }), ("Cancel", CANCEL, KEY_BG)] {
        aa_round(bx, by, bw, fh, fh / 5, bg, SHEET_BG);
        let tw = framebuffer::text_width(t, small, true);
        framebuffer::with_console(|c| c.draw_text_sized(bx + (bw - tw) / 2, by + (fh - small.val()) / 2, t, colors::TEXT, bg, small, true));
        d.app_hits.push((Rect { x: bx, y: by, w: bw, h: fh }, Target::Exp(code)));
        bx = bx.saturating_sub(bw + gap);
    }
    if let Some(e) = s.error.as_ref() {
        let t = fit(e, small, r.w - 2 * m);
        framebuffer::with_console(|c| c.draw_text_sized(r.x + m, by - small.val() - gap, &t, Color(0xF0, 0x70, 0x70), SHEET_BG, small, false));
    }
    // Touches go to the first area that holds them: buttons and keys before the
    // backgrounds.
    let (bg, rest): (alloc::vec::Vec<_>, alloc::vec::Vec<_>) = core::mem::take(&mut d.app_hits).into_iter().partition(|(_, t)| matches!(t, Target::Exp(BG)));
    d.app_hits = rest;
    d.app_hits.extend(bg);
    framebuffer::with_console(|c| c.show_rect(a.x, a.y, a.w, a.h));
}

/// A text box for (part of) a file's name.
fn name_box() -> Field {
    Field::new(120).allow(|_, c| Some(c).filter(|c| !"\\/:*?\"<>|".contains(*c)))
}

/// Type `ch` (None = delete) into the focused field.
fn type_char(s: &mut Sheet, ch: Option<char>) {
    s.error = None;
    let f = &mut s.fields[s.focus];
    match ch {
        Some(c) => f.insert(c),
        None => f.back(),
    }
}

/// A tap on the sheet. Returns true when Files should be drawn again.
pub(super) fn tap(code: u16) -> bool {
    let mut g = SHEET.lock();
    let Some(s) = g.as_mut() else { return false };
    match code {
        CANCEL => {
            drop(g);
            close();
        }
        APPLY => {
            let (folder, olds, news) = (s.folder, s.names.clone(), new_names(s));
            drop(g);
            // Disk writes: on their own thread, then Files is drawn again.
            crate::sched::spawn(move || {
                let names: Vec<&str> = olds.iter().chain(&news).map(String::as_str).collect();
                match files::send(Op::Rename, &[&format!("{folder}")], &names) {
                    Ok(n) => {
                        close();
                        notify("Files", &format!("Renamed {n} item{}", if n == 1 { "" } else { "s" }));
                    }
                    Err(e) => {
                        if let Some(s) = SHEET.lock().as_mut() {
                            s.error = Some(e);
                        }
                    }
                }
                files_changed();
            });
            return false;
        }
        c if (MODE..MODE + 3).contains(&c) => {
            s.mode = [Mode::Format, Mode::Replace, Mode::Add][(c - MODE) as usize];
            s.fields = match s.mode {
                Mode::Format => [name_box().with("Item {n}"), name_box()],
                _ => [name_box(), name_box()],
            };
            s.focus = 0;
            s.error = None;
        }
        c if (FIELD..FIELD + 2).contains(&c) => s.focus = (c - FIELD) as usize,
        START_DOWN => s.start = s.start.saturating_sub(1),
        START_UP => s.start = (s.start + 1).min(99_999),
        DEL => type_char(s, None),
        SPACE => type_char(s, Some(' ')),
        SHIFT => s.caps = !s.caps,
        c if (KEY..KEY + KEYS.len() as u16).contains(&c) => {
            let ch = KEYS.chars().nth((c - KEY) as usize).unwrap_or(' ');
            let ch = if s.caps { ch.to_ascii_uppercase() } else { ch };
            s.caps = false;
            type_char(s, Some(ch));
        }
        _ => return false,
    }
    true
}

/// A key from a physical keyboard while the sheet is open. True: it was used.
pub(super) fn key(key: Key) -> bool {
    let code = {
        let mut g = SHEET.lock();
        let Some(s) = g.as_mut() else { return false };
        match key {
            Key::Tab | Key::Down | Key::Up => {
                let n = if s.names.len() > 1 && s.mode == Mode::Replace { 2 } else { 1 };
                s.focus = (s.focus + 1) % n;
                None
            }
            Key::Enter => Some(APPLY),
            Key::Escape => Some(CANCEL),
            _ => {
                if fieldui::press(&mut s.fields[s.focus], key) {
                    s.error = None;
                }
                None
            }
        }
    };
    if let Some(c) = code {
        tap(c);
    }
    redraw();
    true
}
