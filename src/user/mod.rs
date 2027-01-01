//! Apps: programs that run in user mode (ring 3), each in its own address space.
//!
//! An app can only see its own memory. It asks the kernel for everything else with a
//! system call (`int 0x80`, number in EAX). If it crashes, only the app is stopped and
//! the OS carries on.
//!
//! The first kind of app is a Windows .exe (see `pe.rs` and `win32.rs`): the loader
//! points each kernel32 import at a tiny stub, `mov eax, N; int 0x80; ret`, and the
//! kernel implements the function. Later this becomes Windows-style system calls under
//! user-mode DLLs (ours, then Wine's), and Linux runs in a VM next to it.
//!
//! App address space layout (1 TiB and up, see memory::paging):
//!   0x100_0000_0000 system call stubs (read + execute)
//!   0x100_0001_0000 TEB (thread block, GS points here), PEB, command line
//!   0x101_0000_0000 top of the stack (grows down, 1 MiB by default)
//!   0x102_0000_0000 process heap (HeapAlloc), grows as needed
//!   0x110_0000_0000 VirtualAlloc
//!   0x100_0002_0000 thread-local storage block (TEB+0x58 points at its slot array)
//!   0x180_0000_0000 the .exe, when it can't go where it asks to
//!   0x200_0000_0000 our DLLs (msvcrt.dll; user32.dll at 0x201_0000_0000)

pub mod files;
pub mod pe;
pub mod gui;
pub mod web;
pub mod modules;
pub mod applink;
pub mod draw;
pub mod filescalls;
pub mod settingscalls;
pub mod settingsfacts;
pub mod gallery;
pub mod edit;
pub mod play;
pub(crate) mod playnet;
pub mod storecalls;
pub mod extra;
pub mod faults;
pub mod sandbox;
pub mod camprog;
pub mod faceprog;
pub mod getprog;
pub mod helper;
pub mod scanner;
pub mod registry;
pub mod sockets;
pub mod threads;
pub mod win32;

use crate::memory::paging;
use crate::sched;
use alloc::collections::{BTreeMap, VecDeque};
use core::sync::atomic::{AtomicU64, Ordering};
use alloc::string::String;
use alloc::vec::Vec;
use spin::Mutex;
use x86_64::instructions::interrupts;

pub const STUBS: u64 = 0x100_0000_0000;
pub const STUBS_SIZE: u64 = 0x1_0000;
pub const TEB: u64 = 0x100_0001_0000;
pub const PEB: u64 = 0x100_0001_2000;
pub const CMDLINE_A: u64 = 0x100_0001_3000;
pub const CMDLINE_W: u64 = 0x100_0001_4000;
pub const MODULE_NAME_W: u64 = 0x100_0001_6000;
pub const TLS_BLOCK: u64 = 0x100_0002_0000;
/// Thread blocks of extra threads (8 KiB each).
pub const TEBS: u64 = 0x100_0100_0000;
pub const TEB_SIZE: u64 = 0x2000;
pub const MAX_THREADS: u64 = 1024;
pub const PROC_AREA_END: u64 = 0x100_0001_7000;
pub const STACK_TOP: u64 = 0x101_0000_0000;
pub const HEAP: u64 = 0x102_0000_0000;
pub const HEAP_LIMIT: u64 = 0x10A_0000_0000;
pub const VALLOC: u64 = 0x110_0000_0000;
pub const VALLOC_LIMIT: u64 = 0x170_0000_0000;
pub const IMAGE_BASE: u64 = 0x180_0000_0000;
pub const DLL_BASE: u64 = 0x200_0000_0000;
/// Our user32.dll (+ gdi32.dll).
pub const USER32_BASE: u64 = 0x201_0000_0000;

pub const SYSCALL_VECTOR: u8 = 0x80;

/// Registers of an app at a system call, as the entry code saved them.
#[repr(C)]
pub struct Frame {
    pub r15: u64,
    pub r14: u64,
    pub r13: u64,
    pub r12: u64,
    pub r11: u64,
    pub r10: u64,
    pub r9: u64,
    pub r8: u64,
    pub rbp: u64,
    pub rdi: u64,
    pub rsi: u64,
    pub rdx: u64,
    pub rcx: u64,
    pub rbx: u64,
    pub rax: u64,
    pub rip: u64,
    pub cs: u64,
    pub rflags: u64,
    pub rsp: u64,
    pub ss: u64,
}

