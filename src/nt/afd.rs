//! Sockets for NT programs: Wine's ws2_32 opens \Device\Afd and drives each socket
//! with the AFD requests of Wine's afd.h (IOCTL_AFD_WINE_CREATE, _CONNECT, _SENDMSG,
//! _RECVMSG, IOCTL_AFD_POLL...). We serve them on our own TCP/IP stack (inet.rs),
//! behind the same sandbox (internet permission) and firewall as our own Winsock
//! (user::sockets). IPv4 TCP and UDP; nothing listens (the firewall denies inbound).
//! Blocking requests finish before returning. Overlapped receives and ConnectEx
//! that can't finish at once return STATUS_PENDING and are finished by
//! progress(), which the program's own threads run while they wait (any wait,
//! sleep or completion-port wait): then the IO_STATUS_BLOCK is written, the
//! event set and a packet queued on the socket's completion port (iocp.rs).
//! WSAEventSelect / WSAEnumNetworkEvents work the same way.

use super::*;
use crate::inet::{self, NetError, TcpState};
use core::sync::atomic::{AtomicU64, Ordering};
use crate::{sched, time};

const STATUS_TIMEOUT: Status = 0x102;
const STATUS_BUFFER_OVERFLOW: Status = 0x8000_0005;
const STATUS_DEVICE_NOT_READY: Status = 0xC000_00A3;
const STATUS_PIPE_DISCONNECTED: Status = 0xC000_00B0;
const STATUS_IO_TIMEOUT: Status = 0xC000_00B5;
const STATUS_INVALID_CONNECTION: Status = 0xC000_0140;
const STATUS_CONNECTION_RESET: Status = 0xC000_020D;
const STATUS_CONNECTION_REFUSED: Status = 0xC000_0236;
const STATUS_CONNECTION_ACTIVE: Status = 0xC000_023B;
const STATUS_NETWORK_UNREACHABLE: Status = 0xC000_023C;
const STATUS_HOST_UNREACHABLE: Status = 0xC000_023D;
const STATUS_ADDRESS_ALREADY_ASSOCIATED: Status = 0xC000_0328;
const STATUS_SHARING_VIOLATION: Status = 0xC000_0043;

const AF_INET: u32 = 2;
const SOCK_STREAM: u32 = 1;
const SOCK_DGRAM: u32 = 2;
const MSG_PEEK: u32 = 2;

// AFD_POLL_* flags.
const POLL_READ: u32 = 0x1;
const POLL_WRITE: u32 = 0x4;
const POLL_HUP: u32 = 0x8;
const POLL_RESET: u32 = 0x10;
const POLL_CONNECT: u32 = 0x40;
const POLL_CONNECT_ERR: u32 = 0x100;

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Stream,
    Dgram,
}

#[derive(Clone)]
struct Sock {
    pid: u64,
    kind: Kind,
    protocol: u32,
    nonblocking: bool,
    recv_timeout: u32,
    send_timeout: u32,
    tcp: Option<u64>,
    udp: Option<u64>,
    peer: Option<([u8; 4], u16)>,
    connecting: bool,
    error: Status,
    shut_recv: bool,
    /// Reported once by poll (AFD_POLL_CONNECT): the connect finished.
    connect_told: bool,
    /// The completion port (port id, key) the socket's requests report to.
    comp: Option<(u64, u64)>,
    /// FILE_SKIP_COMPLETION_PORT_ON_SUCCESS: no packet for requests that finish at once.
    skip_success: bool,
    /// WSAEventSelect: (event handle, AFD_POLL_* mask).
    select: Option<(u64, u32)>,
    /// Events recorded for WSAEnumNetworkEvents, and those already signalled
    /// (signalled again only after the matching call re-enables them).
    ev_pending: u32,
    ev_reported: u32,
    ev_connect_err: Status,
}

/// Where a request reports when it finishes (NtDeviceIoControlFile's arguments).
#[derive(Clone, Copy)]
pub struct Async {
    pub handle: u64,
    pub event: u64,
    /// The OVERLAPPED (0 = no completion packet).
    pub apc_ctx: u64,
    pub iosb: u64,
}

struct RecvReq {
    addr: u64,
    alen_ptr: u64,
    peek: bool,
    parts: Vec<(u64, u64)>,
    total: u64,
}

enum Op {
    Recv(RecvReq),
    Connect { t: u64, data: Vec<u8> },
}

struct Pending {
    pid: u64,
    id: u64,
    a: Async,
    op: Op,
}

/// Overlapped requests not finished yet, of every program.
static PENDING: Mutex<Vec<Pending>> = Mutex::new(Vec::new());
/// Counts what came from the network (waits::poke_sockets).
pub static ARRIVALS: AtomicU64 = AtomicU64::new(0);
/// Socket requests are looked at when something came, and at least this often (ms).
pub const LOOK_MS: u64 = 8;
/// For each program with socket requests: ARRIVALS and the uptime (ms) when it last looked.
static LOOKED: Mutex<BTreeMap<u64, (u64, u64)>> = Mutex::new(BTreeMap::new());
const STATUS_CANCELLED: Status = 0xC000_0120;

/// Socket objects (id -> state); handles hold Object::Socket(id).
static SOCKS: Mutex<BTreeMap<u64, Option<Sock>>> = Mutex::new(BTreeMap::new());
static NEXT: Mutex<u64> = Mutex::new(1);

fn with_sock<R>(id: u64, f: impl FnOnce(&mut Sock) -> R) -> Option<R> {
    interrupts::without_interrupts(|| SOCKS.lock().get_mut(&id).and_then(|s| s.as_mut()).map(f))
}

fn sock(id: u64) -> Option<Sock> {
    with_sock(id, |s| s.clone())
}

fn app() -> String {
    crate::user::net_name()
}

fn net_status(e: NetError) -> Status {
    match e {
        NetError::WouldBlock => STATUS_DEVICE_NOT_READY,
        NetError::NoNetwork => STATUS_NETWORK_UNREACHABLE,
        NetError::Refused => STATUS_CONNECTION_REFUSED,
        NetError::Reset => STATUS_CONNECTION_RESET,
        NetError::TimedOut => STATUS_IO_TIMEOUT,
        NetError::NotConnected => STATUS_INVALID_CONNECTION,
        NetError::Closed => STATUS_PIPE_DISCONNECTED,
        NetError::NotFound => STATUS_HOST_UNREACHABLE,
        NetError::InvalidArgument => STATUS_INVALID_PARAMETER,
    }
}

