//! Named pipes for NT programs (\Device\NamedPipe\NAME, \??\pipe\NAME): what
//! CreateNamedPipe, ConnectNamedPipe, CreateFile on a pipe name, ReadFile/WriteFile,
//! PeekNamedPipe, WaitNamedPipe and DisconnectNamedPipe come down to. Chrome's
//! crash handler and its IPC (Mojo) talk over them.
//!
//! Each server instance (NtCreateNamedPipeFile) is an entry in PIPES; handles hold
//! Object::Pipe { id, server }. A client open connects to an instance that is free.
//! Data written at one end queues for the other, as messages (message-type pipes
//! read one message at a time; byte-type pipes read across them). Requests that
//! can't finish at once block on handles opened for synchronous I/O, or return
//! STATUS_PENDING and are finished by progress() (run by the program's threads
//! whenever they wait), with the IO_STATUS_BLOCK, event and completion port
//! (iocp.rs) filled in as for sockets.

use super::*;
use alloc::collections::VecDeque;
use core::sync::atomic::{AtomicU64, Ordering};

const STATUS_BUFFER_OVERFLOW: Status = 0x8000_0005;
const STATUS_OBJECT_NAME_INVALID: Status = 0xC000_0033;
const STATUS_INSTANCE_NOT_AVAILABLE: Status = 0xC000_00AB;
const STATUS_PIPE_NOT_AVAILABLE: Status = 0xC000_00AC;
const STATUS_PIPE_DISCONNECTED: Status = 0xC000_00B0;
const STATUS_PIPE_CLOSING: Status = 0xC000_00B1;
const STATUS_PIPE_CONNECTED: Status = 0xC000_00B2;
const STATUS_PIPE_LISTENING: Status = 0xC000_00B3;
const STATUS_IO_TIMEOUT: Status = 0xC000_00B5;
const STATUS_PIPE_BROKEN: Status = 0xC000_014B;
const STATUS_CANCELLED: Status = 0xC000_0120;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum State {
    /// Made, or listening: a client may connect.
    Free,
    Connected,
    /// The server disconnected it: no client until it listens again.
    Disconnected,
    /// The client closed its end (the server still reads what's left).
    Closing,
}

/// One end's settings: [server, client].
#[derive(Clone, Copy, Default)]
struct End {
    open: bool,
    /// Opened for synchronous I/O (calls wait instead of returning STATUS_PENDING).
    sync: bool,
    /// Reads whole messages (FILE_PIPE_MESSAGE_MODE).
    message_read: bool,
    /// Completion port and key, and "skip the port when a call finishes at once".
    comp: Option<(u64, u64)>,
    skip: bool,
    /// How many programs hold a handle to this end (a child can inherit one).
    refs: u32,
}

struct Pipe {
    name: String,
    /// The program that made it, if that has a lock (lock.rs): nobody else may connect.
    /// (Chromium's helpers make both ends of a pipe, then pass one on.)
    only: Option<u64>,
    message_type: bool,
    max_instances: u32,
    in_quota: u32,
    out_quota: u32,
    state: State,
    /// A client connected before the server asked to listen (ConnectNamedPipe then
    /// says "already connected").
    early: bool,
    ends: [End; 2],
    /// Data waiting to be read by [server, client].
    queue: [VecDeque<Vec<u8>>; 2],
}

static PIPES: Mutex<BTreeMap<u64, Pipe>> = Mutex::new(BTreeMap::new());
static NEXT: Mutex<u64> = Mutex::new(1);

fn with_pipes<R>(f: impl FnOnce(&mut BTreeMap<u64, Pipe>) -> R) -> R {
    interrupts::without_interrupts(|| f(&mut PIPES.lock()))
}

fn end_ix(server: bool) -> usize {
    if server { 0 } else { 1 }
}

/// Counts changes to any pipe (see progress).
static CHANGES: AtomicU64 = AtomicU64::new(0);

/// Something happened to pipe `id`: wake who waits for it, and move on the requests
/// waiting on it (in whichever program made them).
fn changed(id: u64) {
    CHANGES.fetch_add(1, Ordering::SeqCst);
    waits::signal(waits::pipe_key(id));
    let mut who: Vec<(u64, bool)> = interrupts::without_interrupts(|| PENDING.lock().iter().filter(|p| p.id == id).map(|p| (p.pid, p.server)).collect());
    who.dedup();
    for (pid, server) in who {
        look(pid, id, server);
    }
}

