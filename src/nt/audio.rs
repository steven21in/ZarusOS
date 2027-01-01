//! Sound for Wine programs: the Linux half of Wine's winepulse.drv, played through
//! our own mixer (crate::sound).
//!
//! Wine's mmdevapi (the Windows sound API, WASAPI) loads winepulse.drv first and asks
//! its Linux half for everything: the speakers there are, the formats they take,
//! a stream for each IAudioClient, its buffer and clock. Chromium (Brave) plays all
//! its sound this way, and stops a video at once when no sound device is there.
//!
//! One device, "Speakers", for playback; no microphone yet. Each stream is a mixer
//! voice: what the program releases into its buffer goes into the voice at once, so
//! "padding" (written and not yet heard) is what the voice still holds. Without a sound
//! chip (the emulator, mostly) a stream still runs, at the right pace, silently.
//!
//! The kernel has no floating point (no SSE), so float samples and volumes are turned
//! into whole numbers bit by bit (`fixed`).
//!
//! Structures as in Wine 9.0's dlls/mmdevapi/unixlib.h, 64-bit programs only.

use super::*;
use crate::sound::Stream;
use alloc::collections::BTreeMap;
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use spin::Mutex;

const S_OK: u32 = 0;
const S_FALSE: u32 = 1;
const E_NOTIMPL: u32 = 0x8000_4001;
const E_POINTER: u32 = 0x8000_4003;
const E_FAIL: u32 = 0x8000_4005;
const E_OUTOFMEMORY: u32 = 0x8007_000E;
const E_NOT_SUFFICIENT_BUFFER: u32 = 0x8007_007A;
const ERROR_INVALID_NAME: u32 = 0x8007_007B;
const AUDCLNT_E_DEVICE_INVALIDATED: u32 = 0x8889_0004;
const AUDCLNT_E_NOT_STOPPED: u32 = 0x8889_0005;
const AUDCLNT_E_BUFFER_TOO_LARGE: u32 = 0x8889_0006;
const AUDCLNT_E_OUT_OF_ORDER: u32 = 0x8889_0007;
const AUDCLNT_E_UNSUPPORTED_FORMAT: u32 = 0x8889_0008;
const AUDCLNT_E_INVALID_SIZE: u32 = 0x8889_0009;
const AUDCLNT_E_BUFFER_OPERATION_PENDING: u32 = 0x8889_000B;
const AUDCLNT_E_EXCLUSIVE_MODE_NOT_ALLOWED: u32 = 0x8889_000E;
const AUDCLNT_E_EVENTHANDLE_NOT_EXPECTED: u32 = 0x8889_0011;
const AUDCLNT_E_EVENTHANDLE_NOT_SET: u32 = 0x8889_0014;

const STREAMFLAGS_EVENTCALLBACK: u32 = 0x0004_0000;
const BUFFERFLAGS_SILENT: u32 = 2;
const RENDER: u32 = 0; // eRender
const SHARED: u32 = 0; // AUDCLNT_SHAREMODE_SHARED

/// The device period: 10 ms, in 100 ns units, as on most Windows machines.
const PERIOD: u64 = 100_000;
/// What the mixer gathers before it starts a voice (sound.rs PREPARE_MS), roughly.
const LATENCY: u64 = 3 * PERIOD;

/// KSDATAFORMAT_SUBTYPE_PCM / _IEEE_FLOAT: {0000000X-0000-0010-8000-00aa00389b71}.
const SUBTYPE_TAIL: [u8; 12] = [0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xaa, 0x00, 0x38, 0x9b, 0x71];

#[derive(Clone, Copy, PartialEq)]
enum Sample {
    Pcm16,
    Pcm24,
    Pcm32,
    Float32,
}

struct Format {
    sample: Sample,
    channels: usize,
    rate: u32,
    align: usize,
}

struct Inner {
    /// What the program wrote into its buffer and gave back, in frames, since the start.
    written: u64,
    /// The last position told, which never goes back.
    last_pos: u64,
    /// Frames handed out by get_render_buffer and not given back yet (0: none).
    locked: u32,
    started: bool,
    event: u64,
    /// Each channel's volume, 1.0 = 1 << 16.
    vols: [i64; 8],
    voice: Option<Stream>,
    /// Without a voice: frames not yet "played", and when that was last worked out.
    silent_held: u64,
    silent_at: u64,
}

