//! Starting a program the Windows way, on Wine's ntdll.
//!
//! What Windows' kernel (and Wine's unix side) does before a program's first
//! instruction: map ntdll and the .exe, build the PEB, the first thread's TEB and
//! stack, and the process parameters (command line, environment, current folder,
//! standard handles); then start the thread in ntdll's LdrInitializeThunk with a
//! CONTEXT that says where to go once the loader is done (RtlUserThreadStart -> the
//! program's entry point). ntdll's loader takes it from there: it loads kernel32 and
//! everything else the program imports through our system calls.

use super::*;
use crate::memory::paging;

/// The first thread's TEB until its own is made, and the PEB while there is none.
pub const TEB: u64 = crate::user::TEB;
pub const PEB: u64 = 0x100_0002_0000;
/// Where ntdll goes (Windows keeps it high too): somewhere in the 512 GiB from here.
const NTDLL_BASE: u64 = 0x7F00_0000_0000;
const STACK_SIZE: u64 = 1 << 20;
/// The 64-bit stack of a 32-bit program's main thread.
pub const WOW_STACK64: u64 = 8 << 20;

/// `wine NAME.EXE [args]` (add -t first to see every system call).
/// Wine debug channels to turn fully on (`wine -d a,b`), for the programs started next.
static DEBUG_CHANNELS: spin::Mutex<String> = spin::Mutex::new(String::new());

/// Was `name` among the `wine -d` channels (our own ones start with "lz")?
pub fn debug_has(name: &str) -> bool {
    DEBUG_CHANNELS.lock().split(',').any(|c| c.trim() == name)
}

pub fn command(args: &str) {
    let mut args = args.trim();
    let mut trace = false;
    let mut channels = String::new();
    let mut behind = false;
    loop {
        if let Some(rest) = args.strip_prefix("-b ") {
            args = rest.trim();
            behind = true;
        } else if let Some(rest) = args.strip_prefix("-t ") {
            args = rest.trim();
            trace = true;
        } else if let Some(rest) = args.strip_prefix("-d ") {
            let (c, r) = rest.trim().split_once(' ').unwrap_or((rest.trim(), ""));
            channels = String::from(c);
            args = r.trim();
        } else {
            break;
        }
    }
    *DEBUG_CHANNELS.lock() = channels;
    if args.is_empty() {
        crate::println!("wine [-t] [-b] [-d CHANNELS] NAME.EXE [args]   run a Windows program on Wine's own DLLs; -t lists its system calls; -b runs it in the background; -d ole,combase turns on Wine's own messages for those parts (also in programs it starts)");
        return;
    }
    let (prog, rest) = args.split_once(' ').unwrap_or((args, ""));
    let mut file = String::from(prog);
    if !file.contains('.') {
        file.push_str(".exe");
    }
    let path: String = file.replace('/', "\\").trim_start_matches('\\').trim_start_matches("c:\\").trim_start_matches("C:\\").into();
    let rest = super::profiles::with_options(&path, rest);
    let pid = crate::sched::spawn(move || run(path, rest, trace));
    if behind {
        // The command line is free at once (for `ntwhere` and friends meanwhile).
        crate::sched::spawn(move || {
            let code = crate::user::wait(pid);
            crate::println!("[{file} ended with code {code:#x}]");
        });
        return;
    }
    // Typed in the Terminal: Ctrl+C there stops it.
    let typed = crate::term::speaking();
    if typed {
        crate::user::set_foreground(pid);
    }
    let code = crate::user::wait(pid);
    if typed {
        crate::user::set_foreground(0);
    }
    crate::println!("[{file} ended with code {code:#x}]");
}

fn fail(_pid: u64, what: &str) -> ! {
    crate::term::program_note(&alloc::format!("wine: {what}\n"));
    crate::user::exit_current(0xC000_0001)
}

fn read(path: &str) -> Option<Vec<u8>> {
    crate::user::files::read_file(path).ok().flatten()
}

fn w(addr: u64, data: &[u8]) {
    crate::user::write_user(addr, data);
}
fn w64(addr: u64, v: u64) {
    write_u64(addr, v);
}
fn w32(addr: u64, v: u32) {
    write_u32(addr, v);
}