pub struct Process {
    pub pid: u64,
    pub name: String,
    pub pml4: u64,
    pub image_base: u64,
    pub image_size: u64,
    pub imports: Vec<win32::Import>,
    /// Bump allocator state for HeapAlloc: next free byte, end of what's mapped.
    pub heap_next: u64,
    pub heap_mapped: u64,
    pub valloc_next: u64,
    /// Reserved VirtualAlloc ranges (start, size), so MEM_COMMIT inside them works.
    pub reserved: Vec<(u64, u64)>,
    /// Open files by handle.
    pub files: BTreeMap<u64, win32::OpenFile>,
    pub next_handle: u64,
    /// Events, mutexes, semaphores and thread handles, by handle.
    pub objects: BTreeMap<u64, threads::Object>,
    /// TlsAlloc slots in use (bit per slot, 64 slots in each TEB).
    pub tls_used: u64,
    /// The program's static TLS template (start, length, zero fill), for new threads.
    pub tls_template: Option<(u64, u64, u64)>,
    /// Memory it shares with another program (web.rs), held until its own is gone.
    pub shared: Vec<alloc::sync::Arc<crate::nt::files::SharedPages>>,
    /// Threads still running (kernel thread ids); the first is the main thread.
    pub threads: Vec<u64>,
    /// The programs it comes from: its starter, that one's starter and so on, the first
    /// one first. (All of them, as those in between may have ended.)
    pub starters: Vec<u64>,
    /// Processor time (time stamp counter ticks) of its ended threads, and the most
    /// `cycles` has answered: that never goes back.
    pub ended_tsc: u64,
    pub told_tsc: u64,
    /// Current folder on the stick ("" = top folder).
    pub cwd: String,
    /// DLLs loaded (ours and the program's), and where the next one goes.
    pub modules: Vec<modules::Module>,
    pub next_dll: u64,
    /// The folder holding the .exe on the stick (real path; "" = top folder).
    pub app_dir: String,
    /// Open FindFirstFile searches: remaining matches.
    pub finds: BTreeMap<u64, Vec<crate::fat::DirEntry>>,
    /// Thread blocks handed out so far (slot numbers of TEBS).
    pub next_teb: u64,
    /// Set by ExitProcess / a crash / End: the code the process ends with once its
    /// last thread is gone.
    pub exit_code: Option<u32>,
}

static PROCESSES: Mutex<BTreeMap<u64, Process>> = Mutex::new(BTreeMap::new());

// ---- The foreground program and its keyboard input ------------------------------------

/// Process id of the program the shell started and is waiting for (0: none). Lines
/// typed in the shell go to its standard input meanwhile.
static FOREGROUND: AtomicU64 = AtomicU64::new(0);
/// Whether the Terminal started it (else a command from a button or the PC did).
static FROM_TERMINAL: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
/// How the last foreground program ended (`$?` in the Terminal).
static LAST_CODE: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

pub fn last_code() -> u32 {
    LAST_CODE.load(Ordering::SeqCst)
}

/// Forget how the last one ended, before the Terminal starts something new.
pub fn clear_code() {
    LAST_CODE.store(0, Ordering::SeqCst);
}

/// Program `pid` (0: none any more) is the one the calling shell waits for.
pub fn set_foreground(pid: u64) {
    if pid != 0 {
        LAST_CODE.store(0, Ordering::SeqCst);
        FROM_TERMINAL.store(crate::term::speaking(), Ordering::SeqCst);
    }
    FOREGROUND.store(pid, Ordering::SeqCst);
}

/// A program the Terminal started is running in it.
pub fn terminal_foreground() -> bool {
    foreground() && FROM_TERMINAL.load(Ordering::SeqCst)
}

struct Stdin {
    bytes: VecDeque<u8>,
    /// ^Z typed: the next read returns "end of file".
    eof: bool,
}
static STDIN: Mutex<Stdin> = Mutex::new(Stdin { bytes: VecDeque::new(), eof: false });

pub fn foreground() -> bool {
    FOREGROUND.load(Ordering::SeqCst) != 0
}

/// A line typed while a program runs: its input. "^Z" alone = end of input (like
/// Ctrl+Z, Enter on Windows), "^C" alone = stop the program.
pub fn console_line(line: &str) {
    match line.trim() {
        "^C" | "^c" => stop_foreground(),
        "^Z" | "^z" => interrupts::without_interrupts(|| STDIN.lock().eof = true),
        _ => interrupts::without_interrupts(|| {
            let mut s = STDIN.lock();
            if s.bytes.len() < 64 * 1024 {
                s.bytes.extend(line.bytes());
                s.bytes.extend(b"\r\n");
            }
        }),
    }
}

/// The program that runs in the Terminal (0: none).
pub fn foreground_pid() -> u64 {
    FOREGROUND.load(Ordering::SeqCst)
}

/// Escape (or ^C): stop the foreground program.
pub fn stop_foreground() {
    let pid = FOREGROUND.load(Ordering::SeqCst);
    if pid != 0 && kill(pid) {
        crate::println!("[win] program {pid} stopped from the keyboard");
    }
}

/// Standard input for the calling program: waits for a typed line. Returns at most
/// `max` bytes; empty = end of input.
pub fn read_stdin(max: usize) -> Vec<u8> {
    loop {
        end_if_killed();
        let got = interrupts::without_interrupts(|| {
            let mut s = STDIN.lock();
            if !s.bytes.is_empty() {
                let n = max.min(s.bytes.len());
                return Some(s.bytes.drain(..n).collect());
            }
            if s.eof {
                s.eof = false;
                return Some(Vec::new());
            }
            None
        });
        if let Some(g) = got {
            return g;
        }
        sched::sleep_ms(10);
    }
}
/// Exit codes of apps that ended, until someone collects them with `wait`.
static FINISHED: Mutex<BTreeMap<u64, u32>> = Mutex::new(BTreeMap::new());

/// Which process each app thread belongs to (thread id -> process id).
static OWNER: Mutex<BTreeMap<u64, u64>> = Mutex::new(BTreeMap::new());

/// Process id of the calling thread (0 if it isn't an app thread).
pub fn current_pid() -> u64 {
    let tid = sched::current_id();
    interrupts::without_interrupts(|| OWNER.lock().get(&tid).copied().unwrap_or(0))
}

/// The calling program's name (e.g. "ctest.exe"), if the caller is a program.
pub fn current_name() -> Option<String> {
    with_process(|p| p.name.clone())
}

