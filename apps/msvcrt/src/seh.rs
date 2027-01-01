//! Structured exception handling (x64), in user mode like Windows' ntdll.
//!
//! Programs and their C/C++ runtimes find out how to step back through stack frames
//! from each module's .pdata/.xdata (RUNTIME_FUNCTION + UNWIND_INFO). This file has the
//! pieces they call: RtlCaptureContext, RtlLookupFunctionEntry, RtlVirtualUnwind,
//! RtlUnwindEx, RtlRestoreContext, RaiseException (two-phase dispatch: find a handler,
//! then unwind to it), vectored handlers, the unhandled-exception filter, dynamic
//! function tables (JIT code), __C_specific_handler (C __try/__except/__finally), and
//! KiUserExceptionDispatcher, where the kernel sends processor faults (bad memory
//! access, divide by zero...) so programs can catch them too.
//!
//! The kernel loads these in place of kernel32/ntdll's functions of the same names
//! (src/user/modules.rs USER_MODE): stack walking runs inside the program, so a bug or
//! a hostile unwind table can only hurt that program.

use core::ffi::c_void;
use core::ptr::{null, null_mut};

#[link(name = "kernel32", kind = "raw-dylib")]
unsafe extern "system" {
    fn GetModuleHandleExW(flags: u32, name: *const u16, out: *mut u64) -> i32;
    /// Ours: report an exception nothing handled, and end the program.
    fn LzExceptionExit(code: u32, address: u64) -> !;
}

// ---- Records ---------------------------------------------------------------------------

#[repr(C)]
#[derive(Clone, Copy)]
pub struct ExceptionRecord {
    pub code: u32,
    pub flags: u32,
    pub record: *mut ExceptionRecord,
    pub address: u64,
    pub count: u32,
    pub info: [u64; 15],
}

/// CONTEXT (0x4D0 bytes). Integer registers start at 0x78 in the unwind-code order
/// (rax rcx rdx rbx rsp rbp rsi rdi r8..r15), then rip at 0xF8, the FXSAVE area at 0x100
/// (xmm0 at 0x1A0).
#[repr(C, align(16))]
#[derive(Clone, Copy)]
pub struct Context(pub [u64; 0x4D0 / 8]);

const GPR: usize = 0x78 / 8;
const RIP: usize = 0xF8 / 8;
const XMM: usize = 0x1A0 / 8;
const RSP: usize = GPR + 4;
const RAX: usize = GPR;

impl Context {
    const fn zero() -> Context {
        Context([0; 0x4D0 / 8])
    }
    fn rip(&self) -> u64 {
        self.0[RIP]
    }
    fn rsp(&self) -> u64 {
        self.0[RSP]
    }
}

#[repr(C)]
pub struct RuntimeFunction {
    begin: u32,
    end: u32,
    unwind: u32,
}

#[repr(C)]
pub struct DispatcherContext {
    control_pc: u64,
    image_base: u64,
    function_entry: *const RuntimeFunction,
    establisher_frame: u64,
    target_ip: u64,
    context: *mut Context,
    handler: u64,
    handler_data: *mut c_void,
    history: *mut c_void,
    scope_index: u32,
    fill: u32,
}

#[repr(C)]
pub struct ExceptionPointers {
    record: *mut ExceptionRecord,
    context: *mut Context,
}

type LanguageHandler = unsafe extern "system" fn(*mut ExceptionRecord, u64, *mut Context, *mut DispatcherContext) -> u32;
type Filter = unsafe extern "system" fn(*mut ExceptionPointers) -> i32;

const CONTINUE_EXECUTION: u32 = 0;
const CONTINUE_SEARCH: u32 = 1;
const NONCONTINUABLE: u32 = 1;
const UNWINDING: u32 = 2;
const EXIT_UNWIND: u32 = 4;
const TARGET_UNWIND: u32 = 0x20;
const UNW_EHANDLER: u32 = 1;
const UNW_UHANDLER: u32 = 2;
const UNW_CHAININFO: u8 = 4;
const STATUS_UNWIND: u32 = 0xC000_0027;
const STATUS_NONCONTINUABLE: u32 = 0xC000_0025;
const STATUS_INVALID_DISPOSITION: u32 = 0xC000_0026;

