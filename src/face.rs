//! Face ID with the IR camera and its light, working like Windows Hello:
//!
//! - Finding the face: a trained face finder (YuNet) looks at the whole
//!   picture, so the face may be anywhere in it, a little tilted or turned, near or
//!   far. It also gives 5 landmarks (eyes, nose tip, mouth corners).
//! - Recognising it: the face is straightened onto a 112x112 layout by its landmarks
//!   and a face-recognition network (SFace) turns it into 128 numbers. The same person
//!   gives nearly the same numbers in any light or pose; others are far apart. Each
//!   account keeps several of these vectors; a look is compared with all of them.
//! - Not fooled by a photo: our IR light lights near skin more than far skin, so the
//!   light-on minus light-off picture shows the face's relief; a flat picture has none
//!   (and phone or laptop screens look black to the IR camera).
//! - Speed: the camera keeps running while a separate thread looks at the newest
//!   picture pair, so the light's on/off rhythm is never disturbed.
//!
//! The networks run in a program of their own, FACEID.EXE (apps/faceid, asked through
//! user/faceprog.rs), and are system files (\ZARUS\MODELS\, made by `zarus.py
//! models`). It only sees pictures: the saved faces, the comparison, the test for a real
//! face and the decision to unlock are here. Face vectors stay on this Surface (FACE.BIN, FACE1.BIN, ...).

use crate::camera::{ir_px, ir_run, IR_H, IR_W};
use crate::facenet::{self, Det, VEC};
use crate::framebuffer::Color;
use crate::println;
use crate::user::faceprog::{self, DET_FILE, Fault, REC_FILE};
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU8, Ordering};
use spin::Mutex;

/// Face files: FACE.BIN for the first account (slot 0), FACE1.BIN, FACE2.BIN...
fn file(slot: u8) -> [u8; 11] {
    let mut f = *b"FACE    BIN";
    if slot > 0 {
        f[4] = b'0' + slot % 10;
    }
    f
}
const MAGIC: &[u8; 8] = b"LZFACE04";
/// Older face files (texture matcher): set up again.
const MAGIC_OLD: [&[u8; 8]; 3] = [b"LZFACE01", b"LZFACE02", b"LZFACE03"];

const NO_MODELS: &str = "Face ID's model files are missing (on the PC: zarus.py models, then update)";
const NO_PROGRAM: &str = "Face ID's program (FACEID.EXE) is missing or doesn't start: update Zarus OS";
const BROKE: &str = "couldn't look at this picture";

fn why(f: Fault) -> &'static str {
    match f {
        Fault::NoNets => NO_MODELS,
        Fault::NoProgram => NO_PROGRAM,
        Fault::Broke => BROKE,
    }
}

/// Accept a look when its cosine similarity to one of the account's vectors is at
/// least this (x1000). SFace's own limit for colour photos is 0.363; ours starts
/// higher (safer) and is tuned from the Surface's logs. `face limit 0.45`.
static LIMIT: AtomicU32 = AtomicU32::new(450);
/// One look this far above the limit unlocks on its own (otherwise two looks must agree).
const STRONG: f32 = 0.15;
/// The best account must beat the next one by this much.
const MARGIN: f32 = 0.08;
/// Head turn allowed (nose offset in eye distances): unlocking, and setting up.
const YAW_UNLOCK: f32 = 0.30;
const YAW_ENROL: f32 = 0.50;
/// Eye distance in camera pixels (640x480): nearer than about 70 cm, farther than about 12 cm.
const EYES_MIN: f32 = 34.0;
const EYES_MAX: f32 = 230.0;
/// Below this relief (%) the face is flat: a photo or a print.
const RELIEF_MIN: i32 = 3;
/// Vectors per account: set-up ones are kept, learnt ones roll over.
const MAX_VECS: usize = 40;
const ENROL_WANT: usize = 12;

/// The light-on minus light-off picture is kept at a quarter of the size.
const SW: usize = IR_W / 4;
const SH: usize = IR_H / 4;
/// Depth grid side and size.
const DG: usize = 12;
const DEPTH: usize = DG * DG;

struct Store {
    vecs: Vec<[f32; VEC]>,
    /// The first `enrolled` came from setting up (never rolled over).
    enrolled: usize,
}

/// Per slot: None = not read yet, Some(None) = nothing enrolled.
static STORES: Mutex<[Option<Option<Store>>; 8]> = Mutex::new([const { None }; 8]);
/// The signed-in account's slot: enrol / check / forget use it.
static SLOT: AtomicU8 = AtomicU8::new(0);

pub fn set_slot(slot: u8) {
    SLOT.store(slot.min(7), Ordering::Relaxed);
}

fn slot() -> u8 {
    SLOT.load(Ordering::Relaxed)
}

fn limit() -> f32 {
    LIMIT.load(Ordering::Relaxed) as f32 / 1000.0
}

/// `face limit 0.45`: change the accept limit (kept in FACEOPTS.TXT; the Face ID
/// app's "How strict" then shows Custom).
pub fn set_limit(v: f32) {
    let v = (v.clamp(0.2, 0.9) * 1000.0) as u32;
    let mut o = opts();
    o.strict = STRICT_LIMITS.iter().position(|&l| l == v).unwrap_or(3) as u8;
    o.limit = v;
    set_opts(o);
    println!("face: accept limit now {:.3}", limit());
}

// ---- options (the Face ID app; FACEOPTS.TXT on the boot disk) -----------------------

/// Accept limits (x1000) of the app's Relaxed, Balanced and Strict.
pub const STRICT_LIMITS: [u32; 3] = [400, 450, 520];

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Opts {
    /// 0 Relaxed, 1 Balanced, 2 Strict, 3 Custom (`face limit`).
    pub strict: u8,
    /// The accept limit x1000.
    pub limit: u32,
    /// Flat pictures (photos, prints) are refused (IR relief check).
    pub depth: bool,
    /// Unlocking needs the face turned to the screen (not just seen).
    pub facing: bool,
    /// Face ID looks for you on the lock screen.
    pub lock_screen: bool,
    /// "Welcome back, NAME" for a moment before the desktop.
    pub welcome: bool,
    /// Weak but accepted looks are kept (follows slow changes).
    pub learn_good: bool,
    /// After a PIN unlock, near misses of the minute before are kept.
    pub learn_pin: bool,
    /// The camera picture is shown as a mirror.
    pub mirror: bool,
}

impl Opts {
    pub const DEFAULT: Opts = Opts { strict: 1, limit: 450, depth: true, facing: true, lock_screen: true, welcome: true, learn_good: true, learn_pin: true, mirror: true };
}

const OPTS_FILE: &[u8; 11] = b"FACEOPTSTXT";
static OPTS: Mutex<Option<Opts>> = Mutex::new(None);

/// The Face ID options (read from the disk the first time).
pub fn opts() -> Opts {
    if let Some(o) = *OPTS.lock() {
        return o;
    }
    let mut o = Opts::DEFAULT;
    let text = crate::fat::boot_volume()
        .ok()
        .and_then(|(v, _)| v.root_file(OPTS_FILE).ok().flatten().and_then(|e| v.read_file(&e).ok()))
        .unwrap_or_default();
    for line in String::from_utf8_lossy(&text).lines() {
        let Some((k, v)) = line.split_once('=') else { continue };
        let on = v.trim() == "on";
        match k.trim() {
            "strict" => o.strict = v.trim().parse().unwrap_or(1).min(3),
            "limit" => o.limit = v.trim().parse().unwrap_or(450u32).clamp(200, 900),
            "depth" => o.depth = on,
            "facing" => o.facing = on,
            "lock_screen" => o.lock_screen = on,
            "welcome" => o.welcome = on,
            "learn_good" => o.learn_good = on,
            "learn_pin" => o.learn_pin = on,
            "mirror" => o.mirror = on,
            _ => {}
        }
    }
    if o.strict < 3 {
        o.limit = STRICT_LIMITS[o.strict as usize];
    }
    apply(&o);
    *OPTS.lock() = Some(o);
    o
}

fn apply(o: &Opts) {
    LIMIT.store(o.limit, Ordering::Relaxed);
    crate::camera::IR_MIRROR.store(o.mirror, Ordering::Relaxed);
}

/// Change the options (saved at once).
pub fn set_opts(mut o: Opts) {
    if o.strict < 3 {
        o.limit = STRICT_LIMITS[o.strict as usize];
    }
    apply(&o);
    *OPTS.lock() = Some(o);
    let b = |v: bool| if v { "on" } else { "off" };
    let text = alloc::format!(
        "strict={}\nlimit={}\ndepth={}\nfacing={}\nlock_screen={}\nwelcome={}\nlearn_good={}\nlearn_pin={}\nmirror={}\n",
        o.strict,
        o.limit,
        b(o.depth),
        b(o.facing),
        b(o.lock_screen),
        b(o.welcome),
        b(o.learn_good),
        b(o.learn_pin),
        b(o.mirror)
    );
    if let Err(e) = crate::fat::boot_volume().and_then(|(v, _)| v.write_root_file(OPTS_FILE, text.as_bytes())) {
        println!("face: options kept until restart; couldn't save: {e}");
    }
}