struct Audio {
    pid: u64,
    fmt: Format,
    flags: u32,
    /// Buffer size in frames, and the program's own memory holding it.
    frames: u32,
    buf: u64,
    quit: AtomicBool,
    inner: Mutex<Inner>,
}

static STREAMS: Mutex<BTreeMap<u64, Arc<Audio>>> = Mutex::new(BTreeMap::new());
static NEXT: AtomicU64 = AtomicU64::new(1);

fn stream(h: u64) -> Option<Arc<Audio>> {
    let pid = crate::user::current_pid();
    STREAMS.lock().get(&h).filter(|s| s.pid == pid).cloned()
}

/// The Linux half's call `code` with its parameter block at `a`.
pub fn unix_call(code: u32, a: u64) -> Option<Status> {
    match code {
        0 | 1 => {} // process_attach, process_detach
        2 => main_loop(a),
        3 => endpoint_ids(a),
        4 => create(a),
        5 => release(a),
        6 => start(a),
        7 => stop(a),
        8 => reset(a),
        9 => timer_loop(a),
        10 => render_buffer(a),
        11 => release_render_buffer(a),
        12 | 13 => {
            // capture buffers: there are no capture streams
            write_u32(a + 8, E_FAIL);
        }
        14 => format_supported(a),
        15 => mix_format(a),
        16 => device_period(a),
        17 => with_stream(a, |s, _| u64::from(s.frames), 4),
        18 => with_stream(a, |_, _| LATENCY, 8),
        19 => with_stream(a, |s, i| u64::from(padding(s, i)), 4),
        20 => with_stream(a, |_, _| 0, 4), // next packet size: capture only
        21 => with_stream(a, |s, _| u64::from(s.fmt.rate) * s.fmt.align as u64, 8),
        22 => position(a),
        23 => volumes(a),
        24 => event_handle(a),
        25 => {
            // test_connect: we are the right driver
            write_u32(a + 8, 3); // Priority_Preferred
        }
        26 => {
            let r = stream(read_u64(a).unwrap_or(0)).map_or(AUDCLNT_E_DEVICE_INVALIDATED, |s| if s.inner.lock().started { S_OK } else { S_FALSE });
            write_u32(a + 8, r);
        }
        27 => prop_value(a),
        _ => return Some(STATUS_NOT_IMPLEMENTED), // MIDI and aux: none
    }
    Some(0)
}

/// main_loop { HANDLE event }: PulseAudio's own loop. Nothing to run; it is "ready".
fn main_loop(a: u64) {
    let event = read_u64(a).unwrap_or(0);
    with_event(event, |s, _| *s = true);
}

/// get_endpoint_ids { flow; struct endpoint *endpoints; size; result; num; default_idx }:
/// each endpoint is two offsets into the same buffer, a UTF-16 name and the device's
/// own name (UTF-8): "Speakers" and "" (PulseAudio's default device).
fn endpoint_ids(a: u64) {
    let flow = read_u32(a).unwrap_or(0);
    let out = read_u64(a + 8).unwrap_or(0);
    let size = read_u32(a + 16).unwrap_or(0) as usize;
    write_u32(a + 28, 0);
    if flow != RENDER {
        write_u32(a + 24, 0);
        write_u32(a + 20, S_OK);
        return;
    }
    let mut b = vec![0u8; 8];
    let name: Vec<u8> = "Speakers".encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect();
    b[0..4].copy_from_slice(&8u32.to_le_bytes());
    b.extend_from_slice(&name);
    let at = b.len() as u32;
    b[4..8].copy_from_slice(&at.to_le_bytes());
    b.extend_from_slice(&[0, 0]); // "" and padding to an even length
    write_u32(a + 24, 1);
    if b.len() > size {
        write_u32(a + 16, b.len() as u32);
        write_u32(a + 20, E_NOT_SUFFICIENT_BUFFER);
    } else {
        let ok = crate::user::write_user(out, &b);
        write_u32(a + 20, if ok { S_OK } else { E_POINTER });
    }
}

