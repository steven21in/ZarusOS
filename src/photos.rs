//! Pictures of people, kept only on this Surface's disk:
//!
//! - Profile photos: PHOTOn.BIN in the top folder (n = the person's place in the
//!   account list, like the Face ID files), a square 160x160 picture shown on the lock
//!   screen and in Settings.
//! - Failed sign-in photos (Settings > Account): when switched on, a picture of
//!   whoever tried to sign in with a face that wasn't recognised (from the IR camera)
//!   or a wrong PIN (front camera, or IR), kept in SIGNIN\Tnnnn.BIN and deleted after
//!   the chosen number of days. They are shown only after an administrator signs in,
//!   never written to the log and never sent anywhere.

use crate::framebuffer;
pub use crate::pictures::resize;
use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU8, Ordering};
use spin::Mutex;

/// Side of a profile photo.
pub const SIZE: usize = 160;
const MAGIC: &[u8; 8] = b"LZPIC001";
const SLOTS: usize = 8;

/// Goes up when one of them changes.
static GENERATION: AtomicU32 = AtomicU32::new(0);
static PHOTOS: Mutex<[Option<Arc<Vec<u32>>>; SLOTS]> = Mutex::new([const { None }; SLOTS]);

fn file(i: usize) -> [u8; 11] {
    let mut n = *b"PHOTO0  BIN";
    n[5] = b'0' + i as u8;
    n
}

/// Read everyone's profile photo (at start-up, after the accounts).
pub fn load_all() {
    let Ok((v, _)) = crate::fat::boot_volume() else { return };
    let mut got: [Option<Arc<Vec<u32>>>; SLOTS] = [const { None }; SLOTS];
    for (i, slot) in got.iter_mut().enumerate() {
        if let Ok(Some(e)) = v.root_file(&file(i)) {
            if let Ok(b) = v.read_file(&e) {
                if let Some((w, h, px)) = unpack(&b) {
                    if w == SIZE && h == SIZE {
                        *slot = Some(Arc::new(px));
                    }
                }
            }
        }
    }
    *PHOTOS.lock() = got;
    GENERATION.fetch_add(1, Ordering::Relaxed);
    load_attempts();
}

pub fn generation() -> u32 {
    GENERATION.load(Ordering::Relaxed)
}

/// A picture as bytes: magic, width, height (16-bit), then RGB.
fn pack(w: usize, h: usize, px: &[u32]) -> Vec<u8> {
    let mut b = Vec::with_capacity(12 + px.len() * 3);
    b.extend_from_slice(MAGIC);
    b.extend_from_slice(&(w as u16).to_le_bytes());
    b.extend_from_slice(&(h as u16).to_le_bytes());
    for &p in px {
        b.extend_from_slice(&[(p >> 16) as u8, (p >> 8) as u8, p as u8]);
    }
    b
}

fn unpack(b: &[u8]) -> Option<(usize, usize, Vec<u32>)> {
    if b.len() < 12 || &b[..8] != MAGIC {
        return None;
    }
    let w = u16::from_le_bytes([b[8], b[9]]) as usize;
    let h = u16::from_le_bytes([b[10], b[11]]) as usize;
    let data = b.get(12..12 + w * h * 3)?;
    Some((w, h, data.chunks_exact(3).map(|c| (c[0] as u32) << 16 | (c[1] as u32) << 8 | c[2] as u32).collect()))
}

/// Person `i`'s profile photo (SIZE x SIZE, 0xRRGGBB).
pub fn photo(i: usize) -> Option<Arc<Vec<u32>>> {
    PHOTOS.lock().get(i).cloned().flatten()
}

