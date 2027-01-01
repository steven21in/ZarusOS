//! The clipboard (text or a picture, shared by every app) and screenshots.
//!
//! Screenshots are saved to the stick's top folder as SHOTnnnn.PNG (8-bit RGB,
//! zlib from miniz_oxide), so they open on any PC.

use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU32, Ordering};
use spin::Mutex;

pub use crate::pictures::{Picture, png, read_png};

#[derive(Clone)]
pub enum Clip {
    Text(String),
    Picture(Picture),
    /// Files or folders copied (or cut) in Files (several after Select All).
    File(Vec<crate::files::FileRef>),
}

static CLIP: Mutex<Option<Clip>> = Mutex::new(None);
/// How often something was put there.
static CHANGES: AtomicU32 = AtomicU32::new(0);

fn put(c: Clip) {
    *CLIP.lock() = Some(c);
    CHANGES.fetch_add(1, Ordering::Relaxed);
    // (Can Files paste now?)
    crate::desktop::files_changed();
}

/// Grows each time something is copied.
pub fn changes() -> u32 {
    CHANGES.load(Ordering::Relaxed)
}

pub fn set_text(t: &str) {
    if !t.is_empty() {
        put(Clip::Text(String::from(t)));
    }
}

pub fn set_picture(p: Picture) {
    put(Clip::Picture(p));
}

pub fn set_file(f: Vec<crate::files::FileRef>) {
    put(Clip::File(f));
}

/// Empty the clipboard (after a cut file was pasted, like Windows).
pub fn clear() {
    *CLIP.lock() = None;
    crate::desktop::files_changed();
}

/// Is a file or folder on the clipboard?
pub fn has_file() -> bool {
    matches!(*CLIP.lock(), Some(Clip::File(_)))
}

/// Is text on the clipboard?
pub fn has_text() -> bool {
    matches!(*CLIP.lock(), Some(Clip::Text(_)))
}

/// Is a picture on the clipboard?
pub fn has_picture() -> bool {
    matches!(*CLIP.lock(), Some(Clip::Picture(_)))
}

pub fn get() -> Option<Clip> {
    CLIP.lock().clone()
}

/// The clipboard, for text boxes.
pub struct Board;

impl crate::field::Clip for Board {
    fn get(&mut self) -> Option<String> {
        match get()? {
            Clip::Text(t) => Some(t),
            // The names go in, like pasting a file into Notepad's Open box.
            Clip::File(f) => Some(f.iter().map(|f| f.name.as_str()).collect::<Vec<_>>().join(" ")),
            Clip::Picture(_) => None,
        }
    }
    fn set(&mut self, text: &str) {
        set_text(text);
    }
}

/// What the clipboard holds, in a few words (for the `clip` command).
pub fn describe() -> String {
    match CLIP.lock().as_ref() {
        None => String::from("empty"),
        Some(Clip::Text(t)) => alloc::format!("text, {} characters: {}", t.chars().count(), t.chars().take(60).collect::<String>()),
        Some(Clip::Picture(p)) => alloc::format!("picture {} x {}", p.w, p.h),
        Some(Clip::File(f)) => match f.as_slice() {
            [one] => alloc::format!("{} \"{}\"{}", if one.dir { "folder" } else { "file" }, one.name, if one.cut { " (cut)" } else { "" }),
            many => alloc::format!("{} items{}", many.len(), if many.first().is_some_and(|f| f.cut) { " (cut)" } else { "" }),
        },
    }
}

// ---- PNG ----

// ---- screenshots on the stick ----

fn shot_name(n: u32) -> [u8; 11] {
    let mut name = *b"SHOT0000PNG";
    let mut v = n;
    for i in (4..8).rev() {
        name[i] = b'0' + (v % 10) as u8;
        v /= 10;
    }
    name
}

/// "SHOT0003.PNG" for showing.
pub fn shown_name(name: &[u8; 11]) -> String {
    let base = core::str::from_utf8(&name[..8]).unwrap_or("SHOT").trim_end();
    alloc::format!("{base}.PNG")
}

/// Save a PNG to the stick under the next free SHOTnnnn.PNG; returns the name.
pub fn save_shot(png: &[u8]) -> Result<String, String> {
    // Two saves at once would both pick the same free name.
    static SAVING: Mutex<()> = Mutex::new(());
    let _one = SAVING.lock();
    let (v, _) = crate::fat::boot_volume()?;
    for n in 1..10_000 {
        let name = shot_name(n);
        if v.root_file(&name)?.is_none() {
            v.write_root_file(&name, png)?;
            return Ok(shown_name(&name));
        }
    }
    Err(String::from("too many screenshots on the stick"))
}

/// Remove a screenshot saved by `save_shot` (by its shown name).
#[allow(dead_code)] // the screenshot editor's Delete (next)
pub fn delete_shot(shown: &str) -> Result<(), String> {
    let base = shown.strip_suffix(".PNG").ok_or("not a screenshot")?;
    if base.len() != 8 || !base.starts_with("SHOT") {
        return Err(String::from("not a screenshot"));
    }
    let mut name = *b"        PNG";
    name[..8].copy_from_slice(base.as_bytes());
    crate::fat::boot_volume()?.0.delete_root_file(&name)
}