/// The pipes of each program whose requests may go on now (program, pipe): `progress`
/// tries only those. Trying all of them at each wait of each thread was much of what
/// the browser's processes did.
static LOOK: Mutex<Vec<(u64, u64)>> = Mutex::new(Vec::new());

/// Program `pid`'s requests on its end of pipe `id` may go on: wake one of its threads,
/// best the one that waits for the port they report to.
fn look(pid: u64, id: u64, server: bool) {
    interrupts::without_interrupts(|| {
        let mut l = LOOK.lock();
        if !l.contains(&(pid, id)) {
            l.push((pid, id));
        }
    });
    let port = with_pipes(|m| m.get(&id).and_then(|p| p.ends[end_ix(server)].comp)).map(|c| c.0);
    waits::poke_port(pid, port);
}

/// The pipe name of an NT path ("\??\pipe\x", "\Device\NamedPipe\x"), lower case;
/// Some("") for the pipe folder itself.
pub fn pipe_name(nt: &str) -> Option<String> {
    let l = nt.replace('/', "\\").to_ascii_lowercase();
    for pre in ["\\??\\pipe\\", "\\device\\namedpipe\\", "\\\\.\\pipe\\", "\\global??\\pipe\\"] {
        if let Some(rest) = l.strip_prefix(pre) {
            return Some(String::from(rest));
        }
    }
    if l == "\\??\\pipe" || l == "\\device\\namedpipe" {
        return Some(String::new());
    }
    None
}

// ---- Making and opening -------------------------------------------------------------------

/// NtCreateNamedPipeFile(*handle, access, attr, *iosb, share, disposition, options,
/// type, read mode, completion mode, max instances, in quota, out quota, *timeout)
pub fn create(f: &mut NtFrame) -> Status {
    let (out, attr, io, disposition, options) = (arg(f, 0), arg(f, 2), arg(f, 3), arg(f, 5) as u32, arg(f, 6) as u32);
    let (ptype, rmode, maxi, inq, outq) = (arg(f, 7) as u32, arg(f, 8) as u32, arg(f, 10) as u32, arg(f, 11) as u32, arg(f, 12) as u32);
    let Some(nt) = files::object_name(attr) else { return STATUS_INVALID_PARAMETER };
    let Some(name) = pipe_name(&nt).filter(|n| !n.is_empty()) else { return STATUS_OBJECT_NAME_INVALID };
    let me = crate::user::current_pid();
    let only = (super::lock::mine() != super::lock::Lock::None).then_some(me);
    // (chrome.sync: both ends in the program itself, one then handed on. Sound needs them.)
    if only.is_some() && !["local\\", "chrome.sync."].iter().any(|p| name.starts_with(p)) {
        super::lock::refused("a named pipe");
        return STATUS_ACCESS_DENIED;
    }
    let r = with_pipes(|m| {
        let same: Vec<&Pipe> = m.values().filter(|p| p.name == name).collect();
        if let Some(first) = same.first() {
            if first.only != only {
                return Err(STATUS_ACCESS_DENIED);
            }
            if disposition == 2 {
                return Err(STATUS_ACCESS_DENIED); // FILE_CREATE: FILE_FLAG_FIRST_PIPE_INSTANCE
            }
            if first.max_instances != 0xFFFF_FFFF && same.len() as u32 >= first.max_instances {
                return Err(STATUS_INSTANCE_NOT_AVAILABLE);
            }
        } else if disposition == 1 {
            return Err(STATUS_OBJECT_NAME_NOT_FOUND); // FILE_OPEN: an instance must exist
        }
        let id = {
            let mut n = NEXT.lock();
            *n += 1;
            *n
        };
        let server = End { open: true, sync: options & 0x30 != 0, message_read: rmode & 1 != 0, comp: None, skip: false, refs: 1 };
        m.insert(id, Pipe {
            name: name.clone(),
            only,
            message_type: ptype & 1 != 0,
            max_instances: maxi,
            in_quota: inq,
            out_quota: outq,
            state: State::Free,
            early: false,
            ends: [server, End::default()],
            queue: [VecDeque::new(), VecDeque::new()],
        });
        Ok(id)
    });
    match r {
        Ok(id) => {
            write_u64(out, new_handle(Object::Pipe { id, server: true }));
            files::iosb(io, 0, 2); // FILE_CREATED
            if files::trace() || super::process::debug_has("lzpipe") {
                crate::cprint!(crate::framebuffer::colors::DIM, "  [nt] pipe {name} made ({id}) by {}\n", crate::user::current_pid());
            }
            0
        }
        Err(s) => s,
    }
}

