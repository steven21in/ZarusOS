//! System calls for PLAYER.EXE (apps/player), the program behind Music and
//! Video.
//! Only the program the desktop started for it may use them (src/musicapp.rs, src/videoapp.rs).
//!
//!   LzPlayEvent(*event (40 bytes), ms) -> 0/1     LzPlayPresent(surface, x|y, w|h)
//!   LzPlayHost(op, a, b, c): folders, files, sound, the clipboard, what plays,
//!     connections to radio stations (playnet.rs), the whole screen

use lzapp::play as op;
use super::applink::{self, PIECE, readable, user_text};
use super::playnet;
use super::win32::{Func, arg};
use super::{Frame, read_user, write_user};
use crate::desktop::{musicapp, videoapp};
use crate::desktop::progwin::ProgWin;
use crate::files::Pieces;
use crate::sound::Stream;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU32, Ordering};
use spin::Mutex;

/// Files one player has open at a time.
const FILES_MAX: usize = 8;
/// What the mixer holds of a song: enough for the player to be busy meanwhile.
const HOLD_MS: usize = 1500;
/// Most text taken from the clipboard or put on it.
const CLIP_MAX: usize = 1 << 20;
/// The library with everything in it is a few MB at most.
const KEEP_MAX: usize = 32 << 20;
/// The largest side of a cover.
const COVER_MAX: usize = 512;

/// What a player uses, beside its window.
struct State {
    win: &'static ProgWin,
    /// Text on its way to it: a list, or why something failed.
    text: Mutex<String>,
    files: Mutex<Vec<Option<Arc<Pieces>>>>,
    sound: Mutex<Option<Stream>>,
    /// The sound's rate, to start it again after `sound stop`.
    rate: AtomicU32,
}

impl State {
    const fn new(win: &'static ProgWin) -> State {
        State { win, text: Mutex::new(String::new()), files: Mutex::new(Vec::new()), sound: Mutex::new(None), rate: AtomicU32::new(0) }
    }
}

static MUSIC: State = State::new(&musicapp::WIN);
static VIDEO: State = State::new(&videoapp::WIN);
static STATES: [&State; 2] = [&MUSIC, &VIDEO];

/// The player this call is from.
fn caller() -> Option<&'static State> {
    STATES.into_iter().find(|s| s.win.link.ours())
}

/// The program of `win` ended: its sound stops.
pub fn ended(win: &ProgWin) {
    if let Some(s) = STATES.iter().find(|s| core::ptr::eq(s.win, win)) {
        *s.sound.lock() = None;
        s.files.lock().clear();
        s.text.lock().clear();
        if !s.video() {
            playnet::ended(playnet::MUSIC);
        }
    }
}

fn play_event(f: &mut Frame) -> u64 {
    caller().map_or(0, |s| s.win.link.event(f))
}

fn play_present(f: &mut Frame) -> u64 {
    caller().map_or(0, |s| applink::present(s.win, f))
}

impl State {
    /// Video (or Music)?
    fn video(&self) -> bool {
        core::ptr::eq(self.win, &videoapp::WIN)
    }

    /// Keep an answer's text; 1 for a good one, 0 for an error.
    fn told(&self, r: Result<String, String>) -> u64 {
        let (ok, t) = match r {
            Ok(t) => (1, t),
            Err(t) => (0, t),
        };
        *self.text.lock() = t;
        ok
    }

    fn open_sound(&self, rate: u32) -> Result<(), String> {
        *self.sound.lock() = None;
        self.rate.store(rate, Ordering::Relaxed);
        *self.sound.lock() = Some(Stream::open_long(if self.video() { "Video" } else { "Music" }, rate, 2, HOLD_MS)?);
        Ok(())
    }
}

