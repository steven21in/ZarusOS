//! Our own kernel32: the Windows functions an .exe imports, implemented in the kernel.
//!
//! Each import slot of the program points at a 16-byte stub in its address space:
//! `mov eax, N; int 0x80; ret`. N picks the import; `call` runs our version of the
//! function with the Windows x64 calling convention (arguments in RCX, RDX, R8, R9,
//! then on the stack above the 32-byte shadow space). A function we don't have yet
//! stops the program with a clear message, only when it's actually called.
//!
//! This is stage 1: enough for console programs. Next: the C runtime (msvcrt / ucrt),
//! files, then user32/gdi32 for windows.

use super::{Frame, pe::Loaded, read_cstr, read_u64, read_user, with_process, write_u32, write_u64, write_user};
use super::{CMDLINE_A, CMDLINE_W, HEAP, HEAP_LIMIT, MODULE_NAME_W, PEB, PROC_AREA_END, STACK_TOP, STUBS, STUBS_SIZE, TEB, TLS_BLOCK, VALLOC_LIMIT};
use crate::memory::paging;
use crate::{sched, time};
use alloc::string::String;
use alloc::vec::Vec;

pub struct Import {
    pub dll: String,
    pub name: String,
    func: Option<Func>,
}

pub type Func = fn(&mut Frame) -> u64;

/// Special system call numbers used by our own stubs.
const SYS_THREAD_EXIT: u32 = 0xFFFF_FF00;
const SYS_KILLED: u32 = 0xFFFF_FF01;

const STD_IN: u64 = 0x10;
const STD_OUT: u64 = 0x14;
const STD_ERR: u64 = 0x18;

const ERROR_INVALID_HANDLE: u32 = 6;
const ERROR_NOT_ENOUGH_MEMORY: u32 = 8;
const ERROR_INVALID_PARAMETER: u32 = 87;

/// Last page of the stub area: start-up code that runs DLL and TLS initialisers, then
/// "calls" the program's entry point.
const STARTUP_STUB: u64 = STUBS + STUBS_SIZE - 0x1000;
/// Where a thread's start function returns to: ExitThread(its return value).
pub const THREAD_EXIT_STUB: u64 = STARTUP_STUB + 0xF00;
/// Where the scheduler sends a thread of a process that is being ended.
pub const KILL_STUB: u64 = STARTUP_STUB + 0xF20;

/// Map the stub area and write the "returned from the entry point" stub (number 0).
pub fn prepare(pml4: u64) -> Result<(), String> {
    paging::map_user(pml4, STUBS, STUBS_SIZE, true, false)?;
    // mov ecx, eax ; mov eax, 0 ; int 0x80 ; ud2
    let exit_stub = [0x89, 0xC1, 0xB8, 0, 0, 0, 0, 0xCD, 0x80, 0x0F, 0x0B];
    // SAFETY: just mapped, in the loaded address space.
    unsafe { core::ptr::copy_nonoverlapping(exit_stub.as_ptr(), STUBS as *mut u8, exit_stub.len()) };
    Ok(())
}

fn find_func(name: &str) -> Option<Func> {
    FUNCS
        .iter()
        .chain(super::modules::FUNCS.iter())
        .chain(super::extra::FUNCS.iter())
        .chain(super::threads::FUNCS.iter())
        .chain(super::files::FUNCS.iter())
        .chain(super::registry::FUNCS.iter())
        .chain(super::sockets::FUNCS.iter())
        .chain(super::gui::FUNCS.iter())
        .chain(super::draw::FUNCS.iter())
        .chain(super::edit::FUNCS.iter())
        .chain(super::play::FUNCS.iter())
        .chain(super::gallery::FUNCS.iter())
        .chain(super::filescalls::FUNCS.iter())
        .chain(super::settingscalls::FUNCS.iter())
        .chain(super::helper::FUNCS.iter())
        .chain(super::getprog::FUNCS.iter())
        .chain(super::camprog::FUNCS.iter())
        .chain(super::storecalls::FUNCS.iter())
        .find(|(f, _)| *f == name)
        .map(|(_, f)| *f)
}

/// Does the kernel have function `name` (GetProcAddress gives null otherwise)?
pub fn has(name: &str) -> bool {
    find_func(name).is_some()
}

/// The stub code for import number `n`: mov eax, n; int 0x80; ret.
fn stub_code(n: u64) -> [u8; 16] {
    let mut code = [0xCCu8; 16];
    code[0] = 0xB8; // mov eax, imm32
    code[1..5].copy_from_slice(&(n as u32).to_le_bytes());
    code[5] = 0xCD; // int 0x80
    code[6] = 0x80;
    code[7] = 0xC3; // ret
    code
}

/// Bind while the program runs (LoadLibrary / GetProcAddress): the stub area is
/// read-only to the program, so the stub is written through its physical page.
pub fn bind_running(pml4: u64, dll: &str, name: &str) -> u64 {
    let name = if name.starts_with('#') { super::sockets::by_ordinal(dll, name).unwrap_or(name) } else { name };
    let func = find_func(name);
    let n = with_process(|p| {
        if let Some(k) = p.imports.iter().position(|i| i.name == name && (i.func.is_some() || i.dll == dll)) {
            return Some(k as u64 + 1);
        }
        let n = p.imports.len() as u64 + 1;
        if (n + 1) * 16 > STARTUP_STUB - STUBS {
            return None;
        }
        p.imports.push(Import { dll: String::from(dll), name: String::from(name), func });
        Some(n)
    })
    .flatten();
    let Some(n) = n else { return 0 };
    let at = STUBS + n * 16;
    if let Some(phys) = paging::user_phys(pml4, at) {
        let code = stub_code(n);
        // SAFETY: the stub page of this program; physical memory is mapped 1:1.
        unsafe { core::ptr::copy_nonoverlapping(code.as_ptr(), phys as *mut u8, 16) };
    }
    at
}

