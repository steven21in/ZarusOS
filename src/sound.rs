//! Sound: a mixer over the HD Audio driver (`hda.rs`), so several apps can play at once.
//!
//! An app opens a [`Stream`] with its own sample rate and one or two channels, and
//! writes 16-bit samples to it; the mixer converts everything to 48 kHz stereo, adds it
//! up and keeps the driver's ring [`LEAD`] frames ahead of what is playing.
//!
//! The hardware is started by the first stream, and the "Sound" thread only exists
//! while something plays, so a quiet Surface does no work for sound; after [`IDLE_MS`] the
//! sound chip is switched off again.
//!
//! Whole numbers only for every sample: the kernel is built without SSE, where each `f32`
//! operation is a slow library call.
//!
//! An app that wants to listen opens a [`Mic`], which asks the privacy settings first.
//!
//! With a Bluetooth speaker connected (bluetooth/speaker.rs) the mix goes there instead, and
//! silence to the sound chip, which still says how fast time goes: see [`AWAY`].
//!
//! Locks: [`DEVICE`] before [`MIX`], and nothing slow (or that allocates) under `MIX`.

use crate::hda::{self, Hda, RING_FRAMES};
use crate::limiter::{BLOCK, FINE, Limiter, UNIT as FULL_GAIN};
use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};
use spin::Mutex;

/// How far ahead of the hardware the ring is filled: 60 ms, so a busy moment elsewhere
/// isn't heard, and a new sound still starts quickly.
const LEAD: usize = hda::RATE as usize * 60 / 1000;
/// A stream starts once it holds this much, so that filling the ring doesn't outrun a
/// program that has only just begun to write (heard as a stutter)...
const PREPARE_MS: usize = 70;
/// ... or this long after its first samples, for programs that write little at a time.
const PREPARE_WAIT_MS: u64 = 50;
/// The most a stream holds unplayed: half a second.
const HOLD_MS: usize = 500;
/// A pause fades within this many blocks (20 ms).
const LEVELS: i32 = 4;
/// How long a jump in a stream takes to fade out and in again.
const RAMP_MS: usize = 5;
/// The stream stops this long after the last sound (frames).
const LINGER: usize = hda::RATE as usize / 2;
/// The sound chip goes off after this long without a sound (starting it takes a moment, so
/// not at once).
const IDLE_MS: u64 = 10_000;
/// When the start-up tune begins, after the first picture of the start-up animation: its
/// main chord comes 0.55 s later, as the name appears (bootanim.rs).
const CHIME_AT_MS: u64 = 450;

static DEVICE: Mutex<Option<Hda>> = Mutex::new(None);
/// Why sound doesn't work here; a start that failed is not tried again.
static FAILED: Mutex<Option<String>> = Mutex::new(None);
static MIX: Mutex<Mix> = Mutex::new(Mix { voices: Vec::new(), engine: false, gain: 0 });
/// Asleep: the hardware is off and streams wait where they are.
static SUSPENDED: AtomicBool = AtomicBool::new(false);
/// 0 to [`loudest`]; read it with [`volume`]. This, the booster, mute and the start-up tune
/// are kept in PREFS.TXT (prefs.rs).
pub static VOLUME: AtomicU8 = AtomicU8::new(50);
/// The volume booster (Settings > Sound): the volume goes on above 100, up to 200.
pub static BOOSTER: AtomicU8 = AtomicU8::new(0);
pub static MUTED: AtomicU8 = AtomicU8::new(0);
/// How loud the microphone is, 0 to 100: 25 is as it comes from the sound chip.
pub static MIC_LEVEL: AtomicU8 = AtomicU8::new(50);
/// Open [`Mic`]s.
static MICS: AtomicU32 = AtomicU32::new(0);
/// Play the start-up tune.
pub static CHIME: AtomicU8 = AtomicU8::new(1);
static NEXT_ID: AtomicU64 = AtomicU64::new(1);
/// Times the ring ran dry (the mixer thread came too late).
static GAPS: AtomicU64 = AtomicU64::new(0);

/// Where the mix goes: to this Surface, or to a Bluetooth speaker. That one is told to start
/// when there is something to play, which takes a moment; the streams wait for it.
static AWAY: AtomicU8 = AtomicU8::new(AWAY_NONE);
/// No Bluetooth speaker.
pub const AWAY_NONE: u8 = 0;
/// It is connected and rests.
pub const AWAY_RESTS: u8 = 1;
/// It takes sound now.
pub const AWAY_TAKES: u8 = 2;
/// There is something to play, and the speaker rests.
static AWAY_CALLED: AtomicBool = AtomicBool::new(false);
/// How long the streams wait for it before they play here after all.
const AWAY_WAIT_MS: u64 = 2500;
/// The speaker sets the volume itself (bluetooth/remote.rs): the mix goes there at full height.
static AWAY_VOLUME: AtomicBool = AtomicBool::new(false);
/// The mix on its way to the speaker (left, right...), at most this much: if the radio
/// stalls for longer, the oldest is lost.
static AWAY_SOUND: Mutex<VecDeque<i16>> = Mutex::new(VecDeque::new());
const AWAY_HOLD: usize = hda::RATE as usize * 2 * 400 / 1000;
/// Frames that were lost so.
static AWAY_LOST: AtomicU64 = AtomicU64::new(0);

struct Mix {
    voices: Vec<Voice>,
    /// The mixer thread is there.
    engine: bool,
    /// The master gain reached so far (it glides, so changes don't click).
    gain: i32,
}

struct Voice {
    id: u64,
    name: &'static str,
    rate: u32,
    channels: usize,
    /// Samples not played yet, as written.
    queue: VecDeque<i16>,
    /// The last four input frames, and how far playback is between the middle two.
    recent: [[i32; 2]; 4],
    /// In 1/2^32 of an input frame.
    at: u64,
    /// No more samples come: play what is there, then go.
    ending: bool,
    /// It has begun to play. Until then its samples are only collected (see [`PREPARE_MS`]).
    playing: bool,
    /// When its first samples came (uptime), 0 before.
    since: u64,
    /// How much it collects before it plays (ms), and how often it ran dry since `dry`.
    prepare: usize,
    dry: u32,
    /// With a cushion: how much waited lately, on average (1/256 of an input frame).
    level_kept: i64,
    /// Input frames to run out after the last sample (the resampler looks two ahead).
    tail: u8,
    /// It holds still, with what it has.
    paused: bool,
    /// How loud it is, 0 to [`LEVELS`]: a pause fades out and in, so it doesn't click.
    level: i32,
    /// How many of the next frames written still fade in (after [`Stream::empty`]).
    ramp: usize,
}

