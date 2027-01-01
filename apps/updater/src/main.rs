//! UPDATER.EXE: fetches files over the internet for the kernel, which has no TLS of its own.
//! A job is an address and which part of it is wanted; what comes is handed over as it comes.
//! It shows nothing, keeps nothing and decides nothing: whether a new version of Zarus OS is
//! signed and whole, the kernel says (src/sysupdate.rs), and only the kernel writes to the
//! drive. Its other side is src/user/getprog.rs; it runs like SCANNER.EXE (user/helper.rs).
//!
//! Build: cargo build --release   (in this folder), then copy
//! target/x86_64-pc-windows-msvc/release/updater.exe to apps/bin/updater.exe

#![no_main]

// (Memory as in the system's other programs, and what Rust's library asks of Windows.)
#[path = "../../draw/src/heap.rs"]
mod heap;
#[path = "../../common/src/http.rs"]
#[allow(dead_code)]
mod http;
#[path = "../../common/src/rt.rs"]
mod rt;

use http::{Get, Tls};

/// What `http` says about us.
pub const ASKS: &str = "User-Agent: ZarusOS-Update/1.0\r\n";
/// Bytes taken from the network at a time.
const STEP: usize = 256 << 10;

// Keep in step with src/user/getprog.rs.
const ANSWER: u32 = 0;
const CONNECT: u32 = 1;
const LINK: u32 = 2;
const SEND: u32 = 3;
const RECEIVE: u32 = 4;
const HANG_UP: u32 = 5;
const CLOCK: u32 = 6;
const PIECE: u32 = 7;
/// An answer's first byte.
const OK: u8 = 0;
const FAILED: u8 = 1;

#[link(name = "kernel32", kind = "raw-dylib")]
unsafe extern "system" {
    fn GetTickCount64() -> u64;
    fn ExitProcess(code: u32) -> !;
    fn Sleep(ms: u32);
}

#[link(name = "lzgui", kind = "raw-dylib")]
unsafe extern "system" {
    /// The next job, waiting for one. 0: none is coming, end.
    fn LzJobTake(job: *mut Job) -> u64;
    fn LzJobRead(what: u64, at: u64, to: *mut u8, len: u64) -> u64;
    fn LzJobDone(id: u64, answer: *const u8, len: u64) -> u64;
    fn LzJobLog(text: *const u8, len: u64) -> u64;
    fn LzGet(op: u32, a: u64, b: u64, c: u64) -> u64;
}

#[repr(C)]
#[derive(Default)]
struct Job {
    id: u64,
    kind: u64,
    len: u64,
    now: i64,
}

/// How a connection is doing (as in apps/player/src/lib.rs, for `http`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Link {
    Waiting,
    Open,
    Ended,
    Failed(String),
}

/// The part of the kernel that `http` needs.
pub trait Host {
    fn connect(&mut self, name: &str, port: u16) -> Result<u64, String>;
    fn link(&mut self, k: u64) -> Link;
    fn send(&mut self, k: u64, d: &[u8]) -> usize;
    fn receive(&mut self, k: u64, d: &mut [u8]) -> usize;
    fn hang_up(&mut self, k: u64);
    fn clock(&mut self) -> u64;
    fn now(&mut self) -> u64;
}

fn call(op: u32, a: u64, b: u64, c: u64) -> u64 {
    // SAFETY: the kernel checks every address it is given.
    unsafe { LzGet(op, a, b, c) }
}

/// Why the last call said no.
fn why() -> String {
    let mut b = [0u8; 400];
    let n = call(ANSWER, b.as_mut_ptr() as u64, b.len() as u64, 0) as usize;
    String::from_utf8_lossy(&b[..n.min(b.len())]).into_owned()
}

struct Zarus;

impl Host for Zarus {
    fn connect(&mut self, name: &str, port: u16) -> Result<u64, String> {
        let to = format!("{name}:{port}");
        match call(CONNECT, to.as_ptr() as u64, to.len() as u64, 0) {
            0 => Err(why()),
            k => Ok(k),
        }
    }

    fn link(&mut self, k: u64) -> Link {
        match call(LINK, k, 0, 0) {
            0 => Link::Waiting,
            1 => Link::Open,
            2 => Link::Ended,
            _ => Link::Failed(why()),
        }
    }

    fn send(&mut self, k: u64, d: &[u8]) -> usize {
        (call(SEND, d.as_ptr() as u64, d.len() as u64, k) as usize).min(d.len())
    }

    fn receive(&mut self, k: u64, d: &mut [u8]) -> usize {
        (call(RECEIVE, d.as_mut_ptr() as u64, d.len() as u64, k) as usize).min(d.len())
    }

    fn hang_up(&mut self, k: u64) {
        call(HANG_UP, k, 0, 0);
    }

    fn clock(&mut self) -> u64 {
        call(CLOCK, 0, 0, 0)
    }

    fn now(&mut self) -> u64 {
        // SAFETY: no arguments.
        unsafe { GetTickCount64() }
    }
}

/// "address from length" (length 0: all of it).
fn fetch(h: &mut Zarus, tls: &Tls, job: &str) -> Result<(), String> {
    let mut p = job.split(' ');
    let (Some(url), Some(Ok(from)), Some(Ok(len))) = (p.next(), p.next().map(str::parse::<u64>), p.next().map(str::parse::<u64>)) else {
        return Err("This isn't a job.".into());
    };
    let mut get = Get::part(h, tls, url, (len > 0).then_some((from, len)))?;
    let mut got = Vec::new();
    let r = loop {
        match get.step(h, &mut got, STEP) {
            Err(e) => break Err(e),
            Ok(came) => {
                // (It says no when enough came, or it isn't wanted any more.)
                if !got.is_empty() && call(PIECE, got.as_ptr() as u64, got.len() as u64, 0) == 0 {
                    break Err(why());
                }
                got.clear();
                if get.done {
                    break Ok(());
                }
                if !came {
                    // SAFETY: only waits.
                    unsafe { Sleep(4) };
                }
            }
        }
    };
    get.close(h);
    r
}

#[unsafe(no_mangle)]
pub extern "C" fn start() -> ! {
    std::panic::set_hook(Box::new(|info| {
        let t = format!("stopped: {info}");
        // SAFETY: a text of our own; then the program ends.
        unsafe {
            LzJobLog(t.as_ptr(), t.len() as u64);
            ExitProcess(255)
        }
    }));
    let tls = Tls::new();
    loop {
        let mut job = Job::default();
        // SAFETY: the kernel fills it in.
        if unsafe { LzJobTake(&mut job) } == 0 {
            // SAFETY: ends the program.
            unsafe { ExitProcess(0) }
        }
        let mut data = vec![0u8; job.len as usize];
        // SAFETY: room for that many bytes there. (Gone already: nobody waits for it.)
        if unsafe { LzJobRead(job.id, 0, data.as_mut_ptr(), job.len) } != job.len {
            continue;
        }
        let out = match fetch(&mut Zarus, &tls, &String::from_utf8_lossy(&data)) {
            Ok(()) => vec![OK],
            Err(e) => [&[FAILED], e.as_bytes()].concat(),
        };
        // SAFETY: bytes of our own.
        unsafe { LzJobDone(job.id, out.as_ptr(), out.len() as u64) };
    }
}
