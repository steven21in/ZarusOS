//! Built-in controls (BUTTON, STATIC, EDIT) and MessageBox, drawn in a light,
//! Windows 11-like style.

use crate::gdi::{self, Rect, colorref};
use crate::win::{self, *};
use crate::{astr, text_width, wstr};
use alloc::vec;
use alloc::vec::Vec;

#[derive(Default)]
pub struct State {
    pressed: bool,
    checked: usize,
    caret: usize,
    top_line: usize,
}

const ACCENT: u32 = 0x0F6CBD;
const BORDER: u32 = 0xD1D1D1;
const TEXT: u32 = 0x1C1C1C;

pub fn register_classes() {
    win::add_class("BUTTON", button_proc, 16, true);
    win::add_class("STATIC", static_proc, 16, true);
    win::add_class("EDIT", edit_proc, 6, true);
    win::add_class("#LZMSGBOX", msgbox_proc, 6, true);
}

fn parent_command(h: usize, code: usize) {
    let Some(w) = win::win(h) else { return };
    let (p, id) = (w.parent, w.id);
    if p != 0 {
        win::send(p, WM_COMMAND, (code << 16) | (id & 0xFFFF), h as isize);
    }
}

/// A rounded box with a 1-pixel border.
fn round_box(hdc: usize, r: Rect, fill: u32, border: u32, radius: i32) {
    let pen = gdi::CreatePen(0, 1, colorref(border));
    let brush = gdi::CreateSolidBrush(colorref(fill));
    let op = gdi::SelectObject(hdc, pen);
    let ob = gdi::SelectObject(hdc, brush);
    gdi::RoundRect(hdc, r.l, r.t, r.r, r.b, radius * 2, radius * 2);
    gdi::SelectObject(hdc, op);
    gdi::SelectObject(hdc, ob);
    gdi::DeleteObject(pen);
    gdi::DeleteObject(brush);
}

fn label(hdc: usize, text: &[u16], r: Rect, color: u32, fmt: u32) {
    gdi::SetBkMode(hdc, 1);
    gdi::SetTextColor(hdc, colorref(color));
    let mut r = r;
    gdi::draw_text_in(hdc, text, &mut r, fmt);
}

// ---- BUTTON ------------------------------------------------------------------------------------

const BM_GETCHECK: u32 = 0xF0;
const BM_SETCHECK: u32 = 0xF1;
const BM_CLICK: u32 = 0xF5;