/// Wait (a little each round) until `ready` gives a result or `ms` passes (0 = no
/// limit). Ends the thread if its program is being stopped.
fn wait<R>(ms: u32, mut ready: impl FnMut() -> Option<R>) -> Option<R> {
    let deadline = if ms == 0 { u64::MAX } else { time::uptime_ms() + ms as u64 };
    loop {
        if let Some(r) = ready() {
            return Some(r);
        }
        if time::uptime_ms() >= deadline {
            return None;
        }
        crate::user::end_if_killed();
        sched::sleep_ms(2);
    }
}

/// `\Device\Afd` opened: a socket not yet made (IOCTL_AFD_WINE_CREATE makes it).
pub fn open() -> Object {
    let id = interrupts::without_interrupts(|| {
        let mut n = NEXT.lock();
        *n += 1;
        SOCKS.lock().insert(*n, None);
        *n
    });
    Object::Socket(id)
}

fn release(s: &Sock) {
    if let Some(t) = s.tcp {
        crate::firewall::closed_tcp(t);
        inet::tcp_close(t);
    }
    if let Some(u) = s.udp {
        inet::udp_close(u);
    }
}

/// The last handle of a socket closed.
pub fn close(id: u64) {
    let still = with_nt(|p| p.handles.values().any(|o| matches!(o, Object::Socket(i) if *i == id))).unwrap_or(false);
    if still {
        return;
    }
    cancel(id, None);
    if let Some(Some(s)) = interrupts::without_interrupts(|| SOCKS.lock().remove(&id)) {
        release(&s);
    }
}

/// A program ended: close its sockets.
pub fn process_ended(pid: u64) {
    let gone: Vec<Sock> = interrupts::without_interrupts(|| {
        let mut m = SOCKS.lock();
        let ids: Vec<u64> = m.iter().filter(|(_, s)| s.as_ref().is_some_and(|s| s.pid == pid)).map(|(k, _)| *k).collect();
        ids.iter().filter_map(|k| m.remove(k).flatten()).collect()
    });
    interrupts::without_interrupts(|| PENDING.lock().retain(|p| p.pid != pid));
    look_again(pid);
    for s in gone {
        release(&s);
    }
}

fn read_addr(ptr: u64, len: u64) -> Result<([u8; 4], u16), Status> {
    if ptr == 0 || len < 16 {
        return Err(STATUS_INVALID_PARAMETER);
    }
    let b = crate::user::read_user(ptr, 8).ok_or(STATUS_ACCESS_VIOLATION)?;
    if u16::from_le_bytes([b[0], b[1]]) as u32 != AF_INET {
        return Err(0xC000_0207); // STATUS_INVALID_ADDRESS_COMPONENT
    }
    Ok(([b[4], b[5], b[6], b[7]], u16::from_be_bytes([b[2], b[3]])))
}

fn sockaddr(ip: [u8; 4], port: u16) -> [u8; 16] {
    let mut a = [0u8; 16];
    a[0] = AF_INET as u8;
    a[2..4].copy_from_slice(&port.to_be_bytes());
    a[4..8].copy_from_slice(&ip);
    a
}

/// The connect of `t` finished: Ok, or why not.
fn connect_result(t: u64) -> Option<Result<(), Status>> {
    match inet::tcp_state(t) {
        Some((TcpState::SynSent, _)) => None,
        Some((_, Some(e))) => Some(Err(net_status(e))),
        Some((TcpState::Closed, None)) | None => Some(Err(STATUS_CONNECTION_REFUSED)),
        Some(_) => Some(Ok(())),
    }
}

fn udp_of(id: u64, s: &Sock) -> Result<u64, Status> {
    if let Some(u) = s.udp {
        return Ok(u);
    }
    let u = inet::udp_open(0).map_err(net_status)?;
    with_sock(id, |s| s.udp = Some(u));
    Ok(u)
}

/// WSABUF[] (u32 len, pad, u64 ptr) -> (ptr, len) pairs.
fn buffers(ptr: u64, count: u32) -> Result<Vec<(u64, u64)>, Status> {
    let mut v = Vec::new();
    for i in 0..count.min(1024) as u64 {
        let len = read_u32(ptr + i * 16).ok_or(STATUS_ACCESS_VIOLATION)? as u64;
        let buf = read_u64(ptr + i * 16 + 8).ok_or(STATUS_ACCESS_VIOLATION)?;
        v.push((buf, len));
    }
    Ok(v)
}

