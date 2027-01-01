//! Smart tune: the Camera app's use of what it has learnt (`camlearn.rs`).
//!
//! On (the usual): sliders nobody touched follow the learnt settings by themselves,
//! frame by frame; one moved by hand stays where it was put until Reset. Off: nothing
//! moves by itself, but settings that would suit are suggested over the picture.
//! Every photo and video is a lesson; deleting one takes its lesson back.

use crate::camera::{self, Adjust};
use crate::camlearn::{self, Four, Kind, Lesson, Memory, Scene, Taste, Tuner, EV};
use lzcommon::campic::{FrameStats, Levels};
use crate::println;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use spin::Mutex;

const FILE: &str = "CAMLEARN.BIN";

static ON: AtomicBool = AtomicBool::new(true);
static MEMORY: Mutex<Memory> = Mutex::new(Memory { lessons: Vec::new() });
/// Settings changed by hand since the app opened or Reset (bits below).
static TOUCHED: AtomicU8 = AtomicU8::new(0);
const BRIGHTNESS: u8 = 1;
const CONTRAST: u8 = 2;
const SATURATION: u8 = 4;
const BALANCE: u8 = 8;
const EXPOSURE: u8 = 16;

/// What was found for the picture in view.
#[derive(Clone, Copy)]
struct Now {
    cam: u8,
    scene: Scene,
    tuned: Four,
    taste: Taste,
    /// The two together.
    v: Four,
    wb: u8,
    /// Exposure as it is, in 1/8 stops from plain automatic.
    ev: i8,
}
static NOW: Mutex<Option<Now>> = Mutex::new(None);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Suggestion {
    /// These settings (brightness, contrast, saturation; white balance), and whether
    /// they come from this person's photos rather than from the picture alone.
    Settings { v: [i8; 3], wb: u8, learnt: bool },
    /// Enhance is mostly on in scenes like this.
    Enhance,
    /// Dark, and something moves: only a tip.
    HoldStill,
}
static SUGGESTED: Mutex<Option<Suggestion>> = Mutex::new(None);
/// Looks in a row that no longer found the suggestion on show.
static STALE: AtomicU8 = AtomicU8::new(0);
/// Turned down since the app opened: which kind, in what scene.
static DECLINED: Mutex<Vec<(u8, Scene)>> = Mutex::new(Vec::new());

impl Suggestion {
    fn kind(&self) -> u8 {
        match self {
            Suggestion::Settings { .. } => 0,
            Suggestion::Enhance => 1,
            Suggestion::HoldStill => 2,
        }
    }

    /// Whether there is something to apply (else only a tip).
    pub fn usable(&self) -> bool {
        *self != Suggestion::HoldStill
    }

    pub fn text(&self) -> String {
        match self {
            Suggestion::HoldStill => String::from("Dark here: hold still for a clear photo"),
            Suggestion::Enhance => String::from("You often use Enhance in light like this"),
            Suggestion::Settings { v, wb, learnt } => {
                let have = camera::adjust();
                let mut t = String::from(if *learnt { "Your usual here:" } else { "Suggested:" });
                let mut sep = " ";
                for (name, new, old) in [("brightness", v[0], have.brightness), ("contrast", v[1], have.contrast), ("colour", v[2], have.saturation)] {
                    if new.abs_diff(old) >= 3 {
                        t.push_str(&format!("{sep}{name} {new:+}"));
                        sep = ", ";
                    }
                }
                if *wb != have.wb {
                    t.push_str(sep);
                    t.push_str(["white balance Auto", "white balance Sun", "white balance Cloud", "white balance Lamp"][(*wb & 3) as usize]);
                }
                t
            }
        }
    }
}

pub fn on() -> bool {
    ON.load(Ordering::Relaxed)
}

pub fn set_on(on: bool) {
    ON.store(on, Ordering::Relaxed);
    *SUGGESTED.lock() = None;
    println!("camera learning: smart tune {}", if on { "on" } else { "off" });
    save();
}