/// Area-averaged scale of the part (x0, y0, sw, sh) of a `w`-wide picture to ow x oh.
pub fn shrink(px: &[u32], w: usize, x0: usize, y0: usize, sw: usize, sh: usize, ow: usize, oh: usize) -> Vec<u32> {
    let mut out = Vec::with_capacity(ow * oh);
    for oy in 0..oh {
        let (ya, yb) = (y0 + oy * sh / oh, (y0 + ((oy + 1) * sh / oh).max(oy * sh / oh + 1)).min(y0 + sh));
        for ox in 0..ow {
            let (xa, xb) = (x0 + ox * sw / ow, (x0 + ((ox + 1) * sw / ow).max(ox * sw / ow + 1)).min(x0 + sw));
            // At most 4x4 samples per pixel (enough for a picture this small).
            let (sy, sx) = (((yb - ya) / 4).max(1), ((xb - xa) / 4).max(1));
            let (mut r, mut g, mut b, mut n) = (0u32, 0u32, 0u32, 0u32);
            let mut y = ya;
            while y < yb {
                let mut x = xa;
                while x < xb {
                    let p = px[y * w + x];
                    r += (p >> 16) & 0xFF;
                    g += (p >> 8) & 0xFF;
                    b += p & 0xFF;
                    n += 1;
                    x += sx;
                }
                y += sy;
            }
            let n = n.max(1);
            out.push((r / n) << 16 | (g / n) << 8 | b / n);
        }
    }
    out
}

/// The middle square of a picture, at SIZE x SIZE. `top_bias`: for a camera
/// picture, a little above the middle (faces sit in the upper half).
fn square(w: usize, h: usize, px: &[u32], top_bias: bool) -> Vec<u32> {
    let side = w.min(h);
    let x0 = (w - side) / 2;
    let y0 = if top_bias && h > side { (h - side) / 3 } else { (h - side) / 2 };
    shrink(px, w, x0, y0, side, side, SIZE, SIZE)
}

/// Make a picture person `i`'s profile photo (saved in the background).
pub fn set_photo(i: usize, w: usize, h: usize, px: &[u32], camera: bool) {
    if i >= SLOTS || w == 0 || h == 0 || px.len() < w * h {
        return;
    }
    let sq = square(w, h, px, camera);
    let bytes = pack(SIZE, SIZE, &sq);
    PHOTOS.lock()[i] = Some(Arc::new(sq));
    GENERATION.fetch_add(1, Ordering::Relaxed);
    crate::println!("photos: profile photo set for person {i}");
    let _ = crate::sched::spawn(move || {
        if let Err(e) = crate::fat::boot_volume().and_then(|(v, _)| v.write_root_file(&file(i), &bytes)) {
            crate::println!("photos: profile photo not saved: {e}");
        }
    });
}

/// Back to the colour and initial.
pub fn clear_photo(i: usize) {
    if i >= SLOTS {
        return;
    }
    PHOTOS.lock()[i] = None;
    GENERATION.fetch_add(1, Ordering::Relaxed);
    let _ = crate::sched::spawn(move || {
        if let Ok((v, _)) = crate::fat::boot_volume() {
            let _ = v.delete_root_file(&file(i));
        }
    });
}

/// Person `i` was removed (`n` left): their photo goes, the ones after move up.
pub fn remove_slot(i: usize, n: usize) {
    {
        let mut p = PHOTOS.lock();
        for k in i..SLOTS {
            p[k] = if k + 1 < SLOTS { p[k + 1].take() } else { None };
        }
    }
    GENERATION.fetch_add(1, Ordering::Relaxed);
    let Ok((v, _)) = crate::fat::boot_volume() else { return };
    let _ = v.delete_root_file(&file(i));
    for k in i..n.min(SLOTS - 1) {
        let from = file(k + 1);
        if let Ok(Some(e)) = v.root_file(&from) {
            if let Ok(b) = v.read_file(&e) {
                let _ = v.write_root_file(&file(k), &b);
            }
            let _ = v.delete_root_file(&from);
        }
    }
}

/// Draw `src` (`s` x `s`) as a round picture of radius `r` centred at (cx, cy), with a
pub(crate) use crate::desktop::draw_round_px;

/// Person `i`'s photo as a circle; false (nothing drawn) when they have none.
pub fn draw_round(i: usize, cx: usize, cy: usize, r: usize) -> bool {
    match photo(i) {
        Some(p) => {
            draw_round_px(&p, SIZE, cx, cy, r);
            true
        }
        None => false,
    }
}