unsafe extern "system" fn button_proc(h: usize, msg: u32, wp: usize, lp: isize) -> isize {
    let Some(w) = win::win(h) else { return 0 };
    let kind = w.style & 0xF;
    let (ww, wh) = (w.w, w.h);
    match msg {
        WM_LBUTTONDOWN => {
            w.ctl.pressed = true;
            win::SetCapture(h);
            win::set_focus(h);
            win::invalidate(h, None, true);
            0
        }
        WM_LBUTTONUP => {
            let (x, y) = ((lp & 0xFFFF) as i16 as i32, ((lp >> 16) & 0xFFFF) as i16 as i32);
            let was = core::mem::replace(&mut w.ctl.pressed, false);
            win::ReleaseCapture();
            win::invalidate(h, None, true);
            if was && x >= 0 && y >= 0 && x < ww && y < wh && w.style & WS_DISABLED == 0 {
                click(h);
            }
            0
        }
        WM_KEYDOWN if wp == 0x20 || wp == 0x0D => {
            click(h);
            0
        }
        BM_CLICK => {
            click(h);
            0
        }
        BM_GETCHECK => w.ctl.checked as isize,
        BM_SETCHECK => {
            w.ctl.checked = wp;
            win::invalidate(h, None, true);
            0
        }
        WM_SETFOCUS | WM_KILLFOCUS | WM_ENABLE => {
            win::invalidate(h, None, true);
            0
        }
        WM_ERASEBKGND => 1,
        WM_PAINT => {
            let mut ps = [0u8; 72];
            let hdc = win::BeginPaint(h, ps.as_mut_ptr());
            let Some(w) = win::win(h) else { return 0 };
            let (pressed, checked, text, disabled) = (w.ctl.pressed, w.ctl.checked, w.text.clone(), w.style & WS_DISABLED != 0);
            let parent_bg = gdi::sys_color(15);
            let full = Rect::new(0, 0, ww, wh);
            let fg = if disabled { 0x9E9E9E } else { TEXT };
            match kind {
                2 | 3 | 4 | 9 => {
                    // Check box / radio button: a box, then the text.
                    if let Some(d) = gdi::dc(hdc) {
                        gdi::fill_dc(d, full, parent_bg);
                    }
                    let s = 18.min(wh);
                    let b = Rect::new(1, (wh - s) / 2, 1 + s, (wh - s) / 2 + s);
                    let radio = kind == 4 || kind == 9;
                    let on = checked != 0;
                    let (fill, edge) = if on { (ACCENT, ACCENT) } else { (0xFFFFFF, 0x8A8A8A) };
                    round_box(hdc, b, fill, edge, if radio { s / 2 } else { 4 });
                    if on {
                        if radio {
                            round_box(hdc, Rect::new(b.l + 5, b.t + 5, b.r - 5, b.b - 5), 0xFFFFFF, 0xFFFFFF, (s - 10) / 2);
                        } else {
                            let pen = gdi::CreatePen(0, 2, colorref(0xFFFFFF));
                            let op = gdi::SelectObject(hdc, pen);
                            gdi::MoveToEx(hdc, b.l + 4, b.t + s / 2, core::ptr::null_mut());
                            gdi::LineTo(hdc, b.l + s / 2 - 1, b.b - 5);
                            gdi::LineTo(hdc, b.r - 3, b.t + 4);
                            gdi::SelectObject(hdc, op);
                            gdi::DeleteObject(pen);
                        }
                    }
                    label(hdc, &text, Rect::new(b.r + 8, 0, ww, wh), fg, 0x24);
                }
                7 => {
                    // Group box: a frame with the title on its top edge.
                    if let Some(d) = gdi::dc(hdc) {
                        gdi::fill_dc(d, full, parent_bg);
                    }
                    round_box(hdc, Rect::new(0, 8, ww, wh), parent_bg, BORDER, 4);
                    let tw = text_width(&text, 16, false);
                    if let Some(d) = gdi::dc(hdc) {
                        gdi::fill_dc(d, Rect::new(8, 0, 16 + tw, 16), parent_bg);
                    }
                    label(hdc, &text, Rect::new(12, 0, 12 + tw + 4, 16), fg, 0x20);
                }
                _ => {
                    let default = kind == 1;
                    if let Some(d) = gdi::dc(hdc) {
                        gdi::fill_dc(d, full, parent_bg);
                    }
                    let (fill, edge, tc) = match (default, pressed) {
                        (true, false) => (ACCENT, ACCENT, 0xFFFFFF),
                        (true, true) => (0x115EA3, 0x115EA3, 0xFFFFFF),
                        (false, false) => (0xFDFDFD, BORDER, fg),
                        (false, true) => (0xE8E8E8, BORDER, fg),
                    };
                    round_box(hdc, full, fill, edge, 5);
                    label(hdc, &text, full, tc, 0x25);
                }
            }
            win::EndPaint(h, ps.as_ptr());
            0
        }
        _ => win::default_proc(h, msg, wp, lp, true),
    }
}

fn click(h: usize) {
    let Some(w) = win::win(h) else { return };
    match w.style & 0xF {
        3 => w.ctl.checked = (w.ctl.checked == 0) as usize,
        9 => {
            // Auto radio: this one on, its siblings of the same kind off.
            let p = w.parent;
            let sibs = win::win(p).map(|x| x.children.clone()).unwrap_or_default();
            for s in sibs {
                if let Some(x) = win::win(s) {
                    if x.style & 0xF == 9 {
                        x.ctl.checked = (s == h) as usize;
                        win::invalidate(s, None, true);
                    }
                }
            }
        }
        _ => {}
    }
    win::invalidate(h, None, true);
    parent_command(h, 0); // BN_CLICKED
}

// ---- STATIC --------------------------------------------------------------------------------------