// ---- what the Face ID window shows ---------------------------------------------------

/// What the camera is being used for now (0: nothing).
pub const TASK_NONE: u8 = 0;
pub const TASK_PREVIEW: u8 = 1;
pub const TASK_SETUP: u8 = 2;
pub const TASK_CHECK: u8 = 3;
pub const TASK_UNLOCK: u8 = 4;
pub const TASK_CONFIRM: u8 = 5;
static TASK: AtomicU8 = AtomicU8::new(TASK_NONE);
/// Set-up progress: looks taken, looks wanted, step (0 look, 1 turn, 2 tilt).
static PROGRESS: Mutex<(usize, usize, usize)> = Mutex::new((0, 0, 0));
/// Stop the preview / the current scan (the window's Stop button).
static STOP_ASKED: AtomicBool = AtomicBool::new(false);
/// The last outcome to show in the window (text, good) and when (uptime ms).
static OUTCOME: Mutex<Option<(String, bool, u64)>> = Mutex::new(None);
/// Best match so far in the running unlock (x1000; 0: none yet), for the lock screen's ring.
static SCORE_NOW: AtomicU32 = AtomicU32::new(0);

/// How far the running unlock is: best match so far as a share of the limit (None: no match yet).
pub fn match_progress() -> Option<f32> {
    let s = SCORE_NOW.load(Ordering::Relaxed);
    (s > 0).then(|| (s as f32 / 1000.0 / limit().max(0.01)).min(1.0))
}

/// Newest timings: face finder, face vector (ms).
static TIMES: Mutex<(u32, u32)> = Mutex::new((0, 0));

pub const SETUP_STEPS: [&str; 3] = ["Look at the screen", "Slowly turn your head a little left and right", "Now tilt your head a little up and down"];

/// One unlock or check: when (uptime ms), who (slot), best score, looks, time taken.
#[derive(Clone)]
pub struct Attempt {
    pub at: u64,
    pub who: Option<u8>,
    pub score: f32,
    pub looks: u8,
    pub ms: u32,
    pub check: bool,
    pub why: &'static str,
}
static ATTEMPTS: Mutex<alloc::collections::VecDeque<Attempt>> = Mutex::new(alloc::collections::VecDeque::new());

fn note_attempt(a: Attempt) {
    let mut l = ATTEMPTS.lock();
    if l.len() >= 8 {
        l.pop_back();
    }
    l.push_front(a);
}

/// Newest first.
pub fn attempts() -> Vec<Attempt> {
    ATTEMPTS.lock().iter().cloned().collect()
}

pub fn task() -> u8 {
    TASK.load(Ordering::Relaxed)
}

pub fn progress() -> (usize, usize, usize) {
    *PROGRESS.lock()
}

pub fn outcome() -> Option<(String, bool, u64)> {
    OUTCOME.lock().clone()
}

fn set_outcome(t: &str, good: bool) {
    *OUTCOME.lock() = Some((String::from(t), good, crate::time::uptime_ms()));
}

pub fn times() -> (u32, u32) {
    *TIMES.lock()
}

/// Ask the running preview or scan to stop.
pub fn stop() {
    STOP_ASKED.store(true, Ordering::SeqCst);
}

/// The looks of the signed-in account: (all, from setting up).
pub fn looks() -> Option<(usize, usize)> {
    looks_in(slot())
}

pub fn looks_in(slot: u8) -> Option<(usize, usize)> {
    ensure_loaded(slot);
    STORES.lock()[slot as usize % 8].as_ref().and_then(|s| s.as_ref()).map(|s| (s.vecs.len(), s.enrolled))
}

pub fn max_looks() -> usize {
    MAX_VECS
}

pub fn signed_in_slot() -> u8 {
    slot()
}

/// Where to place the face: the guide oval in camera pixels (centre x, y, radii).
pub const OVAL: (f32, f32, f32, f32) = (320.0, 235.0, 122.0, 160.0);

/// How the face sits in the picture, for the guide and the window's meters.
#[derive(Clone, Copy)]
pub struct Fit {
    /// Distance: 0 far .. 1 close (0.35-0.75 is good).
    pub near: f32,
    /// Facing the screen: 1 straight .. 0 turned away.
    pub facing: f32,
    /// Off centre, in oval radii (0 centred).
    pub off: f32,
    /// Where to move, as the person sees the picture: -1 left, 1 right.
    pub dx: i8,
    pub ok: bool,
    pub hint: &'static str,
}

/// How a detected face fits the guide (None: no face seen).
pub fn fit_of(d: Option<&Det>) -> Option<Fit> {
    let d = d?;
    let eyes = facenet::eye_gap(d);
    let near = (eyes / 200.0).clamp(0.0, 1.0);
    let yaw = facenet::yaw(d);
    let facing = (1.0 - yaw.abs() / 0.5).clamp(0.0, 1.0);
    let (cx, cy) = (d.x + d.w / 2.0, d.y + d.h / 2.0);
    let (ox, oy) = ((cx - OVAL.0) / OVAL.2, (cy - OVAL.1) / OVAL.3);
    let off = crate::floats::sqrt(ox * ox + oy * oy);
    // On screen the picture may be mirrored: directions as the person sees them.
    let ox_seen = if crate::camera::IR_MIRROR.load(Ordering::Relaxed) { -ox } else { ox };
    let dx = if ox_seen > 0.25 { -1 } else if ox_seen < -0.25 { 1 } else { 0 };
    let dy = if oy > 0.25 { -1 } else if oy < -0.25 { 1 } else { 0 };
    let yaw_max = YAW_NOW.load(Ordering::Relaxed) as f32 / 100.0;
    let hint = if eyes < 60.0 {
        "Come a little closer"
    } else if eyes > 165.0 {
        "Move back a little"
    } else if dx < 0 {
        "Move a little to the left"
    } else if dx > 0 {
        "Move a little to the right"
    } else if dy < 0 {
        "Move up a little"
    } else if dy > 0 {
        "Move down a little"
    } else if yaw.abs() > yaw_max {
        "Face the screen"
    } else {
        "Hold still"
    };
    let ok = hint == "Hold still";
    Some(Fit { near, facing, off, dx, ok, hint })
}

/// The newest face seen while the camera runs (None: none, or older than 0.7 s).
pub fn live() -> Option<Det> {
    let l = *LIVE.lock();
    l.filter(|(_, when)| crate::time::uptime_ms().saturating_sub(*when) < 700).map(|(d, _)| d)
}

/// `face preview`: the camera with the guide in the Face ID window, to find the
/// best place for the face (nothing is matched or kept). Stops after `secs`, when
/// asked, or when the window goes.
pub fn preview(secs: u64) {
    if crate::desktop::face_view().is_none() {
        println!("face preview: open the Face ID app first");
        return;
    }
    TASK.store(TASK_PREVIEW, Ordering::Relaxed);
    STOP_ASKED.store(false, Ordering::SeqCst);
    let mut gone = 0u64;
    let r = scan(secs.clamp(5, 300) * 1000, YAW_UNLOCK, true, |_, _| {
        if crate::desktop::face_view().is_none() {
            gone += 1;
        } else {
            gone = 0;
        }
        !STOP_ASKED.load(Ordering::SeqCst) && gone < 3
    });
    TASK.store(TASK_NONE, Ordering::Relaxed);
    if let Err(e) = r {
        println!("face preview: {e}");
        set_outcome(&e, false);
    }
}

/// `face demo 0|1|2` (UI tests, no camera needed): the guide over an empty camera
/// area with a made-up face: 1 off to one side and far (hints, arrows), 2 in place
/// while setting up (green, ticks). 0 ends it.
pub fn demo(step: u8) {
    let Some((x, y, w, h)) = crate::desktop::face_view() else {
        return println!("face demo: open the Face ID app first");
    };
    if step == 0 {
        TASK.store(TASK_NONE, Ordering::Relaxed);
        return;
    }
    let scale = if w >= IR_W && h >= IR_H { 1 } else { 0 };
    let place = (x, y, scale);
    let (pw, ph) = shown_size(place);
    let (dx, dy, k) = if step == 1 { (150.0, -20.0, 0.75) } else { (0.0, 0.0, 1.0) };
    let (cx, cy) = (OVAL.0 + dx, OVAL.1 + dy);
    let e = 46.0 * k;
    let d = Det {
        x: cx - 105.0 * k,
        y: cy - 135.0 * k,
        w: 210.0 * k,
        h: 270.0 * k,
        score: 0.9,
        pts: [(cx - e, cy - 30.0 * k), (cx + e, cy - 30.0 * k), (cx, cy + 15.0 * k), (cx - 36.0 * k, cy + 62.0 * k), (cx + 36.0 * k, cy + 62.0 * k)],
    };
    TASK.store(if step == 2 { TASK_SETUP } else { TASK_PREVIEW }, Ordering::Relaxed);
    *PROGRESS.lock() = (5, ENROL_WANT, 1);
    YAW_NOW.store((YAW_ENROL * 100.0) as u32, Ordering::Relaxed);
    *LIVE.lock() = Some((d, crate::time::uptime_ms() + 600_000));
    // Drawn a few times, like camera frames (the window may redraw meanwhile).
    for _ in 0..4 {
        crate::framebuffer::with_console(|c| c.fill_rect(x, y, pw, ph, Color(0x16, 0x18, 0x1E)));
        draw_overlay(Some(&d), step == 2, place);
        crate::sched::sleep_ms(150);
    }
}

