//! Music (`View::Music`): the songs on Zarus OS's drives.
//!
//! The player itself is a program, PLAYER.EXE (apps/player, in \ZARUS\ beside the
//! kernel): reading MP3 and the like needs fast maths the kernel is built without. Its
//! window is progwin.rs's work, its system calls are in user/play.rs; this adds keys, menu
//! commands, the files given to it, and the card in Control Centre with what plays.

use super::*;
use crate::files::{self, FileRef, Location, Source};
use crate::user::applink::{self, Event};
use progopen::{lasting, resolve};
use progwin::ProgWin;

/// The dock / `TILES` index of Music.
pub(super) const TILE: usize = 16;
/// The library: songs, playlists, settings (apps/player/src/library.rs).
const KEPT: &str = "ZARUS\\MUSIC.TXT";
/// Which song of the queue was on, and where, when Music was closed.
const PLACE: &str = "ZARUS\\MUSICAT.TXT";

pub(crate) static WIN: ProgWin = ProgWin::new(progwin::Def {
    index: 2,
    view: View::Music,
    tile: TILE,
    exe: "PLAYER.EXE",
    file: crate::sysfiles::PLAYER,
    word: "music",
    stopped: "Music stopped working. Your songs and playlists are as they were.",
    quit: || GIVEN.lock().clear(),
    ending: || {
        crate::user::play::ended(&WIN);
        *COVER.lock() = None;
        // (The program is ended at once: its place is kept for it.)
        if let (Ok(at), Ok(s)) = (WIN.line("at ").parse::<usize>(), WIN.line("position ").parse::<u64>()) {
            let _ = crate::sched::spawn(move || {
                write(PLACE, &format!("set\tat\t{at}\nset\tms\t{}\n", s * 1000));
            });
        }
    },
    put_by: || true, // (`ending` keeps the place)
});

/// Songs on their way from Files: the lasting address of the folder, and the name.
static GIVEN: Mutex<alloc::collections::VecDeque<(String, String)>> = Mutex::new(alloc::collections::VecDeque::new());

/// Files with sound the player can read. Keep in step with `KINDS` in apps/player/src/decode.rs.
const SOUND: [&str; 13] = ["mp3", "m4a", "m4b", "aac", "flac", "ogg", "oga", "wav", "aif", "aiff", "caf", "mp2", "mka"];
/// Pictures that may be a cover.
const PICTURES: [&str; 3] = ["jpg", "jpeg", "png"];

pub(super) fn has_ext(name: &str, all: &[&str]) -> bool {
    name.rsplit_once('.').is_some_and(|(_, e)| all.iter().any(|k| e.eq_ignore_ascii_case(k)))
}

/// Is `name` a sound file Music plays?
pub(super) fn can_play(name: &str) -> bool {
    has_ext(name, &SOUND)
}

/// The songs and covers among a folder's files.
pub(crate) fn wanted(name: &str) -> bool {
    can_play(name) || has_ext(name, &PICTURES)
}

/// Is a song playing now?
pub(crate) fn playing() -> bool {
    WIN.link.pid() != 0 && WIN.line("playing ") == "1"
}

/// Is it the radio that plays, or was last?
fn on_air() -> bool {
    !WIN.line("radio ").is_empty()
}

/// Something else plays now, or the Surface goes to sleep (the music doesn't go on by
/// itself after waking).
pub(crate) fn pause() {
    if playing() {
        command("Pause");
    }
}

/// A key from a physical keyboard: typing, the arrows, and the shortcuts for text. The
/// other shortcuts are in its menus.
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

/// A menu command by its label. The order is `Cmd::ALL` in apps/player/src/music.rs.
pub(super) fn command(label: &str) {
    #[rustfmt::skip]
    const ALL: [&str; 18] = [
        "Play or Pause", "Next Song", "Previous Song", "Shuffle", "Repeat", "Favourite", "Songs", "Albums", "Artists", "Folders",
        "Favourites", "Queue", "Search...", "New Playlist...", "Look for Music Again", "Pause", "Clear the Queue", "Radio",
    ];
    if let Some(n) = ALL.iter().position(|l| *l == label) {
        WIN.send(applink::EV_COMMAND, n as i32);
    }
}

/// Can menu row `label` be used now?
pub(super) fn can(label: &str) -> bool {
    match label {
        "Next Song" | "Previous Song" | "Favourite" if on_air() => true,
        "Next Song" | "Previous Song" | "Favourite" | "Clear the Queue" => !matches!(WIN.line("queue ").as_str(), "" | "0"),
        _ => true,
    }
}

