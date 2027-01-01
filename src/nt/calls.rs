//! NT system calls that aren't about memory or files: processes, threads, waiting,
//! time, system information, and Wine's few "unix calls".

use super::*;

/// Every system call we serve, by ntdll name.
pub const HANDLERS: &[(&str, Handler)] = &[
    ("NtAllocateVirtualMemory", vm::allocate),
    ("NtFreeVirtualMemory", vm::free),
    ("NtAllocateVirtualMemoryEx", vm::allocate_ex),
    ("NtMapViewOfSectionEx", files::map_view_of_section_ex),
    ("NtUnmapViewOfSectionEx", files::unmap_view_of_section_ex),
    ("NtProtectVirtualMemory", vm::protect),
    ("NtQueryVirtualMemory", vm::query),
    ("NtFlushVirtualMemory", flush_virtual_memory),
    ("NtNotifyChangeKey", notify_change_key),
    ("NtGetCurrentProcessorNumber", |_| crate::smp::current() as Status),
    ("NtOpenFile", files::open_file),
    ("NtCreateFile", files::create_file),
    ("NtReadFile", files::read_file),
    ("NtWriteFile", files::write_file),
    ("NtFlushBuffersFile", files::flush_buffers_file),
    ("NtQueryAttributesFile", files::query_attributes_file),
    ("NtQueryFullAttributesFile", files::query_full_attributes_file),
    ("NtQueryInformationFile", files::query_information_file),
    ("NtQueryDirectoryFile", files::query_directory_file),
    ("NtAddAtom", atoms::add_atom),
    ("NtFindAtom", atoms::find_atom),
    ("NtDeleteAtom", atoms::delete_atom),
    ("NtQueryInformationAtom", atoms::query_information_atom),
    ("NtAllocateLocallyUniqueId", atoms::allocate_luid),
    ("NtSetInformationFile", files::set_information_file),
    ("NtQueryVolumeInformationFile", files::query_volume_information_file),
    ("NtFsControlFile", files::fs_control_file),
    ("NtCreateNamedPipeFile", pipes::create),
    ("NtDeviceIoControlFile", files::device_io_control_file),
    ("NtCreateSection", files::create_section),
    ("NtQuerySection", files::query_section),
    ("NtMapViewOfSection", files::map_view_of_section),
    ("NtUnmapViewOfSection", files::unmap_view_of_section),
    ("NtInitializeNlsFiles", files::initialize_nls_files),
    ("NtGetNlsSectionPtr", files::get_nls_section_ptr),
    ("NtClose", close),
    ("NtAreMappedFilesTheSame", same_files),
    ("NtContinue", nt_continue),
    ("NtTerminateProcess", terminate_process),
    ("NtCreateUserProcess", process::create_user_process),
    ("NtTerminateThread", terminate_thread),
    ("NtCreateThreadEx", thread::create_thread_ex),
    ("NtResumeThread", thread::resume_thread),
    ("NtQuerySystemInformation", query_system_information),
    ("NtQuerySystemInformationEx", query_system_information_ex),
    ("NtOpenProcess", open_process),
    ("NtIsProcessInJob", jobs::is_process_in_job),
    ("NtCreateJobObject", jobs::create),
    ("NtAssignProcessToJobObject", jobs::assign),
    ("NtTerminateJobObject", jobs::terminate),
    ("NtSetInformationJobObject", jobs::set_information),
    ("NtQueryInformationJobObject", jobs::query_information),
    // Named sections aren't kept yet: opening one finds nothing (callers then create it).
    ("NtOpenSection", not_found),
    ("NtLockFile", lock_file),
    ("NtReadVirtualMemory", read_virtual_memory),
    ("NtWriteVirtualMemory", write_virtual_memory),
    ("NtReleaseSemaphore", release_semaphore),
    ("NtUnlockFile", unlock_file),
    ("NtSuspendThread", suspend_thread),
    ("NtSuspendProcess", suspend_process),
    ("NtPowerInformation", power_information),
    ("NtResumeProcess", suspend_process),
    ("NtSetInformationVirtualMemory", ok),
    ("NtQueryInformationProcess", query_information_process),
    ("NtSetInformationProcess", ok),
    ("NtQueryInformationThread", query_information_thread),
    ("NtSetInformationThread", set_information_thread),
    ("NtQueryPerformanceCounter", query_performance_counter),
    ("NtQuerySystemTime", query_system_time),
    ("NtDelayExecution", delay_execution),
    ("NtYieldExecution", yield_execution),
    ("NtTestAlert", test_alert),
    ("NtFlushInstructionCache", ok),
    ("NtFlushProcessWriteBuffers", ok),
    ("NtCreateEvent", create_event),
    ("NtSetEvent", set_event),
    ("NtResetEvent", reset_event),
    ("NtClearEvent", clear_event),
    ("NtCreateKeyedEvent", create_keyed_event),
    ("NtWaitForKeyedEvent", wait_for_keyed_event),
    ("NtReleaseKeyedEvent", release_keyed_event),
    ("NtWaitForSingleObject", wait_for_single_object),
    ("NtWaitForMultipleObjects", wait_for_multiple_objects),
    ("NtWaitForAlertByThreadId", wait_for_alert_by_thread_id),
    ("NtAlertThreadByThreadId", alert_thread_by_thread_id),
    ("NtOpenKey", registry::open_key),
    ("NtOpenKeyEx", registry::open_key),
    ("NtCreateKey", registry::create_key),
    ("NtQueryValueKey", registry::query_value_key),
    ("NtEnumerateKey", registry::enumerate_key),
    ("NtEnumerateValueKey", registry::enumerate_value_key),
    ("NtQueryKey", registry::query_key),
    ("NtSetValueKey", registry::set_value_key),
    ("NtDeleteValueKey", registry::delete_value_key),
    ("NtDeleteKey", registry::delete_key),
    ("NtFlushKey", registry::flush_key),
    ("NtQueryDefaultLocale", query_default_locale),
    ("NtQueryDefaultUILanguage", query_default_ui_language),
    ("NtQueryInstallUILanguage", query_default_ui_language),
    ("NtSetEventBoostPriority", set_event),
    ("NtCreateMutant", create_mutant),
    ("NtReleaseMutant", release_mutant),
    ("NtCreateSemaphore", create_semaphore),
    ("NtOpenProcessToken", process_token),
    ("NtOpenProcessTokenEx", process_token),
    ("NtDuplicateToken", duplicate_token),
    ("NtOpenThreadToken", no_token),
    ("NtOpenThreadTokenEx", no_token),
    ("NtQueryInformationToken", query_token),
    ("NtTraceControl", not_supported),
    ("NtQueryLicenseValue", not_found),
    ("NtOpenDirectoryObject", open_directory),
    ("NtOpenSymbolicLinkObject", not_found),
    ("NtQueryObject", query_object),
    ("NtDuplicateObject", duplicate_object),
    ("NtSetInformationObject", set_information_object),
    ("NtRaiseException", raise_exception),
    ("NtCreateIoCompletion", iocp::create),
    ("NtSetIoCompletion", iocp::set),
    ("NtRemoveIoCompletion", iocp::remove),
    ("NtRemoveIoCompletionEx", iocp::remove_ex),
    ("NtCallbackReturn", callback_return),
    ("NtCancelIoFile", cancel_io_file),
    ("NtCancelIoFileEx", cancel_io_file_ex),
    ("NtCancelSynchronousIoFile", not_found),
];

fn ok(_: &mut NtFrame) -> Status {
    0
}
/// The address space a process handle names: ours, or a program we started or were
/// given a handle to.
fn address_space_of(h: u64) -> Option<u64> {
    let pid = if is_current_process(h) {
        crate::user::current_pid()
    } else {
        match object(h) {
            Some(Object::Process) => crate::user::current_pid(),
            Some(Object::Child(c)) => c,
            _ => return None,
        }
    };
    crate::user::address_spaces().into_iter().find(|(p, _)| *p == pid).map(|(_, pml4)| pml4)
}

/// Copy between program `pml4`'s memory at `addr` and `data`, a page at a time, as
/// far as its pages are there (and writable, for `write`). Returns the bytes done.
fn copy_other(pml4: u64, addr: u64, data: &mut [u8], write: bool) -> usize {
    let mut done = 0;
    while done < data.len() {
        let at = addr + done as u64;
        let n = (4096 - (at & 4095) as usize).min(data.len() - done);
        let Some(phys) = crate::memory::paging::user_phys(pml4, at) else { break };
        if write {
            let ok = crate::memory::paging::leaf(pml4, at).is_some_and(|e| unsafe { *e } & 2 != 0);
            if !ok {
                break;
            }
            // SAFETY: a present, writable page of that program (physical memory is identity mapped).
            unsafe { core::ptr::copy_nonoverlapping(data[done..].as_ptr(), phys as *mut u8, n) };
        } else {
            // SAFETY: a present page of that program.
            unsafe { core::ptr::copy_nonoverlapping(phys as *const u8, data[done..].as_mut_ptr(), n) };
        }
        done += n;
    }
    done
}

const STATUS_PARTIAL_COPY: Status = 0x8000_000D;

/// NtReadVirtualMemory(process, address, *buffer, size, *bytes_read)
fn read_virtual_memory(f: &mut NtFrame) -> Status {
    let (h, addr, buf, size, out) = (arg(f, 0), arg(f, 1), arg(f, 2), arg(f, 3), arg(f, 4));
    let Some(pml4) = address_space_of(h) else { return STATUS_INVALID_HANDLE };
    if size > 64 << 20 {
        return STATUS_INVALID_PARAMETER;
    }
    let mut data = alloc::vec![0u8; size as usize];
    let n = copy_other(pml4, addr, &mut data, false);
    if n > 0 && !crate::user::write_user(buf, &data[..n]) {
        return STATUS_ACCESS_VIOLATION;
    }
    if out != 0 {
        write_u64(out, n as u64);
    }
    if n == size as usize { 0 } else { STATUS_PARTIAL_COPY }
}