/// A client's NtCreateFile/NtOpenFile on a pipe name (or the pipe folder).
/// Pipe connections and disconnections, when tracing (`wine -t`).
fn tlog(what: &str, id: u64) {
    if files::trace() || super::process::debug_has("lzpipe") {
        crate::cprint!(crate::framebuffer::colors::DIM, "  [pipe] {} {what} {id}\n", crate::user::current_pid());
    }
}

pub fn open(name: &str, options: u32) -> Result<Object, Status> {
    let me = crate::user::current_pid();
    let locked = super::lock::mine() != super::lock::Lock::None;
    if with_pipes(|m| m.values().any(|p| p.name == name && p.only != locked.then_some(me))) || (locked && name.is_empty()) {
        if locked {
            super::lock::refused("another program's pipe");
        }
        return Err(STATUS_ACCESS_DENIED);
    }
    if name.is_empty() {
        return Ok(Object::Directory(String::from("\\Device\\NamedPipe")));
    }
    let r = with_pipes(|m| {
        let mut any = false;
        for (id, p) in m.iter_mut() {
            if p.name != name {
                continue;
            }
            any = true;
            if p.state == State::Free && !p.ends[1].open && p.ends[0].open {
                p.state = State::Connected;
                p.early = true;
                p.ends[1] = End { open: true, sync: options & 0x30 != 0, message_read: false, comp: None, skip: false, refs: 1 };
                tlog("client connected to", *id);
                return Ok(Object::Pipe { id: *id, server: false });
            }
        }
        if files::trace() {
            let states: Vec<_> = m.values().filter(|p| p.name == name).map(|p| (p.state as u8, p.ends[0].open, p.ends[1].open)).collect();
            crate::cprint!(crate::framebuffer::colors::DIM, "  [pipe] {} open {name} failed: {states:?}\n", crate::user::current_pid());
        }
        Err(if any { STATUS_PIPE_NOT_AVAILABLE } else { STATUS_OBJECT_NAME_NOT_FOUND })
    });
    if let Ok(Object::Pipe { id, .. }) = r {
        changed(id);
    }
    r
}

/// A handle to one end was closed.
pub fn close(id: u64, server: bool) {
    close_in(crate::user::current_pid(), id, server);
}

/// A handle to one end was closed in program `pid`.
pub fn close_in(pid: u64, id: u64, server: bool) {
    // Another handle of this program to the same end keeps it open.
    let still = with_nt_of(pid, |p| p.handles.values().any(|o| matches!(o, Object::Pipe { id: i, server: s } if *i == id && *s == server))).unwrap_or(false);
    if !still {
        release(id, server);
    }
}

/// Another program got a handle to this end (inherited, or duplicated into it).
pub fn add_ref(id: u64, server: bool) {
    with_pipes(|m| {
        if let Some(p) = m.get_mut(&id) {
            p.ends[end_ix(server)].refs += 1;
        }
    });
}

/// A program let go of its last handle to this end (closed it, or ended).
pub fn release(id: u64, server: bool) {
    with_pipes(|m| {
        let Some(p) = m.get_mut(&id) else { return };
        let e = &mut p.ends[end_ix(server)];
        e.refs = e.refs.saturating_sub(1);
        if e.refs > 0 {
            return;
        }
        tlog(if server { "server end closed" } else { "client end closed" }, id);
        p.ends[end_ix(server)].open = false;
        if server {
            m.remove(&id);
        } else {
            if p.state == State::Connected {
                p.state = State::Closing;
            }
            p.queue[1].clear();
        }
    });
    changed(id);
}

// ---- Reading and writing ------------------------------------------------------------------

