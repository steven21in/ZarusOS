//! Job objects: a group of programs that can be limited and ended together.
//!
//! Chromium keeps its helper processes in jobs, so that they end with the browser
//! (kill on close) and, in its sandbox, can't start programs (active process limit).
//! Both are enforced here; other limits are kept and reported back only.

use super::*;
use alloc::sync::{Arc, Weak};

const LIMIT_ACTIVE_PROCESS: u32 = 0x8;
const LIMIT_BREAKAWAY_OK: u32 = 0x800;
const LIMIT_SILENT_BREAKAWAY_OK: u32 = 0x1000;
const LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x2000;

const STATUS_PROCESS_NOT_IN_JOB: Status = 0x123;
const STATUS_PROCESS_IN_JOB: Status = 0x124;
pub const STATUS_QUOTA_EXCEEDED: Status = 0xC000_0044;

/// Messages to the job's completion port.
const MSG_ACTIVE_PROCESS_ZERO: u64 = 4;
const MSG_NEW_PROCESS: u64 = 6;
const MSG_EXIT_PROCESS: u64 = 7;

pub struct Job {
    state: Mutex<State>,
}

struct State {
    /// The programs in it that still run, and how many it ever had.
    members: Vec<u64>,
    total: u32,
    /// JOBOBJECT_EXTENDED_LIMIT_INFORMATION as last set.
    limits: [u8; 144],
    /// Completion port and key told about programs coming and going.
    port: Option<(u64, u64)>,
}

impl State {
    fn flags(&self) -> u32 {
        u32::from_le_bytes(self.limits[16..20].try_into().unwrap())
    }
    fn full(&self) -> bool {
        let most = u32::from_le_bytes(self.limits[40..44].try_into().unwrap());
        self.flags() & LIMIT_ACTIVE_PROCESS != 0 && self.members.len() as u32 >= most
    }
}

/// The last handle to the job is gone.
impl Drop for Job {
    fn drop(&mut self) {
        let s = self.state.get_mut();
        if s.flags() & LIMIT_KILL_ON_JOB_CLOSE != 0 {
            for &pid in &s.members {
                crate::user::kill_with(pid, 0);
            }
        }
    }
}

/// Every job that has or had programs. (A program doesn't keep its job alive: closing
/// the last handle ends it.)
static JOBS: Mutex<Vec<Weak<Job>>> = Mutex::new(Vec::new());

/// Run `f` on a job's state. Never with other locks held, nor taking any inside.
fn with<R>(j: &Job, f: impl FnOnce(&mut State) -> R) -> R {
    interrupts::without_interrupts(|| f(&mut j.state.lock()))
}

/// The jobs program `pid` is in.
fn jobs_of(pid: u64) -> Vec<Arc<Job>> {
    let all: Vec<Arc<Job>> = interrupts::without_interrupts(|| JOBS.lock().iter().filter_map(|w| w.upgrade()).collect());
    all.into_iter().filter(|j| with(j, |s| s.members.contains(&pid))).collect()
}

fn tell(j: &Job, msg: u64, pid: u64) {
    if let Some((port, key)) = with(j, |s| s.port) {
        iocp::post(port, (key, pid, 0, msg));
    }
}

fn add(j: &Arc<Job>, pid: u64) -> Status {
    let added = with(j, |s| {
        if s.members.contains(&pid) {
            return Ok(false);
        }
        if s.full() {
            return Err(STATUS_QUOTA_EXCEEDED);
        }
        s.members.push(pid);
        s.total += 1;
        Ok(true)
    });
    match added {
        Err(e) => return e,
        Ok(false) => return 0,
        Ok(true) => {}
    }
    interrupts::without_interrupts(|| {
        let mut l = JOBS.lock();
        l.retain(|w| w.strong_count() > 0);
        if !l.iter().any(|w| w.as_ptr() == Arc::as_ptr(j)) {
            l.push(Arc::downgrade(j));
        }
    });
    tell(j, MSG_NEW_PROCESS, pid);
    0
}

/// May the calling program start another one (`breakaway`: CREATE_BREAKAWAY_FROM_JOB)?
/// Its jobs that the new program will be in, or why not.
pub fn for_child(breakaway: bool) -> Result<Vec<Arc<Job>>, Status> {
    let mut out = Vec::new();
    for j in jobs_of(crate::user::current_pid()) {
        let (flags, full) = with(&j, |s| (s.flags(), s.full()));
        if flags & LIMIT_SILENT_BREAKAWAY_OK != 0 || (breakaway && flags & LIMIT_BREAKAWAY_OK != 0) {
            continue;
        }
        if breakaway {
            return Err(STATUS_ACCESS_DENIED);
        }
        if full {
            return Err(STATUS_QUOTA_EXCEEDED);
        }
        out.push(j);
    }
    Ok(out)
}

/// The new program `pid` joins `jobs` (from for_child) before it runs. False: one is
/// full by now.
pub fn join(jobs: &[Arc<Job>], pid: u64) -> bool {
    jobs.iter().all(|j| add(j, pid) == 0)
}

/// A program ended.
pub fn process_ended(pid: u64) {
    for j in jobs_of(pid) {
        let left = with(&j, |s| {
            s.members.retain(|p| *p != pid);
            s.members.len()
        });
        tell(&j, MSG_EXIT_PROCESS, pid);
        if left == 0 {
            tell(&j, MSG_ACTIVE_PROCESS_ZERO, 0);
        }
    }
}

fn job_of(h: u64) -> Result<Arc<Job>, Status> {
    match object(h) {
        Some(Object::Job(j)) => Ok(j),
        Some(_) => Err(STATUS_OBJECT_TYPE_MISMATCH),
        None => Err(STATUS_INVALID_HANDLE),
    }
}