/// An AFD request on socket `id`. Returns (status, bytes for IO_STATUS_BLOCK.Information).
pub fn ioctl(id: u64, code: u32, inb: u64, inlen: u64, outb: u64, outlen: u64, a: &Async) -> (Status, u64) {
    let made = sock(id);
    // IOCTL_AFD_WINE_CREATE
    if code == wine_ioc(200) {
        if made.is_some() {
            return (STATUS_INVALID_PARAMETER, 0);
        }
        let Some(p) = crate::user::read_user(inb, inlen.min(16)).filter(|p| p.len() == 16) else { return (STATUS_INVALID_PARAMETER, 0) };
        let w = |i: usize| u32::from_le_bytes(p[i..i + 4].try_into().unwrap());
        let (family, kind, protocol) = (w(0), w(4), w(8));
        // The sandbox: no internet unless the person allows it.
        if !crate::user::sandbox::network() {
            return (STATUS_ACCESS_DENIED, 0);
        }
        if family != AF_INET {
            return (0xC000_00BB, 0); // STATUS_NOT_SUPPORTED -> WSAEOPNOTSUPP (no IPv6 yet)
        }
        let kind = match (kind, protocol) {
            (SOCK_STREAM, 0 | 6) => Kind::Stream,
            (SOCK_DGRAM, 0 | 17) => Kind::Dgram,
            _ => return (STATUS_NOT_SUPPORTED, 0),
        };
        let s = Sock {
            pid: crate::user::current_pid(),
            kind,
            protocol: if kind == Kind::Stream { 6 } else { 17 },
            nonblocking: false,
            recv_timeout: 0,
            send_timeout: 0,
            tcp: None,
            udp: None,
            peer: None,
            connecting: false,
            error: 0,
            shut_recv: false,
            connect_told: false,
            comp: None,
            skip_success: false,
            select: None,
            ev_pending: 0,
            ev_reported: 0,
            ev_connect_err: 0,
        };
        interrupts::without_interrupts(|| SOCKS.lock().insert(id, Some(s)));
        return (0, 0);
    }
    let Some(s) = made else { return (STATUS_INVALID_HANDLE, 0) };
    let func = (code >> 2) & 0xFFF;
    if code >> 16 == 1 {
        // FILE_DEVICE_BEEP: the native AFD requests.
        return match func {
            0x800 => bind(id, &s, inb, inlen, outb, outlen),
            0x802 => (STATUS_ACCESS_DENIED, 0), // listen: inbound is blocked
            0x809 => poll(inb, inlen, outb, outlen),
            0x80b => {
                // GETSOCKNAME
                let (ip, port) = local_addr(&s);
                give_addr(outb, outlen, ip, port)
            }
            0x821 => event_select(id, inb, inlen),
            0x822 => get_events(id, inb, inlen, outb, outlen),
            _ => (STATUS_NOT_SUPPORTED, 0),
        };
    }
    match func {
        201 | 202 => (STATUS_INVALID_PARAMETER, 0), // accept: nothing listens
        203 => connect(id, &s, inb, inlen, a),
        204 => {
            // SHUTDOWN(how)
            let how = read_u32(inb).unwrap_or(2);
            if how == 0 || how == 2 {
                with_sock(id, |s| s.shut_recv = true);
            }
            if how >= 1 {
                if let Some(t) = s.tcp {
                    inet::tcp_shutdown(t);
                }
            }
            (0, 0)
        }
        205 => recvmsg(id, &s, inb, a),
        206 => sendmsg(id, &s, inb),
        209 => {
            // FIONBIO
            let on = read_u32(inb).unwrap_or(0) != 0;
            with_sock(id, |s| s.nonblocking = on);
            (0, 0)
        }
        210 => (read_u32(inb).unwrap_or(0), 0), // COMPLETE_ASYNC(status)
        211 => {
            // FIONREAD
            let n = match (s.tcp, s.udp) {
                (Some(t), _) => inet::tcp_available(t) as u32,
                (_, Some(u)) => inet::udp_recv(u, true).map_or(0, |(_, _, d)| d.len() as u32),
                _ => 0,
            };
            give_u32(outb, outlen, n)
        }
        216 => match (s.peer, s.tcp.and_then(inet::tcp_addresses)) {
            // GETPEERNAME
            (_, Some((_, _, ip, port))) if !s.connecting => give_addr(outb, outlen, ip, port),
            (Some((ip, port)), _) => give_addr(outb, outlen, ip, port),
            _ => (STATUS_INVALID_CONNECTION, 0),
        },
        218 => {
            // GET_INFO: family, type, protocol
            let mut b = Vec::new();
            for v in [AF_INET, if s.kind == Kind::Stream { SOCK_STREAM } else { SOCK_DGRAM }, s.protocol] {
                b.extend_from_slice(&v.to_le_bytes());
            }
            give(outb, outlen, &b)
        }
        219 => give_u32(outb, outlen, 0), // SO_ACCEPTCONN
        222 => {
            // SO_ERROR: the failed connect's error, once
            let e = s.error;
            with_sock(id, |s| s.error = 0);
            give_u32(outb, outlen, ntstatus_to_wsa(e))
        }
        231 => {
            let v = read_u32(inb).unwrap_or(0);
            with_sock(id, |s| s.recv_timeout = v);
            (0, 0)
        }
        232 => give_u32(outb, outlen, s.recv_timeout),
        238 => {
            let v = read_u32(inb).unwrap_or(0);
            with_sock(id, |s| s.send_timeout = v);
            (0, 0)
        }
        237 => give_u32(outb, outlen, s.send_timeout),
        229 | 230 | 235 | 236 => {
            // SO_RCVBUF / SO_SNDBUF: accepted, reported as 64 KiB
            if func == 230 || func == 236 { give_u32(outb, outlen, 65536) } else { (0, 0) }
        }
        292 => give_u32(outb, outlen, if s.tcp.is_some() && !s.connecting { 0 } else { 0xFFFF_FFFF }), // SO_CONNECT_TIME
        // Other options: setting is accepted (and ignored); reading gives 0.
        f if (220..=298).contains(&f) => {
            if outlen > 0 { give_u32(outb, outlen, 0) } else { (0, 0) }
        }
        _ => (STATUS_NOT_SUPPORTED, 0),
    }
}

fn wine_ioc(n: u32) -> u32 {
    (0x12 << 16) | (n << 2) // CTL_CODE(FILE_DEVICE_NETWORK, n, METHOD_BUFFERED, FILE_ANY_ACCESS)
}

/// The Winsock error a status stands for (for SO_ERROR).
fn ntstatus_to_wsa(s: Status) -> u32 {
    match s {
        0 => 0,
        STATUS_CONNECTION_REFUSED => 10061,
        STATUS_CONNECTION_RESET => 10054,
        STATUS_IO_TIMEOUT => 10060,
        STATUS_NETWORK_UNREACHABLE => 10051,
        STATUS_HOST_UNREACHABLE => 10065,
        STATUS_ACCESS_DENIED => 10013,
        _ => 10022,
    }
}

fn give(out: u64, outlen: u64, b: &[u8]) -> (Status, u64) {
    if (outlen as usize) < b.len() {
        return (STATUS_BUFFER_TOO_SMALL, 0);
    }
    if !crate::user::write_user(out, b) {
        return (STATUS_ACCESS_VIOLATION, 0);
    }
    (0, b.len() as u64)
}

fn give_u32(out: u64, outlen: u64, v: u32) -> (Status, u64) {
    give(out, outlen, &v.to_le_bytes())
}

fn give_addr(out: u64, outlen: u64, ip: [u8; 4], port: u16) -> (Status, u64) {
    give(out, outlen, &sockaddr(ip, port))
}

fn local_addr(s: &Sock) -> ([u8; 4], u16) {
    if let Some((ip, port, _, _)) = s.tcp.and_then(inet::tcp_addresses) {
        return (ip, port);
    }
    if let Some(port) = s.udp.and_then(inet::udp_port) {
        return ([0; 4], port);
    }
    ([0; 4], 0)
}

/// IOCTL_AFD_BIND {int unknown; sockaddr}: only "any port" for TCP (nothing listens).
fn bind(id: u64, s: &Sock, inb: u64, inlen: u64, outb: u64, outlen: u64) -> (Status, u64) {
    let (ip, port) = match read_addr(inb + 4, inlen.saturating_sub(4)) {
        Ok(a) => a,
        Err(e) => return (e, 0),
    };
    match s.kind {
        Kind::Stream if port == 0 => give_addr(outb, outlen, ip, 0),
        Kind::Stream => (STATUS_ACCESS_DENIED, 0),
        Kind::Dgram => {
            if s.udp.is_some() {
                return (STATUS_ADDRESS_ALREADY_ASSOCIATED, 0);
            }
            match inet::udp_open(port) {
                Ok(u) => {
                    with_sock(id, |s| s.udp = Some(u));
                    give_addr(outb, outlen, ip, inet::udp_port(u).unwrap_or(port))
                }
                Err(_) => (STATUS_SHARING_VIOLATION, 0),
            }
        }
    }
}

