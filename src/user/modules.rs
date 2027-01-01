//! DLLs: a program's own DLLs (beside its .exe), our DLLs (\ZARUS\), and the
//! functions the kernel serves itself (kernel32, ntdll, advapi32, ws2_32...).
//!
//! Each import is resolved in this order: a DLL already loaded; our own DLL for that
//! name (msvcrt / user32...); a DLL file in the program's folder, then in \ZARUS\;
//! else the kernel's own function of that name (win32::bind). Exports forwarded to
//! another DLL are followed. DLLs go at their own addresses from DLLS_START (never
//! where they ask: those would clash), and their DllMain runs before the program's
//! entry point, dependencies first.
//!
//! At run time LoadLibrary loads more (DllMain runs on the way back to the caller,
//! through a small trampoline), GetProcAddress finds exports and kernel functions
//! (null for ones we don't have, so programs can fall back as they do on old Windows).

use super::pe::{self, Loaded};
use super::win32::{self, arg, fail};
use super::{with_process, Frame, DLL_BASE, USER32_BASE};
use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

/// Where program DLLs go (one after another, 1 MiB apart).
pub const DLLS_START: u64 = 0x210_0000_0000;
pub const DLLS_END: u64 = 0x300_0000_0000;
/// Handles for DLLs whose functions the kernel serves (kernel32...): not mapped
/// anywhere, only recognised by GetProcAddress / GetModuleFileName.
const PSEUDO_BASE: u64 = 0x7F00_0000_0000;

/// DLLs served by the kernel's own functions: never looked for on disk (a program
/// can't bring its own kernel32 and get round the sandbox).
const SYSTEM: &[&str] = &[
    "kernel32.dll", "kernelbase.dll", "ntdll.dll", "advapi32.dll", "ws2_32.dll", "wsock32.dll", "shell32.dll", "ole32.dll",
    "oleaut32.dll", "shlwapi.dll", "comctl32.dll", "comdlg32.dll", "winmm.dll", "version.dll", "imm32.dll", "uxtheme.dll",
    "dwmapi.dll", "bcrypt.dll", "crypt32.dll", "secur32.dll", "iphlpapi.dll", "userenv.dll", "dbghelp.dll", "psapi.dll",
    "setupapi.dll", "winhttp.dll", "wininet.dll", "lzgui.dll",
];

#[derive(Clone)]
pub struct Module {
    /// Lower case, with ".dll".
    pub name: String,
    pub base: u64,
    pub size: u64,
    pub exports: BTreeMap<String, u64>,
    pub ordinals: BTreeMap<u32, u64>,
    pub forwards: BTreeMap<String, String>,
    /// Folder it came from as the program sees it ("" = our system folder).
    pub path: String,
}

fn canonical(dll: &str) -> String {
    let base = dll.rsplit(['\\', '/']).next().unwrap_or(dll).to_ascii_lowercase();
    if base.contains('.') { base } else { format!("{base}.dll") }
}

fn is_system(name: &str) -> bool {
    SYSTEM.contains(&name) || name.starts_with("api-ms-win-core-") || name.starts_with("ext-ms-")
}

/// kernel32/ntdll functions that run inside the program, in our msvcrt.dll
/// (apps/msvcrt/src/seh.rs): exception dispatch and stack unwinding walk the program's
/// own stack and tables, so they stay in user mode.
const USER_MODE: &[&str] = &[
    "RtlCaptureContext", "RtlRestoreContext", "RtlLookupFunctionEntry", "RtlVirtualUnwind", "RtlUnwindEx", "RtlUnwind",
    "RtlPcToFileHeader", "RaiseException", "RtlRaiseException", "AddVectoredExceptionHandler",
    "RemoveVectoredExceptionHandler", "SetUnhandledExceptionFilter", "UnhandledExceptionFilter", "RtlAddFunctionTable",
    "RtlDeleteFunctionTable", "RtlAddGrowableFunctionTable", "RtlGrowFunctionTable", "RtlDeleteGrowableFunctionTable",
    "KiUserExceptionDispatcher", "__C_specific_handler",
];

/// Our own DLLs: (file in \ZARUS\, where it goes, the module name it is known by).
fn ours(name: &str) -> Option<(usize, u64, &'static str)> {
    if name == "msvcrt.dll" || name == "ucrtbase.dll" || name.starts_with("api-ms-win-crt-") {
        Some((crate::sysfiles::MSVCRT, DLL_BASE, "msvcrt.dll"))
    } else if name == "user32.dll" || name == "gdi32.dll" {
        Some((crate::sysfiles::USER32, USER32_BASE, "user32.dll"))
    } else {
        None
    }
}

