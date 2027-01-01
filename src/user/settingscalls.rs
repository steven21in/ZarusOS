//! System calls for SETTINGS.EXE (apps/settings), the window of Settings.
//! Only the program the desktop started for it may use them (src/settings.rs).
//!
//!   LzSettingsEvent(*event (40 bytes), ms) -> 0/1     LzSettingsPresent(surface, x|y, w|h)
//!   LzSettingsHost(op, what, its length, data, its length) -> how long the answer is; its
//!     start is in `data` already, the rest is fetched with op 1. !0: it can't be answered.
//!
//! The program only looks: apps/settings/src/facts.rs lists everything it can ask for, and the
//! answers are made of the same list here. A tap goes to src/settings.rs by its number, which
//! decides whether it may do anything. No fact waits for the desktop (`DESK`), which may be
//! waiting for the program's picture right then.

use super::applink::{self, PIECE};
use super::win32::{Func, arg};
use super::{Frame, read_user, write_user};
use crate::desktop::settings::{self as app, WIN};
use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64};
use lzapp::settings::{FAILED, Op};
use spin::Mutex;
use wire::{Dial, Put, Take};

#[path = "../../apps/settings/src/wire.rs"]
#[allow(dead_code)]
pub(crate) mod wire;

/// Longest question.
const WHAT_MAX: u64 = 1 << 20;

/// Per thread of the program: its last answer.
static ANSWERS: Mutex<BTreeMap<u64, Vec<u8>>> = Mutex::new(BTreeMap::new());

pub fn ended() {
    ANSWERS.lock().clear();
}

impl<'a> Take<'a> for &'a str {
    fn take(from: &mut &'a [u8]) -> Option<Self> {
        wire::letters(from)
    }
}

/// A struct the program knows: these parts of it, one after another.
macro_rules! structs {
    ($s:ident { $($f:ident: $ft:ty),* }) => {
        impl Put for $s {
            fn put(&self, to: &mut Vec<u8>) {
                $(<$ft as Put>::put(&self.$f, to);)*
            }
        }
    };
}

/// A list of plain names: its place in it.
macro_rules! names {
    ($e:ident { $($v:ident),* }) => {
        impl Put for $e {
            fn put(&self, to: &mut Vec<u8>) {
                const NAMES: &[&str] = &[$(stringify!($v)),*];
                let name = match self {
                    $($e::$v => stringify!($v)),*
                };
                to.push(NAMES.iter().position(|n| *n == name).unwrap_or(0) as u8);
            }
        }
        impl Take<'_> for $e {
            fn take(from: &mut &[u8]) -> Option<Self> {
                let k = u8::take(from)? as usize;
                [$($e::$v),*].into_iter().nth(k)
            }
        }
    };
}

macro_rules! parts {
    ($(
        mod $m:ident ($($p:ident)::+) $($also:ident)? {
            $(dials { $($d:ident: $dt:ty),* $(,)? })?
            $(fixed { $($x:ident: $xt:ty),* $(,)? })?
            $(struct $s:ident { $($f:ident: $ft:ty),* $(,)? })*
            $(enum $e:ident { $($v:ident),* $(,)? })*
            $(fn $n:ident($($a:ident: $at:ty),*) -> $r:ty;)*
        }
    )*) => {
        $(
            #[allow(unused_imports, unused_variables)]
            mod $m {
                use super::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Dial, Mutex, Put, String, Take, Vec};
                use $($p)::+::*;
                pub static DIALS: &[&dyn Dial] = &[$($({
                    let d: &'static $dt = &$d;
                    d
                }),*)?];
                $(structs!($s { $($f: $ft),* });)*
                $(names!($e { $($v),* });)*
                /// The answer to a question for `name` of this part.
                #[allow(unreachable_code)] // (a part with nothing to ask)
                pub fn answer(name: &str, from: &mut &[u8], to: &mut Vec<u8>) -> Option<()> {
                    match name {
                        $($(stringify!($x) => {
                            let all: &[$xt] = &$x;
                            all.put(to);
                        })*)?
                        $(stringify!($n) => {
                            $(let $a = <$at as Take>::take(from)?;)*
                            let r: $r = $n($($a),*);
                            r.put(to);
                        })*
                        _ => return None,
                    }
                    Some(())
                }
            }
        )*
        /// The settings the program follows, in its order.
        static DIALS: &[&[&dyn Dial]] = &[$($m::DIALS),*];

        /// "part::name" and what it needs to know.
        fn fact(from: &mut &[u8]) -> Option<Vec<u8>> {
            let (part, name) = wire::letters(from)?.split_once("::")?;
            let mut to = Vec::new();
            match part {
                $(stringify!($m) => $m::answer(name, from, &mut to)?,)*
                _ => return None,
            }
            from.is_empty().then_some(to)
        }
    };
}

include!("../../apps/settings/src/facts.rs");

// ---- what isn't a plain list of parts ----

impl Put for crate::avscan::Kind {
    fn put(&self, to: &mut Vec<u8>) {
        use crate::avscan::Kind::*;
        match self {
            Quick => 0u8.put(to),
            Full => 1u8.put(to),
            Folder(f) => (2u8, f).put(to),
        }
    }
}