/// Write a UNICODE_STRING at `at` whose text is at `buf`.
fn unicode_string(at: u64, buf: u64, text_len: usize) {
    let mut b = [0u8; 16];
    b[0..2].copy_from_slice(&(text_len as u16).to_le_bytes());
    b[2..4].copy_from_slice(&(text_len as u16 + 2).to_le_bytes());
    b[8..16].copy_from_slice(&buf.to_le_bytes());
    w(at, &b);
}

/// Start setup program `path` (stick path) for an install into folder `dir`
/// ("Apps\\NAME"): sandboxed as user::sandbox::set_setup says, and the registry keys
/// it makes go into that program's record. Returns its process id (user::wait it).
pub fn start_setup(path: &str, args: &str, dir: &str, jail: &str) -> u64 {
    let l = Launch { folder: Some(String::from(dir)), setup: Some((String::from(path), String::from(dir), String::from(jail))), ..Launch::default() };
    let (path, args) = (String::from(path), String::from(args));
    let trace = TRACE_SETUP.swap(false, core::sync::atomic::Ordering::Relaxed);
    crate::sched::spawn(move || run_as(path, args, trace, l))
}

/// `install -t FILE`: list the next setup program's system calls (and its helpers').
pub static TRACE_SETUP: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// How a program is started beyond its file and arguments.
#[derive(Default, Clone)]
pub struct Launch {
    /// Its folder (\\Apps\\NAME): registry keys it makes go into that program's record.
    pub folder: Option<String>,
    /// Run in a setup's sandbox: (setup file, install folder, private folder).
    pub setup: Option<(String, String, String)>,
    /// The path the program sees for itself, when not its stick path (C:\\ = its
    /// private folder), without "C:\\".
    pub view: Option<String>,
    /// The whole command line, as its starter gave it.
    pub cmdline: Option<String>,
    /// Handles it inherits from its starter, at the same numbers.
    pub handles: Vec<(u64, super::Object)>,
    /// Started by another Windows program (NtCreateUserProcess).
    pub child: bool,
    /// Who started it (user::Process::starters).
    pub starters: Vec<u64>,
    /// The starter's answers to the sandbox questions (user::sandbox::answers).
    pub answers: crate::user::sandbox::Answers,
    /// What it may ask for at all.
    pub lock: super::lock::Lock,
}

/// NtCreateUserProcess: start `path` (stick path) as a child of the calling program.
pub fn start_child(path: &str, l: Launch) -> u64 {
    let path = String::from(path);
    // Its console is its starter's (the Terminal, or none).
    let shown = crate::term::owns(crate::user::current_pid());
    crate::sched::spawn(move || {
        if shown {
            crate::term::own(crate::sched::current_id());
        }
        run_as(path, String::new(), false, l)
    })
}

/// Start program `path` (stick path) from its folder `app_dir` (an installed program's
/// \\Apps\\NAME, or where it is): how 32-bit programs run, which only run on Wine.
pub fn start(path: &str, args: &str, app_dir: &str) -> u64 {
    let l = Launch { folder: Some(String::from(app_dir)), ..Launch::default() };
    let (path, args) = (String::from(path), String::from(args));
    crate::sched::spawn(move || run_as(path, args, false, l))
}

/// Start the browser's engine (user::web), with these answers to the sandbox questions.
pub fn start_engine(path: &str, answers: crate::user::sandbox::Answers, starters: Vec<u64>) -> u64 {
    let path = String::from(path);
    let folder = path.rsplit_once('\\').map(|(d, _)| String::from(d));
    let l = Launch { folder, answers, starters, ..Launch::default() };
    crate::sched::spawn(move || run_as(path, String::new(), false, l))
}

fn run(path: String, args: String, trace: bool) {
    run_as(path, args, trace, Launch::default())
}

fn run_as(path: String, args: String, trace: bool, launch: Launch) {
    // In a function of its own, so that all it held (ntdll's list of names, the handles
    // the starter gave) is freed before the thread leaves for the program: it never
    // comes back here.
    if let Some((start, ctx)) = set_up(path, args, trace, launch) {
        // SAFETY: everything the start needs is mapped in this address space.
        unsafe { crate::user::enter_user(start, ctx - 0x28, ctx) }
    }
}

