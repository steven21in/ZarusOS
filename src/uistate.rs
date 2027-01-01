//! `uistate`: the desktop's state as one line of JSON, for automatic UI tests
//! (tools/uitest.py) in QEMU and on the Surface over the network console.
//!
//! The line starts with `UISTATE ` and holds the screen in front, the open apps,
//! the floating windows, the open menu, and every tappable area on screen with
//! its name (the desktop's own hit list), so a test can tap "WinClose" instead of
//! guessing pixels, and check where things are as well as how they look.

use super::*;

fn esc(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 2);
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o
}

fn rect(r: Rect) -> String {
    format!("[{},{},{},{}]", r.x, r.y, r.w, r.h)
}

fn title(t: usize) -> &'static str {
    TILES.get(t).map_or("?", |t| t.title)
}

/// A stable name for a tap target, and a readable label where there is one.
fn target_name(d: &Desk, t: Target) -> (String, Option<String>) {
    let name = match t {
        Target::Prog(k) => String::from(["DrawWindow", "EditWindow", "MusicWindow", "VideoWindow", "GalleryWindow", "StoreWindow", "FilesWindow", "SettingsWindow"][k as usize]),
        t => format!("{t:?}"),
    };
    let label = match t {
        Target::Dock(n) | Target::Raise(n) | Target::EndApp(n) => Some(String::from(title(n as usize))),
        Target::Menu(k) => FOLDERS.get(k as usize).map(|f| String::from(f.0)),
        Target::PanelItem(k) if (d.menu as usize) < FOLDERS.len() => {
            FOLDERS[d.menu as usize].1.get(k as usize).map(|&t| String::from(title(t)))
        }
        Target::PanelItem(k) if d.menu == MENU_GO => list_menu(MENU_GO).0.get(k as usize).map(|r| String::from(r.0)),
        _ => None,
    };
    (name, label)
}