// ---- Capture and restore ---------------------------------------------------------------

core::arch::global_asm!(
    ".globl RtlCaptureContext",
    "RtlCaptureContext:",
    "pushfq",
    "mov [rcx+0x78], rax",
    "mov [rcx+0x80], rcx",
    "mov [rcx+0x88], rdx",
    "mov [rcx+0x90], rbx",
    "mov [rcx+0xA0], rbp",
    "mov [rcx+0xA8], rsi",
    "mov [rcx+0xB0], rdi",
    "mov [rcx+0xB8], r8",
    "mov [rcx+0xC0], r9",
    "mov [rcx+0xC8], r10",
    "mov [rcx+0xD0], r11",
    "mov [rcx+0xD8], r12",
    "mov [rcx+0xE0], r13",
    "mov [rcx+0xE8], r14",
    "mov [rcx+0xF0], r15",
    "mov word ptr [rcx+0x38], cs",
    "mov word ptr [rcx+0x3A], ds",
    "mov word ptr [rcx+0x3C], es",
    "mov word ptr [rcx+0x3E], fs",
    "mov word ptr [rcx+0x40], gs",
    "mov word ptr [rcx+0x42], ss",
    "pop rax",
    "mov [rcx+0x44], eax",
    "lea rax, [rsp+8]",
    "mov [rcx+0x98], rax", // the caller's rsp after this returns
    "mov rax, [rsp]",
    "mov [rcx+0xF8], rax", // ... and where it continues
    "fxsave [rcx+0x100]",
    "stmxcsr [rcx+0x34]",
    "mov dword ptr [rcx+0x30], 0x10000F", // CONTEXT_AMD64 | control, integer, segments, floating point
    "mov rax, [rcx+0x78]",
    "ret",
    "",
    ".globl RtlRestoreContext",
    "RtlRestoreContext:",
    "fxrstor [rcx+0x100]",
    "ldmxcsr [rcx+0x34]",
    "mov rdx, [rcx+0x88]",
    "mov rbx, [rcx+0x90]",
    "mov rbp, [rcx+0xA0]",
    "mov rsi, [rcx+0xA8]",
    "mov rdi, [rcx+0xB0]",
    "mov r8, [rcx+0xB8]",
    "mov r9, [rcx+0xC0]",
    "mov r10, [rcx+0xC8]",
    "mov r11, [rcx+0xD0]",
    "mov r12, [rcx+0xD8]",
    "mov r13, [rcx+0xE0]",
    "mov r14, [rcx+0xE8]",
    "mov r15, [rcx+0xF0]",
    // Switch to the target stack; put rip, flags, rax and rcx just below it.
    "mov rax, [rcx+0x98]",
    "sub rax, 32",
    "mov r11, [rcx+0xF8]",
    "mov [rax+24], r11",
    "mov r11d, [rcx+0x44]",
    "and r11d, 0xCD5", // arithmetic flags + direction only
    "mov [rax+16], r11",
    "mov r11, [rcx+0x78]",
    "mov [rax+8], r11",
    "mov r11, [rcx+0x80]",
    "mov [rax], r11",
    "mov r11, [rcx+0xD0]",
    "mov rsp, rax",
    "pop rcx",
    "pop rax",
    "popfq",
    "ret",
);

unsafe extern "system" {
    pub fn RtlCaptureContext(ctx: *mut Context);
    pub fn RtlRestoreContext(ctx: *const Context, rec: *const ExceptionRecord) -> !;
}

// ---- Finding unwind data ---------------------------------------------------------------

/// Function tables registered at run time for generated code (JavaScript engines...).
#[derive(Clone, Copy)]
struct DynTable {
    table: *const RuntimeFunction,
    count: u32,
    base: u64,
    start: u64,
    end: u64,
}
const NO_TABLE: DynTable = DynTable { table: null(), count: 0, base: 0, start: 0, end: 0 };
static mut TABLES: [DynTable; 64] = [NO_TABLE; 64];
static LOCK: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

fn lock() {
    while LOCK.swap(true, core::sync::atomic::Ordering::Acquire) {
        core::hint::spin_loop();
    }
}
fn unlock() {
    LOCK.store(false, core::sync::atomic::Ordering::Release);
}