/// Make the calling thread's process and put the program in it: where Wine's ntdll
/// starts, and its first registers. None: it couldn't start (already told).
fn set_up(path: String, args: String, trace: bool, launch: Launch) -> Option<(u64, u64)> {
    crate::swap::start();
    crate::store::wine_starts();
    let pid = crate::sched::current_id();
    let name = String::from(path.rsplit('\\').next().unwrap_or(&path));
    let Some(pml4) = paging::new_address_space() else {
        crate::println!("wine: out of memory");
        crate::user::finish_failed(pid, 0xC000_0017);
        return None;
    };
    let Some(image) = read(&path) else {
        crate::println!("wine: {path} isn't on the stick");
        crate::user::finish_failed(pid, 0xC000_0034);
        return None;
    };
    if let Err(e) = crate::malscan::guard(&path, &image) {
        crate::println!("wine: {e}");
        crate::user::finish_failed(pid, crate::malscan::STATUS_VIRUS_INFECTED);
        return None;
    }
    crate::term::program_starts(pid);
    super::prof::started(pid, &name, pml4);
    let wow = wow64::is_pe32(&image);
    if launch.lock != super::lock::Lock::None && !wow && paging::make_shadow(pml4).is_err() {
        crate::println!("wine: out of memory");
        crate::user::finish_failed(pid, 0xC000_0017);
        return None;
    }
    crate::sched::set_user_context(pml4, crate::sched::current_stack_top(), TEB);
    crate::user::register_process(pid, name.clone(), pml4, 0, 0);
    crate::user::with_process(|p| p.starters = launch.starters.clone());
    if let Some((file, dir, jail)) = &launch.setup {
        crate::user::sandbox::set_setup(pid, file, dir, jail);
    }
    if let Some(dir) = &launch.folder {
        crate::user::with_process(|p| p.app_dir = dir.clone());
    } else {
        // An installed program (\Apps\NAME\...) may read its own folder, as `apps run` allows.
        let parts: Vec<&str> = path.split('\\').collect();
        if parts.len() >= 3 && parts[0].eq_ignore_ascii_case("Apps") {
            let dir = parts[..parts.len() - 1].join("\\");
            crate::user::with_process(|p| p.app_dir = dir);
        }
    }
    // The path the program sees for itself.
    let seen = launch.view.clone().unwrap_or_else(|| path.clone());
    let mut ntp = NtProcess::new(trace);
    ntp.child = launch.child;
    ntp.lock = launch.lock;
    ntp.gui = {
        let pe = image.get(0x3C..0x40).map_or(0, |b| u32::from_le_bytes(b.try_into().unwrap()) as usize);
        image.get(pe + 24 + 68..pe + 24 + 70).is_some_and(|b| u16::from_le_bytes([b[0], b[1]]) == 2)
    };
    crate::user::sandbox::share_answers(pid, launch.answers);
    for (h, o) in launch.handles.iter() {
        ntp.put(*h, o.clone());
        ntp.inherit.insert(*h);
    }
    ntp.exe_path = alloc::format!("C:\\{}", launch.view.as_deref().unwrap_or(&path));
    if !wow {
        ntp.mem.shuffle();
    }
    add_process(pid, ntp);

    // Windows' shared page.
    let Some(frames) = kuser::frames() else { fail(pid, "out of memory") };
    if let Err(e) = paging::map_windows_pages(pml4, frames) {
        fail(pid, e);
    }
    // A 32-bit program: its memory in the low blocks, from here on.
    if wow {
        if let Err(e) = wow64::setup_memory(pml4) {
            fail(pid, &alloc::format!("can't run 32-bit programs: {e}"));
        }
    }

    // ntdll, at its high place; learn its system call numbers; send its unix calls to us.
    let Some(mut ntdll) = read(&alloc::format!("{}\\ntdll.dll", files::wine_dir())) else {
        fail(pid, "Windows programs need an add-on: get \"Windows programs\" in zStore")
    };
    // Its thread start clears 960 KiB of each new stack, which takes that much memory for
    // every thread, however little it does. Ours are empty when they are made; 64 KiB
    // covers what the loader may have left. (lea rdi, [rcx - 0xF0000])
    if let Some(at) = ntdll.windows(7).position(|w| w == [0x48, 0x8D, 0xB9, 0x00, 0x00, 0xF1, 0xFF]) {
        ntdll[at + 5] = 0xFF;
    }
    let nt = match crate::user::pe::load_with(&ntdll, pml4, NTDLL_BASE + if wow { 0 } else { vm::random_below(1 << 39) }, true, &mut |_, _| u64::MAX) {
        Ok(l) => l,
        Err(e) => fail(pid, &alloc::format!("ntdll.dll: {e}")),
    };
    fix_image_base(pml4, &ntdll, nt.base);
    let extra = super::extras::add_to_ntdll(pml4, nt.base, nt.size);
    with_nt(|p| {
        p.mem.add_image(nt.base, nt.size + extra, &ntdll);
        p.images.insert(nt.base, String::from("\\??\\C:\\windows\\system32\\ntdll.dll"));
    });
    drop(ntdll);
    learn_numbers(&nt.exports);
    if let Some(&at) = nt.exports.get("NtQueryPerformanceCounter") {
        super::extras::poke(pml4, at, &kuser::CLOCK_JUMP);
    }
    if let Some(w) = read(&alloc::format!("{}\\win32u.dll", files::wine_dir())) {
        learn_win32_numbers(&w);
    }
    if let Some(&var) = nt.exports.get("__wine_unix_call_dispatcher") {
        w64(var, kuser::UNIX_CALL_STUB);
    }
    let export = |n: &str| nt.exports.get(n).copied().unwrap_or(0);

    // The program.
    let nt_path = alloc::format!("\\??\\C:\\{seen}");
    let (exe_base, exe_size, _) = match files::map_image(&image, &nt_path, false) {
        Ok(v) => v,
        Err(_) => fail(pid, &alloc::format!("{path} isn't a Windows program that can run here")),
    };
    crate::user::with_process(|p| {
        p.image_base = exe_base;
        p.image_size = exe_size;
    });
    let info = files::image_information(&image, exe_base);
    let entry = u64::from_le_bytes(info[0..8].try_into().unwrap());
    let subsystem = u32::from_le_bytes(info[0x20..0x24].try_into().unwrap());
    let sub_minor = u16::from_le_bytes(info[0x24..0x26].try_into().unwrap());
    let sub_major = u16::from_le_bytes(info[0x26..0x28].try_into().unwrap());
    let stack_size = u64::from_le_bytes(info[0x10..0x18].try_into().unwrap()).clamp(STACK_SIZE, 16 << 20).next_multiple_of(65536);
    drop(image);

    // apiset.dll: its .apiset section, as raw file data (as Wine's unix side does).
    let mut apiset_map = 0;
    if let Some(a) = read(&alloc::format!("{}\\apisetschema.dll", files::wine_dir())) {
        if let Ok(base) = files::map_data(&a, a.len() as u64, false) {
            let pe = u32::from_le_bytes(a[0x3C..0x40].try_into().unwrap()) as usize;
            let n = u16::from_le_bytes([a[pe + 6], a[pe + 7]]) as usize;
            let table = pe + 24 + u16::from_le_bytes([a[pe + 20], a[pe + 21]]) as usize;
            for i in 0..n {
                let s = table + i * 40;
                if &a[s..s + 8] == b".apiset\0" {
                    apiset_map = base + u32::from_le_bytes(a[s + 20..s + 24].try_into().unwrap()) as u64;
                }
            }
        }
    }

    // TEB (64-bit TEB, the 32-bit one, Wine's debug line buffer: 4 pages), PEB (1 page) and Wine's debug channel list (PEB + 0x2000).
    // A 32-bit program's TEB must be below 4 GiB: in its low blocks.
    let Some(teb) = with_nt(|p| p.mem.claim(0x4000, true, 4, vm::MEM_PRIVATE, 4)).flatten() else { fail(pid, "out of memory") };
    // A 32-bit program's PEB too (its 32-bit code updates it), with the 32-bit PEB in
    // the page after it, as Wine has them.
    let Some(peb) = with_nt(|p| p.mem.claim(0x3000, true, 4, vm::MEM_PRIVATE, 4)).flatten() else { fail(pid, "out of memory") };
    if paging::map_user(pml4, teb, 0x4000, true, false).is_err() || paging::map_user(pml4, peb, 0x3000, true, false).is_err() {
        fail(pid, "out of memory");
    }
    with_nt(|p| p.peb = peb);
    crate::sched::set_user_context(pml4, crate::sched::current_stack_top(), teb);

    // Stack (a 32-bit program's 64-bit stack: wow64's own; its 32-bit one comes later).
    let stack32_size = stack_size;
    // Our win32u (window code) runs on this stack for every window message the 32-bit
    // program handles, nested: a setup wizard needs more than 1 MiB.
    let stack_size = if wow { WOW_STACK64 } else { stack_size };
    let Some(Some(stack)) = with_nt(|p| p.mem.find(stack_size, true)) else { fail(pid, "out of memory") };
    if paging::reserve_user(pml4, stack, stack_size, false).is_err() {
        fail(pid, "out of memory");
    }
    with_nt(|p| p.mem.add(stack, stack_size, 4, vm::MEM_PRIVATE, 4));
    let stack_top = stack + stack_size;

    // Standard handles: the console.
    let console = |out: bool| {
        new_handle(Object::File(files::OpenFile::console(if out { "\\Device\\ConDrv\\Output" } else { "\\Device\\ConDrv\\Input" }, out)))
    };
    let (h_in, h_out, h_err) = (console(false), console(true), console(true));

    // Process parameters: header, then the strings, then the environment.
    let image_path = alloc::format!("C:\\{seen}");
    let command_line = match &launch.cmdline {
        Some(c) => c.clone(),
        None if args.is_empty() => alloc::format!("\"{image_path}\""),
        None => alloc::format!("\"{image_path}\" {args}"),
    };
    let strings = [
        String::from("C:\\"),          // CurrentDirectory (ends in \)
        String::new(),                 // DllPath
        image_path.clone(),            // ImagePathName
        command_line,                  // CommandLine
        image_path.clone(),            // WindowTitle
        String::from("WinSta0\\Default"), // Desktop
        String::new(),                 // ShellInfo
        String::new(),                 // RuntimeInfo
    ];
    // WINEUSERNAME: Wine's GetUserName reads it (no Unix user here). Without it
    // rsaenh refuses every key container, so certificate hashing and DPAPI fail.
    let env = "PATH=C:\\windows\\system32;C:\\windows\0SystemRoot=C:\\windows\0windir=C:\\windows\0SystemDrive=C:\0\
               TEMP=C:\\TEMP\0TMP=C:\\TEMP\0COMPUTERNAME=ZARUSOS\0USERNAME=user\0USERPROFILE=C:\\\0\
               ProgramFiles=C:\\Apps\0NUMBER_OF_PROCESSORS=4\0PROCESSOR_ARCHITECTURE=AMD64\0OS=Windows_NT\0\
               WINEUSERNAME=user\0\0";
    let env16 = utf16(env);
    let mut blob = alloc::vec![0u8; 0x410];
    let header = 0x410u64;
    // ntdll writes the current folder where it was given: room for the longest.
    const FOLDER: u64 = 260 * 2;
    let total = header + FOLDER + strings.iter().map(|s| s.len() as u64 * 2 + 2).sum::<u64>().next_multiple_of(8) + env16.len() as u64 + 16;
    let Some(Some(params)) = with_nt(|p| p.mem.find(total, true)) else { fail(pid, "out of memory") };
    if paging::map_user(pml4, params, total.next_multiple_of(4096), true, false).is_err() {
        fail(pid, "out of memory");
    }
    with_nt(|p| p.mem.add(params, total.next_multiple_of(4096), 4, vm::MEM_PRIVATE, 4));
    let put = |b: &mut Vec<u8>, o: usize, v: u64| b[o..o + 8].copy_from_slice(&v.to_le_bytes());
    put(&mut blob, 0x00, total | (total << 32)); // AllocationSize, Size
    put(&mut blob, 0x08, 1); // Flags: normalized
    put(&mut blob, 0x20, h_in);
    put(&mut blob, 0x28, h_out);
    put(&mut blob, 0x30, h_err);
    w(params, &blob);
    let offsets = [0x38u64, 0x50, 0x60, 0x70, 0xB0, 0xC0, 0xD0, 0xE0];
    let mut at = params + header;
    for (s, off) in strings.iter().zip(offsets) {
        let text = utf16(s);
        if text.is_empty() {
            continue; // empty strings have no buffer (an empty DllPath would mean "search nowhere")
        }
        w(at, &text);
        w(at + text.len() as u64, &[0, 0]);
        unicode_string(params + off, at, text.len());
        at += if off == 0x38 { FOLDER } else { text.len() as u64 + 2 };
    }
    at = at.next_multiple_of(8);
    w(at, &env16);
    w64(params + 0x80, at);
    w(params + 0x3A, &(FOLDER as u16).to_le_bytes()); // its MaximumLength
    w64(params + 0x3F0, env16.len() as u64);
    w32(params + 0xA8, 1); // wShowWindow: SW_SHOWNORMAL

    // Wine's debug channels sit 0x2000 past the PEB: a list of {flags, name[15]}
    // ended by an empty name whose flags apply to every other channel (err+fixme).
    // Channels named with `wine -d` get every class (fixme, err, warn, trace); Wine
    // looks them up by binary search, so they go in name order.
    let mut names: Vec<String> = DEBUG_CHANNELS.lock().split(',').map(|c| String::from(c.trim())).filter(|c| !c.is_empty() && c.len() < 15).collect();
    names.sort();
    let mut list = Vec::new();
    for n in &names {
        let mut e = [0u8; 16];
        e[0] = 0xF;
        e[1..1 + n.len()].copy_from_slice(n.as_bytes());
        list.extend_from_slice(&e);
    }
    list.push(3);
    w(peb + 0x2000, &list);
    // PEB.
    w64(peb + 0x10, exe_base);
    w64(peb + 0x20, params);
    w64(peb + 0x68, apiset_map);
    w32(peb + 0xB8, crate::smp::online() as u32);
    w64(peb + 0xC8, 0x10_0000); // HeapSegmentReserve
    w64(peb + 0xD0, 0x1_0000); // HeapSegmentCommit
    w64(peb + 0xD8, 0x1_0000);
    w64(peb + 0xE0, 0x1000);
    w32(peb + 0x118, 10);
    w32(peb + 0x11C, 0);
    w32(peb + 0x120, 19045);
    w32(peb + 0x124, 2); // VER_PLATFORM_WIN32_NT
    w32(peb + 0x128, subsystem);
    w32(peb + 0x12C, sub_major as u32);
    w32(peb + 0x130, sub_minor as u32);
    w64(peb + 0x138, (1u64 << crate::smp::online()) - 1);
    w32(peb + 0x2C0, 1); // SessionId

    init_teb(teb, stack, stack_top, pid, pid);
    let user_start = export("RtlUserThreadStart");
    // A 32-bit program: the 32-bit ntdll, PEB, parameters, TEB and first registers.
    let mut stack_top = stack_top;
    if wow {
        if let Err(e) = wow64::map_ntdll32(pml4, &nt.exports) {
            fail(pid, &e);
        }
        let peb32 = match wow64::make_peb32(pml4, peb + 0x1000, exe_base, &strings, &env16, [h_in, h_out, h_err], subsystem, (sub_major, sub_minor)) {
            Ok(p) => p,
            Err(e) => fail(pid, e),
        };
        wow64::set_apiset(peb32, apiset_map);
        stack_top = match wow64::init_thread(pml4, teb, stack, stack_size, pid, pid, entry, peb32, stack32_size) {
            Ok(t) => t,
            Err(e) => fail(pid, e),
        };
    }
    let ctx = start_context(stack_top, entry, peb, user_start);
    let start = export("LdrInitializeThunk");
    if start == 0 || user_start == 0 {
        fail(pid, "this ntdll.dll has no LdrInitializeThunk");
    }
    with_nt(|p| {
        p.ldr_init = start;
        p.exc_dispatcher = export("KiUserExceptionDispatcher");
        p.user_start = user_start;
        p.tebs.insert(pid, teb);
    });
    if trace {
        crate::println!("[wine] ntdll at {:#x}, {name} at {exe_base:#x}, entry {entry:#x}, stack {stack:#x}..{stack_top:#x}", nt.base);
    }
    super::prof::mark("set up, Wine starts");
    Some((start, ctx))
}