/// IOCTL_AFD_WINE_CONNECT {int addr_len; int synchronous; addr; data}
fn connect(id: u64, s: &Sock, inb: u64, inlen: u64, a: &Async) -> (Status, u64) {
    let Some(head) = crate::user::read_user(inb, 8) else { return (STATUS_ACCESS_VIOLATION, 0) };
    let alen = u32::from_le_bytes(head[0..4].try_into().unwrap()) as u64;
    let synchronous = u32::from_le_bytes(head[4..8].try_into().unwrap()) != 0;
    let (ip, port) = match read_addr(inb + 8, alen) {
        Ok(a) => a,
        Err(e) => return (e, 0),
    };
    let data_len = inlen.saturating_sub(8 + alen);
    if s.kind == Kind::Dgram {
        if let Err(e) = udp_of(id, s) {
            return (e, 0);
        }
        with_sock(id, |s| s.peer = Some((ip, port)));
        return (0, 0);
    }
    if s.tcp.is_some() {
        return (if s.connecting { STATUS_ADDRESS_ALREADY_ASSOCIATED } else { STATUS_CONNECTION_ACTIVE }, 0);
    }
    if ip == [0; 4] || port == 0 {
        return (STATUS_INVALID_PARAMETER, 0);
    }
    if !crate::firewall::may_connect(&app(), ip, port, true) {
        return (STATUS_ACCESS_DENIED, 0);
    }
    let t = match inet::tcp_connect(ip, port) {
        Ok(t) => t,
        Err(e) => return (net_status(e), 0),
    };
    crate::firewall::opened_tcp(&app(), t, ip, port);
    with_sock(id, |s| {
        s.tcp = Some(t);
        s.connecting = true;
    });
    if !synchronous {
        // ConnectEx: finishes later (with its data sent), through progress().
        let data = if data_len > 0 {
            let Some(d) = crate::user::read_user(inb + 8 + alen, data_len.min(1 << 20)) else { return (STATUS_ACCESS_VIOLATION, 0) };
            d
        } else {
            Vec::new()
        };
        add_pending(id, a, Op::Connect { t, data });
        return (STATUS_PENDING, 0);
    }
    if s.nonblocking {
        return (STATUS_DEVICE_NOT_READY, 0);
    }
    let r = wait(0, || connect_result(t)).unwrap();
    with_sock(id, |s| {
        s.connecting = false;
        s.error = r.err().unwrap_or(0);
    });
    if let Err(e) = r {
        return (e, 0);
    }
    // ConnectEx may send data right away.
    if data_len > 0 {
        let Some(d) = crate::user::read_user(inb + 8 + alen, data_len.min(1 << 20)) else { return (STATUS_ACCESS_VIOLATION, 0) };
        return send_tcp(s, t, &d);
    }
    (0, 0)
}

fn send_tcp(s: &Sock, t: u64, data: &[u8]) -> (Status, u64) {
    let mut done = 0;
    loop {
        match inet::tcp_send(t, &data[done..]) {
            Ok(n) => done += n,
            Err(e) => return if done > 0 { (0, done as u64) } else { (net_status(e), 0) },
        }
        if done == data.len() {
            return (0, done as u64);
        }
        if s.nonblocking {
            return if done > 0 { (0, done as u64) } else { (STATUS_DEVICE_NOT_READY, 0) };
        }
        if wait(s.send_timeout, || inet::tcp_writable(t).then_some(())).is_none() {
            return if done > 0 { (0, done as u64) } else { (STATUS_IO_TIMEOUT, 0) };
        }
    }
}

/// IOCTL_AFD_WINE_SENDMSG {u64 addr; u32 addr_len; u32 flags; int force_async; u32 count; u64 buffers}
fn sendmsg(id: u64, s: &Sock, inb: u64) -> (Status, u64) {
    let Some(p) = crate::user::read_user(inb, 32) else { return (STATUS_ACCESS_VIOLATION, 0) };
    let q = |i: usize| u64::from_le_bytes(p[i..i + 8].try_into().unwrap());
    let d = |i: usize| u32::from_le_bytes(p[i..i + 4].try_into().unwrap());
    let (addr, alen, count, bufs) = (q(0), d(8), d(20), q(24));
    // Overlapped sends wait here until the data is queued (they never stay pending).
    let mut s = s.clone();
    if d(16) != 0 {
        s.nonblocking = false;
    }
    let s = &s;
    if let Some(pid) = with_sock(id, |s| (s.select.is_some() && s.ev_reported & POLL_WRITE != 0).then(|| (s.ev_reported &= !POLL_WRITE, s.pid).1)).flatten() {
        look_again(pid);
    }
    let parts = match buffers(bufs, count) {
        Ok(b) => b,
        Err(e) => return (e, 0),
    };
    let mut data = Vec::new();
    for (ptr, len) in parts {
        if len == 0 {
            continue;
        }
        if data.len() as u64 + len > 16 << 20 {
            return (STATUS_INVALID_PARAMETER, 0);
        }
        let Some(b) = crate::user::read_user(ptr, len) else { return (STATUS_ACCESS_VIOLATION, 0) };
        data.extend_from_slice(&b);
    }
    match s.kind {
        Kind::Stream => match s.tcp {
            Some(t) if !s.connecting || connect_result(t) == Some(Ok(())) => send_tcp(s, t, &data),
            _ => (STATUS_INVALID_CONNECTION, 0),
        },
        Kind::Dgram => {
            let to = if addr != 0 { read_addr(addr, alen as u64) } else { s.peer.ok_or(STATUS_INVALID_CONNECTION) };
            let (ip, port) = match to {
                Ok(a) => a,
                Err(e) => return (e, 0),
            };
            let u = match udp_of(id, s) {
                Ok(u) => u,
                Err(e) => return (e, 0),
            };
            if !crate::firewall::may_connect(&app(), ip, port, false) {
                return (STATUS_ACCESS_DENIED, 0);
            }
            match inet::udp_send(u, ip, port, &data) {
                Ok(()) => {
                    crate::firewall::sent_udp(&app(), ip, port, data.len());
                    (0, data.len() as u64)
                }
                Err(NetError::InvalidArgument) => (STATUS_BUFFER_OVERFLOW, 0),
                Err(e) => (net_status(e), 0),
            }
        }
    }
}

/// Spread `data` over the program's buffers; returns how much fitted.
fn scatter(parts: &[(u64, u64)], data: &[u8]) -> Result<usize, Status> {
    let mut at = 0;
    for &(ptr, len) in parts {
        if at >= data.len() {
            break;
        }
        let n = (len as usize).min(data.len() - at);
        if !crate::user::write_user(ptr, &data[at..at + n]) {
            return Err(STATUS_ACCESS_VIOLATION);
        }
        at += n;
    }
    Ok(at)
}

