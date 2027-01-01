//! The Text Editor (`View::Editor`): text files in tabs, with find and replace by
//! pattern (regex).
//!
//! The editor itself is a program, EDITOR.EXE (apps/editor, in \ZARUS\ beside the
//! kernel): a 50 MB log needs more memory than the kernel has. Its window is progwin.rs's
//! work, its Open window progopen.rs's; this adds keys, menu commands and files.

use super::*;
use crate::files::{self, FileRef, Location, Source};
use crate::user::applink;
use progopen::{EDITOR as OPEN, lasting, resolve};
use progwin::ProgWin;

/// The dock / `TILES` index of the editor.
pub(super) const TILE: usize = 15;
/// Where new texts are saved unless another folder is picked.
pub(super) const FOLDER: &str = "Documents";
/// Largest file opened: the program holds it, and what was changed in it.
const FILE_MAX: u64 = 256 << 20;

pub(crate) static WIN: ProgWin = ProgWin::new(progwin::Def {
    index: 1,
    view: View::Editor,
    tile: TILE,
    exe: "EDITOR.EXE",
    file: crate::sysfiles::EDITOR,
    word: "edit",
    stopped: "The Text Editor stopped working. Changes that weren't saved are lost; the files are as they were last saved.",
    quit: || GIVEN.lock().clear(),
    ending: || (),
    put_by: put_by,
});

/// The program is about to be ended for its memory: its files wait for it to start again.
/// False: something in it is in no file.
fn put_by() -> bool {
    let mut files: Vec<(bool, String, String)> = Vec::new();
    for l in WIN.lines("tab ") {
        let p: Vec<&str> = l.split('\t').collect();
        let [to, name, top, line, front] = p[..] else { return false };
        files.push((front == "1", String::from(to), format!("{name}\t{top}\t{line}")));
    }
    if WIN.line("loose ") != "0" || !files.iter().all(|(_, to, name)| is_there(to, name.split('\t').next().unwrap_or(""))) {
        return false;
    }
    // The tab in front once more at the end: opening it again brings it to the front.
    files.extend(files.iter().find(|f| f.0).cloned());
    GIVEN.lock().extend(files.into_iter().map(|(_, to, name)| (to, name)));
    true
}

/// Is file `name` still in the folder at `to`?
fn is_there(to: &str, name: &str) -> bool {
    let drives = files::drives();
    let Ok((k, path)) = resolve(to, &drives) else { return false };
    files::list_at(&drives[k], &path).is_ok_and(|(_, items)| items.iter().any(|i| !i.dir && i.name.eq_ignore_ascii_case(name)))
}

/// Files on their way from Files: the lasting address of the folder, and the name (after
/// it, where the file was open before: the first line shown and the caret's).
static GIVEN: Mutex<alloc::collections::VecDeque<(String, String)>> = Mutex::new(alloc::collections::VecDeque::new());

/// Files that hold no text: the Open window leaves them out.
#[rustfmt::skip]
const NOT_TEXT: [&str; 52] = [
    "exe", "dll", "sys", "efi", "bin", "msi", "msix", "appx", "lib", "obj", "o", "a", "so", "pdb", "class", "jar", "pyc", "wasm",
    "png", "jpg", "jpeg", "bmp", "gif", "webp", "ico", "psd", "psb", "ora", "tif", "heic",
    "mp3", "wav", "ogg", "flac", "m4a", "mp4", "avi", "mov", "mkv", "webm",
    "zip", "7z", "gz", "cab", "iso", "rar",
    "ttf", "otf", "pdf", "docx", "xlsx", "pptx",
];
/// And those that surely do: a tap on Open in Files edits them.
#[rustfmt::skip]
const TEXT: [&str; 52] = [
    "txt", "log", "md", "ini", "cfg", "conf", "inf", "json", "xml", "nsh", "csv", "tsv", "rs", "py", "sh", "toml", "yaml", "yml",
    "java", "kt", "kts", "gradle", "properties", "c", "h", "cpp", "hpp", "cs", "js", "ts", "jsx", "tsx", "css", "scss", "html", "htm",
    "sql", "go", "rb", "php", "lua", "pl", "bat", "cmd", "ps1", "vbs", "reg", "srt", "tex", "diff", "patch", "pem",
];

fn ext(name: &str) -> String {
    name.rsplit_once('.').map_or(String::new(), |(_, e)| e.to_ascii_lowercase())
}

/// Could `name` be a text file?
pub(super) fn can_open(name: &str) -> bool {
    !NOT_TEXT.contains(&ext(name).as_str())
}

/// Is `name` a text file for sure?
pub(super) fn is_text(name: &str) -> bool {
    TEXT.contains(&ext(name).as_str())
}