/// UI tests: no face seen.
pub fn clear_live() {
    *LIVE.lock() = None;
}

/// UI tests: a made-up face seen now (10 s), and a match so far of `score` (0: none).
pub fn demo_live(score: f32) {
    let (cx, cy) = (300.0, 230.0);
    let d = Det {
        x: cx - 70.0,
        y: cy - 90.0,
        w: 140.0,
        h: 180.0,
        score: 0.9,
        pts: [(cx - 28.0, cy - 20.0), (cx + 28.0, cy - 20.0), (cx, cy + 8.0), (cx - 22.0, cy + 40.0), (cx + 22.0, cy + 40.0)],
    };
    *LIVE.lock() = Some((d, crate::time::uptime_ms() + 9_300));
    SCORE_NOW.store((score * 1000.0) as u32, Ordering::Relaxed);
}

/// `face unlearn`: drop the looks learnt since setting up (keeps the set-up ones).
pub fn forget_learnt() {
    let me = slot();
    if !ensure_loaded(me) {
        return println!("No face set up yet.");
    }
    let mut st = STORES.lock();
    let Some(Some(s)) = st[me as usize % 8].as_mut() else { return };
    let n = s.vecs.len() - s.enrolled.min(s.vecs.len());
    s.vecs.truncate(s.enrolled);
    match save(me, s) {
        Ok(()) => println!("face: forgot {n} learnt looks; {} from setting up kept", s.vecs.len()),
        Err(e) => println!("face: couldn't save: {e}"),
    }
}

// ---- the networks -----------------------------------------------------------------

/// FACEID.EXE running, with the networks read.
fn ready() -> Result<(), Fault> {
    let t = crate::time::uptime_ms();
    faceprog::warm()?;
    let ms = crate::time::uptime_ms() - t;
    if ms > 50 {
        println!("face: networks ready after {ms} ms");
    }
    Ok(())
}

/// Are the model files and the program there? (The Face ID app says so when not.) Once seen, remembered.
/// UI tests (`face demo data`): the Face ID page as on a set-up Surface.
static DEMO_DATA: AtomicBool = AtomicBool::new(false);

/// `face demo data`: made-up looks for the signed-in account, unlock attempts and
/// times, and the models counted as present (UI tests: QEMU has no camera or models).
pub fn demo_data() {
    DEMO_DATA.store(true, Ordering::Relaxed);
    let slot = slot();
    STORES.lock()[slot as usize % 8] = Some(Some(Store { vecs: alloc::vec![[0.0; VEC]; 14], enrolled: 12 }));
    *TIMES.lock() = (64, 341);
    let now = crate::time::uptime_ms();
    for (k, (who, score, looks, ms, check)) in [(Some(slot), 0.94, 1u8, 412u32, false), (None, 0.31, 3, 2400, false), (Some(slot), 0.69, 2, 830, true), (None, -1.0, 0, 1500, false)].into_iter().enumerate() {
        note_attempt(Attempt { at: now.saturating_sub(k as u64 * 95_000), who, score, looks, ms, check, why: if score < 0.0 { "no face in the picture" } else { "" } });
    }
    println!("face demo data: 14 looks, 4 attempts");
}

/// `face demo clear`: the made-up data gone again (read afresh from the stick).
pub fn demo_clear() {
    DEMO_DATA.store(false, Ordering::Relaxed);
    STORES.lock()[slot() as usize % 8] = None;
    ATTEMPTS.lock().clear();
    *TIMES.lock() = (0, 0);
}

pub fn models_ready() -> bool {
    static SEEN: AtomicBool = AtomicBool::new(false);
    if DEMO_DATA.load(Ordering::Relaxed) || (SEEN.load(Ordering::Relaxed) && faceprog::FACE.there()) {
        return true;
    }
    let ok = crate::user::files::read_range(DET_FILE, 0, &mut [0u8; 8]).is_ok() && crate::user::files::read_range(REC_FILE, 0, &mut [0u8; 8]).is_ok();
    SEEN.store(ok, Ordering::Relaxed);
    ok && faceprog::FACE.there()
}

// ---- looking at pictures ------------------------------------------------------------

/// A lit picture (8-bit, contrast stretched) and the light-on minus light-off picture.
struct Shot {
    gray: Vec<u8>,
    diff: Vec<u16>,
}

/// What one look found.
#[derive(Clone)]
struct Look {
    v: Option<[f32; VEC]>,
    det: Option<Det>,
    /// Why there is no vector (or "" when there is one).
    why: &'static str,
    /// The networks can't be used at all.
    fatal: bool,
    yaw: f32,
    relief: i32,
    ms: u32,
}

impl Look {
    fn none(why: &'static str, det: Option<Det>) -> Look {
        Look { v: None, det, why, fatal: false, yaw: 0.0, relief: 0, ms: 0 }
    }
}

static SHOT: Mutex<Option<Shot>> = Mutex::new(None);
/// The newest detection and when it was made (uptime ms), published as soon as the
/// face finder is done (before the slower face vector), so the set-up picture's box
/// follows the face closely. None: no face in the newest picture.
static LIVE: Mutex<Option<(Det, u64)>> = Mutex::new(None);
static LOOKS: Mutex<Vec<Look>> = Mutex::new(Vec::new());
static STOP: AtomicBool = AtomicBool::new(false);
static WORKING: AtomicBool = AtomicBool::new(false);
/// Which scan the running worker belongs to: a worker from an earlier scan (still
/// busy when the next one started) stops and its looks are dropped.
static GEN: AtomicU32 = AtomicU32::new(0);
/// Log every detection (set-up turns it on; `face debug on|off`).
pub static DEBUG: AtomicBool = AtomicBool::new(false);
/// Head turn allowed in the current scan (x100).
static YAW_NOW: AtomicU32 = AtomicU32::new(30);

/// The thread that looks at the newest picture while the camera keeps running.
fn worker(scan_no: u32) {
    let mine = || GEN.load(Ordering::SeqCst) == scan_no && !STOP.load(Ordering::SeqCst);
    if let Err(f) = ready() {
        if GEN.load(Ordering::SeqCst) == scan_no {
            LOOKS.lock().push(Look { fatal: true, ..Look::none(why(f), None) });
            WORKING.store(false, Ordering::SeqCst);
        }
        return;
    }
    while mine() {
        let Some(s) = SHOT.lock().take() else {
            crate::sched::sleep_ms(5);
            continue;
        };
        let l = examine(&s, YAW_NOW.load(Ordering::Relaxed) as f32 / 100.0, scan_no);
        if GEN.load(Ordering::SeqCst) == scan_no {
            LOOKS.lock().push(l);
        }
    }
    if GEN.load(Ordering::SeqCst) == scan_no {
        WORKING.store(false, Ordering::SeqCst);
    }
}

/// Find the nearest face, check it, and make its vector.
fn examine(s: &Shot, yaw_max: f32, scan_no: u32) -> Look {
    let t = crate::time::uptime_ms();
    // (The program or the networks can go away in the middle: then no look will do.)
    let failed = |f: Fault, d| Look { fatal: f != Fault::Broke, ..Look::none(why(f), d) };
    let dets = match faceprog::find(&s.gray) {
        Ok(d) => d,
        Err(f) => return failed(f, None),
    };
    let det_ms = (crate::time::uptime_ms() - t) as u32;
    // The nearest (biggest) face is the one in front of the screen.
    let best = dets.iter().max_by(|a, b| (a.w * a.h).total_cmp(&(b.w * b.h))).copied();
    if GEN.load(Ordering::SeqCst) == scan_no {
        *LIVE.lock() = best.map(|d| (d, crate::time::uptime_ms()));
    }
    if DEBUG.load(Ordering::Relaxed) {
        match best {
            Some(d) => println!(
                "face: found {} face(s) in {det_ms} ms; nearest box ({:.0},{:.0}) {:.0}x{:.0}, score {:.2}, eyes ({:.0},{:.0}) ({:.0},{:.0}), nose ({:.0},{:.0})",
                dets.len(),
                d.x,
                d.y,
                d.w,
                d.h,
                d.score,
                d.pts[0].0,
                d.pts[0].1,
                d.pts[1].0,
                d.pts[1].1,
                d.pts[2].0,
                d.pts[2].1
            ),
            None => println!("face: no face found in {det_ms} ms"),
        }
    }
    let Some(d) = best else {
        return Look::none("no face seen", None);
    };
    let eyes = facenet::eye_gap(&d);
    if eyes < EYES_MIN {
        return Look::none("face too far: come a little closer", Some(d));
    }
    if eyes > EYES_MAX {
        return Look::none("too close: move back a little", Some(d));
    }
    let yaw = facenet::yaw(&d);
    if yaw.abs() > yaw_max {
        return Look { yaw, ..Look::none("look at the screen", Some(d)) };
    }
    let rel = relief(&depth_grid(&s.diff, found_of(&d)));
    if rel < RELIEF_MIN && opts().depth {
        return Look { yaw, relief: rel, ..Look::none("flat picture: not a real face?", Some(d)) };
    }
    let t1 = crate::time::uptime_ms();
    let v = match faceprog::embed(&s.gray, &d) {
        Ok(v) => v,
        Err(f) => return failed(f, Some(d)),
    };
    let t2 = crate::time::uptime_ms();
    *TIMES.lock() = (det_ms, (t2 - t1) as u32);
    if DEBUG.load(Ordering::Relaxed) {
        println!("face: times: find {det_ms} ms, checks {} ms, face vector {} ms", t1 - t - det_ms as u64, t2 - t1);
    }
    Look { v: Some(v), det: Some(d), why: "", fatal: false, yaw, relief: rel, ms: (t2 - t) as u32 }
}