unsafe extern "system" fn static_proc(h: usize, msg: u32, wp: usize, lp: isize) -> isize {
    match msg {
        WM_ERASEBKGND => 1,
        WM_PAINT => {
            let mut ps = [0u8; 72];
            let hdc = win::BeginPaint(h, ps.as_mut_ptr());
            let Some(w) = win::win(h) else { return 0 };
            let (ww, wh, text, style, parent) = (w.w, w.h, w.text.clone(), w.style, w.parent);
            // The parent may pick the colours (WM_CTLCOLORSTATIC returns a brush).
            gdi::SetBkMode(hdc, 1);
            gdi::SetTextColor(hdc, colorref(TEXT));
            let brush = if parent != 0 { win::send(parent, 0x138, hdc, h as isize) as usize } else { 0 };
            let bg = gdi::brush_handle_color(brush).unwrap_or(gdi::sys_color(15));
            if let Some(d) = gdi::dc(hdc) {
                gdi::fill_dc(d, Rect::new(0, 0, ww, wh), bg);
            }
            let align = match style & 3 {
                1 => 1,
                2 => 2,
                _ => 0,
            };
            let mut r = Rect::new(0, 0, ww, wh);
            gdi::SetBkMode(hdc, 1);
            gdi::draw_text_in(hdc, &text, &mut r, align | 0x10);
            win::EndPaint(h, ps.as_ptr());
            0
        }
        _ => win::default_proc(h, msg, wp, lp, true),
    }
}

// ---- EDIT ------------------------------------------------------------------------------------------

const ES_MULTILINE: u32 = 4;
const ES_PASSWORD: u32 = 0x20;
const ES_READONLY: u32 = 0x800;
const EM_GETSEL: u32 = 0xB0;
const EM_SETSEL: u32 = 0xB1;
const EM_REPLACESEL: u32 = 0xC2;
const EM_SETREADONLY: u32 = 0xCF;
const EN_CHANGE: usize = 0x300;
const PAD: i32 = 6;

/// Lines of the text: (start index, end index) without the line break.
fn lines_of(t: &[u16]) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut s = 0;
    for (i, &c) in t.iter().enumerate() {
        if c == b'\n' as u16 {
            let e = if i > s && t[i - 1] == b'\r' as u16 { i - 1 } else { i };
            out.push((s, e));
            s = i + 1;
        }
    }
    out.push((s, t.len()));
    out
}

fn caret_line(lines: &[(usize, usize)], caret: usize) -> usize {
    lines.iter().rposition(|&(s, _)| s <= caret).unwrap_or(0)
}

fn shown(t: &[u16], password: bool) -> Vec<u16> {
    if password { vec![0x2022; t.len()] } else { t.to_vec() }
}

fn edit_changed(h: usize) {
    win::invalidate(h, None, true);
    parent_command(h, EN_CHANGE);
}

fn insert(h: usize, s: &[u16]) {
    let Some(w) = win::win(h) else { return };
    let multi = w.style & ES_MULTILINE != 0;
    let s: Vec<u16> = if multi { s.to_vec() } else { s.iter().copied().filter(|&c| c != b'\r' as u16 && c != b'\n' as u16).collect() };
    let at = w.ctl.caret.min(w.text.len());
    for (i, &c) in s.iter().enumerate() {
        w.text.insert(at + i, c);
    }
    w.ctl.caret = at + s.len();
    edit_changed(h);
}