/// What one read takes: up to `len` bytes; (status, bytes).
fn take(p: &mut Pipe, me: usize, len: usize) -> Option<(Status, Vec<u8>)> {
    let q = &mut p.queue[me];
    if q.is_empty() {
        return None;
    }
    if p.message_type && p.ends[me].message_read {
        let m = q.front_mut().unwrap();
        if m.len() > len {
            let part: Vec<u8> = m.drain(..len).collect();
            return Some((STATUS_BUFFER_OVERFLOW, part));
        }
        return Some((0, q.pop_front().unwrap()));
    }
    let mut out = Vec::new();
    while out.len() < len {
        let Some(m) = q.front_mut() else { break };
        let n = (len - out.len()).min(m.len());
        out.extend(m.drain(..n));
        if m.is_empty() {
            q.pop_front();
        }
    }
    Some((0, out))
}

/// One try at a read: Some(result) when it is done (data, or the pipe gone).
fn try_read(id: u64, server: bool, len: usize) -> Option<(Status, Vec<u8>)> {
    with_pipes(|m| {
        let Some(p) = m.get_mut(&id) else { return Some((STATUS_PIPE_BROKEN, Vec::new())) };
        let me = end_ix(server);
        if let Some(r) = take(p, me, len) {
            return Some(r);
        }
        match (p.state, server) {
            (State::Connected, _) => None,
            (State::Free, true) => Some((STATUS_PIPE_LISTENING, Vec::new())),
            (State::Closing, true) => Some((STATUS_PIPE_BROKEN, Vec::new())),
            (State::Disconnected, _) => Some((STATUS_PIPE_DISCONNECTED, Vec::new())),
            (st, _) => {
                tlog(&alloc::format!("read finds {st:?}, server end open {}", p.ends[0].open), id);
                Some((STATUS_PIPE_BROKEN, Vec::new()))
            }
        }
    })
}

fn sync_of(id: u64, server: bool) -> bool {
    with_pipes(|m| m.get(&id).is_some_and(|p| p.ends[end_ix(server)].sync))
}

/// NtReadFile on a pipe end.
pub fn read(id: u64, server: bool, a: &afd::Async, buf: u64, len: u64) -> Status {
    let len = len.min(64 << 20) as usize;
    let before = CHANGES.load(Ordering::SeqCst);
    if let Some((s, data)) = try_read(id, server, len) {
        return done_read(id, server, a, buf, s, &data, true);
    }
    if sync_of(id, server) {
        let mut w = waits::Waiter::new(alloc::vec![waits::pipe_key(id)]);
        loop {
            afd::progress();
            if let Some((s, data)) = try_read(id, server, len) {
                w.done();
                return done_read(id, server, a, buf, s, &data, true);
            }
            w.sleep(None);
            crate::user::end_if_killed();
        }
    }
    add_pending(Pending { pid: crate::user::current_pid(), id, server, a: *a, op: Op::Read { buf, len } }, before);
    STATUS_PENDING
}

fn done_read(id: u64, server: bool, a: &afd::Async, buf: u64, s: Status, data: &[u8], at_once: bool) -> Status {
    tlog(&alloc::format!("read {} -> {s:#x}", data.len()), id);
    if !data.is_empty() && !crate::user::write_user(buf, data) {
        finished(id, server, a, STATUS_ACCESS_VIOLATION, 0, at_once);
        return STATUS_ACCESS_VIOLATION;
    }
    finished(id, server, a, s, data.len() as u64, at_once);
    s
}

/// NtWriteFile on a pipe end: queued for the other end at once.
pub fn write(id: u64, server: bool, a: &afd::Async, buf: u64, len: u64) -> Status {
    let Some(data) = crate::user::read_user(buf, len.min(64 << 20)) else { return STATUS_ACCESS_VIOLATION };
    let n = data.len() as u64;
    let s = send(id, server, data);
    tlog(&alloc::format!("write {n} -> {s:#x}"), id);
    finished(id, server, a, s, if s == 0 { n } else { 0 }, true);
    s
}

/// Queue `data` for the other end.
fn send(id: u64, server: bool, data: Vec<u8>) -> Status {
    let s = with_pipes(|m| {
        let Some(p) = m.get_mut(&id) else { return STATUS_PIPE_BROKEN };
        match p.state {
            State::Connected => {}
            State::Free if server => return STATUS_PIPE_LISTENING,
            State::Closing if server => return STATUS_PIPE_CLOSING,
            _ => return STATUS_PIPE_DISCONNECTED,
        }
        if !server && !p.ends[0].open {
            return STATUS_PIPE_CLOSING;
        }
        let other = end_ix(!server);
        if !data.is_empty() || p.message_type {
            p.queue[other].push_back(data);
        }
        0
    });
    if s == 0 {
        changed(id);
    }
    s
}