/// IOCTL_AFD_WINE_RECVMSG {u64 control; u64 addr; u64 addr_len*; u64 flags*; int force_async; u32 count; u64 buffers}
fn recvmsg(id: u64, s: &Sock, inb: u64, a: &Async) -> (Status, u64) {
    let Some(p) = crate::user::read_user(inb, 48) else { return (STATUS_ACCESS_VIOLATION, 0) };
    let q = |i: usize| u64::from_le_bytes(p[i..i + 8].try_into().unwrap());
    let (addr, alen_ptr, flags_ptr, count, bufs) = (q(8), q(16), q(24), u32::from_le_bytes(p[36..40].try_into().unwrap()), q(40));
    let force_async = u32::from_le_bytes(p[32..36].try_into().unwrap()) != 0;
    let flags = if flags_ptr != 0 { read_u32(flags_ptr).unwrap_or(0) } else { 0 };
    let parts = match buffers(bufs, count) {
        Ok(b) => b,
        Err(e) => return (e, 0),
    };
    let total: u64 = parts.iter().map(|p| p.1).sum();
    if flags_ptr != 0 {
        write_u32(flags_ptr, 0);
    }
    // A receive re-enables FD_READ for WSAEventSelect.
    if let Some(pid) = with_sock(id, |s| (s.select.is_some() && s.ev_reported & POLL_READ != 0).then(|| (s.ev_reported &= !POLL_READ, s.pid).1)).flatten() {
        look_again(pid);
    }
    let req = RecvReq { addr, alen_ptr, peek: flags & MSG_PEEK != 0, parts, total };
    let r = recv_now(id, s, &req, s.nonblocking || force_async);
    if force_async && r.0 == STATUS_DEVICE_NOT_READY {
        add_pending(id, a, Op::Recv(req));
        return (STATUS_PENDING, 0);
    }
    r
}

/// One receive attempt (`nonblocking`: give STATUS_DEVICE_NOT_READY rather than wait).
fn recv_now(id: u64, s: &Sock, req: &RecvReq, nonblocking: bool) -> (Status, u64) {
    let (addr, alen_ptr, peek, parts, total) = (req.addr, req.alen_ptr, req.peek, &req.parts, req.total);
    if s.shut_recv {
        return (0, 0);
    }
    let give_from = |ip: [u8; 4], port: u16| {
        if addr != 0 && alen_ptr != 0 && read_u32(alen_ptr).unwrap_or(0) >= 16 {
            crate::user::write_user(addr, &sockaddr(ip, port));
            write_u32(alen_ptr, 16);
        }
    };
    match s.kind {
        Kind::Stream => {
            let Some(t) = s.tcp else { return (STATUS_INVALID_CONNECTION, 0) };
            if s.connecting && connect_result(t).is_none() {
                return (if nonblocking { STATUS_DEVICE_NOT_READY } else { STATUS_INVALID_CONNECTION }, 0);
            }
            let once = || match inet::tcp_recv(t, total.clamp(1, 1 << 20) as usize, peek) {
                Err(NetError::WouldBlock) => None,
                r => Some(r),
            };
            let r = if nonblocking { once().unwrap_or(Err(NetError::WouldBlock)) } else { wait(s.recv_timeout, once).unwrap_or(Err(NetError::TimedOut)) };
            match r {
                Ok(d) => match scatter(parts, &d) {
                    Ok(n) => {
                        if let Some((_, _, ip, port)) = inet::tcp_addresses(t) {
                            give_from(ip, port);
                        }
                        (0, n as u64)
                    }
                    Err(e) => (e, 0),
                },
                Err(e) => (net_status(e), 0),
            }
        }
        Kind::Dgram => {
            let u = match udp_of(id, s) {
                Ok(u) => u,
                Err(e) => return (e, 0),
            };
            let peer = s.peer;
            let once = || loop {
                let (ip, port, data) = inet::udp_recv(u, peek)?;
                if peer.is_some_and(|p| p != (ip, port)) {
                    if peek {
                        inet::udp_recv(u, false);
                    }
                    continue;
                }
                return Some((ip, port, data));
            };
            let got = if nonblocking { once() } else { wait(s.recv_timeout, once) };
            let Some((ip, port, data)) = got else {
                return (if nonblocking { STATUS_DEVICE_NOT_READY } else { STATUS_IO_TIMEOUT }, 0);
            };
            give_from(ip, port);
            match scatter(parts, &data) {
                Ok(n) if n < data.len() => (STATUS_BUFFER_OVERFLOW, n as u64),
                Ok(n) => (0, n as u64),
                Err(e) => (e, 0),
            }
        }
    }
}

/// What a socket can report right now (AFD_POLL_* flags).
fn ready_flags(id: u64) -> u32 {
    let Some(s) = sock(id) else { return 0 };
    match (s.kind, s.tcp, s.udp) {
        (Kind::Stream, Some(t), _) => match connect_result(t) {
            None => 0,
            Some(Err(_)) if s.connecting || s.error != 0 => POLL_CONNECT_ERR,
            r => {
                let mut f = 0;
                if r == Some(Ok(())) && !s.connect_told {
                    f |= POLL_CONNECT;
                }
                if inet::tcp_readable(t) {
                    f |= POLL_READ;
                }
                if inet::tcp_writable(t) {
                    f |= POLL_WRITE;
                }
                match inet::tcp_state(t) {
                    Some((TcpState::Closed, Some(_))) => f |= POLL_RESET,
                    Some((TcpState::Closed, None)) => f |= POLL_HUP,
                    _ => {}
                }
                f
            }
        },
        (Kind::Stream, None, _) => 0,
        (Kind::Dgram, _, Some(u)) => POLL_WRITE | if inet::udp_readable(u) { POLL_READ } else { 0 },
        (Kind::Dgram, _, None) => POLL_WRITE,
    }
}