/// The calling program's name for the firewall. The browser's engine goes by the browser's
/// name: whatever is allowed or blocked for the browser holds for its engine.
pub fn net_name() -> String {
    with_process(|p| if web::is_engine(&p.app_dir, &p.name) { String::from(web::BROWSER) } else { p.name.clone() }).unwrap_or_default()
}

/// The folder program `pid` runs from (its own \\Apps\\NAME), if it is running.
pub fn app_dir_of(pid: u64) -> Option<String> {
    interrupts::without_interrupts(|| PROCESSES.lock().get(&pid).map(|p| p.app_dir.clone()))
}

/// Run `f` on the calling thread's process.
pub fn with_process<R>(f: impl FnOnce(&mut Process) -> R) -> Option<R> {
    let pid = current_pid();
    interrupts::without_interrupts(|| PROCESSES.lock().get_mut(&pid).map(f))
}

/// The calling thread's TEB (its GS base).
pub fn current_pml4() -> u64 {
    with_process(|p| p.pml4).unwrap_or(0)
}

pub fn current_teb() -> u64 {
    // SAFETY: reading GS base; the scheduler sets it for every app thread.
    unsafe { x86_64::registers::model_specific::Msr::new(0xC000_0101).read() }
}

/// Called by the scheduler right before it resumes app thread `tid` from `rsp`: if
/// its process was asked to end and the thread was interrupted in user mode, make it
/// continue at a stub that enters the kernel (and ends there). So even a thread that
/// never makes a system call can be ended. Must not allocate or block.
pub fn before_resume(tid: u64, rsp: u64) {
    let (Some(owner), Some(killed), Some(tids)) = (OWNER.try_lock(), KILLED.try_lock(), KILLED_TIDS.try_lock()) else { return };
    let Some(pid) = owner.get(&tid) else { return };
    if !killed.contains(pid) && !tids.contains(&tid) {
        return;
    }
    // Saved by the timer/yield entry code: 512 bytes of SSE state, 15 registers, then
    // the interrupt frame (RIP, CS, ...).
    let rip = (rsp + 512 + 15 * 8) as *mut u64;
    // SAFETY: `rsp` is the thread's saved state on its own kernel stack.
    unsafe {
        let cs = rip.add(1).read();
        if cs & 3 == 3 {
            match crate::nt::is_nt_process(*pid) {
                Some(true) => rip.write(crate::nt::kuser::KILL_STUB),
                Some(false) => rip.write(win32::KILL_STUB),
                None => {} // busy: next time
            }
        }
    }
}

/// Apps asked to end (Activity Monitor's End): each stops at its next system call.
static KILLED: Mutex<Vec<u64>> = Mutex::new(Vec::new());

/// Ask app `pid` to end. Returns false if no such app runs. It ends at its next
/// system call (console output, file access, sleep...), with exit code 0xC000013A
/// like a Ctrl+C on Windows.
pub fn kill(pid: u64) -> bool {
    let there = interrupts::without_interrupts(|| {
        if !PROCESSES.lock().contains_key(&pid) {
            return false;
        }
        let mut k = KILLED.lock();
        if !k.contains(&pid) {
            k.push(pid);
        }
        true
    });
    crate::nt::waits::wake_process(pid);
    wake_lazy(pid);
    there
}

/// End the sleep of program `pid`'s threads that rest (resting.rs).
pub fn wake_lazy(pid: u64) {
    let pml4 = interrupts::without_interrupts(|| PROCESSES.lock().get(&pid).map(|p| p.pml4));
    if let Some(pml4) = pml4.filter(|&p| p != 0) {
        sched::wake_lazy(pml4);
    }
}

/// What a program started by the calling one has as `Process::starters`.
pub fn line_of_descent() -> Vec<u64> {
    let me = current_pid();
    interrupts::without_interrupts(|| {
        PROCESSES.lock().get(&me).map(|p| {
            let mut line = p.starters.clone();
            line.push(me);
            line
        })
    })
    .unwrap_or_default()
}

/// The running programs that `pid` started, and those that they started.
pub fn children(pid: u64) -> Vec<u64> {
    interrupts::without_interrupts(|| PROCESSES.lock().values().filter(|p| p.starters.contains(&pid)).map(|p| p.pid).collect())
}

/// As kill, with the exit code the program then has (TerminateProcess).
pub fn kill_with(pid: u64, code: u32) -> bool {
    interrupts::without_interrupts(|| {
        if let Some(p) = PROCESSES.lock().get_mut(&pid) {
            p.exit_code.get_or_insert(code);
        }
    });
    kill(pid)
}

/// Single app threads asked to end (Activity Monitor's Threads tab).
static KILLED_TIDS: Mutex<Vec<u64>> = Mutex::new(Vec::new());

/// Ask one app thread to end (like TerminateThread). Returns false if it isn't an app
/// thread. The last thread of a program ending ends the program.
pub fn kill_thread(tid: u64) -> bool {
    let there = interrupts::without_interrupts(|| {
        if !OWNER.lock().contains_key(&tid) {
            return false;
        }
        let mut k = KILLED_TIDS.lock();
        if !k.contains(&tid) {
            k.push(tid);
        }
        true
    });
    crate::nt::waits::wake_thread(tid);
    there
}

/// A running Windows program as Activity Monitor shows it.
pub struct ProcInfo {
    pub pid: u64,
    pub name: String,
    /// Its threads (kernel thread ids); the first is the main thread.
    pub threads: Vec<u64>,
    /// Memory its address space uses, in bytes.
    pub mem: u64,
}