/// NtFlushBuffersFile on a pipe end (FlushFileBuffers): wait until the other end has
/// read everything this end wrote (servers flush before DisconnectNamedPipe, which
/// throws unread data away).
pub fn flush(id: u64, server: bool) -> Status {
    let other = end_ix(!server);
    loop {
        let left = with_pipes(|m| match m.get(&id) {
            None => Some(STATUS_PIPE_BROKEN),
            Some(p) if p.queue[other].is_empty() => Some(0),
            Some(p) if p.state != State::Connected || !p.ends[other].open => Some(STATUS_PIPE_BROKEN),
            Some(_) => None,
        });
        if let Some(s) = left {
            tlog(&alloc::format!("flush {s:#x}"), id);
            return s;
        }
        super::wait_tick();
        afd::progress();
        crate::user::end_if_killed();
    }
}

/// FSCTL_PIPE_TRANSCEIVE (TransactNamedPipe): send one message, then read the reply.
fn transceive(id: u64, server: bool, a: &afd::Async, inb: u64, inlen: u64, outb: u64, outlen: u64) -> Status {
    let Some(data) = crate::user::read_user(inb, inlen.min(64 << 20)) else { return STATUS_ACCESS_VIOLATION };
    let s = send(id, server, data);
    if s != 0 {
        tlog(&alloc::format!("transact send failed {s:#x}"), id);
        finished(id, server, a, s, 0, true);
        return s;
    }
    let r = read(id, server, a, outb, outlen);
    tlog(&alloc::format!("transact read {r:#x}"), id);
    r
}

// ---- Control requests (NtFsControlFile) ---------------------------------------------------

/// FSCTL_PIPE_* on a pipe end, or FSCTL_PIPE_WAIT on the pipe folder (`id` 0).
pub fn fs_control(id: u64, server: bool, a: &afd::Async, code: u32, inb: u64, inlen: u64, outb: u64, outlen: u64) -> Status {
    match code {
        0x0011_0008 => listen(id, server, a),
        0x0011_0004 => {
            tlog("disconnect", id);
            // FSCTL_PIPE_DISCONNECT. Windows throws away what the client hasn't read
            // yet; there the client's read has nearly always finished by then (it was
            // already waiting), here it polls. Give a waiting client a moment to take
            // its reply first (crashpad replies, then disconnects at once).
            if server {
                let until = crate::time::uptime_ms() + 500;
                while crate::time::uptime_ms() < until
                    && with_pipes(|m| m.get(&id).is_some_and(|p| p.state == State::Connected && p.ends[1].open && !p.queue[1].is_empty()))
                {
                    super::wait_tick();
                }
            }
            let s = with_pipes(|m| match m.get_mut(&id) {
                Some(p) if server => {
                    p.state = State::Disconnected;
                    p.early = false;
                    p.queue = [VecDeque::new(), VecDeque::new()];
                    0
                }
                Some(_) => STATUS_ILLEGAL_FUNCTION,
                None => STATUS_INVALID_HANDLE,
            });
            changed(id);
            files::iosb(a.iosb, s, 0);
            s
        }
        0x0011_400C => peek(id, server, a, outb, outlen),
        0x0011_0018 => wait_for(a, inb, inlen),
        0x0011_C017 => transceive(id, server, a, inb, inlen, outb, outlen),
        _ => {
            let _ = (inb, inlen);
            STATUS_NOT_SUPPORTED
        }
    }
}

const STATUS_ILLEGAL_FUNCTION: Status = 0xC000_00AF;

