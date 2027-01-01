// SPDX-License-Identifier: GPL-2.0-only
//
//! A camera without chips, for testing the way from here to the screen where there is none
//! (an emulator): grey bars that move, as bright as the exposure makes them.

use crate::camlink::{self, Format};
use crate::receiver;
use crate::sys::{Text, now_us, rest};

pub struct Pretend {
    /// When the next picture is there (µs).
    next: u64,
    pub number: u32,
    /// Lines times gain, in sixteenths.
    pub total: u32,
}

const EVERY_US: u64 = 33_333;

impl Pretend {
    pub fn new() -> Pretend {
        Pretend { next: now_us() + EVERY_US, number: 0, total: 0 }
    }

    /// The next picture (the piece it is in), if it comes within `ms`. `dark`: an infrared
    /// camera with its light off.
    pub fn frame(&mut self, f: &Format, dark: bool, ms: u32) -> Result<Option<usize>, Text> {
        let until = now_us() + ms as u64 * 1000;
        while now_us() < self.next {
            if now_us() >= until {
                return Ok(None);
            }
            rest(2);
        }
        // (Pictures nobody waited for are lost.)
        self.next = (self.next + EVERY_US).max(now_us());
        self.number += 1;
        let to = receiver::buffer(self.number as usize % 4)?;
        let (w, line) = (f.width as usize, f.line_bytes as usize);
        // SAFETY: a buffer has room for the biggest picture.
        let px = unsafe { core::slice::from_raw_parts_mut(to.at as *mut u8, line * f.height as usize) };
        let (first, rest) = px.split_at_mut(line);
        first.fill(0);
        let black = if f.width as usize == crate::chips::REAR_W { 64 } else { 16 };
        for x in 0..w {
            let bar = ((x + self.number as usize * 4) / (w / 8)) % 8;
            let light = if dark { 0 } else { (bar as u64 + 1) * 110 * self.total as u64 / 16 / 1024 };
            let v = (black + light).min(1023) as u32;
            let bit = x % 25 * 10;
            let at = x / 25 * 32 + bit / 8;
            let v = v << (bit % 8);
            first[at] |= v as u8;
            first[at + 1] |= (v >> 8) as u8;
        }
        rest.chunks_exact_mut(line).for_each(|l| l.copy_from_slice(first));
        Ok(Some(to.k))
    }
}

/// What `START` says about it.
pub fn says() -> Text {
    crate::sys::text!("pretend camera (version {} of the interface)", camlink::VERSION)
}