unsafe extern "system" fn edit_proc(h: usize, msg: u32, wp: usize, lp: isize) -> isize {
    let Some(w) = win::win(h) else { return 0 };
    let multi = w.style & ES_MULTILINE != 0;
    let readonly = w.style & ES_READONLY != 0;
    match msg {
        WM_LBUTTONDOWN => {
            win::set_focus(h);
            // Put the caret where the finger went.
            let (x, y) = ((lp & 0xFFFF) as i16 as i32, ((lp >> 16) & 0xFFFF) as i16 as i32);
            let text = w.text.clone();
            let lines = lines_of(&text);
            let lh = 16 + 4;
            let row = if multi { (w.ctl.top_line as i32 + (y - PAD).max(0) / lh) as usize } else { 0 };
            let (s, e) = lines[row.min(lines.len() - 1)];
            let shown_line = shown(&text[s..e], w.style & ES_PASSWORD != 0);
            let mut col = 0;
            while col < shown_line.len() && PAD + text_width(&shown_line[..col + 1], 16, false) - text_width(&shown_line[col..col + 1], 16, false) / 2 < x {
                col += 1;
            }
            w.ctl.caret = s + col;
            win::invalidate(h, None, true);
            0
        }
        WM_CHAR if !readonly => {
            match wp as u32 {
                8 => {
                    let c = w.ctl.caret.min(w.text.len());
                    if c > 0 {
                        let n = if c >= 2 && w.text[c - 1] == b'\n' as u16 && w.text[c - 2] == b'\r' as u16 { 2 } else { 1 };
                        w.text.drain(c - n..c);
                        w.ctl.caret = c - n;
                        edit_changed(h);
                    }
                }
                13 if multi => insert(h, &[13, 10]),
                13 | 9 | 27 => {}
                c if c >= 32 => insert(h, &[c as u16]),
                1 => {
                    w.ctl.caret = w.text.len();
                    win::invalidate(h, None, true);
                }
                _ => {}
            }
            0
        }
        WM_KEYDOWN => {
            let t = w.text.clone();
            let lines = lines_of(&t);
            let c = w.ctl.caret.min(t.len());
            let li = caret_line(&lines, c);
            let col = c - lines[li].0;
            w.ctl.caret = match wp {
                0x25 if c > 0 => {
                    if c >= 2 && t[c - 1] == 10 && t[c - 2] == 13 { c - 2 } else { c - 1 }
                }
                0x27 if c < t.len() => {
                    if c + 1 < t.len() && t[c] == 13 && t[c + 1] == 10 { c + 2 } else { c + 1 }
                }
                0x26 if li > 0 => lines[li - 1].0 + col.min(lines[li - 1].1 - lines[li - 1].0),
                0x28 if li + 1 < lines.len() => lines[li + 1].0 + col.min(lines[li + 1].1 - lines[li + 1].0),
                0x24 => lines[li].0,
                0x23 => lines[li].1,
                0x2E if c < t.len() && !readonly => {
                    let n = if c + 1 < t.len() && t[c] == 13 && t[c + 1] == 10 { 2 } else { 1 };
                    w.text.drain(c..c + n);
                    edit_changed(h);
                    c
                }
                _ => c,
            };
            win::invalidate(h, None, true);
            0
        }
        WM_SETTEXT => {
            let text = if lp == 0 { Vec::new() } else { wstr(lp as *const u16, -1) };
            w.ctl.caret = text.len();
            w.ctl.top_line = 0;
            win::set_text(h, text);
            1
        }
        EM_GETSEL => {
            let c = w.ctl.caret as u32;
            if wp != 0 {
                *(wp as *mut u32) = c;
            }
            if lp != 0 {
                *(lp as *mut u32) = c;
            }
            (c | c << 16) as isize
        }
        EM_SETSEL => {
            let end = if (lp as i32) < 0 { w.text.len() } else { (lp as usize).min(w.text.len()) };
            w.ctl.caret = end;
            win::invalidate(h, None, true);
            0
        }
        EM_REPLACESEL => {
            if lp != 0 {
                insert(h, &wstr(lp as *const u16, -1));
            }
            0
        }
        EM_SETREADONLY => {
            if wp != 0 {
                w.style |= ES_READONLY;
            } else {
                w.style &= !ES_READONLY;
            }
            win::invalidate(h, None, true);
            1
        }
        WM_SETFOCUS | WM_KILLFOCUS => {
            win::invalidate(h, None, true);
            0
        }
        WM_ERASEBKGND => 1,
        WM_PAINT => {
            let mut ps = [0u8; 72];
            let hdc = win::BeginPaint(h, ps.as_mut_ptr());
            let Some(w) = win::win(h) else { return 0 };
            let focused = win::g().focus == h;
            let (ww, wh) = (w.w, w.h);
            let text = shown(&w.text, w.style & ES_PASSWORD != 0);
            let lines = lines_of(&text);
            let lh = 16 + 4;
            let caret = w.ctl.caret.min(text.len());
            let cl = caret_line(&lines, caret);
            // Keep the caret's line in view.
            let rows = ((wh - 2 * PAD) / lh).max(1) as usize;
            if cl < w.ctl.top_line {
                w.ctl.top_line = cl;
            } else if cl >= w.ctl.top_line + rows {
                w.ctl.top_line = cl + 1 - rows;
            }
            let top = if multi { w.ctl.top_line } else { 0 };
            let bg = if w.style & ES_READONLY != 0 { 0xF9F9F9 } else { 0xFFFFFF };
            round_box(hdc, Rect::new(0, 0, ww, wh), bg, if focused { 0x8A8A8A } else { BORDER }, 4);
            if focused {
                if let Some(d) = gdi::dc(hdc) {
                    gdi::fill_dc(d, Rect::new(2, wh - 2, ww - 2, wh), ACCENT);
                }
            }
            gdi::SetBkMode(hdc, 1);
            gdi::SetTextColor(hdc, colorref(TEXT));
            let y0 = if multi { PAD } else { (wh - 16) / 2 };
            // Single line: scroll sideways so the caret shows.
            let scroll = if multi { 0 } else { (PAD + text_width(&text[..caret], 16, false) - (ww - PAD * 2)).max(0) };
            if let Some(d) = gdi::dc(hdc) {
                let clip = Rect::new(2, 2, ww - 2, wh - 2);
                let saved = d.paint_clip;
                d.paint_clip = Some(saved.map_or(clip, |p| p.and(clip)));
                for (i, &(s, e)) in lines.iter().enumerate().skip(top).take(rows + 1) {
                    let y = y0 + (i - top) as i32 * lh;
                    gdi::text_dc(d, PAD - scroll, y, &text[s..e]);
                    if focused && i == cl {
                        let cx = PAD - scroll + text_width(&text[s..caret], 16, false);
                        gdi::fill_dc(d, Rect::new(cx, y, cx + 2, y + 18), TEXT);
                    }
                }
                d.paint_clip = saved;
            }
            win::EndPaint(h, ps.as_ptr());
            0
        }
        _ => win::default_proc(h, msg, wp, lp, true),
    }
}