fn pid_of(h: u64) -> Option<u64> {
    match object(h) {
        _ if h == u64::MAX => Some(crate::user::current_pid()),
        Some(Object::Process) => Some(crate::user::current_pid()),
        Some(Object::Child(c)) => Some(c),
        _ => None,
    }
}

/// NtCreateJobObject(*handle, access, attr)
pub fn create(f: &mut NtFrame) -> Status {
    let state = State { members: Vec::new(), total: 0, limits: [0; 144], port: None };
    write_u64(arg(f, 0), new_handle(Object::Job(Arc::new(Job { state: Mutex::new(state) }))));
    0
}

/// NtAssignProcessToJobObject(job, process)
pub fn assign(f: &mut NtFrame) -> Status {
    let j = match job_of(arg(f, 0)) {
        Ok(j) => j,
        Err(e) => return e,
    };
    let Some(pid) = pid_of(arg(f, 1)) else { return STATUS_INVALID_HANDLE };
    if crate::user::finished_code(pid).is_some() {
        return 0xC000_010A; // STATUS_PROCESS_IS_TERMINATING
    }
    add(&j, pid)
}

/// NtIsProcessInJob(process, job); job 0: in any job?
pub fn is_process_in_job(f: &mut NtFrame) -> Status {
    let Some(pid) = pid_of(arg(f, 0)) else { return STATUS_INVALID_HANDLE };
    let inside = match arg(f, 1) {
        0 => !jobs_of(pid).is_empty(),
        h => match job_of(h) {
            Ok(j) => with(&j, |s| s.members.contains(&pid)),
            Err(e) => return e,
        },
    };
    if inside { STATUS_PROCESS_IN_JOB } else { STATUS_PROCESS_NOT_IN_JOB }
}

/// NtTerminateJobObject(job, status)
pub fn terminate(f: &mut NtFrame) -> Status {
    let j = match job_of(arg(f, 0)) {
        Ok(j) => j,
        Err(e) => return e,
    };
    let me = crate::user::current_pid();
    let members = with(&j, |s| s.members.clone());
    for &pid in members.iter().filter(|&&p| p != me) {
        crate::user::kill_with(pid, arg(f, 1) as u32);
    }
    if members.contains(&me) {
        crate::user::exit_current(arg(f, 1) as u32);
    }
    0
}

/// NtSetInformationJobObject(job, class, buf, len)
pub fn set_information(f: &mut NtFrame) -> Status {
    let (class, buf, len) = (arg(f, 1) as u32, arg(f, 2), arg(f, 3) & 0xFFFF_FFFF);
    let j = match job_of(arg(f, 0)) {
        Ok(j) => j,
        Err(e) => return e,
    };
    let want = match class {
        2 => 64,  // JobObjectBasicLimitInformation: the first part of
        9 => 144, // JobObjectExtendedLimitInformation
        7 => 16,  // JobObjectAssociateCompletionPortInformation {key, port}
        _ => return 0,
    };
    if len != want {
        return STATUS_INVALID_PARAMETER;
    }
    let Some(b) = crate::user::read_user(buf, want) else { return STATUS_ACCESS_VIOLATION };
    if class == 7 {
        let word = |o: usize| u64::from_le_bytes(b[o..o + 8].try_into().unwrap());
        let Some(port) = iocp::port_of(word(8)) else { return STATUS_INVALID_HANDLE };
        with(&j, |s| s.port = Some((port, word(0))));
        return 0;
    }
    with(&j, |s| s.limits[..b.len()].copy_from_slice(&b));
    0
}

/// NtQueryInformationJobObject(job, class, buf, len, *returned); job 0: the caller's.
pub fn query_information(f: &mut NtFrame) -> Status {
    let (h, class, buf, len, pret) = (arg(f, 0), arg(f, 1) as u32, arg(f, 2), arg(f, 3) & 0xFFFF_FFFF, arg(f, 4));
    let j = if h == 0 {
        match jobs_of(crate::user::current_pid()).pop() {
            Some(j) => j,
            None => return STATUS_ACCESS_DENIED,
        }
    } else {
        match job_of(h) {
            Ok(j) => j,
            Err(e) => return e,
        }
    };
    let (members, total, limits) = with(&j, |s| (s.members.clone(), s.total, s.limits));
    let mut b = Vec::new();
    match class {
        // Basic accounting: times, page faults, programs ever, now, ended by limits;
        // class 8 has the I/O counters after it.
        1 | 8 => {
            b.resize(36, 0);
            b.extend_from_slice(&total.to_le_bytes());
            b.extend_from_slice(&(members.len() as u32).to_le_bytes());
            b.resize(if class == 1 { 48 } else { 96 }, 0);
        }
        2 => b.extend_from_slice(&limits[..64]),
        9 => b.extend_from_slice(&limits),
        3 => {
            // JOBOBJECT_BASIC_PROCESS_ID_LIST {assigned, in this list, ids}
            let room = (len.saturating_sub(8) / 8) as usize;
            let n = members.len().min(room);
            b.extend_from_slice(&(members.len() as u32).to_le_bytes());
            b.extend_from_slice(&(n as u32).to_le_bytes());
            for p in &members[..n] {
                b.extend_from_slice(&p.to_le_bytes());
            }
            let s = give(buf, len, pret, &b);
            return if s == 0 && n < members.len() { STATUS_BUFFER_OVERFLOW } else { s };
        }
        _ => return STATUS_INVALID_INFO_CLASS,
    }
    give(buf, len, pret, &b)
}