/// A key from a physical keyboard. The editor takes every shortcut but the desktop's own
/// (with the Windows key or Alt, and the F keys it has no use for).
pub(super) fn key(key: crate::xhci::Key) -> bool {
    use crate::xhci::{Key, MOD_ALT, MOD_CTRL, MOD_SHIFT, MOD_WIN, MODS_HELD};
    let held = MODS_HELD.load(Ordering::Relaxed) & (MOD_CTRL | MOD_SHIFT);
    // (The keyboard sends these as plain keys, whatever is held with them.)
    let key = match key {
        Key::Enter if held != 0 => Key::Shortcut(held, 0x28),
        Key::Tab if held != 0 => Key::Shortcut(held, 0x2B),
        k => k,
    };
    let c = match key {
        Key::Shortcut(mods, code) => {
            // F1 to F12 but F2, F3 and F6; Print Screen; Escape with Ctrl. Alt+Shift+arrows
            // select a block.
            let block = mods == MOD_ALT | MOD_SHIFT && matches!(code, 0x4F..=0x52);
            if mods & (MOD_WIN | MOD_ALT) != 0 && !block || matches!(code, 0 | 0x29 | 0x3A | 0x3D | 0x3E | 0x40..=0x46) {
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
    WIN.send(applink::EV_KEY, c as i32);
    true
}

/// A menu command by its label. The order is `Cmd::ALL` in apps/editor/src/ui.rs.
pub(super) fn command(label: &str) {
    #[rustfmt::skip]
    const ALL: [&str; 41] = [
        "New Tab", "Open...", "Save", "Save As...", "Save All", "Close Tab", "Undo", "Redo", "Cut", "Copy", "Paste", "Select All",
        "Find...", "Replace...", "Find Next", "Find Previous", "Go to Line...", "Word Wrap", "Side Panel", "Zoom In", "Zoom Out", "Actual Size",
        "Windows Line Ends", "Unix Line Ends", "Save as UTF-8", "Pattern Help", "Find in Files...", "Column Selection",
        "Upper Case", "Lower Case", "Title Case", "Sort Lines A to Z", "Sort Lines Z to A", "Remove Duplicate Lines", "Bookmark", "Next Bookmark",
        "Previous Bookmark", "Clear Bookmarks", "Matching Bracket", "Split View", "Other Side",
    ];
    if let Some(n) = ALL.iter().position(|l| *l == label) {
        WIN.send(applink::EV_COMMAND, n as i32);
    }
}

/// Can menu row `label` be used now?
pub(super) fn can(label: &str) -> bool {
    match label {
        "Undo" => WIN.line("undo ") == "1",
        "Redo" => WIN.line("redo ") == "1",
        "Cut" | "Copy" => WIN.line("selected ") == "1",
        "Paste" => crate::clipboard::has_text(),
        "Next Bookmark" | "Previous Bookmark" | "Clear Bookmarks" => WIN.line("marks ") != "0",
        "Other Side" => WIN.line("split ") == "1",
        _ => true,
    }
}

/// Files' Open and "Edit in Text Editor": open item `k` of the folder there. On its own
/// thread (it uses the drive).
pub(super) fn edit(k: usize) {
    match progopen::picked(k) {
        Ok(f) => GIVEN.lock().push_back(f),
        Err(e) => return notify(Some(TILE), "Text Editor", &e),
    }
    show(View::Editor);
    if WIN.link.pid() != 0 {
        WIN.send(applink::EV_GIVEN, 0);
    }
}

/// The next file from Files: address and name.
pub(crate) fn given() -> Option<(String, String)> {
    GIVEN.lock().pop_front()
}

/// File `name` at address `to`: its folder's lasting address, its size, and its bytes a
/// piece at a time (None: it is empty). `quiet`: it doesn't go among the latest files.
pub(crate) fn open(to: &str, name: &str, quiet: bool) -> Result<(String, usize, Option<files::Pieces>), String> {
    let drives = files::drives();
    let (k, path) = resolve(to, &drives)?;
    let d = &drives[k];
    let (dir, items) = files::list_at(d, &path)?;
    let i = items.iter().find(|i| !i.dir && i.name.eq_ignore_ascii_case(name)).ok_or_else(|| format!("\"{name}\" isn't there any more."))?;
    if i.size > FILE_MAX {
        return Err(format!("\"{name}\" is too large (up to {} MB).", FILE_MAX >> 20));
    }
    let start = d.start.map_err(String::from)?;
    let f = FileRef { source: d.source, start, name: i.name.clone(), dir: false, size: i.size, first: i.first, parent: dir, cut: false };
    let bytes = if i.size == 0 { None } else { Some(files::pieces(&f)?) };
    if !quiet {
        OPEN.used(d.source, start, &joined(&path, &i.name));
    }
    Ok((lasting(d, &path), i.size as usize, bytes))
}

fn joined(path: &str, name: &str) -> String {
    if path.is_empty() { String::from(name) } else { format!("{path}/{name}") }
}

/// The disk of a drive that can be written to.
fn writable(d: &Location) -> Result<(usize, u64), String> {
    match (d.source, d.start) {
        (Source::Usb(disk), Ok(start)) => Ok((disk, start)),
        (Source::Ssd, _) => Err(format!("\"{}\" can only be read. Save As puts the file on another drive.", d.name)),
        (_, Err(e)) => Err(String::from(e)),
    }
}

/// The files of the folder walked last (None: a folder), for Find in Files.
static WALKED: Mutex<Vec<Option<FileRef>>> = Mutex::new(Vec::new());

/// Everything in the folder at `to`, lines as in progopen.rs, all with lasting addresses.
/// What belongs to the system isn't searched, nor is the Recycle Bin.
pub(crate) fn walk(to: &str) -> Result<String, String> {
    let drives = files::drives();
    let (k, path) = resolve(to, &drives)?;
    let d = &drives[k];
    let start = d.start.map_err(String::from)?;
    let (dir, items) = files::list_at(d, &path)?;
    let here = lasting(d, &path);
    let (mut text, mut rows) = (String::new(), Vec::new());
    for i in items {
        if i.name.contains(char::is_control) || path.is_empty() && crate::recycle::protected(&[], &i.name) {
            continue;
        }
        if i.dir {
            text.push_str(&format!("folder\t0\t\t{}\t{}\n", i.name, lasting(d, &joined(&path, &i.name))));
            rows.push(None);
        } else {
            let kind = if can_open(&i.name) { "file" } else { "other" };
            text.push_str(&format!("{kind}\t{}\t\t{}\t{here}\n", i.size, i.name));
            rows.push(Some(FileRef { source: d.source, start, name: i.name, dir: false, size: i.size, first: i.first, parent: dir, cut: false }));
        }
    }
    *WALKED.lock() = rows;
    Ok(text)
}

/// File `k` of that folder: its size, and its bytes (None: it is empty).
pub(crate) fn walked(k: usize) -> Option<(usize, Option<files::Pieces>)> {
    let f = WALKED.lock().get(k)?.clone().filter(|f| f.size <= FILE_MAX)?;
    let bytes = if f.size == 0 { None } else { Some(files::pieces(&f).ok()?) };
    Some((f.size as usize, bytes))
}

/// Save a file of `len` bytes as `name` in the folder at `to`; `over`: one with that name
/// may be replaced; `quiet`: it doesn't go among the latest files. The new bytes are all on the drive before the name points at them, so
/// the old file stays whole if anything goes wrong. `piece(from, out)` copies its bytes.
/// Returns the folder's lasting address.
pub(crate) fn save(to: &str, name: &str, (over, quiet): (bool, bool), len: usize, piece: impl Fn(usize, &mut [u8])) -> Result<String, String> {
    let drives = files::drives();
    let (k, path) = resolve(to, &drives)?;
    let d = &drives[k];
    let (disk, start) = writable(d)?;
    if name.is_empty() || name.chars().any(|c| "\\/:*?\"<>|".contains(c) || c < ' ') {
        return Err(String::from("A file's name can't have any of these: \\ / : * ? \" < > |"));
    }
    let folders: Vec<String> = path.split('/').filter(|p| !p.is_empty()).map(String::from).collect();
    if crate::recycle::protected(&folders, name) {
        return Err(format!("\"{name}\" is a system file and stays as it is."));
    }
    let v = crate::fat::Volume::open_at(disk, start)?;
    let mut dir = v.folder(0);
    for (n, part) in folders.iter().enumerate() {
        dir = match v.find_name(dir, part)? {
            Some(e) if e.is_dir => v.folder(e.first),
            Some(_) => return Err(format!("\"{part}\" is a file, not a folder.")),
            None if n == 0 && folders.len() == 1 && part.eq_ignore_ascii_case(FOLDER) => v.folder(v.create_dir_in(dir, part)?.first),
            None => return Err(String::from("This folder isn't there any more.")),
        };
    }
    let e = match v.find_name(dir, name)? {
        Some(e) if e.is_dir => return Err(format!("\"{name}\" is a folder.")),
        Some(_) if !over => return Err(String::from("There is a file with this name already.")),
        Some(e) => e,
        None => v.create_file_in(dir, name)?,
    };
    v.replace_with(&e.entry(), len, piece, |_| {})?;
    files::refresh_here();
    files_changed();
    if !quiet {
        OPEN.used(d.source, start, &joined(&path, name));
        crate::println!("[edit] saved {} ({len} bytes)", joined(&path, name));
    }
    Ok(lasting(d, &path))
}