/// The settings in use: the person's own, with the learnt ones where nothing was
/// touched. (The infrared picture has only its exposure.)
pub fn shown() -> Adjust {
    let mut a = camera::adjust();
    if !on() || camera::SOURCE.load(Ordering::Relaxed) == 1 {
        return a;
    }
    let Some(n) = *NOW.lock() else { return a };
    let t = TOUCHED.load(Ordering::Relaxed);
    if t & BRIGHTNESS == 0 {
        a.brightness = n.v[0];
    }
    if t & CONTRAST == 0 {
        a.contrast = n.v[1];
    }
    if t & SATURATION == 0 {
        a.saturation = n.v[2];
    }
    if t & BALANCE == 0 {
        a.wb = n.wb;
    }
    a
}

/// The person changed the shown settings to `new`.
pub fn set_by_hand(new: Adjust) {
    let old = shown();
    let mut a = camera::adjust();
    let mut t = TOUCHED.load(Ordering::Relaxed);
    if new.brightness != old.brightness {
        a.brightness = new.brightness;
        t |= BRIGHTNESS;
    }
    if new.contrast != old.contrast {
        a.contrast = new.contrast;
        t |= CONTRAST;
    }
    if new.saturation != old.saturation {
        a.saturation = new.saturation;
        t |= SATURATION;
    }
    if new.wb != old.wb {
        a.wb = new.wb;
        t |= BALANCE;
    }
    if (new.auto_exp, new.exposure) != (old.auto_exp, old.exposure) {
        a.auto_exp = new.auto_exp;
        a.exposure = new.exposure;
        t = if new.auto_exp { t & !EXPOSURE } else { t | EXPOSURE };
    }
    camera::set_adjust(a);
    TOUCHED.store(t, Ordering::Relaxed);
    // What was suggested was for the settings before.
    *SUGGESTED.lock() = None;
}

/// Reset: everything back to automatic.
pub fn reset() {
    camera::set_adjust(Adjust::DEFAULT);
    TOUCHED.store(0, Ordering::Relaxed);
    *SUGGESTED.lock() = None;
}

/// Something is set by hand (Reset has something to do).
pub fn changed_by_hand() -> bool {
    TOUCHED.load(Ordering::Relaxed) != 0 || camera::adjust() != Adjust::DEFAULT
}

/// The app closed: with Smart tune on, the next visit starts from what was learnt.
pub fn leave() {
    if on() {
        reset();
    }
    DECLINED.lock().clear();
    *SUGGESTED.lock() = None;
    *NOW.lock() = None;
}

/// Exposure steering for the automatic exposure, in 1/8 stops.
pub fn ev() -> i8 {
    if !on() {
        return 0;
    }
    NOW.lock().map_or(0, |n| n.v[EV])
}

/// One look at the live picture, a few times a second. `samples`: `campic::sample`;
/// `total`: the frame's exposure x gain; `auto`: what plain automatic would use;
/// `moving`: something (or the hand) moves.
#[allow(clippy::too_many_arguments)]
pub fn look(tuner: &mut Tuner, cam: u8, samples: &[u64], levels: &Levels, stats: &FrameStats, noise: u32, total: u32, auto: u32, moving: bool, recording: bool) {
    let scene = Scene::of(stats, levels, total);
    let settled = tuner.look(samples, levels, stats, noise, scene, recording, &MEMORY.lock(), cam);
    let video = camera::VIDEO_MODE.load(Ordering::Relaxed);
    let taste = MEMORY.lock().taste(cam, video, &scene);
    let (v, wb) = camlearn::settings(&tuner.v, &taste);
    let now = Now { cam, scene, tuned: tuner.v, taste, v, wb, ev: camlearn::ev_between(total, auto) };
    *NOW.lock() = Some(now);
    if settled {
        println!("camera learning: settled on {:?} (light {}, noise {noise}, taste {:?} from {})", tuner.v, scene.light, taste.v, taste.seen);
        let l = Lesson { kind: Kind::Tuned, cam, video: false, scene, v: tuner.v, wb: 0, enhance: false, photo: 0 };
        MEMORY.lock().learn(l);
        // Kept for next time with the next photo's lesson: not worth a disk write alone.
    }
    if !recording {
        let s = suggest(&now, tuner.settled(), moving, video);
        let mut g = SUGGESTED.lock();
        // Settings follow slowly (the text would dance), and what is on show goes only
        // after ~4 s without cause: it must not vanish under a finger.
        let stale = if s.is_none() && g.is_some() { STALE.fetch_add(1, Ordering::Relaxed) } else { STALE.store(0, Ordering::Relaxed); u8::MAX };
        let same = matches!((&*g, &s), (Some(Suggestion::Settings { v: a, wb: x, .. }), Some(Suggestion::Settings { v: b, wb: y, .. })) if x == y && a.iter().zip(b).all(|(a, b)| a.abs_diff(*b) < 4));
        if !same && stale >= 12 {
            STALE.store(0, Ordering::Relaxed);
            *g = s;
        }
    }
}