/// The format at `p` (WAVEFORMATEX or WAVEFORMATEXTENSIBLE), if we can play it.
fn format(p: u64) -> Option<Format> {
    let h = crate::user::read_user(p, 18)?;
    let tag = u16::from_le_bytes([h[0], h[1]]);
    let channels = u16::from_le_bytes([h[2], h[3]]) as usize;
    let rate = u32::from_le_bytes([h[4], h[5], h[6], h[7]]);
    let align = u16::from_le_bytes([h[12], h[13]]) as usize;
    let bits = u16::from_le_bytes([h[14], h[15]]);
    let kind = match tag {
        1 => 1,
        3 => 3,
        0xFFFE => {
            let x = crate::user::read_user(p + 24, 16)?;
            if x[4..] != SUBTYPE_TAIL || x[1..4] != [0, 0, 0] {
                return None;
            }
            x[0]
        }
        _ => return None,
    };
    let sample = match (kind, bits) {
        (1, 16) => Sample::Pcm16,
        (1, 24) => Sample::Pcm24,
        (1, 32) => Sample::Pcm32,
        (3, 32) => Sample::Float32,
        _ => return None,
    };
    let size = match sample {
        Sample::Pcm16 => 2,
        Sample::Pcm24 => 3,
        _ => 4,
    };
    if !(1..=8).contains(&channels) || !(8_000..=192_000).contains(&rate) || align != channels * size {
        return None;
    }
    Some(Format { sample, channels, rate, align })
}

/// What we play best, and what Windows offers by default: 48 kHz stereo float.
fn mix_bytes() -> [u8; 40] {
    let mut b = [0u8; 40];
    b[0..2].copy_from_slice(&0xFFFEu16.to_le_bytes());
    b[2..4].copy_from_slice(&2u16.to_le_bytes());
    b[4..8].copy_from_slice(&48_000u32.to_le_bytes());
    b[8..12].copy_from_slice(&(48_000u32 * 8).to_le_bytes());
    b[12..14].copy_from_slice(&8u16.to_le_bytes());
    b[14..16].copy_from_slice(&32u16.to_le_bytes());
    b[16..18].copy_from_slice(&22u16.to_le_bytes());
    b[18..20].copy_from_slice(&32u16.to_le_bytes()); // valid bits
    b[20..24].copy_from_slice(&3u32.to_le_bytes()); // front left and right
    b[24] = 3; // IEEE float
    b[28..40].copy_from_slice(&SUBTYPE_TAIL);
    b
}

/// get_mix_format { device; flow; WAVEFORMATEXTENSIBLE *fmt; result }
fn mix_format(a: u64) {
    let (flow, out) = (read_u32(a + 8).unwrap_or(0), read_u64(a + 16).unwrap_or(0));
    let r = if flow != RENDER {
        E_FAIL
    } else if crate::user::write_user(out, &mix_bytes()) {
        S_OK
    } else {
        E_POINTER
    };
    write_u32(a + 24, r);
}

/// is_format_supported { device; flow; share; fmt_in; WAVEFORMATEXTENSIBLE *fmt_out; result }
fn format_supported(a: u64) {
    let (flow, share) = (read_u32(a + 8).unwrap_or(0), read_u32(a + 12).unwrap_or(0));
    let (fin, fout) = (read_u64(a + 16).unwrap_or(0), read_u64(a + 24).unwrap_or(0));
    let r = if fin == 0 {
        E_POINTER
    } else if flow != RENDER || share != SHARED {
        AUDCLNT_E_UNSUPPORTED_FORMAT
    } else if format(fin).is_some() {
        S_OK
    } else if fout != 0 && crate::user::write_user(fout, &mix_bytes()) {
        S_FALSE
    } else {
        AUDCLNT_E_UNSUPPORTED_FORMAT
    };
    write_u32(a + 32, r);
}