/// How an import becomes a kernel function stub.
pub enum Binder<'a> {
    /// While the program loads (its import list isn't in the process table yet).
    Start(&'a mut Vec<win32::Import>),
    /// LoadLibrary at run time.
    Running,
}

pub struct Linker<'a> {
    pml4: u64,
    /// The program's folder on the stick (real path, "" = top folder).
    dir: String,
    pub modules: Vec<Module>,
    loading: Vec<String>,
    pub next: u64,
    binder: Binder<'a>,
    /// DllMain to run, dependencies first: (entry, base).
    pub inits: Vec<(u64, u64)>,
    /// First error loading a DLL (it stops the program at start-up).
    pub error: Option<String>,
}

impl<'a> Linker<'a> {
    pub fn new(pml4: u64, dir: String, modules: Vec<Module>, next: u64, binder: Binder<'a>) -> Linker<'a> {
        Linker { pml4, dir, modules, loading: Vec::new(), next, binder, inits: Vec::new(), error: None }
    }

    fn stub(&mut self, dll: &str, func: &str) -> u64 {
        match &mut self.binder {
            Binder::Start(v) => win32::bind(v, dll, func),
            Binder::Running => win32::bind_running(self.pml4, dll, func),
        }
    }

    /// The address for import `func` of `dll`.
    pub fn resolve(&mut self, dll: &str, func: &str) -> u64 {
        self.resolve_depth(dll, func, 0)
    }

    fn resolve_depth(&mut self, dll: &str, func: &str, depth: u32) -> u64 {
        let mut name = canonical(dll);
        if is_system(&name) && USER_MODE.contains(&func) {
            name = String::from("msvcrt.dll");
        }
        if depth < 8 {
            if let Some(k) = self.find_or_load(&name) {
                if let Some(a) = self.export(k, func, depth) {
                    return a;
                }
            }
        }
        self.stub(&name, func)
    }

    fn export(&mut self, k: usize, func: &str, depth: u32) -> Option<u64> {
        let m = &self.modules[k];
        let found = match func.strip_prefix('#') {
            Some(n) => n.parse().ok().and_then(|n: u32| m.ordinals.get(&n).copied()),
            None => m.exports.get(func).copied(),
        };
        if found.is_some() {
            return found;
        }
        let fwd = m.forwards.get(func).cloned()?;
        let (to_dll, to_func) = fwd.rsplit_once('.')?;
        Some(self.resolve_depth(to_dll, to_func, depth + 1))
    }

    /// The module index for `name` (canonical), loading it if it's a file we have.
    pub fn find_or_load(&mut self, name: &str) -> Option<usize> {
        let known = ours(name).map_or(name, |o| o.2);
        if let Some(k) = self.modules.iter().position(|m| m.name == known) {
            return Some(k);
        }
        if self.loading.iter().any(|l| l == known) {
            return None; // a loop: that part binds to kernel stubs
        }
        let (bytes, base, path): (Vec<u8>, u64, String) = if let Some((file, base, _)) = ours(name) {
            (crate::sysfiles::bytes(file).to_vec(), base, String::new())
        } else if is_system(name) {
            return None;
        } else {
            let mut found = None;
            for folder in [self.dir.clone(), String::from(crate::sysfiles::DIR)] {
                let p = if folder.is_empty() { String::from(name) } else { format!("{folder}\\{name}") };
                if let Ok(Some(d)) = super::files::read_file(&p) {
                    found = Some((d, folder));
                    break;
                }
            }
            let (d, folder) = found?;
            let base = self.next;
            if base >= DLLS_END {
                self.error.get_or_insert_with(|| String::from("too many DLLs"));
                return None;
            }
            (d, base, folder)
        };
        if bytes.is_empty() {
            return None;
        }
        self.loading.push(String::from(known));
        let pml4 = self.pml4;
        let result = pe::load_with(&bytes, pml4, base, true, &mut |d, f| self.resolve(d, f));
        self.loading.retain(|l| l != known);
        match result {
            Ok(l) => {
                if base == self.next {
                    self.next = (l.base.max(base) + l.size).next_multiple_of(1 << 20) + (1 << 20);
                }
                Some(self.add(known, l, path))
            }
            Err(e) => {
                self.error.get_or_insert_with(|| format!("{name}: {e}"));
                None
            }
        }
    }

    fn add(&mut self, name: &str, l: Loaded, path: String) -> usize {
        if l.is_dll && l.entry != l.base {
            self.inits.push((l.entry, l.base));
        }
        self.modules.push(Module { name: String::from(name), base: l.base, size: l.size, exports: l.exports, ordinals: l.ordinals, forwards: l.forwards, path });
        self.modules.len() - 1
    }
}

// ---- Run-time functions (kernel32) ----------------------------------------------------------

/// Where the DllMain trampoline lives (written at start-up, see win32::setup).
pub const INIT_TRAMPOLINE: u64 = super::STUBS + super::STUBS_SIZE - 0x1000 + 0xE00;

/// The trampoline: pops (entry, base) pairs and calls DllMain(base, 1, 0) for each,
/// until entry 0; then pops the module handle into RAX and returns to the caller.
pub const TRAMPOLINE_CODE: &[u8] = &[
    0x58, // top: pop rax
    0x48, 0x85, 0xC0, // test rax, rax
    0x74, 0x15, // jz done
    0x59, // pop rcx
    0xBA, 1, 0, 0, 0, // mov edx, 1
    0x45, 0x31, 0xC0, // xor r8d, r8d
    0x48, 0x83, 0xEC, 0x28, // sub rsp, 40
    0xFF, 0xD0, // call rax
    0x48, 0x83, 0xC4, 0x28, // add rsp, 40
    0xEB, 0xE5, // jmp top
    0x58, // done: pop rax
    0xC3, // ret
];

fn pseudo_handle(name: &str) -> u64 {
    let k = SYSTEM.iter().position(|s| *s == name).unwrap_or(SYSTEM.len());
    PSEUDO_BASE + k as u64 * 0x10000
}

fn pseudo_name(h: u64) -> Option<&'static str> {
    if !(PSEUDO_BASE..PSEUDO_BASE + 0x100_0000).contains(&h) || h % 0x10000 != 0 {
        return None;
    }
    SYSTEM.get(((h - PSEUDO_BASE) / 0x10000) as usize).copied().or(Some("kernel32.dll"))
}