fn suggest(n: &Now, settled: bool, moving: bool, video: bool) -> Option<Suggestion> {
    let declined = |k: u8| DECLINED.lock().iter().any(|(d, s)| *d == k && s.unlike(&n.scene) < 2.0);
    if !on() && settled && !declined(0) {
        // Only for what wasn't set by hand: a person's own choice isn't argued with.
        let (a, t) = (camera::adjust(), TOUCHED.load(Ordering::Relaxed));
        let pick = |bit: u8, new: i8, old: i8| if t & bit == 0 { new } else { old };
        let v = [pick(BRIGHTNESS, n.v[0], a.brightness), pick(CONTRAST, n.v[1], a.contrast), pick(SATURATION, n.v[2], a.saturation)];
        let wb = if t & BALANCE == 0 { n.wb } else { a.wb };
        if v[0].abs_diff(a.brightness).max(v[1].abs_diff(a.contrast)).max(v[2].abs_diff(a.saturation)) >= 6 || wb != a.wb {
            let learnt = n.taste.seen >= 2 && (n.taste.wb != 0 || n.taste.v[..3].iter().any(|d| d.abs() >= 4));
            return Some(Suggestion::Settings { v, wb, learnt });
        }
    }
    if n.taste.enhance && !video && !camera::ENHANCE.load(Ordering::Relaxed) && !declined(1) {
        return Some(Suggestion::Enhance);
    }
    if moving && n.scene.night() > 60 && !video && !declined(2) {
        return Some(Suggestion::HoldStill);
    }
    None
}

/// What to show over the picture, if anything.
pub fn suggestion() -> Option<Suggestion> {
    if camera::SOURCE.load(Ordering::Relaxed) == 1 || !camera::live_running() || camera::recording_secs().is_some() {
        return None;
    }
    *SUGGESTED.lock()
}

/// "Use" was tapped.
pub fn accept() {
    let Some(s) = SUGGESTED.lock().take() else { return };
    println!("camera learning: used \"{}\"", s.text());
    match s {
        Suggestion::Settings { v, wb, .. } => {
            // Not "by hand": later suggestions may still change them.
            let mut a = camera::adjust();
            (a.brightness, a.contrast, a.saturation, a.wb) = (v[0], v[1], v[2], wb);
            camera::set_adjust(a);
        }
        Suggestion::Enhance => camera::ENHANCE.store(true, Ordering::Relaxed),
        Suggestion::HoldStill => {}
    }
}

/// The suggestion was waved away: not again in this kind of light until the app reopens.
pub fn decline() {
    let Some(s) = SUGGESTED.lock().take() else { return };
    if let Some(n) = *NOW.lock() {
        DECLINED.lock().push((s.kind(), n.scene));
    }
}

/// What a photo or video taken now would teach.
pub fn lesson(video: bool) -> Option<Lesson> {
    let n = (*NOW.lock())?;
    let a = shown();
    let touched = TOUCHED.load(Ordering::Relaxed);
    let less = |used: i32, tuned: i8| (used - tuned as i32).clamp(-100, 100) as i8;
    let exposure = if !a.auto_exp { n.ev as i32 } else if on() { n.v[EV] as i32 } else { 0 };
    Some(Lesson {
        kind: if touched != 0 { Kind::Chosen } else { Kind::Kept },
        cam: n.cam,
        video,
        scene: n.scene,
        v: [less(a.brightness as i32, n.tuned[0]), less(a.contrast as i32, n.tuned[1]), less(a.saturation as i32, n.tuned[2]), less(exposure, n.tuned[EV])],
        wb: a.wb,
        enhance: !video && camera::ENHANCE.load(Ordering::Relaxed),
        photo: 0,
    })
}