/// Give an import a stub; returns the address its slot should hold.
pub fn bind(imports: &mut Vec<Import>, dll: &str, name: &str) -> u64 {
    let n = imports.len() as u64 + 1;
    if (n + 1) * 16 > STARTUP_STUB - STUBS {
        return 0; // too many imports: the slot stays null and the call faults
    }
    let name = if name.starts_with('#') { super::sockets::by_ordinal(dll, name).unwrap_or(name) } else { name };
    // One stub per function, however many DLLs import it.
    if let Some(k) = imports.iter().position(|i| i.name == name && (i.dll == dll || i.func.is_some())) {
        return STUBS + (k as u64 + 1) * 16;
    }
    let func = find_func(name);
    imports.push(Import { dll: String::from(dll), name: String::from(name), func });
    let at = STUBS + n * 16;
    let code = stub_code(n);
    // SAFETY: the stub area is mapped writable until `setup` seals it.
    unsafe { core::ptr::copy_nonoverlapping(code.as_ptr(), at as *mut u8, 16) };
    at
}

fn utf16z(s: &str) -> Vec<u8> {
    s.encode_utf16().chain(core::iter::once(0)).flat_map(|c| c.to_le_bytes()).collect()
}

/// After loading: set up thread-local storage, the thread and process blocks, command
/// line and stack, and the start-up code; seal the stubs. Returns (rip, rsp) to start.
pub fn setup(pml4: u64, pid: u64, name: &str, command_line: &str, loaded: &Loaded, dll_inits: &[(u64, u64)]) -> Result<(u64, u64, Option<(u64, u64, u64)>), String> {
    paging::map_user(pml4, TEB, PROC_AREA_END - TEB, true, false)?;
    let stack_bottom = STACK_TOP - loaded.stack_reserve.next_multiple_of(4096);
    paging::map_user(pml4, stack_bottom, STACK_TOP - stack_bottom, true, false)?;
    let w = |addr: u64, v: u64| unsafe { (addr as *mut u64).write(v) };
    let r = |addr: u64| unsafe { (addr as *const u64).read() };
    // TEB: what programs (and Microsoft's C runtime) read through GS.
    w(TEB + 0x08, STACK_TOP); // stack base
    w(TEB + 0x10, stack_bottom); // stack limit
    w(TEB + 0x30, TEB); // self
    w(TEB + 0x40, pid); // process id
    w(TEB + 0x48, pid); // thread id
    w(TEB + 0x60, PEB);
    // PEB
    w(PEB + 0x10, loaded.base); // image base
    w(PEB + 0x30, HEAP); // process heap
    // Command lines (ANSI and UTF-16) and the module name.
    let cmd = command_line.as_bytes();
    let cmd = &cmd[..cmd.len().min(4095)];
    unsafe {
        core::ptr::copy_nonoverlapping(cmd.as_ptr(), CMDLINE_A as *mut u8, cmd.len());
        (CMDLINE_A as *mut u8).add(cmd.len()).write(0);
        let wide = utf16z(core::str::from_utf8(cmd).unwrap_or(""));
        let wide = &wide[..wide.len().min(8190)];
        core::ptr::copy_nonoverlapping(wide.as_ptr(), CMDLINE_W as *mut u8, wide.len());
        let module = utf16z(&alloc::format!("C:\\{name}"));
        let module = &module[..module.len().min(1022)];
        core::ptr::copy_nonoverlapping(module.as_ptr(), MODULE_NAME_W as *mut u8, module.len());
    }

    // Initialisers to run before the entry point: (function, module base).
    // DllMain(base, DLL_PROCESS_ATTACH, 0) of each DLL, dependencies first.
    let mut inits: Vec<(u64, u64)> = dll_inits.to_vec();
    let mut tls_template = None;
    if let Some(dir) = loaded.tls_dir {
        // TLS: one block, a copy of the program's template plus zeros; slot array at
        // TEB+0x58 with that block in slot 0.
        let (start, end, callbacks) = (r(dir), r(dir + 8), r(dir + 24));
        let zero_fill = unsafe { ((dir + 32) as *const u32).read() } as u64;
        let len = end.saturating_sub(start);
        if len + zero_fill > 1 << 20 {
            return Err(String::from("thread-local storage over 1 MiB"));
        }
        tls_template = Some((start, len, zero_fill));
        let block = TLS_BLOCK + 0x10;
        paging::map_user(pml4, TLS_BLOCK, (0x10 + len + zero_fill).next_multiple_of(4096).max(4096), true, false)?;
        if len > 0 {
            unsafe { core::ptr::copy_nonoverlapping(start as *const u8, block as *mut u8, len as usize) };
        }
        w(TLS_BLOCK, block);
        w(TEB + 0x58, TLS_BLOCK);
        let mut cb = callbacks;
        while cb != 0 && inits.len() < 64 {
            let f = r(cb);
            if f == 0 {
                break;
            }
            inits.push((f, loaded.base)); // callback(base, DLL_PROCESS_ATTACH, 0)
            cb += 8;
        }
    }

    // Start-up code: call each initialiser, then push the exit stub as the return
    // address and jump to the entry point (as if it had been called).
    let mut code: Vec<u8> = Vec::new();
    for (f, base) in inits {
        code.extend_from_slice(&[0x48, 0xB9]); // mov rcx, base
        code.extend_from_slice(&base.to_le_bytes());
        code.extend_from_slice(&[0xBA, 1, 0, 0, 0]); // mov edx, 1
        code.extend_from_slice(&[0x45, 0x31, 0xC0]); // xor r8d, r8d
        code.extend_from_slice(&[0x48, 0xB8]); // mov rax, f
        code.extend_from_slice(&f.to_le_bytes());
        code.extend_from_slice(&[0x48, 0x83, 0xEC, 0x20, 0xFF, 0xD0, 0x48, 0x83, 0xC4, 0x20]); // sub rsp,32; call rax; add rsp,32
    }
    code.extend_from_slice(&[0x48, 0xB8]); // mov rax, exit stub
    code.extend_from_slice(&STUBS.to_le_bytes());
    code.push(0x50); // push rax
    code.extend_from_slice(&[0x48, 0xB8]); // mov rax, entry
    code.extend_from_slice(&loaded.entry.to_le_bytes());
    code.extend_from_slice(&[0x48, 0x31, 0xC9, 0xFF, 0xE0]); // xor rcx, rcx; jmp rax
    if code.len() > 0x1000 {
        return Err(String::from("too many initialisers"));
    }
    unsafe { core::ptr::copy_nonoverlapping(code.as_ptr(), STARTUP_STUB as *mut u8, code.len()) };
    // mov ecx, eax ; mov eax, SYS_THREAD_EXIT ; int 0x80 ; ud2
    let mut exit_thread = alloc::vec![0x89, 0xC1, 0xB8];
    exit_thread.extend_from_slice(&SYS_THREAD_EXIT.to_le_bytes());
    exit_thread.extend_from_slice(&[0xCD, 0x80, 0x0F, 0x0B]);
    // mov eax, SYS_KILLED ; int 0x80 ; ud2
    let mut killed = alloc::vec![0xB8];
    killed.extend_from_slice(&SYS_KILLED.to_le_bytes());
    killed.extend_from_slice(&[0xCD, 0x80, 0x0F, 0x0B]);
    if code.len() > 0xE00 {
        return Err(String::from("too many initialisers"));
    }
    let tramp = super::modules::TRAMPOLINE_CODE;
    unsafe {
        core::ptr::copy_nonoverlapping(tramp.as_ptr(), super::modules::INIT_TRAMPOLINE as *mut u8, tramp.len());
        core::ptr::copy_nonoverlapping(exit_thread.as_ptr(), THREAD_EXIT_STUB as *mut u8, exit_thread.len());
        core::ptr::copy_nonoverlapping(killed.as_ptr(), KILL_STUB as *mut u8, killed.len());
    }
    paging::protect_user(pml4, STUBS, STUBS_SIZE, false, true);
    // 16-byte aligned stack: the calls above and the "call" of the entry point keep the
    // Windows x64 alignment rules.
    Ok((STARTUP_STUB, STACK_TOP - 0x40, tls_template))
}