/// A keyboard's Play, Next, Previous or Stop key.
pub(super) fn media_key(usage: u16) {
    if WIN.link.pid() == 0 {
        return;
    }
    command(match usage {
        crate::xhci::MEDIA_NEXT => "Next Song",
        crate::xhci::MEDIA_PREVIOUS => "Previous Song",
        crate::xhci::MEDIA_STOP => "Pause",
        _ => "Play or Pause",
    });
}

// ---- files ----

/// Files' Open: play song `k` of the folder there. On its own thread (it uses the drive).
pub(super) fn open(k: usize) {
    if !app_or_offer(TILE) {
        return;
    }
    match progopen::picked(k) {
        Ok(f) => GIVEN.lock().push_back(f),
        Err(e) => return notify(Some(TILE), "Music", &e),
    }
    show(View::Music);
    if WIN.link.pid() != 0 {
        WIN.send(applink::EV_GIVEN, 0);
    }
}

/// The next song from Files: address and name.
pub(crate) fn given() -> Option<(String, String)> {
    GIVEN.lock().pop_front()
}

/// The drives music is looked for on: Zarus OS's own and USB drives (not Windows's).
pub(crate) fn roots() -> String {
    files::refresh_drives();
    files::drives().iter().filter(|d| matches!(d.source, Source::Usb(_)) && d.start.is_ok()).map(|d| lasting(d, "") + "\n").collect()
}

/// A folder's rows, for the program to open them one after the other.
struct Folder {
    to: String,
    at: u64,
    source: Source,
    start: u64,
    dir: u32,
    items: Vec<files::Item>,
}
static FOLDER: Mutex<Option<Folder>> = Mutex::new(None);
/// How long a folder's rows are used without a new look (ms).
const FRESH_MS: u64 = 5000;

fn look(to: &str) -> Result<Folder, String> {
    let drives = files::drives();
    let (k, path) = resolve(to, &drives)?;
    let d: &Location = &drives[k];
    let start = d.start.map_err(String::from)?;
    let (dir, items) = files::list_at(d, &path)?;
    Ok(Folder { to: String::from(to), at: time::uptime_ms(), source: d.source, start, dir, items })
}

/// The folders and the `wanted` files in the folder at `to`: "kind, size, date, day, name", tabs between.
pub(crate) fn list(to: &str, wanted: fn(&str) -> bool) -> Result<String, String> {
    let f = look(to)?;
    let top = to.ends_with('|');
    let mut t = String::new();
    for i in &f.items {
        if i.name.contains(char::is_control) || top && crate::recycle::protected(&[], &i.name) || !i.dir && !wanted(&i.name) {
            continue;
        }
        t.push_str(&format!("{}\t{}\t{}\t{}\t{}\n", if i.dir { "folder" } else { "file" }, i.size, i.stamp(), i.day(), i.name));
    }
    *FOLDER.lock() = Some(f);
    Ok(t)
}

/// File `name` of the folder at `to`: its bytes a piece at a time, and its size.
pub(crate) fn file(to: &str, name: &str) -> Result<(files::Pieces, u64), String> {
    let mut g = FOLDER.lock();
    if !g.as_ref().is_some_and(|f| f.to == to && time::uptime_ms() < f.at + FRESH_MS) {
        *g = Some(look(to)?);
    }
    let f = g.as_ref().ok_or("This folder isn't there any more.")?;
    let i = f.items.iter().find(|i| !i.dir && i.name.eq_ignore_ascii_case(name)).ok_or_else(|| format!("\"{name}\" isn't there any more."))?;
    if i.size == 0 {
        return Err(format!("\"{name}\" is empty."));
    }
    let r = FileRef { source: f.source, start: f.start, name: i.name.clone(), dir: false, size: i.size, first: i.first, parent: f.dir, cut: false };
    drop(g);
    Ok((files::pieces(&r)?, r.size))
}

pub(super) fn write(path: &str, t: &str) -> bool {
    let r = crate::fat::boot_volume().and_then(|(v, _)| v.write_path(path, t.as_bytes()));
    if let Err(e) = &r {
        crate::println!("[music] {path} not saved: {e}");
    }
    r.is_ok()
}

pub(crate) fn keep(t: &str) -> bool {
    write(KEPT, t)
}