impl Voice {
    /// The next input frame; None when there is none yet (or no more).
    fn next(&mut self) -> Option<[i32; 2]> {
        if self.queue.len() >= self.channels {
            let l = self.queue.pop_front()? as i32;
            let r = if self.channels == 2 { self.queue.pop_front()? as i32 } else { l };
            return Some([l, r]);
        }
        if self.ending && self.tail > 0 {
            self.tail -= 1;
            return Some([0; 2]);
        }
        // Run dry: collect a little again before going on.
        self.dry += 1;
        (self.playing, self.since) = (false, 0);
        None
    }

    /// Whether it plays, or has collected enough to begin.
    fn ready(&mut self, now: u64) -> bool {
        if self.resting() {
            return false;
        }
        if !self.playing {
            if self.since == 0 && !self.queue.is_empty() {
                self.since = now.max(1);
            }
            let enough = self.rate as usize * self.prepare / 1000 * self.channels;
            let wait = if self.prepare > PREPARE_MS { self.prepare as u64 * 3 / 2 } else { PREPARE_WAIT_MS };
            self.level_kept = ((self.queue.len() / self.channels) as i64) << 8;
            self.playing = self.ending || self.queue.len() >= enough || (self.since != 0 && now >= self.since + wait);
        }
        self.playing
    }

    /// Paused, and faded out.
    fn resting(&self) -> bool {
        self.paused && self.level == 0
    }

    /// As `add_to`, on the way to a pause or back from it.
    fn fade_to(&mut self, out: &mut [[i32; 2]; BLOCK]) {
        let mut own = [[0; 2]; BLOCK];
        self.add_to(&mut own);
        let from = self.level;
        self.level = if self.paused { 0.max(from - 1) } else { from + 1 };
        for (i, (o, v)) in out.iter_mut().zip(own).enumerate() {
            let k = (from * BLOCK as i32 + (self.level - from) * i as i32) as i64;
            for (o, v) in o.iter_mut().zip(v) {
                *o += (v as i64 * k / (LEVELS as i64 * BLOCK as i64)) as i32;
            }
        }
    }

    /// How far one frame of the sound chip goes in this voice, in 1/2^32 of an input frame.
    /// A voice with a cushion plays up to 1% slower or faster to keep some of it (3/4)
    /// waiting: its samples come by another clock, and now and then a few are missing.
    fn step(&mut self) -> u64 {
        let step = ((self.rate as u64) << 32) / hda::RATE as u64;
        if self.prepare <= PREPARE_MS {
            return step;
        }
        let want = (self.rate as usize * self.prepare / 1000 * 3 / 4) as i64;
        // (Averaged over about half a second: samples come many at once.)
        self.level_kept += ((((self.queue.len() / self.channels) as i64) << 8) - self.level_kept) >> 7;
        let off = ((self.level_kept >> 8) - want).clamp(-want, want);
        (step as i64 + step as i64 / 100 * off / want.max(1)) as u64
    }

    fn done(&self) -> bool {
        self.ending && self.tail == 0 && self.queue.len() < self.channels
    }

    /// Add this voice to `out`: resampled with a cubic through the four nearest frames.
    fn add_to(&mut self, out: &mut [[i32; 2]; BLOCK]) {
        const ONE: u64 = 1 << 32;
        let step = self.step();
        for o in out.iter_mut() {
            self.at += step;
            while self.at >= ONE {
                let Some(f) = self.next() else {
                    // Nothing there yet: hold still, and go on from here when there is.
                    self.at -= step;
                    return;
                };
                self.recent.rotate_left(1);
                self.recent[3] = f;
                self.at -= ONE;
            }
            let t = (self.at >> 16) as i64;
            for (c, o) in o.iter_mut().enumerate() {
                let [a, b, d, e] = self.recent.map(|f| f[c] as i64);
                *o += (b << FINE) as i32;
                if t != 0 {
                    let x = 2 * a - 5 * b + 4 * d - e + ((t * (3 * (b - d) + e - a)) >> 16);
                    let x = d - a + ((t * x) >> 16);
                    *o += ((t * x) >> (17 - FINE)) as i32;
                }
            }
        }
    }
}

/// One app's sound. Dropping it stops it at once; `finish` lets it play out.
pub struct Stream {
    id: u64,
    finished: bool,
}

impl Stream {
    /// `rate` 8000 to 192000 samples a second, 1 or 2 channels.
    pub fn open(name: &'static str, rate: u32, channels: usize) -> Result<Stream, String> {
        Self::open_long(name, rate, channels, HOLD_MS)
    }

    /// As `open`, for an app that writes far ahead: the stream holds up to `hold` ms.
    pub fn open_long(name: &'static str, rate: u32, channels: usize, hold: usize) -> Result<Stream, String> {
        if !(8_000..=192_000).contains(&rate) || !(1..=2).contains(&channels) {
            return Err(format!("{rate} Hz with {channels} channels can't be played"));
        }
        start_device()?;
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        // All the memory it needs, before the lock.
        let queue = VecDeque::with_capacity(rate as usize * channels * hold / 1000);
        let voice = Voice { id, name, rate, channels, queue, recent: [[0; 2]; 4], at: 0, ending: false, playing: false, since: 0, prepare: PREPARE_MS, dry: 0, level_kept: 0, tail: 3, paused: false, level: LEVELS, ramp: 0 };
        MIX.lock().voices.push(voice);
        start_engine();
        Ok(Stream { id, finished: false })
    }

    fn with<R>(&self, f: impl FnOnce(&mut Voice) -> R) -> Option<R> {
        MIX.lock().voices.iter_mut().find(|v| v.id == self.id).map(f)
    }