fn play_host(f: &mut Frame) -> u64 {
    let Some(s) = caller() else { return 0 };
    let (op, a, b, c) = (arg(f, 0) as u32, arg(f, 1), arg(f, 2), arg(f, 3));
    match op {
        // The text kept last, from byte c on.
        op::TEXT => {
            let t = s.text.lock().clone();
            let n = t.len().saturating_sub(c as usize).min(b as usize).min(PIECE);
            (n > 0 && write_user(a, &t.as_bytes()[c as usize..c as usize + n])) as u64 * n as u64
        }
        // How long it is.
        op::TEXT_LEN => s.text.lock().len() as u64,
        op::ROOTS => s.told(Ok(musicapp::roots())),
        op::LIST => s.told(musicapp::list(&user_text(a, b.min(4096)), if s.video() { videoapp::wanted } else { musicapp::wanted })),
        // Open "address\tname": its size << 8 | its number + 1, or 0.
        op::OPEN => {
            let t = user_text(a, b.min(4096));
            let (to, name) = t.split_once('\t').unwrap_or((&t, ""));
            match musicapp::file(to, name) {
                Ok((p, size)) => {
                    let mut all = s.files.lock();
                    let k = all.iter().position(Option::is_none).unwrap_or(all.len());
                    if k >= FILES_MAX {
                        drop(all);
                        return s.told(Err(String::from("Too many files are open.")));
                    }
                    if k == all.len() {
                        all.push(None);
                    }
                    all[k] = Some(Arc::new(p));
                    size << 8 | (k as u64 + 1)
                }
                Err(e) => s.told(Err(e)),
            }
        }
        // Its bytes, to a, from b on: c's low half says how many, the high one which file.
        op::READ => {
            let (n, k) = (c as u32 as usize, (c >> 32) as usize);
            let p = s.files.lock().get(k).cloned().flatten();
            p.is_some_and(|p| n <= PIECE && p.read(b, n).is_ok_and(|v| v.len() == n && write_user(a, &v))) as u64
        }
        op::CLOSE => {
            if let Some(p) = s.files.lock().get_mut(a as usize) {
                *p = None;
            }
            1
        }
        // The library: to keep, and the one kept.
        op::KEEP => {
            let n = b as usize;
            if n > KEEP_MAX || !readable(a, n) {
                return 0;
            }
            let mut t = alloc::vec![0u8; n];
            for (k, part) in t.chunks_mut(PIECE).enumerate() {
                applink::piece(a)(k * PIECE, part);
            }
            let t = String::from_utf8_lossy(&t);
            (if s.video() { videoapp::keep(&t) } else { musicapp::keep(&t) }) as u64
        }
        op::KEPT => s.told(Ok(if s.video() { videoapp::kept() } else { musicapp::kept() })),
        // The next song or film from Files, "address\tname".
        op::GIVEN => match if s.video() { videoapp::given() } else { musicapp::given() } {
            Some((to, name)) => s.told(Ok(alloc::format!("{to}\t{name}"))),
            None => 0,
        },
        // Sound: start at rate a.
        op::SOUND => s.told(s.open_sound(a as u32).map(|_| String::new())),
        // b samples at a (left, right...): how many were taken; !0: the sound was stopped.
        op::WRITE => {
            let n = (b as usize).min(PIECE / 2);
            let Some(d) = read_user(a, n as u64 * 2) else { return 0 };
            let v: Vec<i16> = d.as_chunks::<2>().0.iter().map(|c| i16::from_le_bytes(*c)).collect();
            let g = s.sound.lock();
            match g.as_ref().filter(|p| p.there()) {
                Some(p) => p.write(&v) as u64,
                None => !0,
            }
        }
        // Frames not heard yet.
        op::LEFT => s.sound.lock().as_ref().map_or(0, |p| p.left()) as u64,
        // Pause (a 1) or go on.
        op::PAUSE => {
            let gone = {
                let g = s.sound.lock();
                g.as_ref().inspect(|p| p.pause(a != 0)).is_none_or(|p| !p.there())
            };
            let rate = s.rate.load(Ordering::Relaxed);
            if gone && a == 0 && rate != 0 { s.told(s.open_sound(rate).map(|_| String::new())) } else { 1 }
        }
        // Forget what waits.
        op::EMPTY => {
            s.sound.lock().iter().for_each(|p| p.empty());
            1
        }
        // The volume, | 256: muted, | 512: it goes up to 200 (the booster); and to set it
        // (a, b: muted).
        op::VOLUME => crate::sound::volume() as u64 | (crate::sound::MUTED.load(Ordering::Relaxed) as u64) << 8 | ((crate::sound::loudest() > 100) as u64) << 9,
        op::SET_VOLUME => {
            crate::desktop::levels::set_volume(a.min(crate::sound::loudest() as u64) as u8, b != 0);
            1
        }
        op::COPY => {
            crate::clipboard::set_text(&user_text(a, b.min(CLIP_MAX as u64)));
            1
        }
        op::PASTE => s.told(Ok(match crate::clipboard::get() {
            Some(crate::clipboard::Clip::Text(t)) if t.len() <= CLIP_MAX => t,
            _ => String::new(),
        })),
        op::REPORT => {
            let was = s.win.line("playing ");
            s.win.report(user_text(a, b));
            if was != "1" && s.win.line("playing ") == "1" {
                // One of the two at a time.
                if s.video() { musicapp::pause() } else { videoapp::pause() }
            }
            if s.video() { videoapp::told() } else { musicapp::refresh_card() }
            1
        }
        // The playing song's cover: a * a pixels at b.
        op::COVER => {
            let side = a as usize;
            if !(1..=COVER_MAX).contains(&side) {
                return 0;
            }
            let Some(d) = read_user(b, (side * side * 4) as u64) else { return 0 };
            let px: Vec<u32> = d.as_chunks::<4>().0.iter().map(|c| u32::from_le_bytes(*c)).collect();
            musicapp::set_cover(side, &px);
            1
        }
        // Why the program is about to stop.
        op::STOPPED => {
            crate::println!("[{}] stopped: {}", if s.video() { "video" } else { "music" }, user_text(a, b.min(500)));
            1
        }
        // The internet: connect to "name:port", how that goes (3: failed), send, take, hang up.
        op::CONNECT => match playnet::connect(playnet::MUSIC, &user_text(a, b.min(300))) {
            Ok(k) => k,
            Err(e) => s.told(Err(e)),
        },
        op::LINK => match playnet::state(playnet::MUSIC, a) {
            Ok(n) => n,
            Err(e) => {
                s.told(Err(e));
                3
            }
        },
        op::SEND => read_user(a, b.min(PIECE as u64)).map_or(0, |d| playnet::send(playnet::MUSIC, c, &d)) as u64,
        op::RECEIVE => {
            let n = (b as usize).min(PIECE);
            if !readable(a, n) {
                return 0;
            }
            let d = playnet::receive(playnet::MUSIC, c, n);
            (!d.is_empty() && write_user(a, &d)) as u64 * d.len() as u64
        }
        op::HANG_UP => {
            playnet::hang_up(playnet::MUSIC, a);
            1
        }
        // Seconds since 1970.
        op::CLOCK => crate::zones::gmt_now().unwrap_or(0) as u64,
        // Which window it is for: Music's (0) or Video's.
        op::WHICH => s.video() as u64,
        // The whole screen for it (a 1), or its window again.
        op::FULL if s.video() => {
            videoapp::set_full(a != 0);
            1
        }
        // The screen's brightness + 1 (0: it can't be changed), and to set it.
        op::LIGHT => crate::power::brightness().map_or(0, |v| v.min(100) as u64 + 1),
        op::SET_LIGHT => {
            crate::desktop::levels::set_brightness(a.min(100) as u8);
            1
        }
        // The small window over other apps: into it (1), back to the app (2), away (0).
        op::SMALL if s.video() => {
            crate::desktop::pip::set(a);
            1
        }
        _ => 0,
    }
}

pub static FUNCS: &[(&str, Func)] = &[("LzPlayEvent", play_event), ("LzPlayPresent", play_present), ("LzPlayHost", play_host)];