/// IOCTL_AFD_POLL {i64 timeout; u32 count; u8 exclusive; pad; {u64 socket; i32 flags; i32 status}[count]}
/// Answers with the sockets that are ready (count rewritten), or STATUS_TIMEOUT.
fn poll(inb: u64, inlen: u64, outb: u64, outlen: u64) -> (Status, u64) {
    let Some(head) = crate::user::read_user(inb, 16) else { return (STATUS_ACCESS_VIOLATION, 0) };
    let timeout = i64::from_le_bytes(head[0..8].try_into().unwrap());
    let count = u32::from_le_bytes(head[8..12].try_into().unwrap()).min(1024) as u64;
    if inlen < 16 + count * 16 || outlen < 16 + count * 16 {
        return (STATUS_INVALID_PARAMETER, 0);
    }
    let mut want = Vec::new();
    for i in 0..count {
        let h = read_u64(inb + 16 + i * 16).unwrap_or(0);
        let f = read_u32(inb + 16 + i * 16 + 8).unwrap_or(0);
        let id = match object(h) {
            Some(Object::Socket(id)) => id,
            _ => 0,
        };
        want.push((h, id, f));
    }
    let ms = if timeout == i64::MAX {
        0 // forever
    } else {
        super::calls::nt_timeout_ms(timeout).clamp(1, u32::MAX as u64) as u32
    };
    let check = || {
        let ready: Vec<(u64, u32)> = want.iter().filter_map(|&(h, id, f)| {
            let got = if id == 0 { 0x20 } else { ready_flags(id) } & (f | 0x20); // AFD_POLL_CLOSE for bad handles
            (got != 0).then_some((h, got))
        }).collect();
        (!ready.is_empty()).then_some(ready)
    };
    let ready = if timeout == 0 { check() } else { wait(ms, check) };
    let Some(ready) = ready else {
        write_u32(outb + 8, 0);
        return (STATUS_TIMEOUT, 16);
    };
    // A connect is reported once.
    for &(h, f) in &ready {
        if f & POLL_CONNECT != 0 {
            if let Some(Object::Socket(id)) = object(h) {
                with_sock(id, |s| s.connect_told = true);
            }
        }
    }
    let mut b = Vec::new();
    b.extend_from_slice(&head[0..8]);
    b.extend_from_slice(&(ready.len() as u32).to_le_bytes());
    b.extend_from_slice(&head[12..16]);
    for (h, f) in &ready {
        b.extend_from_slice(&h.to_le_bytes());
        b.extend_from_slice(&f.to_le_bytes());
        b.extend_from_slice(&0u32.to_le_bytes());
    }
    if !crate::user::write_user(outb, &b) {
        return (STATUS_ACCESS_VIOLATION, 0);
    }
    (0, b.len() as u64)
}

// ---- Requests that finish later, completion ports, WSAEventSelect -----------------------------

fn add_pending(id: u64, a: &Async, op: Op) {
    let p = Pending { pid: crate::user::current_pid(), id, a: *a, op };
    let pid = p.pid;
    interrupts::without_interrupts(|| PENDING.lock().push(p));
    look_again(pid);
    waits::poke(pid); // someone must look after it now
}

/// Something changed that `progress` must look at, though nothing came from the network.
fn look_again(pid: u64) {
    interrupts::without_interrupts(|| LOOKED.lock().remove(&pid));
}

/// Does program `pid` have socket requests to move on, or sockets with an event?
pub fn has_pending(pid: u64) -> bool {
    interrupts::without_interrupts(|| {
        PENDING.lock().iter().any(|p| p.pid == pid) || SOCKS.lock().values().flatten().any(|s| s.pid == pid && s.select.is_some())
    })
}

/// A request on socket `id` finished: fill its IO_STATUS_BLOCK, set its event and
/// queue a packet on the socket's completion port. `at_once`: it finished inside
/// the call (no packet when it failed, or when the program asked to skip those).
pub fn finished(id: u64, a: &Async, status: Status, info: u64, at_once: bool) {
    super::files::iosb(a.iosb, status, info);
    signal_event(a.event);
    if a.apc_ctx == 0 || (at_once && (status >= 0xC000_0000 || status == STATUS_DEVICE_NOT_READY)) {
        return;
    }
    let Some((comp, skip)) = with_sock(id, |s| (s.comp, s.skip_success)) else { return };
    if let Some((port, key)) = comp {
        if !(at_once && skip) {
            super::iocp::post(port, (key, a.apc_ctx, status, info));
        }
    }
}

/// NtSetInformationFile(FileCompletionInformation) on a socket.
pub fn set_completion(id: u64, port: Option<u64>, key: u64) -> Status {
    let Some(port) = port else { return STATUS_INVALID_PARAMETER };
    match with_sock(id, |s| s.comp = Some((port, key))) {
        Some(()) => 0,
        None => STATUS_INVALID_HANDLE,
    }
}

/// NtSetInformationFile(FileIoCompletionNotificationInformation) on a socket.
pub fn set_skip_on_success(id: u64, skip: bool) -> Status {
    match with_sock(id, |s| s.skip_success = skip) {
        Some(()) => 0,
        None => STATUS_INVALID_HANDLE,
    }
}

/// Cancel the current program's pending requests on socket `id` (only the one
/// with this IO_STATUS_BLOCK if given). Returns how many were cancelled.
pub fn cancel(id: u64, which: Option<u64>) -> usize {
    let pid = crate::user::current_pid();
    let gone: Vec<Pending> = interrupts::without_interrupts(|| {
        let mut v = PENDING.lock();
        let mut out = Vec::new();
        let mut i = 0;
        while i < v.len() {
            if v[i].pid == pid && v[i].id == id && which.is_none_or(|w| v[i].a.iosb == w) {
                out.push(v.swap_remove(i));
            } else {
                i += 1;
            }
        }
        out
    });
    for p in &gone {
        finished(p.id, &p.a, STATUS_CANCELLED, 0, false);
    }
    gone.len()
}

/// Try a pending request once: Some(result) when it is done.
fn try_op(p: &Pending) -> Option<(Status, u64)> {
    let Some(s) = sock(p.id) else { return Some((STATUS_CANCELLED, 0)) };
    match &p.op {
        Op::Recv(req) => match recv_now(p.id, &s, req, true) {
            (STATUS_DEVICE_NOT_READY, _) => None,
            r => Some(r),
        },
        Op::Connect { t, data } => {
            let r = connect_result(*t)?;
            with_sock(p.id, |s| {
                s.connecting = false;
                s.error = r.err().unwrap_or(0);
            });
            Some(match r {
                Err(e) => (e, 0),
                Ok(()) if data.is_empty() => (0, 0),
                Ok(()) => {
                    let mut s = s.clone();
                    s.nonblocking = false;
                    send_tcp(&s, *t, data)
                }
            })
        }
    }
}

/// Readiness as WSAEventSelect sees it (a finished connect stays reportable).
fn event_flags(id: u64, s: &Sock) -> (u32, Status) {
    let mut f = ready_flags(id);
    let mut err = 0;
    if let Some(t) = s.tcp {
        match connect_result(t) {
            Some(Ok(())) => f |= POLL_CONNECT,
            Some(Err(e)) if f & POLL_CONNECT_ERR != 0 => err = e,
            _ => {}
        }
    }
    (f, err)
}