/// Write the image's new address into its header (so ntdll sees it is in place).
fn fix_image_base(pml4: u64, file: &[u8], base: u64) {
    let pe = u32::from_le_bytes(file[0x3C..0x40].try_into().unwrap()) as u64;
    if let Some(phys) = paging::user_phys(pml4, base + pe + 24 + 24) {
        // SAFETY: the image's header page; physical memory is identity mapped.
        unsafe { (phys as *mut u64).write_unaligned(base) };
    }
}

/// The calling program's PEB.
pub fn peb_address() -> u64 {
    with_nt(|p| p.peb).filter(|&p| p != 0).unwrap_or(PEB)
}

/// A thread's TEB: stack, ids, PEB, activation-context stack, static string buffer.
pub fn init_teb(teb: u64, stack: u64, stack_top: u64, pid: u64, tid: u64) {
    w64(teb, u64::MAX); // ExceptionList
    w64(teb + 0x08, stack_top);
    w64(teb + 0x10, stack);
    w64(teb + 0x30, teb);
    w64(teb + 0x40, pid);
    w64(teb + 0x48, tid);
    w64(teb + 0x60, peb_address());
    w64(teb + 0x2C8, teb + 0x290); // ActivationContextStackPointer
    w64(teb + 0x298, teb + 0x298); // its FrameListCache: empty list
    w64(teb + 0x2A0, teb + 0x298);
    unicode_string(teb + 0x1258, teb + 0x1268, 0);
    crate::user::write_user(teb + 0x125A, &(0x20Au16).to_le_bytes());
    w64(teb + 0x1478, stack); // DeallocationStack
}