/// The library as it was kept, then where the last song was.
pub(crate) fn kept() -> String {
    with_place(KEPT, PLACE)
}

/// The file at `kept`, and after it the one at `at`, which holds where a player was.
pub(super) fn with_place(kept: &str, at: &str) -> String {
    let read = |path: &str| {
        let b = crate::fat::boot_volume().and_then(|(v, _)| v.read_path(path)).ok().flatten().unwrap_or_default();
        crate::oldnames::addresses(String::from_utf8_lossy(&b).into_owned())
    };
    let place = read(at);
    if !place.is_empty() {
        // Good once: from here on the library has the newer one.
        write(at, "");
    }
    read(kept) + &place
}

// ---- the card in Control Centre ----

/// The playing song's cover, square, in the card's colour outside its round corners.
static COVER: Mutex<Option<(usize, Vec<Color>)>> = Mutex::new(None);
/// Where the card and its slider are (no width: not shown).
static CARD: Mutex<(Rect, Rect)> = Mutex::new((Rect { x: 0, y: 0, w: 0, h: 0 }, Rect { x: 0, y: 0, w: 0, h: 0 }));
/// A finger is on the slider: its place there, in thousandths (-1: none).
static SEEKING: core::sync::atomic::AtomicI32 = core::sync::atomic::AtomicI32::new(-1);
/// Keep in step with `CARD` in apps/player/src/main.rs (the cover is drawn on it).
const CARD_BG: Color = Color(0x2A, 0x2D, 0x37);
/// Control Centre's buttons of the card (`PanelItem` numbers).
pub(super) const CC_CARD: u8 = 20;
pub(super) const CC_PREVIOUS: u8 = 21;
pub(super) const CC_PLAY: u8 = 22;
pub(super) const CC_NEXT: u8 = 23;
pub(super) const CC_SEEK: u8 = 24;

/// The program made a new cover: `px`, 0xRRGGBB.
pub(crate) fn set_cover(side: usize, px: &[u32]) {
    *COVER.lock() = Some((side, px.iter().map(|p| Color((p >> 16) as u8, (p >> 8) as u8, *p as u8)).collect()));
    refresh_card();
}

/// Has Music a song for the card?
pub(super) fn has_card() -> bool {
    WIN.link.pid() != 0 && !WIN.line("song ").is_empty()
}

/// The program said something new: the card follows, if it can be seen.
pub(crate) fn refresh_card() {
    // (Not while the desktop is busy: the next second brings the next report.)
    let Some(mut g) = DESK.try_lock() else { return };
    let Some(d) = g.as_mut().filter(|d| d.panel.is_some() && d.menu == MENU_CC) else { return };
    let r = CARD.lock().0;
    if has_card() != (r.w > 0) {
        return draw_panel(d); // it comes or goes: Control Centre has another height
    }
    if r.w > 0 && !d.pressed.iter().any(|p| p.is_some()) {
        show_card(d);
    }
}

/// Draw the card alone (the whole glass panel is slow).
fn show_card(d: &Desk) {
    let r = CARD.lock().0;
    framebuffer::with_console(|c| c.set_hidden(true));
    framebuffer::with_console(|c| c.set_over(true));
    card(d, r);
    framebuffer::with_console(|c| {
        c.set_over(false);
        c.set_hidden(false);
        c.show_rect(r.x, r.y, r.w, r.h);
    });
}

pub(super) fn no_card() {
    *CARD.lock() = (Rect { x: 0, y: 0, w: 0, h: 0 }, Rect { x: 0, y: 0, w: 0, h: 0 });
}

/// Control Centre draws the card in `r`.
pub(super) fn draw_card(d: &mut Desk, r: Rect) {
    CARD.lock().0 = r;
    let hits = card(d, r);
    // The first one that fits a tap gets it: the buttons, then the card around them.
    d.bar_hits.extend(hits);
    d.bar_hits.push((r, Target::PanelItem(CC_CARD)));
}

fn clock(s: u64) -> String {
    if s >= 3600 { format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60) } else { format!("{}:{:02}", s / 60, s % 60) }
}

