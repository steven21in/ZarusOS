//! Video (`View::Video`): the films on Zarus OS's drives.
//!
//! The player itself is the same program as Music's, PLAYER.EXE (apps/player), started for
//! this window (`WIN`); its system calls are in user/play.rs. This adds keys, menu commands,
//! the films given to it from Files, and the full screen.

use super::*;
use crate::user::applink;
use progwin::ProgWin;

/// The `TILES` index of Video.
pub(super) const TILE: usize = 17;
/// Where films were left, and settings (apps/player/src/video.rs).
const KEPT: &str = "ZARUS\\VIDEO.TXT";
/// Where the film was when Video was closed.
const PLACE: &str = "ZARUS\\VIDEOAT.TXT";

pub(crate) static WIN: ProgWin = ProgWin::new(progwin::Def {
    index: 3,
    view: View::Video,
    tile: TILE,
    exe: "PLAYER.EXE",
    file: crate::sysfiles::PLAYER,
    word: "video",
    stopped: "Video stopped working. Your films are as they were.",
    quit: || GIVEN.lock().clear(),
    ending: || {
        crate::user::play::ended(&WIN);
        pip::end();
        FULL.store(false, Ordering::Relaxed);
        // (The program is ended at once: its place is kept for it.)
        if let Ok(s) = WIN.line("position ").parse::<u64>() {
            let _ = crate::sched::spawn(move || {
                musicapp::write(PLACE, &format!("last\t{}\n", s * 1_000_000));
            });
        }
    },
    put_by: || true, // (`ending` keeps the place)
});

/// Films on their way from Files: the lasting address of the folder, and the name.
static GIVEN: Mutex<alloc::collections::VecDeque<(String, String)>> = Mutex::new(alloc::collections::VecDeque::new());
/// The film has the whole screen while Video is in front.
static FULL: AtomicBool = AtomicBool::new(false);

/// Files the player can show. Keep in step with `KINDS` in apps/player/src/film.rs.
const FILMS: [&str; 7] = ["mp4", "m4v", "mov", "mkv", "webm", "avi", "3gp"];
const SUBTITLES: [&str; 2] = ["srt", "vtt"];

/// Is `name` a film Video plays?
pub(super) fn can_play(name: &str) -> bool {
    musicapp::has_ext(name, &FILMS)
}

/// The films and subtitles among a folder's files.
pub(crate) fn wanted(name: &str) -> bool {
    can_play(name) || musicapp::has_ext(name, &SUBTITLES)
}

/// Is a film playing now?
pub(crate) fn playing() -> bool {
    WIN.link.pid() != 0 && WIN.line("playing ") == "1"
}

/// Is somebody watching a film? The screen stays bright then.
pub(crate) fn watching() -> bool {
    (view() == View::Video || pip::shown()) && playing()
}

/// Something else plays now, or the Surface goes to sleep.
pub(crate) fn pause() {
    if playing() {
        WIN.send(applink::EV_COMMAND, applink::PAUSE);
    }
}

/// Should the window in front have the whole screen?
pub(super) fn full() -> bool {
    FULL.load(Ordering::Relaxed)
}

/// Its window comes back without the whole screen.
pub(super) fn no_full() {
    FULL.store(false, Ordering::Relaxed);
}

/// Touch is locked: the bars at the top stay away too.
pub(super) fn locked() -> bool {
    view() == View::Video && WIN.line("locked ") == "1"
}

/// The program wants the whole screen, or its window back.
pub(crate) fn set_full(on: bool) {
    if FULL.swap(on, Ordering::Relaxed) != on && view() == View::Video {
        // (On a thread of its own: the program goes on meanwhile.)
        let _ = crate::sched::spawn(|| {
            *NEXT_ANIM.lock() = Anim::None;
            show(View::Video);
        });
    }
}

/// The program said something new. With the controls the pointer goes too, until it is moved.
pub(crate) fn told() {
    static CONTROLS: AtomicBool = AtomicBool::new(false);
    let on = WIN.line("controls ") == "1";
    if CONTROLS.swap(on, Ordering::Relaxed) && !on && view() == View::Video && floating::full() {
        framebuffer::with_console(|c| c.set_pointer(None));
    }
}

/// A key from a physical keyboard. The shortcuts are in its menus.
pub(super) fn key(key: crate::xhci::Key) -> bool {
    use crate::xhci::Key;
    let c = match key {
        Key::Char(c) => c,
        Key::Enter => '\r',
        Key::Escape => '\u{1b}',
        Key::Backspace => '\u{8}',
        Key::Left => '\u{2190}',
        Key::Up => '\u{2191}',
        Key::Right => '\u{2192}',
        Key::Down => '\u{2193}',
        Key::Tab | Key::Media(_) | Key::Shortcut(..) => return false,
    };
    WIN.send(applink::EV_KEY, c as i32);
    true
}