/// The lit frame as 8-bit grey, stretched so the darkest 1% is black and the
/// brightest 0.5% white (the IR picture's own brightness varies with distance).
fn gray_of(frame: &[u8]) -> Vec<u8> {
    let mut hist = [0u32; 1024];
    let mut n = 0u32;
    for y in (0..IR_H).step_by(4) {
        for x in (0..IR_W).step_by(4) {
            hist[(ir_px(frame, x, y) as usize).min(1023)] += 1;
            n += 1;
        }
    }
    let (mut lo, mut hi, mut acc) = (0usize, 1023usize, 0u32);
    for (v, &c) in hist.iter().enumerate() {
        acc += c;
        if acc * 100 >= n {
            lo = v;
            break;
        }
    }
    acc = 0;
    for v in (0..1024).rev() {
        acc += hist[v];
        if acc * 200 >= n {
            hi = v;
            break;
        }
    }
    let span = (hi.saturating_sub(lo)).max(16) as u32;
    let mut out = vec![0u8; IR_W * IR_H];
    for y in 0..IR_H {
        for x in 0..IR_W {
            let v = (ir_px(frame, x, y) as u32).saturating_sub(lo as u32);
            out[y * IR_W + x] = (v * 255 / span).min(255) as u8;
        }
    }
    out
}

/// A square box around the detected face, for the depth grid.
#[derive(Clone, Copy)]
struct Found {
    x: usize,
    y: usize,
    side: usize,
}

fn found_of(d: &Det) -> Found {
    let side = d.w.max(d.h).clamp(16.0, IR_H as f32) as usize;
    let cx = (d.x + d.w / 2.0).max(0.0) as usize;
    let cy = (d.y + d.h / 2.0).max(0.0) as usize;
    Found { x: cx.saturating_sub(side / 2).min(IR_W - side), y: cy.saturating_sub(side / 2).min(IR_H - side), side }
}

/// Run the camera for up to `ms`, giving `take` every look until it returns false.
/// `draw`: show the camera picture with the face's box and landmarks (setting up).
fn scan(ms: u64, yaw_max: f32, draw: bool, mut take: impl FnMut(&Look, (usize, usize, usize)) -> bool) -> Result<(), String> {
    // A scan still finishing (a tap right after another): let it end first.
    let t = crate::time::uptime_ms();
    while WORKING.load(Ordering::SeqCst) && crate::time::uptime_ms() - t < 3000 {
        STOP.store(true, Ordering::SeqCst);
        crate::sched::sleep_ms(10);
    }
    STOP.store(false, Ordering::SeqCst);
    LOOKS.lock().clear();
    *SHOT.lock() = None;
    *LIVE.lock() = None;
    YAW_NOW.store((yaw_max * 100.0) as u32, Ordering::Relaxed);
    WORKING.store(true, Ordering::SeqCst);
    let scan_no = GEN.fetch_add(1, Ordering::SeqCst) + 1;
    crate::sched::spawn_named("Face ID", move || worker(scan_no));
    crate::camera::IR_QUIET.store(!draw, Ordering::Relaxed);
    let mut unlit: Option<Vec<u16>> = None;
    let mut last: Option<(Det, bool)> = None;
    // The box on screen: follows the detections smoothly (small jitter averaged out,
    // a real move followed at once).
    let mut shown: Option<(Det, u64)> = None;
    let mut go = true;
    let r = ir_run(ms, true, |frame, place, lit| {
        match lit {
            Some(false) => unlit = Some(small_of(frame)),
            Some(true) => {
                if let Some(off) = unlit.as_ref() {
                    if SHOT.lock().is_none() {
                        let on = small_of(frame);
                        let diff = on.iter().zip(off).map(|(&a, &b)| a.saturating_sub(b)).collect();
                        let gray = gray_of(frame);
                        *LAST_GRAY.lock() = Some((crate::time::uptime_ms(), gray.clone()));
                        *SHOT.lock() = Some(Shot { gray, diff });
                    }
                }
                if draw {
                    // The box of the newest detection only while it's fresh: an old
                    // box would sit where the face was, not where it is.
                    let live = *LIVE.lock();
                    let mut now = None;
                    if let Some((d, when)) = live {
                        if crate::time::uptime_ms().saturating_sub(when) < 700 {
                            let d = match shown {
                                Some((p, pw)) if pw != when && facenet::overlap(&p, &d) > 0.5 => facenet::blend(&p, &d, 0.5),
                                Some((p, pw)) if pw == when => p,
                                _ => d,
                            };
                            shown = Some((d, when));
                            now = Some(d);
                        }
                    }
                    let ok = last.is_some_and(|(_, ok)| ok);
                    draw_overlay(now.as_ref(), ok, place);
                }
            }
            None => {}
        }
        let looks = core::mem::take(&mut *LOOKS.lock());
        for l in &looks {
            if let Some(d) = l.det {
                last = Some((d, l.v.is_some()));
            }
            if go && !take(l, place) {
                go = false;
            }
        }
        go
    });
    STOP.store(true, Ordering::SeqCst);
    crate::camera::IR_QUIET.store(false, Ordering::Relaxed);
    r
}

const YELLOW: Color = Color(0xF0, 0xD0, 0x40);
const GREEN: Color = Color(0x40, 0xE0, 0x70);

const ORANGE: Color = Color(0xFF, 0x9F, 0x0A);
const GUIDE_IDLE: Color = Color(0xC8, 0xCC, 0xD6);
const TICK_OFF: Color = Color(0x5A, 0x5E, 0x6E);

/// Camera pixel (x, y) on the screen, for a picture placed at `place` (scale 0: 3/4
/// size), mirrored when the picture is.
fn to_screen(place: (usize, usize, usize), x: f32, y: f32) -> (usize, usize) {
    let (x0, y0, sc) = place;
    let k = if sc == 0 { 0.75 } else { sc as f32 };
    let x = x.clamp(0.0, (IR_W - 1) as f32);
    let y = y.clamp(0.0, (IR_H - 1) as f32);
    let x = if crate::camera::IR_MIRROR.load(Ordering::Relaxed) { (IR_W - 1) as f32 - x } else { x };
    ((x0 as f32 + x * k) as usize, (y0 as f32 + y * k) as usize)
}

/// The picture's size on screen.
fn shown_size(place: (usize, usize, usize)) -> (usize, usize) {
    match place.2 {
        0 => (IR_W * 3 / 4, IR_H * 3 / 4),
        s => (IR_W * s, IR_H * s),
    }
}

