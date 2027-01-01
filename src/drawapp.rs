//! The Draw app (`View::Draw`): a paint and photo editor.
//!
//! Its engine and everything inside its window are a program, DRAW.EXE (apps/draw,
//! in \ZARUS\ beside the kernel): a photo needs more memory than the kernel has,
//! and fast decimal maths. The program draws into a surface that never becomes a
//! window (user/gui.rs) and presents the parts it changed; progwin.rs copies them to
//! the screen and hands the program fingers; this adds keys, menu commands and files.

use super::*;
use crate::files::FileRef;
use crate::user::applink::{self as link, Event};
use progopen::DRAW as OPEN;
use progwin::ProgWin;

/// The dock / `TILES` index of Draw.
pub(super) const TILE: usize = 2;
/// Where drawings are saved, on the stick (or Zarus OS's part of the SSD).
pub(super) const FOLDER: &str = "Pictures";
/// And PDF files.
const PDFS: &str = "Documents";
/// Largest picture file read: anything Draw could save opens again.
const FILE_MAX: usize = link::SAVE_MAX;
/// Largest picture put on the clipboard (pixels): it stays in the kernel's memory.
const COPY_MAX: usize = 12_000_000;

pub(crate) static WIN: ProgWin = ProgWin::new(progwin::Def {
    index: 0,
    view: View::Draw,
    tile: TILE,
    exe: "DRAW.EXE",
    file: crate::sysfiles::DRAW,
    word: "draw",
    stopped: "Draw stopped working. Open it again to start a new drawing.",
    quit: || {
        *GIVEN.lock() = None;
        BACK.lock().clear();
    },
    ending: || (),
    put_by: put_by,
});

/// The picture open in Draw, as the file it is in: its address in Recent, and its first
/// cluster and size then. None: it is in no file as it is.
static OPEN_NOW: Mutex<Option<(String, u32, u64)>> = Mutex::new(None);
/// The file read last, which may become it.
static READ: Mutex<Option<FileRef>> = Mutex::new(None);

/// The program is about to be ended for its memory: its picture waits for it to start
/// again. False: it isn't in a file, or not as it was.
fn put_by() -> bool {
    match WIN.line("file ").as_str() {
        "new" => true, // nothing was done in it
        "" | "none" => false,
        how => {
            let Some((line, first, size)) = OPEN_NOW.lock().clone() else { return false };
            let Some(f) = OPEN.find(&line).filter(|f| (f.first, f.size) == (first, size)) else { return false };
            *BACK.lock() = String::from(how);
            *GIVEN.lock() = Some(f);
            true
        }
    }
}

/// The program has the picture it read last.
pub(crate) fn has_picture() {
    let f = READ.lock().take();
    *OPEN_NOW.lock() = f.and_then(|f| OPEN.last().filter(|l| l.ends_with(&f.name)).map(|l| (l, f.first, f.size)));
}

/// What the program said about the picture in `GIVEN` when it was put by ("": it comes from
/// Files).
static BACK: Mutex<String> = Mutex::new(String::new());

/// A picture from Files' "Edit in Draw".
static GIVEN: Mutex<Option<FileRef>> = Mutex::new(None);

/// A key without Ctrl or Alt; or, where text is typed, one that moves or edits.
pub(super) fn key(key: crate::xhci::Key) -> bool {
    use crate::xhci::{Key, MOD_CTRL, MOD_SHIFT, MODS_HELD};
    let key = match key {
        Key::Up | Key::Down if MODS_HELD.load(Ordering::Relaxed) & (MOD_CTRL | MOD_SHIFT) == MOD_SHIFT => {
            Key::Shortcut(MOD_SHIFT, if key == Key::Up { 0x52 } else { 0x51 })
        }
        k => k,
    };
    if let Key::Shortcut(mods, code) = key {
        // (Reading a PDF: Home, Page Up, Delete, End, Page Down.)
        let paging = reading() && mods == 0 && matches!(code, 0x4A..=0x4E);
        if !typing() && WIN.line("sheet ") != "open" && !paging {
            return false;
        }
        WIN.link.push(Event { kind: link::EV_KEY, b: 1 << 16 | (mods as i32) << 8 | code as i32, ..Default::default() });
        return true;
    }
    let c = match key {
        Key::Char(c) => c,
        Key::Enter => '\r',
        Key::Escape => '\u{1b}',
        Key::Backspace => '\u{8}',
        Key::Left => '\u{2190}',
        Key::Up => '\u{2191}',
        Key::Right => '\u{2192}',
        Key::Down => '\u{2193}',
        _ => return false,
    };
    // (Bit 17: a suggested word is typed. The on-screen keys stay.)
    WIN.link.push(Event { kind: link::EV_KEY, a: c as i32, b: (wordbar::ours() as i32) << 17, ..Default::default() });
    true
}

