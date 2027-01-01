//! Copy, paste and screenshots in the desktop (the clipboard itself is clipboard.rs).

use super::*;
use crate::clipboard::{self, Clip, Picture};
use crate::field::Edit;
use crate::xhci::{Key, MOD_CTRL};

/// Take a screenshot of `area` (None: the whole screen): flash, copy it, save it.
pub(super) fn screenshot(area: Option<Rect>) {
    // A second shot during the flash would grab the white and put white back.
    static TAKING: AtomicBool = AtomicBool::new(false);
    if TAKING.swap(true, Ordering::SeqCst) {
        return;
    }
    shoot(area);
    TAKING.store(false, Ordering::SeqCst);
}

fn shoot(area: Option<Rect>) {
    let Some((w, h)) = framebuffer::with_console(|c| (c.width(), c.height())) else { return };
    let r = area.unwrap_or(Rect { x: 0, y: 0, w, h });
    let Some(px) = framebuffer::with_console(|c| c.grab_all(r.x, r.y, r.w, r.h)) else { return };
    // A quick white flash, like a camera.
    // Drawn over the dock's island (the flash covers it too), so the app layer
    // under the island keeps its own pixels.
    framebuffer::with_console(|c| {
        c.set_over(true);
        c.fill_rect(r.x, r.y, r.w, r.h, Color(255, 255, 255));
        c.show_rect(r.x, r.y, r.w, r.h);
        c.set_over(false);
    });
    crate::sched::sleep_ms(90);
    framebuffer::with_console(|c| {
        c.set_over(true);
        c.put_part(&px, r.w, r.x, r.y, r.x, r.y, r.x + r.w, r.y + r.h);
        c.set_over(false);
        c.show_rect(r.x, r.y, r.w, r.h);
    });
    shotedit::finish(Picture { w: r.w, h: r.h, px });
}

/// What Copy (or Cut) takes from the app in front.
pub(super) fn copy(cut: bool) {
    let v = view();
    if spotlight_open_now() {
        let mut q = QUERY.lock();
        // Nothing selected: all of it (the Cut and Copy buttons over the box).
        if q.selected().is_empty() {
            q.select_all();
        }
        q.edit(if cut { Edit::Cut } else { Edit::Copy }, &mut clipboard::Board);
        drop(q);
        spotlight_refresh();
        return;
    }
    match v {
        View::Settings => {
            if let Some(t) = settings::sheet_name() {
                clipboard::set_text(&t);
            }
        }
        View::Terminal => {
            // What is selected, else the line being typed; with none, the text on screen.
            let line = ui::current_line();
            if line.is_empty() && !cut {
                clipboard::set_text(&crate::term::screen_text());
                return;
            }
            clipboard::set_text(&line);
            if cut {
                if !crate::shell::line_selected() {
                    crate::shell::key(Key::Shortcut(MOD_CTRL, 0x04));
                }
                crate::shell::key(Key::Backspace);
            }
        }
        View::Files => filesapp::command(if cut { "Cut" } else { "Copy" }),
        View::Editor => editapp::command(if cut { "Cut" } else { "Copy" }),
        View::Draw => drawapp::command(if cut { "Cut" } else { "Copy Picture" }),
        _ => {}
    }
}

/// Paste into the app in front: text into the text box in use; a picture goes into Draw.
pub(super) fn paste() {
    let Some(clip) = clipboard::get() else { return };
    if view() == View::Draw && !matches!(clip, Clip::Text(_)) {
        return match clip {
            Clip::Picture(_) => drawapp::command("Paste"),
            _ => notify(None, "Paste", "Open a folder on the USB stick in Files to paste it there."),
        };
    }
    // The keys for it go to the text box, if there is one.
    let keys = Key::Shortcut(MOD_CTRL, 0x19);
    if typing_in_terminal() {
        return crate::shell::key(keys);
    }
    if field_key(keys) {
        return;
    }
    match clip {
        Clip::Text(_) => notify(None, "Paste", "Nothing here takes text. Open the Terminal or search first."),
        Clip::Picture(_) => notify(None, "Paste", "Open Draw to paste the picture."),
        Clip::File(f) if view() == View::Files => filesapp::paste_files(f),
        Clip::File(_) => notify(None, "Paste", "Open a folder on the USB stick in Files to paste it there."),
    }
}