/// Every running Windows program with its threads and memory.
pub fn processes() -> Vec<ProcInfo> {
    interrupts::without_interrupts(|| {
        // Holding the lock keeps a program from being freed while its tables are read.
        let procs = PROCESSES.lock();
        procs
            .values()
            .map(|p| ProcInfo { pid: p.pid, name: p.name.clone(), threads: p.threads.clone(), mem: paging::user_bytes(p.pml4) })
            .collect()
    })
}

/// The processes of the browser's engine.
pub fn engine_processes() -> Vec<u64> {
    interrupts::without_interrupts(|| PROCESSES.lock().values().filter(|p| web::is_engine(&p.app_dir, &p.name)).map(|p| p.pid).collect())
}

/// The threads (kernel ids) of program `pid`.
pub fn threads_of(pid: u64) -> Vec<u64> {
    interrupts::without_interrupts(|| PROCESSES.lock().get(&pid).map(|p| p.threads.clone()).unwrap_or_default())
}

/// Was the calling thread asked to end? (For long waits that end it themselves.)
pub fn asked_to_end() -> bool {
    let (tid, pid) = (sched::current_id(), current_pid());
    interrupts::without_interrupts(|| KILLED_TIDS.lock().contains(&tid) || KILLED.lock().contains(&pid))
}

/// End the calling thread now if its process was asked to end.
pub fn end_if_killed() {
    let tid = sched::current_id();
    let alone = interrupts::without_interrupts(|| {
        let mut k = KILLED_TIDS.lock();
        let hit = k.contains(&tid);
        k.retain(|t| *t != tid);
        hit
    });
    if alone {
        exit_thread(0xC000_013A);
    }
    let pid = current_pid();
    let hit = interrupts::without_interrupts(|| KILLED.lock().contains(&pid));
    if hit {
        exit_current(0xC000_013A);
    }
}

/// List of running apps: (pid, name).
/// Every program's (pid, address space).
pub fn address_spaces() -> Vec<(u64, u64)> {
    interrupts::without_interrupts(|| PROCESSES.lock().values().map(|p| (p.pid, p.pml4)).collect())
}

/// Is `addr` in the part of the address space programs use?
pub fn is_app_address(addr: u64) -> bool {
    // (A 32-bit program also has its low blocks: ask about the loaded address space.)
    (paging::USER_START..paging::USER_END).contains(&addr)
        || paging::user_va(x86_64::registers::control::Cr3::read().0.start_address().as_u64(), addr)
}

pub fn list() -> Vec<(u64, String)> {
    interrupts::without_interrupts(|| PROCESSES.lock().values().map(|p| (p.pid, p.name.clone())).collect())
}

/// Start a Windows .exe from its bytes. Returns its process id right away; the
/// program loads and runs on its own thread. `wait` collects its exit code.
#[allow(dead_code)] // for callers without a folder
pub fn start_exe(name: &str, image: Vec<u8>, command_line: String) -> u64 {
    start_exe_in(name, image, command_line, String::new())
}

/// As `start_exe`, for a program in folder `app_dir` of the stick (its DLLs are there).
pub fn start_exe_in(name: &str, image: Vec<u8>, command_line: String, app_dir: String) -> u64 {
    let name = String::from(name);
    sched::spawn(move || run_exe(name, image, command_line, app_dir, false))
}

/// As `start_exe`, for one of our own programs from \ZARUS\ (`image`: as sysfiles.rs keeps
/// it): checked for malware the first time only, not at every start.
pub fn start_own(name: &'static str, image: &'static [u8], command_line: String) -> u64 {
    sched::spawn(move || {
        if let Err(e) = crate::malscan::guard_own(name, image) {
            crate::println!("{e}");
            finish(sched::current_id(), crate::malscan::STATUS_VIRUS_INFECTED);
            return;
        }
        run_exe(String::from(name), image.to_vec(), command_line, String::new(), true)
    })
}

/// App `pid`'s exit code if it has ended (without taking it, as wait does).
pub fn finished_code(pid: u64) -> Option<u32> {
    interrupts::without_interrupts(|| FINISHED.lock().get(&pid).copied())
}

/// Block until app `pid` ends; returns its exit code.
pub fn wait(pid: u64) -> u32 {
    loop {
        if let Some(code) = interrupts::without_interrupts(|| FINISHED.lock().remove(&pid)) {
            return code;
        }
        sched::sleep_lazy(10, 32);
    }
}

fn run_exe(name: String, image: Vec<u8>, command_line: String, app_dir: String, checked: bool) {
    // In a function of its own, so that all it held is freed before the thread leaves
    // for the program: it never comes back here.
    if let Some((start, stack)) = set_up_exe(name, image, command_line, app_dir, checked) {
        // SAFETY: the entry point and stack were just set up in this address space.
        unsafe { enter_user(start, stack, 0) }
    }
}