/// NtWriteVirtualMemory(process, address, *buffer, size, *bytes_written)
fn write_virtual_memory(f: &mut NtFrame) -> Status {
    let (h, addr, buf, size, out) = (arg(f, 0), arg(f, 1), arg(f, 2), arg(f, 3), arg(f, 4));
    let Some(pml4) = address_space_of(h) else { return STATUS_INVALID_HANDLE };
    let Some(mut data) = crate::user::read_user(buf, size) else { return STATUS_ACCESS_VIOLATION };
    let n = copy_other(pml4, addr, &mut data, true);
    if out != 0 {
        write_u64(out, n as u64);
    }
    if n == size as usize { 0 } else { STATUS_PARTIAL_COPY }
}

/// NtLockFile / NtUnlockFile: byte-range locks. A program's files are its own here
/// (whole file in memory, written back on close), so every lock is granted at once.
fn lock_file(f: &mut NtFrame) -> Status {
    let h = arg(f, 0);
    if !with_nt(|p| matches!(p.handles.get(&h), Some(Object::File(_)))).unwrap_or(false) {
        return STATUS_INVALID_HANDLE;
    }
    files::iosb(arg(f, 4), 0, 0);
    0
}
fn unlock_file(f: &mut NtFrame) -> Status {
    let h = arg(f, 0);
    if !with_nt(|p| matches!(p.handles.get(&h), Some(Object::File(_)))).unwrap_or(false) {
        return STATUS_INVALID_HANDLE;
    }
    files::iosb(arg(f, 1), 0, 0);
    0
}
/// NtFlushVirtualMemory(process, *base, *size, iosb): a view of a file and the file are
/// the same memory; live.rs saves it.
fn flush_virtual_memory(f: &mut NtFrame) -> Status {
    let at = read_u64(arg(f, 1)).unwrap_or(0);
    if let Some(v) = with_nt(|p| p.written_view(at)).flatten() {
        v.written();
    }
    let iosb = arg(f, 3);
    if iosb != 0 {
        write_u64(iosb, 0);
        write_u64(iosb + 8, 0);
    }
    0
}

/// NtNotifyChangeKey(key, event, apc, ctx, iosb, filter, subtree, buf, len, async):
/// registry changes aren't reported yet; an asynchronous watch just stays pending.
fn notify_change_key(f: &mut NtFrame) -> Status {
    if arg(f, 9) & 0xFF != 0 {
        return 0x103; // STATUS_PENDING: the event is never set
    }
    // Waiting for a change: we don't track registry changes, so the wait lasts until
    // the thread ends. Answering "changed" at once made Wine's sound device watcher
    // (mmdevapi's notification thread) spin, a whole processor while Brave ran.
    loop {
        crate::sched::sleep_ms(1000);
        crate::user::end_if_killed();
    }
}

fn not_found(_: &mut NtFrame) -> Status {
    STATUS_OBJECT_NAME_NOT_FOUND
}
fn no_more(_: &mut NtFrame) -> Status {
    STATUS_NO_MORE_ENTRIES
}
fn not_supported(_: &mut NtFrame) -> Status {
    STATUS_NOT_SUPPORTED
}

/// Threads whose registers a call (NtContinue) set: rax must not be overwritten.
static NO_RETURN: Mutex<Vec<u64>> = Mutex::new(Vec::new());

pub fn take_no_return_value() -> bool {
    let tid = crate::sched::current_id();
    interrupts::without_interrupts(|| {
        let mut v = NO_RETURN.lock();
        match v.iter().position(|t| *t == tid) {
            Some(i) => {
                v.swap_remove(i);
                true
            }
            None => false,
        }
    })
}

/// Load the registers of a CONTEXT into the frame we return through.
pub fn load_context(f: &mut NtFrame, ctx: u64) -> Status {
    let Some(c) = crate::user::read_user(ctx, 0x4D0) else { return STATUS_ACCESS_VIOLATION };
    let q = |o: usize| u64::from_le_bytes(c[o..o + 8].try_into().unwrap());
    let r = &mut f.regs;
    r.rax = q(0x78);
    r.rcx = q(0x80);
    r.rdx = q(0x88);
    r.rbx = q(0x90);
    r.rsp = q(0x98);
    r.rbp = q(0xA0);
    r.rsi = q(0xA8);
    r.rdi = q(0xB0);
    r.r8 = q(0xB8);
    r.r9 = q(0xC0);
    r.r10 = q(0xC8);
    r.r11 = q(0xD0);
    r.r12 = q(0xD8);
    r.r13 = q(0xE0);
    r.r14 = q(0xE8);
    r.r15 = q(0xF0);
    r.rip = q(0xF8);
    // Flags: only the arithmetic ones and direction from the program; interrupts on.
    r.rflags = (u32::from_le_bytes(c[0x44..0x48].try_into().unwrap()) as u64 & 0xCD5) | 0x202;
    let flags = u32::from_le_bytes(c[0x30..0x34].try_into().unwrap());
    if flags & 8 != 0 {
        // CONTEXT_FLOATING_POINT: the FXSAVE area (keep MXCSR's reserved bits clear).
        f.fx.copy_from_slice(&c[0x100..0x300]);
        f.fx[28..32].copy_from_slice(&0u32.to_le_bytes());
        let mx = u32::from_le_bytes(f.fx[24..28].try_into().unwrap()) & 0xFFFF;
        f.fx[24..28].copy_from_slice(&mx.to_le_bytes());
    }
    interrupts::without_interrupts(|| NO_RETURN.lock().push(crate::sched::current_id()));
    0
}

/// NtContinue(context, alertable)
fn nt_continue(f: &mut NtFrame) -> Status {
    let ctx = arg(f, 0);
    load_context(f, ctx)
}

/// NtRaiseException(record, context, first_chance). First chance: hand it to the
/// 64-bit ntdll's KiUserExceptionDispatcher, as Wine's unix side does
/// (call_user_exception_dispatcher). wow64 catches it there and passes it on to
/// the 32-bit program. Otherwise nothing in the program took it: stop the app.
fn raise_exception(f: &mut NtFrame) -> Status {
    let (rec, ctx, first) = (arg(f, 0), arg(f, 1), arg(f, 2) & 0xFF);
    let code = read_u32(rec).unwrap_or(0);
    let at = read_u64(rec + 0x10).unwrap_or(0);
    let dispatcher = with_nt(|p| p.exc_dispatcher).unwrap_or(0);
    if first != 0 {
        super::note_exception(code, at, "");
    }
    if first != 0 && dispatcher != 0 {
        if let Some(s) = dispatch_exception(f, rec, ctx, dispatcher) {
            return s;
        }
    }
    let name = crate::user::with_process(|p| p.name.clone()).unwrap_or_default();
    crate::term::program_note(&alloc::format!("{name}: exception {code:#x} at {at:#x} that nothing handled. The app was stopped.\n"));
    crate::user::exit_current(code)
}

/// Build Wine's exc_stack_layout below the context's stack and continue in the
/// dispatcher. None if the program's memory can't take it.
pub fn dispatch_exception(f: &mut NtFrame, rec: u64, ctx: u64, dispatcher: u64) -> Option<Status> {
    let mut c = crate::user::read_user(ctx, 0x4D0)?;
    let r = crate::user::read_user(rec, 0x98)?;
    let q = |c: &[u8], o: usize| u64::from_le_bytes(c[o..o + 8].try_into().unwrap());
    let code = u32::from_le_bytes(r[0..4].try_into().unwrap());
    if code == 0x8000_0003 {
        // EXCEPTION_BREAKPOINT: point back at the int3.
        let rip = q(&c, 0xF8).wrapping_sub(1);
        c[0xF8..0x100].copy_from_slice(&rip.to_le_bytes());
    }
    let flags = u32::from_le_bytes(c[0x30..0x34].try_into().unwrap()) & !0x40; // no XSTATE
    c[0x30..0x34].copy_from_slice(&flags.to_le_bytes());
    let (rsp, rip, rbp) = (q(&c, 0x98), q(&c, 0xF8), q(&c, 0xA0));
    let stack = (rsp.checked_sub(0x700)?) & !63;
    let mut b = alloc::vec![0u8; 0x5C0];
    b[..0x4D0].copy_from_slice(&c);
    // CONTEXT_EX: All and Legacy = {offset -0x4d0, length}; XState length 25, offset 0.
    let put32 = |b: &mut [u8], o: usize, v: u32| b[o..o + 4].copy_from_slice(&v.to_le_bytes());
    put32(&mut b, 0x4D0, (-0x4D0i32) as u32);
    put32(&mut b, 0x4D4, 0x4D0 + 24);
    put32(&mut b, 0x4D8, (-0x4D0i32) as u32);
    put32(&mut b, 0x4DC, 0x4D0);
    put32(&mut b, 0x4E0, 0);
    put32(&mut b, 0x4E4, 25);
    b[0x4F0..0x588].copy_from_slice(&r);
    b[0x590..0x598].copy_from_slice(&rip.to_le_bytes());
    b[0x5A8..0x5B0].copy_from_slice(&rsp.to_le_bytes());
    if !crate::user::write_user(stack, &b) {
        return None;
    }
    // As Wine: the thread takes the whole context, then runs the dispatcher on the new stack.
    let s = load_context(f, stack);
    f.regs.rsp = stack;
    f.regs.rip = dispatcher;
    f.regs.rbp = rbp;
    Some(s)
}

fn close(f: &mut NtFrame) -> Status {
    let h = arg(f, 0);
    let gone = with_nt(|p| {
        p.inherit.remove(&h);
        p.handles.remove(&h)
    });
    match gone.flatten() {
        Some(Object::File(file)) => {
            files::closed(&file);
            0
        }
        Some(Object::Socket(id)) => {
            afd::close(id);
            0
        }
        Some(Object::IoCompletion(id)) => {
            iocp::close(id);
            0
        }
        Some(Object::Gpu(id)) => {
            crate::gpu::drm::close(id);
            0
        }
        Some(Object::Pipe { id, server }) => {
            pipes::close(id, server);
            0
        }
        Some(_) => 0,
        None if h >= 0xFFFF_FFFF_FFFF_FFF0 => 0, // pseudo handles
        None => STATUS_INVALID_HANDLE,
    }
}