/// A picture as a rounded-corner rectangle at (x, y), `w` x `h` (filled, cropped).
pub fn draw_rect_px(src: &[u32], sw: usize, sh: usize, x: usize, y: usize, w: usize, h: usize) {
    if w == 0 || h == 0 || sw == 0 || sh == 0 {
        return;
    }
    // Crop to the box's shape, then scale.
    let (cw, ch) = if sw * h > sh * w { (sh * w / h, sh) } else { (sw, sw * h / w) };
    let part = shrink(src, sw, (sw - cw) / 2, (sh - ch) / 2, cw.max(1), ch.max(1), w, h);
    framebuffer::with_console(|c| {
        let rad = (w.min(h) / 6) as i32;
        let mut px = c.grab(x, y, w, h);
        if px.len() < w * h {
            return;
        }
        for yy in 0..h {
            for xx in 0..w {
                // Outside a rounded corner: leave what is there.
                let (dx, dy) = ((rad - xx as i32).max(xx as i32 - (w as i32 - 1 - rad)), (rad - yy as i32).max(yy as i32 - (h as i32 - 1 - rad)));
                if dx > 0 && dy > 0 && dx * dx + dy * dy > rad * rad {
                    continue;
                }
                px[yy * w + xx] = c.encode_rgb(part[yy * w + xx]);
            }
        }
        c.put_part(&px, w, x, y, x, y, x + w, y + h);
    });
}

// ---- taking a profile photo with the Camera app ----

/// The Camera app is taking person N-1's profile photo (0: an ordinary photo).
static PROFILE_FOR: AtomicU8 = AtomicU8::new(0);

pub fn start_profile_photo(i: usize) {
    PROFILE_FOR.store(i as u8 + 1, Ordering::SeqCst);
}

/// Whose profile photo the Camera app is taking, if it is.
pub fn profile_target() -> Option<usize> {
    match PROFILE_FOR.load(Ordering::SeqCst) {
        0 => None,
        n => Some(n as usize - 1),
    }
}

pub fn end_profile_photo() {
    PROFILE_FOR.store(0, Ordering::SeqCst);
}

/// Darken the live picture outside the circle the photo keeps, and ring it.
pub fn profile_guide(px: &mut [u32], w: usize, h: usize) {
    let side = w.min(h);
    let (cx, cy) = (w as i32 / 2, if h > side { (h - side) as i32 / 3 + side as i32 / 2 } else { h as i32 / 2 });
    let r = side as i32 / 2 - 2;
    let (r2, ri2) = (r * r, (r - 2) * (r - 2));
    for y in 0..h {
        let dy = y as i32 - cy;
        for x in 0..w {
            let dx = x as i32 - cx;
            let q = dx * dx + dy * dy;
            let p = &mut px[y * w + x];
            if q > r2 {
                *p = (*p >> 2) & 0x3F3F3F;
            } else if q > ri2 {
                *p = 0xFFFFFF;
            }
        }
    }
}

/// Files' "Use as Profile Photo" is for this person (set by Settings' From Files;
/// otherwise the signed-in person).
static PICK_FOR: AtomicU8 = AtomicU8::new(0);

pub fn pick_from_files(i: usize) {
    PICK_FOR.store(i as u8 + 1, Ordering::SeqCst);
}

/// A picture chosen in Files becomes the profile photo; returns whose.
pub fn use_picked(w: usize, h: usize, px: &[u32]) -> usize {
    let i = match PICK_FOR.swap(0, Ordering::SeqCst) {
        0 => crate::accounts::current(),
        n => n as usize - 1,
    };
    set_photo(i, w, h, px, false);
    i
}

// ---- failed sign-in photos ----

#[derive(Clone, Copy, PartialEq)]
pub struct SignOpts {
    pub on: bool,
    /// Take one after this many wrong PINs or unrecognised faces in a row (1-3).
    pub tries: u8,
    /// Delete after this many days.
    pub keep_days: u16,
    /// Wrong PIN: the IR camera instead of the front one (works in the dark).
    pub ir: bool,
}