/// The photo or video was saved as `name`: learn from it. (On a thread of its own:
/// this writes to the disk.)
pub fn learn(l: Option<Lesson>, name: &str) {
    let Some(mut l) = l else { return };
    l.photo = camera::media_number(name).unwrap_or(0) as u16;
    let taken = {
        let mut m = MEMORY.lock();
        m.learn(l);
        m.taken()
    };
    println!("camera learning: {name} teaches {:?} {:?} (white balance {}, enhance {}); {taken} photos and videos so far", l.kind, l.v, l.wb, l.enhance);
    write();
}

/// A photo or video was deleted: forget what it taught.
pub fn deleted(name: &str) {
    let n = camera::media_number(name).unwrap_or(0) as u16;
    if n != 0 && MEMORY.lock().unlearn(n) {
        println!("camera learning: {name} deleted, its lesson too");
        save();
    }
}

/// Start again from nothing.
pub fn forget() {
    MEMORY.lock().lessons.clear();
    *NOW.lock() = None;
    *SUGGESTED.lock() = None;
    println!("camera learning: forgot everything");
    save();
}

/// Photos and videos learnt from.
pub fn taken() -> usize {
    MEMORY.lock().taken()
}

/// Read what was learnt before (once; reads the disk).
pub fn load() {
    static DONE: AtomicBool = AtomicBool::new(false);
    if DONE.swap(true, Ordering::SeqCst) {
        return;
    }
    let data = crate::files::stick().and_then(|(disk, start)| crate::fat::Volume::open_at(disk, start).ok()).and_then(|v| v.read_path(FILE).ok().flatten());
    if let Some((mut m, on)) = data.and_then(|d| Memory::from_bytes(&d)) {
        let mut g = MEMORY.lock();
        // Anything learnt while this was read comes after it.
        m.lessons.append(&mut g.lessons);
        println!("camera learning: {} photos and videos remembered, smart tune {}", m.taken(), if on { "on" } else { "off" });
        *g = m;
        ON.store(on, Ordering::Relaxed);
    }
}

fn save() {
    let _ = crate::sched::spawn(write);
}

fn write() {
    static ONE: Mutex<()> = Mutex::new(());
    let _one = ONE.lock();
    let data = MEMORY.lock().to_bytes(on());
    let r = crate::files::stick().ok_or(String::from("no disk")).and_then(|(disk, start)| crate::fat::Volume::open_at(disk, start)?.write_path(FILE, &data));
    if let Err(e) = r {
        println!("camera learning: couldn't save: {e}");
    }
}

/// `cam learn [on|off|forget]`: what has been learnt.
pub fn command(what: Option<&str>) {
    match what {
        Some("on") => set_on(true),
        Some("off") => set_on(false),
        Some("forget") => forget(),
        _ => {
            let m = MEMORY.lock();
            println!("smart tune {}: {} photos and videos, {} scenes tuned", if on() { "on" } else { "off" }, m.taken(), m.lessons.len() - m.taken());
            for l in m.lessons.iter().rev().take(12) {
                println!("  {:?} {}{} light {} -> brightness {:+} contrast {:+} colour {:+} exposure {:+}/8 wb {}{}", l.kind, if l.cam == 2 { "back" } else { "front" }, if l.video { " video" } else { "" }, l.scene.light, l.v[0], l.v[1], l.v[2], l.v[3], l.wb, if l.enhance { " enhance" } else { "" });
            }
            drop(m);
            if let Some(n) = *NOW.lock() {
                println!("  now: {:?}, tuned {:?}, taste {:?}", n.scene, n.tuned, n.taste);
            }
            println!("  suggestion: {}", suggestion().map_or(String::from("none"), |s| s.text()));
        }
    }
}