fn module_by_name(name: &str) -> Option<u64> {
    let known = ours(name).map_or(name, |o| o.2);
    with_process(|p| p.modules.iter().find(|m| m.name == known).map(|m| m.base)).flatten()
}

/// LoadLibrary(A|W)[Ex]: load a DLL (and what it needs), run their DllMain, return its handle.
fn load_library(f: &mut Frame, wide: bool) -> u64 {
    let Some(raw) = super::files::read_path(arg(f, 0), wide) else { return fail(87) };
    let name = canonical(&raw);
    if let Some(b) = module_by_name(&name) {
        return b;
    }
    if is_system(&name) {
        return pseudo_handle(&name);
    }
    let Some((pml4, dir, modules, next)) = with_process(|p| (p.pml4, p.app_dir.clone(), p.modules.clone(), p.next_dll)) else { return fail(126) };
    let mut l = Linker::new(pml4, dir, modules, next, Binder::Running);
    let k = l.find_or_load(&name);
    let (new_modules, inits, err) = (l.modules, l.inits, l.error);
    let next = l.next;
    with_process(|p| {
        p.modules = new_modules.clone();
        p.next_dll = next;
    });
    let Some(k) = k else {
        if let Some(e) = err {
            crate::println!("LoadLibrary {name}: {e}");
        }
        return fail(126); // ERROR_MOD_NOT_FOUND
    };
    let handle = new_modules[k].base;
    if inits.is_empty() {
        return handle;
    }
    // Return through the trampoline: [tramp][entry, base]...[0][handle][caller's return].
    let r = f.rsp; // points at the caller's return address
    let mut words: Vec<u64> = alloc::vec![INIT_TRAMPOLINE];
    for (e, b) in &inits {
        words.push(*e);
        words.push(*b);
    }
    words.push(0);
    words.push(handle);
    let new_rsp = r - 8 * words.len() as u64;
    let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
    if !super::write_user(new_rsp, &bytes) {
        return handle;
    }
    f.rsp = new_rsp;
    handle
}

fn load_library_a(f: &mut Frame) -> u64 {
    load_library(f, false)
}
fn load_library_w(f: &mut Frame) -> u64 {
    load_library(f, true)
}

fn free_library(_f: &mut Frame) -> u64 {
    1 // DLLs stay loaded until the program ends
}

