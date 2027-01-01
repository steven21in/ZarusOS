//! Threads and synchronisation for Windows programs: CreateThread, ExitThread,
//! events, mutexes, semaphores, WaitForSingle/MultipleObjects, critical sections,
//! slim reader/writer locks, condition variables and TlsAlloc slots.
//!
//! Each app thread is a kernel thread running in the app's address space with its
//! own stack and thread block (TEB). Waits poll every millisecond for now; all lock
//! state changes happen under the process lock, so they are atomic between threads.

use super::win32::{Func, arg, fail, set_last_error};
use super::{Frame, Process, TEB_SIZE, TEBS, MAX_THREADS, current_teb, with_process};
use crate::memory::paging;
use crate::{sched, time};
use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use spin::Mutex;
use x86_64::instructions::interrupts;

pub enum Object {
    Event { manual: bool, signaled: bool },
    Mutex { owner: u64, count: u32 },
    Semaphore { count: i64, max: i64 },
    Thread { tid: u64 },
}

/// Exit codes of ended app threads (for waits and GetExitCodeThread).
static THREAD_DONE: Mutex<BTreeMap<u64, u32>> = Mutex::new(BTreeMap::new());
/// Threads created with CREATE_SUSPENDED that haven't been resumed yet.
static SUSPENDED: Mutex<Vec<u64>> = Mutex::new(Vec::new());

const WAIT_TIMEOUT: u64 = 0x102;
const WAIT_FAILED: u64 = 0xFFFF_FFFF;
const STILL_ACTIVE: u32 = 259;
const INFINITE: u32 = 0xFFFF_FFFF;
const ERROR_INVALID_HANDLE: u32 = 6;

pub fn thread_ended(tid: u64, code: u32) {
    interrupts::without_interrupts(|| {
        let mut d = THREAD_DONE.lock();
        if d.len() > 4096 {
            d.clear(); // nobody is going to wait for that many
        }
        d.insert(tid, code);
    });
    crate::nt::waits::signal(crate::nt::waits::thread_key(tid));
}

/// How an ended app thread ended (None: still running, or long forgotten).
pub fn exit_code_of(tid: u64) -> Option<u32> {
    interrupts::without_interrupts(|| THREAD_DONE.lock().get(&tid).copied())
}

fn new_handle(p: &mut Process, o: Object) -> u64 {
    let h = p.next_handle;
    p.next_handle += 4;
    p.objects.insert(h, o);
    h
}

/// Raw access to app memory while holding the process lock (write_user would take
/// the lock again). Checks the range first.
fn mem<'a>(p: &Process, addr: u64, len: u64) -> Option<&'a mut [u8]> {
    if !paging::user_range_ok(p.pml4, addr, len, true) {
        return None;
    }
    // SAFETY: checked: mapped, writable, in the loaded address space.
    Some(unsafe { core::slice::from_raw_parts_mut(addr as *mut u8, len as usize) })
}

fn get64(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap())
}

fn put64(b: &mut [u8], o: usize, v: u64) {
    b[o..o + 8].copy_from_slice(&v.to_le_bytes());
}

/// Poll `try_once` (under the process lock) every millisecond until it gives a result
/// or `ms` passes (INFINITE = forever). Ends the thread if its process is ended.
fn wait_until(ms: u32, mut try_once: impl FnMut(&mut Process) -> Option<u64>) -> Option<u64> {
    let deadline = if ms == INFINITE { u64::MAX } else { time::deadline(ms as u64) };
    let mut rounds = 0u32;
    loop {
        if let Some(r) = with_process(&mut try_once).flatten() {
            return Some(r);
        }
        if time::rdtsc() >= deadline {
            return None;
        }
        super::end_if_killed();
        // Locks are usually held briefly: give way to other threads a few times
        // before sleeping a whole millisecond. Not many times: every yield goes
        // through the scheduler's shared run queue, and a crowd of threads yielding
        // in a loop starves everything else (seen in QEMU while the desktop was busy).
        rounds += 1;
        if rounds < 8 {
            sched::yield_now();
        } else if !crate::resting::doze(1) {
            sched::sleep_ms(1);
        }
    }
}

// ---- Threads ---------------------------------------------------------------------

