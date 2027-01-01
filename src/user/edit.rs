//! System calls for EDITOR.EXE (apps/editor), the program behind the desktop's Text Editor.
//! Only the program the desktop started for it may use them (src/editapp.rs).
//!
//!   LzEditEvent(*event (40 bytes), ms) -> 0/1     LzEditPresent(surface, x|y, w|h)
//!   LzEditHost(op, a, b, c): folder lists, files, the clipboard, what can be tapped

use lzapp::edit as op;
use super::applink::{self, PIECE, SAVE_MAX, answer, readable, user_text};
use super::win32::{Func, arg};
use super::{Frame, write_user};
use crate::desktop::editapp;
use crate::desktop::progopen::EDITOR as OPEN;
use crate::files::Pieces;
use alloc::string::String;
use alloc::sync::Arc;
use spin::Mutex;

fn edit_event(f: &mut Frame) -> u64 {
    editapp::WIN.link.event(f)
}

fn edit_present(f: &mut Frame) -> u64 {
    applink::present(&editapp::WIN, f)
}

/// Text on its way to the program: a list, a lasting address, or why something failed.
static TEXT: Mutex<String> = Mutex::new(String::new());
/// The file being read.
static FILE: Mutex<Option<Arc<Pieces>>> = Mutex::new(None);
/// The file Find in Files is reading.
static LOOKED: Mutex<Option<Arc<Pieces>>> = Mutex::new(None);
/// Most text taken from the clipboard or put on it.
const CLIP_MAX: usize = 8 << 20;

/// Keep an answer's text; 1 for a good one, 0 for an error.
fn told(r: Result<String, String>) -> u64 {
    let (ok, t) = match r {
        Ok(t) => (1, t),
        Err(t) => (0, t),
    };
    *TEXT.lock() = t;
    ok
}

/// `n` bytes of `file` from `from` on, to the program's memory at `to`.
fn piece_to(file: &Mutex<Option<Arc<Pieces>>>, to: u64, from: u64, n: usize) -> u64 {
    let file = file.lock().clone();
    file.is_some_and(|f| n <= PIECE && f.read(from, n).is_ok_and(|p| p.len() == n && write_user(to, &p))) as u64
}

fn edit_host(f: &mut Frame) -> u64 {
    if !editapp::WIN.link.ours() {
        return 0;
    }
    let (op, a, b, c) = (arg(f, 0) as u32, arg(f, 1), arg(f, 2), arg(f, 3));
    match op {
        // The text kept last, from byte c on.
        op::TEXT => {
            let t = TEXT.lock().clone();
            let n = (t.len().saturating_sub(c as usize)).min(b as usize).min(PIECE);
            (n > 0 && write_user(a, &t.as_bytes()[c as usize..c as usize + n])) as u64 * n as u64
        }
        // How long it is.
        op::TEXT_LEN => TEXT.lock().len() as u64,
        op::LIST => told(OPEN.list(&user_text(a, b))),
        // Open "address\tname" (and "\tquiet": not one of the latest files): the size + 1, or 0.
        op::OPEN => {
            *FILE.lock() = None;
            let t = user_text(a, b.min(4096));
            let mut p = t.split('\t');
            let (to, name, quiet) = (p.next().unwrap_or(""), p.next().unwrap_or(""), p.next().is_some());
            match editapp::open(to, name, quiet) {
                Ok((place, size, bytes)) => {
                    *FILE.lock() = bytes.map(Arc::new);
                    told(Ok(place));
                    size as u64 + 1
                }
                Err(e) => told(Err(e)),
            }
        }
        // Its bytes: c of them (up to `PIECE`) from b on.
        op::READ => piece_to(&FILE, a, b, c as usize),
        op::READ_END => {
            *FILE.lock() = None;
            1
        }
        // Save: a: "how (1: over the old one, 2: not one of the latest files)\taddress\tname" and a NUL; b: the file; c: how long it is.
        op::SAVE => {
            let len = c as usize;
            let t = user_text(a, 4096);
            let t = t.split('\0').next().unwrap_or("");
            let mut p = t.splitn(3, '\t');
            let (how, to, name): (u8, _, _) = (p.next().and_then(|h| h.parse().ok()).unwrap_or(0), p.next().unwrap_or(""), p.next().unwrap_or(""));
            // All of it must be the program's to read before the first byte is written.
            told(if len > SAVE_MAX {
                Err(String::from("The file is too large to save."))
            } else if !readable(b, len) {
                Err(String::from("The file could not be read."))
            } else {
                editapp::save(to, name, (how & 1 != 0, how & 2 != 0), len, applink::piece(b))
            })
        }
        op::COPY => {
            let n = b.min(CLIP_MAX as u64) as usize;
            if !readable(a, n) {
                return 0;
            }
            let mut t = alloc::vec![0u8; n];
            for (k, part) in t.chunks_mut(PIECE).enumerate() {
                applink::piece(a)(k * PIECE, part);
            }
            crate::clipboard::set_text(&String::from_utf8_lossy(&t));
            1
        }
        op::PASTE => told(Ok(match crate::clipboard::get() {
            Some(crate::clipboard::Clip::Text(t)) if t.len() <= CLIP_MAX => t,
            _ => String::new(),
        })),
        op::REPORT => {
            editapp::WIN.report(user_text(a, b));
            1
        }
        // Its settings: to keep, and those kept last.
        op::KEEP => {
            OPEN.keep(user_text(a, b.min(4096)));
            1
        }
        op::KEPT => answer(a, b, &OPEN.kept()),
        // The next file from Files, "address\tname".
        op::GIVEN => match editapp::given() {
            Some((to, name)) => told(Ok(alloc::format!("{to}\t{name}"))),
            None => 0,
        },
        // Why the program is about to stop.
        op::STOPPED => {
            crate::println!("[edit] stopped: {}", user_text(a, b.min(500)));
            1
        }
        // Find in Files: everything in a folder; row a of it, to read (its size + 1, or 0);
        // c of its bytes from b on.
        op::WALK => {
            *LOOKED.lock() = None;
            told(editapp::walk(&user_text(a, b.min(4096))))
        }
        op::LOOK => {
            let (n, bytes) = editapp::walked(a as usize).map_or((0, None), |(n, b)| (n as u64 + 1, b));
            *LOOKED.lock() = bytes.map(Arc::new);
            n
        }
        op::LOOK_READ => piece_to(&LOOKED, a, b, c as usize),
        _ => 0,
    }
}

pub static FUNCS: &[(&str, Func)] = &[("LzEditEvent", edit_event), ("LzEditPresent", edit_present), ("LzEditHost", edit_host)];