/// A system call from a Windows program: `n` is the stub number.
pub fn call(n: u32, f: &mut Frame) -> u64 {
    if n == 0 {
        super::exit_current(f.rcx as u32);
    }
    if n == SYS_THREAD_EXIT {
        super::exit_thread(f.rcx as u32);
    }
    if n == SYS_KILLED {
        super::end_if_killed();
        return f.rax;
    }
    let found = with_process(|p| p.imports.get(n as usize - 1).map(|i| (i.func, i.dll.clone(), i.name.clone())));
    match found.flatten() {
        Some((Some(func), _, _)) => func(f),
        Some((None, dll, name)) => {
            let prog = with_process(|p| p.name.clone()).unwrap_or_default();
            crate::cprint!(
                crate::framebuffer::colors::WARN,
                "{prog} called {dll}!{name}, which this OS doesn't have yet. The app was stopped.\n"
            );
            super::exit_current(0xC000_0139) // STATUS_ENTRYPOINT_NOT_FOUND
        }
        None => super::exit_current(0xC000_001C), // STATUS_INVALID_SYSTEM_SERVICE
    }
}

/// Argument `i` (0-based) of a Windows x64 call.
pub fn arg(f: &Frame, i: usize) -> u64 {
    match i {
        0 => f.rcx,
        1 => f.rdx,
        2 => f.r8,
        3 => f.r9,
        // At the stub, RSP points at the return address; then 32 bytes of shadow space.
        _ => read_u64(f.rsp + 0x28 + (i as u64 - 4) * 8).unwrap_or(0),
    }
}

pub fn set_last_error(e: u32) {
    // SAFETY: each app thread's TEB is mapped in its (loaded) address space.
    unsafe { ((super::current_teb() + 0x68) as *mut u32).write(e) };
}

pub fn fail(e: u32) -> u64 {
    set_last_error(e);
    0
}

fn console_write(handle: u64, bytes: &[u8]) -> bool {
    if handle != STD_OUT && handle != STD_ERR {
        return false;
    }
    let text: String = String::from_utf8_lossy(&strip_escapes(bytes)).chars().filter(|&c| c != '\r').collect();
    crate::term::program_text(&text);
    true
}

/// Where the last console write stopped inside an escape sequence (they can be split).
static ESC_STATE: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(0);

/// Remove ANSI/VT escape sequences (colours, cursor moves, window titles) that console
/// programs such as jq send: the terminal shows plain text for now.
fn strip_escapes(bytes: &[u8]) -> Vec<u8> {
    use core::sync::atomic::Ordering;
    // 0 text, 1 after ESC, 2 inside CSI (ESC [), 3 inside OSC (ESC ]), 4 OSC saw ESC
    let mut st = ESC_STATE.load(Ordering::Relaxed);
    let mut out = Vec::with_capacity(bytes.len());
    for &b in bytes {
        st = match (st, b) {
            (0, 0x1B) => 1,
            (0, _) => {
                out.push(b);
                0
            }
            (1, b'[') => 2,
            (1, b']') => 3,
            (1, _) => 0, // two-byte sequence such as ESC 7 / ESC =
            (2, 0x40..=0x7E) => 0,
            (2, _) => 2,
            (3, 0x07) => 0,
            (3, 0x1B) => 4,
            (3, _) => 3,
            (4, _) => 0, // ESC \ ends the OSC
            _ => 0,
        };
    }
    ESC_STATE.store(st, Ordering::Relaxed);
    out
}

fn utf16_to_string(bytes: &[u8]) -> String {
    let units: Vec<u16> = bytes.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
    char::decode_utf16(units).map(|c| c.unwrap_or('\u{FFFD}')).collect()
}

