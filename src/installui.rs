//! Files: the Install sheet for a Windows program package (.zip, .msix, .appx) or setup
//! program (setup.exe from NSIS or Inno Setup). A setup program first gets Windows 11's
//! "allow this app to make changes?" prompt (approved mockups install-w11-A/B), then
//! runs with its own wizard. Packages, as in the approved mockup B: the name (editable, with the sheet's own keys or a physical
//! keyboard), where it goes, then a progress bar while `crate::install` unpacks it on
//! its own thread. Cancel stops it and takes away what was unpacked.

use super::*;

// Touch codes inside `Target::Exp` (the sheet takes every tap while it is open).
const BG: u16 = 5600;
const CANCEL: u16 = 5601;
const GO: u16 = 5602;
const OPEN: u16 = 5603;
const DEL: u16 = 5604;
const SPACE: u16 = 5605;
const SHIFT: u16 = 5606;
const KEY: u16 = 5650; // + index into KEYS

const KEYS: &str = "1234567890qwertyuiopasdfghjklzxcvbnm-_.";
const SHEET_BG: Color = Color(0x22, 0x24, 0x2E);
const FIELD_BG: Color = Color(0x16, 0x18, 0x20);
const KEY_BG: Color = Color(0x3A, 0x3D, 0x4A);
const BLUE: Color = Color(0x2D, 0x6C, 0xDF);
const TRACK: Color = Color(0x33, 0x36, 0x42);

#[derive(Clone, PartialEq)]
enum Phase {
    /// Name to confirm.
    Ask,
    /// Unpacking: files done, of total.
    Working(usize, usize),
    /// Installed: what it was called.
    Done(String),
    Failed(String),
}

#[derive(Clone)]
struct Sheet {
    /// The package, as a path on the stick.
    path: String,
    file: String,
    name: Field,
    phase: Phase,
    caps: bool,
    /// A setup program (setup.exe): it runs silently; no file count to show.
    setup: bool,
    /// The name the sheet suggested: left as it is, a setup program's own name wins.
    suggested: String,
    /// A setup program's name, maker, signature and size, for the permission prompt.
    facts: Option<crate::install::SetupFacts>,
}

static SHEET: Mutex<Option<Sheet>> = Mutex::new(None);

pub(super) fn open() -> bool {
    SHEET.lock().is_some()
}

/// Open the sheet for the package at stick path `path`.
pub(super) fn start(path: String) {
    let file = String::from(path.rsplit('\\').next().unwrap_or(&path));
    let stem = file.rsplit_once('.').map_or(file.as_str(), |(s, _)| s);
    // "Notepad2_x64.zip" -> "Notepad2 x64"; the package's own name wins for .msix
    // (the engine reads it when the field is left as it was).
    let setup = file.to_ascii_lowercase().ends_with(".exe");
    let stem = if setup { crate::install::setup_stem_name(stem) } else { String::from(stem) };
    let name: String = stem.chars().map(|c| if c == '_' { ' ' } else { c }).filter(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '.')).take(40).collect();
    let facts = if setup { crate::install::setup_facts(&path) } else { None };
    // The setup's own product name ("KeePass Password Safe") names its folder.
    let name = facts.as_ref().and_then(|f| f.product.clone()).map(|p| p.chars().filter(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '.')).take(40).collect::<String>()).filter(|p| !p.trim().is_empty()).unwrap_or(name);
    let name = String::from(name.trim());
    *SHEET.lock() = Some(Sheet { path, file, suggested: name.clone(), name: Field::new(40).allow(|_, c| Some(c).filter(|&c| c.is_alphanumeric() || " -_.".contains(c))).with(&name), phase: Phase::Ask, caps: false, setup, facts });
}

fn close() {
    *SHEET.lock() = None;
}

/// Files was quit: stop an install under way and drop the sheet.
pub(super) fn quit() {
    let working = matches!(SHEET.lock().as_ref().map(|s| &s.phase), Some(Phase::Working(..)));
    if working {
        crate::install::CANCEL.store(true, Ordering::Relaxed);
    }
    close();
}