/// A menu command by its label. The order is `Cmd::ALL` in apps/draw/src/ui.rs.
pub(super) fn command(label: &str) {
    // (Clearing keeps to the selected part.)
    let label = if label == "Erase Selected" { "Clear Layer" } else { label };
    #[rustfmt::skip]
    const ALL: [&str; 38] = [
        "New...", "Open...", "Save", "Undo", "Redo", "Copy Picture", "Paste", "Clear Layer", "Zoom In", "Zoom Out", "Fit to Window", "Actual Size",
        "Save As...", "New Layer", "Duplicate Layer", "Merge Down", "Move Up", "Move Down", "Add Mask", "Delete Layer",
        "Crop and Straighten", "Resize...", "Rotate Right", "Rotate Left", "Flip Left to Right", "Flip Top to Bottom", "Light and Colour", "Curves", "Levels",
        "Select All", "Deselect", "Invert Selection", "Copy to New Layer", "Cut to New Layer", "Mask from Selection", "Fill with Colour", "Cut", "Find...",
    ];
    if let Some(n) = ALL.iter().position(|l| *l == label) {
        WIN.send(link::EV_COMMAND, n as i32);
    }
}

pub(super) fn can(undo: bool) -> bool {
    WIN.line(if undo { "undo " } else { "redo " }) == "1"
}

/// Part of the picture is selected.
pub(super) fn selected() -> bool {
    WIN.line("selected ") == "1"
}

/// A PDF is open, not a picture.
pub(super) fn reading() -> bool {
    WIN.line("pdf ") == "1"
}

/// Text is being typed on the picture.
pub(super) fn typing() -> bool {
    WIN.line("typing ") == "1"
}

// ---- files and the clipboard, for the program ----

pub(super) fn picture_name(n: &str) -> bool {
    let n = n.to_ascii_lowercase();
    [".png", ".jpg", ".jpeg", ".bmp"].iter().any(|e| n.ends_with(e)) || layered_name(&n)
}

/// A picture with layers (OpenRaster, Photoshop) or a PDF, which only Draw opens.
pub(super) fn layered_name(n: &str) -> bool {
    let n = n.to_ascii_lowercase();
    [".ora", ".psd", ".psb", ".pdf"].iter().any(|e| n.ends_with(e))
}

/// A picture's file on its way to the program, read a piece at a time: it may be larger
/// than what the kernel could hold.
pub(crate) struct Opened {
    /// What comes first: its name and a line end, for one from Files.
    head: Vec<u8>,
    file: crate::files::Pieces,
}

impl Opened {
    pub(crate) fn len(&self) -> usize {
        self.head.len() + self.file.size as usize
    }

    /// Up to `n` bytes from `at` on.
    pub(crate) fn read(&self, at: usize, n: usize) -> Result<Vec<u8>, String> {
        let mut out: Vec<u8> = self.head.iter().skip(at).take(n).copied().collect();
        if out.len() < n {
            let from = at + out.len() - self.head.len();
            out.extend_from_slice(&self.file.read(from as u64, n - out.len())?);
        }
        Ok(out)
    }
}

/// Picture `k` of the last list (`GIVEN_PICTURE`: the one from Files, its name first).
pub(crate) fn open_picture(k: u64) -> Result<Opened, String> {
    let (f, given) = match k {
        lzapp::draw::GIVEN_PICTURE => (GIVEN.lock().take().ok_or("There is no picture.")?, true),
        k => (OPEN.row(k as usize).ok_or("That picture isn't there any more.")?, false),
    };
    small_enough(&f)?;
    let back = if given { core::mem::take(&mut *BACK.lock()) } else { String::new() };
    let head = match (given, back.is_empty()) {
        (false, _) => Vec::new(),
        (true, true) => format!("{}\n", f.name).into_bytes(),
        (true, false) => format!("{}\t{back}\n", f.name).into_bytes(),
    };
    let file = crate::files::pieces(&f)?;
    *READ.lock() = Some(f);
    Ok(Opened { head, file })
}