// ---- Console and standard handles -------------------------------------------------

fn get_std_handle(f: &mut Frame) -> u64 {
    match arg(f, 0) as u32 {
        0xFFFF_FFF6 => STD_IN,
        0xFFFF_FFF5 => STD_OUT,
        0xFFFF_FFF4 => STD_ERR,
        _ => u64::MAX, // INVALID_HANDLE_VALUE
    }
}

fn write_file(f: &mut Frame) -> u64 {
    let (h, buf, len, written) = (arg(f, 0), arg(f, 1), arg(f, 2) as u32 as u64, arg(f, 3));
    let Some(bytes) = read_user(buf, len) else { return fail(ERROR_INVALID_PARAMETER) };
    if !console_write(h, &bytes) {
        match file_write(h, &bytes) {
            Some(true) => {}
            Some(false) => return fail(5), // ERROR_ACCESS_DENIED
            None => return fail(ERROR_INVALID_HANDLE),
        }
    }
    if written != 0 {
        write_u32(written, len as u32);
    }
    1
}

fn write_console_a(f: &mut Frame) -> u64 {
    write_file(f)
}

fn write_console_w(f: &mut Frame) -> u64 {
    let (h, buf, chars, written) = (arg(f, 0), arg(f, 1), arg(f, 2) as u32 as u64, arg(f, 3));
    let Some(bytes) = read_user(buf, chars * 2) else { return fail(ERROR_INVALID_PARAMETER) };
    if !console_write(h, utf16_to_string(&bytes).as_bytes()) {
        return fail(ERROR_INVALID_HANDLE);
    }
    if written != 0 {
        write_u32(written, chars as u32);
    }
    1
}

fn read_file(f: &mut Frame) -> u64 {
    // Keyboard input for apps comes later: standard input reads as "end of file".
    let (h, buf, len, read) = (arg(f, 0), arg(f, 1), arg(f, 2) as u32 as u64, arg(f, 3));
    let got = if h == STD_IN {
        super::read_stdin(len as usize)
    } else {
        match file_read(h, len) {
            Some(d) => d,
            None => return fail(ERROR_INVALID_HANDLE),
        }
    };
    if !write_user(buf, &got) {
        return fail(ERROR_INVALID_PARAMETER);
    }
    if read != 0 {
        write_u32(read, got.len() as u32);
    }
    1
}

/// ReadConsoleA(h, buf, chars, *read, control): a typed line, like ReadFile.
fn read_console_a(f: &mut Frame) -> u64 {
    read_file(f)
}

/// ReadConsoleW: the typed line as UTF-16.
fn read_console_w(f: &mut Frame) -> u64 {
    let (h, buf, chars, read) = (arg(f, 0), arg(f, 1), arg(f, 2) as u32 as usize, arg(f, 3));
    if h != STD_IN {
        return fail(ERROR_INVALID_HANDLE);
    }
    // Take bytes up to `chars` (ASCII-sized; a UTF-8 line may be shorter in UTF-16).
    let bytes = super::read_stdin(chars);
    let units: Vec<u8> = String::from_utf8_lossy(&bytes).encode_utf16().take(chars).flat_map(|u| u.to_le_bytes()).collect();
    if !write_user(buf, &units) {
        return fail(ERROR_INVALID_PARAMETER);
    }
    if read != 0 {
        write_u32(read, (units.len() / 2) as u32);
    }
    1
}

fn get_console_mode(f: &mut Frame) -> u64 {
    let (h, mode) = (arg(f, 0), arg(f, 1));
    if ![STD_IN, STD_OUT, STD_ERR].contains(&h) {
        return fail(ERROR_INVALID_HANDLE);
    }
    write_u32(mode, 3);
    1
}

fn get_file_type(f: &mut Frame) -> u64 {
    let h = arg(f, 0);
    if [STD_IN, STD_OUT, STD_ERR].contains(&h) {
        2 // FILE_TYPE_CHAR
    } else if with_process(|p| p.files.contains_key(&h)).unwrap_or(false) {
        1 // FILE_TYPE_DISK
    } else {
        0
    }
}

fn ok(_: &mut Frame) -> u64 {
    1
}

fn zero(_: &mut Frame) -> u64 {
    0
}

fn utf8_code_page(_: &mut Frame) -> u64 {
    65001
}

// ---- Process, module, errors --------------------------------------------------------

fn exit_process(f: &mut Frame) -> u64 {
    super::exit_current(arg(f, 0) as u32)
}

fn terminate_process(f: &mut Frame) -> u64 {
    if arg(f, 0) == u64::MAX {
        super::exit_current(arg(f, 1) as u32);
    }
    fail(ERROR_INVALID_HANDLE)
}

fn get_command_line_a(_: &mut Frame) -> u64 {
    CMDLINE_A
}

fn get_command_line_w(_: &mut Frame) -> u64 {
    CMDLINE_W
}

/// The module's file name as UTF-16 bytes with a final 0 (the program for 0).
fn module_name_w(h: u64) -> Vec<u8> {
    match super::modules::file_name(h) {
        Some(n) if h != 0 => utf16z(&n),
        _ => read_user(MODULE_NAME_W, 1024).unwrap_or_default(),
    }
}

fn get_module_file_name_w(f: &mut Frame) -> u64 {
    let (buf, size) = (arg(f, 1), arg(f, 2) as u32 as u64);
    let name = module_name_w(arg(f, 0));
    let chars = name.chunks_exact(2).position(|c| c == [0, 0]).unwrap_or(0) as u64;
    if size == 0 {
        return fail(122); // ERROR_INSUFFICIENT_BUFFER
    }
    let n = chars.min(size - 1);
    write_user(buf, &name[..n as usize * 2]);
    write_user(buf + n * 2, &[0, 0]);
    n
}