/// CreateThread(attributes, stack size, start, parameter, flags, *thread id).
fn create_thread(f: &mut Frame) -> u64 {
    let (stack_size, start, param, flags, tid_out) = (arg(f, 1), arg(f, 2), arg(f, 3), arg(f, 4) as u32, arg(f, 5));
    let stack_size = if stack_size == 0 { 1 << 20 } else { stack_size.next_multiple_of(4096).clamp(64 << 10, 64 << 20) };
    // Stack (from the VirtualAlloc area) and thread block.
    let setup = with_process(|p| {
        if p.next_teb >= MAX_THREADS {
            return None;
        }
        let stack = p.valloc_next;
        if stack + stack_size > super::VALLOC_LIMIT {
            return None;
        }
        p.valloc_next = (stack + stack_size + 0x1_0000).next_multiple_of(0x1_0000); // + guard gap
        paging::map_user(p.pml4, stack, stack_size, true, false).ok()?;
        let teb = TEBS + p.next_teb * TEB_SIZE;
        p.next_teb += 1;
        paging::map_user(p.pml4, teb, TEB_SIZE, true, false).ok()?;
        Some((p.pml4, stack, teb, p.tls_template, p.pid))
    })
    .flatten();
    let Some((pml4, stack, teb, tls, pid)) = setup else { return fail(8) }; // ERROR_NOT_ENOUGH_MEMORY
    let top = stack + stack_size;
    let w = |addr: u64, v: u64| unsafe { (addr as *mut u64).write(v) };
    w(teb + 0x08, top);
    w(teb + 0x10, stack);
    w(teb + 0x30, teb);
    w(teb + 0x40, pid);
    w(teb + 0x60, super::PEB);
    // Static TLS: a copy of the template for this thread.
    if let Some((tstart, tlen, zero)) = tls {
        let block = super::win32::heap_alloc_bytes(16 + tlen + zero);
        if block != 0 {
            unsafe { core::ptr::copy_nonoverlapping(tstart as *const u8, (block + 16) as *mut u8, tlen as usize) };
            w(block, block + 16);
            w(teb + 0x58, block);
        }
    }
    // Start as if called: return address = ExitThread stub.
    let rsp = top - 0x40 - 8;
    w(rsp, super::win32::THREAD_EXIT_STUB);
    let suspended = flags & 4 != 0;
    let tid = sched::spawn(move || {
        // Wait until the creator has registered us (and resumed us, if suspended).
        loop {
            let ready = interrupts::without_interrupts(|| {
                super::pml4_of_thread(sched::current_id()).is_some()
                    && !SUSPENDED.lock().contains(&sched::current_id())
            });
            if ready {
                break;
            }
            sched::sleep_ms(1);
        }
        sched::set_user_context(pml4, sched::current_stack_top(), teb);
        // SAFETY: stack, TEB and code are mapped in this address space.
        unsafe { super::enter_user(start, rsp, param) }
    });
    w(teb + 0x48, tid);
    if suspended {
        interrupts::without_interrupts(|| SUSPENDED.lock().push(tid));
    }
    super::add_thread(tid);
    if tid_out != 0 {
        super::write_u32(tid_out, tid as u32);
    }
    with_process(|p| new_handle(p, Object::Thread { tid })).unwrap_or(0)
}

fn resume_thread(f: &mut Frame) -> u64 {
    let h = arg(f, 0);
    let Some(tid) = with_process(|p| match p.objects.get(&h) {
        Some(Object::Thread { tid }) => Some(*tid),
        _ => None,
    })
    .flatten() else {
        return fail(ERROR_INVALID_HANDLE) | 0xFFFF_FFFF;
    };
    let was = interrupts::without_interrupts(|| {
        let mut s = SUSPENDED.lock();
        let had = s.contains(&tid);
        s.retain(|t| *t != tid);
        had
    });
    was as u64
}

fn exit_thread(f: &mut Frame) -> u64 {
    super::exit_thread(arg(f, 0) as u32)
}

fn get_exit_code_thread(f: &mut Frame) -> u64 {
    let (h, out) = (arg(f, 0), arg(f, 1));
    let tid = if h == u64::MAX - 1 {
        Some(sched::current_id())
    } else {
        with_process(|p| match p.objects.get(&h) {
            Some(Object::Thread { tid }) => Some(*tid),
            _ => None,
        })
        .flatten()
    };
    let Some(tid) = tid else { return fail(ERROR_INVALID_HANDLE) };
    let code = interrupts::without_interrupts(|| THREAD_DONE.lock().get(&tid).copied()).unwrap_or(STILL_ACTIVE);
    super::write_u32(out, code);
    1
}