/// Move the current program's pending requests and event selections on. Run by
/// its threads whenever they wait or sleep.
pub fn progress() {
    super::pipes::progress();
    let pid = crate::user::current_pid();
    // Each waiting thread comes by here, most of them many times between two arrivals.
    if !has_pending(pid) {
        return;
    }
    let (came, now) = (ARRIVALS.load(Ordering::SeqCst), time::uptime_ms());
    let due = interrupts::without_interrupts(|| {
        let mut l = LOOKED.lock();
        let was = l.insert(pid, (came, now));
        match was {
            Some((c, t)) if c == came && now < t + LOOK_MS => {
                l.insert(pid, (c, t));
                false
            }
            _ => true,
        }
    });
    if !due {
        return;
    }
    let (mine, selecting) = interrupts::without_interrupts(|| {
        let mut v = PENDING.lock();
        let mut out = Vec::new();
        let mut i = 0;
        while i < v.len() {
            if v[i].pid == pid {
                out.push(v.swap_remove(i));
            } else {
                i += 1;
            }
        }
        let sel: Vec<(u64, Sock)> = SOCKS.lock().iter()
            .filter_map(|(k, s)| s.as_ref().filter(|s| s.pid == pid && s.select.is_some()).map(|s| (*k, s.clone())))
            .collect();
        (out, sel)
    });
    if !mine.is_empty() {
        let mut keep = Vec::new();
        for p in mine {
            match try_op(&p) {
                Some((st, info)) => finished(p.id, &p.a, st, info, false),
                None => keep.push(p),
            }
        }
        if !keep.is_empty() {
            interrupts::without_interrupts(|| PENDING.lock().extend(keep));
        }
    }
    for (id, s) in selecting {
        let Some((event, mask)) = s.select else { continue };
        let (f, err) = event_flags(id, &s);
        let new = f & mask & !s.ev_reported;
        if new == 0 {
            continue;
        }
        with_sock(id, |s| {
            s.ev_pending |= new;
            s.ev_reported |= new;
            if new & POLL_CONNECT_ERR != 0 {
                s.ev_connect_err = err;
            }
        });
        signal_event(event);
    }
}

/// IOCTL_AFD_EVENT_SELECT {u64 event; i32 mask}: also makes the socket non-blocking.
fn event_select(id: u64, inb: u64, inlen: u64) -> (Status, u64) {
    let Some(p) = crate::user::read_user(inb, inlen.min(12)).filter(|p| p.len() == 12) else { return (STATUS_INVALID_PARAMETER, 0) };
    let event = u64::from_le_bytes(p[0..8].try_into().unwrap());
    let mask = u32::from_le_bytes(p[8..12].try_into().unwrap());
    with_sock(id, |s| {
        s.select = (event != 0 && mask != 0).then_some((event, mask));
        s.ev_pending = 0;
        s.ev_reported = 0;
        s.nonblocking = true;
    });
    look_again(crate::user::current_pid());
    progress();
    waits::poke(crate::user::current_pid());
    (0, 0)
}

/// IOCTL_AFD_GET_EVENTS -> {int flags; int status[13]}. ws2_32 passes the event
/// to reset as the input buffer pointer itself (length 0).
fn get_events(id: u64, inb: u64, _inlen: u64, outb: u64, outlen: u64) -> (Status, u64) {
    if inb != 0 {
        reset_event_handle(inb);
    }
    let Some((flags, err)) = with_sock(id, |s| {
        let r = (s.ev_pending, s.ev_connect_err);
        s.ev_pending = 0;
        r
    }) else { return (STATUS_INVALID_HANDLE, 0) };
    let mut b = [0u8; 56];
    b[0..4].copy_from_slice(&flags.to_le_bytes());
    let mut status = |bit: usize, v: Status| b[4 + bit * 4..8 + bit * 4].copy_from_slice(&v.to_le_bytes());
    if flags & POLL_RESET != 0 {
        status(4, STATUS_CONNECTION_RESET);
    }
    if flags & POLL_CONNECT_ERR != 0 {
        status(8, err);
    }
    give(outb, outlen, &b)
}

// ---- Name look-ups: ws2_32's unix calls --------------------------------------------------------

const WSAHOST_NOT_FOUND: Status = 11001;
const WSATRY_AGAIN: Status = 11002;
const WSAEACCES: Status = 10013;
const ERROR_INSUFFICIENT_BUFFER: Status = 122;

fn lookup(name: &str) -> Result<Vec<[u8; 4]>, Status> {
    if let Some(ip) = inet::parse_ip(name) {
        return Ok(alloc::vec![ip]);
    }
    if name.eq_ignore_ascii_case("localhost") {
        return Ok(alloc::vec![[127, 0, 0, 1]]);
    }
    if !crate::user::sandbox::network() {
        return Err(WSAEACCES);
    }
    if !crate::firewall::may_lookup(&app(), name) {
        return Err(WSAHOST_NOT_FOUND);
    }
    inet::resolve(name, &|| crate::user::end_if_killed()).map_err(|e| match e {
        NetError::NotFound | NetError::InvalidArgument => WSAHOST_NOT_FOUND,
        _ => WSATRY_AGAIN,
    })
}

fn cstr(ptr: u64) -> Option<String> {
    if ptr == 0 {
        return None;
    }
    crate::user::read_cstr(ptr, 1024).map(|b| String::from_utf8_lossy(&b).into_owned())
}

/// Well-known service names (and numbers) for getaddrinfo.
fn service_port(s: &str) -> Option<u16> {
    if let Ok(n) = s.parse::<u16>() {
        return Some(n);
    }
    Some(match s.to_ascii_lowercase().as_str() {
        "http" => 80,
        "https" => 443,
        "ftp" => 21,
        "ssh" => 22,
        "smtp" => 25,
        "domain" => 53,
        "ntp" => 123,
        _ => return None,
    })
}