/// FSCTL_PIPE_LISTEN (ConnectNamedPipe).
fn listen(id: u64, server: bool, a: &afd::Async) -> Status {
    if !server {
        return STATUS_ILLEGAL_FUNCTION;
    }
    tlog("listen", id);
    let before = CHANGES.load(Ordering::SeqCst);
    let now = with_pipes(|m| {
        let p = m.get_mut(&id)?;
        Some(match p.state {
            State::Connected if p.early => {
                p.early = false;
                Some(STATUS_PIPE_CONNECTED)
            }
            State::Connected => Some(STATUS_PIPE_CONNECTED),
            State::Closing => Some(STATUS_PIPE_CLOSING),
            State::Disconnected | State::Free => {
                p.state = State::Free;
                None
            }
        })
    });
    let Some(now) = now else { return STATUS_INVALID_HANDLE };
    if let Some(s) = now {
        files::iosb(a.iosb, s, 0);
        super::signal_event(a.event);
        return s;
    }
    if sync_of(id, server) {
        let mut w = waits::Waiter::new(alloc::vec![waits::pipe_key(id)]);
        loop {
            afd::progress();
            if let Some(s) = listen_result(id) {
                w.done();
                finished(id, server, a, s, 0, true);
                return s;
            }
            w.sleep(None);
            crate::user::end_if_killed();
        }
    }
    add_pending(Pending { pid: crate::user::current_pid(), id, server, a: *a, op: Op::Listen }, before);
    STATUS_PENDING
}

fn listen_result(id: u64) -> Option<Status> {
    with_pipes(|m| match m.get_mut(&id) {
        None => Some(STATUS_PIPE_BROKEN),
        Some(p) if p.state == State::Connected => {
            p.early = false;
            Some(0)
        }
        Some(p) if p.state == State::Closing => Some(0),
        Some(_) => None,
    })
}

/// FSCTL_PIPE_PEEK: FILE_PIPE_PEEK_BUFFER {state, available, messages, message length, data}.
fn peek(id: u64, server: bool, a: &afd::Async, outb: u64, outlen: u64) -> Status {
    if outlen < 16 {
        return STATUS_INFO_LENGTH_MISMATCH;
    }
    let r = with_pipes(|m| {
        let p = m.get(&id)?;
        let q = &p.queue[end_ix(server)];
        let avail: usize = q.iter().map(|m| m.len()).sum();
        let state: u32 = match p.state {
            State::Free => 2,
            State::Connected => 3,
            State::Closing => 4,
            State::Disconnected => 1,
        };
        let first = q.front().map_or(0, |m| m.len());
        let want = if p.message_type { first } else { avail };
        let data: Vec<u8> = q.iter().flat_map(|m| m.iter().copied()).take(want.min((outlen - 16) as usize)).collect();
        Some((state, avail, q.len(), if p.message_type { first } else { 0 }, want, data))
    });
    let Some((state, avail, msgs, mlen, want, data)) = r else { return STATUS_INVALID_HANDLE };
    let mut b = Vec::with_capacity(16 + data.len());
    for v in [state, avail as u32, msgs as u32, mlen as u32] {
        b.extend_from_slice(&v.to_le_bytes());
    }
    b.extend_from_slice(&data);
    if !crate::user::write_user(outb, &b) {
        return STATUS_ACCESS_VIOLATION;
    }
    let s = if data.len() < want { STATUS_BUFFER_OVERFLOW } else { 0 };
    files::iosb(a.iosb, s, b.len() as u64);
    super::signal_event(a.event);
    s
}

/// FSCTL_PIPE_WAIT (WaitNamedPipe): FILE_PIPE_WAIT_FOR_BUFFER {timeout, name length,
/// timeout given, name}.
fn wait_for(a: &afd::Async, inb: u64, inlen: u64) -> Status {
    let Some(b) = crate::user::read_user(inb, inlen.min(4096)) else { return STATUS_ACCESS_VIOLATION };
    if b.len() < 14 {
        return STATUS_INVALID_PARAMETER;
    }
    let timeout = i64::from_le_bytes(b[0..8].try_into().unwrap());
    let nlen = u32::from_le_bytes(b[8..12].try_into().unwrap()) as usize;
    let given = b[12] != 0;
    let units: Vec<u16> = b.get(14..14 + nlen).unwrap_or(&[]).chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
    let name: String = char::decode_utf16(units).map(|c| c.unwrap_or('?')).collect::<String>().to_ascii_lowercase();
    // Default wait (no timeout given) as Windows: 50 ms; negative = relative 100 ns units.
    let ms = if !given { 50 } else if timeout < 0 { ((-timeout) as u64 / 10_000).min(3_600_000) } else { 3_600_000 };
    let start = crate::time::uptime_ms();
    loop {
        let (any, free) = with_pipes(|m| {
            let same = m.values().filter(|p| p.name == name);
            let mut any = false;
            let mut free = false;
            for p in same {
                any = true;
                free |= p.state == State::Free && p.ends[0].open && !p.ends[1].open;
            }
            (any, free)
        });
        let s = if free {
            Some(0)
        } else if !any {
            Some(STATUS_OBJECT_NAME_NOT_FOUND)
        } else if crate::time::uptime_ms() - start >= ms {
            Some(STATUS_IO_TIMEOUT)
        } else {
            None
        };
        if let Some(s) = s {
            files::iosb(a.iosb, s, 0);
            return s;
        }
        super::wait_tick();
        afd::progress();
        crate::user::end_if_killed();
    }
}