/// get_device_period { device; flow; result; REFERENCE_TIME *def; *min }
fn device_period(a: u64) {
    let (def, min) = (read_u64(a + 16).unwrap_or(0), read_u64(a + 24).unwrap_or(0));
    if def == 0 && min == 0 {
        write_u32(a + 12, E_POINTER);
        return;
    }
    for p in [def, min] {
        if p != 0 {
            write_u64(p, PERIOD);
        }
    }
    write_u32(a + 12, S_OK);
}

/// create_stream { name; device; flow; share; flags; duration; period; fmt; result;
/// UINT32 *channel_count; stream_handle *stream }
fn create(a: u64) {
    let (flow, share, flags) = (read_u32(a + 16).unwrap_or(0), read_u32(a + 20).unwrap_or(0), read_u32(a + 24).unwrap_or(0));
    let duration = read_u64(a + 32).unwrap_or(0);
    let (pfmt, pcount, pstream) = (read_u64(a + 48).unwrap_or(0), read_u64(a + 64).unwrap_or(0), read_u64(a + 72).unwrap_or(0));
    let result = a + 56;
    if share != SHARED {
        write_u32(result, AUDCLNT_E_EXCLUSIVE_MODE_NOT_ALLOWED);
        return;
    }
    if flow != RENDER {
        write_u32(result, E_FAIL);
        return;
    }
    let Some(fmt) = format(pfmt) else {
        write_u32(result, AUDCLNT_E_UNSUPPORTED_FORMAT);
        return;
    };
    let duration = duration.max(3 * PERIOD);
    let frames = (duration * u64::from(fmt.rate)).div_ceil(10_000_000) as u32;
    let Some(buf) = vm::alloc_private(u64::from(frames) * fmt.align as u64) else {
        write_u32(result, E_OUTOFMEMORY);
        return;
    };
    // The voice holds the whole buffer, and a little more for rounding.
    let hold = (u64::from(frames) * 1000 / u64::from(fmt.rate)) as usize + 20;
    let voice = Stream::open_long("Windows program", fmt.rate, fmt.channels.min(2), hold).ok();
    if let Some(v) = &voice {
        v.pause(true);
    }
    let channels = fmt.channels as u32;
    let s = Audio {
        pid: crate::user::current_pid(),
        fmt,
        flags,
        frames,
        buf,
        quit: AtomicBool::new(false),
        inner: Mutex::new(Inner { written: 0, last_pos: 0, locked: 0, started: false, event: 0, vols: [1 << 16; 8], voice, silent_held: 0, silent_at: 0 }),
    };
    let h = NEXT.fetch_add(1, Ordering::Relaxed);
    STREAMS.lock().insert(h, Arc::new(s));
    write_u32(pcount, channels);
    write_u64(pstream, h);
    write_u32(result, S_OK);
}

/// release_stream { stream; HANDLE timer_thread; result }
fn release(a: u64) {
    let h = read_u64(a).unwrap_or(0);
    let Some(s) = stream(h) else {
        write_u32(a + 16, AUDCLNT_E_DEVICE_INVALIDATED);
        return;
    };
    s.quit.store(true, Ordering::Relaxed);
    STREAMS.lock().remove(&h);
    // The timer thread sees `quit` within a period and leaves; its handle is ours to close.
    let thread = read_u64(a + 8).unwrap_or(0);
    if thread != 0 {
        with_nt(|p| {
            p.inherit.remove(&thread);
            p.handles.remove(&thread)
        });
    }
    s.inner.lock().voice = None;
    vm::release_private(s.buf);
    write_u32(a + 16, S_OK);
}

/// Frames written and not yet heard.
fn padding(s: &Audio, i: &mut Inner) -> u32 {
    let held = match &i.voice {
        Some(v) => v.left() as u64,
        None => {
            let now = crate::time::uptime_ms();
            if i.started {
                let gone = (now - i.silent_at) * u64::from(s.fmt.rate) / 1000;
                i.silent_held = i.silent_held.saturating_sub(gone);
            }
            i.silent_at = now;
            i.silent_held
        }
    };
    held.min(i.written).min(u64::from(s.frames)) as u32
}