/// The face guide over the camera picture: the oval where the face should be (green
/// when it is there), progress ticks while setting up, the face's corners and
/// landmarks, arrows and a hint saying where to move.
fn draw_overlay(det: Option<&Det>, ok: bool, place: (usize, usize, usize)) {
    let (pw, ph) = shown_size(place);
    let k = if place.2 == 0 { 0.75 } else { place.2 as f32 };
    let fit = fit_of(det);
    let colour = match fit {
        Some(f) if f.ok => GREEN,
        Some(_) => ORANGE,
        None => GUIDE_IDLE,
    };
    let setup = TASK.load(Ordering::Relaxed) == TASK_SETUP;
    let (got, want, stage) = *PROGRESS.lock();
    let dot = (2.0 * k).max(1.0) as usize;
    crate::framebuffer::with_console(|con| {
        let mut blob = |x: usize, y: usize, r: usize, c: Color| con.fill_rect(x.saturating_sub(r), y.saturating_sub(r), 2 * r + 1, 2 * r + 1, c);
        // The oval, dashed.
        let (cx, cy, rx, ry) = OVAL;
        let n = 96;
        for i in 0..n {
            if i % 2 == 1 {
                continue;
            }
            for t in 0..6 {
                let a = (i as f32 + t as f32 / 6.0) * core::f32::consts::TAU / n as f32;
                let (x, y) = to_screen(place, cx + rx * crate::floats::cos(a), cy + ry * crate::floats::sin(a));
                blob(x, y, dot / 2 + 1, colour);
            }
        }
        // Set-up progress: ticks around the oval light up as looks are taken.
        if setup && want > 0 {
            let total = 24;
            let lit = got * total / want;
            for i in 0..total {
                let a = -core::f32::consts::FRAC_PI_2 + i as f32 * core::f32::consts::TAU / total as f32;
                let (ca, sa) = (crate::floats::cos(a), crate::floats::sin(a));
                let c = if i < lit { GREEN } else { TICK_OFF };
                for r in 0..10 {
                    let rr = 14.0 + r as f32 * 2.5;
                    let (x, y) = to_screen(place, cx + (rx + rr) * ca, cy + (ry + rr) * sa);
                    blob(x, y, dot, c);
                }
            }
        }
        // The face: corner brackets and the 5 landmarks.
        if let Some(d) = det {
            let c = if ok { GREEN } else { YELLOW };
            let arm = d.w.min(d.h) * 0.22;
            for (bx, by, sx, sy) in [(d.x, d.y, 1.0, 1.0), (d.x + d.w, d.y, -1.0, 1.0), (d.x, d.y + d.h, 1.0, -1.0), (d.x + d.w, d.y + d.h, -1.0, -1.0)] {
                for q in 0..=(arm as usize) {
                    let q = q as f32;
                    let (x, y) = to_screen(place, bx + q * sx, by);
                    blob(x, y, dot / 2, c);
                    let (x, y) = to_screen(place, bx, by + q * sy);
                    blob(x, y, dot / 2, c);
                }
            }
            for p in d.pts {
                let (x, y) = to_screen(place, p.0, p.1);
                blob(x, y, dot + 1, c);
            }
        }
        // Where to move: arrows beside the oval, on the side to move to.
        let big = if place.2 == 0 { crate::framebuffer::RasterHeight::Size24 } else { crate::framebuffer::RasterHeight::Size32 };
        if let Some(f) = fit {
            if f.dx != 0 {
                let arrows = if f.dx < 0 { "<<<" } else { ">>>" };
                let aw = crate::framebuffer::text_width(arrows, big, true);
                // The oval's left or right edge as the person sees it.
                let (lx, _) = to_screen(place, cx - rx, cy);
                let (rx_s, y) = to_screen(place, cx + rx, cy);
                let (left, right) = (lx.min(rx_s), lx.max(rx_s));
                let gap = (14.0 * k) as usize + aw;
                let x = if f.dx < 0 { left.saturating_sub(gap) } else { right + (14.0 * k) as usize };
                con.draw_text_over(x, y.saturating_sub(big.val() / 2), arrows, ORANGE, big, true);
            }
        }
        // The hint, in a dark band at the bottom of the picture.
        let hint = match fit {
            None => "Look at the camera",
            Some(f) if f.ok && setup => SETUP_STEPS[stage.min(2)],
            Some(f) => f.hint,
        };
        // Big when it fits the picture, else smaller.
        let mut size = crate::framebuffer::RasterHeight::Size24;
        if crate::framebuffer::text_width(hint, size, true) + 24 > pw {
            size = crate::framebuffer::RasterHeight::Size16;
        }
        let tw = crate::framebuffer::text_width(hint, size, true);
        let bh = size.val() + (16.0 * k) as usize;
        let bw = (tw + (40.0 * k) as usize).min(pw);
        let bx = place.0 + (pw - bw) / 2;
        let by = place.1 + ph - bh - (12.0 * k) as usize;
        let band = Color(0x10, 0x12, 0x18);
        con.fill_rect(bx, by, bw, bh, band);
        let tc = match fit {
            Some(f) if f.ok => Color(0xFF, 0xFF, 0xFF),
            Some(_) => Color(0xFF, 0xD0, 0x80),
            None => GUIDE_IDLE,
        };
        con.draw_text_sized(bx + (bw - tw.min(bw)) / 2, by + (bh - size.val()) / 2, hint, tc, band, size, true);
        con.show_rect(place.0, place.1, pw, ph);
    });
}

/// The guide alone (the camera is off), for Settings' dark camera area: how large its dots
/// are, and where, on a picture `k` times as large as the camera's (0: 3/4).
pub fn idle_guide(k: usize) -> (usize, Vec<(usize, usize)>) {
    let k = k.min(4);
    let dot = (2.0 * if k == 0 { 0.75 } else { k as f32 }).max(1.0) as usize;
    let (cx, cy, rx, ry) = OVAL;
    let n = 96;
    let spot = |i: usize, t: usize| {
        let a = (i as f32 + t as f32 / 6.0) * core::f32::consts::TAU / n as f32;
        let (x, y) = to_screen((0, 0, k), cx + rx * crate::floats::cos(a), cy + ry * crate::floats::sin(a));
        (x.saturating_sub(dot / 2 + 1), y.saturating_sub(dot / 2 + 1))
    };
    (dot + 3, (0..n).step_by(2).flat_map(|i| (0..6).map(move |t| spot(i, t))).collect())
}

/// How well the newest face fits.
pub fn fit_now() -> Option<Fit> {
    fit_of(live().as_ref())
}

/// A guidance line above the camera picture (face set-up).
fn show_prompt(text: &str, place: (usize, usize, usize), done: usize, want: usize) {
    let (x0, y0, sc) = place;
    let text = if want > 0 { alloc::format!("{text}   {done} of {want}") } else { String::from(text) };
    let size = crate::framebuffer::RasterHeight::Size32;
    let y = y0.saturating_sub(52);
    crate::framebuffer::with_console(|c| {
        let bg = c.background();
        c.fill_rect(x0, y, IR_W * sc, 48, bg);
        c.draw_text_sized(x0 + 8, y + 8, &text, Color(0xFF, 0xFF, 0xFF), bg, size, true);
        c.show_rect(x0, y, IR_W * sc, 48);
    });
}


// ---- face files -----------------------------------------------------------------

fn save(slot: u8, s: &Store) -> Result<(), String> {
    let mut out = Vec::with_capacity(16 + s.vecs.len() * VEC * 4);
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&(s.vecs.len() as u32).to_le_bytes());
    out.extend_from_slice(&(s.enrolled as u32).to_le_bytes());
    for v in &s.vecs {
        for x in v {
            out.extend_from_slice(&x.to_le_bytes());
        }
    }
    let (vol, _) = crate::fat::boot_volume()?;
    vol.write_root_file(&file(slot), &out)
}

fn load(slot: u8) -> Result<Option<Store>, String> {
    let (vol, _) = crate::fat::boot_volume()?;
    let Some(e) = vol.root_file(&file(slot))? else { return Ok(None) };
    let b = vol.read_file(&e)?;
    if b.len() >= 8 && MAGIC_OLD.iter().any(|m| &b[..8] == *m) {
        println!("face: Face ID now works like Windows Hello (finds your face anywhere, face vectors): set up your face again");
        return Ok(None);
    }
    if b.len() < 16 || &b[..8] != MAGIC {
        return Err(String::from("FACE.BIN is not a face file"));
    }
    let n = u32::from_le_bytes(b[8..12].try_into().unwrap()) as usize;
    let enrolled = u32::from_le_bytes(b[12..16].try_into().unwrap()) as usize;
    if b.len() < 16 + n * VEC * 4 {
        return Err(String::from("FACE.BIN is cut short"));
    }
    let vecs = (0..n)
        .map(|i| {
            let mut v = [0f32; VEC];
            for (k, x) in v.iter_mut().enumerate() {
                let at = 16 + (i * VEC + k) * 4;
                *x = f32::from_le_bytes(b[at..at + 4].try_into().unwrap());
            }
            v
        })
        .collect();
    Ok(Some(Store { vecs, enrolled: enrolled.min(n) }))
}

fn ensure_loaded(slot: u8) -> bool {
    let mut st = STORES.lock();
    let e = &mut st[slot as usize % 8];
    if e.is_none() {
        match load(slot) {
            Ok(s) => *e = Some(s),
            // Not stored: tried again next time.
            Err(err) => println!("face: {err}"),
        }
    }
    e.as_ref().is_some_and(|s| s.is_some())
}

/// How alike a look is to an account: its best cosine over the account's vectors.
fn best(s: &Store, v: &[f32; VEC]) -> f32 {
    s.vecs.iter().map(|t| facenet::cosine(t, v)).fold(-1.0, f32::max)
}

/// Keep `v` in `slot`'s vectors (learnt; the oldest learnt one goes past the cap).
fn learn(s: &mut Store, v: [f32; VEC]) {
    s.vecs.push(v);
    while s.vecs.len() > MAX_VECS {
        let at = s.enrolled.min(s.vecs.len() - 1);
        s.vecs.remove(at);
    }
}

// ---- set-up ------------------------------------------------------------------------

/// `face enrol`: set up Face ID for the signed-in account (about 15 seconds of looking
/// at the screen while moving the head a little).
pub fn enrol() {
    set_up(false)
}

/// `face improve`: add more looks (glasses on or off, other light) to the account.
pub fn improve() {
    set_up(true)
}

