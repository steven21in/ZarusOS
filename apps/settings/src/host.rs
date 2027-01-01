//! What Settings asks of the kernel (src/user/settingscalls.rs): facts for the pages, and what
//! was tapped.

use crate::wire::{Dial, Put, Take, letters};
use alloc::collections::BTreeSet;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::ops::Deref;
use core::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};
use lzapp::PIECE;
use lzapp::calls::*;
pub use lzapp::event::*;
pub use lzapp::settings::{FAILED, Op};
use spin::{Mutex, Once};

pub fn event(ms: u32) -> Option<Event> {
    let mut e = Event::default();
    // SAFETY: the kernel fills one event.
    (unsafe { LzSettingsEvent(&mut e, ms) } != 0).then_some(e)
}

/// The surface the window is drawn on (main.rs).
pub static SURFACE: AtomicU64 = AtomicU64::new(0);

pub fn present(x: usize, y: usize, w: usize, h: usize) {
    // SAFETY: the kernel checks the numbers against the surface.
    unsafe { LzSettingsPresent(SURFACE.load(Ordering::Relaxed), x as u64 | (y as u64) << 32, w as u64 | (h as u64) << 32) };
}

/// Most answers fit in here, and come with the call itself.
const ROOM: usize = 4096;

/// Do `op` with `what`; its answer.
pub fn ask(op: Op, what: &[u8]) -> Option<Vec<u8>> {
    let mut v = vec![0u8; ROOM];
    // SAFETY: the kernel checks every address it is given.
    let n = unsafe { LzSettingsHost(op as u32, what.as_ptr(), what.len() as u64, v.as_mut_ptr(), ROOM as u64) };
    if n == FAILED {
        return None;
    }
    let n = n as usize;
    v.resize(n, 0);
    let mut at = ROOM;
    while at < n {
        let end = (at + PIECE).min(n);
        let from = (at as u64).to_le_bytes();
        // SAFETY: as above.
        let got = unsafe { LzSettingsHost(Op::Answer as u32, from.as_ptr(), 8, v[at..end].as_mut_ptr(), (end - at) as u64) } as usize;
        if got == 0 || got > end - at {
            return None;
        }
        at += got;
    }
    Some(v)
}

/// `ask` where there is no answer.
pub fn tell(op: Op, what: impl Put) {
    let mut v = Vec::new();
    what.put(&mut v);
    // SAFETY: the kernel only reads them.
    unsafe { LzSettingsHost(op as u32, v.as_ptr(), v.len() as u64, core::ptr::null_mut(), 0) };
}

/// The answer to `ask` as what it is.
pub fn get<T: for<'a> Take<'a>>(op: Op, what: &[u8]) -> Option<T> {
    let v = ask(op, what)?;
    let mut from = &v[..];
    T::take(&mut from).filter(|_| from.is_empty())
}

/// A fact of facts.rs. (Both sides are built from it: no answer means that the program is no
/// part of this system, or that it is being ended.)
pub fn fact<T: for<'a> Take<'a>>(name: &'static str, what: impl FnOnce(&mut Vec<u8>)) -> T {
    let mut v = Vec::new();
    name.put(&mut v);
    what(&mut v);
    get(Op::Fact, &v).unwrap_or_else(|| panic!("no answer to {name}"))
}

/// Every setting the pages show, as it is now (kernel.rs `DIALS`).
pub fn follow(dials: &[&dyn Dial]) {
    let Some(v) = ask(Op::Dials, &[]) else { return };
    let mut from = &v[..];
    if dials.iter().try_for_each(|d| d.follow(&mut from)).is_none() || !from.is_empty() {
        panic!("the settings don't fit");
    }
}

/// Texts that are constants in the kernel are here too: each one once, for good.
impl Take<'_> for &'static str {
    fn take(from: &mut &[u8]) -> Option<Self> {
        static KNOWN: Mutex<BTreeSet<&'static str>> = Mutex::new(BTreeSet::new());
        let t = letters(from)?;
        let mut known = KNOWN.lock();
        Some(known.get(t).copied().unwrap_or_else(|| {
            let k: &'static str = alloc::boxed::Box::leak(String::from(t).into_boxed_str());
            known.insert(k);
            k
        }))
    }
}

/// A list that never changes, asked for once.
pub struct Fixed<T: 'static> {
    name: &'static str,
    list: Once<Vec<T>>,
}

impl<T> Fixed<T> {
    pub const fn new(name: &'static str) -> Fixed<T> {
        Fixed { name, list: Once::new() }
    }
}

impl<T: for<'a> Take<'a>> Deref for Fixed<T> {
    type Target = [T];
    fn deref(&self) -> &[T] {
        self.list.call_once(|| fact(self.name, |_| {}))
    }
}

/// What a setting is before the kernel said.
pub trait Blank {
    const BLANK: Self;
}
macro_rules! blank {
    ($($t:ty = $v:expr),*) => { $(impl Blank for $t { const BLANK: Self = $v; })* };
}
blank! { AtomicBool = AtomicBool::new(false), AtomicU8 = AtomicU8::new(0), AtomicU32 = AtomicU32::new(0), AtomicU64 = AtomicU64::new(0), String = String::new() }
impl<T: Blank, const N: usize> Blank for [T; N] {
    const BLANK: Self = [const { T::BLANK }; N];
}
impl<T: Blank> Blank for Mutex<T> {
    const BLANK: Self = Mutex::new(T::BLANK);
}
impl<T> Blank for Option<T> {
    const BLANK: Self = None;
}