/// The calls { stream; result; T *out }: `f` gives the value, written with `size` bytes.
fn with_stream(a: u64, f: impl FnOnce(&Audio, &mut Inner) -> u64, size: usize) {
    let Some(s) = stream(read_u64(a).unwrap_or(0)) else {
        write_u32(a + 8, AUDCLNT_E_DEVICE_INVALIDATED);
        return;
    };
    let v = f(&s, &mut s.inner.lock());
    let out = read_u64(a + 16).unwrap_or(0);
    let ok = if size == 8 { write_u64(out, v) } else { write_u32(out, v as u32) };
    write_u32(a + 8, if ok { S_OK } else { E_POINTER });
}

fn start(a: u64) {
    let r = match stream(read_u64(a).unwrap_or(0)) {
        None => AUDCLNT_E_DEVICE_INVALIDATED,
        Some(s) => {
            let mut i = s.inner.lock();
            if s.flags & STREAMFLAGS_EVENTCALLBACK != 0 && i.event == 0 {
                AUDCLNT_E_EVENTHANDLE_NOT_SET
            } else if i.started {
                AUDCLNT_E_NOT_STOPPED
            } else {
                padding(&s, &mut i);
                i.started = true;
                if let Some(v) = &i.voice {
                    v.pause(false);
                }
                S_OK
            }
        }
    };
    write_u32(a + 8, r);
}

fn stop(a: u64) {
    let r = match stream(read_u64(a).unwrap_or(0)) {
        None => AUDCLNT_E_DEVICE_INVALIDATED,
        Some(s) => {
            let mut i = s.inner.lock();
            if !i.started {
                S_FALSE
            } else {
                padding(&s, &mut i);
                i.started = false;
                if let Some(v) = &i.voice {
                    v.pause(true);
                }
                S_OK
            }
        }
    };
    write_u32(a + 8, r);
}

fn reset(a: u64) {
    let r = match stream(read_u64(a).unwrap_or(0)) {
        None => AUDCLNT_E_DEVICE_INVALIDATED,
        Some(s) => {
            let mut i = s.inner.lock();
            if i.started {
                AUDCLNT_E_NOT_STOPPED
            } else if i.locked != 0 {
                AUDCLNT_E_BUFFER_OPERATION_PENDING
            } else {
                if let Some(v) = &i.voice {
                    v.empty();
                }
                (i.written, i.last_pos, i.silent_held) = (0, 0, 0);
                S_OK
            }
        }
    };
    write_u32(a + 8, r);
}

/// timer_loop { stream }: the stream's own thread, for its whole life. Each period it
/// tells an event-driven program to write the next piece.
fn timer_loop(a: u64) {
    let Some(s) = stream(read_u64(a).unwrap_or(0)) else { return };
    while !s.quit.load(Ordering::Relaxed) {
        crate::sched::sleep_ms(PERIOD / 10_000);
        crate::user::end_if_killed();
        let event = {
            let i = s.inner.lock();
            if i.started { i.event } else { 0 }
        };
        if event != 0 && !s.quit.load(Ordering::Relaxed) {
            with_event(event, |e, _| *e = true);
        }
    }
}

/// get_render_buffer { stream; frames; result; BYTE **data }: always the buffer's start,
/// since what is given back goes to the mixer straight away.
fn render_buffer(a: u64) {
    let frames = read_u32(a + 8).unwrap_or(0);
    let data = read_u64(a + 16).unwrap_or(0);
    let r = match stream(read_u64(a).unwrap_or(0)) {
        None => AUDCLNT_E_DEVICE_INVALIDATED,
        Some(s) => {
            let mut i = s.inner.lock();
            if i.locked != 0 {
                AUDCLNT_E_OUT_OF_ORDER
            } else if frames == 0 {
                write_u64(data, 0);
                S_OK
            } else if padding(&s, &mut i) as u64 + u64::from(frames) > u64::from(s.frames) {
                AUDCLNT_E_BUFFER_TOO_LARGE
            } else {
                i.locked = frames;
                write_u64(data, s.buf);
                S_OK
            }
        }
    };
    write_u32(a + 12, r);
}