fn get_module_file_name_a(f: &mut Frame) -> u64 {
    let (buf, size) = (arg(f, 1), arg(f, 2) as u32 as u64);
    let name = utf16_to_string(&module_name_w(arg(f, 0)));
    let name = name.split('\0').next().unwrap_or("").as_bytes().to_vec();
    if size == 0 {
        return fail(122);
    }
    let n = (name.len() as u64).min(size - 1);
    write_user(buf, &name[..n as usize]);
    write_user(buf + n, &[0]);
    n
}

fn get_last_error(_: &mut Frame) -> u64 {
    // SAFETY: the TEB is mapped in the calling app's address space.
    unsafe { ((super::current_teb() + 0x68) as *const u32).read() as u64 }
}

fn set_last_error_fn(f: &mut Frame) -> u64 {
    set_last_error(arg(f, 0) as u32);
    0
}

fn get_current_process(_: &mut Frame) -> u64 {
    u64::MAX
}

fn get_current_thread(_: &mut Frame) -> u64 {
    u64::MAX - 1
}

fn get_current_process_id(_: &mut Frame) -> u64 {
    super::current_pid()
}

fn get_current_thread_id(_: &mut Frame) -> u64 {
    sched::current_id()
}

// ---- Time ---------------------------------------------------------------------------

fn get_tick_count(_: &mut Frame) -> u64 {
    time::uptime_ms() as u32 as u64
}

fn get_tick_count64(_: &mut Frame) -> u64 {
    time::uptime_ms()
}

fn query_performance_counter(f: &mut Frame) -> u64 {
    if write_u64(arg(f, 0), time::rdtsc()) { 1 } else { fail(ERROR_INVALID_PARAMETER) }
}

fn query_performance_frequency(f: &mut Frame) -> u64 {
    if write_u64(arg(f, 0), time::tsc_per_ms() * 1000) { 1 } else { fail(ERROR_INVALID_PARAMETER) }
}

fn get_system_time_as_file_time(f: &mut Frame) -> u64 {
    // No real-time clock yet: count from 2026-01-01 plus the time since boot.
    write_u64(arg(f, 0), time::nt_now());
    0
}

fn sleep(f: &mut Frame) -> u64 {
    let ms = arg(f, 0) as u32;
    if ms == 0 {
        sched::yield_now();
    } else {
        let until = time::uptime_ms() + ms as u64;
        if !crate::resting::doze(ms as u64) {
            sched::sleep_ms(ms as u64);
        }
        // (A program that rests may be woken early.)
        while time::uptime_ms() < until {
            super::end_if_killed();
            let left = until.saturating_sub(time::uptime_ms()).max(1);
            if !crate::resting::doze(left) {
                sched::sleep_ms(left);
            }
        }
    }
    0
}

// ---- Memory -------------------------------------------------------------------------

/// Bump allocator for HeapAlloc: 16-byte header holding the size, 16-byte aligned.
pub fn heap_alloc_bytes(size: u64) -> u64 {
    let Some(size) = size.checked_add(15).map(|s| s & !15) else { return 0 };
    with_process(|p| {
        let block = p.heap_next;
        let end = block + 16 + size;
        if end > HEAP_LIMIT {
            return 0;
        }
        if end > p.heap_mapped {
            let to = end.next_multiple_of(1 << 20);
            if paging::map_user(p.pml4, p.heap_mapped, to - p.heap_mapped, true, false).is_err() {
                return 0;
            }
            p.heap_mapped = to;
        }
        p.heap_next = end;
        // SAFETY: just mapped (or already), in the loaded address space.
        unsafe { (block as *mut u64).write(size) };
        block + 16
    })
    .unwrap_or(0)
}

fn heap_block_size(ptr: u64) -> Option<u64> {
    if ptr < HEAP + 16 || ptr >= HEAP_LIMIT {
        return None;
    }
    read_u64(ptr - 16)
}

fn get_process_heap(_: &mut Frame) -> u64 {
    HEAP
}

fn heap_alloc(f: &mut Frame) -> u64 {
    // New heap memory is always fresh zeroed pages, so HEAP_ZERO_MEMORY is free.
    let p = heap_alloc_bytes(arg(f, 2));
    if p == 0 { fail(ERROR_NOT_ENOUGH_MEMORY) } else { p }
}

fn heap_free(_: &mut Frame) -> u64 {
    1 // stage 1: freed memory isn't reused yet
}

fn heap_size(f: &mut Frame) -> u64 {
    heap_block_size(arg(f, 2)).unwrap_or(u64::MAX)
}

fn heap_realloc(f: &mut Frame) -> u64 {
    let (old, size) = (arg(f, 2), arg(f, 3));
    let Some(old_size) = heap_block_size(old) else { return fail(ERROR_INVALID_PARAMETER) };
    let new = heap_alloc_bytes(size);
    if new == 0 {
        return fail(ERROR_NOT_ENOUGH_MEMORY);
    }
    if let Some(bytes) = read_user(old, old_size.min(size)) {
        write_user(new, &bytes);
    }
    new
}

fn heap_create(_: &mut Frame) -> u64 {
    HEAP // one heap for everything, for now
}

fn protection(protect: u32) -> (bool, bool) {
    let exec = protect & 0xF0 != 0;
    let write = protect & (0x04 | 0x08 | 0x40 | 0x80) != 0;
    (write, exec)
}

fn virtual_alloc(f: &mut Frame) -> u64 {
    let (addr, size, kind, protect) = (arg(f, 0), arg(f, 1), arg(f, 2) as u32, arg(f, 3) as u32);
    if size == 0 {
        return fail(ERROR_INVALID_PARAMETER);
    }
    let (write, exec) = protection(protect);
    let commit = kind & 0x1000 != 0;
    with_process(|p| {
        let (start, len) = if addr != 0 {
            // Inside an earlier reservation (usually a commit of part of it).
            let start = addr & !0xFFF;
            let end = (addr + size).next_multiple_of(4096);
            if !p.reserved.iter().any(|&(s, l)| start >= s && end <= s + l) {
                return fail(487); // ERROR_INVALID_ADDRESS
            }
            (start, end - start)
        } else {
            let len = size.next_multiple_of(4096);
            let start = p.valloc_next;
            if start + len > VALLOC_LIMIT {
                return fail(ERROR_NOT_ENOUGH_MEMORY);
            }
            p.valloc_next = (start + len).next_multiple_of(0x1_0000);
            p.reserved.push((start, len));
            (start, len)
        };
        if commit {
            if paging::map_user(p.pml4, start, len, true, exec).is_err() {
                return fail(ERROR_NOT_ENOUGH_MEMORY);
            }
            paging::protect_user(p.pml4, start, len, write, exec);
        }
        start
    })
    .unwrap_or(0)
}

