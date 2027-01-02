//! Programs that do one kind of work for the kernel and show nothing: SCANNER.EXE takes
//! files apart (scanner.rs), FACEID.EXE runs Face ID's networks (faceprog.rs), UPDATER.EXE
//! fetches new versions of the system (getprog.rs), CAMDRV.EXE drives the cameras' chips
//! (camprog.rs). If the work
//! breaks one, the program ends and not the kernel, and its memory isn't the kernel's.
//!
//! `ask` puts a job up and waits for it. The program starts with the first one and ends when
//! there was none for a while (`idle_ms`). A job it broke on is tried once more, alone; if
//! that breaks it too, the answer is `Broke`.
//!
//!   LzJobTake(*job (32 bytes)) -> 1, or 0: end     LzJobRead(what, at, to, len) -> len
//!   LzJobDone(job, answer, its length)             LzJobLog(text, its length)
//!
//! (LzScan... are the same calls, for SCANNER.EXE.) The program can read the job it was given
//! and what its `source` has for it, nothing else here. As every program it runs in the
//! sandbox.

use super::win32::{Func, arg};
use super::{Frame, current_pid, end_if_killed, finished_code, write_user};
use crate::{sched, sysfiles, time};
use alloc::string::String;
use alloc::vec::Vec;
use spin::Mutex;
use x86_64::instructions::interrupts::without_interrupts;

/// Jobs are numbered from here; smaller numbers are what `source` knows.
const FIRST: u64 = 16;
/// Most that is read at once.
const READ_MAX: usize = 4 << 20;
/// Longest answer taken.
const ANSWER_MAX: u64 = 64 << 10;

/// How a job went.
pub enum Answer {
    Found(Vec<u8>),
    /// The job broke the program twice (or kept it busy for ever).
    Broke,
    /// The program is missing or doesn't start.
    Missing,
}

/// Something a program may read beside its jobs.
pub enum Source {
    Memory(&'static [u8]),
    /// A file on the disk, by its path.
    File(&'static str),
}

/// What sets one such program apart.
pub struct Def {
    /// Its file (sysfiles.rs).
    pub file: usize,
    /// What it is called in the lists of programs, and before its lines in the log.
    pub word: &'static str,
    pub tag: &'static str,
    /// It ends after this long without a job (ms; 0: it stays), unless `busy` says that it
    /// still has something going.
    pub idle_ms: u64,
    pub busy: fn() -> bool,
    /// The longest a job may take (ms), and one more second for every `per_second` bytes.
    pub job_ms: u64,
    pub per_second: u64,
    pub source: fn(u64) -> Option<Source>,
}

pub struct Helper {
    def: Def,
    state: Mutex<State>,
}

/// All of them, to find the one that calls.
static ALL: [&Helper; 4] = [&super::scanner::SCANNER, &super::faceprog::FACE, &super::getprog::GET, &super::camprog::DRIVER];

struct Job {
    id: u64,
    kind: u64,
    /// The file, in the memory of the thread that waits (`ask`).
    data: *const u8,
    len: usize,
    waiter: u64,
    /// When the program took it (uptime ms).
    taken: Option<u64>,
    /// How often the program broke on it, or beside it.
    broke: u8,
    /// Copies out of `data` going on.
    reading: u32,
    answer: Option<Answer>,
}

// SAFETY: `data` is only read while the job is here, and `ask` takes it out before it returns.
unsafe impl Send for Job {}

struct State {
    /// The program (0: not running).
    pid: u64,
    /// The one before, which ended by itself, until someone looks after it (0: none).
    before: u64,
    /// It took a job since it was started.
    works: bool,
    /// It ended before it ever did: not tried again until its file or a list changes.
    useless: bool,
    /// There are new lists: it ends when it is done with what it has, to read them.
    old: bool,
    next: u64,
    /// When the last job was put up or ended (uptime ms).
    last: u64,
    /// Its threads waiting for a job.
    resting: Vec<u64>,
    jobs: Vec<Job>,
}

fn mine() -> Option<&'static Helper> {
    ALL.into_iter().find(|h| h.with(|s| ours(s)))
}

impl Helper {
    pub const fn new(def: Def) -> Helper {
        Helper { def, state: Mutex::new(State { pid: 0, before: 0, works: false, useless: false, old: false, next: FIRST, last: 0, resting: Vec::new(), jobs: Vec::new() }) }
    }

    fn with<R>(&self, f: impl FnOnce(&mut State) -> R) -> R {
        without_interrupts(|| f(&mut self.state.lock()))
    }

    fn exe(&self) -> &'static str {
        sysfiles::NAMES[self.def.file]
    }

    /// Is the program there, and does it start?
    pub fn there(&self) -> bool {
        sysfiles::there(self.def.file) && !self.with(|s| s.useless)
    }

    /// Is this system call from the program itself?
    pub fn calls(&self) -> bool {
        self.with(|s| ours(s))
    }

    /// The job goes on: its time starts again.
    pub fn alive(&self) {
        let now = time::uptime_ms();
        self.with(|s| s.jobs.iter_mut().filter_map(|j| j.taken.as_mut()).for_each(|t| *t = now));
    }