fn switch_to_thread(_: &mut Frame) -> u64 {
    sched::yield_now();
    1
}

// ---- Events, mutexes, semaphores, waits -------------------------------------------------

fn create_event(f: &mut Frame) -> u64 {
    let (manual, initial) = (arg(f, 1) as u32 != 0, arg(f, 2) as u32 != 0);
    with_process(|p| new_handle(p, Object::Event { manual, signaled: initial })).unwrap_or(0)
}

/// CreateEventExA/W(attributes, name, flags, access): flags 1 = manual, 2 = signaled.
fn create_event_ex(f: &mut Frame) -> u64 {
    let flags = arg(f, 2) as u32;
    with_process(|p| new_handle(p, Object::Event { manual: flags & 1 != 0, signaled: flags & 2 != 0 })).unwrap_or(0)
}

fn set_event_state(f: &mut Frame, state: bool) -> u64 {
    let h = arg(f, 0);
    let ok = with_process(|p| match p.objects.get_mut(&h) {
        Some(Object::Event { signaled, .. }) => {
            *signaled = state;
            true
        }
        _ => false,
    });
    if ok == Some(true) { 1 } else { fail(ERROR_INVALID_HANDLE) }
}

fn set_event(f: &mut Frame) -> u64 {
    set_event_state(f, true)
}

fn reset_event(f: &mut Frame) -> u64 {
    set_event_state(f, false)
}

fn create_mutex(f: &mut Frame) -> u64 {
    let owned = arg(f, 1) as u32 != 0;
    let tid = sched::current_id();
    with_process(|p| new_handle(p, Object::Mutex { owner: if owned { tid } else { 0 }, count: owned as u32 })).unwrap_or(0)
}

fn release_mutex(f: &mut Frame) -> u64 {
    let h = arg(f, 0);
    let tid = sched::current_id();
    let ok = with_process(|p| match p.objects.get_mut(&h) {
        Some(Object::Mutex { owner, count }) if *owner == tid => {
            *count -= 1;
            if *count == 0 {
                *owner = 0;
            }
            true
        }
        _ => false,
    });
    if ok == Some(true) { 1 } else { fail(288) } // ERROR_NOT_OWNER
}

fn create_semaphore(f: &mut Frame) -> u64 {
    let (initial, max) = (arg(f, 1) as i32 as i64, arg(f, 2) as i32 as i64);
    if max <= 0 || initial < 0 || initial > max {
        return fail(87);
    }
    with_process(|p| new_handle(p, Object::Semaphore { count: initial, max })).unwrap_or(0)
}

fn release_semaphore(f: &mut Frame) -> u64 {
    let (h, n, prev) = (arg(f, 0), arg(f, 1) as i32 as i64, arg(f, 2));
    let r = with_process(|p| match p.objects.get_mut(&h) {
        Some(Object::Semaphore { count, max }) if n > 0 && *count + n <= *max => {
            let old = *count;
            *count += n;
            Some(old)
        }
        _ => None,
    })
    .flatten();
    match r {
        Some(old) => {
            if prev != 0 {
                super::write_u32(prev, old as u32);
            }
            1
        }
        None => fail(298), // ERROR_TOO_MANY_POSTS
    }
}

/// Is object `h` signaled for thread `tid`? If so, take it (auto-reset event, mutex,
/// semaphore count). None = not a waitable handle.
fn try_take(p: &mut Process, h: u64, tid: u64, take: bool) -> Option<bool> {
    match p.objects.get_mut(&h)? {
        Object::Event { manual, signaled } => {
            let s = *signaled;
            if s && take && !*manual {
                *signaled = false;
            }
            Some(s)
        }
        Object::Mutex { owner, count } => {
            let free = *owner == 0 || *owner == tid;
            if free && take {
                *owner = tid;
                *count += 1;
            }
            Some(free)
        }
        Object::Semaphore { count, .. } => {
            let s = *count > 0;
            if s && take {
                *count -= 1;
            }
            Some(s)
        }
        Object::Thread { tid: t } => {
            let t = *t;
            Some(interrupts::without_interrupts(|| THREAD_DONE.lock().contains_key(&t)))
        }
    }
}