/// NtCallbackReturn(ret_ptr, ret_len, status): user32 finished a callback that
/// win32u.dll made. Continue in win32u.dll's callback_landing(ptr, len, status),
/// on the same stack, which jumps back to where the callback was made.
fn callback_return(f: &mut NtFrame) -> Status {
    let landing = with_nt(|p| p.callback_landing).unwrap_or(0);
    if landing == 0 {
        return STATUS_NOT_IMPLEMENTED;
    }
    let (ptr, len, status) = (arg(f, 0), arg(f, 1) & 0xFFFF_FFFF, arg(f, 2) & 0xFFFF_FFFF);
    let r = &mut f.regs;
    r.rcx = ptr;
    r.rdx = len;
    r.r8 = status;
    // As if called: return-address slot plus 32 bytes of home space, below the old stack.
    r.rsp = ((r.rsp - 256) & !15) - 8;
    r.rip = landing;
    interrupts::without_interrupts(|| NO_RETURN.lock().push(crate::sched::current_id()));
    status as Status
}

/// NtCancelIoFile(handle, *iosb): cancel this program's pending requests on the handle.
fn cancel_io_file(f: &mut NtFrame) -> Status {
    let (h, io) = (arg(f, 0), arg(f, 1));
    match object(h) {
        Some(Object::Socket(id)) => {
            afd::cancel(id, None);
        }
        Some(Object::Pipe { id, server }) => {
            pipes::cancel(id, server, None);
        }
        _ => {}
    }
    files::iosb(io, 0, 0);
    0
}

/// NtCancelIoFileEx(handle, *iosb to cancel or NULL, *iosb)
fn cancel_io_file_ex(f: &mut NtFrame) -> Status {
    let (h, which, io) = (arg(f, 0), arg(f, 1), arg(f, 2));
    let n = match object(h) {
        Some(Object::Socket(id)) => afd::cancel(id, (which != 0).then_some(which)),
        Some(Object::Pipe { id, server }) => pipes::cancel(id, server, (which != 0).then_some(which)),
        Some(_) => 0,
        None => return STATUS_INVALID_HANDLE,
    };
    files::iosb(io, 0, 0);
    if n == 0 { 0xC000_0225 } else { 0 } // STATUS_NOT_FOUND
}

fn duplicate_object(f: &mut NtFrame) -> Status {
    const DUPLICATE_CLOSE_SOURCE: u64 = 1;
    let (sp, src, tp, out, attrs, options) = (arg(f, 0), arg(f, 1), arg(f, 2), arg(f, 3), arg(f, 5) as u32, arg(f, 6) & 0xFFFF_FFFF);
    let me = crate::user::current_pid();
    // Which program a process handle names (ours, or one we started / were given).
    let pid_of = |h: u64| -> Option<u64> {
        if h == u64::MAX {
            return Some(me);
        }
        match object(h) {
            Some(Object::Process) => Some(me),
            Some(Object::Child(c)) => Some(c),
            _ => None,
        }
    };
    let Some(from) = pid_of(sp) else { return STATUS_INVALID_HANDLE };
    let to = if tp == 0 { None } else { match pid_of(tp) { Some(t) => Some(t), None => return STATUS_INVALID_HANDLE } };
    let o = match src {
        u64::MAX => Some(Object::Process),
        0xFFFF_FFFF_FFFF_FFFE if from == me => Some(Object::Thread(crate::sched::current_id())),
        h => with_nt_of(from, |p| p.handles.get(&h).cloned()).flatten(),
    };
    let Some(mut o) = o else { return STATUS_INVALID_HANDLE };
    // A section handle with fewer rights (Chromium makes read-only shared memory this
    // way, and checks that asking for write access back fails).
    if let Object::Section(s) = &mut o {
        const DUPLICATE_SAME_ACCESS: u64 = 2;
        if options & DUPLICATE_SAME_ACCESS == 0 {
            let want = files::section_access(arg(f, 4) as u32);
            if want & !s.access & 0xFFFF != 0 {
                return 0xC000_0022; // STATUS_ACCESS_DENIED
            }
            s.access = want;
        }
    }
    if let Some(to) = to {
        let Some(o) = hand_over(o, from, to) else {
            crate::cprint!(crate::framebuffer::colors::DIM, "  [wine] {me}: handle {src:#x} can't be given to program {to}\n");
            return STATUS_NOT_SUPPORTED;
        };
        let Some(h) = with_nt_of(to, |p| {
            let h = p.add(o);
            if attrs & 2 != 0 {
                p.inherit.insert(h);
            }
            h
        }) else {
            return STATUS_INVALID_HANDLE;
        };
        if out != 0 {
            write_u64(out, h);
        }
    }
    if options & DUPLICATE_CLOSE_SOURCE != 0 && src < 0xFFFF_FFFF_FFFF_FFF0 {
        if let Some(Object::Pipe { id, server }) = with_nt_of(from, |p| p.handles.remove(&src)).flatten() {
            pipes::close_in(from, id, server);
        }
    }
    0
}

/// NtQueryObject(h, class, buf, len, *returned): what a handle is.
fn query_object(f: &mut NtFrame) -> Status {
    let (h, class, buf, len, pret) = (arg(f, 0), arg(f, 1) as u32, arg(f, 2), arg(f, 3) & 0xFFFF_FFFF, arg(f, 4));
    let o = match h {
        u64::MAX => Object::Process,
        0xFFFF_FFFF_FFFF_FFFE => Object::Thread(crate::sched::current_id()),
        _ => match object(h) {
            Some(o) => o,
            None => return STATUS_INVALID_HANDLE,
        },
    };
    // {UNICODE_STRING, `gap` more bytes, the text it points to}
    let named = |text: &str, gap: usize| {
        let t = super::utf16(text);
        let mut b = alloc::vec![0u8; 16 + gap];
        if !t.is_empty() {
            b[0..2].copy_from_slice(&(t.len() as u16).to_le_bytes());
            b[2..4].copy_from_slice(&(t.len() as u16 + 2).to_le_bytes());
            b[8..16].copy_from_slice(&(buf + 16 + gap as u64).to_le_bytes());
            b.extend_from_slice(&t);
            b.extend_from_slice(&[0, 0]);
        }
        b
    };
    match class {
        // ObjectBasicInformation {Attributes, GrantedAccess, HandleCount, PointerCount, ...}
        0 => {
            // (Chromium stops when a file it opened for reading only claims to be writable.)
            let access = match &o {
                Object::Section(s) => s.access,
                Object::File(file) if file.console == 0 && !file.writable => 0x12_00A9, // generic read and execute
                Object::File(_) | Object::Pipe { .. } | Object::Socket(_) => 0x13_01BF,
                _ => 0x1F_FFFF,
            };
            let mut b = [0u8; 56];
            for (at, v) in [(4, access), (8, 1), (12, 1)] {
                b[at..at + 4].copy_from_slice(&v.to_le_bytes());
            }
            give(buf, len, pret, &b)
        }
        // ObjectNameInformation: files only.
        1 => {
            let name = match &o {
                Object::File(file) if file.console == 0 => {
                    let dos = file.nt_name.trim_start_matches("\\??\\");
                    alloc::format!("\\Device\\HarddiskVolume1{}", dos.get(2..).unwrap_or(""))
                }
                _ => String::new(),
            };
            give(buf, len, pret, &named(&name, 0))
        }
        // ObjectTypeInformation: the kind's name, then counters and rights.
        2 => {
            let kind = match &o {
                Object::File(_) | Object::Socket(_) | Object::Pipe { .. } | Object::Gpu(_) => "File",
                Object::Section(_) => "Section",
                // (Its lock is only taken inside with_nt.)
                Object::Sync(s) => with_nt(|_| match &*s.lock() {
                    SyncKind::Event { .. } => "Event",
                    SyncKind::Mutant { .. } => "Mutant",
                    SyncKind::Semaphore { .. } => "Semaphore",
                })
                .unwrap_or(""),
                Object::KeyedEvent => "KeyedEvent",
                Object::Key(_) => "Key",
                Object::IoCompletion(_) => "IoCompletion",
                Object::Thread(_) | Object::ChildThread(_) => "Thread",
                Object::Process | Object::Child(_) => "Process",
                Object::Job(_) => "Job",
                Object::Directory(_) => "Directory",
                Object::Other(n) => n,
            };
            give(buf, len, pret, &named(kind, 88))
        }
        // ObjectHandleFlagInformation {Inherit, ProtectFromClose}
        4 => {
            let inherit = with_nt(|p| p.inherit.contains(&h)).unwrap_or(false);
            give(buf, len, pret, &[inherit as u8, 0])
        }
        _ => STATUS_INVALID_INFO_CLASS,
    }
}

/// NtSetInformationObject(h, class, buf, len): ObjectHandleFlagInformation (4) =
/// { Inherit, ProtectFromClose }; others are accepted and ignored.
fn set_information_object(f: &mut NtFrame) -> Status {
    let (h, class, buf) = (arg(f, 0), arg(f, 1) as u32, arg(f, 2));
    if class == 4 {
        let inherit = crate::user::read_user(buf, 1).map(|b| b[0] != 0).unwrap_or(false);
        with_nt(|p| {
            if inherit {
                p.inherit.insert(h);
            } else {
                p.inherit.remove(&h);
            }
        });
    }
    0
}

/// NtTerminateProcess(handle, status). Handle 0: end the other threads only.
fn terminate_process(f: &mut NtFrame) -> Status {
    let (h, code) = (arg(f, 0), arg(f, 1) as u32);
    if h == 0 {
        // ExitProcess's first step: the other threads end before DLLs are told.
        let pid = crate::user::current_pid();
        let me = crate::sched::current_id();
        let mut from = String::new();
        for i in 0..64 {
            let Some(v) = read_u64(f.regs.rsp + i * 8) else { break };
            if let Some((m, off)) = super::module_at(v) {
                if from.len() < 200 && !m.eq_ignore_ascii_case("ntdll.dll") {
                    from.push_str(&alloc::format!(" {m}+{off:#x}"));
                }
            }
        }
        crate::cprint!(crate::framebuffer::colors::DIM, "  [wine] {pid}: exiting with code {code:#x}, from{from}\n");
        let others: Vec<u64> = crate::user::threads_of(pid).into_iter().filter(|&t| t != me).collect();
        for &t in &others {
            crate::user::kill_thread(t);
        }
        for _ in 0..200 {
            if crate::user::threads_of(pid).iter().all(|t| *t == me || !others.contains(t)) {
                break;
            }
            super::wait_tick();
        }
        return 0;
    }
    if is_current_process(h) {
        crate::user::exit_current(code);
    }
    if let Some(Object::Child(c)) = object(h) {
        crate::cprint!(crate::framebuffer::colors::DIM, "  [wine] {} ends program {c} with code {code:#x}\n", crate::user::current_pid());
        crate::user::kill_with(c, code);
        return 0;
    }
    STATUS_ACCESS_DENIED
}

