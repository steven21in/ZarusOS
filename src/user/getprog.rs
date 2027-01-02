//! UPDATER.EXE (apps/updater), the kernel's way to fetch files over the internet: it speaks
//! HTTP and TLS, in a program of its own (helper.rs). What comes goes to sysupdate.rs, which
//! believes none of it before it has checked it.
//!
//!   LzGet(op, a, b, c): connections to the places new versions come from (playnet.rs), the
//!     time for certificates, and the bytes of the file as they come
//!
//! It goes through the firewall as "Software Update".

use super::applink::{PIECE, readable, user_text};
use super::helper::{Answer, Def, Helper};
use super::playnet::{self, UPDATES};
use super::win32::{Func, arg};
use super::{Frame, read_user, write_user};
use crate::sysfiles;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use spin::Mutex;

/// (`job_ms` is how long nothing may come: every piece starts it again.)
pub static GET: Helper = Helper::new(Def { file: sysfiles::UPDATER, word: "updater", tag: "[update]", idle_ms: 20_000, busy: || false, job_ms: 60_000, per_second: 1 << 20, source: |_| None });

const FETCH: u64 = 1;
/// Why the last call said no.
static WHY: Mutex<String> = Mutex::new(String::new());

// Keep in step with apps/updater/src/main.rs.
mod op {
    pub const ANSWER: u32 = 0;
    pub const CONNECT: u32 = 1;
    pub const LINK: u32 = 2;
    pub const SEND: u32 = 3;
    pub const RECEIVE: u32 = 4;
    pub const HANG_UP: u32 = 5;
    pub const CLOCK: u32 = 6;
    pub const PIECE: u32 = 7;
}

/// Fetch `len` bytes from `from` on of what is at `url` (`len` 0: all of it). They go to
/// `sysupdate::piece` while this waits.
pub fn fetch(url: &str, from: u64, len: u64) -> Result<(), String> {
    let r = match GET.ask(FETCH, format!("{url} {from} {len}").as_bytes()) {
        Answer::Found(b) => match b.split_first() {
            Some((0, _)) => Ok(()),
            Some((_, why)) => Err(String::from_utf8_lossy(why).chars().filter(|c| !c.is_control()).take(200).collect()),
            None => Err(String::from("The download stopped.")),
        },
        Answer::Broke => Err(String::from("The download stopped.")),
        Answer::Missing => Err(format!("\\ZARUS\\{} is missing.", sysfiles::NAMES[sysfiles::UPDATER])),
    };
    playnet::ended(UPDATES);
    r
}

fn no(why: String) -> u64 {
    *WHY.lock() = why;
    0
}

fn get(f: &mut Frame) -> u64 {
    if !GET.calls() {
        return 0;
    }
    let (what, a, b, c) = (arg(f, 0) as u32, arg(f, 1), arg(f, 2), arg(f, 3));
    match what {
        op::ANSWER => {
            let t: Vec<u8> = WHY.lock().bytes().take(b.min(PIECE as u64) as usize).collect();
            (!t.is_empty() && write_user(a, &t)) as u64 * t.len() as u64
        }
        op::CONNECT => {
            let to = user_text(a, b.min(300));
            if !to.rsplit_once(':').is_some_and(|(host, _)| crate::sysupdate::may_reach(host)) {
                return no(String::from("Updates don't come from there."));
            }
            playnet::connect(UPDATES, &to).unwrap_or_else(no)
        }
        op::LINK => playnet::state(UPDATES, a).unwrap_or_else(|e| {
            no(e);
            3
        }),
        op::SEND => read_user(a, b.min(PIECE as u64)).map_or(0, |d| playnet::send(UPDATES, c, &d)) as u64,
        op::RECEIVE => {
            let n = (b as usize).min(PIECE);
            if !readable(a, n) {
                return 0;
            }
            let d = playnet::receive(UPDATES, c, n);
            (!d.is_empty() && write_user(a, &d)) as u64 * d.len() as u64
        }
        op::HANG_UP => {
            playnet::hang_up(UPDATES, a);
            1
        }
        op::CLOCK => crate::zones::gmt_now().unwrap_or(0) as u64,
        op::PIECE => {
            GET.alive();
            let mut at = 0;
            while at < b {
                let n = (b - at).min(PIECE as u64);
                let r = read_user(a + at, n).ok_or_else(String::new).and_then(|d| crate::sysupdate::piece(&d));
                if let Err(e) = r {
                    return no(e);
                }
                at += n;
            }
            1
        }
        _ => 0,
    }
}

pub static FUNCS: &[(&str, Func)] = &[("LzGet", get)];
