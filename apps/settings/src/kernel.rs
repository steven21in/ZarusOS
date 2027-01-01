//! The parts of the kernel that the pages name: calls and copies made from facts.rs, and what
//! little is the same here as there.

use crate::host::{self, Blank, Fixed, fact};
use crate::wire::{Dial, Put, Take};
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64};
use spin::Mutex;

/// `Put` and `Take` for a list of plain names: its place in the list.
macro_rules! names {
    ($e:ident { $($v:ident),* }) => {
        #[derive(Clone, Copy, PartialEq, Eq, Debug)]
        pub enum $e { $($v),* }
        impl $e {
            #[allow(dead_code)]
            pub const ALL: &'static [$e] = &[$($e::$v),*];
        }
        impl Put for $e {
            fn put(&self, to: &mut Vec<u8>) {
                to.push(*self as u8);
            }
        }
        impl Take<'_> for $e {
            fn take(from: &mut &[u8]) -> Option<Self> {
                $e::ALL.get(u8::take(from)? as usize).copied()
            }
        }
    };
}

macro_rules! structs {
    ($s:ident { $($f:ident: $t:ty),* }) => {
        #[derive(Clone)]
        #[allow(dead_code)]
        pub struct $s { $(pub $f: $t),* }
        impl Take<'_> for $s {
            fn take(from: &mut &[u8]) -> Option<Self> {
                Some($s { $($f: Take::take(from)?),* })
            }
        }
    };
}

macro_rules! by_hand {
    ($m:ident also) => {
        #[allow(unused_imports)]
        pub use crate::also::$m::*;
    };
    ($m:ident) => {};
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
            #[allow(unused_imports)]
            pub mod $m {
                use super::*;
                by_hand!($m $($also)?);
                $($(pub static $d: $dt = <$dt as Blank>::BLANK;)*)?
                $($(pub static $x: Fixed<$xt> = Fixed::new(concat!(stringify!($m), "::", stringify!($x)));)*)?
                $(structs!($s { $($f: $ft),* });)*
                $(names!($e { $($v),* });)*
                $(
                    #[allow(dead_code)]
                    pub fn $n($($a: $at),*) -> $r {
                        fact(concat!(stringify!($m), "::", stringify!($n)), |_to| {
                            $($a.put(_to);)*
                        })
                    }
                )*
            }
        )*
        /// The settings that follow the kernel's.
        static DIALS: &[&dyn Dial] = &[$($($(&$m::$d,)*)?)*];
    };
}

include!("facts.rs");

/// Every setting as the kernel has it now.
pub fn follow() {
    host::follow(DIALS);
}