fn wait_for(handles: &[u64], all: bool, ms: u32) -> u64 {
    let tid = sched::current_id();
    let r = wait_until(ms, |p| {
        if all {
            let mut ready = true;
            for &h in handles {
                match try_take(p, h, tid, false) {
                    None => return Some(WAIT_FAILED),
                    Some(s) => ready &= s,
                }
            }
            if !ready {
                return None;
            }
            for &h in handles {
                try_take(p, h, tid, true);
            }
            Some(0)
        } else {
            for (i, &h) in handles.iter().enumerate() {
                match try_take(p, h, tid, true) {
                    None => return Some(WAIT_FAILED),
                    Some(true) => return Some(i as u64),
                    Some(false) => {}
                }
            }
            None
        }
    });
    match r {
        Some(WAIT_FAILED) => {
            set_last_error(ERROR_INVALID_HANDLE);
            WAIT_FAILED
        }
        Some(v) => v,
        None => WAIT_TIMEOUT,
    }
}

fn wait_for_single_object(f: &mut Frame) -> u64 {
    wait_for(&[arg(f, 0)], false, arg(f, 1) as u32)
}

fn wait_for_multiple_objects(f: &mut Frame) -> u64 {
    let (n, list, all, ms) = (arg(f, 0) as u32 as u64, arg(f, 1), arg(f, 2) as u32 != 0, arg(f, 3) as u32);
    if n == 0 || n > 64 {
        return fail(87) | WAIT_FAILED;
    }
    let Some(raw) = super::read_user(list, n * 8) else { return fail(87) | WAIT_FAILED };
    let handles: Vec<u64> = raw.chunks_exact(8).map(|c| u64::from_le_bytes(c.try_into().unwrap())).collect();
    wait_for(&handles, all, ms)
}

/// CloseHandle for these objects (files are handled in win32).
pub fn close(h: u64) -> bool {
    with_process(|p| p.objects.remove(&h).is_some()).unwrap_or(false)
}

// ---- Critical sections (40 bytes in app memory) ----------------------------------------
// +8 LockCount, +12 RecursionCount, +16 OwningThread.

fn init_cs(f: &mut Frame) -> u64 {
    let cs = arg(f, 0);
    with_process(|p| {
        if let Some(b) = mem(p, cs, 40) {
            b.fill(0);
            b[8..12].copy_from_slice(&(-1i32).to_le_bytes());
        }
    });
    1
}

fn enter_cs(f: &mut Frame) -> u64 {
    let cs = arg(f, 0);
    let tid = sched::current_id();
    wait_until(INFINITE, |p| {
        let b = mem(p, cs, 40)?;
        let owner = get64(b, 16);
        let rec = u32::from_le_bytes(b[12..16].try_into().unwrap());
        if owner == 0 || owner == tid {
            put64(b, 16, tid);
            b[12..16].copy_from_slice(&(if owner == tid { rec + 1 } else { 1 }).to_le_bytes());
            return Some(0);
        }
        None
    });
    0
}

fn try_enter_cs(f: &mut Frame) -> u64 {
    let cs = arg(f, 0);
    let tid = sched::current_id();
    with_process(|p| {
        let b = mem(p, cs, 40)?;
        let owner = get64(b, 16);
        let rec = u32::from_le_bytes(b[12..16].try_into().unwrap());
        if owner == 0 || owner == tid {
            put64(b, 16, tid);
            b[12..16].copy_from_slice(&(if owner == tid { rec + 1 } else { 1 }).to_le_bytes());
            return Some(1);
        }
        Some(0)
    })
    .flatten()
    .unwrap_or(0)
}

fn leave_cs(f: &mut Frame) -> u64 {
    let cs = arg(f, 0);
    let tid = sched::current_id();
    with_process(|p| {
        let b = mem(p, cs, 40)?;
        if get64(b, 16) != tid {
            return None;
        }
        let rec = u32::from_le_bytes(b[12..16].try_into().unwrap()).saturating_sub(1);
        b[12..16].copy_from_slice(&rec.to_le_bytes());
        if rec == 0 {
            put64(b, 16, 0);
        }
        Some(())
    });
    0
}

fn nothing(_: &mut Frame) -> u64 {
    0
}

fn one(_: &mut Frame) -> u64 {
    1
}

// ---- Slim reader/writer locks (8 bytes): 0 free, thread id = exclusive owner,
// SHARED | n = n readers. -------------------------------------------------------------