const OPTS_FILE: &str = "SIGNOPTS.TXT";
const DIR: &str = "SIGNIN";
/// The most kept (the oldest go first).
const KEEP_MAX: usize = 24;
/// Picture size kept.
const TW: usize = 320;
const TH: usize = 240;
const TRY_MAGIC: &[u8; 8] = b"LZTRY001";

pub const KEEP_CHOICES: [u16; 3] = [1, 7, 30];

static OPTS: Mutex<SignOpts> = Mutex::new(SignOpts { on: true, tries: 2, keep_days: 7, ir: false });
static OPTS_READ: AtomicBool = AtomicBool::new(false);

pub fn sign_opts() -> SignOpts {
    if !OPTS_READ.swap(true, Ordering::SeqCst) {
        if let Ok(Some(b)) = crate::fat::boot_volume().and_then(|(v, _)| v.read_path(OPTS_FILE)) {
            let mut o = *OPTS.lock();
            for part in String::from_utf8_lossy(&b).split_whitespace() {
                let Some((k, v)) = part.split_once('=') else { continue };
                let n: u16 = v.parse().unwrap_or(0);
                match k {
                    "on" => o.on = n != 0,
                    "tries" => o.tries = (n as u8).clamp(1, 3),
                    "keep" if KEEP_CHOICES.contains(&n) => o.keep_days = n,
                    "ir" => o.ir = n != 0,
                    _ => {}
                }
            }
            *OPTS.lock() = o;
        }
    }
    *OPTS.lock()
}

pub fn set_sign_opts(o: SignOpts) {
    OPTS_READ.store(true, Ordering::SeqCst);
    *OPTS.lock() = o;
    let text = format!("on={} tries={} keep={} ir={}\n", o.on as u8, o.tries, o.keep_days, o.ir as u8);
    let _ = crate::sched::spawn(move || {
        if let Err(e) = crate::fat::boot_volume().and_then(|(v, _)| v.write_path(OPTS_FILE, text.as_bytes())) {
            crate::println!("photos: settings not saved: {e}");
        }
    });
    prune();
}

/// One failed sign-in.
#[derive(Clone)]
pub struct Attempt {
    /// File number (SIGNIN\Tnnnn.BIN).
    pub n: u32,
    /// Days since 2000-01-01 and minutes since midnight (the Surface's clock).
    pub day: u32,
    pub minute: u16,
    /// 0: face not recognised, 1: wrong PIN.
    pub how: u8,
    /// Wrong PINs before the photo.
    pub count: u8,
    /// The account being signed in to.
    pub who: u8,
    /// Taken with the IR camera (grey).
    pub ir: bool,
    pub w: usize,
    pub h: usize,
    pub px: Arc<Vec<u32>>,
}

impl Attempt {
    pub fn what(&self) -> String {
        match self.how {
            0 => String::from("Face not recognised"),
            _ if self.count > 1 => format!("Wrong PIN, {} times", self.count),
            _ => String::from("Wrong PIN"),
        }
    }

    /// "Today 11:52", "Yesterday 19:04", "14 Dec 08:10".
    pub fn when(&self) -> String {
        when(self.day as u32, self.minute as u16)
    }
}

static ATTEMPTS: Mutex<Vec<Attempt>> = Mutex::new(Vec::new());
/// Kept since the last administrator sign-in (for the note after unlocking).
static NEW: AtomicU32 = AtomicU32::new(0);
/// Wrong PINs / unrecognised faces in a row on the lock screen.
static PIN_FAILS: AtomicU8 = AtomicU8::new(0);
static FACE_FAILS: AtomicU8 = AtomicU8::new(0);
/// Photos taken this time the screen was locked (at most 3).
static TAKEN: AtomicU8 = AtomicU8::new(0);
static TAKING: AtomicBool = AtomicBool::new(false);

