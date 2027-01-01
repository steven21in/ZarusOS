// SPDX-License-Identifier: GPL-2.0-only
//
// The camera driver of Zarus OS for the Surface Go.
// Copyright 2026 The Zarus OS authors, and the authors of the Linux drivers it is made
// from, who are named at the top of chips.rs and receiver.rs.
//
// This program is free software; you can redistribute it and/or modify it under the terms
// of the GNU General Public License version 2 as published by the Free Software Foundation.
// It is distributed in the hope that it will be useful, but WITHOUT ANY WARRANTY; without
// even the implied warranty of MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE. See the
// GNU General Public License (COPYING, next to this folder) for more details.

//! CAMDRV.EXE: it switches the Surface Go's three cameras on and off and hands their
//! pictures to the system, as they come from the sensor. What becomes of them (colours,
//! photos, Face ID) and who may use a camera is the system's business.
//!
//! README.md says why it is a program of its own; camlink.rs is all it and the system say
//! to each other.
//!
//! Build: cargo build --release   (in this folder), then copy
//! target/x86_64-pc-windows-msvc/release/camdrv.exe to apps/bin/camdrv.exe

#![no_std]
#![no_main]

#[path = "../../../src/camlink.rs"]
#[allow(dead_code)]
mod camlink;
mod chips;
mod driver;
mod pretend;
mod receiver;
mod sys;

use driver::Driver;
use sys::{Job, text};

#[unsafe(no_mangle)]
pub extern "C" fn start() -> ! {
    let mut driver = Driver::new();
    loop {
        let mut job = Job::default();
        // SAFETY: the system fills it in.
        if unsafe { sys::LzJobTake(&mut job) } == 0 {
            // SAFETY: ends the program.
            unsafe { sys::ExitProcess(0) }
        }
        let mut data = [0u8; 64];
        let len = job.len as usize;
        // SAFETY: room for that many bytes there.
        let read = len <= data.len() && (len == 0 || unsafe { sys::LzJobRead(job.id, 0, data.as_mut_ptr(), job.len) } == job.len);
        let (kind, about) = if read { driver.work(job.kind, &data[..len]) } else { (camlink::FAILED, text!("a job of {len} bytes")) };
        let mut out = [0u8; 401];
        out[0] = kind;
        let about = about.bytes();
        out[1..1 + about.len()].copy_from_slice(about);
        // SAFETY: bytes of our own.
        unsafe { sys::LzJobDone(job.id, out.as_ptr(), 1 + about.len() as u64) };
    }
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    sys::log(text!("stopped: {info}"));
    // SAFETY: ends the program.
    unsafe { sys::ExitProcess(255) }
}