// ---- MessageBox ------------------------------------------------------------------------------------

static mut RESULT: Option<i32> = None;
static mut BOX_TEXT: Vec<u16> = Vec::new();
/// The box's buttons' ids: Enter presses the first, Escape the cancel-like one.
static mut BOX_IDS: Vec<i32> = Vec::new();

/// Escape in a message box: Cancel, else No, else the only button.
unsafe fn box_escape() -> i32 {
    for id in [2, 7] {
        if BOX_IDS.contains(&id) {
            return id;
        }
    }
    BOX_IDS.first().copied().unwrap_or(2)
}

unsafe extern "system" fn msgbox_proc(h: usize, msg: u32, wp: usize, lp: isize) -> isize {
    match msg {
        WM_COMMAND => {
            RESULT = Some((wp & 0xFFFF) as i32);
            win::DestroyWindow(h);
            0
        }
        WM_CLOSE => {
            if RESULT.is_none() {
                RESULT = Some(box_escape());
            }
            win::DestroyWindow(h);
            0
        }
        WM_KEYDOWN if wp == 0x1B => {
            RESULT = Some(box_escape());
            win::DestroyWindow(h);
            0
        }
        WM_KEYDOWN if wp == 0x0D => {
            RESULT = Some(BOX_IDS.first().copied().unwrap_or(1));
            win::DestroyWindow(h);
            0
        }
        WM_ERASEBKGND => {
            let Some(w) = win::win(h) else { return 1 };
            if let Some(d) = gdi::dc(wp) {
                gdi::fill_dc(d, Rect::new(0, 0, w.w, w.h), 0xFFFFFF);
                gdi::fill_dc(d, Rect::new(0, w.h - 64, w.w, w.h), 0xF3F3F3);
            }
            1
        }
        WM_PAINT => {
            let mut ps = [0u8; 72];
            let hdc = win::BeginPaint(h, ps.as_mut_ptr());
            if let Some(w) = win::win(h) {
                let mut r = Rect::new(24, 20, w.w - 24, w.h - 72);
                gdi::SetBkMode(hdc, 1);
                gdi::SetTextColor(hdc, colorref(TEXT));
                gdi::draw_text_in(hdc, &BOX_TEXT.clone(), &mut r, 0x10);
            }
            win::EndPaint(h, ps.as_ptr());
            0
        }
        _ => win::default_proc(h, msg, wp, lp, true),
    }
}