fn set_up(more: bool) {
    let me = slot();
    if more && !ensure_loaded(me) {
        println!("No face set up yet. Type: face enrol");
        return;
    }
    println!(
        "Face set-up: hold the Surface at a comfortable distance and look at the screen; then move your head slowly, as the words above the picture say."
    );
    let prompts = SETUP_STEPS;
    // In the Face ID window the guide shows the steps; elsewhere a line above the picture.
    let in_window = crate::desktop::face_view().is_some();
    TASK.store(TASK_SETUP, Ordering::Relaxed);
    STOP_ASKED.store(false, Ordering::SeqCst);
    *PROGRESS.lock() = (0, ENROL_WANT, 0);
    let mut got: Vec<[f32; VEC]> = Vec::new();
    let mut last_take = 0u64;
    let mut said = usize::MAX;
    let mut why_said = "";
    let was_debug = DEBUG.swap(true, Ordering::Relaxed);
    let r = scan(25_000, YAW_ENROL, true, |l, place| {
        let stage = (got.len() * prompts.len() / ENROL_WANT).min(prompts.len() - 1);
        *PROGRESS.lock() = (got.len(), ENROL_WANT, stage);
        if STOP_ASKED.load(Ordering::SeqCst) {
            return false;
        }
        if stage != said {
            if !in_window {
                show_prompt(prompts[stage], place, got.len(), ENROL_WANT);
            }
            println!("  {}", prompts[stage]);
            said = stage;
        }
        if l.fatal {
            println!("face enrol: {}", l.why);
            return false;
        }
        let Some(v) = l.v else {
            if l.why != why_said {
                println!("  ({})", l.why);
                why_said = l.why;
            }
            return true;
        };
        why_said = "";
        let now = crate::time::uptime_ms();
        // Different looks, not the same one many times.
        let same = got.iter().any(|g| facenet::cosine(g, &v) > 0.97);
        if now - last_take >= 300 && !same {
            got.push(v);
            last_take = now;
            *PROGRESS.lock() = (got.len(), ENROL_WANT, (got.len() * prompts.len() / ENROL_WANT).min(prompts.len() - 1));
            if !in_window {
                show_prompt(prompts[stage], place, got.len(), ENROL_WANT);
            }
            println!("  look {}: yaw {:.2}, relief {}%, {} ms", got.len(), l.yaw, l.relief, l.ms);
        }
        got.len() < ENROL_WANT
    });
    DEBUG.store(was_debug, Ordering::Relaxed);
    TASK.store(TASK_NONE, Ordering::Relaxed);
    if let Err(e) = r {
        set_outcome(&alloc::format!("Set-up stopped: {e}"), false);
        return println!("face enrol: {e}");
    }
    if got.len() < ENROL_WANT * 2 / 3 {
        set_outcome(&alloc::format!("Only {} good looks: keep your face in the oval and try again", got.len()), false);
        return println!("face enrol: only {} good looks; face the screen in good view of the camera (about 25-60 cm) and try again", got.len());
    }
    // How alike the set-up looks are (for the log: how stable this face's vectors are).
    let mut sum = 0.0;
    let mut pairs = 0;
    for i in 0..got.len() {
        for j in i + 1..got.len() {
            sum += facenet::cosine(&got[i], &got[j]);
            pairs += 1;
        }
    }
    // Someone else's face set up here would let them in as this account: say so.
    {
        let st = STORES.lock();
        for (k, e) in st.iter().enumerate() {
            if k as u8 == me {
                continue;
            }
            if let Some(Some(o)) = e {
                let m = got.iter().map(|v| best(o, v)).fold(-1.0, f32::max);
                if m >= limit() {
                    println!("  note: this face is also close to account {k}'s Face ID ({m:.2})");
                }
            }
        }
    }
    set_outcome(&alloc::format!("Face ID {} with {} looks", if more { "improved" } else { "set up" }, got.len()), true);
    let mut st = STORES.lock();
    let s = match (more, st[me as usize % 8].take()) {
        (true, Some(Some(mut s))) => {
            // Added looks count as set-up ones (kept for good), up to the cap.
            let mut learnt = s.vecs.split_off(s.enrolled);
            s.vecs.extend(got.iter().copied());
            s.vecs.append(&mut learnt);
            s.enrolled = (s.enrolled + got.len()).min(MAX_VECS);
            s.vecs.truncate(MAX_VECS);
            s
        }
        _ => Store { enrolled: got.len(), vecs: got },
    };
    println!(
        "  Face ID {} with {} looks (now {} in all); the looks agree {:.2} on average, unlocking needs {:.2}",
        if more { "improved" } else { "set up" },
        if more { ENROL_WANT.min(s.vecs.len()) } else { s.vecs.len() },
        s.vecs.len(),
        sum / pairs.max(1) as f32,
        limit()
    );
    match save(me, &s) {
        Ok(()) => println!("  saved. Try: face check"),
        Err(e) => println!("  kept until restart; couldn't save: {e}"),
    }
    st[me as usize % 8] = Some(Some(s));
}

// ---- recognising ---------------------------------------------------------------------

/// Set when the last identify had no usable picture: why (for the lock screen).
static NO_PICTURE: Mutex<Option<&'static str>> = Mutex::new(None);

/// Why the last Face ID try had no usable picture (None: it had some, and judged them).
pub fn no_picture_reason() -> Option<&'static str> {
    *NO_PICTURE.lock()
}

/// The looks of the last face Face ID didn't recognise, and when (uptime ms).
static MISSED: Mutex<Option<(u64, Vec<[f32; VEC]>)>> = Mutex::new(None);