unsafe fn search(table: *const RuntimeFunction, count: u32, rva: u64) -> *const RuntimeFunction {
    let (mut lo, mut hi) = (0i64, count as i64 - 1);
    while lo <= hi {
        let mid = (lo + hi) / 2;
        let f = table.add(mid as usize);
        if rva < (*f).begin as u64 {
            hi = mid - 1;
        } else if rva >= (*f).end as u64 {
            lo = mid + 1;
        } else {
            return f;
        }
    }
    null()
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn RtlPcToFileHeader(pc: u64, base: *mut u64) -> u64 {
    let mut h = 0u64;
    GetModuleHandleExW(4 | 2, pc as *const u16, &mut h); // from address, no reference
    *base = h;
    h
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn RtlLookupFunctionEntry(pc: u64, base: *mut u64, _history: *mut c_void) -> *const RuntimeFunction {
    let mut h = 0u64;
    if GetModuleHandleExW(4 | 2, pc as *const u16, &mut h) != 0 && h != 0 {
        let pe = h + *((h + 0x3C) as *const u32) as u64;
        let opt = pe + 24;
        if *(opt as *const u16) == 0x20B && *((opt + 108) as *const u32) > 3 {
            let rva = *((opt + 112 + 3 * 8) as *const u32) as u64;
            let size = *((opt + 112 + 3 * 8 + 4) as *const u32);
            *base = h;
            return if rva == 0 { null() } else { search((h + rva) as *const RuntimeFunction, size / 12, pc - h) };
        }
    }
    lock();
    let mut found = null();
    for t in TABLES.iter() {
        if !t.table.is_null() && pc >= t.start && pc < t.end {
            // Growable tables are sorted; others may not be, so look at every entry.
            for i in 0..t.count as usize {
                let f = t.table.add(i);
                if pc - t.base >= (*f).begin as u64 && pc - t.base < (*f).end as u64 {
                    *base = t.base;
                    found = f;
                    break;
                }
            }
        }
    }
    unlock();
    found
}

unsafe fn add_table(t: DynTable) -> bool {
    lock();
    let slot = TABLES.iter_mut().find(|s| s.table.is_null());
    let ok = slot.is_some();
    if let Some(s) = slot {
        *s = t;
    }
    unlock();
    ok
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn RtlAddFunctionTable(table: *const RuntimeFunction, count: u32, base: u64) -> u8 {
    let (mut start, mut end) = (u64::MAX, 0);
    for i in 0..count as usize {
        let f = &*table.add(i);
        start = start.min(base + f.begin as u64);
        end = end.max(base + f.end as u64);
    }
    add_table(DynTable { table, count, base, start, end }) as u8
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn RtlDeleteFunctionTable(table: *const RuntimeFunction) -> u8 {
    lock();
    let mut ok = false;
    for t in TABLES.iter_mut() {
        if t.table == table {
            *t = NO_TABLE;
            ok = true;
        }
    }
    unlock();
    ok as u8
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn RtlAddGrowableFunctionTable(handle: *mut *mut c_void, table: *const RuntimeFunction, count: u32, _max: u32, start: u64, end: u64) -> u32 {
    if add_table(DynTable { table, count, base: start, start, end }) {
        *handle = table as *mut c_void;
        0
    } else {
        0xC000_0017 // STATUS_NO_MEMORY
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn RtlGrowFunctionTable(handle: *mut c_void, count: u32) {
    lock();
    for t in TABLES.iter_mut() {
        if t.table == handle as *const RuntimeFunction {
            t.count = count;
        }
    }
    unlock();
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn RtlDeleteGrowableFunctionTable(handle: *mut c_void) {
    RtlDeleteFunctionTable(handle as *const RuntimeFunction);
}

// ---- Stepping back one frame -------------------------------------------------------------

/// Unwind-code slots each operation takes.
fn slots(op: u16, info: u16) -> usize {
    match op {
        1 => if info == 0 { 2 } else { 3 },
        4 | 8 | 6 => 2,
        5 | 9 => 3,
        _ => 1,
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn RtlVirtualUnwind(
    kind: u32,
    base: u64,
    pc: u64,
    function: *const RuntimeFunction,
    ctx: *mut Context,
    handler_data: *mut *mut c_void,
    frame_out: *mut u64,
    _nonvolatile: *mut c_void,
) -> u64 {
    let c = &mut (*ctx).0;
    let mut f = function;
    let offset = pc.wrapping_sub(base + (*f).begin as u64);
    let mut first = true;
    let mut mach_frame = false;
    let mut info;
    let mut in_prolog;
    loop {
        info = (base + (*f).unwind as u64) as *const u8;
        let prolog = *info.add(1) as u64;
        let count = *info.add(2) as usize;
        let freg = (*info.add(3) & 15) as usize;
        let foff = (*info.add(3) >> 4) as u64 * 16;
        let codes = info.add(4) as *const u16;
        in_prolog = first && offset < prolog;
        let done = |code: u16| !in_prolog || (code & 0xFF) as u64 <= offset;

        // The establisher frame: the frame register's base once the prolog set it, else rsp.
        let mut frame = c[RSP];
        if freg != 0 {
            let mut set = !in_prolog;
            let mut i = 0;
            while i < count && !set {
                let code = *codes.add(i);
                set = (code >> 8) & 15 == 3 && done(code);
                i += slots((code >> 8) & 15, code >> 12);
            }
            if set {
                frame = c[GPR + freg].wrapping_sub(foff);
            }
        }
        if first {
            *frame_out = frame;
        }

        let mut i = 0;
        while i < count {
            let code = *codes.add(i);
            let (op, op_info) = ((code >> 8) & 15, (code >> 12) as usize);
            let n = slots(op, op_info as u16);
            if !done(code) {
                i += n;
                continue;
            }
            let slot = |k: usize| *codes.add(i + k) as u64;
            match op {
                0 => {
                    c[GPR + op_info] = *(c[RSP] as *const u64);
                    c[RSP] += 8;
                }
                1 => c[RSP] += if op_info == 0 { slot(1) * 8 } else { slot(1) | slot(2) << 16 },
                2 => c[RSP] += op_info as u64 * 8 + 8,
                3 => c[RSP] = c[GPR + freg].wrapping_sub(foff),
                4 => c[GPR + op_info] = *((frame + slot(1) * 8) as *const u64),
                5 => c[GPR + op_info] = *((frame + (slot(1) | slot(2) << 16)) as *const u64),
                8 | 9 => {
                    let at = frame + if op == 8 { slot(1) * 16 } else { slot(1) | slot(2) << 16 };
                    c[XMM + 2 * op_info] = *(at as *const u64);
                    c[XMM + 2 * op_info + 1] = *((at + 8) as *const u64);
                }
                10 => {
                    // Machine frame (interrupt): [error code] rip cs rflags rsp ss.
                    let at = c[RSP] + if op_info != 0 { 8 } else { 0 };
                    c[RIP] = *(at as *const u64);
                    c[RSP] = *((at + 24) as *const u64);
                    mach_frame = true;
                }
                _ => {}
            }
            i += n;
        }
        if *info & (UNW_CHAININFO << 3) == 0 {
            break;
        }
        f = codes.add((count + 1) & !1) as *const RuntimeFunction;
        first = false;
    }
    if !mach_frame {
        c[RIP] = *(c[RSP] as *const u64);
        c[RSP] += 8;
    }
    let flags = (*info >> 3) as u32;
    let first_prolog = offset < *((base + (*function).unwind as u64 + 1) as *const u8) as u64;
    if !first_prolog && flags & kind != 0 {
        let count = *info.add(2) as usize;
        let at = info.add(4 + 2 * ((count + 1) & !1)) as *const u32;
        *handler_data = at.add(1) as *mut c_void;
        return base + *at as u64;
    }
    let _ = in_prolog;
    0
}

/// Step `ctx` back one frame; returns (handler, data, establisher frame, base, entry).
unsafe fn step(ctx: &mut Context, kind: u32) -> (u64, *mut c_void, u64, u64, *const RuntimeFunction) {
    let mut base = 0;
    let pc = ctx.rip();
    let fe = RtlLookupFunctionEntry(pc, &mut base, null_mut());
    if fe.is_null() {
        // A leaf function: nothing pushed but the return address.
        let frame = ctx.rsp();
        ctx.0[RIP] = *(ctx.rsp() as *const u64);
        ctx.0[RSP] += 8;
        return (0, null_mut(), frame, 0, fe);
    }
    let mut data = null_mut();
    let mut frame = 0;
    let h = RtlVirtualUnwind(kind, base, pc, fe, ctx, &mut data, &mut frame, null_mut());
    (h, data, frame, base, fe)
}

fn stack_base() -> u64 {
    let v: u64;
    // SAFETY: GS points at this thread's TEB; +8 is the top of its stack.
    unsafe { core::arch::asm!("mov {}, gs:[8]", out(reg) v, options(nostack, readonly)) };
    v
}

fn walkable(ctx: &Context) -> bool {
    let top = stack_base();
    ctx.rip() >= 0x10000 && ctx.rsp() != 0 && (top == 0 || ctx.rsp() < top)
}

// ---- Dispatch ----------------------------------------------------------------------------

static mut VECTORED: [u64; 32] = [0; 32];
static mut UNHANDLED: u64 = 0;

#[unsafe(no_mangle)]
pub unsafe extern "system" fn AddVectoredExceptionHandler(first: u32, handler: u64) -> *mut c_void {
    lock();
    let mut ok = false;
    if first != 0 {
        if VECTORED[31] == 0 {
            VECTORED.copy_within(0..31, 1);
            VECTORED[0] = handler;
            ok = true;
        }
    } else if let Some(s) = VECTORED.iter_mut().find(|s| **s == 0) {
        *s = handler;
        ok = true;
    }
    unlock();
    if ok { handler as *mut c_void } else { null_mut() }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn RemoveVectoredExceptionHandler(h: *mut c_void) -> u32 {
    lock();
    let mut found = false;
    if let Some(k) = VECTORED.iter().position(|s| *s == h as u64) {
        VECTORED.copy_within(k + 1..32, k);
        VECTORED[31] = 0;
        found = true;
    }
    unlock();
    found as u32
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn SetUnhandledExceptionFilter(filter: u64) -> u64 {
    core::mem::replace(&mut UNHANDLED, filter)
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn UnhandledExceptionFilter(_p: *mut ExceptionPointers) -> i32 {
    0 // EXCEPTION_CONTINUE_SEARCH: the program ends
}

/// Phase 1: find a frame whose handler takes the exception. Returns only to end the
/// program (handlers that accept it unwind away and never come back here).
unsafe fn dispatch(rec: *mut ExceptionRecord, ctx: *mut Context) -> ! {
    let mut ptrs = ExceptionPointers { record: rec, context: ctx };
    for k in 0..32 {
        let h = VECTORED[k];
        if h == 0 {
            break;
        }
        let f: Filter = core::mem::transmute(h);
        if f(&mut ptrs) == -1 {
            RtlRestoreContext(ctx, rec);
        }
    }
    let mut cur = *ctx;
    for _ in 0..4096 {
        if !walkable(&cur) {
            break;
        }
        let mut next = cur;
        let (handler, data, frame, base, fe) = step(&mut next, UNW_EHANDLER);
        if handler != 0 {
            let mut dc = DispatcherContext {
                control_pc: cur.rip(),
                image_base: base,
                function_entry: fe,
                establisher_frame: frame,
                target_ip: 0,
                context: &mut cur,
                handler,
                handler_data: data,
                history: null_mut(),
                scope_index: 0,
                fill: 0,
            };
            let h: LanguageHandler = core::mem::transmute(handler);
            match h(rec, frame, ctx, &mut dc) {
                CONTINUE_EXECUTION => {
                    if (*rec).flags & NONCONTINUABLE != 0 {
                        LzExceptionExit(STATUS_NONCONTINUABLE, (*rec).address);
                    }
                    RtlRestoreContext(ctx, rec);
                }
                CONTINUE_SEARCH => {}
                2 => {} // nested exception: keep looking further up
                _ => LzExceptionExit(STATUS_INVALID_DISPOSITION, (*rec).address),
            }
        }
        cur = next;
    }
    if UNHANDLED != 0 {
        let f: Filter = core::mem::transmute(UNHANDLED);
        if f(&mut ptrs) == -1 {
            RtlRestoreContext(ctx, rec);
        }
    }
    LzExceptionExit((*rec).code, (*rec).address)
}

/// The context of whoever called the function that captured `ctx`.
unsafe fn to_caller(ctx: &mut Context) {
    step(ctx, 0);
}

#[unsafe(no_mangle)]
#[inline(never)]
pub unsafe extern "system" fn RaiseException(code: u32, flags: u32, count: u32, args: *const u64) {
    let mut rec = ExceptionRecord { code, flags: flags & NONCONTINUABLE, record: null_mut(), address: 0, count: 0, info: [0; 15] };
    if !args.is_null() {
        rec.count = count.min(15);
        for i in 0..rec.count as usize {
            rec.info[i] = *args.add(i);
        }
    }
    let mut ctx = Context::zero();
    RtlCaptureContext(&mut ctx);
    to_caller(&mut ctx);
    rec.address = ctx.rip();
    dispatch(&mut rec, &mut ctx);
}

#[unsafe(no_mangle)]
#[inline(never)]
pub unsafe extern "system" fn RtlRaiseException(rec: *mut ExceptionRecord) {
    let mut ctx = Context::zero();
    RtlCaptureContext(&mut ctx);
    to_caller(&mut ctx);
    (*rec).address = ctx.rip();
    dispatch(rec, &mut ctx);
}

/// Where the kernel sends a processor fault: rsp points at the CONTEXT, followed by the
/// EXCEPTION_RECORD (both on the program's stack, below where it was).
#[unsafe(no_mangle)]
pub unsafe extern "system" fn LzDispatchFault(ctx: *mut Context, rec: *mut ExceptionRecord) -> ! {
    dispatch(rec, ctx)
}

// Unwind data says how to step back out of here into the faulting code: the saved
// registers are in the CONTEXT (rsp+32 here) and a machine frame follows the record.
core::arch::global_asm!(
    ".globl KiUserExceptionDispatcher",
    ".seh_proc KiUserExceptionDispatcher",
    "KiUserExceptionDispatcher:",
    ".seh_pushframe",
    ".seh_stackalloc 0x588",
    ".seh_savereg rbx, 0xB0",
    ".seh_savereg rbp, 0xC0",
    ".seh_savereg rsi, 0xC8",
    ".seh_savereg rdi, 0xD0",
    ".seh_savereg r12, 0xF8",
    ".seh_savereg r13, 0x100",
    ".seh_savereg r14, 0x108",
    ".seh_savereg r15, 0x110",
    ".seh_savexmm xmm6, 0x220",
    ".seh_savexmm xmm7, 0x230",
    ".seh_savexmm xmm8, 0x240",
    ".seh_savexmm xmm9, 0x250",
    ".seh_savexmm xmm10, 0x260",
    ".seh_savexmm xmm11, 0x270",
    ".seh_savexmm xmm12, 0x280",
    ".seh_savexmm xmm13, 0x290",
    ".seh_savexmm xmm14, 0x2A0",
    ".seh_savexmm xmm15, 0x2B0",
    ".seh_endprologue",
    "mov rcx, rsp",
    "lea rdx, [rsp+0x4D0]",
    "sub rsp, 32",
    "call LzDispatchFault",
    "ud2",
    ".seh_endproc",
);

// ---- Phase 2: unwinding ------------------------------------------------------------------

#[unsafe(no_mangle)]
#[inline(never)]
pub unsafe extern "system" fn RtlUnwindEx(target_frame: u64, target_ip: u64, rec: *mut ExceptionRecord, retval: u64, _orig: *mut Context, history: *mut c_void) {
    let mut local = ExceptionRecord { code: STATUS_UNWIND, flags: 0, record: null_mut(), address: 0, count: 0, info: [0; 15] };
    let mut ctx = Context::zero();
    RtlCaptureContext(&mut ctx);
    let rec = if rec.is_null() {
        local.address = ctx.rip();
        &mut local as *mut ExceptionRecord
    } else {
        rec
    };
    (*rec).flags |= UNWINDING | if target_frame == 0 { EXIT_UNWIND } else { 0 };
    // Start with our own caller: this function has nothing to clean up.
    to_caller(&mut ctx);
    for _ in 0..4096 {
        if !walkable(&ctx) {
            break;
        }
        let mut next = ctx;
        let (handler, data, frame, base, fe) = step(&mut next, UNW_UHANDLER);
        if target_frame != 0 && frame > target_frame {
            LzExceptionExit(STATUS_INVALID_DISPOSITION, ctx.rip()); // went past the target
        }
        if frame == target_frame {
            (*rec).flags |= TARGET_UNWIND;
        }
        if handler != 0 {
            let mut dc = DispatcherContext {
                control_pc: ctx.rip(),
                image_base: base,
                function_entry: fe,
                establisher_frame: frame,
                target_ip,
                context: &mut ctx,
                handler,
                handler_data: data,
                history,
                scope_index: 0,
                fill: 0,
            };
            let h: LanguageHandler = core::mem::transmute(handler);
            if h(rec, frame, &mut ctx, &mut dc) != CONTINUE_SEARCH {
                LzExceptionExit(STATUS_INVALID_DISPOSITION, ctx.rip());
            }
        }
        if frame == target_frame {
            break;
        }
        ctx = next;
    }
    if target_frame == 0 {
        LzExceptionExit((*rec).code, (*rec).address); // exit unwind: nothing to return to
    }
    ctx.0[RAX] = retval;
    ctx.0[RIP] = target_ip;
    RtlRestoreContext(&ctx, rec);
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn RtlUnwind(target_frame: u64, target_ip: u64, rec: *mut ExceptionRecord, retval: u64) {
    RtlUnwindEx(target_frame, target_ip, rec, retval, null_mut(), null_mut());
}

// ---- C structured exceptions (__try / __except / __finally) -------------------------------

#[repr(C)]
struct Scope {
    begin: u32,
    end: u32,
    handler: u32,
    jump: u32,
}

type ScopeFilter = unsafe extern "system" fn(*mut ExceptionPointers, u64) -> i32;
type Termination = unsafe extern "system" fn(u8, u64);

#[unsafe(no_mangle)]
pub unsafe extern "system" fn __C_specific_handler(rec: *mut ExceptionRecord, frame: u64, ctx: *mut Context, dc: *mut DispatcherContext) -> u32 {
    let dc = &mut *dc;
    let count = *(dc.handler_data as *const u32);
    let scopes = (dc.handler_data as *const u32).add(1) as *const Scope;
    let pc = dc.control_pc - dc.image_base;
    let inside = |s: &Scope, rva: u64| rva >= s.begin as u64 && rva < s.end as u64;
    if (*rec).flags & (UNWINDING | EXIT_UNWIND) != 0 {
        let target = dc.target_ip.wrapping_sub(dc.image_base);
        for i in dc.scope_index..count {
            let s = &*scopes.add(i as usize);
            if !inside(s, pc) {
                continue;
            }
            if (*rec).flags & TARGET_UNWIND != 0 && inside(s, target) && s.jump as u64 == target {
                break; // the __except we are unwinding to
            }
            if s.jump != 0 {
                continue; // an __except, not a __finally
            }
            dc.scope_index = i + 1;
            let f: Termination = core::mem::transmute(dc.image_base + s.handler as u64);
            f(1, frame);
        }
        return CONTINUE_SEARCH;
    }
    for i in dc.scope_index..count {
        let s = &*scopes.add(i as usize);
        if !inside(s, pc) || s.jump == 0 {
            continue;
        }
        if s.handler != 1 {
            let mut ptrs = ExceptionPointers { record: rec, context: ctx };
            let filter: ScopeFilter = core::mem::transmute(dc.image_base + s.handler as u64);
            match filter(&mut ptrs, frame) {
                0 => continue,
                r if r < 0 => return CONTINUE_EXECUTION,
                _ => {}
            }
        }
        RtlUnwindEx(frame, dc.image_base + s.jump as u64, rec, (*rec).code as u64, dc.context, dc.history);
    }
    CONTINUE_SEARCH
}