/// release_render_buffer { stream; written_frames; flags; result }
fn release_render_buffer(a: u64) {
    let (n, flags) = (read_u32(a + 8).unwrap_or(0), read_u32(a + 12).unwrap_or(0));
    let r = match stream(read_u64(a).unwrap_or(0)) {
        None => AUDCLNT_E_DEVICE_INVALIDATED,
        Some(s) => {
            let mut i = s.inner.lock();
            let locked = core::mem::take(&mut i.locked);
            if locked == 0 || n == 0 {
                if n != 0 { AUDCLNT_E_OUT_OF_ORDER } else { S_OK }
            } else if n > locked {
                i.locked = locked;
                AUDCLNT_E_INVALID_SIZE
            } else {
                padding(&s, &mut i);
                if i.voice.is_some() {
                    let samples = if flags & BUFFERFLAGS_SILENT != 0 {
                        vec![0i16; n as usize * s.fmt.channels.min(2)]
                    } else {
                        let raw = crate::user::read_user(s.buf, u64::from(n) * s.fmt.align as u64).unwrap_or_default();
                        convert(&s.fmt, &raw, &i.vols)
                    };
                    if let Some(v) = &i.voice {
                        v.write(&samples);
                    }
                } else {
                    i.silent_held += u64::from(n);
                }
                i.written += u64::from(n);
                S_OK
            }
        }
    };
    write_u32(a + 16, r);
}

/// `raw` frames to 16-bit samples for the mixer: mono stays mono, the first two
/// channels of anything larger make the stereo pair.
fn convert(fmt: &Format, raw: &[u8], vols: &[i64; 8]) -> Vec<i16> {
    let out_ch = fmt.channels.min(2);
    let size = fmt.align / fmt.channels;
    let mut out = Vec::with_capacity(raw.len() / fmt.align * out_ch);
    for frame in raw.chunks_exact(fmt.align) {
        for (c, vol) in vols.iter().enumerate().take(out_ch) {
            let b = &frame[c * size..c * size + size];
            // Each sample as a 32-bit whole number first (full scale = 1 << 31).
            let v: i64 = match fmt.sample {
                Sample::Pcm16 => i64::from(i16::from_le_bytes([b[0], b[1]])) << 16,
                Sample::Pcm24 => i64::from(i32::from_le_bytes([0, b[0], b[1], b[2]])),
                Sample::Pcm32 => i64::from(i32::from_le_bytes([b[0], b[1], b[2], b[3]])),
                Sample::Float32 => fixed(u32::from_le_bytes([b[0], b[1], b[2], b[3]]), 31),
            };
            out.push(((v * vol) >> 32).clamp(-32768, 32767) as i16);
        }
    }
    out
}

/// The float with bits `bits` times 2^`frac`, as a whole number (no floating point in
/// the kernel), held within ±2^40.
fn fixed(bits: u32, frac: i32) -> i64 {
    let exp = ((bits >> 23) & 0xFF) as i32;
    if exp == 0 || exp == 0xFF {
        return 0; // zero, tiny, infinite or not a number
    }
    let mant = i64::from((bits & 0x7F_FFFF) | 0x80_0000);
    // value = mant * 2^(exp - 150)
    let shift = exp - 150 + frac;
    let v = if shift >= 0 { mant << shift.min(16) } else if shift > -40 { mant >> -shift } else { 0 };
    if bits >> 31 != 0 { -v } else { v }
}

/// get_position { stream; BOOL device; result; UINT64 *pos; UINT64 *qpctime }: what has
/// been heard, in bytes for a shared stream (frames when `device`), never going back.
fn position(a: u64) {
    let device = read_u32(a + 8).unwrap_or(0) != 0;
    let (ppos, pqpc) = (read_u64(a + 16).unwrap_or(0), read_u64(a + 24).unwrap_or(0));
    let Some(s) = stream(read_u64(a).unwrap_or(0)) else {
        write_u32(a + 12, AUDCLNT_E_DEVICE_INVALIDATED);
        return;
    };
    let mut i = s.inner.lock();
    let pad = padding(&s, &mut i);
    let pos = (i.written - u64::from(pad)).max(i.last_pos);
    i.last_pos = pos;
    drop(i);
    write_u64(ppos, if device { pos } else { pos * s.fmt.align as u64 });
    if pqpc != 0 {
        write_u64(pqpc, crate::time::ticks());
    }
    write_u32(a + 12, S_OK);
}