/// Put the CONTEXT that LdrInitializeThunk continues with on a new thread's stack:
/// RtlUserThreadStart(rcx, rdx). Returns its address.
pub fn start_context(stack_top: u64, rcx: u64, rdx: u64, user_start: u64) -> u64 {
    let user_rsp = stack_top - 0x48;
    let ctx = (user_rsp - 0x4D0 - 0x40) & !15;
    let mut c = alloc::vec![0u8; 0x4D0];
    let put = |c: &mut Vec<u8>, o: usize, v: u64| c[o..o + 8].copy_from_slice(&v.to_le_bytes());
    let put32 = |c: &mut Vec<u8>, o: usize, v: u32| c[o..o + 4].copy_from_slice(&v.to_le_bytes());
    put32(&mut c, 0x30, 0x10_000B); // CONTEXT_AMD64 | control | integer | floating point
    put32(&mut c, 0x34, 0x1F80); // MxCsr
    c[0x38..0x3A].copy_from_slice(&crate::gdt::USER_CODE.to_le_bytes());
    c[0x42..0x44].copy_from_slice(&crate::gdt::USER_DATA.to_le_bytes());
    put32(&mut c, 0x44, 0x202);
    put(&mut c, 0x80, rcx);
    put(&mut c, 0x88, rdx);
    put(&mut c, 0x98, user_rsp);
    put(&mut c, 0xF8, user_start);
    c[0x100..0x102].copy_from_slice(&0x27Fu16.to_le_bytes()); // x87 control word
    put32(&mut c, 0x100 + 24, 0x1F80); // MXCSR
    put32(&mut c, 0x100 + 28, 0xFFFF); // MXCSR mask
    w(ctx, &c);
    ctx
}