    /// Is it still there (not after `sound stop`, or when the sound chip failed)?
    pub fn there(&self) -> bool {
        self.with(|_| ()).is_some()
    }

    /// Frames written and not played yet.
    pub fn left(&self) -> usize {
        self.with(|v| v.queue.len() / v.channels).unwrap_or(0)
    }

    /// Forget what was written and not played yet: all but a moment, which fades out, and
    /// what comes next fades in. A jump in a song doesn't click then.
    pub fn empty(&self) {
        self.with(|v| {
            v.ramp = v.rate as usize * RAMP_MS / 1000;
            let keep = if v.playing && !v.resting() { v.ramp.min(v.queue.len() / v.channels) } else { 0 };
            v.queue.truncate(keep * v.channels);
            for (i, s) in v.queue.iter_mut().enumerate() {
                *s = (*s as i32 * (keep - i / v.channels) as i32 / (keep + 1) as i32) as i16;
            }
            if keep == 0 {
                (v.playing, v.since) = (false, 0);
            }
        });
    }

    /// Hold still, or go on. While every stream is paused the sound chip may rest.
    pub fn pause(&self, on: bool) {
        let was = self.with(|v| core::mem::replace(&mut v.paused, on));
        if was == Some(true) && !on && start_device().is_ok() {
            start_engine();
        }
    }

    /// Take as many of `samples` as there is room for now; how many were taken.
    pub fn write(&self, samples: &[i16]) -> usize {
        self.with(|v| {
            let room = v.queue.capacity() - v.queue.len();
            let n = room.min(samples.len()) / v.channels * v.channels;
            v.queue.extend(&samples[..n]);
            if v.ramp > 0 {
                // The first ones after `empty`.
                let (all, from) = (v.rate as usize * RAMP_MS / 1000, v.queue.len() - n);
                let first = v.ramp.min(n / v.channels);
                for (i, s) in v.queue.iter_mut().skip(from).take(first * v.channels).enumerate() {
                    *s = (*s as i32 * (all - v.ramp + i / v.channels) as i32 / all as i32) as i16;
                }
                v.ramp -= first;
            }
            n
        })
        .unwrap_or(0)
    }

    /// For a program whose sound comes as it is played, at times late: it collects `ms`
    /// before it plays, at the start and after it ran dry.
    pub fn cushion(&self, ms: usize) {
        self.with(|v| v.prepare = ms);
    }

    /// How often it ran dry since the last call.
    pub fn dry(&self) -> u32 {
        self.with(|v| core::mem::take(&mut v.dry)).unwrap_or(0)
    }

    /// Milliseconds of sound written and not played yet.
    pub fn waiting_ms(&self) -> usize {
        self.with(|v| v.queue.len() / v.channels * 1000 / v.rate as usize).unwrap_or(0)
    }

    /// Write all of it, waiting for room. False: stopped by `sound stop` or Ctrl+C.
    pub fn write_all(&self, mut samples: &[i16]) -> bool {
        // Half a stereo frame at the end would never fit.
        while samples.len() >= 2 || (samples.len() == 1 && self.with(|v| v.channels) == Some(1)) {
            let n = self.write(samples);
            samples = &samples[n..];
            if n == 0 {
                if self.with(|_| ()).is_none() || crate::term::interrupted() {
                    return false;
                }
                crate::sched::sleep_ms(20);
            }
        }
        true
    }

    /// No more samples: what was written still plays.
    pub fn finish(mut self) {
        self.finished = true;
        self.with(|v| v.ending = true);
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        if !self.finished {
            remove(|v| v.id == self.id);
        }
    }
}

/// The microphone, for one app. It is on, and shown to be, until this is dropped.
pub struct Mic {
    at: usize,
    /// Frames that were gone before they were read.
    lost: usize,
    /// When it was switched on (uptime, ms).
    since: u64,
    _use: crate::privacy::Use,
}

impl Mic {
    /// Asks the person if the privacy settings say so, so not from the desktop's thread.
    pub fn open(app: &str) -> Result<Mic, String> {
        let how = crate::privacy::request(app, crate::privacy::MIC)?;
        start_device()?;
        let mut guard = DEVICE.lock();
        let d = guard.as_mut().ok_or("no sound chip")?;
        let since = crate::time::uptime_ms();
        d.start_mic()?;
        MICS.fetch_add(1, Ordering::SeqCst);
        let at = d.recorded();
        drop(guard);
        Ok(Mic { at, lost: 0, since, _use: crate::privacy::begin(app, crate::privacy::MIC, how) })
    }

    /// Add what was recorded since the last call to `out`: left and right, 48 kHz. Call it
    /// every 100 ms or so; after a third of a second the oldest sound is lost.
    pub fn read(&mut self, out: &mut Vec<[i16; 2]>) {
        let level = MIC_LEVEL.load(Ordering::Relaxed) as i32;
        // 16 bits after the point, up to 16 times.
        let gain = level * level * (FULL_GAIN / 625);
        let loud = |v: i16| ((v as i64 * gain as i64) >> 16).clamp(i16::MIN as i64, i16::MAX as i64) as i16;
        loop {
            let old = out.len();
            {
                let mut guard = DEVICE.lock();
                let Some(d) = guard.as_mut().filter(|d| d.mic_running()) else { return };
                out.reserve(1024);
                let next = d.read_mic(self.at, out);
                self.lost += (next - self.at).saturating_sub(out.len() - old);
                self.at = next;
            }
            if out.len() == old {
                return;
            }
            for f in &mut out[old..] {
                *f = f.map(loud);
            }
        }
    }
}

impl Drop for Mic {
    fn drop(&mut self) {
        let last = {
            let mut guard = DEVICE.lock();
            let last = MICS.fetch_sub(1, Ordering::SeqCst) == 1;
            if let Some(d) = guard.as_mut().filter(|d| last && !d.resting) {
                d.stop_mic();
            }
            last
        };
        if last {
            crate::sched::spawn_named("Sound", rest);
        }
    }
}

/// The mixer thread, if it isn't there.
fn start_engine() {
    let was = core::mem::replace(&mut MIX.lock().engine, true);
    if !was {
        crate::sched::spawn_named("Sound", engine);
    }
}