/// set_volumes { stream; float master; const float *volumes; const float *session }
fn volumes(a: u64) {
    let Some(s) = stream(read_u64(a).unwrap_or(0)) else { return };
    let master = fixed(read_u32(a + 8).unwrap_or(0), 16).clamp(0, 1 << 16);
    let (vols, session) = (read_u64(a + 16).unwrap_or(0), read_u64(a + 24).unwrap_or(0));
    let mut i = s.inner.lock();
    for c in 0..s.fmt.channels.min(8) {
        let v = fixed(read_u32(vols + 4 * c as u64).unwrap_or(0x3F80_0000), 16).clamp(0, 1 << 16);
        let w = fixed(read_u32(session + 4 * c as u64).unwrap_or(0x3F80_0000), 16).clamp(0, 1 << 16);
        i.vols[c] = (master * v >> 16) * w >> 16;
    }
}

/// set_event_handle { stream; HANDLE event; result }
fn event_handle(a: u64) {
    let event = read_u64(a + 8).unwrap_or(0);
    let r = match stream(read_u64(a).unwrap_or(0)) {
        None => AUDCLNT_E_DEVICE_INVALIDATED,
        Some(s) if s.flags & STREAMFLAGS_EVENTCALLBACK == 0 => AUDCLNT_E_EVENTHANDLE_NOT_EXPECTED,
        Some(s) => {
            let mut i = s.inner.lock();
            if i.event != 0 {
                ERROR_INVALID_NAME
            } else {
                i.event = event;
                S_OK
            }
        }
    };
    write_u32(a + 16, r);
}

/// get_prop_value { device; flow; guid; prop; result; PROPVARIANT *value; buffer;
/// unsigned *buffer_size }: the device path, form factor and speaker layout.
fn prop_value(a: u64) {
    const ENDPOINT: [u8; 16] = [0x03, 0xd8, 0xa5, 0x1d, 0x92, 0xd4, 0xdd, 0x4e, 0x8c, 0x23, 0xe0, 0xc0, 0xff, 0xee, 0x7f, 0x0e];
    const PATH: [u8; 16] = [0x53, 0xfa, 0xf8, 0xb3, 0x04, 0x00, 0x8e, 0x43, 0x90, 0x03, 0x51, 0xa4, 0x6e, 0x13, 0x9b, 0xfc];
    let flow = read_u32(a + 8).unwrap_or(0);
    let prop = read_u64(a + 24).unwrap_or(0);
    let (value, buffer, psize) = (read_u64(a + 40).unwrap_or(0), read_u64(a + 48).unwrap_or(0), read_u64(a + 56).unwrap_or(0));
    let result = a + 32;
    let Some(key) = crate::user::read_user(prop, 20) else {
        write_u32(result, E_POINTER);
        return;
    };
    let pid = u32::from_le_bytes([key[16], key[17], key[18], key[19]]);
    if flow != RENDER {
        write_u32(result, E_FAIL);
        return;
    }
    let ui4 = |v: u32| {
        crate::user::write_user(value, &[19, 0, 0, 0, 0, 0, 0, 0]); // VT_UI4
        write_u32(value + 8, v);
        write_u32(result, S_OK);
    };
    if key[..16] == PATH && pid == 2 {
        let path: Vec<u8> = "{1}.ROOT\\MEDIA\\0000".encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect();
        if (read_u32(psize).unwrap_or(0) as usize) < path.len() {
            write_u32(psize, path.len() as u32);
            write_u32(result, E_NOT_SUFFICIENT_BUFFER);
            return;
        }
        crate::user::write_user(buffer, &path);
        crate::user::write_user(value, &[31, 0, 0, 0, 0, 0, 0, 0]); // VT_LPWSTR
        write_u64(value + 8, buffer);
        write_u32(result, S_OK);
    } else if key[..16] == ENDPOINT && pid == 0 {
        ui4(1); // FormFactor: Speakers
    } else if key[..16] == ENDPOINT && pid == 3 {
        ui4(3); // PhysicalSpeakers: front left and right
    } else {
        write_u32(result, E_NOTIMPL);
    }
}
