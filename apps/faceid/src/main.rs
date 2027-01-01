//! FACEID.EXE: Face ID's two networks, a program of its own. It finds the faces in a grey
//! picture of the IR camera and turns one of them into 128 numbers (faces.rs, nn.rs), and
//! keeps the networks in its own memory, 25 MB that the kernel no longer needs. It sees one
//! picture at a time and never a saved face: who a face belongs to, whether it is a real one
//! and whether to unlock is decided in the kernel (src/face.rs), whose side of this is
//! src/user/faceprog.rs.
//!
//! Until 2026-12-30 these files were a part of the kernel.
//!
//! Build: cargo build --release   (in this folder), then copy
//! target/x86_64-pc-windows-msvc/release/faceid.exe to apps/bin/faceid.exe

#![no_std]
#![no_main]

extern crate alloc;

#[path = "../../../src/facenet.rs"]
#[allow(dead_code)]
mod facenet;
mod faces;
#[path = "../../../src/floats.rs"]
#[allow(dead_code)]
mod floats;
#[path = "../../gallery/src/heap.rs"]
mod heap;
#[allow(dead_code)]
mod nn;

use alloc::vec::Vec;
use facenet::{DET, Det};
use faces::Gray;
use nn::{File, Net};

#[link(name = "kernel32", kind = "raw-dylib")]
unsafe extern "system" {
    fn ExitProcess(code: u32) -> !;
}

#[link(name = "lzgui", kind = "raw-dylib")]
unsafe extern "system" {
    /// The next job, waiting for one. 0: none is coming, end.
    fn LzJobTake(job: *mut Job) -> u64;
    /// `len` bytes from `at` on of `what`: a job's number, or one of the networks.
    /// (`len` 0: how long is it?)
    fn LzJobRead(what: u64, at: u64, to: *mut u8, len: u64) -> u64;
    fn LzJobDone(id: u64, answer: *const u8, len: u64) -> u64;
    fn LzJobLog(text: *const u8, len: u64) -> u64;
}

// Keep in step with src/user/faceprog.rs.
const FINDER: u64 = 1;
const VECTOR: u64 = 2;
/// Have the networks read, nothing else.
const WARM: u64 = 1;
/// A picture -> its faces, best first, `DET` numbers each.
const FIND: u64 = 2;
/// A picture and one of its faces -> that face's vector.
const EMBED: u64 = 3;
/// The pictures' size (the IR camera's).
const W: usize = 640;
const H: usize = 480;
/// Faces given back at most.
const FACES: usize = 32;
/// An answer's first byte: it worked, or the networks aren't there.
const OK: u8 = 0;
const NO_NETS: u8 = 1;
const BAD_JOB: u8 = 2;

/// The networks take 25 MB, and what they work with the rest.
const MEMORY: usize = 38 << 20;
/// The most read at once. (Every read of a file starts with finding it on the disk.)
const PIECE: usize = 4 << 20;

#[repr(C)]
#[derive(Default)]
struct Job {
    id: u64,
    kind: u64,
    len: u64,
    now: i64,
}

fn log(t: &str) {
    // SAFETY: a text of our own.
    unsafe { LzJobLog(t.as_ptr(), t.len() as u64) };
}

/// Fill `to` from `at` on of `what`.
fn read(what: u64, at: usize, to: &mut [u8]) -> bool {
    let mut at = at as u64;
    for p in to.chunks_mut(PIECE) {
        // SAFETY: room for that many bytes there.
        if unsafe { LzJobRead(what, at, p.as_mut_ptr(), p.len() as u64) } != p.len() as u64 {
            return false;
        }
        at += p.len() as u64;
    }
    true
}

fn net(what: u64, name: &str) -> Option<Net> {
    // SAFETY: asks only for its length.
    let len = unsafe { LzJobRead(what, 0, core::ptr::null_mut(), 0) } as usize;
    match Net::parse(&mut File::new(len, |at, to| read(what, at, to))) {
        Ok(n) => Some(n),
        Err(e) => {
            log(&alloc::format!("can't use {name}: {e}"));
            None
        }
    }
}

fn floats_of(b: &[u8]) -> impl Iterator<Item = f32> {
    b.chunks_exact(4).map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
}

fn answer(kind: u64, data: &[u8], finder: &Net, vector: &Net) -> Option<Vec<f32>> {
    if kind == WARM {
        return Some(Vec::new());
    }
    let (px, rest) = data.split_at_checked(W * H)?;
    let g = Gray { w: W, h: H, px };
    match kind {
        FIND => Some(faces::detect(finder, &g, 2, 0.6).into_iter().take(FACES).flat_map(Det::to_floats).collect()),
        EMBED => {
            let mut d = [0.0; DET];
            if rest.len() != 4 * DET {
                return None;
            }
            d.iter_mut().zip(floats_of(rest)).for_each(|(a, b)| *a = b);
            let mut face = faces::align(&g, &Det::from_floats(&d));
            faces::even_light(&mut face.d);
            Some(faces::embed(vector, face).to_vec())
        }
        _ => None,
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn start() -> ! {
    // Everything fits in this much, asked for at once: the heap would grow by 16 MB at a
    // time, and the system never takes memory back from a program.
    drop(Vec::<u8>::with_capacity(MEMORY));
    // Tiny numbers flushed to zero: the networks' loops never slow down on them.
    nn::sse::fast_denormals();
    let mut nets: Option<(Net, Net)> = None;
    let mut data = Vec::new();
    loop {
        let mut job = Job::default();
        // SAFETY: the kernel fills it in.
        if unsafe { LzJobTake(&mut job) } == 0 {
            // SAFETY: ends the program.
            unsafe { ExitProcess(0) }
        }
        data.resize(job.len as usize, 0);
        // (Gone already: nobody waits for it any more.)
        if !read(job.id, 0, &mut data) {
            continue;
        }
        if nets.is_none() {
            nets = net(FINDER, "FACEDET.BIN").and_then(|f| Some((f, net(VECTOR, "FACEREC.BIN")?)));
        }
        let mut out = Vec::new();
        match nets.as_ref().map(|(f, v)| answer(job.kind, &data, f, v)) {
            Some(Some(a)) => {
                out.push(OK);
                a.iter().for_each(|x| out.extend_from_slice(&x.to_le_bytes()));
            }
            Some(None) => out.push(BAD_JOB),
            None => out.push(NO_NETS),
        }
        // SAFETY: bytes of our own.
        unsafe { LzJobDone(job.id, out.as_ptr(), out.len() as u64) };
    }
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    log(&alloc::format!("stopped: {info}"));
    // SAFETY: ends the program.
    unsafe { ExitProcess(255) }
}