fn virtual_free(_: &mut Frame) -> u64 {
    1 // stage 1: kept until the program ends
}

fn virtual_protect(f: &mut Frame) -> u64 {
    let (addr, size, protect, old) = (arg(f, 0), arg(f, 1), arg(f, 2) as u32, arg(f, 3));
    let (write, exec) = protection(protect);
    let ok = with_process(|p| {
        if !paging::user_range_ok(p.pml4, addr, size, false) {
            return false;
        }
        paging::protect_user(p.pml4, addr, size, write, exec);
        true
    });
    if ok != Some(true) {
        return fail(487);
    }
    if old != 0 {
        write_u32(old, 0x04);
    }
    1
}

fn output_debug_string_a(f: &mut Frame) -> u64 {
    if let Some(s) = read_cstr(arg(f, 0), 1024) {
        crate::print!("[debug] {}\n", String::from_utf8_lossy(&s).trim_end());
    }
    0
}

// ---- Files on the USB stick (folders and long names; see files.rs) ---------------------

/// A file an app has open. The whole file is kept in memory and written back to the
/// stick when it's closed, if it changed.
pub struct OpenFile {
    /// Path on the stick, from its top folder ("Apps\\Tool\\notes.txt").
    path: String,
    data: Vec<u8>,
    pos: u64,
    write: bool,
    dirty: bool,
}

use super::files::{read_path, stick_path};

fn create_file(f: &mut Frame, wide: bool) -> u64 {
    const INVALID: u64 = u64::MAX;
    let (access, disposition) = (arg(f, 1) as u32, arg(f, 4) as u32);
    let write = access & 0x4000_0000 != 0 || access & 0x1000_0000 != 0; // GENERIC_WRITE / ALL
    let Some(raw) = read_path(arg(f, 0), wide) else {
        set_last_error(ERROR_INVALID_PARAMETER);
        return INVALID;
    };
    let path = match stick_path(&raw, write || disposition != 3) {
        Ok(p) => p,
        Err(e) => {
            set_last_error(e);
            return INVALID;
        }
    };
    let existing = match super::files::read_file(&path) {
        Ok(d) => d,
        Err(e) => {
            set_last_error(e);
            return INVALID;
        }
    };
    let (data, dirty) = match (disposition, existing) {
        (1, Some(_)) => {
            set_last_error(80); // ERROR_FILE_EXISTS
            return INVALID;
        }
        (3 | 5, None) => {
            set_last_error(2); // ERROR_FILE_NOT_FOUND
            return INVALID;
        }
        (2 | 5, _) | (1, None) | (4, None) => (Vec::new(), true),
        (_, Some(d)) => (d, false),
        _ => {
            set_last_error(ERROR_INVALID_PARAMETER);
            return INVALID;
        }
    };
    if dirty && !write {
        set_last_error(5);
        return INVALID;
    }
    // A new file appears right away (as on Windows), even before it's written to.
    if dirty {
        if let Err(e) = super::files::write_file(&path, &[]) {
            set_last_error(e);
            return INVALID;
        }
    }
    with_process(|p| {
        let h = p.next_handle;
        p.next_handle += 4;
        p.files.insert(h, OpenFile { path, data, pos: 0, write, dirty });
        h
    })
    .unwrap_or(INVALID)
}

fn create_file_a(f: &mut Frame) -> u64 {
    create_file(f, false)
}

fn create_file_w(f: &mut Frame) -> u64 {
    create_file(f, true)
}

fn close_handle(f: &mut Frame) -> u64 {
    let h = arg(f, 0);
    if [STD_IN, STD_OUT, STD_ERR].contains(&h) || super::threads::close(h) || super::files::close_find(h) {
        return 1;
    }
    let Some(file) = with_process(|p| p.files.remove(&h)).flatten() else { return fail(ERROR_INVALID_HANDLE) };
    if file.dirty {
        // The ransomware guard compares what was there with what comes.
        if crate::ransom::protected(&file.path) {
            let mut old = alloc::vec![0u8; 4096];
            let n = super::files::read_range(&file.path, 0, &mut old).unwrap_or(0);
            crate::ransom::overwrite(&file.path, &old[..n], &file.data[..file.data.len().min(4096)]);
        }
        if let Err(e) = super::files::write_file(&file.path, &file.data) {
            return fail(e);
        }
    }
    1
}

/// FlushFileBuffers: write an open file's contents to the stick now.
fn flush_file_buffers(f: &mut Frame) -> u64 {
    let h = arg(f, 0);
    let pending = with_process(|p| {
        p.files.get_mut(&h).map(|file| {
            let out = file.dirty.then(|| (file.path.clone(), file.data.clone()));
            file.dirty = false;
            out
        })
    })
    .flatten();
    match pending {
        Some(Some((path, data))) => match super::files::write_file(&path, &data) {
            Ok(()) => 1,
            Err(e) => fail(e),
        },
        _ => 1,
    }
}

/// Read from an open file: Some(bytes) or None if it isn't a file handle.
fn file_read(h: u64, len: u64) -> Option<Vec<u8>> {
    with_process(|p| {
        p.files.get_mut(&h).map(|file| {
            let start = file.pos.min(file.data.len() as u64) as usize;
            let end = (start + len as usize).min(file.data.len());
            file.pos = end as u64;
            file.data[start..end].to_vec()
        })
    })
    .flatten()
}