fn card(d: &Desk, r: Rect) -> Vec<(Rect, Target)> {
    let small = d.small;
    let u = d.bar;
    let rad = u * 3 / 8;
    let gap = (u / 4).max(8);
    aa_round(r.x, r.y, r.w, r.h, rad, CARD_BG, menu_frost_at(d, r.x + r.w / 2, r.y));
    let mut hits = Vec::new();
    let art = u * 8 / 5;
    if let Some((side, px)) = COVER.lock().as_ref() {
        let n = art.min(*side);
        framebuffer::with_console(|c| {
            for y in 0..n {
                c.write_rect(r.x + gap, r.y + gap + y, n, 1, &px[y * side..y * side + n], false);
            }
        });
    }
    // The buttons.
    let (b, step) = (u, u * 11 / 10);
    let by = r.y + gap + (art - b) / 2;
    let mut x = r.x + r.w - gap / 2 - step;
    for (k, icon) in [(CC_NEXT, 64), (CC_PLAY, if playing() { 63 } else { 62 }), (CC_PREVIOUS, 65)] {
        let s = b * if k == CC_PLAY { 11 } else { 9 } / 20;
        let down = d.pressed.iter().any(|p| *p == Some(Target::PanelItem(k)));
        crate::icons::glyph(icon, x + (step - s) / 2, by + (b - s) / 2, s, if down { colors::DIM } else { colors::TEXT }, CARD_BG);
        hits.push((Rect { x, y: by, w: step, h: b }, Target::PanelItem(k)));
        x -= step;
    }
    let tx = r.x + gap + art + gap;
    let room = (x + step).saturating_sub(tx + gap / 2);
    let song = fit(&WIN.line("song "), small, room);
    let artist = fit(&WIN.line("artist "), small, room);
    let mid = r.y + gap + art / 2;
    framebuffer::with_console(|c| {
        c.draw_text_over(tx, mid - small.val() - u / 12, &song, colors::TEXT, small, true);
        c.draw_text_over(tx, mid + u / 12, &artist, colors::DIM, small, false);
    });
    if on_air() {
        // The radio has no place to go to.
        CARD.lock().1 = Rect { x: 0, y: 0, w: 0, h: 0 };
        let live = WIN.line("radio ") == "Air";
        let y = r.y + gap + art + gap / 2;
        let h = r.y + r.h - gap / 2 - y;
        let dot = small.val() / 2;
        let x = r.x + (r.w - dot - gap / 2 - framebuffer::text_width("LIVE", small, true)) / 2;
        aa_round(x, y + (h - dot) / 2, dot, dot, dot / 2, if live { IOS_RED } else { colors::DIM }, CARD_BG);
        framebuffer::with_console(|c| c.draw_text_over(x + dot + gap / 2, y + h.saturating_sub(small.val()) / 2, "LIVE", if live { colors::TEXT } else { colors::DIM }, small, true));
        return hits;
    }
    // Where it is.
    let n = |k: &str| WIN.line(k).parse::<u64>().unwrap_or(0);
    let len = n("length ");
    let held = if d.pressed.iter().any(|p| *p == Some(Target::PanelItem(CC_SEEK))) { SEEKING.load(Ordering::Relaxed) } else { -1 };
    let at = if held >= 0 { len * held as u64 / 1000 } else { n("position ").min(len) };
    let (from, left) = (clock(at), format!("-{}", clock(len - at)));
    let wide = framebuffer::text_width("-00:00", small, false).max(framebuffer::text_width(&left, small, false));
    let y = r.y + gap + art + gap / 2;
    let h = r.y + r.h - gap / 2 - y;
    let s = Rect { x: r.x + gap + wide + gap, y, w: r.w - 4 * gap - 2 * wide, h };
    CARD.lock().1 = s;
    let ty = y + h.saturating_sub(small.val()) / 2;
    framebuffer::with_console(|c| {
        c.draw_text_over(r.x + gap, ty, &from, colors::DIM, small, false);
        c.draw_text_over(r.x + r.w - gap - framebuffer::text_width(&left, small, false), ty, &left, colors::DIM, small, false);
    });
    let (track, k) = ((u / 8).max(4), u * 2 / 5);
    let kx = s.x + if len > 0 { ((s.w - k) as u64 * at / len) as usize } else { 0 };
    aa_round(s.x, y + (h - track) / 2, s.w, track, track / 2, Color(0x4A, 0x4E, 0x5A), CARD_BG);
    aa_round(s.x, y + (h - track) / 2, kx + k / 2 - s.x, track, track / 2, accent(), CARD_BG);
    knob(kx, y + (h - k) / 2, k, CARD_BG);
    hits.push((Rect { x: s.x.saturating_sub(gap / 2), y, w: s.w + gap, h }, Target::PanelItem(CC_SEEK)));
    hits
}