fn terminate_thread(f: &mut NtFrame) -> Status {
    let (h, code) = (arg(f, 0), arg(f, 1) as u32);
    let me = crate::sched::current_id();
    if h == 0 || thread::thread_of(h) == Some(me) {
        thread::thread_ended(me);
        crate::user::exit_thread(code);
    }
    STATUS_NOT_IMPLEMENTED // ending another thread: not yet
}

/// NtQuerySystemInformationEx(class, query, query_len, buffer, length, *returned)
fn query_system_information_ex(f: &mut NtFrame) -> Status {
    let (class, buf, len, pret) = (arg(f, 0) as u32, arg(f, 3), arg(f, 4), arg(f, 5));
    match class {
        0xB5 => {
            // SystemSupportedProcessorArchitectures: {Machine:16, KernelMode, UserMode,
            // Native, Process, WoW64Container} per machine, then 0. (Process handles
            // here only ever mean this program.)
            let wow = with_nt(|p| p.wow.is_some()).unwrap_or(false);
            let mut b = Vec::new();
            let x64: u32 = 0x8664 | 1 << 16 | 1 << 17 | 1 << 18 | ((!wow as u32) << 19);
            let x86: u32 = 0x14C | 1 << 17 | ((wow as u32) << 19);
            for v in [x64, x86, 0] {
                b.extend_from_slice(&v.to_le_bytes());
            }
            give(buf, len, pret, &b)
        }
        0x6B => {
            // SystemLogicalProcessorAndGroupInformation (GetLogicalProcessorInformationEx);
            // the input says which relationship (0xFFFF = all).
            let want = read_u32(arg(f, 1)).unwrap_or(0xFFFF);
            let b = processor_layout(want);
            give(buf, len, pret, &b)
        }
        _ => STATUS_INVALID_INFO_CLASS,
    }
}

/// SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX entries: one package, a core per logical
/// processor, one NUMA node, one group (all of processor group 0).
fn processor_layout(want: u32) -> Vec<u8> {
    let cpus = crate::smp::online() as u64;
    let all = if cpus >= 64 { u64::MAX } else { (1u64 << cpus) - 1 };
    let mut b = Vec::new();
    let mut entry = |rel: u32, body: &[u8]| {
        if want == 0xFFFF || want == rel {
            b.extend_from_slice(&rel.to_le_bytes());
            b.extend_from_slice(&(8 + body.len() as u32).to_le_bytes());
            b.extend_from_slice(body);
        }
    };
    // PROCESSOR_RELATIONSHIP {Flags, EfficiencyClass, Reserved[20], GroupCount, GROUP_AFFINITY}
    let proc_rel = |mask: u64| {
        let mut v = alloc::vec![0u8; 24];
        v[22..24].copy_from_slice(&1u16.to_le_bytes());
        v.extend_from_slice(&mask.to_le_bytes());
        v.extend_from_slice(&[0u8; 8]); // Group 0, reserved
        v
    };
    for c in 0..cpus {
        entry(0, &proc_rel(1 << c)); // RelationProcessorCore
    }
    // NUMA_NODE_RELATIONSHIP {NodeNumber, Reserved[18], GroupCount, GROUP_AFFINITY}
    let mut numa = alloc::vec![0u8; 24];
    numa[22..24].copy_from_slice(&1u16.to_le_bytes());
    numa.extend_from_slice(&all.to_le_bytes());
    numa.extend_from_slice(&[0u8; 8]);
    entry(1, &numa);
    entry(3, &proc_rel(all)); // RelationProcessorPackage
    // GROUP_RELATIONSHIP {Maximum, Active, Reserved[20], PROCESSOR_GROUP_INFO{Max, Active, Reserved[38], Mask}}
    let mut g = alloc::vec![0u8; 24];
    g[0..2].copy_from_slice(&1u16.to_le_bytes());
    g[2..4].copy_from_slice(&1u16.to_le_bytes());
    let mut info = alloc::vec![0u8; 40];
    info[0] = cpus as u8;
    info[1] = cpus as u8;
    g.extend_from_slice(&info);
    g.extend_from_slice(&all.to_le_bytes());
    entry(4, &g);
    b
}

/// NtOpenProcess(*handle, access, attr, *CLIENT_ID): this program itself, or a
/// program it started.
fn open_process(f: &mut NtFrame) -> Status {
    let (out, cid) = (arg(f, 0), arg(f, 3));
    let want = read_u64(cid).unwrap_or(0);
    let me = crate::user::current_pid();
    if want == me {
        write_u64(out, new_handle(Object::Process));
        return 0;
    }
    let child = with_nt(|p| p.handles.values().any(|o| matches!(o, Object::Child(c) if *c == want))).unwrap_or(false);
    // Or another process of the same installed program (Chromium's helper processes
    // open each other by id): only programs from the same \Apps\NAME folder.
    let mine = crate::user::with_process(|p| p.app_dir.clone()).unwrap_or_default();
    let same_app = !mine.is_empty()
        && crate::user::app_dir_of(want).is_some_and(|d| d.eq_ignore_ascii_case(&mine))
        && super::is_nt_process(want) == Some(true);
    if child || same_app {
        write_u64(out, new_handle(Object::Child(want)));
        return 0;
    }
    STATUS_INVALID_PARAMETER // Windows: no such process (or not ours to open)
}

/// NtPowerInformation(level, in, in_len, out, out_len): ProcessorInformation (11)
/// gives each processor's speed (Chromium asks); other levels answer zeros.
fn power_information(f: &mut NtFrame) -> Status {
    let (level, out, out_len) = (arg(f, 0) as u32, arg(f, 3), arg(f, 4) as u32 as usize);
    let mut b = Vec::new();
    if level == 11 {
        let cpus = crate::smp::online() as u32;
        for i in 0..cpus {
            // Number, MaxMhz, CurrentMhz, MhzLimit, MaxIdleState, CurrentIdleState
            for v in [i, 1600, 1600, 1600, 1, 0] {
                b.extend_from_slice(&v.to_le_bytes());
            }
        }
        if out_len < b.len() {
            return STATUS_BUFFER_TOO_SMALL;
        }
    } else {
        b.resize(out_len.min(4096), 0);
    }
    if out != 0 && !b.is_empty() && !crate::user::write_user(out, &b) {
        return STATUS_ACCESS_VIOLATION;
    }
    0
}

/// NtSuspendProcess / NtResumeProcess(process): a crash reporter pauses the crashed
/// program while it copies it. Programs aren't paused here (the crashed thread is
/// waiting for the report anyway).
fn suspend_process(f: &mut NtFrame) -> Status {
    let h = arg(f, 0);
    if is_current_process(h) || matches!(object(h), Some(Object::Process) | Some(Object::Child(_))) { 0 } else { STATUS_INVALID_HANDLE }
}

/// NtSuspendThread(thread, *previous count): Chrome suspends threads only briefly
/// (to sample or inspect them); we don't stop them, and say they were running.
fn suspend_thread(f: &mut NtFrame) -> Status {
    if super::thread::thread_of(arg(f, 0)).is_none() && !matches!(object(arg(f, 0)), Some(Object::ChildThread(_))) {
        return STATUS_INVALID_HANDLE;
    }
    if arg(f, 1) != 0 {
        write_u32(arg(f, 1), 0);
    }
    0
}

