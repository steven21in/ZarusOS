//! How things go between Settings and the kernel: as bytes, one after another, everything
//! that has a length with its length in front. Shared by both, like codes.rs and facts.rs,
//! which are built from the same source at the same time.

use crate::framebuffer::Color;
use alloc::collections::VecDeque;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering::Relaxed};
use spin::Mutex;

pub trait Put {
    fn put(&self, to: &mut Vec<u8>);
}

pub trait Take<'a>: Sized {
    /// None: the bytes aren't one.
    fn take(from: &mut &'a [u8]) -> Option<Self>;
}

macro_rules! numbers {
    ($($t:ty)*) => {$(
        impl Put for $t {
            fn put(&self, to: &mut Vec<u8>) {
                to.extend(self.to_le_bytes());
            }
        }
        impl Take<'_> for $t {
            fn take(from: &mut &[u8]) -> Option<Self> {
                let (n, rest) = from.split_first_chunk()?;
                *from = rest;
                Some(<$t>::from_le_bytes(*n))
            }
        }
    )*};
}
numbers! { u8 u16 u32 u64 usize i8 i16 i32 i64 f32 }

impl Put for () {
    fn put(&self, _: &mut Vec<u8>) {}
}
impl Take<'_> for () {
    fn take(_: &mut &[u8]) -> Option<Self> {
        Some(())
    }
}

impl Put for bool {
    fn put(&self, to: &mut Vec<u8>) {
        to.push(*self as u8);
    }
}
impl Take<'_> for bool {
    fn take(from: &mut &[u8]) -> Option<Self> {
        Some(u8::take(from)? != 0)
    }
}

impl Put for Color {
    fn put(&self, to: &mut Vec<u8>) {
        to.extend([self.0, self.1, self.2]);
    }
}
impl Take<'_> for Color {
    fn take(from: &mut &[u8]) -> Option<Self> {
        Some(Color(u8::take(from)?, u8::take(from)?, u8::take(from)?))
    }
}

/// The bytes of a text.
pub fn letters<'a>(from: &mut &'a [u8]) -> Option<&'a str> {
    let n = u32::take(from)? as usize;
    let (t, rest) = from.split_at_checked(n)?;
    *from = rest;
    core::str::from_utf8(t).ok()
}

impl Put for str {
    fn put(&self, to: &mut Vec<u8>) {
        (self.len() as u32).put(to);
        to.extend(self.as_bytes());
    }
}
impl Put for String {
    fn put(&self, to: &mut Vec<u8>) {
        self.as_str().put(to);
    }
}
impl Take<'_> for String {
    fn take(from: &mut &[u8]) -> Option<Self> {
        letters(from).map(String::from)
    }
}

impl<T: Put + ?Sized> Put for &T {
    fn put(&self, to: &mut Vec<u8>) {
        (**self).put(to);
    }
}
impl<T: Put> Put for Arc<T> {
    fn put(&self, to: &mut Vec<u8>) {
        (**self).put(to);
    }
}
impl<'a, T: Take<'a>> Take<'a> for Arc<T> {
    fn take(from: &mut &'a [u8]) -> Option<Self> {
        T::take(from).map(Arc::new)
    }
}