fn redraw() {
    super::filesapp::redraw();
}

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
    d.app_hits.retain(|(_, t)| matches!(t, Target::WinClose | Target::WinMin | Target::WinZoom | Target::WinDrag | Target::WinResize(_)));
    d.app_hits.push((a, Target::Exp(BG)));
    if s.setup && s.phase == Phase::Ask {
        draw_prompt(d, &s);
        return;
    }
    let (big, small) = (d.big, d.small);
    let m = d.bar / 2;
    let w = (d.bar * 14).min(a.w.saturating_sub(d.bar));
    let line = small.val() + small.val() / 2;
    let kh = d.bar * 4 / 5;
    let gap = (d.bar / 10).max(3);
    let fh = d.bar;
    let asking = s.phase == Phase::Ask;
    let body_h = if asking { small.val() + gap + fh + m / 2 + 2 * line + m / 2 + 4 * (kh + gap) + fh + gap } else { 2 * line + m + fh / 3 + line };
    let room = a.h.saturating_sub(d.bar / 4);
    let isz = d.bar * 3 / 2;
    let rest = m + big.val() + m + body_h + m + fh + m;
    // A short window: the package picture makes way for the keys.
    let picture = rest + isz + m / 2 <= room;
    let h = (rest + if picture { isz + m / 2 } else { 0 }).min(room);
    let r = Rect { x: a.x + (a.w - w) / 2, y: a.y + (a.h - h) / 2, w, h };
    aa_round(r.x, r.y, r.w, r.h, d.bar / 3, SHEET_BG, Color(0x0A, 0x0C, 0x10));
    d.app_hits.push((r, Target::Exp(BG)));
    // The package picture and the title.
    let mut y = r.y + m;
    if picture {
        let ix = r.x + (r.w - isz) / 2;
        aa_round(ix + isz / 8, y, isz * 3 / 4, isz, isz / 8, Color(0xF2, 0xF3, 0xF6), SHEET_BG);
        let tag = s.file.rsplit('.').next().unwrap_or("").to_ascii_uppercase();
        let tw = framebuffer::text_width(&tag, small, true) + m / 2;
        let (tx, ty) = (r.x + (r.w - tw) / 2, y + isz * 3 / 5);
        aa_round(tx, ty, tw, small.val() + 6, 4, deskicons::PROGRAM_COLOR, Color(0xF2, 0xF3, 0xF6));
        framebuffer::with_console(|c| c.draw_text_sized(tx + m / 4, ty + 3, &tag, colors::TEXT, deskicons::PROGRAM_COLOR, small, true));
        y += isz + m / 2;
    }
    let title = match &s.phase {
        Phase::Done(n) => format!("{n} is installed"),
        Phase::Failed(_) => String::from("Couldn't install it"),
        _ if s.name.trim().is_empty() => String::from("Install a program"),
        _ => format!("Install {}", s.name.trim()),
    };
    let title = super::explorer_fit(&title, big, r.w - 2 * m);
    let tw = framebuffer::text_width(&title, big, true);
    framebuffer::with_console(|c| c.draw_text_sized(r.x + (r.w - tw) / 2, y, &title, colors::TEXT, SHEET_BG, big, true));
    y += big.val() + m;
    let say = |y: usize, t: &str, col: Color| {
        let t = super::explorer_fit(t, small, r.w - 2 * m);
        framebuffer::with_console(|c| c.draw_text_sized(r.x + m, y, &t, col, SHEET_BG, small, false));
    };
    match &s.phase {
        Phase::Ask => {
            say(y, "Name", colors::DIM);
            y += small.val() + gap;
            let fw = r.w - 2 * m;
            aa_round(r.x + m, y, fw, fh, fh / 5, FIELD_BG, SHEET_BG);
            framebuffer::with_console(|c| c.fill_rect(r.x + m + fh / 5, y + fh - 3, fw - 2 * (fh / 5), 2, tint(BLUE)));
            let look = fieldui::Look { size: small, fg: colors::TEXT, bg: Some(FIELD_BG), caret: Some((y + fh / 5, fh * 3 / 5, 2, tint(BLUE))) };
            framebuffer::with_console(|c| fieldui::draw(c, (r.x + m + m / 2, y + (fh - small.val()) / 2), fw.saturating_sub(m), &s.name, false, &look));
            y += fh + m / 2;
            let folder = crate::install::folder_for(s.name.trim());
            say(y, &format!("Goes to \\{folder} on the USB stick. It asks before"), Color(0xC0, 0xC4, 0xCE));
            say(y + line, "using the internet or your files.", Color(0xC0, 0xC4, 0xCE));
            y += 2 * line + m / 2;
            // Keys.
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
            let y = (r.y + r.h - m - fh - gap - fh).min(y);
            let mut x = r.x + m;
            let kw3 = (r.w - 2 * m - 2 * gap) / 3;
            for (t, code) in [("shift", SHIFT), ("space", SPACE), ("delete", DEL)] {
                let bg = if code == SHIFT && s.caps { tint(BLUE) } else { KEY_BG };
                aa_round(x, y, kw3, fh, fh / 5, bg, SHEET_BG);
                let tw = framebuffer::text_width(t, small, false);
                framebuffer::with_console(|c| c.draw_text_sized(x + (kw3 - tw) / 2, y + (fh - small.val()) / 2, t, colors::TEXT, bg, small, false));
                d.app_hits.push((Rect { x, y, w: kw3, h: fh }, Target::Exp(code)));
                x += kw3 + gap;
            }
        }
        Phase::Working(done, total) => {
            say(y, &format!("{} {} from {}", if s.setup { "Installing" } else { "Unpacking" }, s.name.trim(), s.file), Color(0xC0, 0xC4, 0xCE));
            y += line + m / 2;
            let bw = r.w - 2 * m;
            let bh = fh / 3;
            aa_round(r.x + m, y, bw, bh, bh / 2, TRACK, SHEET_BG);
            let f = if *total == 0 { 0 } else { bw * done / total };
            if f >= bh {
                aa_round(r.x + m, y, f, bh, bh / 2, tint(BLUE), TRACK);
            }
            y += bh + m / 2;
            let (left, pct) = if s.setup { (String::from(if crate::install::WIZARD.load(Ordering::Relaxed) { "Follow the steps in the setup window..." } else { "Running the setup program (no questions)..." }), String::new()) } else if *total == 0 { (String::from("Reading the package..."), String::new()) } else { (format!("Unpacking {done} of {total} files..."), format!("{}%", done * 100 / total)) };
            say(y, &left, colors::DIM);
            let pw = framebuffer::text_width(&pct, small, false);
            framebuffer::with_console(|c| c.draw_text_sized(r.x + r.w - m - pw, y, &pct, colors::DIM, SHEET_BG, small, false));
        }
        Phase::Done(_) => {
            say(y, "It's in Applications > Windows programs.", Color(0xC0, 0xC4, 0xCE));
            say(y + line, "Uninstall it there or in the App Manager.", Color(0xC0, 0xC4, 0xCE));
        }
        Phase::Failed(e) => {
            // The error, wrapped over two lines.
            let mut l1 = String::new();
            let mut rest = String::new();
            for word in e.split(' ') {
                if rest.is_empty() && framebuffer::text_width(&format!("{l1} {word}"), small, false) < r.w - 2 * m {
                    if !l1.is_empty() {
                        l1.push(' ');
                    }
                    l1.push_str(word);
                } else {
                    if !rest.is_empty() {
                        rest.push(' ');
                    }
                    rest.push_str(word);
                }
            }
            say(y, &l1, Color(0xF0, 0x70, 0x70));
            say(y + line, &rest, Color(0xF0, 0x70, 0x70));
        }
    }
    // Buttons: Cancel and Install / Installing... / Open and Done / Close.
    let by = r.y + r.h - m - fh;
    let bw = (r.w - 2 * m - m / 2) / 2;
    let ok = !s.name.trim().is_empty();
    let buttons: [(&str, u16, Color); 2] = match &s.phase {
        Phase::Ask => [("Cancel", CANCEL, KEY_BG), ("Install", GO, if ok { tint(BLUE) } else { KEY_BG })],
        Phase::Working(..) => [("Cancel", CANCEL, KEY_BG), ("Installing...", BG, Color(0x2A, 0x4A, 0x80))],
        Phase::Done(_) => [("Done", CANCEL, KEY_BG), ("Open", OPEN, tint(BLUE))],
        Phase::Failed(_) => [("Close", CANCEL, KEY_BG), ("Try Again", GO, tint(BLUE))],
    };
    for (k, (t, code, bg)) in buttons.iter().enumerate() {
        let bx = r.x + m + k * (bw + m / 2);
        aa_round(bx, by, bw, fh, fh / 4, *bg, SHEET_BG);
        let tw = framebuffer::text_width(t, small, true);
        framebuffer::with_console(|c| c.draw_text_sized(bx + (bw - tw) / 2, by + (fh - small.val()) / 2, t, colors::TEXT, *bg, small, true));
        d.app_hits.push((Rect { x: bx, y: by, w: bw, h: fh }, Target::Exp(*code)));
    }
    // Touches go to the first area that holds them: the sheet's buttons and keys
    // before the backgrounds (which only swallow taps around them).
    let (bg, rest): (Vec<_>, Vec<_>) = core::mem::take(&mut d.app_hits).into_iter().partition(|(_, t)| matches!(t, Target::Exp(BG)));
    d.app_hits = rest;
    d.app_hits.extend(bg);
    framebuffer::with_console(|c| c.show_rect(a.x, a.y, a.w, a.h));
}

