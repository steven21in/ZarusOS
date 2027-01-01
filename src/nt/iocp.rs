//! I/O completion ports (CreateIoCompletionPort, GetQueuedCompletionStatus(Ex),
//! PostQueuedCompletionStatus) for NT programs.

use super::*;
use alloc::collections::VecDeque;

/// (key, value = the request's APC context / OVERLAPPED, status, information)
pub type Packet = (u64, u64, Status, u64);

static PORTS: Mutex<BTreeMap<u64, VecDeque<Packet>>> = Mutex::new(BTreeMap::new());
static NEXT: Mutex<u64> = Mutex::new(1);

/// Queue a packet on port `id`.
pub fn post(id: u64, p: Packet) {
    interrupts::without_interrupts(|| {
        if let Some(q) = PORTS.lock().get_mut(&id) {
            if q.len() < 65536 {
                q.push_back(p);
            }
        }
    });
    waits::signal(waits::port_key(id));
}

fn take(id: u64, max: usize) -> Vec<Packet> {
    interrupts::without_interrupts(|| {
        let mut m = PORTS.lock();
        let Some(q) = m.get_mut(&id) else { return Vec::new() };
        let n = q.len().min(max);
        q.drain(..n).collect()
    })
}

pub fn port_of(h: u64) -> Option<u64> {
    match object(h)? {
        Object::IoCompletion(id) => Some(id),
        _ => None,
    }
}

/// Last handle of a port closed (packets left are dropped).
pub fn close(id: u64) {
    let still = with_nt(|p| p.handles.values().any(|o| matches!(o, Object::IoCompletion(i) if *i == id))).unwrap_or(false);
    if !still {
        interrupts::without_interrupts(|| PORTS.lock().remove(&id));
    }
}

/// NtCreateIoCompletion(*h, access, attr, threads)
pub fn create(f: &mut NtFrame) -> Status {
    let id = interrupts::without_interrupts(|| {
        let mut n = NEXT.lock();
        *n += 1;
        PORTS.lock().insert(*n, VecDeque::new());
        *n
    });
    write_u64(arg(f, 0), new_handle(Object::IoCompletion(id)));
    0
}

/// NtSetIoCompletion(port, key, value, status, information)
pub fn set(f: &mut NtFrame) -> Status {
    let Some(id) = port_of(arg(f, 0)) else { return STATUS_INVALID_HANDLE };
    post(id, (arg(f, 1), arg(f, 2), arg(f, 3) as u32, arg(f, 4)));
    0
}

fn timeout_ms(ptr: u64) -> Option<u64> {
    if ptr == 0 {
        return None;
    }
    Some(super::calls::nt_timeout_ms(read_u64(ptr).unwrap_or(0) as i64))
}

/// Wait for up to `max` packets (making progress on the program's own pending
/// requests meanwhile).
fn wait(id: u64, max: usize, timeout: Option<u64>) -> Vec<Packet> {
    let start = crate::time::uptime_ms();
    let mut w = waits::Waiter::new(alloc::vec![waits::port_key(id)]);
    loop {
        super::afd::progress();
        let got = take(id, max);
        if !got.is_empty() {
            w.done();
            return got;
        }
        let gone = crate::time::uptime_ms() - start;
        if timeout.is_some_and(|t| gone >= t) {
            return got;
        }
        w.sleep(timeout.map(|t| t - gone));
        crate::user::end_if_killed();
    }
}

/// NtRemoveIoCompletion(port, *key, *value, *iosb, *timeout)
pub fn remove(f: &mut NtFrame) -> Status {
    let Some(id) = port_of(arg(f, 0)) else { return STATUS_INVALID_HANDLE };
    let got = wait(id, 1, timeout_ms(arg(f, 4)));
    let Some(&(key, value, status, info)) = got.first() else { return 0x102 }; // STATUS_TIMEOUT
    write_u64(arg(f, 1), key);
    write_u64(arg(f, 2), value);
    write_u64(arg(f, 3), status as u64);
    write_u64(arg(f, 3) + 8, info);
    0
}

/// NtRemoveIoCompletionEx(port, FILE_IO_COMPLETION_INFORMATION[], count, *removed, *timeout, alertable)
pub fn remove_ex(f: &mut NtFrame) -> Status {
    let Some(id) = port_of(arg(f, 0)) else { return STATUS_INVALID_HANDLE };
    let (out, count, removed) = (arg(f, 1), (arg(f, 2) as u32).clamp(1, 1024) as usize, arg(f, 3));
    let got = wait(id, count, timeout_ms(arg(f, 4)));
    if got.is_empty() {
        write_u32(removed, 0);
        return 0x102;
    }
    for (i, &(key, value, status, info)) in got.iter().enumerate() {
        let at = out + i as u64 * 32;
        write_u64(at, key);
        write_u64(at + 8, value);
        write_u64(at + 16, status as u64);
        write_u64(at + 24, info);
    }
    write_u32(removed, got.len() as u32);
    0
}
