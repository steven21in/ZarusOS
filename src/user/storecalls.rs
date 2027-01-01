//! System calls for STORE.EXE (apps/store), the window of zStore. Only the program the
//! desktop started for it may use them (src/storeapp.rs).
//!
//!   LzStoreEvent(*event (40 bytes), ms) -> 0/1     LzStorePresent(surface, x|y, w|h)
//!   LzStoreHost(op, a, b, c): the list of apps, the bytes of one on its way, connections
//!     to the places zStore may go (playnet.rs), the clipboard
//!
//! It hands over what it fetched; whether that is any good is decided in src/store.rs.

use super::applink::{self, PIECE, readable, user_text};
use super::playnet;
use super::win32::{Func, arg};
use super::{Frame, read_user, write_user};
use crate::desktop::storeapp::{self, WIN};
use crate::store;
use alloc::string::String;
use alloc::vec::Vec;
use lzapp::store as op;
use spin::Mutex;

/// The largest list, and the largest picture (apps/zlist).
const LIST_MAX: usize = zlist::LIST_MAX as usize;
const SHOT_MAX: usize = zlist::SHOT_MAX as usize;
/// The largest side of an icon.
const ICON_MAX: usize = 512;

/// The answer on its way to it: text, or an icon.
static ANSWER: Mutex<Vec<u8>> = Mutex::new(Vec::new());

/// The program ended: what it was at stops.
pub fn ended() {
    ANSWER.lock().clear();
    store::stop(false);
    playnet::ended(playnet::ZSTORE);
}

/// Keep an answer; 1 for a good one, 0 for an error.
fn told(r: Result<String, String>) -> u64 {
    let (ok, t) = match r {
        Ok(t) => (1, t),
        Err(t) => (0, t),
    };
    *ANSWER.lock() = t.into_bytes();
    ok
}

fn done(r: Result<(), String>) -> u64 {
    told(r.map(|_| String::new()))
}

/// The `n` bytes the program has at `at`, if there are no more than `most`.
fn bytes(at: u64, n: usize, most: usize) -> Option<Vec<u8>> {
    if n > most || !readable(at, n) {
        return None;
    }
    let mut d = Vec::new();
    d.try_reserve_exact(n).ok()?;
    d.resize(n, 0);
    for (k, part) in d.chunks_mut(PIECE).enumerate() {
        applink::piece(at)(k * PIECE, part);
    }
    Some(d)
}

fn store_event(f: &mut Frame) -> u64 {
    WIN.link.event(f)
}

fn store_present(f: &mut Frame) -> u64 {
    applink::present(&WIN, f)
}

fn store_host(f: &mut Frame) -> u64 {
    if !WIN.link.ours() {
        return 0;
    }
    let (what, a, b, c) = (arg(f, 0) as u32, arg(f, 1), arg(f, 2), arg(f, 3));
    let id = || user_text(a, b.min(64));
    match what {
        // The answer kept last, from byte c on; how long it is.
        op::ANSWER => {
            let g = ANSWER.lock();
            let from = (c as usize).min(g.len());
            let part = g[from..].iter().copied().take((b as usize).min(PIECE)).collect::<Vec<_>>();
            drop(g);
            (!part.is_empty() && write_user(a, &part)) as u64 * part.len() as u64
        }
        op::ANSWER_LEN => ANSWER.lock().len() as u64,
        op::APPS => told(Ok(store::report())),
        op::LIST_URL => told(Ok(String::from(store::list_url()))),
        op::OFFER => bytes(a, b as usize, LIST_MAX).map_or(0, |d| done(store::offer(&d))),
        // An app: get ready for it, its next bytes, all of it came, not wanted any more.
        op::BEGIN => told(store::begin(&id())),
        op::PIECE => read_user(a, b.min(PIECE as u64)).is_some_and(|d| store::piece(&d)) as u64,
        op::FINISH => done(store::finish()),
        // (a: 1 the person doesn't want it any more; what came goes too.)
        op::STOP => {
            store::stop(a == 1);
            1
        }
        op::BACK => done(store::back(&id())),
        op::REMOVE => done(store::remove(&id())),
        op::PAGE => told(Ok(storeapp::page())),
        op::OPEN => {
            store::file_of(&id()).map(storeapp::open);
            1
        }
        // The icon of an app, c wide.
        op::ICON => {
            let side = c as usize;
            let px = store::file_of(&id()).filter(|_| (1..=ICON_MAX).contains(&side)).and_then(|k| storeapp::icon(k, side));
            let there = px.is_some();
            *ANSWER.lock() = px.unwrap_or_default().into_iter().flat_map(u32::to_le_bytes).collect();
            there as u64
        }
        op::SHA256 => match bytes(a, b as usize, SHOT_MAX) {
            Some(d) => {
                *ANSWER.lock() = crate::crypto::sha256(&d).to_vec();
                1
            }
            None => 0,
        },
        // The internet: connect to "name:port", how that goes (3: failed), send, take, hang up.
        op::CONNECT => {
            let to = user_text(a, b.min(300));
            if !to.rsplit_once(':').is_some_and(|(host, _)| store::may_reach(host)) {
                return told(Err(String::from("zStore doesn't go there.")));
            }
            playnet::connect(playnet::ZSTORE, &to).unwrap_or_else(|e| told(Err(e)))
        }
        op::LINK => playnet::state(playnet::ZSTORE, a).unwrap_or_else(|e| {
            told(Err(e));
            3
        }),
        op::SEND => read_user(a, b.min(PIECE as u64)).map_or(0, |d| playnet::send(playnet::ZSTORE, c, &d)) as u64,
        op::RECEIVE => {
            let n = (b as usize).min(PIECE);
            if !readable(a, n) {
                return 0;
            }
            let d = playnet::receive(playnet::ZSTORE, c, n);
            (!d.is_empty() && write_user(a, &d)) as u64 * d.len() as u64
        }
        op::HANG_UP => {
            playnet::hang_up(playnet::ZSTORE, a);
            1
        }
        // Seconds since 1970; the time of day as the person reads it.
        op::CLOCK => crate::zones::gmt_now().unwrap_or(0) as u64,
        op::TIME => told(Ok(crate::time::clock().map_or(String::new(), |(h, m)| crate::prefs::time_text(h, m)))),
        op::COPY => {
            crate::clipboard::set_text(&user_text(a, b));
            1
        }
        op::PASTE => told(Ok(match crate::clipboard::get() {
            Some(crate::clipboard::Clip::Text(t)) => t,
            _ => String::new(),
        })),
        op::REPORT => {
            WIN.report(user_text(a, b));
            1
        }
        // Why the program is about to stop.
        op::STOPPED => {
            crate::println!("[zstore] stopped: {}", user_text(a, b.min(500)));
            1
        }
        _ => 0,
    }
}

pub static FUNCS: &[(&str, Func)] = &[("LzStoreEvent", store_event), ("LzStorePresent", store_present), ("LzStoreHost", store_host)];
