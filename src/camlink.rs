// SPDX-License-Identifier: MIT
//
// Copyright 2026 The Zarus OS authors
//
// Permission is hereby granted, free of charge, to any person obtaining a copy of this software
// and associated documentation files (the "Software"), to deal in the Software without
// restriction, including without limitation the rights to use, copy, modify, merge, publish,
// distribute, sublicense, and/or sell copies of the Software, and to permit persons to whom the
// Software is furnished to do so, subject to the following conditions:
//
// The above copyright notice and this permission notice shall be included in all copies or
// substantial portions of the Software.
//
// THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR IMPLIED, INCLUDING
// BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND
// NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM,
// DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
// OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.

//! What the system (src/user/camprog.rs) and a camera driver, a program of its own, say to
//! each other. Nothing here is about one kind of chip, so another driver can take the
//! place of the one there is (apps/camdrv). Both sides use this file; its licence allows
//! that whatever theirs is.
//!
//! The system puts up one job at a time (LzJobTake, LzJobRead, LzJobDone; user/helper.rs).
//! A job's data are numbers of 32 bits, lowest byte first. An answer starts with one byte,
//! `OK`, `FAILED` or `NOTHING`; after the last two comes a text that says why.
//!
//! For the chips the driver has three more calls (user/camprog.rs):
//!
//!   LzDevMap(length) -> address           the camera receiver's registers
//!   LzDevMemory(k, length, *physical) -> address
//!                                         piece `k` of memory that devices can write to
//!   LzDevI2c(bus << 8 | address, out, its length, in, its length) -> 0, or an `I2C_` number

/// Goes up when something here changes its meaning.
pub const VERSION: u32 = 1;

/// `Start` -> `Format`. Switch a camera on and have it send pictures.
pub const START: u64 = 1;
/// `Wait` -> `Frame`, or `NOTHING` if none came in time.
pub const FRAME: u64 = 2;
/// `Exposure` -> nothing.
pub const EXPOSE: u64 = 3;
/// `One`, 0 (off) to `LIGHT_MOST` -> nothing. The light beside the infrared camera. It stays
/// on for as long as pictures are asked for.
pub const LIGHT: u64 = 4;
/// `One`, 0 (far) to `FOCUS_MOST` (near) -> nothing. Move the lens.
pub const FOCUS: u64 = 5;
/// `Start` -> nothing. Switch that camera off, also one that an earlier run of the driver
/// left on.
pub const STOP: u64 = 6;

pub const OK: u8 = 0;
pub const FAILED: u8 = 1;
pub const NOTHING: u8 = 2;

/// Which camera.
pub const FRONT: u32 = 0;
pub const INFRARED: u32 = 1;
pub const BACK: u32 = 2;

/// `Start::how`: the sensor's own test picture; no chips at all, the driver makes pictures up.
pub const TEST_PICTURE: u32 = 1;
pub const PRETEND: u32 = 2;

pub const LIGHT_MOST: u32 = 7;
pub const FOCUS_MOST: u32 = 1023;

/// Pieces of memory a driver may have, and the longest.
pub const PIECES: usize = 16;
pub const PIECE_MAX: usize = 4 << 20;

pub const I2C_NO_ANSWER: u64 = 1;
pub const I2C_TIMEOUT: u64 = 2;
pub const I2C_TOO_LONG: u64 = 3;
/// There is no such bus, or the driver has no business with that address.
pub const I2C_NOT_YOURS: u64 = 4;

macro_rules! record {
    ($(#[$about:meta])* $name:ident { $($(#[$doc:meta])* $field:ident),+ }) => {
        $(#[$about])*
        #[derive(Clone, Copy, PartialEq, Debug)]
        pub struct $name { $($(#[$doc])* pub $field: u32),+ }

        impl $name {
            pub const LEN: usize = [$(stringify!($field)),+].len() * 4;

            pub fn bytes(&self) -> [u8; Self::LEN] {
                let mut b = [0; Self::LEN];
                for (to, v) in b.chunks_exact_mut(4).zip([$(self.$field),+]) {
                    to.copy_from_slice(&v.to_le_bytes());
                }
                b
            }

            pub fn read(b: &[u8]) -> Option<Self> {
                if b.len() != Self::LEN {
                    return None;
                }
                let mut v = b.chunks_exact(4).map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]));
                Some(Self { $($field: v.next()?),+ })
            }
        }
    };
}

record!(
    /// A camera and how the firmware says it is wired.
    Start {
        version,
        camera,
        how,
        /// The sensor on its I2C bus.
        bus,
        address,
        /// How it sends its pictures: the receiver's port, and wires.
        port,
        lanes,
        /// The chip that gives it power (address 0: the system does that itself).
        power_bus,
        power_address,
        /// The exposure to begin with, as in `Exposure`.
        lines,
        gain
    }
);

record!(
    /// The pictures that will come: 10 bits a pixel, 25 pixels in 32 bytes.
    Format {
        version,
        width,
        height,
        line_bytes,
        /// 1: the lens moves.
        focus
    }
);

record!(Wait {
    ms,
    /// 1: of several waiting, the newest (0: the oldest).
    newest
});

record!(
    /// A picture: the piece of memory it is in, how long it is, and its number.
    Frame { piece, bytes, number }
);

record!(Exposure {
    /// How long, in lines of the picture.
    lines,
    /// How much brighter, in sixteenths (16: not at all).
    gain
});

record!(One { value });