/// Load the program into a new process of the calling thread: its entry point and stack
/// (None: it couldn't start, already told).
fn set_up_exe(name: String, image: Vec<u8>, command_line: String, app_dir: String, checked: bool) -> Option<(u64, u64)> {
    crate::swap::start();
    let pid = sched::current_id();
    // Known malware never runs (malscan.rs).
    let path = if app_dir.is_empty() || name.contains('\\') { name.clone() } else { alloc::format!("{app_dir}\\{name}") };
    if !checked && let Err(e) = crate::malscan::guard(&path, &image) {
        crate::println!("{e}");
        finish(pid, crate::malscan::STATUS_VIRUS_INFECTED);
        return None;
    }
    let Some(pml4) = paging::new_address_space() else {
        crate::println!("{name}: out of memory");
        finish(pid, 0xC000_0017);
        return None;
    };
    // Load the app's address space on this thread now, so the loader can copy into it.
    sched::set_user_context(pml4, sched::current_stack_top(), TEB);
    interrupts::without_interrupts(|| OWNER.lock().insert(pid, pid));
    let mut imports = Vec::new();
    // The program and its DLLs (modules.rs): ours from \ZARUS\, its own from its folder.
    let mut linker = modules::Linker::new(pml4, app_dir.clone(), Vec::new(), modules::DLLS_START, modules::Binder::Start(&mut imports));
    let loaded = win32::prepare(pml4).and_then(|()| pe::load(&image, pml4, IMAGE_BASE, &mut |dll, func| linker.resolve(dll, func)));
    let dll_err = linker.error.take();
    let inits = core::mem::take(&mut linker.inits);
    let linked_modules = core::mem::take(&mut linker.modules);
    let next_dll = linker.next;
    drop(linker);
    let loaded = match (loaded, dll_err) {
        (Ok(l), None) => l,
        (Err(e), _) | (_, Some(e)) => {
            crate::println!("{name}: can't run it: {e}");
            leave_address_space(pml4);
            finish(pid, 0xC000_007B); // STATUS_INVALID_IMAGE_FORMAT
            return None;
        }
    };
    drop(image);
    // Loaded: from here on this thread is the program (term.rs).
    crate::term::program_starts(pid);
    let module_path = if app_dir.is_empty() { name.clone() } else { alloc::format!("{app_dir}\\{name}") };
    let (start_rip, stack_rsp, tls_template) = match win32::setup(pml4, pid, &module_path, &command_line, &loaded, &inits) {
        Ok(v) => v,
        Err(e) => {
            crate::term::program_note(&alloc::format!("{name}: can't start it: {e}\n"));
            leave_address_space(pml4);
            finish(pid, 0xC000_0017);
            return None;
        }
    };
    interrupts::without_interrupts(|| {
        PROCESSES.lock().insert(
            pid,
            Process {
                pid,
                name,
                pml4,
                image_base: loaded.base,
                image_size: loaded.size,
                imports,
                heap_next: HEAP,
                heap_mapped: HEAP,
                valloc_next: VALLOC,
                reserved: Vec::new(),
                files: BTreeMap::new(),
                next_handle: 0x100,
                objects: BTreeMap::new(),
                tls_used: 0,
                tls_template,
                threads: alloc::vec![pid],
                starters: Vec::new(),
                ended_tsc: 0,
                told_tsc: 0,
                next_teb: 0,
                exit_code: None,
                cwd: app_dir.clone(),
                modules: linked_modules,
                next_dll,
                app_dir,
                finds: BTreeMap::new(),
                shared: Vec::new(),
            },
        )
    });
    Some((start_rip, stack_rsp))
}

/// Register the calling thread as the first thread of a new process (programs started
/// by something other than run_exe: the NT personality, src/nt/process.rs).
pub fn register_process(pid: u64, name: String, pml4: u64, image_base: u64, image_size: u64) {
    interrupts::without_interrupts(|| {
        OWNER.lock().insert(pid, pid);
        PROCESSES.lock().insert(
            pid,
            Process {
                pid,
                name,
                pml4,
                image_base,
                image_size,
                imports: Vec::new(),
                heap_next: HEAP,
                heap_mapped: HEAP,
                valloc_next: VALLOC,
                reserved: Vec::new(),
                files: BTreeMap::new(),
                next_handle: 0x100,
                objects: BTreeMap::new(),
                tls_used: 0,
                tls_template: None,
                threads: alloc::vec![pid],
                starters: Vec::new(),
                ended_tsc: 0,
                told_tsc: 0,
                next_teb: 0,
                exit_code: None,
                cwd: String::new(),
                modules: Vec::new(),
                next_dll: modules::DLLS_START,
                app_dir: String::new(),
                finds: BTreeMap::new(),
                shared: Vec::new(),
            },
        );
    });
}

/// Give up a half-built process's address space (start-up failed).
pub fn abandon_start(pml4: u64) {
    leave_address_space(pml4);
}

/// Report the end of a process that never ran (start-up failed).
pub fn finish_failed(pid: u64, code: u32) {
    finish(pid, code);
}

fn leave_address_space(pml4: u64) {
    sched::set_user_context(0, 0, 0);
    interrupts::without_interrupts(|| OWNER.lock().remove(&sched::current_id()));
    paging::free_address_space(pml4);
}

fn finish(pid: u64, code: u32) {
    // A Windows program started by another (its helper processes): say how it ended,
    // since nothing else shows it.
    if crate::nt::is_child_process(pid) {
        let name = interrupts::without_interrupts(|| PROCESSES.lock().get(&pid).map(|p| p.name.clone())).unwrap_or_default();
        crate::cprint!(crate::framebuffer::colors::DIM, "  [wine] helper {name} ({pid}) ended with code {code:#x}\n");
    }
    crate::term::program_ended(pid);
    crate::nt::process_ended(pid);
    sockets::process_ended(pid);
    registry::process_ended(pid);
    sandbox::process_ended(pid);
    interrupts::without_interrupts(|| FINISHED.lock().insert(pid, code));
    crate::nt::waits::signal(crate::nt::waits::process_key(pid));
}