unsafe fn message_box(text: Vec<u16>, caption: Vec<u16>, kind: u32) -> i32 {
    let buttons: &[(&str, i32)] = match kind & 0xF {
        1 => &[("OK", 1), ("Cancel", 2)],
        3 => &[("Yes", 6), ("No", 7), ("Cancel", 2)],
        4 => &[("Yes", 6), ("No", 7)],
        5 => &[("Retry", 4), ("Cancel", 2)],
        _ => &[("OK", 1)],
    };
    BOX_TEXT = text.clone();
    RESULT = None;
    // Size: wide enough for the text, tall enough for its wrapped lines.
    let width = (text_width(&text, 16, false) + 48).clamp(360, 640);
    let lines = text.split(|&c| c == 10).map(|l| (text_width(l, 16, false) / (width - 48) + 1) as i32).sum::<i32>();
    let height = 20 + lines * 16 + 24 + 64;
    let mut cls: Vec<u16> = "#LZMSGBOX".encode_utf16().collect();
    cls.push(0);
    let mut cap = caption.clone();
    cap.push(0);
    let hwnd = win::CreateWindowExW(0, cls.as_ptr() as usize, cap.as_ptr() as usize, 0, 0, 0, width, height, 0, 0, 0, 0);
    if hwnd == 0 {
        return 1;
    }
    let mut cls_b: Vec<u16> = "BUTTON".encode_utf16().collect();
    cls_b.push(0);
    let bw = 96;
    let mut x = width - 16 - (bw + 8) * buttons.len() as i32 + 8;
    BOX_IDS = buttons.iter().map(|b| b.1).collect();
    for (i, (label, id)) in buttons.iter().enumerate() {
        let mut l: Vec<u16> = label.encode_utf16().collect();
        l.push(0);
        let style = WS_CHILD | WS_VISIBLE | if i == 0 { 1 } else { 0 };
        win::CreateWindowExW(0, cls_b.as_ptr() as usize, l.as_ptr() as usize, style, x, height - 50, bw, 34, hwnd, *id as usize, 0, 0);
        x += bw + 8;
    }
    win::ShowWindow(hwnd, 5);
    // Keys go to the box itself: Enter = the first button, Escape = Cancel / No.
    let before = win::SetFocus(hwnd);
    // Run messages until a button is pressed.
    let mut m = [0u8; 48];
    while RESULT.is_none() {
        if win::GetMessageW(m.as_mut_ptr(), 0, 0, 0) == 0 {
            win::PostQuitMessage((m.as_ptr().add(16) as *const u64).read_unaligned() as i32);
            break;
        }
        win::DispatchMessageW(m.as_ptr());
    }
    if before != 0 && win::win(before).is_some() {
        win::SetFocus(before);
    }
    RESULT.unwrap_or(2)
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn MessageBoxW(_owner: usize, text: *const u16, caption: *const u16, kind: u32) -> i32 {
    let cap = if caption.is_null() { "Error".encode_utf16().collect() } else { wstr(caption, -1) };
    message_box(wstr(text, -1), cap, kind)
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn MessageBoxA(_owner: usize, text: *const u8, caption: *const u8, kind: u32) -> i32 {
    let cap = if caption.is_null() { "Error".encode_utf16().collect() } else { astr(caption, -1) };
    message_box(astr(text, -1), cap, kind)
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn MessageBoxExW(owner: usize, text: *const u16, caption: *const u16, kind: u32, _lang: u16) -> i32 {
    MessageBoxW(owner, text, caption, kind)
}