// ---- Information --------------------------------------------------------------------------

/// NtQueryInformationFile on a pipe end: FilePipeInformation (23),
/// FilePipeLocalInformation (24), FileStandardInformation (5); None = not ours.
pub fn query(id: u64, server: bool, class: u32) -> Option<Result<Vec<u8>, Status>> {
    let r = with_pipes(|m| {
        let p = m.get(&id)?;
        let e = p.ends[end_ix(server)];
        let instances = m.values().filter(|q| q.name == p.name).count() as u32;
        let avail: usize = p.queue[end_ix(server)].iter().map(|m| m.len()).sum();
        let state: u32 = match p.state {
            State::Free => 2,
            State::Connected => 3,
            State::Closing => 4,
            State::Disconnected => 1,
        };
        Some(match class {
            23 => {
                let mut b = Vec::new();
                b.extend_from_slice(&(e.message_read as u32).to_le_bytes());
                b.extend_from_slice(&0u32.to_le_bytes()); // FILE_PIPE_QUEUE_OPERATION
                Ok(b)
            }
            24 => {
                let mut b = Vec::new();
                for v in [p.message_type as u32, 2 /* full duplex */, p.max_instances, instances, p.in_quota, avail as u32, p.out_quota, p.out_quota, state, (!server) as u32] {
                    b.extend_from_slice(&v.to_le_bytes());
                }
                Ok(b)
            }
            // FileNameInformation: the pipe's name under \Device\NamedPipe.
            9 => {
                let name = super::utf16(&alloc::format!("\\{}", p.name));
                let mut b = (name.len() as u32).to_le_bytes().to_vec();
                b.extend_from_slice(&name);
                Ok(b)
            }
            5 => {
                let mut b = alloc::vec![0u8; 0x18];
                b[0..8].copy_from_slice(&((p.in_quota + p.out_quota) as u64).to_le_bytes());
                b[8..16].copy_from_slice(&(avail as u64).to_le_bytes());
                b[16..20].copy_from_slice(&1u32.to_le_bytes());
                Ok(b)
            }
            _ => return None,
        })
    });
    match r {
        None => {
            if with_pipes(|m| m.contains_key(&id)) {
                None
            } else {
                Some(Err(STATUS_PIPE_BROKEN))
            }
        }
        r => r,
    }
}

/// NtSetInformationFile on a pipe end: FilePipeInformation (23), completion port (30),
/// skip-on-success (41). None = not one of these (succeed quietly).
pub fn set(id: u64, server: bool, class: u32, buf: u64) -> Option<Status> {
    let v = read_u64(buf).unwrap_or(0);
    let port = if class == 30 { iocp::port_of(v) } else { None };
    let key = if class == 30 { read_u64(buf + 8).unwrap_or(0) } else { 0 };
    with_pipes(|m| {
        let p = m.get_mut(&id)?;
        let e = &mut p.ends[end_ix(server)];
        Some(match class {
            23 => {
                let mode = v as u32;
                if mode & 1 != 0 && !p.message_type {
                    return Some(STATUS_INVALID_PARAMETER);
                }
                e.message_read = mode & 1 != 0;
                0
            }
            30 => match port {
                Some(port) => {
                    e.comp = Some((port, key));
                    0
                }
                None => STATUS_INVALID_PARAMETER,
            },
            41 => {
                e.skip = v & 1 != 0;
                0
            }
            _ => return None,
        })
    })
}

// ---- Requests that finish later -----------------------------------------------------------

enum Op {
    Read { buf: u64, len: usize },
    Listen,
}

struct Pending {
    pid: u64,
    id: u64,
    server: bool,
    a: afd::Async,
    op: Op,
}