/// unix_getaddrinfo {node, service, hints, info, *size}: IPv4 answers as one
/// block of WS_addrinfo (48 bytes) + sockaddr_in each.
fn getaddrinfo(args: u64) -> Status {
    let (node, service, hints, info, size_ptr) = (read_u64(args).unwrap_or(0), read_u64(args + 8).unwrap_or(0), read_u64(args + 16).unwrap_or(0), read_u64(args + 24).unwrap_or(0), read_u64(args + 32).unwrap_or(0));
    let (flags, family, socktype, protocol) = if hints != 0 {
        (read_u32(hints).unwrap_or(0), read_u32(hints + 4).unwrap_or(0), read_u32(hints + 8).unwrap_or(0), read_u32(hints + 12).unwrap_or(0))
    } else {
        (0, 0, 0, 0)
    };
    if family != 0 && family != AF_INET {
        return 10047; // WSAEAFNOSUPPORT (no IPv6 yet)
    }
    let port = match cstr(service) {
        Some(s) if !s.is_empty() => match service_port(&s) {
            Some(p) => p,
            None => return 10109, // WSATYPE_NOT_FOUND
        },
        _ => 0,
    };
    let ips = match cstr(node) {
        Some(n) if !n.is_empty() => match lookup(&n) {
            Ok(v) if !v.is_empty() => v,
            Ok(_) => return WSAHOST_NOT_FOUND,
            Err(e) => return e,
        },
        // No name: the "any" address for a server (AI_PASSIVE), else this computer.
        _ => alloc::vec![if flags & 1 != 0 { [0, 0, 0, 0] } else { [127, 0, 0, 1] }],
    };
    let ips: Vec<[u8; 4]> = ips.into_iter().take(16).collect();
    let need = ips.len() as u32 * (48 + 16);
    if read_u32(size_ptr).unwrap_or(0) < need {
        write_u32(size_ptr, need);
        return ERROR_INSUFFICIENT_BUFFER;
    }
    let kinds: &[(u32, u32)] = match socktype {
        0 => &[(SOCK_STREAM, 6)],
        SOCK_DGRAM => &[(SOCK_DGRAM, 17)],
        _ => &[(SOCK_STREAM, 6)],
    };
    let (stype, proto) = if hints != 0 && socktype != 0 { (socktype, protocol) } else { kinds[0] };
    let mut b = alloc::vec![0u8; need as usize];
    for (i, ip) in ips.iter().enumerate() {
        let at = i * 64;
        let me = info + at as u64;
        b[at..at + 4].copy_from_slice(&0u32.to_le_bytes());
        b[at + 4..at + 8].copy_from_slice(&AF_INET.to_le_bytes());
        b[at + 8..at + 12].copy_from_slice(&stype.to_le_bytes());
        b[at + 12..at + 16].copy_from_slice(&proto.to_le_bytes());
        b[at + 16..at + 24].copy_from_slice(&16u64.to_le_bytes());
        b[at + 32..at + 40].copy_from_slice(&(me + 48).to_le_bytes());
        let next = if i + 1 < ips.len() { me + 64 } else { 0 };
        b[at + 40..at + 48].copy_from_slice(&next.to_le_bytes());
        b[at + 48..at + 64].copy_from_slice(&sockaddr(*ip, port));
    }
    if !crate::user::write_user(info, &b) {
        return STATUS_ACCESS_VIOLATION;
    }
    0
}

/// unix_gethostname {char *name; u32 size}
fn gethostname(args: u64) -> Status {
    let (buf, size) = (read_u64(args).unwrap_or(0), read_u32(args + 8).unwrap_or(0));
    let name = b"zarusos\0";
    if (size as usize) < name.len() {
        return 10014; // WSAEFAULT
    }
    if crate::user::write_user(buf, name) { 0 } else { 10014 }
}

/// unix_getnameinfo {addr; int addr_len; char *host; u32 host_len; char *serv; u32 serv_len; int flags}:
/// numbers only (no reverse look-ups).
fn getnameinfo(args: u64) -> Status {
    let addr = read_u64(args).unwrap_or(0);
    let alen = read_u32(args + 8).unwrap_or(0) as u64;
    let (host, host_len, serv, serv_len) = (read_u64(args + 16).unwrap_or(0), read_u32(args + 24).unwrap_or(0), read_u64(args + 32).unwrap_or(0), read_u32(args + 40).unwrap_or(0));
    let Ok((ip, port)) = read_addr(addr, alen) else { return 10047 };
    let put = |ptr: u64, len: u32, s: String| -> bool {
        if ptr == 0 || len == 0 {
            return true;
        }
        let mut b = s.into_bytes();
        b.push(0);
        (b.len() as u32) <= len && crate::user::write_user(ptr, &b)
    };
    let h = alloc::format!("{}.{}.{}.{}", ip[0], ip[1], ip[2], ip[3]);
    if !put(host, host_len, h) || !put(serv, serv_len, alloc::format!("{port}")) {
        return 10014;
    }
    0
}

/// unix_gethostbyname {const char *name; WS_hostent *host; u32 *size}: laid out as
/// Windows does (hostent, aliases[], addr_list[], addresses, name).
fn gethostbyname(args: u64) -> Status {
    let (name_ptr, host, size_ptr) = (read_u64(args).unwrap_or(0), read_u64(args + 8).unwrap_or(0), read_u64(args + 16).unwrap_or(0));
    let name = cstr(name_ptr).unwrap_or_default();
    let ips = match lookup(if name.is_empty() { "localhost" } else { &name }) {
        Ok(v) if !v.is_empty() => v,
        Ok(_) => return WSAHOST_NOT_FOUND,
        Err(e) => return e,
    };
    let ips: Vec<[u8; 4]> = ips.into_iter().take(16).collect();
    let n = ips.len() as u64;
    let need = 32 + 8 + (n + 1) * 8 + n * 4 + name.len() as u64 + 1;
    if (read_u32(size_ptr).unwrap_or(0) as u64) < need {
        write_u32(size_ptr, need as u32);
        return ERROR_INSUFFICIENT_BUFFER;
    }
    let mut b = alloc::vec![0u8; need as usize];
    let aliases = host + 32;
    let list = aliases + 8;
    let addrs = list + (n + 1) * 8;
    let name_at = addrs + n * 4;
    b[0..8].copy_from_slice(&name_at.to_le_bytes());
    b[8..16].copy_from_slice(&aliases.to_le_bytes());
    b[16..18].copy_from_slice(&(AF_INET as u16).to_le_bytes());
    b[18..20].copy_from_slice(&4u16.to_le_bytes());
    b[24..32].copy_from_slice(&list.to_le_bytes());
    for (i, ip) in ips.iter().enumerate() {
        let slot = (list - host) as usize + i * 8;
        b[slot..slot + 8].copy_from_slice(&(addrs + i as u64 * 4).to_le_bytes());
        let a = (addrs - host) as usize + i * 4;
        b[a..a + 4].copy_from_slice(ip);
    }
    let at = (name_at - host) as usize;
    b[at..at + name.len()].copy_from_slice(name.as_bytes());
    if !crate::user::write_user(host, &b) {
        return STATUS_ACCESS_VIOLATION;
    }
    0
}

/// A call into ws2_32's Linux half: 0 getaddrinfo, 1 gethostbyaddr, 2 gethostbyname,
/// 3 gethostname, 4 getnameinfo. None: not one we have.
pub fn unix_call(code: u32, args: u64) -> Option<Status> {
    Some(match code {
        0 => getaddrinfo(args),
        3 => gethostname(args),
        4 => getnameinfo(args),
        2 => gethostbyname(args),
        1 => WSAHOST_NOT_FOUND, // gethostbyaddr: no reverse look-ups
        _ => return None,
    })
}