/// End the calling app (ExitProcess, a crash, End): its other threads end at their
/// next system call or time slice; the process ends with `code`.
pub fn exit_current(code: u32) -> ! {
    interrupts::enable();
    let pid = current_pid();
    interrupts::without_interrupts(|| {
        if let Some(p) = PROCESSES.lock().get_mut(&pid) {
            p.exit_code.get_or_insert(code);
        }
        let mut k = KILLED.lock();
        if !k.contains(&pid) {
            k.push(pid);
        }
    });
    crate::nt::waits::wake_process(pid);
    exit_thread(code)
}

/// Processor time program `pid` has used, all its threads together, in time stamp counter
/// ticks (0: it isn't running). Never less than an earlier answer.
pub fn cycles(pid: u64) -> u64 {
    let of = |f: &mut dyn FnMut(&mut Process) -> u64| interrupts::without_interrupts(|| PROCESSES.lock().get_mut(&pid).map_or(0, f));
    let pml4 = of(&mut |p| p.pml4);
    if pml4 == 0 {
        return 0;
    }
    let living = sched::run_tsc_of(pml4);
    of(&mut |p| {
        p.told_tsc = p.told_tsc.max(living + p.ended_tsc);
        p.told_tsc
    })
}

/// End the calling app thread. The last thread out frees the process.
pub fn exit_thread(code: u32) -> ! {
    interrupts::enable();
    let tid = sched::current_id();
    let pid = current_pid();
    crate::nt::waits::forget(tid);
    crate::nt::calls::forget_keyed(tid);
    crate::nt::forget_where(tid);
    threads::thread_ended(tid, code);
    let ran = sched::current_run_tsc();
    let last = interrupts::without_interrupts(|| {
        OWNER.lock().remove(&tid);
        KILLED_TIDS.lock().retain(|t| *t != tid);
        let mut procs = PROCESSES.lock();
        let p = procs.get_mut(&pid)?;
        p.threads.retain(|t| *t != tid);
        p.ended_tsc += ran;
        if !p.threads.is_empty() {
            return None;
        }
        let p = procs.remove(&pid)?;
        KILLED.lock().retain(|k| *k != pid);
        Some(p)
    });
    sched::set_user_context(0, 0, 0);
    if let Some(p) = last {
        gui::process_ending(pid);
        paging::free_address_space(p.pml4);
        finish(pid, p.exit_code.unwrap_or(code));
    }
    sched::exit()
}

/// Register a new app thread of the calling process (before it runs).
pub fn add_thread(tid: u64) {
    let pid = current_pid();
    interrupts::without_interrupts(|| {
        OWNER.lock().insert(tid, pid);
        if let Some(p) = PROCESSES.lock().get_mut(&pid) {
            p.threads.push(tid);
        }
    });
}

/// The address space of process `pid`, if it's still running.
pub fn pml4_of_thread(tid: u64) -> Option<u64> {
    interrupts::without_interrupts(|| {
        let pid = *OWNER.lock().get(&tid)?;
        PROCESSES.lock().get(&pid).map(|p| p.pml4)
    })
}

/// The CPU raised an exception while an app was running: stop the app, not the OS.
pub fn fault(what: &str, rip: u64, detail: core::fmt::Arguments) -> ! {
    interrupts::enable();
    let name = with_process(|p| {
        let offset = if rip >= p.image_base && rip < p.image_base + p.image_size {
            alloc::format!(" (in the .exe at +{:#x})", rip - p.image_base)
        } else if let Some((m, off)) = crate::nt::module_at(rip) {
            alloc::format!(" (in {m} at +{off:#x})")
        } else {
            String::new()
        };
        (p.name.clone(), offset)
    });
    let (name, offset) = name.unwrap_or_default();
    crate::term::program_note(&alloc::format!("{name} crashed: {what} at {rip:#x}{offset}{detail}. The app was stopped; the OS is fine.\n"));
    exit_current(0xC000_0005) // STATUS_ACCESS_VIOLATION
}

/// Jump to user mode at `rip` with stack `rsp` (and RCX = `rcx`). Never returns: the
/// app comes back into the kernel only through interrupts and system calls.
///
/// # Safety
/// The current address space must have the app mapped at `rip` and `rsp`.
pub unsafe fn enter_user(rip: u64, rsp: u64, rcx: u64) -> ! {
    // Interrupts stay off until iretq loads the app's flags (IF on), so the kernel
    // stack top set as rsp0 can't be used under us.
    interrupts::disable();
    // SAFETY: builds an interrupt return frame for ring 3 and clears every register
    // so nothing of the kernel leaks into the app.
    unsafe {
        core::arch::asm!(
            // User data segments in DS/ES too: 32-bit programs (WoW64) read them back
            // as the selectors their 32-bit code runs with.
            "mov ds, {ss:x}",
            "mov es, {ss:x}",
            "push {ss}",
            "push {usp}",
            "push 0x202",
            "push {cs}",
            "push {rip}",
            "xor eax, eax", "xor ebx, ebx", "xor edx, edx", "xor esi, esi", "xor edi, edi", "xor ebp, ebp",
            "xor r8d, r8d", "xor r9d, r9d", "xor r10d, r10d", "xor r11d, r11d",
            "xor r12d, r12d", "xor r13d, r13d", "xor r14d, r14d", "xor r15d, r15d",
            "jmp {leave}",
            leave = sym crate::gates::leave,
            ss = in(reg) crate::gdt::USER_DATA as u64,
            usp = in(reg) rsp,
            cs = in(reg) crate::gdt::USER_CODE as u64,
            rip = in(reg) rip,
            in("rcx") rcx,
            options(noreturn)
        )
    }
}