fn file_write(h: u64, bytes: &[u8]) -> Option<bool> {
    with_process(|p| {
        p.files.get_mut(&h).map(|file| {
            if !file.write {
                return false;
            }
            let start = file.pos as usize;
            if start + bytes.len() > 256 << 20 {
                return false; // 256 MiB per file while files live in memory
            }
            if file.data.len() < start + bytes.len() {
                file.data.resize(start + bytes.len(), 0);
            }
            file.data[start..start + bytes.len()].copy_from_slice(bytes);
            file.pos += bytes.len() as u64;
            file.dirty = true;
            true
        })
    })
    .flatten()
}

fn get_file_size(f: &mut Frame) -> u64 {
    let (h, high) = (arg(f, 0), arg(f, 1));
    let Some(size) = with_process(|p| p.files.get(&h).map(|f| f.data.len() as u64)).flatten() else {
        return fail(ERROR_INVALID_HANDLE) as u32 as u64 | 0xFFFF_FFFF;
    };
    if high != 0 {
        write_u32(high, (size >> 32) as u32);
    }
    size as u32 as u64
}

fn get_file_size_ex(f: &mut Frame) -> u64 {
    let (h, out) = (arg(f, 0), arg(f, 1));
    match with_process(|p| p.files.get(&h).map(|f| f.data.len() as u64)).flatten() {
        Some(size) if write_u64(out, size) => 1,
        _ => fail(ERROR_INVALID_HANDLE),
    }
}

/// Move the file position: method 0 = from start, 1 = from current, 2 = from end.
fn seek(h: u64, dist: i64, method: u32) -> Option<u64> {
    with_process(|p| {
        let file = p.files.get_mut(&h)?;
        let from = match method {
            0 => 0,
            1 => file.pos as i64,
            2 => file.data.len() as i64,
            _ => return None,
        };
        let to = from.checked_add(dist).filter(|&t| t >= 0)?;
        file.pos = to as u64;
        Some(file.pos)
    })
    .flatten()
}

fn set_file_pointer(f: &mut Frame) -> u64 {
    let (h, low, high_ptr, method) = (arg(f, 0), arg(f, 1) as i32, arg(f, 2), arg(f, 3) as u32);
    let dist = if high_ptr != 0 {
        let high = read_user(high_ptr, 4).map(|b| i32::from_le_bytes(b.try_into().unwrap())).unwrap_or(0);
        ((high as i64) << 32) | (low as u32 as i64)
    } else {
        low as i64
    };
    match seek(h, dist, method) {
        Some(pos) => {
            if high_ptr != 0 {
                write_u32(high_ptr, (pos >> 32) as u32);
            }
            pos as u32 as u64
        }
        None => fail(131) as u32 as u64 | 0xFFFF_FFFF, // ERROR_NEGATIVE_SEEK, INVALID_SET_FILE_POINTER
    }
}

fn set_file_pointer_ex(f: &mut Frame) -> u64 {
    let (h, dist, out, method) = (arg(f, 0), arg(f, 1) as i64, arg(f, 2), arg(f, 3) as u32);
    match seek(h, dist, method) {
        Some(pos) => {
            if out != 0 {
                write_u64(out, pos);
            }
            1
        }
        None => fail(131),
    }
}

// ---- Odds and ends the C runtimes' start-up code calls ---------------------------------

/// VirtualQuery: describe the memory at an address (MEMORY_BASIC_INFORMATION, 48 bytes).
fn virtual_query(f: &mut Frame) -> u64 {
    let (addr, out, len) = (arg(f, 0), arg(f, 1), arg(f, 2));
    if len < 48 {
        return fail(24); // ERROR_BAD_LENGTH
    }
    let page = addr & !0xFFF;
    let mapped = with_process(|p| paging::user_range_ok(p.pml4, page, 1, false)).unwrap_or(false);
    let writable = mapped && with_process(|p| paging::user_range_ok(p.pml4, page, 1, true)).unwrap_or(false);
    let mut m = [0u8; 48];
    m[0..8].copy_from_slice(&page.to_le_bytes());
    m[8..16].copy_from_slice(&page.to_le_bytes());
    m[16..20].copy_from_slice(&0x40u32.to_le_bytes());
    m[24..32].copy_from_slice(&0x1000u64.to_le_bytes());
    let (state, protect) = if !mapped { (0x10000u32, 1u32) } else if writable { (0x1000, 0x04) } else { (0x1000, 0x20) };
    m[32..36].copy_from_slice(&state.to_le_bytes()); // MEM_COMMIT / MEM_FREE
    m[36..40].copy_from_slice(&protect.to_le_bytes());
    m[40..44].copy_from_slice(&(if mapped { 0x20000u32 } else { 0 }).to_le_bytes()); // MEM_PRIVATE
    if write_user(out, &m) { 48 } else { fail(ERROR_INVALID_PARAMETER) }
}

/// MultiByteToWideChar(cp, flags, src, srclen, dst, dstlen): UTF-8 (and ASCII) only.
/// lstrlenW(s): characters before the 0 (NULL: 0).
fn lstrlen_w(f: &mut Frame) -> u64 {
    let s = arg(f, 0);
    let mut n = 0u64;
    while s != 0 && n < 1 << 24 {
        match read_user(s + n * 2, 2) {
            Some(b) if b != [0, 0] => n += 1,
            _ => break,
        }
    }
    n as u32 as u64
}

fn lstrlen_a(f: &mut Frame) -> u64 {
    let s = arg(f, 0);
    if s == 0 { 0 } else { read_cstr(s, 1 << 24).map_or(0, |b| b.len() as u64) }
}