/// NtQuerySystemInformation(class, buffer, length, *returned)
fn query_system_information(f: &mut NtFrame) -> Status {
    let (class, buf, len, pret) = (arg(f, 0) as u32, arg(f, 1), arg(f, 2), arg(f, 3));
    let cpus = crate::smp::online() as u64;
    let mut b = Vec::new();
    match class {
        0 | 0x3E => {
            // SYSTEM_BASIC_INFORMATION (0x3E: SystemEmulationBasicInformation, what a
            // 32-bit program sees: its low blocks)
            let (lo, hi) = if class == 0x3E { with_nt(|p| p.mem.bounds()).unwrap_or((vm::LOW, vm::HIGH)) } else { (vm::LOW, vm::HIGH) };
            b.resize(0x40, 0);
            let pages = crate::memory::frames::total_ram() / 4096;
            b[0x04..0x08].copy_from_slice(&15_625u32.to_le_bytes()); // TimerResolution
            b[0x08..0x0C].copy_from_slice(&4096u32.to_le_bytes()); // PageSize
            b[0x0C..0x10].copy_from_slice(&(pages as u32).to_le_bytes());
            b[0x10..0x14].copy_from_slice(&1u32.to_le_bytes()); // LowestPhysicalPage
            b[0x14..0x18].copy_from_slice(&(pages as u32).to_le_bytes());
            b[0x18..0x1C].copy_from_slice(&0x10000u32.to_le_bytes()); // AllocationGranularity
            b[0x20..0x28].copy_from_slice(&lo.to_le_bytes()); // LowestUserAddress
            b[0x28..0x30].copy_from_slice(&(hi - 1).to_le_bytes()); // HighestUserAddress
            b[0x30..0x38].copy_from_slice(&((1u64 << cpus) - 1).to_le_bytes()); // ActiveProcessorsAffinityMask
            b[0x38] = cpus as u8; // NumberOfProcessors
        }
        // RTL_TIME_ZONE_INFORMATION, and the longer RTL_DYNAMIC_TIME_ZONE_INFORMATION
        0x2C => b.extend_from_slice(&crate::zones::windows()[..0xAC]),
        0x66 => b.extend_from_slice(&crate::zones::windows()),
        2 => {
            // SYSTEM_PERFORMANCE_INFORMATION: what GlobalMemoryStatusEx needs (free
            // and committed pages; the commit limit is the memory, swap left out).
            b.resize(0x138, 0);
            let total = crate::memory::frames::total_ram() / 4096;
            let free = crate::memory::paging::free_bytes() / 4096;
            let used = total.saturating_sub(free);
            b[0x2C..0x30].copy_from_slice(&(free as u32).to_le_bytes()); // AvailablePages
            b[0x30..0x34].copy_from_slice(&(used as u32).to_le_bytes()); // TotalCommittedPages
            b[0x34..0x38].copy_from_slice(&(total as u32).to_le_bytes()); // TotalCommitLimit
            b[0x38..0x3C].copy_from_slice(&(used as u32).to_le_bytes()); // PeakCommitment
        }
        1 => {
            // SYSTEM_CPU_INFORMATION: architecture 9 (AMD64), level 6
            b.resize(0x0C, 0);
            b[0..2].copy_from_slice(&9u16.to_le_bytes());
            b[2..4].copy_from_slice(&6u16.to_le_bytes());
            b[4..6].copy_from_slice(&0x8E09u16.to_le_bytes());
            let mut feat = 0u32;
            let l1 = core::arch::x86_64::__cpuid(1);
            if l1.edx & (1 << 25) != 0 { feat |= 0x2000; } // CPU_FEATURE_SSE
            if l1.edx & (1 << 26) != 0 { feat |= 0x10000; } // SSE2
            b[8..12].copy_from_slice(&feat.to_le_bytes());
        }
        3 => {
            // SYSTEM_TIMEOFDAY_INFORMATION: boot time, current time, zone bias...
            b.resize(0x30, 0);
            let now = crate::time::nt_now();
            b[0..8].copy_from_slice(&(now - crate::time::uptime_ms() * 10_000).to_le_bytes());
            b[8..16].copy_from_slice(&now.to_le_bytes());
            let ahead = crate::zones::ahead(crate::zones::chosen(), (now / 10_000_000) as i64 - 11_644_473_600);
            b[16..24].copy_from_slice(&(-ahead as i64 * 600_000_000).to_le_bytes()); // TimeZoneBias
        }
        0x17 => {
            // SystemInterruptInformation: Wine's RtlGenRandom / ProcessPrng get random
            // bytes this way (Wine's Linux half fills the buffer from getrandom()).
            let n = len.min(1 << 16) as usize;
            while b.len() < n {
                b.extend_from_slice(&crate::crypto::random32());
            }
            b.truncate(n);
        }
        _ => return STATUS_INVALID_INFO_CLASS,
    }
    give(buf, len, pret, &b)
}

/// NtQueryInformationProcess(handle, class, buffer, length, *returned)
/// Chromium asks for it, on processors whose time stamp counter ticks evenly (real ones;
/// QEMU's only with `+invtsc`), and stops itself when there is no answer.
const PROCESS_CYCLE_TIME: u32 = 0x26;

/// PROCESS_CYCLE_TIME_INFORMATION: all of it, and "current" (Windows says 0 too).
fn cycle_time(pid: u64) -> [u8; 16] {
    let mut b = [0; 16];
    b[..8].copy_from_slice(&crate::user::cycles(pid).to_le_bytes());
    b
}

fn query_information_process(f: &mut NtFrame) -> Status {
    let (class, buf, len, pret) = (arg(f, 1) as u32, arg(f, 2), arg(f, 3), arg(f, 4));
    let pid = crate::user::current_pid();
    let mut b = Vec::new();
    // A program this one started: only its basic information (exit status, id).
    let h = arg(f, 0);
    if !is_current_process(h) && !matches!(object(h), Some(Object::Process) | Some(Object::Child(_))) {
        return STATUS_INVALID_HANDLE;
    }
    if let Some(Object::Child(c)) = object(h) {
        if class == 0x1A {
            // ProcessWow64Information: its 32-bit PEB, if it's a 32-bit program.
            let wow = with_nt_of(c, |p| if p.wow.is_some() { p.peb } else { 0 }).unwrap_or(0);
            return give(buf, len, pret, &wow.to_le_bytes());
        }
        if class == 4 {
            let mut t = alloc::vec![0u8; 0x20];
            t[0..8].copy_from_slice(&134_118_144_000_000_000u64.to_le_bytes());
            return give(buf, len, pret, &t);
        }
        if class == PROCESS_CYCLE_TIME {
            return give(buf, len, pret, &cycle_time(c));
        }
        if class != 0 {
            return STATUS_INVALID_INFO_CLASS;
        }
        b.resize(0x30, 0);
        let peb = with_nt_of(c, |p| if p.wow.is_none() && p.peb != 0 { p.peb } else { process::PEB }).unwrap_or(0);
        b[8..16].copy_from_slice(&peb.to_le_bytes());
        let status = crate::user::finished_code(c).unwrap_or(STATUS_PENDING);
        b[0..4].copy_from_slice(&status.to_le_bytes());
        b[32..40].copy_from_slice(&c.to_le_bytes());
        b[40..48].copy_from_slice(&pid.to_le_bytes());
        return give(buf, len, pret, &b);
    }
    match class {
        0 => {
            // PROCESS_BASIC_INFORMATION
            b.resize(0x30, 0);
            b[8..16].copy_from_slice(&process::peb_address().to_le_bytes());
            b[16..24].copy_from_slice(&1u64.to_le_bytes()); // affinity
            b[32..40].copy_from_slice(&pid.to_le_bytes());
        }
        3 => {
            // VM_COUNTERS(_EX): the program's memory in use, for every size field.
            b.resize(if len >= 0x60 { 0x60 } else { 0x58 }, 0);
            let used = crate::memory::paging::user_bytes(crate::user::current_pml4());
            for o in [0x00, 0x08, 0x18, 0x20, 0x48, 0x50] {
                b[o..o + 8].copy_from_slice(&used.to_le_bytes());
            }
            if b.len() == 0x60 {
                b[0x58..0x60].copy_from_slice(&used.to_le_bytes()); // PrivateUsage
            }
        }
        // KERNEL_USER_TIMES: started at boot time (programs only compare them).
        4 => {
            b.resize(0x20, 0);
            b[0..8].copy_from_slice(&134_118_144_000_000_000u64.to_le_bytes());
        }
        PROCESS_CYCLE_TIME => b.extend_from_slice(&cycle_time(pid)),
        0x0C => b.extend_from_slice(&1u32.to_le_bytes()), // ProcessDefaultHardErrorMode
        7 => b.resize(8, 0),  // ProcessDebugPort: none
        0x1E => b.resize(8, 0), // ProcessDebugObjectHandle
        0x1F => b.extend_from_slice(&1u32.to_le_bytes()), // ProcessDebugFlags: not debugged
        0x22 => b.extend_from_slice(&0x2u32.to_le_bytes()), // ProcessExecuteFlags: NX on
        0x24 => b.extend_from_slice(&0u32.to_le_bytes()), // ProcessCookie
        0x1A => {
            // ProcessWow64Information: the 32-bit PEB (0 = not a 32-bit program)
            let peb32 = with_nt(|p| p.wow.map_or(0, |w| w.peb32)).unwrap_or(0);
            b.extend_from_slice(&peb32.to_le_bytes());
        }
        0x2F => b.resize(16, 0), // ProcessHandleTracing.. (unused)
        0x25 => {
            // ProcessImageInformation (SECTION_IMAGE_INFORMATION of the exe)
            return files::image_information_of_exe(buf, len, pret);
        }
        0x1B | 0x2B => {
            // ProcessImageFileName (NT path) / ...Win32 (DOS path): UNICODE_STRING + text
            let path = with_nt(|p| p.exe_path.clone()).unwrap_or_default();
            let path = if class == 0x1B { alloc::format!("\\Device\\HarddiskVolume1{}", &path[2..]) } else { path };
            let text = utf16(&path);
            b.resize(16, 0);
            b[0..2].copy_from_slice(&(text.len() as u16).to_le_bytes());
            b[2..4].copy_from_slice(&(text.len() as u16 + 2).to_le_bytes());
            b[8..16].copy_from_slice(&(buf + 16).to_le_bytes());
            b.extend_from_slice(&text);
            b.extend_from_slice(&[0, 0]);
        }
        _ => return STATUS_INVALID_INFO_CLASS,
    }
    give(buf, len, pret, &b)
}

fn query_information_thread(f: &mut NtFrame) -> Status {
    let (class, buf, len, pret) = (arg(f, 1) as u32, arg(f, 2), arg(f, 3), arg(f, 4));
    let mut b = Vec::new();
    match class {
        // ThreadNameInformation: an empty UNICODE_STRING (names are for our own log).
        0x26 => b.resize(16, 0),
        0 => {
            // THREAD_BASIC_INFORMATION: exit status, TEB, client id, affinity, priorities
            let Some(tid) = thread::thread_of(arg(f, 0)) else { return STATUS_INVALID_HANDLE };
            b.resize(0x30, 0);
            let status = crate::user::threads::exit_code_of(tid).unwrap_or(STATUS_PENDING);
            b[0..4].copy_from_slice(&status.to_le_bytes());
            b[8..16].copy_from_slice(&thread::teb_of(tid).to_le_bytes());
            b[16..24].copy_from_slice(&crate::user::current_pid().to_le_bytes());
            b[24..32].copy_from_slice(&tid.to_le_bytes());
            b[32..40].copy_from_slice(&((1u64 << crate::smp::online()) - 1).to_le_bytes());
            b[40..44].copy_from_slice(&8u32.to_le_bytes());
            b[44..48].copy_from_slice(&8u32.to_le_bytes());
        }
        // ThreadTimes: only when it "started" (as for programs below); no processor time
        1 => {
            b.resize(0x20, 0);
            b[0..8].copy_from_slice(&134_118_144_000_000_000u64.to_le_bytes());
        }
        // ThreadPriorityBoost: not switched off
        14 => b.extend_from_slice(&0u32.to_le_bytes()),
        12 => {
            // ThreadAmILastThread
            b.extend_from_slice(&(thread::last_thread() as u32).to_le_bytes());
        }
        0x1D => {
            // ThreadWow64Context: a 32-bit program thread's 32-bit registers
            let Some(tid) = thread::thread_of(arg(f, 0)) else { return STATUS_INVALID_HANDLE };
            match wow64::get_context(tid) {
                Some(c) => b = c,
                None => return STATUS_INVALID_PARAMETER,
            }
        }
        _ => return STATUS_INVALID_INFO_CLASS,
    }
    give(buf, len, pret, &b)
}