fn get_proc_address(f: &mut Frame) -> u64 {
    let (h, p) = (arg(f, 0), arg(f, 1));
    let func = if p < 0x10000 {
        format!("#{p}")
    } else {
        match super::read_cstr(p, 512) {
            Some(b) => String::from_utf8_lossy(&b).into_owned(),
            None => return fail(87),
        }
    };
    let user_mode = pseudo_name(h).is_some() && USER_MODE.contains(&func.as_str());
    if let (Some(sys), false) = (pseudo_name(h), user_mode) {
        return if win32::has(&func) { win32::bind_running(super::current_pml4(), sys, &func) } else { fail(127) }; // ERROR_PROC_NOT_FOUND
    }
    let found = with_process(|p| {
        let k = if user_mode { 0 } else { p.modules.iter().position(|m| m.base == h)? };
        Some((p.pml4, p.app_dir.clone(), p.modules.clone(), p.next_dll, k))
    })
    .flatten();
    let Some((pml4, dir, modules, next, k)) = found else {
        // The program itself.
        return fail(127);
    };
    let mut l = Linker::new(pml4, dir, modules, next, Binder::Running);
    let a = if user_mode { Some(l.resolve("msvcrt.dll", &func)) } else { l.export(k, &func, 0) };
    if l.modules.len() != with_process(|p| p.modules.len()).unwrap_or(0) {
        let (m, n) = (l.modules.clone(), l.next);
        with_process(|p| {
            p.modules = m;
            p.next_dll = n;
        });
    }
    a.unwrap_or_else(|| fail(127))
}

/// GetModuleHandle(A|W): null = the program; else a loaded DLL or a system one.
fn get_module_handle(f: &mut Frame, wide: bool) -> u64 {
    if arg(f, 0) == 0 {
        return with_process(|p| p.image_base).unwrap_or(0);
    }
    let Some(raw) = super::files::read_path(arg(f, 0), wide) else { return fail(87) };
    let name = canonical(&raw);
    if let Some(b) = module_by_name(&name) {
        return b;
    }
    if is_system(&name) {
        return pseudo_handle(&name);
    }
    let prog = with_process(|p| p.name.clone()).unwrap_or_default();
    if name.eq_ignore_ascii_case(&prog) {
        return with_process(|p| p.image_base).unwrap_or(0);
    }
    fail(126)
}

fn get_module_handle_a(f: &mut Frame) -> u64 {
    get_module_handle(f, false)
}
fn get_module_handle_w(f: &mut Frame) -> u64 {
    get_module_handle(f, true)
}

/// GetModuleHandleEx(flags, name or address, &handle).
fn get_module_handle_ex(f: &mut Frame, wide: bool) -> u64 {
    let (flags, what, out) = (arg(f, 0), arg(f, 1), arg(f, 2));
    let h = if flags & 4 != 0 {
        // FROM_ADDRESS: the module containing that address.
        with_process(|p| {
            if (p.image_base..p.image_base + p.image_size).contains(&what) {
                Some(p.image_base)
            } else {
                p.modules.iter().find(|m| (m.base..m.base + m.size).contains(&what)).map(|m| m.base)
            }
        })
        .flatten()
        .unwrap_or(0)
    } else {
        let mut g = Frame { rcx: what, ..*f };
        get_module_handle(&mut g, wide)
    };
    super::write_u64(out, h);
    if h == 0 { fail(126) } else { 1 }
}

fn get_module_handle_ex_a(f: &mut Frame) -> u64 {
    get_module_handle_ex(f, false)
}
fn get_module_handle_ex_w(f: &mut Frame) -> u64 {
    get_module_handle_ex(f, true)
}

/// The path GetModuleFileName gives for a DLL handle (None: not a DLL).
pub fn file_name(h: u64) -> Option<String> {
    if let Some(sys) = pseudo_name(h) {
        return Some(format!("C:\\Windows\\System32\\{sys}"));
    }
    with_process(|p| p.modules.iter().find(|m| m.base == h).map(|m| if m.path.is_empty() || m.path == crate::sysfiles::DIR { format!("C:\\Windows\\System32\\{}", m.name) } else { format!("C:\\{}\\{}", m.path, m.name) })).flatten()
}

pub const FUNCS: &[(&str, win32::Func)] = &[
    ("LoadLibraryA", load_library_a),
    ("LoadLibraryW", load_library_w),
    ("LoadLibraryExA", load_library_a),
    ("LoadLibraryExW", load_library_w),
    ("FreeLibrary", free_library),
    ("GetProcAddress", get_proc_address),
    ("GetModuleHandleA", get_module_handle_a),
    ("GetModuleHandleW", get_module_handle_w),
    ("GetModuleHandleExA", get_module_handle_ex_a),
    ("GetModuleHandleExW", get_module_handle_ex_w),
];

/// Make the program's dir (real stick path of the folder holding the .exe).
pub fn dir_of(path: &str) -> String {
    path.rsplit_once(['\\', '/']).map(|(d, _)| String::from(d)).unwrap_or_default()
}
