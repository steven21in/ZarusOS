//! The Windows NT personality: programs that run on Wine's own ntdll.dll.
//!
//! Wine's ntdll (and the DLLs above it: kernelbase, kernel32, msvcrt...) run inside the
//! program, unchanged, from \ZARUS\WINE\. Where real Windows' ntdll enters the NT
//! kernel, Wine's makes a system call through KUSER_SHARED_DATA+0x1000 (kuser.rs); it
//! lands here (int 0x2e), and we play the NT kernel: virtual memory (vm.rs), files and
//! sections (files.rs), processes, threads and the rest (calls.rs). System call numbers
//! are read from ntdll's own stubs when it is loaded, so they always match.
//!
//! Start a program this way with the shell command `wine NAME.EXE [args]`.

pub mod atoms;
pub mod audio;
pub mod calls;
pub mod certs;
pub mod extras;
pub mod afd;
pub mod iocp;
pub mod pipes;
pub mod win32k;
pub mod registry;
pub mod thread;
pub mod files;
pub mod image;
pub mod jobs;
pub mod live;
pub mod lock;
pub mod kuser;
pub mod process;
pub mod prof;
pub mod profiles;
pub mod vm;
pub mod waits;
pub mod wow64;

use crate::user::Frame;
use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use spin::Mutex;
use x86_64::instructions::interrupts;

/// The interrupt vector ntdll's system calls arrive on (as old Windows' int 0x2e).
pub const NT_VECTOR: u8 = 0x2E;
/// Top of the program part of the address space.
pub const USER_TOP: u64 = crate::memory::paging::USER_END;

pub type Status = u32;
pub const STATUS_NOT_IMPLEMENTED: Status = 0xC000_0002;
pub const STATUS_INVALID_INFO_CLASS: Status = 0xC000_0003;
pub const STATUS_INFO_LENGTH_MISMATCH: Status = 0xC000_0004;
pub const STATUS_ACCESS_VIOLATION: Status = 0xC000_0005;
pub const STATUS_INVALID_HANDLE: Status = 0xC000_0008;
pub const STATUS_INVALID_PARAMETER: Status = 0xC000_000D;
pub const STATUS_INVALID_ADDRESS: Status = 0xC000_0141;
pub const STATUS_NO_MEMORY: Status = 0xC000_0017;
pub const STATUS_CONFLICTING_ADDRESSES: Status = 0xC000_0018;
pub const STATUS_BUFFER_TOO_SMALL: Status = 0xC000_0023;
pub const STATUS_OBJECT_NAME_NOT_FOUND: Status = 0xC000_0034;
pub const STATUS_OBJECT_PATH_NOT_FOUND: Status = 0xC000_003A;
pub const STATUS_INVALID_PAGE_PROTECTION: Status = 0xC000_0045;
pub const STATUS_MEMORY_NOT_ALLOCATED: Status = 0xC000_00A0;
pub const STATUS_ACCESS_DENIED: Status = 0xC000_0022;
pub const STATUS_BUFFER_OVERFLOW: Status = 0x8000_0005;
pub const STATUS_NO_MORE_ENTRIES: Status = 0x8000_001A;
pub const STATUS_END_OF_FILE: Status = 0xC000_0011;
pub const STATUS_NOT_SUPPORTED: Status = 0xC000_00BB;
pub const STATUS_OBJECT_TYPE_MISMATCH: Status = 0xC000_0024;
pub const STATUS_TIMEOUT: Status = 0x102;
pub const STATUS_PENDING: Status = 0x103;
pub const STATUS_IMAGE_NOT_AT_BASE: Status = 0x4000_0003;

/// Registers at a system call: the SSE state the entry saved, then the integer ones.
#[repr(C)]
pub struct NtFrame {
    pub fx: [u8; 512],
    pub regs: Frame,
}

/// Argument `n` of the system call (the Windows x64 convention, rcx moved to r10).
pub fn arg(f: &NtFrame, n: usize) -> u64 {
    match n {
        0 => f.regs.r10,
        1 => f.regs.rdx,
        2 => f.regs.r8,
        3 => f.regs.r9,
        // [rsp] = back into ntdll's stub, [rsp+8] = its caller, then 4 home slots.
        _ => read_u64(f.regs.rsp + 0x30 + (n as u64 - 4) * 8).unwrap_or(0),
    }
}

pub fn read_u64(addr: u64) -> Option<u64> {
    crate::user::read_u64(addr)
}
pub fn read_u32(addr: u64) -> Option<u32> {
    crate::user::read_user(addr, 4).map(|b| u32::from_le_bytes(b.try_into().unwrap()))
}
pub fn write_u64(addr: u64, v: u64) -> bool {
    crate::user::write_u64(addr, v)
}
pub fn write_u32(addr: u64, v: u32) -> bool {
    crate::user::write_user(addr, &v.to_le_bytes())
}
/// Write `data` into the program's buffer of `len` bytes; also its *returned length.
pub fn give(buf: u64, len: u64, pret: u64, data: &[u8]) -> Status {
    if pret != 0 {
        write_u32(pret, data.len() as u32);
    }
    if (len as usize) < data.len() {
        return STATUS_INFO_LENGTH_MISMATCH;
    }
    if crate::user::write_user(buf, data) { 0 } else { STATUS_ACCESS_VIOLATION }
}