const SHARED: u64 = 1 << 62;

fn srw_try(p: &mut Process, lock: u64, exclusive: bool) -> Option<bool> {
    let b = mem(p, lock, 8)?;
    let v = get64(b, 0);
    if exclusive {
        if v == 0 {
            put64(b, 0, sched::current_id());
            return Some(true);
        }
    } else if v == 0 || v & SHARED != 0 {
        put64(b, 0, SHARED | ((v & !SHARED) + 1));
        return Some(true);
    }
    Some(false)
}

fn srw_acquire(lock: u64, exclusive: bool) {
    wait_until(INFINITE, |p| srw_try(p, lock, exclusive).and_then(|ok| ok.then_some(0)));
}

fn srw_release(lock: u64) {
    with_process(|p| {
        let b = mem(p, lock, 8)?;
        let v = get64(b, 0);
        let n = if v & SHARED != 0 && (v & !SHARED) > 1 { SHARED | ((v & !SHARED) - 1) } else { 0 };
        put64(b, 0, n);
        Some(())
    });
}

fn acquire_srw_exclusive(f: &mut Frame) -> u64 {
    srw_acquire(arg(f, 0), true);
    0
}

fn acquire_srw_shared(f: &mut Frame) -> u64 {
    srw_acquire(arg(f, 0), false);
    0
}

fn release_srw(f: &mut Frame) -> u64 {
    srw_release(arg(f, 0));
    0
}

fn try_acquire_srw_exclusive(f: &mut Frame) -> u64 {
    let lock = arg(f, 0);
    with_process(|p| srw_try(p, lock, true)).flatten().unwrap_or(false) as u64
}

fn try_acquire_srw_shared(f: &mut Frame) -> u64 {
    let lock = arg(f, 0);
    with_process(|p| srw_try(p, lock, false)).flatten().unwrap_or(false) as u64
}

fn init_srw(f: &mut Frame) -> u64 {
    let lock = arg(f, 0);
    with_process(|p| mem(p, lock, 8).map(|b| b.fill(0)));
    0
}

// ---- Condition variables (8 bytes): a generation counter; waking bumps it, so every
// waiter wakes (spurious wake-ups are allowed). ------------------------------------------

fn cv_generation(cv: u64) -> Option<u64> {
    with_process(|p| mem(p, cv, 8).map(|b| get64(b, 0))).flatten()
}

fn wake_cv(f: &mut Frame) -> u64 {
    let cv = arg(f, 0);
    with_process(|p| {
        let b = mem(p, cv, 8)?;
        let g = get64(b, 0).wrapping_add(1);
        put64(b, 0, g);
        Some(())
    });
    0
}

fn sleep_cv(cv: u64, ms: u32, release: impl FnOnce(), reacquire: impl FnOnce()) -> u64 {
    let Some(start) = cv_generation(cv) else { return fail(87) };
    release();
    let woke = wait_until(ms, |p| {
        let b = mem(p, cv, 8)?;
        (get64(b, 0) != start).then_some(1)
    });
    reacquire();
    if woke.is_some() { 1 } else { fail(1460) } // ERROR_TIMEOUT
}

/// SleepConditionVariableCS(cv, critical section, ms)
fn sleep_cv_cs(f: &mut Frame) -> u64 {
    let (cv, cs, ms) = (arg(f, 0), arg(f, 1), arg(f, 2) as u32);
    let tid = sched::current_id();
    // Leave the critical section completely, remembering the recursion count.
    let rec = with_process(|p| {
        let b = mem(p, cs, 40)?;
        if get64(b, 16) != tid {
            return None;
        }
        let r = u32::from_le_bytes(b[12..16].try_into().unwrap());
        b[12..16].copy_from_slice(&0u32.to_le_bytes());
        put64(b, 16, 0);
        Some(r)
    })
    .flatten()
    .unwrap_or(1);
    sleep_cv(cv, ms, || {}, || {
        wait_until(INFINITE, |p| {
            let b = mem(p, cs, 40)?;
            if get64(b, 16) == 0 {
                put64(b, 16, tid);
                b[12..16].copy_from_slice(&rec.to_le_bytes());
                return Some(0);
            }
            None
        });
    })
}

