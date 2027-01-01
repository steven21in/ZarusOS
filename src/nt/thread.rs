//! Threads for NT programs: NtCreateThreadEx and friends.
//!
//! Each thread is a kernel thread in the program's address space (like our own
//! programs' threads, user::threads). A new thread starts in ntdll's
//! LdrInitializeThunk with a CONTEXT for RtlUserThreadStart(start, param), as on
//! Windows; ntdll then runs the DLLs' thread-attach code and the start routine.

use super::*;
use crate::memory::paging;
use crate::sched;

const PS_ATTRIBUTE_CLIENT_ID: u64 = 0x10003;
const PS_ATTRIBUTE_TEB_ADDRESS: u64 = 0x10004;

/// Reserve and commit `size` bytes for the program (top-down), as private memory.
fn private(size: u64) -> Option<u64> {
    let pml4 = pml4();
    let base = with_nt(|p| p.mem.claim(size, true, 4, vm::MEM_PRIVATE, 4)).flatten()?;
    if paging::reserve_user(pml4, base, size, false).is_err() {
        with_nt(|p| p.mem.areas.remove(&base));
        return None;
    }
    Some(base)
}

/// NtCreateThreadEx(*handle, access, attr, process, start, param, flags, zero_bits,
/// stack_commit, stack_reserve, attr_list)
pub fn create_thread_ex(f: &mut NtFrame) -> Status {
    let (out, process, start, param, flags) = (arg(f, 0), arg(f, 3), arg(f, 4), arg(f, 5), arg(f, 6) as u32);
    let (commit, reserve, attrs) = (arg(f, 8), arg(f, 9), arg(f, 10));
    if !is_current_process(process) {
        return STATUS_ACCESS_DENIED;
    }
    let Some((ldr_init, user_start, count)) = with_nt(|p| (p.ldr_init, p.user_start, p.tebs.len())) else { return STATUS_INVALID_HANDLE };
    if count >= crate::user::MAX_THREADS as usize {
        return 0xC000_009A; // STATUS_INSUFFICIENT_RESOURCES
    }
    // At least 1 MiB: ntdll's thread start clears the 960 KiB below its CONTEXT.
    let size = reserve.max(commit).clamp(1 << 20, 64 << 20).next_multiple_of(65536);
    let (Some(stack), Some(teb)) = (private(size), private(0x4000)) else { return STATUS_NO_MEMORY };
    let mut top = stack + size;
    let pid = crate::user::current_pid();
    let pml4 = pml4();
    // A 32-bit program's thread (its start address is 32-bit code): the 32-bit TEB,
    // stack and first registers; tid filled in below once known.
    let wow_process = with_nt(|p| p.wow.is_some()).unwrap_or(false);
    let wow = wow_process && super::wow64::starts_32bit(start);
    // A 64-bit thread in a 32-bit program (our win32u.dll's window server timer, a
    // Unix thread in Wine): the 64-bit ntdll's loader never finished there (wow64.dll
    // took over), so start it straight at start(param), returning into the end stub.
    let direct = wow_process && !wow;
    if direct {
        // As if called: the return address on top, rsp 8 past a 16-byte boundary (the
        // compiler's aligned SSE loads and stores rely on it), home space above.
        top -= 0x28;
        write_u64(top, super::kuser::KILL_STUB);
    }
    let tid_cell = alloc::sync::Arc::new(core::sync::atomic::AtomicU64::new(0));
    if wow {
        // (The TEB's ids are written again once the thread exists.)
        match super::wow64::init_thread(pml4, teb, stack, size, pid, 0, start, param, reserve.max(commit)) {
            Ok(t) => top = t,
            Err(_) => return STATUS_NO_MEMORY,
        }
    }
    let _ = &tid_cell;
    let ctx = process::start_context(top, start, param, user_start);
    let suspended = flags & 1 != 0;
    let tid = sched::spawn(move || {
        // Wait until the creator has registered us (and resumed us, if suspended).
        loop {
            let me = sched::current_id();
            let ready = crate::user::pml4_of_thread(me).is_some() && with_nt(|p| !p.suspended.contains(&me)).unwrap_or(true);
            if ready {
                break;
            }
            super::wait_tick();
        }
        sched::set_user_context(pml4, sched::current_stack_top(), teb);
        // SAFETY: stack, TEB, ntdll and the CONTEXT are mapped in this address space.
        unsafe {
            if direct {
                crate::user::enter_user(start, top, param)
            } else {
                crate::user::enter_user(ldr_init, ctx - 0x28, ctx)
            }
        }
    });
    process::init_teb(teb, stack, stack + size, pid, tid);
    if wow {
        // init_teb wrote the 64-bit stack's full range: the CPU area keeps its top.
        write_u64(teb + 0x08, top + 0); // StackBase = CPU area
        write_u32(teb + super::wow64::TEB32_OFFSET + 0x24, tid as u32);
        let _ = top;
    }
    with_nt(|p| {
        p.tebs.insert(tid, teb);
        if suspended {
            p.suspended.push(tid);
        }
    });
    crate::user::add_thread(tid);
    // What ntdll asked to be told: the new thread's ids and TEB.
    if attrs != 0 {
        let total = read_u64(attrs).unwrap_or(0).min(0x1000);
        let mut at = attrs + 8;
        while at + 32 <= attrs + total {
            let (kind, ptr) = (read_u64(at).unwrap_or(0), read_u64(at + 16).unwrap_or(0));
            match kind {
                PS_ATTRIBUTE_CLIENT_ID if ptr != 0 => {
                    write_u64(ptr, pid);
                    write_u64(ptr + 8, tid);
                }
                PS_ATTRIBUTE_TEB_ADDRESS if ptr != 0 => {
                    write_u64(ptr, teb);
                }
                _ => {}
            }
            at += 32;
        }
    }
    write_u64(out, new_handle(Object::Thread(tid)));
    0
}

/// The thread a handle stands for (the current one for -2).
pub fn thread_of(h: u64) -> Option<u64> {
    if h == 0xFFFF_FFFF_FFFF_FFFE {
        return Some(sched::current_id());
    }
    match object(h)? {
        Object::Thread(t) => Some(t),
        _ => None,
    }
}

/// NtResumeThread(handle, *previous_count)
pub fn resume_thread(f: &mut NtFrame) -> Status {
    if let Some(Object::ChildThread(_)) = object(arg(f, 0)) {
        // A started program runs from the start.
        if arg(f, 1) != 0 {
            write_u32(arg(f, 1), 1);
        }
        return 0;
    }
    let Some(tid) = thread_of(arg(f, 0)) else { return STATUS_INVALID_HANDLE };
    let was = with_nt(|p| {
        let had = p.suspended.contains(&tid);
        p.suspended.retain(|t| *t != tid);
        had
    })
    .unwrap_or(false);
    if arg(f, 1) != 0 {
        write_u32(arg(f, 1), was as u32);
    }
    0
}

/// The TEB of a thread of this program.
pub fn teb_of(tid: u64) -> u64 {
    with_nt(|p| p.tebs.get(&tid).copied()).flatten().unwrap_or(0)
}

/// Is this the program's last running thread?
pub fn last_thread() -> bool {
    let me = sched::current_id();
    with_nt(|p| p.tebs.keys().all(|&t| t == me || crate::user::threads::exit_code_of(t).is_some())).unwrap_or(true)
}

/// A thread ended: forget it (its TEB and stack stay until the program ends).
pub fn thread_ended(tid: u64) {
    super::forget_where(tid);
    with_nt(|p| p.tebs.remove(&tid));
}