/// A UNICODE_STRING {Length, MaximumLength, Buffer} the program passes.
pub fn read_unicode(addr: u64) -> Option<String> {
    if addr == 0 {
        return None;
    }
    let len = crate::user::read_user(addr, 2).map(|b| u16::from_le_bytes([b[0], b[1]]))? as u64;
    let buf = read_u64(addr + 8)?;
    let bytes = crate::user::read_user(buf, len)?;
    let units: Vec<u16> = bytes.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
    Some(char::decode_utf16(units).map(|c| c.unwrap_or('\u{FFFD}')).collect())
}

pub fn utf16(s: &str) -> Vec<u8> {
    s.encode_utf16().flat_map(|c| c.to_le_bytes()).collect()
}

pub fn pml4() -> u64 {
    crate::user::with_process(|p| p.pml4).unwrap_or(0)
}

/// The current process handle (-1) or our own process id handle.
pub fn is_current_process(h: u64) -> bool {
    h == u64::MAX || h == 0
}

// ---- Per-process NT state -------------------------------------------------------------------

/// A kernel object a handle refers to.
#[derive(Clone)]
pub enum Object {
    File(files::OpenFile),
    Section(files::Section),
    /// An event, mutant or semaphore. Shared: every handle to it (duplicates, and
    /// copies a child process inherits) sees the same state.
    Sync(SyncRef),
    KeyedEvent,
    Key(String),
    /// A socket (\Device\Afd): its id in afd.rs.
    Socket(u64),
    /// One end of a named pipe instance (pipes.rs).
    Pipe { id: u64, server: bool },
    /// An I/O completion port: its id in iocp.rs.
    IoCompletion(u64),
    /// The 3D driver's device (\\.\ZarusGpu): its DRM file in gpu_drm.rs.
    Gpu(u64),
    Thread(u64),
    Process,
    /// A program this one started (NtCreateUserProcess): its process id; and its
    /// first thread.
    Child(u64),
    ChildThread(u64),
    Job(alloc::sync::Arc<jobs::Job>),
    Directory(String),
    Other(&'static str),
}

/// The state of an event, mutant or semaphore.
pub enum SyncKind {
    Event { manual: bool, signaled: bool },
    Mutant { owner: u64, count: u32 },
    Semaphore { count: u32, max: u32 },
}

/// One synchronisation object, shared by all handles to it (in any program). Its lock
/// is only taken inside with_nt (never the other way round).
pub type SyncRef = alloc::sync::Arc<Mutex<SyncKind>>;

pub fn new_sync(k: SyncKind) -> Object {
    Object::Sync(alloc::sync::Arc::new(Mutex::new(k)))
}

/// Run `f` on the event behind handle `h` in the calling program, if it is one.
pub fn with_event<R>(h: u64, f: impl FnOnce(&mut bool, bool) -> R) -> Option<R> {
    let (r, wake) = with_nt(|p| match p.handles.get(&h) {
        Some(Object::Sync(s)) => match &mut *s.lock() {
            SyncKind::Event { manual, signaled } => {
                let r = f(signaled, *manual);
                Some((r, signaled.then(|| waits::sync_key(s))))
            }
            _ => None,
        },
        _ => None,
    })
    .flatten()?;
    if let Some(key) = wake {
        waits::signal(key);
    }
    Some(r)
}

pub struct NtProcess {
    pub mem: vm::Memory,
    pub handles: BTreeMap<u64, Object>,
    pub next_handle: u64,
    /// Image path of each mapped image view (base -> NT path), for MemorySectionName.
    pub images: BTreeMap<u64, String>,
    pub exe_path: String,
    /// What it may ask for at all (lock.rs), and how often it was refused.
    pub lock: lock::Lock,
    pub refusals: u32,
    pub trace: bool,
    /// ntdll's LdrInitializeThunk and RtlUserThreadStart (where every thread starts).
    pub ldr_init: u64,
    /// The 64-bit ntdll's KiUserExceptionDispatcher (0 = unknown).
    pub exc_dispatcher: u64,
    pub user_start: u64,
    /// Each thread's TEB (thread id -> address); threads created suspended.
    pub tebs: BTreeMap<u64, u64>,
    pub suspended: Vec<u64>,
    /// Where NtCallbackReturn goes: our win32u.dll's callback_landing (0 = none).
    pub callback_landing: u64,
    /// Our win32u.dll's wine_server_call, for ntdll's (0 = none).
    pub server_entry: u64,
    pub server_entry32: u64,
    /// Views of shared sections (base -> its pages, kept alive while mapped).
    pub views: BTreeMap<u64, alloc::sync::Arc<files::SharedPages>>,
    /// win32u.dll's lz_unix_half (0 = not loaded yet).
    pub unix_halves: u64,
    /// A 32-bit program (WoW64): its 32-bit PEB and thread start.
    pub wow: Option<wow64::Wow>,
    /// The PEB (0 = the usual fixed address, process::PEB; a 32-bit program's is low).
    pub peb: u64,
    /// Handles marked inheritable (OBJ_INHERIT, SetHandleInformation): what a child
    /// started with "inherit handles" and no handle list gets.
    pub inherit: alloc::collections::BTreeSet<u64>,
    /// How many exceptions note_exception has shown for this program.
    pub exceptions_noted: u32,
    /// Started by another Windows program.
    pub child: bool,
    /// Big DLLs whose pages are shared with other programs (base -> the pages, kept
    /// alive while mapped).
    pub shared_images: BTreeMap<u64, alloc::sync::Arc<image::SharedImage>>,
    /// A windowed (GUI subsystem) program: like on Windows it has no console, so what
    /// it writes to stdout/stderr (Wine's and Chromium's log lines) goes to the serial
    /// log only. Drawing each line in the terminal (a whole-screen scroll) took a fifth
    /// of the processor time while Brave ran.
    pub gui: bool,
}

impl NtProcess {
    /// The shared pages behind the view at `at`, if the program can write to them.
    pub fn written_view(&self, at: u64) -> Option<alloc::sync::Arc<files::SharedPages>> {
        let a = self.mem.area_of(at).filter(|a| a.alloc_protect == 4)?;
        self.views.get(&a.base).cloned()
    }