/// Entry code for `int 0x80`: save the app's registers, call `syscall`, restore them
/// (with RAX = the result) and return to the app.
#[unsafe(naked)]
pub extern "sysv64" fn syscall_entry() {
    core::arch::naked_asm!(
        "push rax", "push rbx", "push rcx", "push rdx", "push rsi", "push rdi", "push rbp",
        "push r8", "push r9", "push r10", "push r11", "push r12", "push r13", "push r14", "push r15",
        // The program's floating point settings aside, the kernel's in (gates.rs).
        "sub rsp, 8",
        "stmxcsr [rsp]",
        "ldmxcsr [rip+lz_mxcsr]",
        "lea rdi, [rsp+8]",
        "cld",
        "call {dispatch}",
        "ldmxcsr [rsp]",
        "add rsp, 8",
        "pop r15", "pop r14", "pop r13", "pop r12", "pop r11", "pop r10", "pop r9", "pop r8",
        "pop rbp", "pop rdi", "pop rsi", "pop rdx", "pop rcx", "pop rbx", "pop rax",
        "jmp {leave}",
        leave = sym crate::gates::leave,
        dispatch = sym syscall,
    )
}

extern "sysv64" fn syscall(frame: &mut Frame) {
    if frame.cs & 3 != 3 {
        crate::crash::crash("System call from the kernel", format_args!("rip {:#x}", frame.rip));
    }
    // A system call may take a while (printing, sleeping): let other threads run.
    interrupts::enable();
    end_if_killed();
    if crate::nt::lock::mine() != crate::nt::lock::Lock::None {
        // This way in is for our own programs; a locked one has no business here.
        crate::nt::lock::refused("a call past Windows");
        exit_current(0xC000_0022);
    }
    frame.rax = win32::call(frame.rax as u32, frame);
    end_if_killed();
    interrupts::disable();
}

/// Copy bytes out of the calling app's memory, if it really is the app's.
pub fn read_user(addr: u64, len: u64) -> Option<Vec<u8>> {
    let pml4 = with_process(|p| p.pml4)?;
    if len > 64 * 1024 * 1024 || !paging::user_range_ok(pml4, addr, len, false) {
        return None;
    }
    // A program can ask for a big copy: if the kernel heap can't hold it, the call
    // fails instead of the kernel stopping.
    let mut v = Vec::new();
    v.try_reserve_exact(len as usize).ok()?;
    // SAFETY: checked above: mapped, user accessible, in the loaded address space.
    v.extend_from_slice(unsafe { core::slice::from_raw_parts(addr as *const u8, len as usize) });
    Some(v)
}

/// Copy bytes into the calling app's memory, if it really is the app's (and writable).
pub fn write_user(addr: u64, data: &[u8]) -> bool {
    let Some(pml4) = with_process(|p| p.pml4) else { return false };
    if !paging::user_range_ok(pml4, addr, data.len() as u64, true) {
        return false;
    }
    // SAFETY: checked above.
    unsafe { core::ptr::copy_nonoverlapping(data.as_ptr(), addr as *mut u8, data.len()) };
    true
}

pub fn read_u64(addr: u64) -> Option<u64> {
    read_user(addr, 8).map(|b| u64::from_le_bytes(b.try_into().unwrap()))
}

pub fn write_u32(addr: u64, v: u32) -> bool {
    write_user(addr, &v.to_le_bytes())
}

pub fn write_u64(addr: u64, v: u64) -> bool {
    write_user(addr, &v.to_le_bytes())
}

/// Read a NUL-terminated string (bytes) from the app, at most `max` long.
pub fn read_cstr(addr: u64, max: usize) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    while out.len() < max {
        let b = read_user(addr + out.len() as u64, 1)?[0];
        if b == 0 {
            return Some(out);
        }
        out.push(b);
    }
    Some(out)
}

/// Built-in test programs: hello.exe (Rust, kernel32 only; apps/hello-win),
/// ctest.exe (C, MinGW + msvcrt; apps/ctest) and wintest.exe (a windowed C program,
/// user32 + gdi32; apps/wintest).
/// All are files on the stick (\ZARUS\HELLO.EXE, CTEST.EXE, WINTEST.EXE).
fn built_in() -> [(&'static str, &'static [u8]); 5] {
    use crate::sysfiles::{bytes, CTEST, CXXTEST, HELLO, SEHTEST, WINTEST};
    [("hello", bytes(HELLO)), ("ctest", bytes(CTEST)), ("wintest", bytes(WINTEST)), ("cxxtest", bytes(CXXTEST)), ("sehtest", bytes(SEHTEST))]
}