/// "Today 17:05", "22 Dec 17:05": a day number and minutes since midnight.
pub fn when(day: u32, minute: u16) -> String {
    let hm = crate::prefs::time_text((minute / 60) as u8, (minute % 60) as u8);
    match today() {
        Some(t) if t == day => format!("Today {hm}"),
        Some(t) if t == day + 1 => format!("Yesterday {hm}"),
        _ => {
            let (_, m, d) = civil(day);
            format!("{} {hm}", crate::prefs::day_text(m, d))
        }
    }
}

/// Days since 2000-01-01 of a date.
fn day_number(y: u16, m: u8, d: u8) -> u32 {
    let (y, m) = (y as i64 - if m <= 2 { 1 } else { 0 }, m as i64);
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    (era * 146097 + doe - 730425).max(0) as u32
}

/// Year, month, day of a day number.
fn civil(n: u32) -> (u16, u8, u8) {
    let z = n as i64 + 730425;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u8;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u8;
    let y = (yoe + era * 400 + if m <= 2 { 1 } else { 0 }) as u16;
    (y, m, d)
}

pub fn today() -> Option<u32> {
    crate::time::date().map(|(y, m, d, _)| day_number(y, m, d))
}

fn try_path(n: u32) -> String {
    format!("{DIR}\\T{n:04}.BIN")
}

fn load_attempts() {
    let Ok((v, _)) = crate::fat::boot_volume() else { return };
    let Ok(dir) = v.dir_cluster(DIR) else { return };
    let Ok(list) = v.list_dir(dir) else { return };
    let mut out = Vec::new();
    for e in list {
        let up = e.name.to_ascii_uppercase();
        let Some(n) = up.strip_prefix('T').and_then(|r| r.strip_suffix(".BIN")).and_then(|d| d.parse::<u32>().ok()) else { continue };
        let Ok(b) = v.read_file(&e.entry()) else { continue };
        if b.len() < 24 || &b[..8] != TRY_MAGIC {
            continue;
        }
        let day = u32::from_le_bytes([b[8], b[9], b[10], b[11]]);
        let minute = u16::from_le_bytes([b[12], b[13]]);
        let (how, count, who, ir) = (b[14], b[15], b[16], b[17] != 0);
        let Some((w, h, px)) = unpack(&b[24..]) else { continue };
        out.push(Attempt { n, day, minute, how, count, who, ir, w, h, px: Arc::new(px) });
    }
    out.sort_by_key(|a| a.n);
    *ATTEMPTS.lock() = out;
    prune();
}

/// Newest first.
pub fn attempts() -> Vec<Attempt> {
    let mut a = ATTEMPTS.lock().clone();
    a.reverse();
    a
}

/// Delete one (by file number) or all (None).
pub fn delete_attempts(n: Option<u32>) {
    let gone: Vec<u32> = {
        let mut a = ATTEMPTS.lock();
        let gone = a.iter().filter(|t| n.is_none_or(|n| t.n == n)).map(|t| t.n).collect();
        a.retain(|t| n.is_some_and(|n| t.n != n));
        gone
    };
    if n.is_none() {
        NEW.store(0, Ordering::SeqCst);
    }
    delete_files(gone);
}

fn delete_files(ns: Vec<u32>) {
    if ns.is_empty() {
        return;
    }
    let _ = crate::sched::spawn(move || {
        let Ok((v, _)) = crate::fat::boot_volume() else { return };
        for n in ns {
            if let Ok((_, Some(e))) = v.lookup(&try_path(n)) {
                let _ = v.delete_entry(&e);
            }
        }
    });
}

/// Older than the chosen days, or past the most kept: deleted.
fn prune() {
    let keep = sign_opts().keep_days as u32;
    let today = today();
    let gone: Vec<u32> = {
        let mut a = ATTEMPTS.lock();
        let old = |t: &Attempt| today.is_some_and(|d| d.saturating_sub(t.day) >= keep);
        let mut gone: Vec<u32> = a.iter().filter(|t| old(t)).map(|t| t.n).collect();
        a.retain(|t| !old(t));
        while a.len() > KEEP_MAX {
            gone.push(a.remove(0).n);
        }
        gone
    };
    delete_files(gone);
}