/// A menu command by its label. The order is `Cmd::ALL` in apps/player/src/video.rs.
pub(super) fn command(label: &str) {
    #[rustfmt::skip]
    const ALL: [&str; 16] = [
        "Play or Pause", "10 Seconds Back", "10 Seconds Forward", "Slower", "Faster", "Normal Speed", "Subtitles", "Full Screen", "Lock Touch",
        "All Videos", "Look for Videos Again", "From the Start",
        "Zoom In", "Zoom Out", "Whole Picture", "Picture in Picture",
    ];
    if let Some(n) = ALL.iter().position(|l| *l == label) {
        WIN.send(applink::EV_COMMAND, n as i32);
    }
}

/// Can menu row `label` be used now?
pub(super) fn can(label: &str) -> bool {
    match label {
        "Look for Videos Again" | "Close Window" => true,
        "Subtitles" => !matches!(WIN.line("lines ").as_str(), "" | "0"),
        _ => !WIN.line("film ").is_empty(),
    }
}

/// A keyboard's Play, Next, Previous or Stop key. False: they are for Music.
pub(super) fn media_key(usage: u16) -> bool {
    if WIN.line("film ").is_empty() || view() != View::Video && !playing() && !pip::shown() {
        return false;
    }
    match usage {
        crate::xhci::MEDIA_NEXT => command("10 Seconds Forward"),
        crate::xhci::MEDIA_PREVIOUS => command("10 Seconds Back"),
        crate::xhci::MEDIA_STOP => pause(),
        _ => command("Play or Pause"),
    }
    true
}

/// Files' Open: play film `k` of the folder there. On its own thread (it uses the drive).
pub(super) fn open(k: usize) {
    if !app_or_offer(TILE) {
        return;
    }
    match progopen::picked(k) {
        Ok(f) => GIVEN.lock().push_back(f),
        Err(e) => return notify(Some(TILE), "Video", &e),
    }
    show(View::Video);
    if WIN.link.pid() != 0 {
        WIN.send(applink::EV_GIVEN, 0);
    }
}

/// The next film from Files: address and name.
pub(crate) fn given() -> Option<(String, String)> {
    GIVEN.lock().pop_front()
}

pub(crate) fn keep(t: &str) -> bool {
    musicapp::write(KEPT, t)
}

/// What was kept, then where the last film was.
pub(crate) fn kept() -> String {
    musicapp::with_place(KEPT, PLACE)
}

// ---- a film for the UI tests ----

/// `uitest films [clear]`: a film of 30 seconds with subtitles in a folder of its own, or
/// away with it.
pub fn test_films(make: bool) -> Result<(), String> {
    const FOLDER: &str = "Test films";
    const FILES: [&str; 2] = ["Evening on the lake.avi", "Evening on the lake.srt"];
    const WORDS: &[u8] = b"1\n00:00:00,000 --> 00:00:30,000\nWe should have brought the other boat.\n";
    /// A picture a second, each shown ten times.
    const SECONDS: usize = 30;
    const W: usize = 320;
    const H: usize = 176;
    let (v, _) = crate::fat::boot_volume()?;
    let dir = match v.find_name(v.folder(0), FOLDER)? {
        Some(e) => e,
        None if make => v.create_dir_in(v.folder(0), FOLDER)?,
        None => return Ok(()),
    };
    if !make {
        // Only what was put there, and the folder once it is empty.
        for name in FILES {
            if let Some(e) = v.find_name(v.folder(dir.first), name)? {
                v.delete_entry(&e)?;
            }
        }
        return v.delete_entry(&dir).map_err(String::from);
    }
    let encoder = crate::mjpeg::Encoder::new(W, H, 80);
    let mut frames = Vec::new();
    for s in 0..SECONDS {
        // Evening sky over water, the sun a little lower each second.
        let sun = (W as i32 / 2, 40 + s as i32 * 2);
        let px: Vec<u32> = (0..W * H)
            .map(|i| {
                let (x, y) = ((i % W) as i32, (i / W) as i32);
                let (dx, dy) = (x - sun.0, y - sun.1);
                match y {
                    y if y >= 112 => 0x1C_3A_5E + (y as u32 - 112) / 8 * 0x01_02_03,
                    _ if dx * dx + dy * dy < 400 => 0xFF_D8_70,
                    y => (0x50 + y as u32) << 16 | (0x40 + y as u32 / 2) << 8 | (0x90 - y as u32 / 2),
                }
            })
            .collect();
        let one = encoder.encode(&px, W);
        (0..10).for_each(|_| frames.push(one.clone()));
    }
    v.write_path(&format!("{FOLDER}\\{}", FILES[0]), &crate::mjpeg::avi(&frames, W as u32, H as u32, 100_000))?;
    v.write_path(&format!("{FOLDER}\\{}", FILES[1]), WORDS)?;
    Ok(())
}