/// Take voices out; their memory is freed after the lock.
/// Does something play (and isn't paused)?
pub fn heard() -> bool {
    MIX.lock().voices.iter().any(|v| !v.paused)
}

fn remove(gone: impl Fn(&Voice) -> bool) -> usize {
    let mut n = 0;
    loop {
        let voice = {
            let mut m = MIX.lock();
            m.voices.iter().position(&gone).map(|i| m.voices.swap_remove(i))
        };
        if voice.is_none() {
            return n;
        }
        n += 1;
    }
}

fn start_device() -> Result<(), String> {
    let mut d = DEVICE.lock();
    if SUSPENDED.load(Ordering::SeqCst) {
        return Err("no sound while the Surface sleeps".into());
    }
    // Before the lock goes: `rest` then sees that somebody is about to play.
    NEXT_ID.fetch_add(1, Ordering::Relaxed);
    if let Some(h) = d.as_mut() {
        return if h.resting { h.reopen() } else { Ok(()) };
    }
    if let Some(e) = FAILED.lock().as_ref() {
        return Err(e.clone());
    }
    match Hda::open() {
        Ok(h) => {
            crate::println!("sound: {}", h.summary());
            *d = Some(h);
            Ok(())
        }
        Err(e) => {
            crate::println!("sound: {e}");
            *FAILED.lock() = Some(e.clone());
            Err(e)
        }
    }
}

/// The highest volume there is now.
pub fn loudest() -> u8 {
    if BOOSTER.load(Ordering::Relaxed) != 0 { 200 } else { 100 }
}

pub fn volume() -> u8 {
    VOLUME.load(Ordering::Relaxed).min(loudest())
}

/// Turn the booster on or off. Off, the volume comes down to 100 for good: turning it on
/// again must not be loud at once.
pub fn boost(on: bool) {
    VOLUME.store(volume(), Ordering::Relaxed);
    BOOSTER.store(on as u8, Ordering::Relaxed);
    crate::prefs::set(&VOLUME, volume());
}

/// The gain for the volume setting: squared, which sounds even from 0 to 100, and on to 200
/// (four times as large, 12 dB more).
fn wanted_gain() -> i32 {
    if MUTED.load(Ordering::Relaxed) != 0 {
        return 0;
    }
    let v = if AWAY_VOLUME.load(Ordering::Relaxed) && AWAY.load(Ordering::Relaxed) == AWAY_TAKES { volume().max(100) } else { volume() } as i64;
    (v * v * FULL_GAIN as i64 / 10_000) as i32
}

/// Mix the next block. True if a stream has more to play.
fn mix(limiter: &mut Limiter, out: &mut [i16; BLOCK * 2]) -> bool {
    let mut sum = [[0i32; 2]; BLOCK];
    let now = crate::time::uptime_ms();
    let (active, from, to) = {
        let mut m = MIX.lock();
        for v in m.voices.iter_mut() {
            if !v.ready(now) {
                // (Too little there to be heard fading.)
                v.level = if v.paused { 0 } else { v.level };
            } else if v.paused || v.level < LEVELS {
                v.fade_to(&mut sum);
            } else {
                v.add_to(&mut sum);
            }
        }
        let from = m.gain;
        // At most from silent to full in 20 ms.
        m.gain += (wanted_gain() - from).clamp(-FULL_GAIN / 4, FULL_GAIN / 4);
        (m.voices.iter().any(|v| !v.resting() && v.queue.len() >= v.channels), from, m.gain)
    };
    limiter.run(&sum, from, to, out);
    active
}

// ---- A Bluetooth speaker ----

/// The speaker's thread tells how it is: one of the `AWAY_` values.
pub fn set_away(how: u8) {
    if how == AWAY_TAKES {
        let new = VecDeque::with_capacity(AWAY_HOLD);
        let old = core::mem::replace(&mut *AWAY_SOUND.lock(), new);
        drop(old);
    }
    AWAY_CALLED.store(false, Ordering::SeqCst);
    AWAY.store(how, Ordering::SeqCst);
}

/// The speaker sets the volume itself, or not any more.
pub fn set_away_volume(own: bool) {
    AWAY_VOLUME.store(own, Ordering::SeqCst);
}

/// Is there something to play for a speaker that rests?
pub fn away_called() -> bool {
    AWAY_CALLED.load(Ordering::SeqCst)
}

/// The next samples for the speaker, if there are that many.
pub fn take_away(out: &mut [i16]) -> bool {
    let mut q = AWAY_SOUND.lock();
    if q.len() < out.len() {
        return false;
    }
    let n = out.len();
    for (o, s) in out.iter_mut().zip(q.drain(..n)) {
        *o = s;
    }
    true
}

fn send_away(block: &[i16]) {
    let mut q = AWAY_SOUND.lock();
    let over = (q.len() + block.len()).saturating_sub(AWAY_HOLD);
    if over > 0 {
        q.drain(..over);
        AWAY_LOST.fetch_add(over as u64 / 2, Ordering::Relaxed);
    }
    q.extend(block);
}

/// Does a stream have something to play?
fn waiting() -> bool {
    MIX.lock().voices.iter().any(|v| !v.resting() && v.queue.len() >= v.channels)
}

/// One block on its way in or out, so that moving the sound elsewhere doesn't click.
fn fade(block: &mut [i16; BLOCK * 2], up: bool) {
    for (i, f) in block.chunks_exact_mut(2).enumerate() {
        let k = if up { i } else { BLOCK - 1 - i } as i32;
        f.iter_mut().for_each(|s| *s = (*s as i32 * k / BLOCK as i32) as i16);
    }
}

/// Whether every stream there is still collects its first samples.
fn preparing() -> bool {
    let now = crate::time::uptime_ms();
    let mut m = MIX.lock();
    m.voices.iter().any(|v| !v.resting()) && !m.voices.iter_mut().any(|v| v.ready(now))
}