/// Windows 11's permission prompt for a setup program (mockups install-w11-A/B): a
/// band (blue when the file is signed, amber when not), the question, the program,
/// its publisher, where it comes from and goes, then Yes / No.
fn draw_prompt(d: &mut Desk, s: &Sheet) {
    let a = d.win;
    let (big, small) = (d.big, d.small);
    let m = d.bar / 2;
    let gap = (d.bar / 10).max(3);
    let line = small.val() + small.val() * 3 / 4;
    let fh = d.bar;
    let band = d.bar * 5 / 4;
    let isz = d.bar * 5 / 4;
    let facts = s.facts.as_ref();
    let signed = facts.is_some_and(|f| f.signed);
    let w = (d.bar * 16).min(a.w.saturating_sub(d.bar / 2));
    let h = (band + m + 2 * (big.val() + gap) + m / 2 + isz + m / 2 + 4 * line + if signed { 0 } else { line } + m + fh + m).min(a.h.saturating_sub(d.bar / 4));
    let r = Rect { x: a.x + (a.w - w) / 2, y: a.y + (a.h - h) / 2, w, h };
    aa_round(r.x, r.y, r.w, r.h, d.bar / 3, SHEET_BG, Color(0x0A, 0x0C, 0x10));
    d.app_hits.push((r, Target::Exp(BG)));
    // The band: rounded top, square bottom.
    let band_bg = if signed { Color(0x24, 0x3C, 0x6E) } else { Color(0x6E, 0x50, 0x14) };
    aa_round(r.x, r.y, r.w, band, d.bar / 3, band_bg, Color(0x0A, 0x0C, 0x10));
    framebuffer::with_console(|c| c.fill_rect(r.x, r.y + band / 2, r.w, band - band / 2, band_bg));
    let cs = band * 3 / 5;
    let (cx, cy) = (r.x + m, r.y + (band - cs) / 2);
    let dot = if signed { Color(0x0A, 0x84, 0xFF) } else { Color(0xF0, 0xAA, 0x28) };
    aa_round(cx, cy, cs, cs, cs / 2, dot, band_bg);
    if signed {
        tick(cx + cs / 6, cy + cs / 8, cs * 2 / 3, colors::TEXT);
    } else {
        let tw = framebuffer::text_width("!", big, true);
        framebuffer::with_console(|c| c.draw_text_sized(cx + (cs - tw) / 2, cy + (cs - big.val()) / 2, "!", colors::TEXT, dot, big, true));
    }
    framebuffer::with_console(|c| c.draw_text_sized(cx + cs + m / 2, r.y + (band - big.val()) / 2, "Permission to install", colors::TEXT, band_bg, big, true));
    // The question.
    let mut y = r.y + band + m;
    for q in ["Do you want to allow this app to make", "changes to Zarus OS?"] {
        let q = super::explorer_fit(q, big, r.w - 2 * m);
        framebuffer::with_console(|c| c.draw_text_sized(r.x + m, y, &q, colors::TEXT, SHEET_BG, big, true));
        y += big.val() + gap;
    }
    y += m / 2;
    // The program: a tile with its initials, its name, file and size.
    let product = facts.and_then(|f| f.product.clone()).unwrap_or_else(|| s.name.trim().into());
    let title = match facts.and_then(|f| f.version.clone()) {
        Some(v) if !product.contains(v.as_str()) => format!("{product} {v} Setup"),
        _ => format!("{product} Setup"),
    };
    let initials: String = product.split_whitespace().filter_map(|w| w.chars().next()).filter(|c| c.is_alphanumeric()).take(2).collect::<String>().to_uppercase();
    aa_round(r.x + m, y, isz, isz, isz / 5, deskicons::PROGRAM_COLOR, SHEET_BG);
    let tw = framebuffer::text_width(&initials, small, true);
    framebuffer::with_console(|c| c.draw_text_sized(r.x + m + (isz - tw) / 2, y + (isz - small.val()) / 2, &initials, colors::TEXT, deskicons::PROGRAM_COLOR, small, true));
    let tx = r.x + m + isz + m / 2;
    let tmax = r.x + r.w - m - tx;
    let t = super::explorer_fit(&title, small, tmax);
    let size = facts.map_or(String::new(), |f| format!("   {}", crate::files::size_text(f.size)));
    let sub = super::explorer_fit(&format!("{}{size}", s.file), small, tmax);
    framebuffer::with_console(|c| {
        c.draw_text_sized(tx, y + isz / 2 - small.val() - gap / 2, &t, colors::TEXT, SHEET_BG, small, true);
        c.draw_text_sized(tx, y + isz / 2 + gap / 2, &sub, colors::DIM, SHEET_BG, small, false);
    });
    y += isz + m / 2;
    // The facts.
    let amber = Color(0xFF, 0xC8, 0x5A);
    // Verified: the name comes from the checked certificate. Otherwise it is only what
    // the file says about itself.
    let problem = facts.and_then(|f| f.sig_problem.as_ref());
    let publisher = match (facts.and_then(|f| f.publisher.clone()), signed, problem) {
        (Some(p), true, _) => (p, colors::TEXT),
        (Some(p), false, Some(_)) => (format!("{p} (signature not trusted)"), amber),
        (Some(p), false, None) => (format!("{p} (not signed)"), amber),
        (None, _, _) => (String::from("Unknown"), amber),
    };
    let pub_key = if signed { "Verified publisher" } else { "Publisher" };
    let from = s.path.rsplit_once('\\').map_or(String::from("the USB stick"), |(dir, _)| format!("\\{dir} on the USB stick"));
    let rows = [
        (pub_key, publisher.0, publisher.1),
        ("From", from, colors::TEXT),
        ("Goes to", format!("\\{}", crate::install::folder_for(s.name.trim())), colors::TEXT),
        ("Access", String::from("Its own folder; asks before internet or your files"), colors::TEXT),
    ];
    let kx = r.x + m + framebuffer::text_width(pub_key, small, false) + m;
    for (k, v, col) in rows {
        let v = super::explorer_fit(&v, small, r.x + r.w - m - kx);
        framebuffer::with_console(|c| {
            c.draw_text_sized(r.x + m, y, k, colors::DIM, SHEET_BG, small, false);
            c.draw_text_sized(kx, y, &v, col, SHEET_BG, small, false);
        });
        y += line;
    }
    if !signed {
        let warn = match problem {
            Some(why) => format!("Signature check failed: {why}."),
            None => String::from("Only allow it if you trust where this file came from."),
        };
        let t = super::explorer_fit(&warn, small, r.w - 2 * m);
        framebuffer::with_console(|c| c.draw_text_sized(r.x + m, y, &t, amber, SHEET_BG, small, false));
    }
    // Yes / No.
    let by = r.y + r.h - m - fh;
    let bw = (r.w - 2 * m - m / 2) / 2;
    for (k, (t, code, bg)) in [("Yes", GO, tint(BLUE)), ("No", CANCEL, KEY_BG)].into_iter().enumerate() {
        let bx = r.x + m + k * (bw + m / 2);
        aa_round(bx, by, bw, fh, fh / 4, bg, SHEET_BG);
        let tw = framebuffer::text_width(t, small, true);
        framebuffer::with_console(|c| c.draw_text_sized(bx + (bw - tw) / 2, by + (fh - small.val()) / 2, t, colors::TEXT, bg, small, true));
        d.app_hits.push((Rect { x: bx, y: by, w: bw, h: fh }, Target::Exp(code)));
    }
    let (bg, rest): (Vec<_>, Vec<_>) = core::mem::take(&mut d.app_hits).into_iter().partition(|(_, t)| matches!(t, Target::Exp(BG)));
    d.app_hits = rest;
    d.app_hits.extend(bg);
    framebuffer::with_console(|c| c.show_rect(a.x, a.y, a.w, a.h));
}