/// SleepConditionVariableSRW(cv, lock, ms, flags): flags 1 = shared.
fn sleep_cv_srw(f: &mut Frame) -> u64 {
    let (cv, lock, ms, flags) = (arg(f, 0), arg(f, 1), arg(f, 2) as u32, arg(f, 3) as u32);
    let exclusive = flags & 1 == 0;
    sleep_cv(cv, ms, || srw_release(lock), || srw_acquire(lock, exclusive))
}

// ---- TlsAlloc slots: 64 per thread, in the TEB at +0x1480 --------------------------------

fn tls_alloc(_: &mut Frame) -> u64 {
    with_process(|p| {
        let i = (!p.tls_used).trailing_zeros() as u64;
        if i >= 64 {
            return 0xFFFF_FFFF;
        }
        p.tls_used |= 1 << i;
        i
    })
    .unwrap_or(0xFFFF_FFFF)
}

fn tls_slot(i: u64) -> Option<*mut u64> {
    (i < 64).then(|| (current_teb() + 0x1480 + i * 8) as *mut u64)
}

fn tls_get_value(f: &mut Frame) -> u64 {
    set_last_error(0);
    match tls_slot(arg(f, 0)) {
        // SAFETY: the calling thread's TEB is mapped.
        Some(s) => unsafe { s.read() },
        None => fail(87),
    }
}

fn tls_set_value(f: &mut Frame) -> u64 {
    match tls_slot(arg(f, 0)) {
        Some(s) => {
            unsafe { s.write(arg(f, 1)) };
            1
        }
        None => fail(87),
    }
}

fn tls_free(f: &mut Frame) -> u64 {
    let i = arg(f, 0);
    if i >= 64 {
        return fail(87);
    }
    with_process(|p| p.tls_used &= !(1 << i));
    1
}

pub static FUNCS: &[(&str, Func)] = &[
    ("CreateThread", create_thread),
    ("ResumeThread", resume_thread),
    ("ExitThread", exit_thread),
    ("GetExitCodeThread", get_exit_code_thread),
    ("SwitchToThread", switch_to_thread),
    ("CreateEventA", create_event),
    ("CreateEventW", create_event),
    ("CreateEventExA", create_event_ex),
    ("CreateEventExW", create_event_ex),
    ("SetEvent", set_event),
    ("ResetEvent", reset_event),
    ("CreateMutexA", create_mutex),
    ("CreateMutexW", create_mutex),
    ("ReleaseMutex", release_mutex),
    ("CreateSemaphoreA", create_semaphore),
    ("CreateSemaphoreW", create_semaphore),
    ("ReleaseSemaphore", release_semaphore),
    ("WaitForSingleObject", wait_for_single_object),
    ("WaitForSingleObjectEx", wait_for_single_object),
    ("WaitForMultipleObjects", wait_for_multiple_objects),
    ("WaitForMultipleObjectsEx", wait_for_multiple_objects),
    ("InitializeCriticalSection", init_cs),
    ("InitializeCriticalSectionAndSpinCount", init_cs),
    ("InitializeCriticalSectionEx", init_cs),
    ("EnterCriticalSection", enter_cs),
    ("TryEnterCriticalSection", try_enter_cs),
    ("LeaveCriticalSection", leave_cs),
    ("DeleteCriticalSection", nothing),
    ("InitializeSRWLock", init_srw),
    ("AcquireSRWLockExclusive", acquire_srw_exclusive),
    ("AcquireSRWLockShared", acquire_srw_shared),
    ("ReleaseSRWLockExclusive", release_srw),
    ("ReleaseSRWLockShared", release_srw),
    ("TryAcquireSRWLockExclusive", try_acquire_srw_exclusive),
    ("TryAcquireSRWLockShared", try_acquire_srw_shared),
    ("InitializeConditionVariable", init_srw),
    ("WakeConditionVariable", wake_cv),
    ("WakeAllConditionVariable", wake_cv),
    ("SleepConditionVariableCS", sleep_cv_cs),
    ("SleepConditionVariableSRW", sleep_cv_srw),
    ("TlsAlloc", tls_alloc),
    ("TlsGetValue", tls_get_value),
    ("TlsSetValue", tls_set_value),
    ("TlsFree", tls_free),
    ("FlsAlloc", tls_alloc),
    ("FlsGetValue", tls_get_value),
    ("FlsSetValue", tls_set_value),
    ("FlsFree", tls_free),
    ("SetThreadPriority", one),
    ("GetThreadPriority", nothing),
];