/// The mixer thread: from the first stream until it has been quiet for a while.
fn engine() {
    crate::sched::set_rank(crate::sched::current_id(), crate::sched::Rank::Sound);
    // Frames since the stream started: played, written and cleared behind.
    let (mut played, mut written, mut cleared) = (0usize, 0usize, 0usize);
    let mut quiet = 0usize;
    let mut block = [0i16; BLOCK * 2];
    let mut limiter = Limiter::new();
    let mut looked = 0u64;
    // Sound is heard here (not on a Bluetooth speaker, nor held back for one).
    let mut here = AWAY.load(Ordering::SeqCst) == AWAY_NONE;
    // Since when the streams wait for the speaker.
    let mut called: Option<u64> = None;
    loop {
        let mut guard = DEVICE.lock();
        let suspended = SUSPENDED.load(Ordering::SeqCst);
        if let Some(d) = guard.as_mut().filter(|_| !suspended) {
            if d.running() {
                played += d.advanced();
            } else {
                (played, written, cleared) = (0, 0, 0);
                if preparing() {
                    drop(guard);
                    crate::sched::sleep_ms(5);
                    continue;
                }
            }
            if played > written {
                GAPS.fetch_add(1, Ordering::Relaxed);
                written = played + BLOCK;
            }
            while written < played + LEAD {
                let away = AWAY.load(Ordering::SeqCst);
                let waited = if away == AWAY_RESTS { false } else { called.take().is_some() };
                if away == AWAY_RESTS && waiting() {
                    AWAY_CALLED.store(true, Ordering::SeqCst);
                    let now = crate::time::uptime_ms();
                    if now < *called.get_or_insert(now) + AWAY_WAIT_MS {
                        if here {
                            mix(&mut limiter, &mut block);
                            fade(&mut block, false);
                            d.write(written, &block);
                            here = false;
                        } else {
                            d.silence(written, BLOCK);
                        }
                        quiet = 0;
                        written += BLOCK;
                        continue;
                    }
                }
                if away == AWAY_TAKES && waited {
                    // A start for the speaker, as large as the ring's, which went by in silence.
                    for _ in 0..LEAD / BLOCK {
                        mix(&mut limiter, &mut block);
                        send_away(&block);
                    }
                }
                let taking = away == AWAY_TAKES;
                quiet = if mix(&mut limiter, &mut block) { 0 } else { quiet + BLOCK };
                if taking {
                    // (Quiet for long: nothing, so the speaker may rest.)
                    if quiet <= LINGER {
                        send_away(&block);
                    }
                    if here {
                        fade(&mut block, false);
                    } else {
                        block.fill(0);
                    }
                } else if !here {
                    fade(&mut block, true);
                }
                here = !taking;
                d.write(written, &block);
                written += BLOCK;
            }
            // What has been played is cleared, so a late mixer means silence and not
            // the same third of a second again.
            let behind = played.saturating_sub(BLOCK);
            if behind > cleared {
                d.silence(cleared, behind - cleared);
                cleared = behind;
            }
            if !d.running() {
                if let Err(e) = d.start_stream() {
                    crate::println!("sound: {e}");
                    *FAILED.lock() = Some(e);
                    MIX.lock().engine = false;
                    d.shut();
                    *guard = None;
                    drop(guard);
                    remove(|_| true);
                    return;
                }
            }
            let now = crate::time::uptime_ms();
            if now > looked + 300 {
                looked = now;
                if let Some(plugged) = d.check_headphones() {
                    crate::println!("sound: headphones {}", if plugged { "plugged in" } else { "taken out" });
                    if plugged {
                        crate::desktop::levels::headphones_in();
                    }
                }
            }
            if quiet > LINGER {
                let mut m = MIX.lock();
                if m.voices.iter().all(|v| v.done() || v.resting()) {
                    m.engine = false;
                    drop(m);
                    d.stop_stream();
                    drop(guard);
                    remove(Voice::done);
                    rest();
                    return;
                }
            }
        }
        let lost = guard.is_none();
        drop(guard);
        if lost {
            // It didn't come back after sleep: nothing will play any more.
            MIX.lock().engine = false;
            remove(|_| true);
            return;
        }
        remove(Voice::done);
        // Streams with nothing to play need no hurry.
        crate::sched::sleep_ms(if suspended || quiet > LINGER { 40 } else { 10 });
    }
}

/// Switch the sound chip off, unless something plays again within [`IDLE_MS`].
fn rest() {
    let mine = NEXT_ID.load(Ordering::Relaxed);
    crate::sched::sleep_ms(IDLE_MS);
    let mut guard = DEVICE.lock();
    // A newer stream's mixer thread or microphone does this in its turn.
    if NEXT_ID.load(Ordering::Relaxed) == mine
        && MICS.load(Ordering::SeqCst) == 0
        && !MIX.lock().engine
        && !SUSPENDED.load(Ordering::SeqCst)
        && let Some(d) = guard.as_mut().filter(|d| !d.resting)
    {
        d.rest();
    }
}

/// Play the start-up tune beside the start-up animation, on a thread of its own so that a
/// slow sound chip holds nothing up. Late, it still plays from its beginning, but not over
/// a desktop that is already there.
pub fn chime() {
    if CHIME.load(Ordering::Relaxed) == 0 || crate::prefs::QUIET.load(Ordering::Relaxed) || wanted_gain() == 0 {
        return;
    }
    let Some(file) = crate::sysfiles::get(crate::sysfiles::CHIME) else { return };
    crate::sched::spawn_named("Start-up tune", move || {
        let t0 = crate::bootanim::started_ms();
        let r = Wav::parse(file).and_then(|wav| {
            let s = Stream::open("Start-up tune", wav.rate, wav.channels)?;
            let ready = crate::time::uptime_ms();
            crate::sched::sleep_ms((t0 + CHIME_AT_MS).saturating_sub(ready));
            if crate::bootanim::over() {
                return Err("the sound chip was ready too late".into());
            }
            let from = crate::time::uptime_ms();
            wav.play(s);
            Ok((ready - t0, from - t0))
        });
        match r {
            Ok((ready, from)) => crate::println!("Start-up tune: sound chip ready at {ready} ms, tune from {from} ms"),
            Err(e) => crate::println!("Start-up tune: {e}"),
        }
    });
}

/// When a notification was last heard (uptime).
static NOTIFIED: AtomicU64 = AtomicU64::new(0);
const NOTIFICATION: &str = "Notification";