/// NtCreateUserProcess(*process, *thread, process_access, thread_access, process_attr,
/// thread_attr, process_flags, thread_flags, params, create_info, attr_list): start
/// another Windows program (Inno Setup's setup.tmp, a program's helper). It runs in the
/// same kind of sandbox as its starter: a setup's helper shares the setup's private
/// folder and install folder. It starts at once (a suspended start is resumed anyway).
pub fn create_user_process(f: &mut NtFrame) -> Status {
    let (out_process, out_thread, params, attrs) = (arg(f, 0), arg(f, 1), arg(f, 8), arg(f, 10));
    const PROCESS_CREATE_FLAGS_INHERIT_HANDLES: u64 = 4;
    let inherit = arg(f, 6) & PROCESS_CREATE_FLAGS_INHERIT_HANDLES != 0;
    let mut handle_list: Option<Vec<u64>> = None;
    // The program's file: PS_ATTRIBUTE_IMAGE_NAME in the list, else the parameters'.
    let mut image: Option<String> = None;
    let mut client_id = 0u64;
    let total = if attrs != 0 { read_u64(attrs).unwrap_or(0).min(0x1000) } else { 0 };
    let mut at = attrs + 8;
    while attrs != 0 && at + 32 <= attrs + total {
        let (kind, size, ptr) = (read_u64(at).unwrap_or(0), read_u64(at + 8).unwrap_or(0), read_u64(at + 16).unwrap_or(0));
        match kind {
            0x20005 if ptr != 0 => {
                let bytes = crate::user::read_user(ptr, size.min(2048)).unwrap_or_default();
                let units: Vec<u16> = bytes.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
                image = Some(String::from_utf16_lossy(&units));
            }
            0x10003 => client_id = ptr,
            // PS_ATTRIBUTE_HANDLE_LIST: only these handles are inherited.
            0x2000B if ptr != 0 => {
                let b = crate::user::read_user(ptr, size.min(8 * 256)).unwrap_or_default();
                handle_list = Some(b.chunks_exact(8).map(|c| u64::from_le_bytes(c.try_into().unwrap())).collect());
            }
            _ => {}
        }
        at += 32;
    }
    let image = image.or_else(|| read_unicode(params + 0x60)).unwrap_or_default();
    let cmdline = read_unicode(params + 0x70);
    if cmdline.as_deref().is_some_and(|c| c.contains("--type=crashpad-handler"))
        && crate::user::with_process(|p| p.name.clone()).is_some_and(|n| super::profiles::no_crash_handler(&n))
    {
        return STATUS_ACCESS_DENIED;
    }
    let dos = ["\\??\\", "\\\\?\\"].iter().find_map(|p| image.strip_prefix(p)).unwrap_or(&image);
    let Some(view) = dos.strip_prefix("C:\\").or_else(|| dos.strip_prefix("c:\\")) else { return STATUS_OBJECT_PATH_NOT_FOUND };
    // Where it is on the stick, through the starter's sandbox.
    let Ok(real) = crate::user::files::stick_path(dos, false) else { return STATUS_ACCESS_DENIED };
    if crate::user::files::read_file(&real).ok().flatten().is_none() {
        return STATUS_OBJECT_NAME_NOT_FOUND;
    }
    let setup = crate::user::sandbox::setup_all();
    let folder = setup.as_ref().map(|s| s.1.clone()).or_else(|| crate::user::with_process(|p| p.app_dir.clone()).filter(|d| !d.is_empty()));
    let lock = super::lock::for_child(folder.as_deref().unwrap_or(""), cmdline.as_deref().unwrap_or(""));
    let launch = Launch { lock, folder, setup, view: Some(String::from(view)), cmdline, handles: Vec::new(), child: true, starters: crate::user::line_of_descent(), answers: crate::user::sandbox::answers() };
    if trace_on() {
        crate::println!("  [nt] starting {real} (seen as C:\\{view})");
    }
    const PROCESS_CREATE_FLAGS_BREAKAWAY: u64 = 1;
    let jobs = match super::jobs::for_child(arg(f, 6) & PROCESS_CREATE_FLAGS_BREAKAWAY != 0) {
        Ok(j) => j,
        Err(e) => return e,
    };
    // The handles it inherits, as seen from a new program (not this one).
    let mut launch = launch;
    if inherit {
        let me = crate::user::current_pid();
        let picked: Vec<(u64, Object)> = with_nt(|p| match &handle_list {
            Some(list) => list.iter().filter_map(|h| p.handles.get(h).map(|o| (*h, o.clone()))).collect(),
            None => p.inherit.iter().filter_map(|h| p.handles.get(h).map(|o| (*h, o.clone()))).collect(),
        })
        .unwrap_or_default();
        launch.handles = picked.into_iter().filter_map(|(h, o)| hand_over(o, me, u64::MAX).map(|o| (h, o))).collect();
        if trace_on() {
            crate::println!("  [nt] child inherits {} handle(s)", launch.handles.len());
        }
    }
    let child = {
        let (path, trace) = (real.clone(), trace_on());
        crate::sched::spawn(move || {
            let me = crate::sched::current_id();
            if super::jobs::join(&jobs, me) {
                drop(jobs);
                run_as(path, String::new(), trace, launch);
            } else {
                drop(jobs);
                super::jobs::process_ended(me);
                crate::user::finish_failed(me, super::jobs::STATUS_QUOTA_EXCEEDED);
            }
        })
    };
    // Until it can be given handles: starters do that at once (Chromium puts the
    // memory it shares with a helper into it before the helper's first instruction).
    while super::with_nt_of(child, |_| ()).is_none() && crate::user::finished_code(child).is_none() {
        crate::sched::sleep_ms(1);
    }
    write_u64(out_process, new_handle(Object::Child(child)));
    write_u64(out_thread, new_handle(Object::ChildThread(child)));
    if client_id != 0 {
        write_u64(client_id, child);
        write_u64(client_id + 8, child);
    }
    0
}

fn trace_on() -> bool {
    with_nt(|p| p.trace).unwrap_or(false)
}