/// A tick mark in a box of size `s` at (x, y).
fn tick(x: usize, y: usize, s: usize, c: Color) {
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

fn type_char(s: &mut Sheet, ch: Option<char>) {
    match ch {
        Some(c) => s.name.insert(c),
        None => s.name.back(),
    }
}

/// Start unpacking (own thread); progress comes back through `say`.
fn begin(s: &mut Sheet) {
    if s.name.trim().is_empty() {
        return;
    }
    if s.setup && !storeapp::wine_or_offer() {
        s.phase = Phase::Failed(String::from("It needs the add-on \"Windows programs\" from zStore."));
        return;
    }
    s.phase = Phase::Working(0, 0);
    let (path, name) = (s.path.clone(), String::from(s.name.trim()));
    // A setup program names itself ("Hello Test") unless the name was changed here.
    let ask_name = !(s.setup && name == s.suggested);
    let _ = crate::sched::spawn(move || {
        let say = |t: &str| {
            // "Unpacking 18 of 42 files"
            let nums: Vec<usize> = t.split(' ').filter_map(|w| w.parse().ok()).collect();
            if let (Some(&a), Some(&b)) = (nums.first(), nums.get(1)) {
                if let Some(s) = SHEET.lock().as_mut() {
                    s.phase = Phase::Working(a, b);
                }
                redraw();
            }
        };
        let r = crate::install::install(&path, ask_name.then_some(name.as_str()), &say);
        crate::println!("install {path} as {name}: {}", match &r {
            Ok(a) => format!("ok, \\{}\\{}", a.dir, a.exe),
            Err(e) => e.clone(),
        });
        if let Some(s) = SHEET.lock().as_mut() {
            s.phase = match r {
                Ok(a) => Phase::Done(a.name),
                Err(e) if e == "stopped" => Phase::Failed(String::from("Stopped. Nothing was left behind.")),
                Err(e) => Phase::Failed(e),
            };
        }
        redraw();
    });
}

/// A tap on the sheet. Returns true when Files should be drawn again.
pub(super) fn tap(code: u16) -> bool {
    let mut g = SHEET.lock();
    let Some(s) = g.as_mut() else { return false };
    match code {
        CANCEL => {
            if matches!(s.phase, Phase::Working(..)) {
                crate::install::CANCEL.store(true, Ordering::Relaxed);
                return false;
            }
            drop(g);
            close();
        }
        GO if matches!(s.phase, Phase::Ask | Phase::Failed(_)) => begin(s),
        OPEN => {
            if let Phase::Done(n) = &s.phase {
                super::run_program(n);
            }
            drop(g);
            close();
        }
        _ if s.phase != Phase::Ask || s.setup => return false,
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
pub(super) fn key(key: crate::xhci::Key) -> bool {
    use crate::xhci::Key;
    let code = {
        let mut g = SHEET.lock();
        let Some(s) = g.as_mut() else { return false };
        match key {
            Key::Enter => Some(match s.phase {
                Phase::Done(_) => OPEN,
                Phase::Working(..) => BG,
                _ => GO,
            }),
            Key::Escape => Some(CANCEL),
            _ => {
                if s.phase == Phase::Ask && !s.setup {
                    fieldui::press(&mut s.name, key);
                }
                None
            }
        }
    };
    let _ = crate::sched::spawn(move || {
        if let Some(c) = code {
            tap(c);
        }
        super::filesapp::redraw();
    });
    true
}