/// `win` shell command: run a Windows program and wait for it.
///   win hello [args]       our built-in test program
///   win NAME.EXE [args]    a program from the top folder of the USB stick
pub fn shell_command(args: &str) {
    let args = args.trim();
    // "a path with spaces" [args]
    let (prog, rest) = match args.strip_prefix('"').and_then(|a| a.split_once('"')) {
        Some((p, r)) => (p, r),
        None => args.split_once(' ').unwrap_or((args, "")),
    };
    if prog == "kill" {
        // win kill PID|NAME: end a running program (as Activity Monitor's End does).
        let what = rest.trim();
        let found: Vec<(u64, String)> = list().into_iter().filter(|(pid, n)| what.parse::<u64>().ok() == Some(*pid) || n.eq_ignore_ascii_case(what) || n.strip_suffix(".exe").is_some_and(|s| s.eq_ignore_ascii_case(what))).collect();
        if found.is_empty() {
            crate::println!("win kill: no running program '{what}' (win lists them)");
        }
        for (pid, n) in found {
            crate::println!("ending {n} (process {pid})");
            kill(pid);
        }
        return;
    }
    if prog.is_empty() {
        // (The image for everybody comes without them.)
        if built_in().iter().any(|(_, b)| !b.is_empty()) {
            crate::println!("win hello [args]      built-in test program (win hello crash|kernel|code|missing|spin misbehave on purpose)");
            crate::println!("win ctest [args]      built-in C test program (printf, qsort, a file on the stick; exit code = first arg)");
            crate::println!("win wintest          built-in windowed test program (buttons, text box, drawing, message boxes)");
            crate::println!("win cxxtest / sehtest   built-in exception tests (C++ throw/catch; C __try/__except and caught crashes)");
        }
        crate::println!("win kill PID|NAME    end a running program");
        crate::println!("win PATH\\NAME.EXE [args]   run a 64-bit Windows console program from the USB stick (C:\\ = its top folder)");
        for (pid, name) in list() {
            crate::println!("running: {name} (process {pid})");
        }
        return;
    }
    let stem = prog.strip_suffix(".exe").or_else(|| prog.strip_suffix(".EXE")).unwrap_or(prog);
    let built_in = built_in().into_iter().find(|(n, b)| n.eq_ignore_ascii_case(stem) && !b.is_empty());
    let mut app_dir = String::new();
    let mut real_path = String::new();
    let (name, image) = if let Some((n, bytes)) = built_in {
        (alloc::format!("{n}.exe"), bytes.to_vec())
    } else {
        let mut file = String::from(prog);
        if !file.contains('.') {
            file.push_str(".exe");
        }
        let data = files::stick_path(&file, false)
            .map_err(|_| alloc::format!("{file}: not a path this OS can open"))
            .and_then(|p| match files::read_file(&p) {
                Ok(Some(d)) => {
                    app_dir = modules::dir_of(&p);
                    real_path = p.clone();
                    Ok(d)
                }
                Ok(None) => Err(alloc::format!("{file} isn't on the stick")),
                Err(_) => Err(alloc::format!("{file}: can't read it from the stick")),
            });
        match data {
            Ok(d) => (String::from(file.rsplit(['\\', '/']).next().unwrap_or(&file)).to_ascii_lowercase(), d),
            Err(e) => {
                crate::println!("{e}");
                LAST_CODE.store(127, Ordering::SeqCst);
                return;
            }
        }
    };
    // 32-bit programs run only on Wine (WoW64), and so do programs with a Wine launch
    // profile (Chromium browsers): start them there, in their own window.
    let profiled = built_in.is_none() && crate::nt::profiles::needs_wine(&name);
    if built_in.is_none() && (profiled || crate::nt::wow64::is_pe32(&image)) {
        drop(image);
        if !crate::desktop::storeapp::wine_or_offer() {
            crate::println!("{name} needs an add-on to run: get \"Windows programs\" in zStore");
            LAST_CODE.store(127, Ordering::SeqCst);
            return;
        }
        let t0 = crate::time::uptime_ms();
        let args = crate::nt::profiles::with_options(&name, rest);
        let pid = crate::nt::process::start(&real_path, &args, &app_dir);
        crate::println!("started {name} on Wine ({}process {pid})", if profiled { "" } else { "32-bit, " });
        sched::spawn(move || {
            crate::term::hush();
            let code = wait(pid);
            crate::cprint!(crate::framebuffer::colors::DIM, "[{name} ended with code {code:#x} after {} ms]\n", crate::time::uptime_ms() - t0);
        });
        return;
    }
    let quoted = if name.contains(' ') { alloc::format!("\"{name}\"") } else { name.clone() };
    let command_line = if rest.trim().is_empty() { quoted } else { alloc::format!("{quoted} {}", rest.trim()) };
    let started = crate::time::uptime_ms();
    if is_windowed(&image) {
        // A windowed program runs on its own: the shell is free at once, and says when
        // it ends.
        let pid = start_exe_in(&name, image, command_line, app_dir.clone());
        crate::println!("started {name} (process {pid}); it runs in its own window");
        sched::spawn(move || {
            crate::term::hush();
            let code = wait(pid);
            crate::cprint!(
                crate::framebuffer::colors::DIM,
                "[{name} ended with code {code:#x} after {} ms]\n",
                crate::time::uptime_ms() - started
            );
        });
        return;
    }
    interrupts::without_interrupts(|| *STDIN.lock() = Stdin { bytes: VecDeque::new(), eof: false });
    let pid = start_exe_in(&name, image, command_line, app_dir.clone());
    // The shell keeps reading keys (they become the program's input) until a helper
    // thread has seen the program end.
    set_foreground(pid);
    sched::spawn(move || {
        crate::term::hush();
        let code = wait(pid);
        LAST_CODE.store(code, Ordering::SeqCst);
        FOREGROUND.store(0, Ordering::SeqCst);
        crate::cprint!(
            crate::framebuffer::colors::DIM,
            "[{name} ended with code {code:#x} after {} ms]\n",
            crate::time::uptime_ms() - started
        );
    });
}

/// A GUI program (PE subsystem 2), as opposed to a console one.
fn is_windowed(image: &[u8]) -> bool {
    let rd16 = |at: usize| image.get(at..at + 2).map(|b| u16::from_le_bytes([b[0], b[1]]));
    let Some(pe) = image.get(0x3C..0x40).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize) else { return false };
    rd16(pe + 24 + 68) == Some(2)
}