/// The screen locked: counting starts again.
pub fn locked() {
    PIN_FAILS.store(0, Ordering::SeqCst);
    FACE_FAILS.store(0, Ordering::SeqCst);
    TAKEN.store(0, Ordering::SeqCst);
}

/// Someone signed in: how many new photos there are for them to see (administrators
/// only), and they are no longer new.
pub fn unlocked(admin: bool) -> u32 {
    locked();
    if !admin {
        return 0;
    }
    prune();
    NEW.swap(0, Ordering::SeqCst)
}

/// A wrong PIN on the lock screen (for person `who`).
pub fn wrong_pin(who: usize) {
    let n = PIN_FAILS.fetch_add(1, Ordering::SeqCst) + 1;
    let o = sign_opts();
    if o.on && n % o.tries == 0 {
        take(1, n, who, o.ir);
    }
}

/// A face the lock screen didn't recognise (for person `who`).
pub fn face_failed(who: usize) {
    let n = FACE_FAILS.fetch_add(1, Ordering::SeqCst) + 1;
    let o = sign_opts();
    if o.on && n % o.tries == 0 {
        take(0, n, who, true);
    }
}

fn take(how: u8, count: u8, who: usize, ir: bool) {
    if TAKEN.load(Ordering::SeqCst) >= 3 || TAKING.swap(true, Ordering::SeqCst) {
        return;
    }
    TAKEN.fetch_add(1, Ordering::SeqCst);
    let _ = crate::sched::spawn_sized(512 * 1024, move || {
        let pic = if ir || how == 0 { ir_picture(how == 0) } else { crate::camera::grab_front("Sign-in photos").ok() };
        // The front camera didn't work: the IR one.
        let (pic, ir) = match pic {
            Some(p) => (Some(p), ir || how == 0),
            None if !ir && how != 0 => (ir_picture(false), true),
            None => (None, ir),
        };
        if let Some((w, h, px)) = pic {
            keep(how, count, who, ir, w, h, &px);
        } else {
            crate::println!("photos: no picture for a failed sign-in");
        }
        TAKING.store(false, Ordering::SeqCst);
    });
}

/// An IR picture as 0xRRGGBB grey: the face check's own last picture, else a fresh one.
fn ir_picture(face_just_ran: bool) -> Option<(usize, usize, Vec<u32>)> {
    let (w, h) = (crate::camera::IR_W, crate::camera::IR_H);
    let gray = if face_just_ran { crate::face::last_gray() } else { None };
    let gray = match gray {
        Some(g) => g,
        None => crate::face::grab_gray()?,
    };
    if gray.len() < w * h {
        return None;
    }
    Some((w, h, gray.iter().map(|&g| (g as u32) * 0x010101).collect()))
}

fn keep(how: u8, count: u8, who: usize, ir: bool, w: usize, h: usize, px: &[u32]) {
    // 4:3 middle part at 320x240.
    let (cw, ch) = if w * 3 > h * 4 { (h * 4 / 3, h) } else { (w, w * 3 / 4) };
    let small = shrink(px, w, (w - cw) / 2, (h - ch) / 2, cw, ch, TW, TH);
    let day = today().unwrap_or(0);
    let minute = crate::time::clock().map_or(0, |(h, m)| h as u16 * 60 + m as u16);
    let n = ATTEMPTS.lock().last().map_or(1, |a| a.n % 9999 + 1);
    let mut b = Vec::new();
    b.extend_from_slice(TRY_MAGIC);
    b.extend_from_slice(&day.to_le_bytes());
    b.extend_from_slice(&minute.to_le_bytes());
    b.extend_from_slice(&[how, count, who as u8, ir as u8, 0, 0, 0, 0, 0, 0]);
    b.extend_from_slice(&pack(TW, TH, &small));
    let saved = crate::fat::boot_volume().and_then(|(v, _)| {
        if v.dir_cluster(DIR).is_err() {
            v.create_dir_in(v.dir_cluster("")?, DIR)?;
        }
        v.write_path(&try_path(n), &b)
    });
    if let Err(e) = saved {
        crate::println!("photos: failed sign-in photo not saved: {e}");
    }
    ATTEMPTS.lock().push(Attempt { n, day, minute, how, count, who: who as u8, ir, w: TW, h: TH, px: Arc::new(small) });
    NEW.fetch_add(1, Ordering::SeqCst);
    prune();
    // Only the fact, never the picture.
    crate::println!("photos: kept a failed sign-in photo");
}