/// NtSetInformationThread(handle, class, buffer, length)
fn set_information_thread(f: &mut NtFrame) -> Status {
    let (class, buf, len) = (arg(f, 1) as u32, arg(f, 2), arg(f, 3));
    match class {
        0x1D => {
            // ThreadWow64Context
            let Some(tid) = thread::thread_of(arg(f, 0)) else { return STATUS_INVALID_HANDLE };
            let Some(c) = crate::user::read_user(buf, len.min(0x2CC)) else { return STATUS_ACCESS_VIOLATION };
            if wow64::set_context(tid, &c) { 0 } else { STATUS_INVALID_PARAMETER }
        }
        3 => {
            // ThreadBasePriority: -15 (idle) to 15 (time critical, which is for sound);
            // 0x10000 begins work in the background, 0x20000 ends it
            let Some(tid) = thread::thread_of(arg(f, 0)) else { return STATUS_INVALID_HANDLE };
            let Some(b) = crate::user::read_user(buf, 4) else { return STATUS_ACCESS_VIOLATION };
            let rank = match i32::from_le_bytes([b[0], b[1], b[2], b[3]]) {
                15..=31 => crate::sched::Rank::Sound,
                1..=14 => crate::sched::Rank::Soon,
                0 | 0x20000 => crate::sched::Rank::Normal,
                _ => crate::sched::Rank::Later,
            };
            crate::sched::set_rank(tid, rank);
            0
        }
        0x26 => {
            // ThreadNameInformation: a UNICODE_STRING (kept for the thread's own name only)
            let Some(s) = crate::user::read_user(buf, 16) else { return STATUS_ACCESS_VIOLATION };
            let (n, at) = (u16::from_le_bytes([s[0], s[1]]), u64::from_le_bytes(s[8..16].try_into().unwrap()));
            let Some(text) = crate::user::read_user(at, n.min(128) as u64) else { return STATUS_ACCESS_VIOLATION };
            if thread::thread_of(arg(f, 0)) == Some(crate::sched::current_id()) {
                let text: Vec<u16> = text.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
                crate::sched::set_title(&alloc::string::String::from_utf16_lossy(&text));
            }
            0
        }
        _ => 0,
    }
}

fn query_performance_counter(f: &mut NtFrame) -> Status {
    // 10 MHz, like Windows on most machines. (64-bit programs don't ask: kuser.rs.)
    write_u64(arg(f, 0), crate::time::ticks());
    if arg(f, 1) != 0 {
        write_u64(arg(f, 1), 10_000_000);
    }
    0
}

fn query_system_time(f: &mut NtFrame) -> Status {
    write_u64(arg(f, 0), system_time());
    0
}

/// The system time (100 ns units since 1601) programs see: 1 Jan 2026 plus uptime.
pub fn system_time() -> u64 {
    crate::time::nt_now()
}

/// An NT timeout (100 ns units) in milliseconds from now: negative = relative, positive
/// = an absolute system time (Wine's thread pools wait until a time; taking that as
/// "now" made their threads spin through hundreds of thousands of waits).
pub fn nt_timeout_ms(t: i64) -> u64 {
    if t < 0 {
        t.unsigned_abs() / 10_000
    } else {
        (t as u64).saturating_sub(system_time()).div_ceil(10_000)
    }
}

/// NtDelayExecution(alertable, *timeout): negative = relative, in 100 ns.
fn delay_execution(f: &mut NtFrame) -> Status {
    let ms = nt_timeout_ms(read_u64(arg(f, 1)).unwrap_or(0) as i64);
    afd::progress();
    if ms == 0 {
        crate::sched::yield_now();
        return 0;
    }
    // Sleep in short steps so the program's own pending requests move on.
    let start = crate::time::uptime_ms();
    while crate::time::uptime_ms() - start < ms {
        let left = ms - (crate::time::uptime_ms() - start).min(ms);
        if !crate::resting::doze(left) {
            crate::sched::sleep_ms(left.min(10));
        }
        afd::progress();
        crate::user::end_if_killed();
    }
    0
}

/// NtTestAlert(): run the thread's queued APCs. (No user APCs are queued here yet.)
fn test_alert(_: &mut NtFrame) -> Status {
    0
}

fn yield_execution(_: &mut NtFrame) -> Status {
    crate::sched::yield_now();
    0
}

// ---- Events and waiting (first version: one thread mostly) -----------------------------------

fn create_event(f: &mut NtFrame) -> Status {
    let (out, kind, initial) = (arg(f, 0), arg(f, 3) as u32, arg(f, 4) as u8 != 0);
    write_u64(out, new_handle(new_sync(SyncKind::Event { manual: kind == 0, signaled: initial })));
    0
}

/// NtSetEvent(h, *previous_state)
fn set_event(f: &mut NtFrame) -> Status {
    let Some(was) = with_event(arg(f, 0), |s, _| core::mem::replace(s, true)) else { return STATUS_INVALID_HANDLE };
    if arg(f, 1) != 0 {
        write_u32(arg(f, 1), was as u32);
    }
    0
}

/// NtResetEvent(h, *previous_state)
fn reset_event(f: &mut NtFrame) -> Status {
    let Some(was) = with_event(arg(f, 0), |s, _| core::mem::replace(s, false)) else { return STATUS_INVALID_HANDLE };
    if arg(f, 1) != 0 {
        write_u32(arg(f, 1), was as u32);
    }
    0
}

fn clear_event(f: &mut NtFrame) -> Status {
    with_event(arg(f, 0), |s, _| *s = false).map_or(STATUS_INVALID_HANDLE, |_| 0)
}

fn create_keyed_event(f: &mut NtFrame) -> Status {
    write_u64(arg(f, 0), new_handle(Object::KeyedEvent));
    0
}

/// A thread in NtWaitForKeyedEvent.
struct KeyedWait {
    pid: u64,
    tid: u64,
    key: u64,
    released: bool,
}

static KEYED: Mutex<Vec<KeyedWait>> = Mutex::new(Vec::new());

fn with_keyed<R>(f: impl FnOnce(&mut Vec<KeyedWait>) -> R) -> R {
    interrupts::without_interrupts(|| f(&mut KEYED.lock()))
}

/// Thread `tid` ended: nobody can release it any more.
pub fn forget_keyed(tid: u64) {
    with_keyed(|k| k.retain(|w| w.tid != tid));
}

/// NtWaitForKeyedEvent(h, key, alertable, *timeout): until another thread of the program
/// releases one that waits with this key. Windows' "run once" code hands a list of such
/// threads on, each on its own stack: one that returned early would leave a hole in it, and
/// the program crash. (The keys are addresses, so the event itself makes no difference.)
fn wait_for_keyed_event(f: &mut NtFrame) -> Status {
    let (key, timeout) = (arg(f, 1), timeout_ms(arg(f, 3)));
    if key & 1 != 0 {
        return 0xC000_00F0; // STATUS_INVALID_PARAMETER_2
    }
    let (pid, tid) = (crate::user::current_pid(), crate::sched::current_id());
    let start = crate::time::uptime_ms();
    let mut w = waits::Waiter::new(alloc::vec![waits::alert_key(tid)]);
    with_keyed(|k| k.push(KeyedWait { pid, tid, key, released: false }));
    waits::signal(waits::keyed_key(pid));
    loop {
        afd::progress();
        let gone = crate::time::uptime_ms() - start;
        let late = timeout.is_some_and(|t| gone >= t);
        let released = with_keyed(|k| {
            let i = k.iter().position(|e| e.tid == tid)?;
            let r = k[i].released;
            if r || late {
                k.swap_remove(i);
            }
            Some(r)
        });
        if released != Some(false) {
            w.done();
            return 0;
        }
        if late {
            return STATUS_TIMEOUT;
        }
        w.sleep(timeout.map(|t| t - gone));
        crate::user::end_if_killed();
    }
}

/// NtReleaseKeyedEvent(h, key, alertable, *timeout): let one thread waiting with this key go
/// on. Waits for one to come if there is none yet.
fn release_keyed_event(f: &mut NtFrame) -> Status {
    let (key, timeout) = (arg(f, 1), timeout_ms(arg(f, 3)));
    if key & 1 != 0 {
        return 0xC000_00F0; // STATUS_INVALID_PARAMETER_2
    }
    let pid = crate::user::current_pid();
    let start = crate::time::uptime_ms();
    let mut w = waits::Waiter::new(alloc::vec![waits::keyed_key(pid)]);
    loop {
        afd::progress();
        let tid = with_keyed(|k| {
            let e = k.iter_mut().find(|e| e.pid == pid && e.key == key && !e.released)?;
            e.released = true;
            Some(e.tid)
        });
        if let Some(tid) = tid {
            waits::signal(waits::alert_key(tid));
            w.done();
            return 0;
        }
        let gone = crate::time::uptime_ms() - start;
        if timeout.is_some_and(|t| gone >= t) {
            return STATUS_TIMEOUT;
        }
        w.sleep(timeout.map(|t| t - gone));
        crate::user::end_if_killed();
    }
}

/// NtCreateMutant(*h, access, attr, initial_owner)
fn create_mutant(f: &mut NtFrame) -> Status {
    let mine = arg(f, 3) as u8 != 0;
    let o = if mine { new_sync(SyncKind::Mutant { owner: crate::sched::current_id(), count: 1 }) } else { new_sync(SyncKind::Mutant { owner: 0, count: 0 }) };
    write_u64(arg(f, 0), new_handle(o));
    0
}