/// `clip` (what it holds), `clip copy TEXT`, `clip paste`, `shot`.
pub fn command(word: &str, rest: &str) {
    match (word, rest.trim()) {
        ("shot", _) => {
            // After the shell has printed, so the picture is of what's on screen.
            let _ = crate::sched::spawn(|| {
                crate::sched::sleep_ms(400);
                screenshot(None);
            });
        }
        ("snip", _) => {
            let _ = crate::sched::spawn(|| {
                crate::sched::sleep_ms(400);
                shotedit::snip();
            });
        }
        // For tests: a screenshot deleted in the editor before its file is written.
        ("shotedit", "delete") => {
            let _ = crate::sched::spawn(|| {
                shotedit::hold_saving(true);
                screenshot(None);
                shotedit::open_last();
                shotedit::tap_delete();
                crate::sched::sleep_ms(300);
                shotedit::hold_saving(false);
            });
        }
        ("shotedit", _) => {
            let _ = crate::sched::spawn(shotedit::open_last);
        }
        ("clip", "") => crate::println!("clipboard: {}", clipboard::describe()),
        ("clip", r) if r.starts_with("copy ") => clipboard::set_text(&r[5..]),
        ("clip", "paste") => {
            let _ = crate::sched::spawn(|| {
                crate::sched::sleep_ms(300);
                paste();
            });
        }
        ("sendfile", name) => send_file(name),
        _ => crate::println!("clip | clip copy TEXT | clip paste | shot | sendfile NAME.EXT"),
    }
}

/// `sendfile NAME.EXT`: send a file from the stick's top folder to the PC (network
/// console only) as `@@FILE name offset total base64` lines, for `zarus.py getfile`.
fn send_file(name: &str) {
    let up = name.trim().to_ascii_uppercase();
    let (base, ext) = up.split_once('.').unwrap_or((up.as_str(), ""));
    if base.is_empty() || base.len() > 8 || ext.len() > 3 {
        crate::println!("sendfile: give a short name like SHOT0010.PNG");
        return;
    }
    let mut n = *b"           ";
    n[..base.len()].copy_from_slice(base.as_bytes());
    n[8..8 + ext.len()].copy_from_slice(ext.as_bytes());
    // Secrets stay on the stick.
    if matches!(base, "BTKEYS" | "WIFIKEYS" | "ACCOUNTS" | "SETTINGS") || base.starts_with("FACE") {
        crate::println!("sendfile: that file stays on the Surface");
        return;
    }
    let data = match crate::fat::boot_volume().and_then(|(v, _)| {
        let e = v.root_file(&n)?.ok_or_else(|| String::from("no such file"))?;
        v.read_file(&e)
    }) {
        Ok(d) => d,
        Err(e) => {
            crate::println!("sendfile: {e}");
            return;
        }
    };
    let need = data.len() * 4 / 3 + data.len() / 192 * 40 + 4096;
    if crate::net::log_room() < need {
        crate::println!("sendfile: needs {} KiB of network log, only {} KiB left; restart first", need >> 10, crate::net::log_room() >> 10);
        return;
    }
    crate::println!("sendfile: sending {up}, {} KiB", data.len() >> 10);
    for (k, c) in data.chunks(192).enumerate() {
        let line = format!("@@FILE {up} {} {} {}\n", k * 192, data.len(), crate::probe::base64(c));
        if !crate::net::log_raw(&line) {
            crate::println!("sendfile: network log full, stopped");
            return;
        }
        if k % 32 == 31 {
            crate::sched::sleep_ms(5);
        }
    }
    crate::net::log_raw("@@FILE END\n");
    crate::println!("sendfile: done");
}