    pub fn new(trace: bool) -> NtProcess {
        NtProcess { lock: lock::Lock::None, refusals: 0, mem: vm::Memory::default(), handles: BTreeMap::new(), next_handle: 0x10, images: BTreeMap::new(), exe_path: String::new(), trace, ldr_init: 0, exc_dispatcher: 0, user_start: 0, tebs: BTreeMap::new(), suspended: Vec::new(), callback_landing: 0, server_entry: 0, server_entry32: 0, unix_halves: 0, views: BTreeMap::new(), wow: None, peb: 0, inherit: alloc::collections::BTreeSet::new(), exceptions_noted: 0, child: false, gui: false, shared_images: BTreeMap::new() }
    }
    /// Put `o` at handle value `h` (a handle a child inherits keeps its number).
    pub fn put(&mut self, h: u64, o: Object) {
        self.handles.insert(h, o);
        self.next_handle = self.next_handle.max((h + 4) & !3);
    }
    pub fn add(&mut self, o: Object) -> u64 {
        let h = self.next_handle;
        self.next_handle += 4;
        self.handles.insert(h, o);
        h
    }
}

/// Every NT program, each behind a lock of its own: with one lock for all of them, the
/// browser's processes spent most of their time waiting for one another (31 s of 42).
/// The list itself is held only for a look-up, never while a program's lock is taken.
static PROCS: Mutex<BTreeMap<u64, Arc<Mutex<NtProcess>>>> = Mutex::new(BTreeMap::new());

/// The same object as seen from program `to`, for a handle moving there from program
/// `from` (DuplicateHandle into another program, or a child inheriting it). None:
/// can't be shared between programs (yet).
pub fn hand_over(o: Object, from: u64, to: u64) -> Option<Object> {
    if from == to {
        return Some(o);
    }
    Some(match o {
        Object::Process => Object::Child(from),
        Object::Child(p) if p == to => Object::Process,
        Object::Pipe { id, server } => {
            pipes::add_ref(id, server);
            Object::Pipe { id, server }
        }
        Object::Socket(_) | Object::IoCompletion(_) => return None,
        o => o,
    })
}

/// Run `f` on program `pid`'s NT state (None: not a running NT program).
#[track_caller]
pub fn with_nt_of<R>(pid: u64, f: impl FnOnce(&mut NtProcess) -> R) -> Option<R> {
    let p = with_procs(|m| m.get(&pid).cloned())?;
    Some(with_locked(&p, f))
}

/// Run `f` on the calling program's NT state (None: not an NT program).
#[track_caller]
pub fn with_nt<R>(f: impl FnOnce(&mut NtProcess) -> R) -> Option<R> {
    with_nt_of(crate::user::current_pid(), f)
}

/// `with_nt_of` without any waiting, for reports and crashes: None also when it's busy.
fn try_nt_of<R>(pid: u64, f: impl FnOnce(&mut NtProcess) -> R) -> Option<R> {
    interrupts::without_interrupts(|| {
        let p = PROCS.try_lock()?.get(&pid).cloned()?;
        let mut p = p.try_lock()?;
        Some(f(&mut p))
    })
}

/// The list of programs. `f` must not wait for anything.
fn with_procs<R>(f: impl FnOnce(&mut BTreeMap<u64, Arc<Mutex<NtProcess>>>) -> R) -> R {
    interrupts::without_interrupts(|| f(&mut PROCS.lock()))
}

/// Run `f` with a program locked (interrupts off while held). Waiting for it is done with
/// interrupts on, giving way to other threads: a holder that has to wait inside (a USB
/// read) must get a processor back. Spinning with interrupts off once had all four
/// processors waiting for a holder that could never run again.
#[track_caller]
fn with_locked<R>(p: &Mutex<NtProcess>, f: impl FnOnce(&mut NtProcess) -> R) -> R {
    let mut f = Some(f);
    let from = core::panic::Location::caller();
    prof::PROCS_USES.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
    let mut waited_since = 0;
    loop {
        let r = interrupts::without_interrupts(|| {
            p.try_lock().map(|mut p| {
                let since = crate::time::rdtsc();
                let r = (f.take().unwrap())(&mut p);
                drop(p);
                prof::procs_held(from, crate::time::rdtsc().saturating_sub(since));
                r
            })
        });
        if let Some(r) = r {
            if waited_since != 0 {
                prof::PROCS_WAITS.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
                prof::PROCS_WAIT_TSC.fetch_add(crate::time::rdtsc().saturating_sub(waited_since), core::sync::atomic::Ordering::Relaxed);
            }
            return r;
        }
        if waited_since == 0 {
            waited_since = crate::time::rdtsc();
        }
        // Holders are nearly always quick (a map look-up): wait a few microseconds for
        // it first. Giving the time slice away at once made each wait last up to a
        // timer tick: Brave's 59 threads waited 4.3 s in all during start-up.
        if interrupts::are_enabled() && crate::time::rdtsc() - waited_since > crate::time::tsc_per_ms() / 50 {
            crate::sched::yield_now();
        } else {
            core::hint::spin_loop();
        }
    }
}

/// Is a program running on Wine?
pub fn any_runs() -> bool {
    with_procs(|m| !m.is_empty())
}

pub fn add_process(pid: u64, p: NtProcess) {
    let p = Arc::new(Mutex::new(p));
    with_procs(|m| m.insert(pid, p));
}

/// Was `pid` started by another Windows program (NtCreateUserProcess)?
pub fn is_child_process(pid: u64) -> bool {
    with_nt_of(pid, |p| p.child).unwrap_or(false)
}

/// The program ended (called with its other bookkeeping).
pub fn process_ended(pid: u64) {
    prof::ended(pid);
    // Files still open with changes are saved, like Windows does at process exit.
    afd::process_ended(pid);
    jobs::process_ended(pid);
    crate::gpu::drm::process_ended(pid);
    if let Some(p) = with_procs(|m| m.remove(&pid)) {
        // (Another program's thread may still be looking at it for a moment.)
        let p = loop {
            match p.try_lock() {
                Some(p) => break p,
                None => crate::sched::yield_now(),
            }
        };
        let mut pipes_held = alloc::collections::BTreeSet::new();
        for o in p.handles.values() {
            match o {
                Object::File(f) => files::closed(f),
                Object::Pipe { id, server } => {
                    pipes_held.insert((*id, *server));
                }
                _ => {}
            }
        }
        for (id, server) in pipes_held {
            pipes::release(id, server);
        }
        for v in p.views.keys().filter_map(|&at| p.written_view(at)) {
            v.written();
        }
        live::sync();
    }
}

/// Is `pid` an NT program? None if that can't be told without waiting (for the
/// scheduler, which must not block).
pub fn is_nt_process(pid: u64) -> Option<bool> {
    PROCS.try_lock().map(|p| p.contains_key(&pid))
}

/// Set the event behind handle `h` (if it is one) in the current program.
pub fn signal_event(h: u64) {
    if h == 0 {
        return;
    }
    with_event(h, |s, _| *s = true);
}

/// Clear the event behind handle `h`.
pub fn reset_event_handle(h: u64) {
    with_event(h, |s, _| *s = false);
}

/// A request with event `h` starts, so the event is clear until it's done. (Programs use
/// one again and again without clearing it: Chromium's sound took the last request's
/// event for the new one's, and gave up on the sound card.)
pub fn starts(h: u64) {
    if h != 0 {
        reset_event_handle(h);
    }
}

/// Show the first few exceptions a program gets (processor faults and raised ones),
/// with where they happened: big programs (Chromium) catch their own crashes and
/// report them only in their own crash dumps. Thread naming and debug-output
/// exceptions are left out.
pub fn note_exception(code: u32, at: u64, more: &str) {
    if matches!(code, 0x406D_1388 | 0x4001_0006 | 0x4001_000A | 0x8000_0003) {
        return;
    }
    let show = with_nt(|p| {
        p.exceptions_noted += 1;
        p.exceptions_noted & 0xFFFF <= 12
    })
    .unwrap_or(false);
    if show {
        let place = module_at(at).map(|(m, off)| alloc::format!(" ({m}+{off:#x})")).unwrap_or_default();
        let name = crate::user::with_process(|p| p.name.clone()).unwrap_or_default();
        crate::cprint!(crate::framebuffer::colors::DIM, "  [wine] {name} ({}): exception {code:#x} at {at:#x}{place}{more}\n", crate::user::current_pid());
    }
}

/// The mapped image (DLL or .exe) holding `addr` in this NT program, and the offset.
/// Doesn't take the process table lock if it's busy (used when reporting a crash).
pub fn module_at(addr: u64) -> Option<(String, u64)> {
    try_nt_of(crate::user::current_pid(), |p| {
        let (&base, path) = p.images.range(..=addr).next_back()?;
        let name = path.rsplit('\\').next().unwrap_or(path);
        let inside = p.mem.area_of(addr).map_or(addr - base < 64 << 20, |a| a.base == base);
        inside.then(|| (String::from(name), addr - base))
    })
    .flatten()
}

pub fn new_handle(o: Object) -> u64 {
    with_nt(|p| p.add(o)).unwrap_or(0)
}

pub fn object(h: u64) -> Option<Object> {
    with_nt(|p| p.handles.get(&h).cloned()).flatten()
}

// ---- System call numbers -------------------------------------------------------------------

type Handler = fn(&mut NtFrame) -> Status;

/// Names of ntdll's system calls by number, and our handler for each.
static TABLE: Mutex<Vec<(&'static str, Option<Handler>)>> = Mutex::new(Vec::new());

/// Read the numbers from ntdll's stubs (`mov r10, rcx; mov eax, N; ...`), once.
pub fn learn_numbers(exports: &BTreeMap<String, u64>) {
    if !interrupts::without_interrupts(|| TABLE.lock().is_empty()) {
        return;
    }
    let mut t: Vec<(&'static str, Option<Handler>)> = Vec::new();
    for (name, &addr) in exports {
        if !name.starts_with("Nt") {
            continue;
        }
        let Some(code) = crate::user::read_user(addr, 8) else { continue };
        if code[0..4] != [0x4C, 0x8B, 0xD1, 0xB8] {
            continue;
        }
        let n = u32::from_le_bytes(code[4..8].try_into().unwrap()) as usize;
        if n >= 0x1000 {
            continue;
        }
        if t.len() <= n {
            t.resize(n + 1, ("", None));
        }
        let handler = calls::HANDLERS.iter().find(|(h, _)| *h == name).map(|(_, f)| *f);
        t[n] = (name.clone().leak(), handler); // (kept for good: learnt once)
    }
    interrupts::without_interrupts(|| *TABLE.lock() = t);
}

/// win32u.dll's system calls (numbers from 0x1000: windows and drawing), and our
/// handler for each. Learnt from the DLL file's stubs, once.
static WIN32_TABLE: Mutex<Vec<(&'static str, Option<Handler>)>> = Mutex::new(Vec::new());

/// The exports of a PE file (name -> file offset of the code), read from the file itself.
fn file_exports(file: &[u8]) -> Vec<(String, usize)> {
    let u16_at = |o: usize| file.get(o..o + 2).map(|b| u16::from_le_bytes([b[0], b[1]]) as usize);
    let u32_at = |o: usize| file.get(o..o + 4).map(|b| u32::from_le_bytes(b.try_into().unwrap()) as usize);
    let mut out = Vec::new();
    let Some(pe) = u32_at(0x3C) else { return out };
    let (Some(nsec), Some(opt_size)) = (u16_at(pe + 6), u16_at(pe + 20)) else { return out };
    let opt = pe + 24;
    let Some(exp_rva) = u32_at(opt + 112) else { return out }; // PE32+ data directory 0
    let secs = opt + opt_size;
    let off = |rva: usize| -> Option<usize> {
        (0..nsec).find_map(|i| {
            let h = secs + i * 40;
            let (va, vsize, raw) = (u32_at(h + 12)?, u32_at(h + 8)?.max(u32_at(h + 16)?), u32_at(h + 20)?);
            (rva >= va && rva < va + vsize).then_some(rva - va + raw)
        })
    };
    let Some(e) = off(exp_rva) else { return out };
    let (Some(n_names), Some(funcs), Some(names), Some(ords)) = (u32_at(e + 24), u32_at(e + 28), u32_at(e + 32), u32_at(e + 36)) else { return out };
    let (Some(funcs), Some(names), Some(ords)) = (off(funcs), off(names), off(ords)) else { return out };
    for i in 0..n_names.min(8192) {
        let (Some(name_rva), Some(ord)) = (u32_at(names + i * 4), u16_at(ords + i * 2)) else { break };
        let (Some(no), Some(frva)) = (off(name_rva), u32_at(funcs + ord * 4)) else { continue };
        let Some(fo) = off(frva) else { continue };
        let end = file[no..].iter().position(|&b| b == 0).unwrap_or(0).min(128);
        if let Ok(name) = core::str::from_utf8(&file[no..no + end]) {
            out.push((String::from(name), fo));
        }
    }
    out
}

/// Read win32u.dll's system call numbers from its file, once.
pub fn learn_win32_numbers(file: &[u8]) {
    if !interrupts::without_interrupts(|| WIN32_TABLE.lock().is_empty()) {
        return;
    }
    let mut t: Vec<(&'static str, Option<Handler>)> = Vec::new();
    for (name, at) in file_exports(file) {
        let Some(code) = file.get(at..at + 8) else { continue };
        if code[0..4] != [0x4C, 0x8B, 0xD1, 0xB8] {
            continue;
        }
        let n = u32::from_le_bytes(code[4..8].try_into().unwrap()) as usize;
        if !(0x1000..0x2000).contains(&n) {
            continue;
        }
        let i = n - 0x1000;
        if t.len() <= i {
            t.resize(i + 1, ("", None));
        }
        let handler = win32k::HANDLERS.iter().find(|(h, _)| *h == name).map(|(_, f)| *f);
        t[i] = (name.leak(), handler);
    }
    interrupts::without_interrupts(|| *WIN32_TABLE.lock() = t);
}

/// The calls a program made that we don't have yet (each reported once).
static MISSING: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Per thread: its last system call (pid, name, user rsp, first args, still inside,
/// when it started). `ntwhere` shows them, to see what a quiet program waits on.
struct Where {
    pid: u64,
    name: &'static str,
    rsp: u64,
    args: [u64; 3],
    inside: bool,
    since: u64,
}
static WHERE: Mutex<BTreeMap<u64, Where>> = Mutex::new(BTreeMap::new());

fn note_where(name: &'static str, f: &NtFrame, inside: bool) {
    let tid = crate::sched::current_id();
    let pid = crate::user::current_pid();
    let now = crate::time::uptime_ms();
    interrupts::without_interrupts(|| {
        let mut w = WHERE.lock();
        if inside {
            w.insert(tid, Where { pid, name, rsp: f.regs.rsp, args: [arg(f, 0), arg(f, 1), arg(f, 2)], inside, since: now });
        } else if let Some(e) = w.get_mut(&tid) {
            e.inside = false;
        }
    });
}

/// A thread ended: drop it from the `ntwhere` list.
pub fn forget_where(tid: u64) {
    interrupts::without_interrupts(|| WHERE.lock().remove(&tid));
}

/// Threads in one of the short, rare wait loops (a new thread waiting for its start, a
/// pipe being let go): each rechecks what it waits for every tick, and `signal` wakes
/// them all at once. Waits for objects are in waits.rs.
static WAITERS: Mutex<Vec<u64>> = Mutex::new(Vec::new());

/// One round of an NT wait loop: sleep until the next tick or a `signal`.
pub fn wait_tick() {
    let me = crate::sched::current_id();
    interrupts::without_interrupts(|| WAITERS.lock().push(me));
    crate::sched::sleep_ms(1);
    interrupts::without_interrupts(|| {
        let mut w = WAITERS.lock();
        if let Some(i) = w.iter().position(|&t| t == me) {
            w.swap_remove(i);
        }
    });
}

/// Something a waiting thread may want happened: wake every waiter to recheck.
pub fn signal() {
    let all: Vec<u64> = interrupts::without_interrupts(|| core::mem::take(&mut *WAITERS.lock()));
    for t in all {
        crate::sched::wake(t);
    }
}

/// `ntwhere`: every Windows thread's last system call, and the code addresses
/// (module+offset) found on its stack: what each one is waiting in.
pub fn where_report() {
    let now = crate::time::uptime_ms();
    image::report();
    for (pid, pml4) in crate::user::address_spaces() {
        let areas: Vec<(u64, u64, u32, Option<String>)> = try_nt_of(pid, |p| {
            p.mem.areas.values().map(|a| (a.base, a.size, a.kind, p.images.get(&a.base).cloned())).collect()
        })
        .unwrap_or_default();
        let mut kinds = [0; 3];
        let mut most: Vec<(u64, String)> = Vec::new();
        for (base, size, kind, name) in areas {
            let kb = crate::memory::paging::own_pages(pml4, base, size) * 4;
            kinds[match kind { vm::MEM_IMAGE => 0, vm::MEM_MAPPED => 1, _ => 2 }] += kb;
            most.push((kb, name.map_or_else(|| alloc::format!("{base:#x}"), |n| String::from(n.rsplit('\\').next().unwrap_or("")))));
        }
        most.sort_by(|a, b| b.0.cmp(&a.0));
        most.truncate(12);
        crate::println!("  process {pid}: {} MB of its own ({} MB DLLs, {} MB file views, {} MB other). Most, in KB: {most:?}", crate::memory::paging::user_bytes(pml4) >> 20, kinds[0] >> 10, kinds[1] >> 10, kinds[2] >> 10);
    }
    crate::println!("  {} waits were ended late", waits::LATE.load(core::sync::atomic::Ordering::Relaxed));
    let list: Vec<(u64, u64, &'static str, u64, [u64; 3], bool, u64)> =
        interrupts::without_interrupts(|| WHERE.lock().iter().map(|(t, w)| (*t, w.pid, w.name, w.rsp, w.args, w.inside, w.since)).collect());
    let spaces = crate::user::address_spaces();
    for (tid, pid, name, rsp, args, inside, since) in list {
        let Some(&(_, pml4)) = spaces.iter().find(|(p, _)| *p == pid) else { continue };
        let images: Vec<(u64, u64, String)> = try_nt_of(pid, |p| {
            p.images
                .iter()
                .filter_map(|(b, path)| p.mem.area_of(*b).map(|a| (*b, a.size, String::from(path.rsplit('\\').next().unwrap_or(path)))))
                .collect()
        })
        .unwrap_or_default();
        let mut from = String::new();
        let mut n = 0;
        for i in 0..512u64 {
            let Some(ph) = crate::memory::paging::user_phys(pml4, rsp + i * 8) else { break };
            // SAFETY: a mapped page of that program; physical memory is identity mapped.
            let v = unsafe { (ph as *const u64).read_unaligned() };
            if let Some((b, _, m)) = images.iter().find(|(b, sz, _)| v > *b && v < b + sz) {
                if m.eq_ignore_ascii_case("ntdll.dll") && n == 0 && i < 2 {
                    continue;
                }
                from.push_str(&alloc::format!(" {m}+{:#x}", v - b));
                n += 1;
                if n >= 8 {
                    break;
                }
            }
        }
        let state = if inside { alloc::format!("in it for {} ms", now - since) } else { String::from("back in the program") };
        crate::println!("  {pid}/{tid}: {name}({:#x}, {:#x}, {:#x}) {state};{from}", args[0], args[1], args[2]);
    }
}

/// The name of system call `n` (ntdll's or win32u's).
pub fn call_name(n: u64) -> String {
    let e = interrupts::without_interrupts(|| {
        if n >= 0x1000 { WIN32_TABLE.lock().get(n as usize - 0x1000).map(|e| e.0) } else { TABLE.lock().get(n as usize).map(|e| e.0) }
    });
    e.filter(|s| !s.is_empty()).map(String::from).unwrap_or_else(|| alloc::format!("system call {n:#x}"))
}

fn dispatch(f: &mut NtFrame) -> u64 {
    let key = prof::key(f);
    let t = prof::enter();
    let r = dispatch_call(f);
    prof::leave(key, t);
    r
}

fn dispatch_call(f: &mut NtFrame) -> u64 {
    let n = f.regs.rax;
    if n == kuser::UNIX_CALL {
        return calls::unix_call(f) as u64;
    }
    // Our win32u.dll's display driver: the Zarus OS window calls (src/user/gui.rs).
    if (kuser::GUI_CALLS..kuser::GUI_CALLS + 0x100).contains(&n) {
        let funcs = crate::user::gui::FUNCS;
        let Some(&(name, func)) = funcs.get((n - kuser::GUI_CALLS) as usize) else { return STATUS_NOT_IMPLEMENTED as u64 };
        if !lock::allows_gui(lock::mine(), name) {
            return 0;
        }
        let rcx = f.regs.rcx;
        f.regs.rcx = f.regs.r10;
        let r = func(&mut f.regs);
        f.regs.rcx = rcx;
        return r;
    }
    if n == kuser::SET_CALLBACK_LANDING {
        with_nt(|p| p.callback_landing = f.regs.r10);
        return 0;
    }
    if n == kuser::SET_SERVER_ENTRY32 {
        with_nt(|p| p.server_entry32 = f.regs.r10);
        return 0;
    }
    if n == kuser::SET_UNIX_HALVES {
        with_nt(|p| p.unix_halves = f.regs.r10);
        return 0;
    }
    if n == kuser::SET_SERVER_ENTRY {
        with_nt(|p| p.server_entry = f.regs.r10);
        return 0;
    }
    if n == kuser::KILLED {
        crate::user::end_if_killed();
        crate::user::exit_thread(0xC000_013A);
    }
    let entry = interrupts::without_interrupts(|| {
        if n >= 0x1000 {
            WIN32_TABLE.lock().get(n as usize - 0x1000).cloned()
        } else {
            TABLE.lock().get(n as usize).cloned()
        }
    });
    let (name, handler) = entry.filter(|e| !e.0.is_empty()).unwrap_or(("a system call without a name", None));
    let (trace, lock) = with_nt(|p| (p.trace, p.lock)).unwrap_or_default();
    // Nt{Create,Open}X(*handle, access, OBJECT_ATTRIBUTES, ...): OBJ_INHERIT (2) in
    // the attributes makes the new handle inheritable (a child started with "inherit
    // handles" gets it).
    note_where(name, f, true);
    let made = if name.starts_with("NtCreate") || name.starts_with("NtOpen") { (arg(f, 0), arg(f, 2)) } else { (0, 0) };
    // Calls that can end a wait that has no key of its own (waits.rs): wake those
    // waiters after them (signal).
    let wakes = matches!(
        name,
        "NtFsControlFile" | "NtClose" | "NtResumeThread"
    );
    let status = match handler {
        Some(_) if !lock::allows(lock, name, f) => STATUS_ACCESS_DENIED,
        Some(h) => h(f),
        None => {
            let first = interrupts::without_interrupts(|| {
                let mut m = MISSING.lock();
                let new = !m.iter().any(|x| x == name);
                if new {
                    m.push(String::from(name));
                }
                new
            });
            if first || trace {
                crate::cprint!(crate::framebuffer::colors::DIM, "  [wine] {name} isn't there yet\n");
            }
            STATUS_NOT_IMPLEMENTED
        }
    };
    if wakes {
        signal();
    }
    // Questions we don't answer yet: show the first few (a program may stop on one).
    if status == 0xC000_0003 && !trace {
        let show = with_nt(|p| {
            p.exceptions_noted += 0x1_0000;
            p.exceptions_noted >> 16 <= 24
        })
        .unwrap_or(false);
        if show {
            crate::cprint!(crate::framebuffer::colors::DIM, "  [wine] {name}({:#x}, {:#x}, {:#x}, {:#x}, {:#x}): no such class here yet\n", arg(f, 0), arg(f, 1), arg(f, 2), arg(f, 3), arg(f, 4));
        }
    }
    // A failed one leaves no handle: Wine's kernelbase returns what is there as the
    // answer (CreateFileMapping gave a program a handle out of thin air).
    if status >= 0xC000_0000 && made.0 != 0 && matches!(name, "NtCreateSection" | "NtOpenSection" | "NtCreateEvent" | "NtOpenEvent" | "NtCreateMutant" | "NtOpenMutant" | "NtCreateSemaphore" | "NtOpenSemaphore" | "NtCreateTimer" | "NtOpenTimer" | "NtCreateJobObject" | "NtOpenJobObject" | "NtCreateIoCompletion" | "NtCreateKeyedEvent") {
        crate::user::write_user(made.0, &[0; 8]);
    }
    if status == 0 && made.0 != 0 && made.1 != 0 && name != "NtCreateUserProcess" {
        let inherit = crate::user::read_user(made.1 + 0x18, 4).is_some_and(|b| b[0] & 2 != 0);
        if inherit {
            if let Some(h) = crate::user::read_u64(made.0) {
                with_nt(|p| p.inherit.insert(h));
            }
        }
    }
    note_where(name, f, false);
    if trace {
        crate::cprint!(crate::framebuffer::colors::DIM, "  [nt] {}:{name}({:#x}, {:#x}, {:#x}, {:#x}, {:#x}, {:#x}) = {status:#x}\n", crate::user::current_pid(), arg(f, 0), arg(f, 1), arg(f, 2), arg(f, 3), arg(f, 4), arg(f, 5));
    }
    status as u64
}

/// Entry from a program: save the registers (and SSE state, which NtContinue may
/// replace), handle the call, return to the program.
#[unsafe(naked)]
pub extern "sysv64" fn nt_entry() {
    core::arch::naked_asm!(
        "push rax", "push rbx", "push rcx", "push rdx", "push rsi", "push rdi", "push rbp",
        "push r8", "push r9", "push r10", "push r11", "push r12", "push r13", "push r14", "push r15",
        "sub rsp, 512",
        "fxsave64 [rsp]",
        "ldmxcsr [rip+lz_mxcsr]",
        "mov rdi, rsp",
        "cld",
        "call {handler}",
        "fxrstor64 [rsp]",
        "add rsp, 512",
        "pop r15", "pop r14", "pop r13", "pop r12", "pop r11", "pop r10", "pop r9", "pop r8",
        "pop rbp", "pop rdi", "pop rsi", "pop rdx", "pop rcx", "pop rbx", "pop rax",
        "jmp {leave}",
        leave = sym crate::gates::leave,
        handler = sym nt_syscall,
    )
}

extern "sysv64" fn nt_syscall(f: &mut NtFrame) {
    if f.regs.cs & 3 != 3 {
        crate::crash::crash("NT system call from the kernel", format_args!("rip {:#x}", f.regs.rip));
    }
    interrupts::enable();
    crate::user::end_if_killed();
    let r = dispatch(f);
    // NtContinue and friends set every register themselves.
    if !calls::take_no_return_value() {
        f.regs.rax = r;
    }
    crate::user::end_if_killed();
    interrupts::disable();
}