/// NtReleaseMutant(h, *previous_count)
fn release_mutant(f: &mut NtFrame) -> Status {
    let me = crate::sched::current_id();
    let h = arg(f, 0);
    let r = with_nt(|p| match p.handles.get(&h) {
        Some(Object::Sync(s)) => match &mut *s.lock() {
            SyncKind::Mutant { owner, count } if *owner == me && *count > 0 => {
                let was = *count;
                *count -= 1;
                if *count == 0 {
                    *owner = 0;
                }
                Ok((was, waits::sync_key(s)))
            }
            SyncKind::Mutant { .. } => Err(0xC000_0046u32), // STATUS_MUTANT_NOT_OWNED
            _ => Err(STATUS_INVALID_HANDLE),
        },
        _ => Err(STATUS_INVALID_HANDLE),
    })
    .unwrap_or(Err(STATUS_INVALID_HANDLE));
    match r {
        Ok((was, key)) => {
            waits::signal(key);
            if arg(f, 1) != 0 {
                write_u32(arg(f, 1), was);
            }
            0
        }
        Err(s) => s,
    }
}

fn create_semaphore(f: &mut NtFrame) -> Status {
    let (out, initial, max) = (arg(f, 0), arg(f, 3) as u32, arg(f, 4) as u32);
    write_u64(out, new_handle(new_sync(SyncKind::Semaphore { count: initial, max })));
    0
}

/// NtReleaseSemaphore(h, count, *previous_count)
fn release_semaphore(f: &mut NtFrame) -> Status {
    const STATUS_SEMAPHORE_LIMIT_EXCEEDED: Status = 0xC000_0047;
    let (h, add) = (arg(f, 0), arg(f, 1) as u32);
    let r = with_nt(|p| match p.handles.get(&h) {
        Some(Object::Sync(s)) => match &mut *s.lock() {
            SyncKind::Semaphore { count, max } => {
                if count.saturating_add(add) > *max {
                    Err(STATUS_SEMAPHORE_LIMIT_EXCEEDED)
                } else {
                    let was = *count;
                    *count += add;
                    Ok((was, waits::sync_key(s)))
                }
            }
            _ => Err(STATUS_INVALID_HANDLE),
        },
        _ => Err(STATUS_INVALID_HANDLE),
    })
    .unwrap_or(Err(STATUS_INVALID_HANDLE));
    match r {
        Ok((was, key)) => {
            waits::signal(key);
            if arg(f, 2) != 0 {
                write_u32(arg(f, 2), was);
            }
            0
        }
        Err(s) => s,
    }
}

/// Is the object signaled? Takes it (auto-reset events, semaphores) if so.
fn try_take(h: u64) -> Option<bool> {
    with_nt(|p| match p.handles.get_mut(&h) {
        Some(Object::Sync(o)) => Some(match &mut *o.lock() {
            SyncKind::Event { manual, signaled } => {
                let s = *signaled;
                if s && !*manual {
                    *signaled = false;
                }
                s
            }
            SyncKind::Semaphore { count, .. } => {
                let s = *count > 0;
                if s {
                    *count -= 1;
                }
                s
            }
            SyncKind::Mutant { owner, count } => {
                let me = crate::sched::current_id();
                let free = *owner == 0 || *owner == me || crate::user::threads::exit_code_of(*owner).is_some();
                if free {
                    *owner = me;
                    *count += 1;
                }
                free
            }
        }),
        Some(Object::Thread(t)) => Some(crate::user::threads::exit_code_of(*t).is_some()),
        Some(Object::Child(c)) | Some(Object::ChildThread(c)) => Some(crate::user::finished_code(*c).is_some()),
        Some(_) => Some(false),
        None => None,
    })
    .flatten()
}

fn timeout_ms(ptr: u64) -> Option<u64> {
    if ptr == 0 {
        return None; // forever
    }
    Some(nt_timeout_ms(read_u64(ptr).unwrap_or(0) as i64))
}

/// What to be woken for when waiting on these handles.
fn wait_keys(hs: &[u64]) -> Vec<waits::Key> {
    with_nt(|p| {
        hs.iter()
            .filter_map(|h| match p.handles.get(h)? {
                Object::Sync(s) => Some(waits::sync_key(s)),
                Object::Thread(t) => Some(waits::thread_key(*t)),
                Object::Child(c) | Object::ChildThread(c) => Some(waits::process_key(*c)),
                _ => None,
            })
            .collect()
    })
    .unwrap_or_default()
}

fn wait_for_single_object(f: &mut NtFrame) -> Status {
    let (h, timeout) = (arg(f, 0), timeout_ms(arg(f, 2)));
    let start = crate::time::uptime_ms();
    let mut w = waits::Waiter::new(wait_keys(&[h]));
    loop {
        afd::progress();
        match try_take(h) {
            None => return STATUS_INVALID_HANDLE,
            Some(true) => {
                w.done();
                return 0;
            }
            Some(false) => {}
        }
        let gone = crate::time::uptime_ms() - start;
        if timeout.is_some_and(|t| gone >= t) {
            return STATUS_TIMEOUT;
        }
        w.sleep(timeout.map(|t| t - gone));
        crate::user::end_if_killed();
    }
}

fn wait_for_multiple_objects(f: &mut NtFrame) -> Status {
    let (count, handles, wait_all, timeout) = (arg(f, 0) as u32 as usize, arg(f, 1), arg(f, 2) as u32 == 0, timeout_ms(arg(f, 4)));
    let hs: Vec<u64> = (0..count.min(64)).filter_map(|i| read_u64(handles + 8 * i as u64)).collect();
    let start = crate::time::uptime_ms();
    let mut w = waits::Waiter::new(wait_keys(&hs));
    loop {
        afd::progress();
        if wait_all {
            if hs.iter().all(|&h| try_take(h) == Some(true)) {
                w.done();
                return 0;
            }
        } else if let Some(i) = hs.iter().position(|&h| try_take(h) == Some(true)) {
            w.done();
            return i as Status;
        }
        let gone = crate::time::uptime_ms() - start;
        if timeout.is_some_and(|t| gone >= t) {
            return STATUS_TIMEOUT;
        }
        w.sleep(timeout.map(|t| t - gone));
        crate::user::end_if_killed();
    }
}

static ALERTS: Mutex<Vec<u64>> = Mutex::new(Vec::new());

/// NtWaitForAlertByThreadId(address, timeout): what Wine's locks sleep on.
fn wait_for_alert_by_thread_id(f: &mut NtFrame) -> Status {
    let timeout = timeout_ms(arg(f, 1));
    let me = crate::sched::current_id();
    let start = crate::time::uptime_ms();
    let mut w = waits::Waiter::new(alloc::vec![waits::alert_key(me)]);
    loop {
        afd::progress();
        let alerted = interrupts::without_interrupts(|| {
            let mut a = ALERTS.lock();
            match a.iter().position(|t| *t == me) {
                Some(i) => {
                    a.swap_remove(i);
                    true
                }
                None => false,
            }
        });
        if alerted {
            w.done();
            return 0x101; // STATUS_ALERTED
        }
        let gone = crate::time::uptime_ms() - start;
        if timeout.is_some_and(|t| gone >= t) {
            return STATUS_TIMEOUT;
        }
        w.sleep(timeout.map(|t| t - gone));
        crate::user::end_if_killed();
    }
}

fn alert_thread_by_thread_id(f: &mut NtFrame) -> Status {
    let tid = arg(f, 0);
    interrupts::without_interrupts(|| {
        let mut a = ALERTS.lock();
        if !a.contains(&tid) {
            a.push(tid);
        }
    });
    waits::signal(waits::alert_key(tid));
    0
}

fn open_directory(f: &mut NtFrame) -> Status {
    let name = read_u64(arg(f, 2) + 0x10).and_then(read_unicode).unwrap_or_default();
    write_u64(arg(f, 0), new_handle(Object::Directory(name)));
    0
}

fn process_token(f: &mut NtFrame) -> Status {
    let out = if arg(f, 2) != 0 && arg(f, 3) != 0 { arg(f, 3) } else { arg(f, 2) };
    write_u64(out, new_handle(Object::Other("token")));
    0
}

/// NtDuplicateToken(token, access, attr, effective_only, type, *new): one token here.
fn duplicate_token(f: &mut NtFrame) -> Status {
    write_u64(arg(f, 5), new_handle(Object::Other("token")));
    0
}

fn no_token(_: &mut NtFrame) -> Status {
    0xC000_007C // STATUS_NO_TOKEN
}

// ---- Locale -----------------------------------------------------------------------------------

fn query_default_locale(f: &mut NtFrame) -> Status {
    write_u32(arg(f, 1), 0x0409); // en-US
    0
}

fn query_default_ui_language(f: &mut NtFrame) -> Status {
    crate::user::write_user(arg(f, 0), &0x0409u16.to_le_bytes());
    0
}

// ---- Wine's unix calls --------------------------------------------------------------------------

/// __wine_unix_call_dispatcher(handle, code, args), sent here by our stub.
pub fn unix_call(f: &mut NtFrame) -> Status {
    let (handle, code, args) = (f.regs.rcx, f.regs.rdx as u32, f.regs.r8);
    if handle == super::wow64::WOW_NTDLL_HANDLE {
        return unix_call32(f, code, args & 0xFFFF_FFFF);
    }
    if handle != 0 {
        return foreign_unix_call(f, handle, code, args);
    }
    match code {
        7 => {
            // unix_system_time_precise(LONGLONG *): RtlGetSystemTimePrecise, which
            // GetSystemTimePreciseAsFileTime and so Chromium's clock use.
            if write_u64(args, system_time()) { 0 } else { STATUS_ACCESS_VIOLATION }
        }
        2 => {
            // unix_wine_dbg_write { const char *str; unsigned len }
            let s = read_u64(args).unwrap_or(0);
            let len = read_u32(args + 8).unwrap_or(0).min(4096) as u64;
            if let Some(b) = crate::user::read_user(s, len) {
                debug_line(&b);
            }
            len as Status
        }
        3 => {
            // wine_server_call(req): user32 asking the window server directly. Go on in our
            // win32u.dll's wine_server_call(req) instead; its `ret` returns to ntdll, since
            // our stub was called and the return address is still on top of the stack.
            let entry = with_nt(|p| p.server_entry).unwrap_or(0);
            if entry == 0 {
                return STATUS_NOT_IMPLEMENTED;
            }
            f.regs.rcx = args;
            f.regs.rip = entry;
            interrupts::without_interrupts(|| NO_RETURN.lock().push(crate::sched::current_id()));
            0
        }
        _ => STATUS_NOT_IMPLEMENTED,
    }
}