fn small_enough(f: &FileRef) -> Result<(), String> {
    if f.size as usize > FILE_MAX {
        return Err(format!("This file is too large (up to {} MB).", FILE_MAX >> 20));
    }
    Ok(())
}

/// Save a file of `len` bytes as `name` in the Pictures folder (a PDF: in Documents): over the old file if `again`, else
/// under a free name like it. Returns "ok", folder and name, tabs between.
/// `piece(from, out)` copies its bytes.
pub(crate) fn save(name: &str, again: bool, len: usize, piece: impl Fn(usize, &mut [u8])) -> Result<String, String> {
    let folder = if name.to_ascii_lowercase().ends_with(".pdf") { PDFS } else { FOLDER };
    let (disk, start) = crate::files::stick().ok_or("There is no drive to save on.")?;
    let v = crate::fat::Volume::open_at(disk, start)?;
    let root = v.folder(0);
    let dir = match v.find_name(root, folder)? {
        Some(e) if e.is_dir => v.folder(e.first),
        Some(_) => return Err(format!("\"{folder}\" is a file, not a folder.")),
        None => v.folder(v.create_dir_in(root, folder)?.first),
    };
    let name: String = name.chars().filter(|c| !"\\/:*?\"<>|".contains(*c) && *c >= ' ').take(120).collect();
    let (stem, ext) = name.rsplit_once('.').unwrap_or((name.as_str(), "png"));
    let mut pick = name.clone();
    let mut old = v.find_name(dir, &pick)?;
    let mut n = 2;
    while old.is_some() && !again {
        pick = format!("{stem} {n}.{ext}");
        old = v.find_name(dir, &pick)?;
        n += 1;
    }
    let e = match old {
        Some(e) if !e.is_dir => e,
        Some(_) => return Err(format!("\"{pick}\" is a folder.")),
        None => v.create_file_in(dir, &pick)?,
    };
    v.replace_with(&e.entry(), len, piece, |_| {})?;
    crate::files::refresh_here();
    files_changed();
    OPEN.used(crate::files::Source::Usb(disk), start, &format!("{folder}/{pick}"));
    *OPEN_NOW.lock() = v.find_name(dir, &pick)?.and_then(|e| OPEN.last().map(|l| (l, e.first, e.size as u64)));
    crate::println!("[draw] saved {folder}\\{pick} ({} KB)", len / 1024);
    Ok(format!("ok\t{folder}\t{pick}"))
}

/// The finished picture (0x??RRGGBB, `w` x `h`) onto the clipboard.
/// `piece(byte offset, bytes)` reads it from the program. False: too large.
pub(crate) fn copy(w: usize, h: usize, piece: impl Fn(u64, u64) -> Option<Vec<u8>>) -> bool {
    let swap = progwin::swapped();
    let mut out = Vec::new();
    let Some(n) = w.checked_mul(h).filter(|&n| n > 0 && n <= COPY_MAX) else { return false };
    if out.try_reserve_exact(n).is_err() {
        return false;
    }
    while out.len() < n {
        let Some(px) = piece(out.len() as u64 * 4, (n - out.len()).min(1 << 18) as u64 * 4) else { return false };
        out.extend(px.chunks_exact(4).map(|c| {
            let p = u32::from_le_bytes([c[0], c[1], c[2], 0]);
            if swap { progwin::turned(p) } else { p }
        }));
    }
    crate::clipboard::set_picture(crate::clipboard::Picture { w, h, px: out });
    true
}

/// The clipboard's picture as 0x00RRGGBB bytes.
pub(crate) fn paste() -> Option<(usize, usize, Vec<u8>)> {
    let Some(crate::clipboard::Clip::Picture(p)) = crate::clipboard::get() else { return None };
    let swap = progwin::swapped();
    let px = p.px.iter().flat_map(|&v| (if swap { progwin::turned(v) } else { v & 0xFF_FFFF }).to_le_bytes()).collect();
    Some((p.w, p.h, px))
}

/// Files' "Edit in Draw": open `f` there. On its own thread (it uses the drive).
pub(super) fn edit(f: FileRef) {
    if let Err(e) = small_enough(&f) {
        return notify(Some(TILE), "Draw", &e);
    }
    OPEN.used_file(&f);
    BACK.lock().clear();
    WIN.put_by_no_more();
    *GIVEN.lock() = Some(f);
    show(View::Draw);
    if WIN.link.pid() != 0 {
        WIN.send(link::EV_GIVEN, 0);
    }
}