/// Who is looking, among slots `slots`: keeps looking for up to `ms` and stops as soon
/// as it is sure. `say` shows how it's going (the lock screen's message).
fn recognise(slots: &[u8], ms: u64, say: &dyn Fn(&str), top: &mut (f32, u8)) -> Result<(Option<u8>, Vec<[f32; VEC]>, &'static str), &'static str> {
    let o = opts();
    let mut hits = [0u8; 8];
    let mut found: Option<(u8, f32, [f32; VEC])> = None;
    let mut probes: Vec<[f32; VEC]> = Vec::new();
    let mut why: &'static str = "no face seen";
    let mut fatal: Option<&'static str> = None;
    let mut said = "";
    let lim = limit();
    // The Face ID window (checking a face) shows the camera with the guide.
    let draw = TASK.load(Ordering::Relaxed) == TASK_CHECK && crate::desktop::face_view().is_some();
    let r = scan(ms, if o.facing { YAW_UNLOCK } else { YAW_ENROL }, draw, |l, _| {
        if l.fatal {
            fatal = Some(l.why);
            return false;
        }
        if STOP_ASKED.load(Ordering::SeqCst) && (draw || TASK.load(Ordering::Relaxed) == TASK_CONFIRM) {
            return false;
        }
        let Some(v) = l.v else {
            why = l.why;
            if l.det.is_some() && l.why != said {
                // A face is there but not usable yet: tell the person what to change.
                say(l.why);
                said = l.why;
            }
            return true;
        };
        let st = STORES.lock();
        let mut sc: Vec<(u8, f32)> = slots.iter().filter_map(|&k| st[k as usize].as_ref().and_then(|s| s.as_ref()).map(|s| (k, best(s, &v)))).collect();
        drop(st);
        sc.sort_unstable_by(|a, b| b.1.total_cmp(&a.1));
        let Some(&(k, s1)) = sc.first() else { return false };
        let s2 = sc.get(1).map_or(-1.0, |x| x.1);
        probes.push(v);
        if s1 > top.0 {
            *top = (s1, k);
            SCORE_NOW.store((s1.max(0.001) * 1000.0) as u32, Ordering::Relaxed);
        }
        println!("face: look {}: slot {k} {s1:.3} (next {s2:.3}, need {lim:.3}), yaw {:.2}, relief {}%, {} ms", probes.len(), l.yaw, l.relief, l.ms);
        if s1 >= lim && s1 - s2 >= MARGIN {
            hits[k as usize] += 1;
            if hits[k as usize] >= 2 || s1 >= lim + STRONG {
                found = Some((k, s1, v));
                return false;
            }
        }
        true
    });
    if let Some(e) = fatal {
        return Err(e);
    }
    if let Err(e) = r {
        println!("face: {e}");
        if e.contains("isn't allowed") {
            return Err(CAMERA_DENIED);
        }
        return Err("the camera didn't start");
    }
    // A weak but accepted match: keep the look, so Face ID follows slow changes
    // (beard, glasses, light) as Windows Hello does.
    if let Some((k, s1, v)) = found {
        if s1 < lim + 0.08 && o.learn_good {
            let mut st = STORES.lock();
            if let Some(Some(s)) = st[k as usize].as_mut() {
                learn(s, v);
                println!("face: kept this look for slot {k} ({s1:.3}); now {} looks", s.vecs.len());
                if let Err(e) = save(k, s) {
                    println!("face: couldn't save: {e}");
                }
            }
        }
    }
    Ok((found.map(|f| f.0), probes, why))
}

/// Who is looking: Some(Some(slot)) for the account recognised among slots 0..n,
/// Some(None) for a face that matches nobody (or no usable face), None when nobody
/// has Face ID. `say` shows progress on the lock screen.
/// The reason given when Settings > Privacy doesn't let Face ID use the camera.
pub const CAMERA_DENIED: &str = "camera off in Settings > Privacy";

pub fn identify(n: u8, say: &dyn Fn(&str)) -> Option<Option<u8>> {
    let slots: Vec<u8> = (0..n.min(8)).filter(|&k| ensure_loaded(k)).collect();
    if slots.is_empty() {
        return None;
    }
    *NO_PICTURE.lock() = None;
    say("Looking for you...");
    let t = crate::time::uptime_ms();
    let mut top = (-1.0f32, 0u8);
    TASK.store(TASK_UNLOCK, Ordering::Relaxed);
    SCORE_NOW.store(0, Ordering::Relaxed);
    let r = recognise(&slots, 10_000, say, &mut top);
    TASK.store(TASK_NONE, Ordering::Relaxed);
    let ms = (crate::time::uptime_ms() - t) as u32;
    let (who, probes, why) = match r {
        Ok(r) => r,
        Err(e) => {
            println!("face: {e}");
            *NO_PICTURE.lock() = Some(e);
            note_attempt(Attempt { at: t, who: None, score: -1.0, looks: 0, ms, check: false, why: e });
            return Some(None);
        }
    };
    note_attempt(Attempt { at: t, who, score: top.0, looks: probes.len() as u8, ms, check: false, why });
    if probes.is_empty() {
        println!("face: identify -> no usable picture ({why})");
        *NO_PICTURE.lock() = Some(why);
        return Some(None);
    }
    println!("face: identify -> {who:?} after {} looks", probes.len());
    if who.is_none() {
        *MISSED.lock() = Some((crate::time::uptime_ms(), probes));
    }
    Some(who)
}

/// Is the signed-in person looking at the screen, for something that is theirs alone?
/// Some(false): someone else is; None: nobody was seen, or the camera can't look.
pub fn confirm() -> Option<bool> {
    if TASK.load(Ordering::Relaxed) != TASK_NONE || !ensure_loaded(slot()) {
        return None;
    }
    let t = crate::time::uptime_ms();
    let mut top = (-1.0f32, 0u8);
    TASK.store(TASK_CONFIRM, Ordering::Relaxed);
    STOP_ASKED.store(false, Ordering::SeqCst);
    let r = recognise(&[slot()], 10_000, &|_| {}, &mut top);
    TASK.store(TASK_NONE, Ordering::Relaxed);
    let stopped = STOP_ASKED.load(Ordering::SeqCst);
    let ms = (crate::time::uptime_ms() - t) as u32;
    let (who, looks, why) = match r {
        Ok((who, probes, why)) => (who, probes.len(), why),
        Err(e) => (None, 0, e),
    };
    note_attempt(Attempt { at: t, who, score: top.0, looks: looks as u8, ms, check: true, why });
    println!("face: confirm -> {who:?} after {looks} looks ({why})");
    if stopped || looks == 0 { None } else { Some(who.is_some()) }
}

/// `face check`: is the person in front of the camera the signed-in account's face?
pub fn check() -> Option<bool> {
    if !ensure_loaded(slot()) {
        println!("No face set up yet. Type: face enrol");
        return None;
    }
    println!("Face check: look at the screen...");
    let t = crate::time::uptime_ms();
    let mut top = (-1.0f32, 0u8);
    TASK.store(TASK_CHECK, Ordering::Relaxed);
    STOP_ASKED.store(false, Ordering::SeqCst);
    let r = recognise(&[slot()], 8_000, &|m| println!("  {m}"), &mut top);
    TASK.store(TASK_NONE, Ordering::Relaxed);
    let ms = (crate::time::uptime_ms() - t) as u32;
    match r {
        Ok((who, probes, why)) => {
            let ok = who.is_some();
            note_attempt(Attempt { at: t, who, score: top.0, looks: probes.len() as u8, ms, check: true, why });
            println!("  {} ({} looks{})", if ok { "MATCH: it's you" } else { "NO MATCH" }, probes.len(), if probes.is_empty() { alloc::format!(": {why}") } else { String::new() });
            let text = match (ok, probes.is_empty()) {
                (true, _) => alloc::format!("It's you: match {:.2} in {:.1} s", top.0, ms as f32 / 1000.0),
                (false, true) => alloc::format!("No usable picture: {why}"),
                (false, false) => alloc::format!("Not recognised: best {:.2}, needs {:.2}", top.0, limit()),
            };
            set_outcome(&text, ok);
            Some(ok)
        }
        Err(e) => {
            println!("face check: {e}");
            set_outcome(e, false);
            None
        }
    }
}

/// Person `slot` unlocked with their PIN. If Face ID missed a face within the last
/// minute and it was close to theirs, up to 2 of its looks join their face file, so
/// light, glasses or an angle that failed once is recognised next time.
pub fn learn_after_pin(slot: u8) {
    let Some((when, probes)) = MISSED.lock().take() else { return };
    if !opts().learn_pin {
        return;
    }
    if crate::time::uptime_ms().saturating_sub(when) > 60_000 || !ensure_loaded(slot) {
        return;
    }
    let mut st = STORES.lock();
    let Some(Some(s)) = st[slot as usize % 8].as_mut() else { return };
    // Near misses only: far ones were someone else or a bad picture.
    let floor = limit() - 0.12;
    let mut near: Vec<(f32, [f32; VEC])> = probes.iter().map(|p| (best(s, p), *p)).filter(|x| x.0 >= floor).collect();
    near.sort_unstable_by(|a, b| b.0.total_cmp(&a.0));
    if near.is_empty() {
        println!("face: PIN unlock after a miss; that face was too far from slot {slot} to learn (needs {floor:.3})");
        return;
    }
    let added: Vec<f32> = near.iter().take(2).map(|n| n.0).collect();
    for (_, v) in near.into_iter().take(2) {
        learn(s, v);
    }
    println!("face: learnt {} looks for slot {slot} after PIN unlock ({added:?}); now {}", added.len(), s.vecs.len());
    if let Err(e) = save(slot, s) {
        println!("face: couldn't save: {e}");
    }
}

// ---- status and housekeeping -------------------------------------------------------------

/// `face forget`: delete the signed-in account's face.
pub fn forget() {
    STORES.lock()[slot() as usize % 8] = Some(None);
    match crate::fat::boot_volume().and_then(|(v, _)| v.delete_root_file(&file(slot()))) {
        Ok(()) => println!("Face forgotten."),
        Err(e) => println!("Face forgotten until restart; the disk wasn't changed: {e}"),
    }
}

/// `face`: status.
pub fn info() {
    if !models_ready() {
        println!("face: {}", if faceprog::FACE.there() { NO_MODELS } else { NO_PROGRAM });
    }
    if ensure_loaded(slot()) {
        let st = STORES.lock();
        if let Some(Some(s)) = st[slot() as usize % 8].as_ref() {
            println!(
                "face: {} looks ({} from setting up), accept {:.3}. Commands: face check | face enrol | face improve | face forget | face limit N",
                s.vecs.len(),
                s.enrolled,
                limit()
            );
        }
    } else {
        println!("face: nothing set up. Commands: face enrol | face check | face forget | face limit N");
    }
}

/// How many looks of a face are kept (None: nothing set up, or not read yet).
pub fn enrolled() -> Option<usize> {
    enrolled_in(slot())
}

/// The same for slot `slot`.
pub fn enrolled_in(slot: u8) -> Option<usize> {
    STORES.lock()[slot as usize % 8].as_ref().and_then(|s| s.as_ref()).map(|s| s.vecs.len())
}

/// Read the face files of slots 0..n (at start, off the desktop lock), and the
/// networks in the background when someone has Face ID.
pub fn preload(n: u8) {
    // The options (accept limit, mirror) apply from the start.
    let _ = opts();
    let mut any = false;
    for k in 0..n.min(8) {
        any |= ensure_loaded(k);
    }
    if any {
        crate::sched::spawn_named("Face ID start", || {
            if let Err(f) = ready() {
                println!("face: {}", why(f));
            }
        });
    }
}

/// Account `i` was removed (`n` are left): its face goes, later ones move up a slot.
pub fn remove_slot(i: u8, n: u8) {
    let mut st = STORES.lock();
    for k in i as usize..8 {
        st[k] = None;
    }
    drop(st);
    let Ok((v, _)) = crate::fat::boot_volume() else { return };
    let _ = v.delete_root_file(&file(i));
    for k in i..n {
        let from = file(k + 1);
        if let Ok(Some(e)) = v.root_file(&from) {
            if let Ok(b) = v.read_file(&e) {
                let _ = v.write_root_file(&file(k), &b);
            }
            let _ = v.delete_root_file(&from);
        }
    }
}

/// The newest lit IR picture a face check looked at, and when (for the failed
/// sign-in photo; never saved anywhere else).
static LAST_GRAY: Mutex<Option<(u64, Vec<u8>)>> = Mutex::new(None);

/// The last face check's picture, if it is from the last half minute (taken once).
pub fn last_gray() -> Option<Vec<u8>> {
    let (t, g) = LAST_GRAY.lock().take()?;
    (crate::time::uptime_ms().saturating_sub(t) < 30_000).then_some(g)
}

/// A fresh lit IR picture (IR_W x IR_H grey), or None.
pub fn grab_gray() -> Option<Vec<u8>> {
    let mut gray: Option<Vec<u8>> = None;
    let mut lit_frames = 0;
    crate::camera::IR_QUIET.store(true, Ordering::Relaxed);
    let _ = ir_run(3_000, true, |frame, _, lit| {
        if lit == Some(true) {
            lit_frames += 1;
            if lit_frames >= 6 {
                gray = Some(gray_of(frame));
                return false;
            }
        }
        true
    });
    crate::camera::IR_QUIET.store(false, Ordering::Relaxed);
    gray
}

/// `face shot`: save what the IR camera sees (lit, as the face finder gets it) as
/// IRSHOT.PGM in the disk's top folder, to check the face finder on a real picture.
pub fn shot() {
    let mut gray: Option<Vec<u8>> = None;
    let mut lit_frames = 0;
    let r = ir_run(3_000, true, |frame, _, lit| {
        if lit == Some(true) {
            lit_frames += 1;
            // A few frames in, once the exposure has settled.
            if lit_frames >= 6 {
                gray = Some(gray_of(frame));
                return false;
            }
        }
        true
    });
    if let Err(e) = r {
        return println!("face shot: {e}");
    }
    let Some(g) = gray else { return println!("face shot: no picture") };
    let mut out = alloc::format!("P5 {IR_W} {IR_H} 255\n").into_bytes();
    out.extend_from_slice(&g);
    match crate::fat::boot_volume().and_then(|(v, _)| v.write_root_file(b"IRSHOT  PGM", &out)) {
        Ok(()) => println!("face shot: saved IRSHOT.PGM ({IR_W}x{IR_H}); `face test IRSHOT.PGM` runs the networks on it"),
        Err(e) => println!("face shot: couldn't save: {e}"),
    }
}

/// The last `face test` vector, to compare the next one with.
static LAST_TEST: Mutex<Option<[f32; VEC]>> = Mutex::new(None);

/// `face test NAME.PGM`: run Face ID's networks on a grey picture (binary PGM) from the
/// disk's top folder, without the camera: checks the networks and their speed (QEMU).
pub fn test_picture(name: &str) {
    let b = match crate::user::files::read_file(name) {
        Ok(Some(b)) => b,
        _ => return println!("face test: no {name} in the top folder"),
    };
    // "P5 W H 255\n" then the pixels.
    let mut fields = Vec::new();
    let mut i = 0;
    while fields.len() < 4 && i < b.len().min(64) {
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        let start = i;
        while i < b.len() && !b[i].is_ascii_whitespace() {
            i += 1;
        }
        fields.push(String::from_utf8_lossy(&b[start..i]).into_owned());
    }
    i += 1;
    let num = |k: usize| fields.get(k).and_then(|f| f.parse::<usize>().ok()).unwrap_or(0);
    let (w, h) = (num(1), num(2));
    if fields.first().map(|f| f.as_str()) != Some("P5") || w == 0 || h == 0 || b.len() < i + w * h {
        return println!("face test: {name} isn't a grey binary PGM picture");
    }
    // Into a camera-sized picture (cut if bigger), so it runs like a camera frame.
    let mut gray = vec![0u8; IR_W * IR_H];
    for y in 0..h.min(IR_H) {
        let n = w.min(IR_W);
        gray[y * IR_W..y * IR_W + n].copy_from_slice(&b[i + y * w..i + y * w + n]);
    }
    if let Err(f) = ready() {
        return println!("face test: {}", why(f));
    }
    let t = crate::time::uptime_ms();
    let dets = match faceprog::find(&gray) {
        Ok(d) => d,
        Err(f) => return println!("face test: {}", why(f)),
    };
    let t1 = crate::time::uptime_ms();
    println!("face test {name}: {} faces in {} ms", dets.len(), t1 - t);
    for d in &dets {
        println!(
            "  box ({:.0},{:.0}) {:.0}x{:.0}, score {:.2}, eyes {:.0} px, yaw {:.2}",
            d.x,
            d.y,
            d.w,
            d.h,
            d.score,
            facenet::eye_gap(d),
            facenet::yaw(d)
        );
    }
    let Some(d) = dets.iter().max_by(|a, b| (a.w * a.h).total_cmp(&(b.w * b.h))) else { return };
    let v = match faceprog::embed(&gray, d) {
        Ok(v) => v,
        Err(f) => return println!("face test: {}", why(f)),
    };
    println!("  face vector in {} ms", crate::time::uptime_ms() - t1);
    if let Some(p) = LAST_TEST.lock().replace(v) {
        println!("  similarity to the last test picture: {:.3}", facenet::cosine(&p, &v));
    }
    let st = STORES.lock();
    for (k, e) in st.iter().enumerate() {
        if let Some(Some(s)) = e {
            println!("  slot {k}: {:.3} (accept {:.3})", best(s, &v), limit());
        }
    }
}

// ---- liveness: the face's relief under our IR light -------------------------------------

/// The frame at a quarter of the size (160x120), for the light-on minus light-off picture.
fn small_of(frame: &[u8]) -> Vec<u16> {
    let mut small = vec![0u16; SW * SH];
    for y in 0..SH {
        for x in 0..SW {
            let mut s = 0u32;
            for dy in 0..4 {
                for dx in (0..4).step_by(2) {
                    s += ir_px(frame, 4 * x + dx, 4 * y + dy) as u32;
                }
            }
            small[y * SW + x] = (s / 8) as u16;
        }
    }
    small
}

/// Find the face in `small` (the lit minus the unlit picture, so only things our own

fn isqrt(v: u64) -> u64 {
    if v < 2 {
        return v;
    }
    let mut x = v;
    let mut y = (x + 1) / 2;
    while y < x {
        x = y;
        y = (x + v / x) / 2;
    }
    x
}

/// Relative depth over the face box on a 12x12 grid, Gaussian smoothed, from the
/// light-on minus light-off picture (160x120): each cell's % farther (+) or nearer (-)
/// than the face's average.
fn depth_grid(diff: &[u16], f: Found) -> Vec<i8> {
    let (bx, by) = (f.x / 4, f.y / 4);
    let side = (f.side / 4).max(DG);
    let mut m = [[0u32; DG]; DG];
    for (j, row) in m.iter_mut().enumerate() {
        for (i, c) in row.iter_mut().enumerate() {
            let (xa, xb) = (bx + i * side / DG, bx + ((i + 1) * side / DG).max(i * side / DG + 1));
            let (ya, yb) = (by + j * side / DG, by + ((j + 1) * side / DG).max(j * side / DG + 1));
            let (mut s, mut n) = (0u32, 0u32);
            for y in ya..yb.min(SH) {
                for x in xa..xb.min(SW) {
                    s += diff[y * SW + x] as u32;
                    n += 1;
                }
            }
            *c = s / n.max(1);
        }
    }
    // Gaussian smoothing (1 2 1 x 1 2 1).
    let mut z = [[0u64; DG]; DG];
    let mut total = 0u64;
    for j in 0..DG {
        for i in 0..DG {
            let (mut s, mut wsum) = (0u32, 0u32);
            for dj in -1i32..=1 {
                for di in -1i32..=1 {
                    let (jj, ii) = (j as i32 + dj, i as i32 + di);
                    if jj < 0 || ii < 0 || jj >= DG as i32 || ii >= DG as i32 {
                        continue;
                    }
                    let w = (2 - dj.abs() as u32) * (2 - di.abs() as u32);
                    s += m[jj as usize][ii as usize] * w;
                    wsum += w;
                }
            }
            let light = (s / wsum.max(1)).max(2) as u64;
            // Distance grows as 1/sqrt(light).
            z[j][i] = (1u64 << 24) / isqrt(light << 8).max(1);
            total += z[j][i];
        }
    }
    let mean = (total / DEPTH as u64).max(1) as i64;
    let mut out = Vec::with_capacity(DEPTH);
    for row in z.iter() {
        for &v in row {
            out.push(((v as i64 - mean) * 100 / mean).clamp(-127, 127) as i8);
        }
    }
    out
}

/// Relief: the cheeks' depth minus the middle's (%). A real face curves away towards
/// the sides; a photo or a sheet of paper is flat. Columns inside the face only (the
/// box's outer cells can be hair or background).
fn relief(d: &[i8]) -> i32 {
    let (mut e, mut ne, mut c, mut nc) = (0i32, 0i32, 0i32, 0i32);
    for j in 3..DG - 3 {
        for i in 0..DG {
            let v = d[j * DG + i] as i32;
            if i == 2 || i == DG - 3 {
                e += v;
                ne += 1;
            } else if i == DG / 2 - 1 || i == DG / 2 {
                c += v;
                nc += 1;
            }
        }
    }
    e / ne.max(1) - c / nc.max(1)
}