/// The whole state as `UISTATE {json}`.
pub fn report() -> String {
    let Some(g) = DESK.try_lock() else { return String::from("UISTATE {\"busy\":true}") };
    let Some(d) = g.as_ref() else { return String::from("UISTATE {\"started\":false}") };
    let mut s = String::from("UISTATE {\"started\":true");
    s.push_str(&format!(",\"view\":\"{:?}\",\"screen\":[{},{}]", view(), d.sw, d.sh));
    // The start-up story still on screen, and how long the screen has been held back
    // (a screen change draws hidden, then shows it all at once).
    let frozen = framebuffer::with_console(|c| c.frozen_ms()).unwrap_or(0);
    s.push_str(&format!(",\"booting\":{},\"frozen_ms\":{frozen},\"uptime_ms\":{},\"quiet\":{},\"vault_works\":{},\"keys\":{}", crate::bootanim::playing(), time::uptime_ms(), crate::sched::quiet(), crate::vault::works(), crate::xhci::PRESSES.load(core::sync::atomic::Ordering::Relaxed)));
    s.push_str(&format!(",\"front\":{}", front_tile().map_or(String::from("null"), |t| format!("\"{}\"", title(t)))));
    let running: Vec<String> = (0..TILES.len()).filter(|&t| is_running(t)).map(|t| format!("\"{}\"", title(t))).collect();
    s.push_str(&format!(",\"running\":[{}]", running.join(",")));
    s.push_str(&format!(",\"frame\":{},\"full\":{}", rect(d.frame), floating::full()));
    let back: Vec<String> = floating::frames().into_iter().map(|(t, r)| format!("{{\"app\":\"{}\",\"rect\":{}}}", title(t), rect(r))).collect();
    s.push_str(&format!(",\"floating\":[{}]", back.join(",")));
    let menu = match d.panel {
        None => String::from("null"),
        Some(_) => match d.menu {
            m if (m as usize) < FOLDERS.len() => format!("\"{}\"", FOLDERS[m as usize].0),
            MENU_STATUS => String::from("\"status\""),
            MENU_GO => String::from("\"go\""),
            MENU_BATTERY => String::from("\"battery\""),
            MENU_DOCK => String::from("\"dock\""),
            MENU_SPOTLIGHT => String::from("\"spotlight\""),
            MENU_SWITCHER => String::from("\"switcher\""),
            MENU_LEVEL => String::from("\"level\""),
            MENU_NOTES => String::from("\"notifications\""),
            MENU_BANNER => String::from("\"banner\""),
            MENU_CC => String::from("\"control centre\""),
            m => format!("\"menu {m}\""),
        },
    };
    s.push_str(&format!(",\"menu\":{menu},\"panel\":{}", d.panel.map_or(String::from("null"), rect)));
    // The menu's row that waits for its second tap (Force Quit, Restart...).
    let armed = d.panel_armed.filter(|a| crate::time::uptime_ms() < a.1);
    s.push_str(&format!(",\"armed\":{}", armed.map_or(String::from("null"), |a| format!("{}", a.0))));
    s.push_str(&format!(",\"spotlight\":{},\"keyboard\":{}", d.panel.is_some() && d.menu == MENU_SPOTLIGHT, ui::keyboard_top().is_some()));
    s.push_str(&format!(",\"typed\":\"{}\"", esc(&crate::input::typed())));
    s.push_str(&format!(",\"words\":\"{}\"", wordbar::shown().iter().map(|w| esc(&w.1)).collect::<Vec<_>>().join("|")));
    s.push_str(&format!(",\"split\":{}", SPLIT.lock().is_some()));
    // The temperature as the menu bar last drew it: degrees, then 0 fine, 1 hot, 2 serious.
    let heat = d.status.get(5..9).filter(|h| !h.starts_with("999")).and_then(|h| h.parse::<u32>().ok());
    s.push_str(&format!(",\"heat\":{}", heat.map_or(String::from("null"), |h| format!("\"{} {}\"", h / 10, h % 10))));
    s.push_str(&format!(",\"tip\":{}", tips::shown().map_or(String::from("null"), |t| format!("\"{}\"", esc(&t)))));
    s.push_str(",\"targets\":[");
    let mut first = true;
    for (layer, hits) in [("bar", &d.bar_hits), ("app", &d.app_hits)] {
        for &(r, t) in hits.iter() {
            let (name, label) = target_name(d, t);
            if !first {
                s.push(',');
            }
            first = false;
            s.push_str(&format!("{{\"name\":\"{}\",\"layer\":\"{layer}\",\"rect\":{}", esc(&name), rect(r)));
            if let Some(l) = label {
                s.push_str(&format!(",\"label\":\"{}\"", esc(&l)));
            }
            s.push('}');
        }
    }
    // Inside the window of one of our own programs: it says what is where.
    let prog = progwin::of_view(view());
    let kind = match view() {
        View::Draw => "Draw",
        View::Music => "Music",
        View::Video => "Video",
        View::Gallery => "Gallery",
        View::Store => "Store",
        View::Files => "Files",
        View::Settings => "Settings",
        _ => "Edit",
    };
    let small = pip::place().map(|r| (&videoapp::WIN, r, "Pip"));
    // (Not under a sheet of Settings': that takes the touches.)
    let under = view() == View::Settings && settings::sheet_over();
    let front = prog.filter(|_| (d.panel.is_none() || only_notice(d)) && !under).map(|p| (p, d.win, kind));
    for (p, win, kind) in front.into_iter().chain(small) {
        for (r, name) in p.targets(win) {
            if !first {
                s.push(',');
            }
            first = false;
            // (The Gallery's, Files' and Settings' keep the names they had when they were parts of the kernel.)
            let (name, label) = if matches!(kind, "Gallery" | "Files" | "Settings") { (name.as_str(), "") } else { (kind, name.as_str()) };
            s.push_str(&format!("{{\"name\":\"{}\",\"layer\":\"app\",\"rect\":{},\"label\":\"{}\"}}", esc(name), rect(r), esc(label)));
        }
    }
    for (k, (r, word)) in wordbar::shown().into_iter().enumerate() {
        if !first {
            s.push(',');
        }
        first = false;
        s.push_str(&format!("{{\"name\":\"Word({k})\",\"layer\":\"over\",\"rect\":{},\"label\":\"{}\"}}", rect(r), esc(&word)));
    }
    // Windows floating behind the front one bring themselves forward when tapped (the
    // desktop finds them by position, so they aren't in its hit lists). The target is
    // their left edge strip, which the next window (opened offset to the right and
    // down) leaves showing.
    for (t, f) in floating::frames() {
        if !first {
            s.push(',');
        }
        first = false;
        let r = Rect { x: f.x, y: f.y, w: (d.tb * 3).min(f.w), h: f.h };
        s.push_str(&format!("{{\"name\":\"Raise({t})\",\"layer\":\"floating\",\"rect\":{},\"label\":\"{}\"}}", rect(r), esc(title(t))));
    }
    s.push(']');
    s.push_str(&format!(",\"pip\":{}", pip::place().map_or(String::from("null"), rect)));
    if let Some(p) = small.map(|_| &videoapp::WIN).filter(|_| view() != View::Video) {
        let facts: Vec<String> = p.state().iter().map(|(k, v)| format!("\"{}\":\"{}\"", esc(k), esc(v))).collect();
        s.push_str(&format!(",\"video\":{{{}}}", facts.join(",")));
    }
    if let Some(p) = prog.filter(|_| view() != View::Gallery) {
        let facts: Vec<String> = p.state().iter().map(|(k, v)| format!("\"{}\":\"{}\"", esc(k), esc(v))).collect();
        s.push_str(&format!(",\"{}\":{{{}}}", kind.to_ascii_lowercase(), facts.join(",")));
    }
    let gallery = galleryapp::WIN.line("json ");
    if galleryapp::shown() && !gallery.is_empty() {
        s.push_str(&format!(",\"gallery\":{gallery}"));
    }
    s.push('}');
    s
}