static PENDING: Mutex<Vec<Pending>> = Mutex::new(Vec::new());
/// Programs whose requests are out of PENDING for the moment, being tried (progress).
static TRYING: Mutex<Vec<u64>> = Mutex::new(Vec::new());

/// `before`: CHANGES when it was first tried.
fn add_pending(p: Pending, before: u64) {
    let (pid, id, server) = (p.pid, p.id, p.server);
    interrupts::without_interrupts(|| PENDING.lock().push(p));
    if CHANGES.load(Ordering::SeqCst) != before {
        look(pid, id, server); // a pipe changed in between: maybe this one
    }
}

/// A request finished: IO_STATUS_BLOCK, event, completion packet.
fn finished(id: u64, server: bool, a: &afd::Async, status: Status, info: u64, at_once: bool) {
    files::iosb(a.iosb, status, info);
    super::signal_event(a.event);
    if a.apc_ctx == 0 || (at_once && status >= 0xC000_0000) {
        return;
    }
    let comp = with_pipes(|m| m.get(&id).map(|p| (p.ends[end_ix(server)].comp, p.ends[end_ix(server)].skip)));
    if let Some((Some((port, key)), skip)) = comp {
        if !(at_once && skip) {
            iocp::post(port, (key, a.apc_ctx, status, info));
        }
    }
}

/// Cancel this program's pending requests on a pipe end (only the one with this
/// IO_STATUS_BLOCK if given). Returns how many.
pub fn cancel(id: u64, server: bool, which: Option<u64>) -> usize {
    let pid = crate::user::current_pid();
    // One that another thread is trying just now would be missed, and wait for ever.
    while interrupts::without_interrupts(|| TRYING.lock().contains(&pid)) {
        crate::sched::yield_now();
    }
    let gone: Vec<Pending> = interrupts::without_interrupts(|| {
        let mut v = PENDING.lock();
        let mut out = Vec::new();
        let mut i = 0;
        while i < v.len() {
            if v[i].pid == pid && v[i].id == id && v[i].server == server && which.is_none_or(|w| v[i].a.iosb == w) {
                out.push(v.swap_remove(i));
            } else {
                i += 1;
            }
        }
        out
    });
    for p in &gone {
        finished(p.id, p.server, &p.a, STATUS_CANCELLED, 0, false);
    }
    gone.len()
}

/// Move the current program's pending pipe requests on (run from afd::progress).
pub fn progress() {
    let pid = crate::user::current_pid();
    let mine: Vec<Pending> = interrupts::without_interrupts(|| {
        let ids: Vec<u64> = {
            let mut l = LOOK.lock();
            let ids = l.iter().filter(|e| e.0 == pid).map(|e| e.1).collect();
            l.retain(|e| e.0 != pid);
            ids
        };
        let mut out = Vec::new();
        if ids.is_empty() {
            return out;
        }
        let mut v = PENDING.lock();
        let mut i = 0;
        while i < v.len() {
            if v[i].pid == pid && ids.contains(&v[i].id) {
                out.push(v.swap_remove(i));
            } else {
                i += 1;
            }
        }
        if !out.is_empty() {
            TRYING.lock().push(pid);
        }
        out
    });
    if mine.is_empty() {
        return;
    }
    let before = CHANGES.load(Ordering::SeqCst);
    let mut keep = Vec::new();
    for p in mine {
        match p.op {
            Op::Read { buf, len } => match try_read(p.id, p.server, len) {
                Some((s, data)) => {
                    done_read(p.id, p.server, &p.a, buf, s, &data, false);
                }
                None => keep.push(p),
            },
            Op::Listen => match listen_result(p.id) {
                Some(s) => finished(p.id, p.server, &p.a, s, 0, false),
                None => keep.push(p),
            },
        }
    }
    let kept: Vec<(u64, bool)> = keep.iter().map(|p| (p.id, p.server)).collect();
    interrupts::without_interrupts(|| {
        PENDING.lock().extend(keep);
        let mut t = TRYING.lock();
        if let Some(i) = t.iter().position(|&p| p == pid) {
            t.swap_remove(i);
        }
    });
    // A pipe changed while they were out of the list, so nobody was woken for it.
    if CHANGES.load(Ordering::SeqCst) != before {
        for (id, server) in kept {
            look(pid, id, server);
        }
    }
}