/// Shell: `photos` (list), `photos clear`, `photos demo` (a made-up attempt, for
/// tests), `photos opts on|off|tries N|keep N|ir|front`, `photos test` (wrong-PIN path
/// with a test picture).
pub fn command(rest: &str) {
    let mut w = rest.split_whitespace();
    match w.next().unwrap_or("") {
        "" => {
            let o = sign_opts();
            crate::println!("failed sign-in photos: {} after {} tries, kept {} days, PIN camera {}", if o.on { "on" } else { "off" }, o.tries, o.keep_days, if o.ir { "IR" } else { "front" });
            for a in attempts() {
                crate::println!("  T{:04}: {} {} as person {} ({})", a.n, a.what(), a.when(), a.who, if a.ir { "IR" } else { "front" });
            }
            for i in 0..SLOTS {
                if photo(i).is_some() {
                    crate::println!("  profile photo: person {i}");
                }
            }
        }
        "clear" => {
            delete_attempts(None);
            crate::println!("photos: deleted");
        }
        "demo" => {
            // A made-up grey picture with a soft round shape (QEMU has no cameras).
            let (pw, ph) = (640, 480);
            let mut px = alloc::vec![0u32; pw * ph];
            for y in 0..ph {
                for x in 0..pw {
                    let (dx, dy) = (x as i32 - 320, (y as i32 - 220) * 4 / 5);
                    let q = (dx * dx + dy * dy) as u32;
                    let g = if q < 120 * 120 { 200 - q / 200 } else { 40 + (y as u32) / 8 };
                    px[y * pw + x] = g.min(255) * 0x010101;
                }
            }
            let how = if w.next() == Some("pin") { 1 } else { 0 };
            keep(how, if how == 1 { 3 } else { 1 }, 0, how == 0, pw, ph, &px);
            crate::println!("photos: demo attempt kept");
        }
        "profile" => {
            // `photos profile N`: a made-up profile photo for person N (tests).
            let i: usize = w.next().and_then(|v| v.parse().ok()).unwrap_or(0);
            let s = 200;
            let px: Vec<u32> = (0..s * s)
                .map(|k| {
                    let (x, y) = ((k % s) as i32 - 100, (k / s) as i32 - 80);
                    let face = x * x + y * y * 3 / 2 < 55 * 55;
                    let body = (k / s) > 150 && x.abs() < 90 - ((k / s) as i32 - 150) / -3;
                    if face { 0xE0B090 } else if body { 0x3060A0 } else { 0x90A8C0 + ((k / s) as u32 / 4) }
                })
                .collect();
            set_photo(i, s, s, &px, false);
        }
        "noprofile" => clear_photo(w.next().and_then(|v| v.parse().ok()).unwrap_or(0)),
        "opts" => {
            let mut o = sign_opts();
            while let Some(k) = w.next() {
                match k {
                    "on" => o.on = true,
                    "off" => o.on = false,
                    "ir" => o.ir = true,
                    "front" => o.ir = false,
                    "tries" => o.tries = w.next().and_then(|v| v.parse().ok()).unwrap_or(2u8).clamp(1, 3),
                    "keep" => o.keep_days = w.next().and_then(|v| v.parse().ok()).filter(|d| KEEP_CHOICES.contains(d)).unwrap_or(7),
                    _ => {}
                }
            }
            set_sign_opts(o);
            crate::println!("photos: settings saved");
        }
        _ => crate::println!("photos [clear | demo [pin] | profile N | noprofile N | opts on|off tries N keep 1|7|30 ir|front]"),
    }
}