/// The sound of a notification: one of tunes.rs' TUNES. Not when one was heard a moment
/// ago, so several at once make one sound.
pub fn notify(tune: usize) {
    let now = crate::time::uptime_ms();
    if wanted_gain() == 0 || SUSPENDED.load(Ordering::SeqCst) || crate::power::asleep() {
        return;
    }
    let last = NOTIFIED.load(Ordering::Relaxed);
    if (last != 0 && now < last + 2000) || NOTIFIED.compare_exchange(last, now.max(1), Ordering::Relaxed, Ordering::Relaxed).is_err() {
        return;
    }
    crate::sched::spawn_named("Notification sound", move || {
        let tune = &crate::tunes::TUNES[tune];
        let samples = tune.samples(hda::RATE);
        let r = Stream::open(NOTIFICATION, hda::RATE, 1).map(|s| {
            if s.write_all(&samples) {
                s.finish();
            }
        });
        match r {
            Ok(()) => crate::println!("sound: notification played: {}", tune.key),
            Err(e) => crate::println!("sound: notification: {e}"),
        }
    });
}

/// Somebody is trying the notification sounds: the one playing stops, and the next one is
/// heard at once.
pub fn notify_again() {
    remove(|v| v.name == NOTIFICATION);
    NOTIFIED.store(0, Ordering::Relaxed);
}

/// Before the controller goes to low power: everything stops where it is.
pub fn suspend() {
    crate::desktop::musicapp::pause();
    crate::desktop::videoapp::pause();
    SUSPENDED.store(true, Ordering::SeqCst);
    if let Some(d) = DEVICE.lock().as_mut().filter(|d| !d.resting) {
        d.shut();
    }
}

/// After waking: streams go on where they stopped.
pub fn resume() {
    let mut guard = DEVICE.lock();
    if let Some(d) = guard.as_mut().filter(|d| !d.resting) {
        let back = d.reopen().and_then(|_| if MICS.load(Ordering::SeqCst) > 0 { d.start_mic() } else { Ok(()) });
        if let Err(e) = back {
            crate::println!("sound: after waking: {e}");
            *FAILED.lock() = Some(e);
            *guard = None;
        }
    }
    SUSPENDED.store(false, Ordering::SeqCst);
}

// ---- the `sound` command ----

/// `ms` of a sine wave for each side: its pitch, 0 for none.
fn tone(s: &Stream, ms: usize, hz: [u32; 2]) -> bool {
    let rate = hda::RATE as usize;
    let total = rate * ms / 1000;
    let mut buf: Vec<i16> = Vec::with_capacity(2 * BLOCK);
    let mut phase = [0u32; 2]; // in 1/rate of a turn
    for i in 0..total {
        // 10 ms up and down, so it doesn't click.
        let edge = i.min(total - i).min(rate / 100) as f32 / (rate / 100) as f32;
        for (phase, hz) in phase.iter_mut().zip(hz) {
            buf.push((crate::floats::sin(*phase as f32 / rate as f32 * core::f32::consts::TAU) * edge * 16_000.0) as i16);
            *phase = (*phase + hz) % rate as u32;
        }
        if buf.len() == 2 * BLOCK || i + 1 == total {
            if !s.write_all(&buf) {
                return false;
            }
            buf.clear();
        }
    }
    true
}

/// The samples of a WAV file: 8, 16 or 24-bit PCM, mono or stereo.
struct Wav<'a> {
    rate: u32,
    channels: usize,
    bytes: usize,
    data: &'a [u8],
}

impl Wav<'_> {
    fn parse(file: &[u8]) -> Result<Wav<'_>, String> {
        if file.get(..4) != Some(b"RIFF") || file.get(8..12) != Some(b"WAVE") {
            return Err("not a WAV file".into());
        }
        let le16 = |b: &[u8], i: usize| u16::from_le_bytes([b[i], b[i + 1]]);
        let mut format = None;
        let mut rest = &file[12..];
        while rest.len() >= 8 {
            let size = u32::from_le_bytes([rest[4], rest[5], rest[6], rest[7]]) as usize;
            let body = &rest[8..rest.len().min(8usize.saturating_add(size))];
            match &rest[..4] {
                b"fmt " if body.len() >= 16 => {
                    // 0xFFFE: the "extensible" header, whose real kind follows at 24.
                    let kind = if le16(body, 0) == 0xFFFE && body.len() >= 26 { le16(body, 24) } else { le16(body, 0) };
                    let rate = u32::from_le_bytes([body[4], body[5], body[6], body[7]]);
                    format = Some((kind, le16(body, 2) as usize, rate, le16(body, 14)));
                }
                b"data" => {
                    let (kind, channels, rate, bits) = format.ok_or("the WAV file has no format")?;
                    if kind != 1 || !matches!(bits, 8 | 16 | 24) || !(1..=2).contains(&channels) {
                        return Err(format!("this kind of WAV isn't supported (kind {kind}, {bits} bits, {channels} channels)"));
                    }
                    return Ok(Wav { rate, channels, bytes: bits as usize / 8, data: body });
                }
                _ => {}
            }
            // Chunks start at even places.
            rest = rest.get(8usize.saturating_add(size).saturating_add(size & 1)..).unwrap_or(&[]);
        }
        Err("the WAV file has no sound in it".into())
    }

    fn sample(&self, b: &[u8]) -> i16 {
        match self.bytes {
            1 => (b[0] as i16 - 128) << 8,
            n => i16::from_le_bytes([b[n - 2], b[n - 1]]),
        }
    }

    /// Play all of it on `s`, waiting for room. False: stopped by `sound stop`.
    fn play(&self, s: Stream) -> bool {
        let mut buf: Vec<i16> = Vec::with_capacity(4096);
        for part in self.data.chunks(4096 * self.bytes) {
            buf.clear();
            buf.extend(part.chunks_exact(self.bytes).map(|b| self.sample(b)));
            if !s.write_all(&buf) {
                return false;
            }
        }
        s.finish();
        true
    }
}