/// A finger on the card's slider is at `x`; `lift`: it went, so the song goes there.
pub(super) fn seek(d: &Desk, x: i32, lift: bool) {
    let s = CARD.lock().1;
    if s.w == 0 {
        return;
    }
    if !lift {
        let k = ((x - s.x as i32) * 1000 / s.w as i32).clamp(0, 1000);
        SEEKING.store(k, Ordering::Relaxed);
        return show_card(d);
    }
    let k = SEEKING.swap(-1, Ordering::Relaxed);
    let len = WIN.line("length ").parse::<u64>().unwrap_or(0);
    if k >= 0 {
        WIN.link.push(Event { kind: applink::EV_COMMAND, a: applink::SEEK, b: (len * k as u64).min(i32::MAX as u64) as i32, ..Default::default() });
    }
}

/// A button of the card was tapped. Some: the screen to show.
pub(super) fn card_button(d: &mut Desk, k: u8) -> Option<View> {
    match k {
        CC_PREVIOUS => command("Previous Song"),
        CC_NEXT => command("Next Song"),
        CC_PLAY => command("Play or Pause"),
        CC_SEEK => {
            seek(d, 0, true);
            return None;
        }
        CC_CARD => {
            drop_menu(d);
            return Some(View::Music);
        }
        _ => {}
    }
    show_card(d);
    None
}

// ---- songs for the UI tests ----

/// `uitest songs [clear]`: three songs in a folder of their own, each one tone long, or
/// away with them.
pub fn test_songs(make: bool) -> Result<(), String> {
    const FOLDER: &str = "Test music";
    const RATE: usize = 8000;
    const SONGS: [(&str, &str, &str, u32, usize); 3] = [("Harbour Lights", "Nora Vale", "Tidewater", 440, 30), ("Low Tide", "Nora Vale", "Tidewater", 660, 4), ("Paper Lanterns", "The Quiet Mill", "Evening Post", 880, 20)];
    let (v, _) = crate::fat::boot_volume()?;
    let there = v.find_name(v.folder(0), FOLDER)?;
    let dir = match there {
        Some(e) => e,
        None if make => v.create_dir_in(v.folder(0), FOLDER)?,
        None => return Ok(()),
    };
    for (title, artist, album, hz, seconds) in SONGS {
        let name = format!("{title}.wav");
        if !make {
            // Only what was put there, and the folder once it is empty.
            if let Some(e) = v.find_name(v.folder(dir.first), &name)? {
                v.delete_entry(&e)?;
            }
            continue;
        }
        let mut tags = Vec::from(b"INFO");
        for (k, t) in [(b"INAM", title), (b"IART", artist), (b"IPRD", album)] {
            let n = t.len() + 1;
            tags.extend_from_slice(k);
            tags.extend_from_slice(&(n as u32).to_le_bytes());
            tags.extend_from_slice(t.as_bytes());
            tags.extend_from_slice(&[0, 0][..1 + n % 2]);
        }
        let n = RATE * seconds;
        let mut w = Vec::with_capacity(n * 2 + 200);
        w.extend_from_slice(b"RIFF");
        w.extend_from_slice(&((4 + 24 + 8 + tags.len() + 8 + n * 2) as u32).to_le_bytes());
        w.extend_from_slice(b"WAVEfmt \x10\0\0\0\x01\0\x01\0");
        w.extend_from_slice(&(RATE as u32).to_le_bytes());
        w.extend_from_slice(&(RATE as u32 * 2).to_le_bytes());
        w.extend_from_slice(b"\x02\0\x10\0LIST");
        w.extend_from_slice(&(tags.len() as u32).to_le_bytes());
        w.extend_from_slice(&tags);
        w.extend_from_slice(b"data");
        w.extend_from_slice(&((n * 2) as u32).to_le_bytes());
        // (A second holds whole waves: it is made once.)
        let one: Vec<u8> = (0..RATE).flat_map(|i| ((crate::floats::sin((i * hz as usize % RATE) as f32 / RATE as f32 * core::f32::consts::TAU) * 12_000.0) as i16).to_le_bytes()).collect();
        (0..seconds).for_each(|_| w.extend_from_slice(&one));
        v.write_path(&format!("{FOLDER}\\{name}"), &w)?;
    }
    if !make {
        v.delete_entry(&dir)?;
    }
    Ok(())
}