    /// The program or something it read and keeps changed.
    pub fn changed(&self) {
        let resting = self.with(|s| {
            s.useless = false;
            s.old = s.pid != 0;
            s.resting.clone()
        });
        for t in resting {
            sched::wake(t);
        }
    }

    /// Have the program do job `kind` with `data`.
    pub fn ask(&'static self, kind: u64, data: &[u8]) -> Answer {
        let me = sched::current_id();
        let id = self.with(|s| {
            s.next += 1;
            s.last = time::uptime_ms();
            s.jobs.push(Job { id: s.next, kind, data: data.as_ptr(), len: data.len(), waiter: me, taken: None, broke: 0, reading: 0, answer: None });
            s.next
        });
        let limit = self.def.job_ms + data.len() as u64 / self.def.per_second * 1000;
        loop {
            while self.look_after() {}
            let (done, stuck, resting) = self.with(|s| {
                let k = s.jobs.iter().position(|j| j.id == id).expect("a job stays until its asker takes it");
                let j = &s.jobs[k];
                // (While the program still copies from it, `data` has to stay.)
                if j.answer.is_some() && j.reading == 0 {
                    return (s.jobs.swap_remove(k).answer, 0, Vec::new());
                }
                let stuck = j.taken.is_some_and(|t| time::uptime_ms() - t > limit);
                (None, if stuck { s.pid } else { 0 }, s.resting.clone())
            });
            if let Some(a) = done {
                return a;
            }
            if stuck != 0 {
                // (With more time for that, or it would be said again and again.)
                self.with(|s| s.jobs.iter_mut().filter(|j| j.id == id).for_each(|j| j.taken = Some(time::uptime_ms())));
                crate::println!("{} {} is stuck on a job: ending it", self.def.tag, self.exe());
                super::kill(stuck);
            }
            // They may be needed; and if the program broke, it only ends once they noticed.
            for t in resting {
                sched::wake(t);
            }
            // (`done` wakes us; this is for when the program ends.)
            sched::sleep_ms(50);
        }
    }

    /// Start the program if there is work and it isn't running; notice when it ended (true:
    /// it did, so look again).
    fn look_after(&'static self) -> bool {
        enum Do {
            Nothing,
            /// (After the one before, by its process id, is quite gone.)
            Start(u64),
            /// It ended: its process id, and whether it broke on a job.
            Ended(u64, bool),
        }
        let todo = self.with(|s| {
            if s.pid == 0 {
                if s.useless {
                    s.jobs.iter_mut().filter(|j| j.answer.is_none()).for_each(|j| j.answer = Some(Answer::Missing));
                    return Do::Nothing;
                }
                if s.jobs.iter().all(|j| j.answer.is_some()) {
                    return Do::Nothing;
                }
                // (Being started by this thread: `start` puts the number in, or 0 again.)
                s.pid = u64::MAX;
                return Do::Start(core::mem::take(&mut s.before));
            }
            if s.pid == u64::MAX || finished_code(s.pid).is_none() {
                return Do::Nothing;
            }
            let pid = core::mem::take(&mut s.pid);
            s.useless = !s.works;
            s.old = false;
            s.resting.clear();
            let mut on_a_job = false;
            for j in s.jobs.iter_mut().filter(|j| j.answer.is_none() && j.taken.is_some()) {
                on_a_job = true;
                j.taken = None;
                j.broke += 1;
                if j.broke > 1 {
                    j.answer = Some(Answer::Broke);
                }
            }
            Do::Ended(pid, on_a_job)
        });
        match todo {
            Do::Nothing => {}
            Do::Start(before) => {
                if before != 0 {
                    super::wait(before);
                }
                let exe = sysfiles::get(self.def.file);
                let missing = exe.is_none();
                // (Held, so that its first call finds the number there.)
                self.with(|s| {
                    s.pid = 0;
                    s.works = false;
                    s.old = false;
                    s.last = time::uptime_ms();
                    match exe {
                        Some(exe) => s.pid = super::start_own(self.exe(), exe, String::from(self.def.word)),
                        None => s.useless = true,
                    }
                });
                if missing {
                    crate::println!("{} \\ZARUS\\{} is missing", self.def.tag, self.exe());
                }
            }
            Do::Ended(pid, on_a_job) => {
                let code = super::wait(pid);
                if on_a_job {
                    crate::println!("{} {} stopped in the middle of a job (code {code:#x})", self.def.tag, self.exe());
                }
                return true;
            }
        }
        false
    }
}

fn ours(s: &State) -> bool {
    s.pid != 0 && s.pid == current_pid()
}