/// Record for `ms`, or until Ctrl+C. `sound stop` doesn't end it; it is short.
/// `ms` of sound from the microphone, and how it went: how long that took, and what was lost.
fn record(ms: u64) -> Result<(Vec<[i16; 2]>, String), String> {
    let mut mic = Mic::open("Terminal")?;
    let want = ms as usize * hda::RATE as usize / 1000;
    let mut out = Vec::with_capacity(want + 4096);
    let start = crate::time::uptime_ms();
    // The sound is counted, not the time: some came while the microphone was being opened,
    // and on a busy machine this thread can wake late. (A silent chip must still end.)
    while out.len() < want && crate::time::uptime_ms() < start + ms * 3 / 2 + 1000 {
        crate::sched::sleep_ms(50);
        mic.read(&mut out);
        if crate::term::interrupted() {
            return Err("stopped".into());
        }
    }
    let took = crate::time::uptime_ms() - mic.since;
    out.truncate(want);
    let of = |v: u64| format!("{}.{:02} s", v / 1000, v % 1000 / 10);
    let said = format!("{} of sound in {}, {} lost", of(out.len() as u64 * 1000 / hda::RATE as u64), of(took), of(mic.lost as u64 * 1000 / hda::RATE as u64));
    Ok((out, said))
}

/// The loudest sample and the average level (RMS) of each side, in percent of full.
fn levels(sound: &[[i16; 2]]) -> String {
    let side = |c: usize| {
        let peak = sound.iter().map(|f| f[c].unsigned_abs() as u64).max().unwrap_or(0);
        let power = sound.iter().map(|f| (f[c] as i64 * f[c] as i64) as u64).sum::<u64>() / sound.len().max(1) as u64;
        let tenths = |v: u64| format!("{}.{}%", v * 1000 / 32768 / 10, v * 1000 / 32768 % 10);
        format!("loudest {}, average {}", tenths(peak), tenths(power.isqrt()))
    };
    format!("left {}; right {}", side(0), side(1))
}

/// `sound mic [SECONDS]`: record, then play it back. `sound record FILE.WAV [SECONDS]`: keep it.
fn try_mic(file: Option<&str>, seconds: u32) -> Result<String, String> {
    crate::println!("listening for {seconds} s...");
    let (sound, went) = record(seconds as u64 * 1000)?;
    let said = format!("{went}; {}", levels(&sound));
    let Some(file) = file else {
        crate::println!("{said}; playing it back");
        let s = Stream::open("Recording", hda::RATE, 2)?;
        if !s.write_all(sound.as_flattened()) {
            return Ok("stopped".into());
        }
        s.finish();
        return Ok("that was the microphone".into());
    };
    let bytes = (sound.len() * 4) as u32;
    let mut wav: Vec<u8> = Vec::with_capacity(44 + bytes as usize);
    wav.extend(b"RIFF");
    wav.extend((36 + bytes).to_le_bytes());
    wav.extend(b"WAVEfmt \x10\0\0\0\x01\0\x02\0");
    wav.extend(hda::RATE.to_le_bytes());
    wav.extend((hda::RATE * 4).to_le_bytes());
    wav.extend(b"\x04\0\x10\0data");
    wav.extend(bytes.to_le_bytes());
    wav.extend(sound.as_flattened().iter().flat_map(|v| v.to_le_bytes()));
    crate::fat::stick_volume()?.write_path(file, &wav)?;
    Ok(format!("{said}; saved as {file}"))
}

fn play_file(path: &str) -> Result<String, String> {
    let volume = crate::fat::stick_volume()?;
    let name = path.replace('\\', "/");
    let (_, entry) = volume.lookup(name.trim_start_matches('/'))?;
    let entry = entry.filter(|e| !e.is_dir).ok_or("no such file")?;
    // Read in one go (the players will stream): only what leaves the kernel's memory room.
    if entry.size as u64 > crate::memory::heap::HEAP_SIZE.saturating_sub(crate::memory::heap::used()) / 3 {
        return Err("too big to load".into());
    }
    let file = volume.read_file(&entry.entry())?;
    let wav = Wav::parse(&file)?;
    let s = Stream::open("WAV file", wav.rate, wav.channels)?;
    if !wav.play(s) {
        return Ok("stopped".into());
    }
    let ms = wav.data.len() as u64 * 1000 / (wav.bytes * wav.channels) as u64 / wav.rate as u64;
    Ok(format!("played {name}: {}.{} s, {} Hz, {}", ms / 1000, ms % 1000 / 100, wav.rate, if wav.channels == 2 { "stereo" } else { "mono" }))
}

/// The sound chip, for Settings.
pub struct Chip {
    pub name: String,
    pub headphones: bool,
    pub microphone: bool,
}

/// None: not started yet, or not working (`problem`).
pub fn chip() -> Option<Chip> {
    let (name, headphones, microphone) = DEVICE.lock().as_ref()?.about();
    Some(Chip { name, headphones, microphone })
}

pub fn problem() -> Option<String> {
    FAILED.lock().clone()
}

/// One word or two for the hardware list. "ready" also before the first sound, which
/// starts the chip.
pub fn health() -> &'static str {
    if DEVICE.lock().is_some() {
        "ready"
    } else if hda::find().is_none() {
        "not found"
    } else if FAILED.lock().is_some() {
        "not working"
    } else {
        "ready"
    }
}

fn status() -> String {
    let mut out = match (DEVICE.lock().as_ref(), FAILED.lock().as_ref()) {
        (Some(d), _) => d.summary(),
        (None, Some(e)) => format!("not working: {e}"),
        (None, None) => match hda::find() {
            Some(d) => format!("controller {:04x}:{:04x}, starts with the first sound", d.vendor, d.device),
            None => "no sound controller on this machine".into(),
        },
    };
    out += &format!(
        "\nvolume {}{}{}, microphone level {}{}, start-up tune {}, gaps {}",
        volume(),
        if MUTED.load(Ordering::Relaxed) != 0 { " (muted)" } else { "" },
        if loudest() > 100 { " of 200 (booster on)" } else { "" },
        MIC_LEVEL.load(Ordering::Relaxed),
        if MICS.load(Ordering::Relaxed) > 0 { " (listening)" } else { "" },
        if CHIME.load(Ordering::Relaxed) != 0 { "on" } else { "off" },
        GAPS.load(Ordering::Relaxed)
    );
    match AWAY.load(Ordering::SeqCst) {
        AWAY_NONE => {}
        a => out += &format!("\nsound goes to the Bluetooth speaker ({}), {} ms lost", if a == AWAY_TAKES { "playing" } else { "resting" }, AWAY_LOST.load(Ordering::Relaxed) * 1000 / hda::RATE as u64),
    }
    for v in MIX.lock().voices.iter() {
        out += &format!("\n  {}: {} ({} Hz, {} ch)", if v.paused { "paused" } else { "playing" }, v.name, v.rate, v.channels);
    }
    out
}

