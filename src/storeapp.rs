//! zStore (`View::Store`): apps for Zarus OS and their updates.
//!
//! The window is a program, STORE.EXE (apps/store, in \ZARUS\ beside the kernel), shown by
//! progwin.rs; its system calls are in user/storecalls.rs. It fetches and shows. What may be
//! installed is decided in store.rs. Here are its keys, menu commands and the apps it opens.

use super::*;
use crate::user::applink;
use progwin::ProgWin;

/// The `TILES` index of zStore.
pub(super) const TILE: usize = 18;

pub(crate) static WIN: ProgWin = ProgWin::new(progwin::Def {
    index: 5,
    view: View::Store,
    tile: TILE,
    exe: "STORE.EXE",
    file: crate::sysfiles::STORE,
    word: "zstore",
    stopped: "zStore stopped working. Your apps are as they were.",
    quit: || (),
    ending: crate::user::storecalls::ended,
    put_by: || true, // (it starts with what the list says)
});

/// A key from a physical keyboard: typing, the arrows, and the shortcuts for text.
pub(super) fn key(key: crate::xhci::Key) -> bool {
    use crate::xhci::Key;
    let c = match key {
        Key::Shortcut(mods, code) => {
            if crate::input::edit_of(key).is_none() {
                return false;
            }
            WIN.send_edit(mods, code);
            return true;
        }
        Key::Char(c) => c,
        Key::Enter => '\r',
        Key::Escape => '\u{1b}',
        Key::Backspace => '\u{8}',
        Key::Left => '\u{2190}',
        Key::Up => '\u{2191}',
        Key::Right => '\u{2192}',
        Key::Down => '\u{2193}',
        Key::Tab | Key::Media(_) => return false,
    };
    WIN.send(applink::EV_KEY, c as i32);
    true
}

/// A menu command by its label. The order is `Cmd::ALL` in apps/store/src/ui.rs.
pub(super) fn command(label: &str) {
    const ALL: [&str; 5] = ["Home", "All Apps", "Updates", "Search...", "Check for Updates"];
    if let Some(n) = ALL.iter().position(|l| *l == label) {
        WIN.send(applink::EV_COMMAND, n as i32);
    }
}

/// The page of an app that zStore shall show (it asks when it starts, and when told to).
static PAGE: Mutex<String> = Mutex::new(String::new());

/// Open zStore at the page of app `id` (store.rs `KNOWN`).
pub(crate) fn open_page(id: &str) {
    *PAGE.lock() = String::from(id);
    WIN.send(applink::EV_COMMAND, 5);
    let _ = crate::sched::spawn(|| show(View::Store));
}

/// That page, once.
pub(crate) fn page() -> String {
    core::mem::take(&mut *PAGE.lock())
}

/// Something wants to run a Windows program that needs Wine. False: that isn't here, and the
/// person is asked whether to get it.
pub(crate) fn wine_or_offer() -> bool {
    if crate::store::wine_there() {
        return true;
    }
    // (On a thread of its own: who opens a program may hold the desktop.)
    let _ = crate::sched::spawn(|| {
        ask("Get Windows programs?", &format!("{} needs an add-on to run programs made for Windows. You can get it for free from zStore.", crate::OS_NAME), OPEN_STORE, || open_page("wine"));
    });
    false
}

/// The app whose program file is `file` (sysfiles.rs).
fn of_file(file: usize) -> Option<&'static ProgWin> {
    progwin::ALL.into_iter().find(|p| p.file() == file)
}

/// Is that app's program running? (Music and Video are the same one.)
pub(crate) fn runs(file: usize) -> bool {
    if file == crate::sysfiles::BROWSER {
        return winapp::browser_runs();
    }
    progwin::ALL.into_iter().any(|p| p.file() == file && p.link.pid() != 0)
}

/// Bring that app to the front.
pub(crate) fn open(file: usize) {
    if file == crate::sysfiles::BROWSER {
        let _ = crate::sched::spawn(|| {
            if let Some(v) = winapp::open_browser() {
                show(v);
            }
        });
    }
    if let Some(p) = of_file(file) {
        // (On a thread of its own: showing an app waits for the one in front.)
        let _ = crate::sched::spawn(move || show(p.view()));
    }
}

/// Its icon as on the dock: colours, and how solid each is in the top byte.
pub(crate) fn icon(file: usize, side: usize) -> Option<Vec<u32>> {
    let t = if file == crate::sysfiles::BROWSER { winapp::BROWSER } else if file == crate::sysfiles::WINE { winapp::TILE } else { of_file(file)?.tile() };
    let px = crate::icons::sample(crate::icons::style(), t, TILES[t].color, side);
    Some(px.into_iter().map(|(c, a)| (a as u32) << 24 | (c.0 as u32) << 16 | (c.1 as u32) << 8 | c.2 as u32).collect())
}