/// `uitest hold` and `uitest go`: the volume pill stays on screen until told otherwise,
/// and a menu row that wants a second tap waits a minute for it.
pub fn hold(on: bool) {
    levels::HOLD.store(on, core::sync::atomic::Ordering::Relaxed);
}

/// `uitest reset`: back to a known start for the next test: menus closed, every app
/// and Windows program quit, nothing floating or full screen, the home screen.
pub fn reset() -> String {
    hold(false);
    tips::hide();
    wordbar::reset();
    framebuffer::with_console(|c| c.set_pointer(None));
    {
        let mut g = DESK.lock();
        if let Some(d) = g.as_mut() {
            if d.panel.is_some() {
                close_menu_now(d);
            }
        }
    }
    *SPLIT.lock() = None;
    for (pid, _) in crate::user::list() {
        crate::user::kill(pid);
    }
    progwin::ALL.iter().for_each(|p| p.forget()); // (unsaved work isn't asked about here)
    for i in 0..TILES.len() {
        if is_running(i) && i != winapp::TILE {
            quit_app(i);
            THUMBS.lock()[i] = None;
        }
    }
    floating::clear();
    floating::set_full(false);
    crate::ui::forget_physical_keyboard();
    // (The camera keeps taking videos or photos, whichever it did last.)
    crate::camera::VIDEO_MODE.store(false, core::sync::atomic::Ordering::Relaxed);
    // Stopped programs keep their dock icons until they are gone.
    for _ in 0..60 {
        if crate::user::list().is_empty() {
            break;
        }
        crate::sched::sleep_ms(50);
    }
    show(View::Home);
    crate::sched::sleep_ms(400);
    String::from("uitest: reset to the home screen")
}