impl Put for crate::avscan::Ev {
    fn put(&self, to: &mut Vec<u8>) {
        use crate::avscan::Ev::*;
        match self {
            Scan(kind, files, found, ms, stopped) => {
                (0u8, kind, files, found, ms).put(to);
                stopped.put(to);
            }
            Lists(ok, said) => (1u8, ok, said).put(to),
        }
    }
}

impl Put for crate::firewall::AppMode {
    fn put(&self, to: &mut Vec<u8>) {
        use crate::firewall::AppMode::*;
        match self {
            Allow => 0u8.put(to),
            Ask => 1u8.put(to),
            Block => 2u8.put(to),
            Hours(from, until) => (3u8, from, until).put(to),
        }
    }
}

impl Put for crate::firewall::Expiry {
    fn put(&self, to: &mut Vec<u8>) {
        use crate::firewall::Expiry::*;
        match self {
            Never => 0u8.put(to),
            Hour(until) => (1u8, until).put(to),
            Restart => 2u8.put(to),
        }
    }
}

impl Put for crate::ssdinstall::Place {
    fn put(&self, to: &mut Vec<u8>) {
        use crate::ssdinstall::Place::*;
        match self {
            Ours(blocks) => (0u8, blocks).put(to),
            Free(room) => (1u8, room.first, room.last).put(to),
            Small(blocks) => (2u8, blocks).put(to),
            No(why) => (3u8, why).put(to),
        }
    }
}

impl Put for crate::ssdinstall::Stage {
    fn put(&self, to: &mut Vec<u8>) {
        use crate::ssdinstall::Stage::*;
        match self {
            Idle => 0u8.put(to),
            Working(what, far) => (1u8, what, far).put(to),
            Done => 2u8.put(to),
            Failed(why) => (3u8, why).put(to),
            Removed => 4u8.put(to),
        }
    }
}

impl Put for crate::sysupdate::Stage {
    fn put(&self, to: &mut Vec<u8>) {
        use crate::sysupdate::Stage::*;
        match self {
            Idle => 0u8.put(to),
            Looking => 1u8.put(to),
            Downloading(at, all) => (2u8, at, all).put(to),
            Checking(at, all) => (3u8, at, all).put(to),
            Ready => 4u8.put(to),
            Installing => 5u8.put(to),
        }
    }
}

impl Put for crate::sysupdate::Release {
    fn put(&self, to: &mut Vec<u8>) {
        use crate::version::Kind;
        use zlist::system::Kind::*;
        (&self.version, &self.date).put(to);
        let news: Vec<(Kind, &str)> = self.news.iter().map(|(k, t)| (match k { New => Kind::New, Better => Kind::Better, Fixed => Kind::Fixed }, t.as_str())).collect();
        news.put(to);
    }
}

// ---- the calls ----

fn event(f: &mut Frame) -> u64 {
    WIN.link.event(f)
}

fn present(f: &mut Frame) -> u64 {
    applink::present(&WIN, f)
}

/// The bytes at `p` of the program.
fn bytes(p: u64, n: u64) -> Option<Vec<u8>> {
    if n > WHAT_MAX {
        return None;
    }
    if n == 0 { Some(Vec::new()) } else { read_user(p, n) }
}

fn host(f: &mut Frame) -> u64 {
    if !WIN.link.ours() {
        return FAILED;
    }
    let me = crate::sched::current_id();
    let (data, room) = (arg(f, 3), arg(f, 4) as usize);
    let Some(op) = Op::of(arg(f, 0) as u32) else { return FAILED };
    let Some(what) = bytes(arg(f, 1), arg(f, 2)) else { return FAILED };
    let from = &mut &what[..];
    let give = |b: &[u8]| b.is_empty() || write_user(data, b);
    if op == Op::Answer {
        // The last answer from a byte on.
        let mut all = ANSWERS.lock();
        let (Some(a), Some(start)) = (all.get(&me), u64::take(from)) else { return 0 };
        let start = (start as usize).min(a.len());
        let end = start + room.min(PIECE).min(a.len() - start);
        let ok = give(&a[start..end]);
        if end == a.len() {
            all.remove(&me);
        }
        return if ok { (end - start) as u64 } else { 0 };
    }
    let done = |r: Option<()>| r.map(|()| Vec::new());
    let r = match op {
        Op::Answer => None,
        Op::Dials => {
            let mut to = Vec::new();
            DIALS.iter().copied().flatten().for_each(|d| d.tell(&mut to));
            Some(to)
        }
        Op::Fact => fact(from),
        Op::Tap => done(<(u8, u16)>::take(from).map(|(kind, code)| app::tapped(kind, code))),
        Op::Slide => done(<((u8, u8, bool), i32, u32, u32)>::take(from).map(|((kind, k, lift), x, w, h)| app::slid(kind, k, lift, x, w, h))),
        Op::Rows => done(u8::take(from).and_then(|which| app::rows(which, from))),
        Op::Info => None,
        Op::Report => done(String::take(from).map(|t| WIN.report(t))),
        Op::Log => done(wire::letters(from).map(|t| crate::println!("[settings] {}", t.chars().take(500).collect::<String>()))),
    };
    let Some(answer) = r else { return FAILED };
    let n = answer.len();
    if !give(&answer[..n.min(room)]) {
        return FAILED;
    }
    if n > room {
        ANSWERS.lock().insert(me, answer);
    }
    n as u64
}

pub static FUNCS: &[(&str, Func)] = &[("LzSettingsEvent", event), ("LzSettingsPresent", present), ("LzSettingsHost", host)];