fn number(t: Option<&str>) -> Option<u32> {
    let t = t?;
    match t.strip_prefix("0x") {
        Some(h) => u32::from_str_radix(h, 16).ok(),
        None => t.parse().ok(),
    }
}

/// Shell: sound [test | tone HZ [MS] | play FILE | stop | volume N | booster on | off | mute | unmute |
/// mic [SECONDS] | mic level N | record FILE [SECONDS] | chime [on | off] | chip | verb NODE VERB VALUE].
pub fn command(rest: &str) {
    let mut words = rest.split_whitespace();
    let r: Result<String, String> = match words.next() {
        None => Ok(status()),
        Some("test") => Stream::open("Sound test", hda::RATE, 2).map(|s| {
            // Left, right, then both. Those two differ, so a silent side can be heard: one
            // and the same note from two speakers seems to come from the nearer one.
            let played = tone(&s, 600, [440, 0]) && tone(&s, 600, [0, 554]) && tone(&s, 1500, [440, 659]);
            if played {
                s.finish();
            }
            String::from(if played { "sound test: left, right, then a low note left and a high one right together" } else { "stopped" })
        }),
        Some("tone") => match number(words.next()) {
            Some(hz @ 20..=20_000) => {
                let ms = number(words.next()).unwrap_or(1000).min(60_000);
                Stream::open("Tone", hda::RATE, 2).map(|s| {
                    if !tone(&s, ms as usize, [hz, hz]) {
                        return "stopped".into();
                    }
                    s.finish();
                    format!("tone: {hz} Hz for {ms} ms")
                })
            }
            _ => Err("sound tone HZ [MS], 20 to 20000 Hz".into()),
        },
        Some("play") => play_file(rest.trim_start().strip_prefix("play").unwrap_or("").trim()),
        Some("stop") => Ok(format!("stopped {}", remove(|_| true))),
        Some("volume") => match number(words.next()) {
            Some(v) if v <= loudest() as u32 => {
                crate::prefs::set(&VOLUME, v as u8);
                Ok(format!("volume {v}"))
            }
            _ => Err(format!("sound volume 0-{}", loudest())),
        },
        Some("booster") => match words.next() {
            Some(m @ ("on" | "off")) => {
                boost(m == "on");
                Ok(format!("volume booster {m}, volume {}", volume()))
            }
            _ => Err("sound booster on | off".into()),
        },
        // As the volume buttons do it, with the slider on screen.
        Some(m @ ("up" | "down")) => {
            crate::desktop::levels::volume_step(m == "up");
            Ok(format!("volume {}", volume()))
        }
        Some("toggle") => {
            crate::desktop::levels::toggle_mute();
            Ok(format!("sound {}muted", if MUTED.load(Ordering::Relaxed) != 0 { "" } else { "un" }))
        }
        Some(m @ ("mute" | "unmute")) => {
            crate::prefs::set(&MUTED, (m == "mute") as u8);
            Ok(format!("sound {m}d"))
        }
        Some("mic") => match (words.next(), words.next()) {
            (Some("level"), v) => match number(v) {
                Some(v @ 0..=100) => {
                    crate::prefs::set(&MIC_LEVEL, v as u8);
                    Ok(format!("microphone level {v}"))
                }
                _ => Err("sound mic level 0-100".into()),
            },
            (t, _) => match t.map_or(Some(3), |t| number(Some(t))) {
                Some(s @ 1..=30) => try_mic(None, s),
                _ => Err("sound mic [SECONDS], 1 to 30".into()),
            },
        },
        Some("record") => match (words.next(), words.next().map_or(Some(5), |t| number(Some(t)))) {
            (Some(file), Some(s @ 1..=60)) => try_mic(Some(file), s),
            _ => Err("sound record FILE.WAV [SECONDS], up to 60".into()),
        },
        Some("chime") => match words.next() {
            Some(c @ ("on" | "off")) => {
                crate::prefs::set(&CHIME, (c == "on") as u8);
                Ok(format!("start-up tune {c}"))
            }
            None => match crate::sysfiles::get(crate::sysfiles::CHIME) {
                Some(f) => Wav::parse(f).and_then(|w| Stream::open("Start-up tune", w.rate, w.channels).map(|s| w.play(s))).map(|_| "played the start-up tune".into()),
                None => Err("CHIME.WAV is missing".into()),
            },
            _ => Err("sound chime [on | off]".into()),
        },
        Some("chip") => start_device().map(|_| DEVICE.lock().as_ref().map(|d| d.report().join("\n")).unwrap_or_default()),
        Some("verb") => match (number(words.next()), number(words.next()), number(words.next())) {
            (Some(nid @ 0..=0x7F), Some(verb), Some(value)) => start_device().and_then(|_| {
                let answer = DEVICE.lock().as_mut().and_then(|d| d.raw_verb(nid as u8, verb, value));
                answer.map(|a| format!("{a:#010x}")).ok_or_else(|| "no answer".into())
            }),
            _ => Err("sound verb NODE VERB VALUE (0x for hexadecimal)".into()),
        },
        Some(_) => Err("sound [test | tone HZ [MS] | play FILE.WAV | stop | volume N | up | down | toggle | mute | unmute | mic [SECONDS] | mic level N | record FILE.WAV [SECONDS] | chime [on | off] | chip | verb NODE VERB VALUE]".into()),
    };
    match r {
        Ok(t) => crate::println!("{t}"),
        Err(e) => crate::println!("sound: {e}"),
    }
}

// The ring must hold more than what is kept ahead.
const _: () = assert!(LEAD + 2 * BLOCK < RING_FRAMES);