fn multi_byte_to_wide_char(f: &mut Frame) -> u64 {
    let (src, srclen, dst, dstlen) = (arg(f, 2), arg(f, 3) as i32, arg(f, 4), arg(f, 5) as i32);
    let bytes = if srclen < 0 {
        let Some(mut b) = read_cstr(src, 1 << 20) else { return fail(ERROR_INVALID_PARAMETER) };
        b.push(0);
        b
    } else {
        let Some(b) = read_user(src, srclen as u64) else { return fail(ERROR_INVALID_PARAMETER) };
        b
    };
    let units: Vec<u16> = String::from_utf8_lossy(&bytes).encode_utf16().collect();
    if dstlen == 0 {
        return units.len() as u64;
    }
    if units.len() > dstlen as usize {
        return fail(122); // ERROR_INSUFFICIENT_BUFFER
    }
    let out: Vec<u8> = units.iter().flat_map(|u| u.to_le_bytes()).collect();
    if write_user(dst, &out) { units.len() as u64 } else { fail(ERROR_INVALID_PARAMETER) }
}

/// WideCharToMultiByte(cp, flags, src, srclen, dst, dstlen, default, used): to UTF-8.
fn wide_char_to_multi_byte(f: &mut Frame) -> u64 {
    let (src, srclen, dst, dstlen) = (arg(f, 2), arg(f, 3) as i32, arg(f, 4), arg(f, 5) as i32);
    let mut units = Vec::new();
    if srclen < 0 {
        loop {
            let Some(b) = read_user(src + units.len() as u64 * 2, 2) else { return fail(ERROR_INVALID_PARAMETER) };
            let u = u16::from_le_bytes([b[0], b[1]]);
            units.push(u);
            if u == 0 || units.len() > 1 << 20 {
                break;
            }
        }
    } else {
        let Some(b) = read_user(src, srclen as u64 * 2) else { return fail(ERROR_INVALID_PARAMETER) };
        units = b.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
    }
    let text: String = char::decode_utf16(units).map(|c| c.unwrap_or('?')).collect();
    let out = text.as_bytes();
    if dstlen == 0 {
        return out.len() as u64;
    }
    if out.len() > dstlen as usize {
        return fail(122);
    }
    if write_user(dst, out) { out.len() as u64 } else { fail(ERROR_INVALID_PARAMETER) }
}

/// GetStartupInfoA/W: a zeroed STARTUPINFO (104 bytes) with its size filled in.
fn get_startup_info(f: &mut Frame) -> u64 {
    let mut s = [0u8; 104];
    s[0..4].copy_from_slice(&104u32.to_le_bytes());
    write_user(arg(f, 0), &s);
    0
}

fn get_environment_variable(_: &mut Frame) -> u64 {
    fail(203) // ERROR_ENVVAR_NOT_FOUND
}

/// Every function we have, by name. Order doesn't matter.
static FUNCS: &[(&str, Func)] = &[
    ("GetStdHandle", get_std_handle),
    ("WriteFile", write_file),
    ("WriteConsoleA", write_console_a),
    ("WriteConsoleW", write_console_w),
    ("ReadFile", read_file),
    ("ReadConsoleA", read_console_a),
    ("ReadConsoleW", read_console_w),
    ("GetConsoleMode", get_console_mode),
    ("SetConsoleMode", ok),
    ("SetConsoleOutputCP", ok),
    ("SetConsoleCP", ok),
    ("GetConsoleOutputCP", utf8_code_page),
    ("GetConsoleCP", utf8_code_page),
    ("GetACP", utf8_code_page),
    ("GetFileType", get_file_type),
    ("FlushFileBuffers", flush_file_buffers),
    ("ExitProcess", exit_process),
    ("TerminateProcess", terminate_process),
    ("GetCommandLineA", get_command_line_a),
    ("GetCommandLineW", get_command_line_w),
    ("GetModuleFileNameA", get_module_file_name_a),
    ("GetModuleFileNameW", get_module_file_name_w),
    ("GetLastError", get_last_error),
    ("SetLastError", set_last_error_fn),
    ("GetCurrentProcess", get_current_process),
    ("GetCurrentThread", get_current_thread),
    ("GetCurrentProcessId", get_current_process_id),
    ("GetCurrentThreadId", get_current_thread_id),
    ("IsDebuggerPresent", zero),
    ("GetTickCount", get_tick_count),
    ("GetTickCount64", get_tick_count64),
    ("QueryPerformanceCounter", query_performance_counter),
    ("QueryPerformanceFrequency", query_performance_frequency),
    ("GetSystemTimeAsFileTime", get_system_time_as_file_time),
    ("Sleep", sleep),
    ("GetProcessHeap", get_process_heap),
    ("HeapCreate", heap_create),
    ("HeapAlloc", heap_alloc),
    ("HeapFree", heap_free),
    ("HeapReAlloc", heap_realloc),
    ("HeapSize", heap_size),
    ("VirtualAlloc", virtual_alloc),
    ("VirtualFree", virtual_free),
    ("VirtualProtect", virtual_protect),
    ("OutputDebugStringA", output_debug_string_a),
    ("CreateFileA", create_file_a),
    ("CreateFileW", create_file_w),
    ("CloseHandle", close_handle),
    ("GetFileSize", get_file_size),
    ("GetFileSizeEx", get_file_size_ex),
    ("SetFilePointer", set_file_pointer),
    ("SetFilePointerEx", set_file_pointer_ex),
    ("SetUnhandledExceptionFilter", zero),
    ("VirtualQuery", virtual_query),
    ("MultiByteToWideChar", multi_byte_to_wide_char),
    ("lstrlenW", lstrlen_w),
    ("lstrlenA", lstrlen_a),
    ("WideCharToMultiByte", wide_char_to_multi_byte),
    ("IsDBCSLeadByteEx", zero),
    ("IsDBCSLeadByte", zero),
    ("GetStartupInfoA", get_startup_info),
    ("GetStartupInfoW", get_startup_info),
    ("GetEnvironmentVariableA", get_environment_variable),
    ("GetEnvironmentVariableW", get_environment_variable),
    ("SetConsoleCtrlHandler", ok),
];