/// Wine's debug output (unix_wine_dbg_write: "fixme:..." lines). A windowed program's
/// go to the serial log only, like its stdout (files.rs write_file): drawing each
/// line in the terminal took ~40 ms (KeePass start-up: 5 lines, 0.19 s).
///
/// At most LINES_A_SECOND: a program that says the same thing for ever (Chromium with a
/// damaged unwind record: 600 KB a second) slowed everything down through the log alone.
fn debug_line(b: &[u8]) {
    use core::sync::atomic::{AtomicU64, Ordering};
    static SECOND: AtomicU64 = AtomicU64::new(0);
    static LINES: AtomicU64 = AtomicU64::new(0);
    const LINES_A_SECOND: u64 = 200;
    let now = crate::time::uptime_ms() / 1000;
    let mut left_out = 0;
    if SECOND.swap(now, Ordering::Relaxed) != now {
        left_out = LINES.swap(0, Ordering::Relaxed).saturating_sub(LINES_A_SECOND);
    }
    if LINES.fetch_add(1, Ordering::Relaxed) >= LINES_A_SECOND {
        return;
    }
    if left_out > 0 {
        crate::println!("wine: {left_out} more lines in one second, left out");
    }
    if with_nt(|p| p.gui).unwrap_or(false) {
        use core::fmt::Write;
        interrupts::without_interrupts(|| {
            let _ = crate::serial::SERIAL.lock().write_str(&String::from_utf8_lossy(b));
        });
    } else {
        crate::cprint!(crate::framebuffer::colors::DIM, "{}", String::from_utf8_lossy(b));
    }
}

/// The 32-bit ntdll's unix calls (Wine's unix_call_wow64_funcs): 32-bit arguments.
fn unix_call32(f: &mut NtFrame, code: u32, args: u64) -> Status {
    match code {
        7 => {
            // unix_system_time_precise(LONGLONG *): RtlGetSystemTimePrecise, which
            // GetSystemTimePreciseAsFileTime and so Chromium's clock use.
            if write_u64(args, system_time()) { 0 } else { STATUS_ACCESS_VIOLATION }
        }
        2 => {
            // { ULONG str; ULONG len }
            let s = u64::from(read_u32(args).unwrap_or(0));
            let len = u64::from(read_u32(args + 4).unwrap_or(0).min(4096));
            if let Some(b) = crate::user::read_user(s, len) {
                debug_line(&b);
            }
            len as Status
        }
        3 => {
            // A 32-bit __server_request_info: our win32u.dll's wine_server_call32 converts it.
            let entry = with_nt(|p| p.server_entry32).unwrap_or(0);
            if entry == 0 {
                return STATUS_NOT_IMPLEMENTED;
            }
            f.regs.rcx = args;
            f.regs.rip = entry;
            interrupts::without_interrupts(|| NO_RETURN.lock().push(crate::sched::current_id()));
            0
        }
        _ => STATUS_NOT_IMPLEMENTED,
    }
}

/// NtAreMappedFilesTheSame(addr1, addr2): both inside the same mapped image?
fn same_files(f: &mut NtFrame) -> Status {
    let (a, b) = (arg(f, 0), arg(f, 1));
    let image = |m: &vm::Memory, x: u64| m.area_of(x).filter(|r| r.kind == vm::MEM_IMAGE).map(|r| r.base);
    match with_nt(|p| (image(&p.mem, a), image(&p.mem, b))) {
        Some((Some(x), Some(y))) if x == y => 0,
        Some((Some(_), Some(_))) => 0xC000_00D4, // STATUS_NOT_SAME_DEVICE
        _ => STATUS_INVALID_ADDRESS,
    }
}

/// A call into the Linux half of a Wine DLL other than ntdll (`handle` = its base).
/// None are written yet: say which DLL once, and fail the call.
fn foreign_unix_call(f: &mut NtFrame, handle: u64, code: u32, _args: u64) -> Status {
    let name = with_nt(|p| p.images.get(&handle).cloned()).flatten().unwrap_or_default();
    let name = String::from(name.rsplit('\\').next().unwrap_or(""));
    // Halves our win32u.dll carries (glue.c lz_unix_half): go on there, like
    // wine_server_call above; its `ret` returns to the DLL with the status.
    let half = if name.eq_ignore_ascii_case("dwrite.dll") { 1 } else { 0 };
    let entry = with_nt(|p| p.unix_halves).unwrap_or(0);
    if half != 0 && entry != 0 {
        f.regs.rcx = half;
        f.regs.rdx = u64::from(code);
        f.regs.r8 = _args;
        f.regs.rip = entry;
        interrupts::without_interrupts(|| NO_RETURN.lock().push(crate::sched::current_id()));
        return 0;
    }
    if name.eq_ignore_ascii_case("crypt32.dll") {
        if let Some(s) = super::certs::unix_call(code, _args) {
            return s;
        }
    }
    if name.eq_ignore_ascii_case("winepulse.drv") {
        if let Some(s) = super::audio::unix_call(code, _args) {
            return s;
        }
    }
    if name.eq_ignore_ascii_case("ws2_32.dll") {
        if let Some(s) = afd::unix_call(code, _args) {
            return s;
        }
    }
    // opengl32's process_attach: its DllMain fails the whole load when this does
    // (and with it wined3d, dxgi, d3d11). With nothing behind it every OpenGL
    // context request then fails, which programs (Chromium: --disable-gpu) handle.
    let quiet_ok = code == 0 && name.eq_ignore_ascii_case("opengl32.dll");
    let key = alloc::format!("{name} unix call");
    let first = interrupts::without_interrupts(|| {
        let mut m = MISSING.lock();
        let new = !m.contains(&key);
        if new {
            m.push(key.clone());
        }
        new
    });
    if first || with_nt(|p| p.trace).unwrap_or(false) {
        crate::cprint!(crate::framebuffer::colors::DIM, "  [wine] {name}'s Linux half isn't there yet (call {code})\n");
    }
    if quiet_ok { 0 } else { STATUS_NOT_IMPLEMENTED }
}

/// The one user every program runs as: S-1-5-21-0-0-0-1000 (the signed-in person;
/// \Registry\User\S-1-5-21-... is their registry key), medium integrity.
fn sid(authority: u8, subs: &[u32]) -> Vec<u8> {
    let mut b = alloc::vec![1u8, subs.len() as u8, 0, 0, 0, 0, 0, authority];
    for s in subs {
        b.extend_from_slice(&s.to_le_bytes());
    }
    b
}

/// NtQueryInformationToken(token, class, buf, len, *retlen)
fn query_token(f: &mut NtFrame) -> Status {
    let (class, buf, len, ret) = (arg(f, 1) as u32, arg(f, 2), arg(f, 3) & 0xFFFF_FFFF, arg(f, 4));
    let user = sid(5, &[21, 0, 0, 0, 1000]);
    // A structure whose first pointer (at `at`) points to the SID placed after it.
    let with_sid = |head: usize, at: usize, attrs: u32, s: &[u8]| {
        let mut b = alloc::vec![0u8; head];
        b[at..at + 8].copy_from_slice(&(buf + head as u64).to_le_bytes());
        if head >= at + 12 {
            b[at + 8..at + 12].copy_from_slice(&attrs.to_le_bytes());
        }
        b.extend_from_slice(s);
        b
    };
    // Setup programs run as an administrator, as Windows would after its consent prompt:
    // many installers refuse to start otherwise. They still only see their own sandbox.
    let admin = crate::user::sandbox::setup().is_some();
    let out: Vec<u8> = match class {
        1 => with_sid(16, 0, 0, &user),                     // TokenUser
        2 if admin => {
            // TokenGroups: Everyone, Users, Administrators (enabled, mandatory).
            let groups = [sid(1, &[0]), sid(5, &[32, 545]), sid(5, &[32, 544])];
            let head = 8 + 16 * groups.len();
            let mut b = alloc::vec![0u8; head];
            b[0..4].copy_from_slice(&(groups.len() as u32).to_le_bytes());
            let mut at = buf + head as u64;
            for (i, g) in groups.iter().enumerate() {
                b[8 + 16 * i..16 + 16 * i].copy_from_slice(&at.to_le_bytes());
                b[16 + 16 * i..20 + 16 * i].copy_from_slice(&7u32.to_le_bytes());
                at += g.len() as u64;
            }
            for g in &groups {
                b.extend_from_slice(g);
            }
            b
        }
        2 => alloc::vec![0u8; 8],                           // TokenGroups: none
        18 if admin => 2u32.to_le_bytes().to_vec(),         // TokenElevationTypeFull
        20 if admin => 1u32.to_le_bytes().to_vec(),         // TokenElevation: elevated
        4 | 5 => with_sid(8, 0, 0, &user),                  // TokenOwner, TokenPrimaryGroup
        6 => alloc::vec![0u8; 8],                           // TokenDefaultDacl: none
        8 => 1u32.to_le_bytes().to_vec(),                   // TokenType: primary
        12 => 1u32.to_le_bytes().to_vec(),                  // TokenSessionId
        18 => 1u32.to_le_bytes().to_vec(),                  // TokenElevationType: default
        20 | 29 => 0u32.to_le_bytes().to_vec(),             // TokenElevation, TokenIsAppContainer
        25 if admin => with_sid(16, 0, 0x20, &sid(16, &[0x3000])), // high
        25 => with_sid(16, 0, 0x20, &sid(16, &[0x2000])),   // TokenIntegrityLevel: medium
        _ => return STATUS_INVALID_INFO_CLASS,
    };
    if ret != 0 {
        write_u32(ret, out.len() as u32);
    }
    if (len as usize) < out.len() {
        return 0xC000_0023; // STATUS_BUFFER_TOO_SMALL
    }
    if crate::user::write_user(buf, &out) { 0 } else { STATUS_ACCESS_VIOLATION }
}