fn take(f: &mut Frame) -> u64 {
    let Some(h) = mine() else { return 0 };
    let me = sched::current_id();
    loop {
        end_if_killed();
        // Some(None): end.
        let next = h.with(|s| {
            if !ours(s) {
                return Some(None);
            }
            s.works = true;
            s.resting.retain(|t| *t != me);
            let now = time::uptime_ms();
            let going = |j: &&mut Job| j.taken.is_some() && j.answer.is_none();
            let busy = s.jobs.iter_mut().filter(going).count();
            // A file it broke on once has it to itself, so that no other gets the blame.
            let alone = s.jobs.iter_mut().filter(going).any(|j| j.broke > 0);
            if !s.old && !alone {
                if let Some(j) = s.jobs.iter_mut().find(|j| j.answer.is_none() && j.taken.is_none() && (j.broke == 0 || busy == 0)) {
                    j.taken = Some(now);
                    return Some(Some((j.id, j.kind, j.len)));
                }
            }
            if busy == 0 && (s.old || h.def.idle_ms != 0 && now - s.last > h.def.idle_ms && !(h.def.busy)()) {
                // From here on it isn't ours any more: the next job starts another.
                s.before = core::mem::take(&mut s.pid);
                s.old = false;
                s.resting.clear();
                return Some(None);
            }
            s.resting.push(me);
            None
        });
        match next {
            Some(Some((id, kind, len))) => {
                let mut b = [0u8; 32];
                for (k, v) in [id, kind, len as u64, time::chip_seconds().unwrap_or(0) as u64].into_iter().enumerate() {
                    b[k * 8..k * 8 + 8].copy_from_slice(&v.to_le_bytes());
                }
                return write_user(arg(f, 0), &b) as u64;
            }
            Some(None) => {
                crate::println!("{} {} ended, as it has nothing to do", h.def.tag, h.exe());
                return 0;
            }
            None => sched::sleep_ms(if h.def.idle_ms != 0 { h.def.idle_ms / 4 } else { 60_000 }),
        }
    }
}

fn read(f: &mut Frame) -> u64 {
    let (what, at, to, len) = (arg(f, 0), arg(f, 1) as usize, arg(f, 2), arg(f, 3) as usize);
    let Some(h) = mine() else { return 0 };
    if len > READ_MAX {
        return 0;
    }
    if what < FIRST {
        // (Without room for any: how long is it?)
        return match (h.def.source)(what) {
            Some(Source::Memory(b)) if len == 0 => b.len() as u64,
            Some(Source::Memory(b)) => match at.checked_add(len).and_then(|end| b.get(at..end)) {
                Some(b) if write_user(to, b) => len as u64,
                _ => 0,
            },
            Some(Source::File(path)) if len == 0 => super::files::lookup(path).ok().and_then(|(_, e)| e).map_or(0, |e| e.size as u64),
            Some(Source::File(path)) => {
                let mut b = alloc::vec![0u8; len];
                match super::files::read_range(path, at as u64, &mut b) {
                    Ok(n) if n == len && write_user(to, &b) => len as u64,
                    _ => 0,
                }
            }
            None => 0,
        };
    }
    let from = h.with(|s| {
        let j = s.jobs.iter_mut().find(|j| j.id == what && j.taken.is_some() && j.answer.is_none())?;
        if at.checked_add(len)? > j.len {
            return None;
        }
        j.reading += 1;
        // SAFETY: inside the file, as just checked.
        Some(unsafe { j.data.add(at) })
    });
    let Some(from) = from else { return 0 };
    // SAFETY: `ask` waits while `reading` isn't 0, so the file is still there.
    let ok = write_user(to, unsafe { core::slice::from_raw_parts(from, len) });
    h.with(|s| {
        if let Some(j) = s.jobs.iter_mut().find(|j| j.id == what) {
            j.reading -= 1;
        }
    });
    if ok { len as u64 } else { 0 }
}

/// The `k`th thing the program passed, bytes and their number.
fn bytes(f: &Frame, k: usize) -> Option<Vec<u8>> {
    let len = arg(f, k + 1).min(ANSWER_MAX);
    // (Nothing has no address either.)
    if len == 0 { Some(Vec::new()) } else { super::read_user(arg(f, k), len) }
}

fn done(f: &mut Frame) -> u64 {
    let id = arg(f, 0);
    let (Some(h), Some(b)) = (mine(), bytes(f, 1)) else { return 0 };
    let waiter = h.with(|s| {
        s.last = time::uptime_ms();
        let j = s.jobs.iter_mut().find(|j| j.id == id && j.taken.is_some() && j.answer.is_none())?;
        j.answer = Some(Answer::Found(b));
        Some(j.waiter)
    });
    let Some(w) = waiter else { return 0 };
    sched::wake(w);
    1
}

fn log(f: &mut Frame) -> u64 {
    if let (Some(h), Some(b)) = (mine(), bytes(f, 0)) {
        let t: String = String::from_utf8_lossy(&b).chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
        crate::println!("{} {} {t}", h.def.tag, h.exe());
    }
    0
}

pub static FUNCS: &[(&str, Func)] = &[
    ("LzJobTake", take),
    ("LzJobRead", read),
    ("LzJobDone", done),
    ("LzJobLog", log),
    ("LzScanTake", take),
    ("LzScanRead", read),
    ("LzScanDone", done),
    ("LzScanLog", log),
];
