//! System calls for DRAW.EXE (apps/draw), the program behind the desktop's Draw app.
//! Only the program the desktop started for it may use them (src/drawapp.rs).
//!
//!   LzDrawEvent(*event (40 bytes), ms) -> 0/1     LzDrawPresent(surface, x|y, w|h)
//!   LzDrawHost(op, a, b, c): picture lists, files, the clipboard, what can be tapped

use lzapp::draw as op;
use super::applink::{self, answer, readable, user_text, PIECE, SAVE_MAX};
use super::win32::{Func, arg};
use super::{Frame, read_user, write_user};
use crate::desktop::drawapp;
use crate::desktop::progopen::DRAW as OPEN;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use spin::Mutex;

fn draw_event(f: &mut Frame) -> u64 {
    drawapp::WIN.link.event(f)
}

fn draw_present(f: &mut Frame) -> u64 {
    applink::present(&drawapp::WIN, f)
}

/// What is on its way to the program: the clipboard's pixels, or a picture's file.
enum Ready {
    Nothing,
    Bytes(Vec<u8>),
    File(Arc<drawapp::Opened>),
}

static READY: Mutex<Ready> = Mutex::new(Ready::Nothing);
/// And from it, the file being saved: name, whether it is written over, how long it is;
/// then how that went.
static SAVING: Mutex<Option<(String, bool, usize)>> = Mutex::new(None);
static SAVED: Mutex<String> = Mutex::new(String::new());
static ERROR: Mutex<String> = Mutex::new(String::new());
/// The list its Open window asked for.
static LIST: Mutex<String> = Mutex::new(String::new());
/// Save the `len` bytes the program has at `at`.
fn save(name: &str, again: bool, at: u64, len: usize) -> String {
    // All of it must be the program's to read before the first byte is written.
    if !readable(at, len) {
        return String::from("The file could not be read.");
    }
    drawapp::save(name, again, len, applink::piece(at)).unwrap_or_else(|e| e)
}

fn draw_host(f: &mut Frame) -> u64 {
    if !drawapp::WIN.link.ours() {
        return 0;
    }
    let (op, a, b, c) = (arg(f, 0) as u32, arg(f, 1), arg(f, 2), arg(f, 3));
    match op {
        // The list made by 11.
        op::LIST => {
            let t = core::mem::take(&mut *LIST.lock());
            answer(a, b, &t)
        }
        op::OPEN => match drawapp::open_picture(a) {
            Ok(f) => {
                let n = f.len() as u64;
                *READY.lock() = Ready::File(Arc::new(f));
                n
            }
            Err(e) => {
                *ERROR.lock() = e;
                0
            }
        },
        op::READ => {
            let (at, n) = (b as usize, c as usize);
            let r = READY.lock();
            let file = match &*r {
                Ready::File(f) => Some(f.clone()),
                _ => None,
            };
            let (ok, size) = match (&*r, file) {
                (Ready::Bytes(v), _) => (v.get(at..at.saturating_add(n)).is_some_and(|p| write_user(a, p)), v.len()),
                (_, Some(f)) => {
                    drop(r); // (reading the drive takes a while)
                    (n <= PIECE && f.read(at, n).is_ok_and(|p| p.len() == n && write_user(a, &p)), f.len())
                }
                _ => (false, 0),
            };
            if !ok || at.saturating_add(n) >= size {
                *READY.lock() = Ready::Nothing;
            }
            ok as u64
        }
        op::SAVE_START => {
            // c: written over (bit 0), and how many bytes follow.
            let n = (c >> 1) as usize;
            *SAVING.lock() = (n <= SAVE_MAX).then(|| (user_text(a, b.min(255)), c & 1 != 0, n));
            (n <= SAVE_MAX) as u64
        }
        op::SAVE_DATA => {
            let job = SAVING.lock().take().filter(|j| j.2 as u64 == b);
            let Some((name, again, len)) = job else { return 0 };
            let r = save(&name, again, a, len);
            *SAVED.lock() = r;
            1
        }
        op::SAVE_END => {
            let r = core::mem::take(&mut *SAVED.lock());
            answer(a, b, &r)
        }
        op::COPY => drawapp::copy(a as usize, b as usize, |at, n| read_user(c.checked_add(at)?, n)) as u64,
        op::PASTE => match drawapp::paste() {
            Some((w, h, px)) => {
                *READY.lock() = Ready::Bytes(px);
                w as u64 | (h as u64) << 32
            }
            None => 0,
        },
        op::REPORT => {
            drawapp::WIN.report(user_text(a, b));
            1
        }
        // The last error; or (c = 1) the program says why it is about to stop.
        op::ERROR if c == 1 => {
            crate::println!("[draw] stopped: {}", user_text(a, b.min(500)));
            1
        }
        op::ERROR => answer(a, b, &ERROR.lock().clone()),
        // The Open window: list a folder; a picture of the list was opened.
        op::FOLDER => match OPEN.list(&user_text(a, b)) {
            Ok(t) => {
                *LIST.lock() = t;
                1
            }
            Err(e) => {
                *ERROR.lock() = e;
                0
            }
        },
        op::OPENED => {
            if a != u64::MAX {
                OPEN.opened(a as usize);
            }
            drawapp::has_picture();
            1
        }
        // Its settings: to keep, and those kept last.
        op::KEEP => {
            OPEN.keep(user_text(a, b.min(4096)));
            1
        }
        op::KEPT => answer(a, b, &OPEN.kept()),
        // Text: onto the clipboard, and from it.
        op::COPY_TEXT => {
            crate::clipboard::set_text(&user_text(a, b.min(1 << 16)));
            1
        }
        op::PASTE_TEXT => {
            use crate::field::Clip;
            let t = crate::clipboard::Board.get().unwrap_or_default();
            let end = (0..=t.len().min(b as usize)).rev().find(|&i| t.is_char_boundary(i)).unwrap_or(0);
            answer(a, b, &t[..end])
        }
        _ => 0,
    }
}

pub static FUNCS: &[(&str, Func)] = &[("LzDrawEvent", draw_event), ("LzDrawPresent", draw_present), ("LzDrawHost", draw_host)];