impl<T: Put> Put for [T] {
    fn put(&self, to: &mut Vec<u8>) {
        (self.len() as u32).put(to);
        self.iter().for_each(|x| x.put(to));
    }
}
impl<T: Put> Put for Vec<T> {
    fn put(&self, to: &mut Vec<u8>) {
        self.as_slice().put(to);
    }
}
impl<'a, T: Take<'a>> Take<'a> for Vec<T> {
    fn take(from: &mut &'a [u8]) -> Option<Self> {
        let n = u32::take(from)?;
        (0..n).map(|_| T::take(from)).collect()
    }
}
impl<T: Put> Put for VecDeque<T> {
    fn put(&self, to: &mut Vec<u8>) {
        (self.len() as u32).put(to);
        self.iter().for_each(|x| x.put(to));
    }
}
impl<'a, T: Take<'a>> Take<'a> for VecDeque<T> {
    fn take(from: &mut &'a [u8]) -> Option<Self> {
        Vec::take(from).map(VecDeque::from)
    }
}
impl<T: Put, const N: usize> Put for [T; N] {
    fn put(&self, to: &mut Vec<u8>) {
        self.iter().for_each(|x| x.put(to));
    }
}
impl<'a, T: Take<'a>, const N: usize> Take<'a> for [T; N] {
    fn take(from: &mut &'a [u8]) -> Option<Self> {
        (0..N).map(|_| T::take(from)).collect::<Option<Vec<T>>>()?.try_into().ok()
    }
}

impl<T: Put> Put for Option<T> {
    fn put(&self, to: &mut Vec<u8>) {
        self.is_some().put(to);
        self.iter().for_each(|x| x.put(to));
    }
}
impl<'a, T: Take<'a>> Take<'a> for Option<T> {
    fn take(from: &mut &'a [u8]) -> Option<Self> {
        if bool::take(from)? { T::take(from).map(Some) } else { Some(None) }
    }
}
impl<T: Put, E: Put> Put for Result<T, E> {
    fn put(&self, to: &mut Vec<u8>) {
        self.is_ok().put(to);
        match self {
            Ok(x) => x.put(to),
            Err(e) => e.put(to),
        }
    }
}
impl<'a, T: Take<'a>, E: Take<'a>> Take<'a> for Result<T, E> {
    fn take(from: &mut &'a [u8]) -> Option<Self> {
        if bool::take(from)? { T::take(from).map(Ok) } else { E::take(from).map(Err) }
    }
}

macro_rules! groups {
    ($(($($t:ident $k:tt),*))*) => {$(
        impl<$($t: Put),*> Put for ($($t,)*) {
            fn put(&self, to: &mut Vec<u8>) {
                $(self.$k.put(to);)*
            }
        }
        impl<'a, $($t: Take<'a>),*> Take<'a> for ($($t,)*) {
            fn take(from: &mut &'a [u8]) -> Option<Self> {
                Some(($($t::take(from)?,)*))
            }
        }
    )*};
}
groups! { (A 0, B 1) (A 0, B 1, C 2) (A 0, B 1, C 2, D 3) (A 0, B 1, C 2, D 3, E 4) }

/// A setting the pages show: the kernel's is told, the program's follows it.
#[allow(dead_code)]
pub trait Dial: Sync {
    fn tell(&self, to: &mut Vec<u8>);
    fn follow(&self, from: &mut &[u8]) -> Option<()>;
}

macro_rules! dials {
    ($($a:ident $t:ty),*) => {$(
        impl Dial for $a {
            fn tell(&self, to: &mut Vec<u8>) {
                self.load(Relaxed).put(to);
            }
            fn follow(&self, from: &mut &[u8]) -> Option<()> {
                self.store(<$t>::take(from)?, Relaxed);
                Some(())
            }
        }
    )*};
}
dials! { AtomicBool bool, AtomicU8 u8, AtomicU32 u32, AtomicU64 u64 }

impl<T: Dial, const N: usize> Dial for [T; N] {
    fn tell(&self, to: &mut Vec<u8>) {
        self.iter().for_each(|d| d.tell(to));
    }
    fn follow(&self, from: &mut &[u8]) -> Option<()> {
        self.iter().try_for_each(|d| d.follow(from))
    }
}
impl<T: Put + for<'a> Take<'a> + Send> Dial for Mutex<T> {
    fn tell(&self, to: &mut Vec<u8>) {
        self.lock().put(to);
    }
    fn follow(&self, from: &mut &[u8]) -> Option<()> {
        *self.lock() = T::take(from)?;
        Some(())
    }
}
