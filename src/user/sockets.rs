//! Winsock (ws2_32.dll) for apps, on the kernel's TCP/UDP/DNS (src/inet.rs).
//!
//! IPv4 only for now. Apps can connect out (TCP) and send/receive UDP; listening for
//! incoming connections is refused (WSAEACCES), as the firewall denies all inbound
//! traffic. Sockets close when the app ends.

use super::win32::{Func, arg, heap_alloc_bytes, set_last_error};
use super::{Frame, current_pid, end_if_killed, read_cstr, read_user, write_u32, write_u64, write_user};
use crate::inet::{self, NetError, TcpState};
use crate::{sched, time};
use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;
use spin::Mutex;

const INVALID_SOCKET: u64 = u64::MAX;
const SOCKET_ERROR: u64 = 0xFFFF_FFFF; // -1 as an int

const WSAEINTR: u32 = 10004;
const WSAEBADF: u32 = 10009;
const WSAEACCES: u32 = 10013;
const WSAEFAULT: u32 = 10014;
const WSAEINVAL: u32 = 10022;
const WSAEWOULDBLOCK: u32 = 10035;
const WSAEINPROGRESS: u32 = 10036;
const WSAENOTSOCK: u32 = 10038;
const WSAEMSGSIZE: u32 = 10040;
const WSAEPROTONOSUPPORT: u32 = 10043;
const WSAESOCKTNOSUPPORT: u32 = 10044;
const WSAEAFNOSUPPORT: u32 = 10047;
const WSAEADDRINUSE: u32 = 10048;
const WSAENETUNREACH: u32 = 10051;
const WSAECONNRESET: u32 = 10054;
const WSAEISCONN: u32 = 10056;
const WSAENOTCONN: u32 = 10057;
const WSAESHUTDOWN: u32 = 10058;
const WSAETIMEDOUT: u32 = 10060;
const WSAECONNREFUSED: u32 = 10061;
const WSAHOST_NOT_FOUND: u32 = 11001;
const WSATRY_AGAIN: u32 = 11002;
const WSANO_DATA: u32 = 11004;

const AF_INET: u32 = 2;
const SOCK_STREAM: u32 = 1;
const SOCK_DGRAM: u32 = 2;

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Stream,
    Dgram,
}

#[derive(Clone)]
struct Sock {
    pid: u64,
    kind: Kind,
    nonblocking: bool,
    recv_timeout: u32,
    send_timeout: u32,
    tcp: Option<u64>,
    udp: Option<u64>,
    /// Connected UDP peer (connect on a datagram socket).
    peer: Option<([u8; 4], u16)>,
    /// A connect is under way (non-blocking), or failed with this error (SO_ERROR).
    connecting: bool,
    error: u32,
    shut_recv: bool,
}

static SOCKS: Mutex<BTreeMap<u64, Sock>> = Mutex::new(BTreeMap::new());
static NEXT: Mutex<u64> = Mutex::new(0x40_0000);

fn get(h: u64) -> Option<Sock> {
    let pid = current_pid();
    SOCKS.lock().get(&h).filter(|s| s.pid == pid).cloned()
}

fn update(h: u64, f: impl FnOnce(&mut Sock)) {
    if let Some(s) = SOCKS.lock().get_mut(&h) {
        f(s);
    }
}

fn wsa_fail(e: u32) -> u64 {
    set_last_error(e);
    SOCKET_ERROR
}

fn wsa_error(e: NetError) -> u32 {
    match e {
        NetError::WouldBlock => WSAEWOULDBLOCK,
        NetError::NoNetwork => WSAENETUNREACH,
        NetError::Refused => WSAECONNREFUSED,
        NetError::Reset => WSAECONNRESET,
        NetError::TimedOut => WSAETIMEDOUT,
        NetError::NotConnected => WSAENOTCONN,
        NetError::Closed => WSAESHUTDOWN,
        NetError::NotFound => WSAHOST_NOT_FOUND,
        NetError::InvalidArgument => WSAEINVAL,
    }
}

/// Wait (sleeping a little each round) until `ready` gives a result or `ms` passes
/// (0 = no limit). Ends the thread if its app is being stopped.
fn wait<R>(ms: u32, mut ready: impl FnMut() -> Option<R>) -> Option<R> {
    let deadline = if ms == 0 { u64::MAX } else { time::uptime_ms() + ms as u64 };
    loop {
        if let Some(r) = ready() {
            return Some(r);
        }
        if time::uptime_ms() >= deadline {
            return None;
        }
        end_if_killed();
        sched::sleep_ms(2);
    }
}

/// An app ended: close its sockets.
pub fn process_ended(pid: u64) {
    let gone: Vec<Sock> = {
        let mut s = SOCKS.lock();
        let ids: Vec<u64> = s.iter().filter(|(_, v)| v.pid == pid).map(|(k, _)| *k).collect();
        ids.iter().filter_map(|k| s.remove(k)).collect()
    };
    for s in gone {
        release(&s);
    }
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

// ---- Addresses -----------------------------------------------------------------------------

/// sockaddr_in -> (ip, port).
fn read_addr(ptr: u64, len: u64) -> Result<([u8; 4], u16), u32> {
    if ptr == 0 || len < 16 {
        return Err(WSAEFAULT);
    }
    let b = read_user(ptr, 8).ok_or(WSAEFAULT)?;
    let family = u16::from_le_bytes([b[0], b[1]]) as u32;
    if family != AF_INET {
        return Err(WSAEAFNOSUPPORT);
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

/// Write a sockaddr_in to (ptr, *len_ptr), Windows style.
fn give_addr(ptr: u64, len_ptr: u64, ip: [u8; 4], port: u16) -> bool {
    if ptr == 0 || len_ptr == 0 {
        return true;
    }
    let Some(have) = read_user(len_ptr, 4).map(|b| u32::from_le_bytes(b.try_into().unwrap())) else { return false };
    if have < 16 {
        return false;
    }
    write_user(ptr, &sockaddr(ip, port)) && write_u32(len_ptr, 16)
}

// ---- Start-up ------------------------------------------------------------------------------

/// WSAStartup(version, *WSADATA).
fn wsa_startup(f: &mut Frame) -> u64 {
    let data = arg(f, 1);
    if data == 0 {
        return WSAEFAULT as u64;
    }
    let mut d = alloc::vec![0u8; 408];
    d[0..2].copy_from_slice(&0x0202u16.to_le_bytes());
    d[2..4].copy_from_slice(&0x0202u16.to_le_bytes());
    let desc = b"Zarus OS Sockets 2.2";
    d[16..16 + desc.len()].copy_from_slice(desc);
    d[273..279].copy_from_slice(b"Ready\0");
    if write_user(data, &d) { 0 } else { WSAEFAULT as u64 }
}

fn wsa_cleanup(_: &mut Frame) -> u64 {
    0
}

fn wsa_get_last_error(_: &mut Frame) -> u64 {
    // SAFETY: the thread's TEB is mapped in its address space.
    unsafe { ((super::current_teb() + 0x68) as *const u32).read() as u64 }
}

fn wsa_set_last_error(f: &mut Frame) -> u64 {
    set_last_error(arg(f, 0) as u32);
    0
}

// ---- Sockets -------------------------------------------------------------------------------

/// The firewall's per-program rules (firewall.rs).
fn may_connect(ip: [u8; 4], port: u16, tcp: bool) -> bool {
    let app = super::net_name();
    crate::firewall::may_connect(&app, ip, port, tcp)
}

fn new_socket(af: u32, kind: u32, proto: u32) -> u64 {
    // The sandbox: no internet unless the person allows it (sandbox.rs).
    if !super::sandbox::network() {
        set_last_error(WSAEACCES);
        return INVALID_SOCKET;
    }
    if af != AF_INET {
        set_last_error(WSAEAFNOSUPPORT);
        return INVALID_SOCKET;
    }
    let kind = match (kind, proto) {
        (SOCK_STREAM, 0 | 6) => Kind::Stream,
        (SOCK_DGRAM, 0 | 17) => Kind::Dgram,
        (SOCK_STREAM | SOCK_DGRAM, _) => {
            set_last_error(WSAEPROTONOSUPPORT);
            return INVALID_SOCKET;
        }
        _ => {
            set_last_error(WSAESOCKTNOSUPPORT);
            return INVALID_SOCKET;
        }
    };
    let h = {
        let mut n = NEXT.lock();
        *n += 4;
        *n
    };
    let s = Sock { pid: current_pid(), kind, nonblocking: false, recv_timeout: 0, send_timeout: 0, tcp: None, udp: None, peer: None, connecting: false, error: 0, shut_recv: false };
    SOCKS.lock().insert(h, s);
    h
}

fn socket(f: &mut Frame) -> u64 {
    new_socket(arg(f, 0) as u32, arg(f, 1) as u32, arg(f, 2) as u32)
}

fn closesocket(f: &mut Frame) -> u64 {
    let h = arg(f, 0);
    let Some(s) = get(h) else { return wsa_fail(WSAENOTSOCK) };
    SOCKS.lock().remove(&h);
    release(&s);
    0
}

/// Make sure a datagram socket has a local port.
fn udp_of(h: u64, s: &Sock) -> Result<u64, u32> {
    if let Some(u) = s.udp {
        return Ok(u);
    }
    let u = inet::udp_open(0).map_err(wsa_error)?;
    update(h, |s| s.udp = Some(u));
    Ok(u)
}

fn bind(f: &mut Frame) -> u64 {
    let h = arg(f, 0);
    let Some(s) = get(h) else { return wsa_fail(WSAENOTSOCK) };
    let (_, port) = match read_addr(arg(f, 1), arg(f, 2) as u32 as u64) {
        Ok(a) => a,
        Err(e) => return wsa_fail(e),
    };
    match s.kind {
        // A client may ask for "any port"; a fixed port means it wants to listen.
        Kind::Stream if port == 0 => 0,
        Kind::Stream => wsa_fail(WSAEACCES),
        Kind::Dgram => {
            if s.udp.is_some() {
                return wsa_fail(WSAEINVAL);
            }
            match inet::udp_open(port) {
                Ok(u) => {
                    update(h, |s| s.udp = Some(u));
                    0
                }
                Err(_) => wsa_fail(WSAEADDRINUSE),
            }
        }
    }
}

/// listen / accept: incoming connections are blocked by the firewall.
fn listen(f: &mut Frame) -> u64 {
    if get(arg(f, 0)).is_none() {
        return wsa_fail(WSAENOTSOCK);
    }
    wsa_fail(WSAEACCES)
}

fn accept(f: &mut Frame) -> u64 {
    if get(arg(f, 0)).is_none() {
        set_last_error(WSAENOTSOCK);
    } else {
        set_last_error(WSAEINVAL);
    }
    INVALID_SOCKET
}

/// The connect of `t` finished: Ok, or the error.
fn connect_result(t: u64) -> Option<Result<(), u32>> {
    match inet::tcp_state(t) {
        Some((TcpState::SynSent, _)) => None,
        Some((_, Some(e))) => Some(Err(wsa_error(e))),
        Some((TcpState::Closed, None)) | None => Some(Err(WSAECONNREFUSED)),
        Some(_) => Some(Ok(())),
    }
}

fn connect(f: &mut Frame) -> u64 {
    let h = arg(f, 0);
    let Some(s) = get(h) else { return wsa_fail(WSAENOTSOCK) };
    let (ip, port) = match read_addr(arg(f, 1), arg(f, 2) as u32 as u64) {
        Ok(a) => a,
        Err(e) => return wsa_fail(e),
    };
    if s.kind == Kind::Dgram {
        if let Err(e) = udp_of(h, &s) {
            return wsa_fail(e);
        }
        update(h, |s| s.peer = Some((ip, port)));
        return 0;
    }
    if s.tcp.is_some() {
        return wsa_fail(if s.connecting { WSAEINPROGRESS } else { WSAEISCONN });
    }
    if ip == [0; 4] || port == 0 {
        return wsa_fail(WSAEINVAL);
    }
    if !may_connect(ip, port, true) {
        return wsa_fail(WSAEACCES);
    }
    let t = match inet::tcp_connect(ip, port) {
        Ok(t) => t,
        Err(e) => return wsa_fail(wsa_error(e)),
    };
    crate::firewall::opened_tcp(&super::net_name(), t, ip, port);
    update(h, |s| {
        s.tcp = Some(t);
        s.connecting = true;
    });
    if s.nonblocking {
        return wsa_fail(WSAEWOULDBLOCK);
    }
    let r = wait(0, || connect_result(t)).unwrap();
    update(h, |s| s.connecting = false);
    match r {
        Ok(()) => 0,
        Err(e) => {
            update(h, |s| s.error = e);
            wsa_fail(e)
        }
    }
}

/// Copy `len` bytes from the app.
fn app_bytes(ptr: u64, len: u64) -> Result<Vec<u8>, u32> {
    if len == 0 {
        return Ok(Vec::new());
    }
    read_user(ptr, len.min(16 * 1024 * 1024)).ok_or(WSAEFAULT)
}

fn tcp_send_all(s: &Sock, t: u64, data: &[u8]) -> u64 {
    let mut done = 0;
    loop {
        match inet::tcp_send(t, &data[done..]) {
            Ok(n) => done += n,
            Err(e) => {
                return if done > 0 { done as u64 } else { wsa_fail(wsa_error(e)) };
            }
        }
        if done == data.len() {
            return done as u64;
        }
        if s.nonblocking {
            return if done > 0 { done as u64 } else { wsa_fail(WSAEWOULDBLOCK) };
        }
        let ok = wait(s.send_timeout, || inet::tcp_writable(t).then_some(()));
        if ok.is_none() {
            return if done > 0 { done as u64 } else { wsa_fail(WSAETIMEDOUT) };
        }
    }
}

fn send(f: &mut Frame) -> u64 {
    let h = arg(f, 0);
    let Some(s) = get(h) else { return wsa_fail(WSAENOTSOCK) };
    let data = match app_bytes(arg(f, 1), arg(f, 2) as u32 as u64) {
        Ok(d) => d,
        Err(e) => return wsa_fail(e),
    };
    match s.kind {
        Kind::Stream => match s.tcp {
            Some(t) if !s.connecting || connect_result(t) == Some(Ok(())) => tcp_send_all(&s, t, &data),
            _ => wsa_fail(WSAENOTCONN),
        },
        Kind::Dgram => match s.peer {
            Some((ip, port)) => udp_send(h, &s, ip, port, &data),
            None => wsa_fail(WSAENOTCONN),
        },
    }
}

fn udp_send(h: u64, s: &Sock, ip: [u8; 4], port: u16, data: &[u8]) -> u64 {
    let u = match udp_of(h, s) {
        Ok(u) => u,
        Err(e) => return wsa_fail(e),
    };
    if !may_connect(ip, port, false) {
        return wsa_fail(WSAEACCES);
    }
    match inet::udp_send(u, ip, port, data) {
        Ok(()) => {
            crate::firewall::sent_udp(&super::net_name(), ip, port, data.len());
            data.len() as u64
        }
        Err(NetError::InvalidArgument) => wsa_fail(WSAEMSGSIZE),
        Err(e) => wsa_fail(wsa_error(e)),
    }
}

fn sendto(f: &mut Frame) -> u64 {
    let h = arg(f, 0);
    let Some(s) = get(h) else { return wsa_fail(WSAENOTSOCK) };
    if s.kind == Kind::Stream {
        return send(f);
    }
    let data = match app_bytes(arg(f, 1), arg(f, 2) as u32 as u64) {
        Ok(d) => d,
        Err(e) => return wsa_fail(e),
    };
    let to = if arg(f, 4) == 0 { s.peer.ok_or(WSAENOTCONN) } else { read_addr(arg(f, 4), arg(f, 5) as u32 as u64) };
    match to {
        Ok((ip, port)) => udp_send(h, &s, ip, port, &data),
        Err(e) => wsa_fail(e),
    }
}

const MSG_PEEK: u64 = 2;

/// recv / recvfrom. `from`: (sockaddr*, int* len) for recvfrom.
fn receive(f: &mut Frame, from: Option<(u64, u64)>) -> u64 {
    let h = arg(f, 0);
    let Some(s) = get(h) else { return wsa_fail(WSAENOTSOCK) };
    let (buf, len, flags) = (arg(f, 1), arg(f, 2) as u32 as usize, arg(f, 3) & 0xFFFF_FFFF);
    let peek = flags & MSG_PEEK != 0;
    if s.shut_recv {
        return 0;
    }
    match s.kind {
        Kind::Stream => {
            let Some(t) = s.tcp else { return wsa_fail(WSAENOTCONN) };
            if s.connecting && connect_result(t).is_none() {
                return wsa_fail(if s.nonblocking { WSAEWOULDBLOCK } else { WSAENOTCONN });
            }
            let once = || match inet::tcp_recv(t, len.max(1), peek) {
                Err(NetError::WouldBlock) => None,
                r => Some(r),
            };
            let r = if s.nonblocking { once().unwrap_or(Err(NetError::WouldBlock)) } else { wait(s.recv_timeout, once).unwrap_or(Err(NetError::TimedOut)) };
            match r {
                Ok(d) => {
                    if len == 0 {
                        return 0;
                    }
                    if !write_user(buf, &d) {
                        return wsa_fail(WSAEFAULT);
                    }
                    if let Some((addr, alen)) = from {
                        if let Some((_, _, ip, port)) = inet::tcp_addresses(t) {
                            give_addr(addr, alen, ip, port);
                        }
                    }
                    d.len() as u64
                }
                Err(e) => wsa_fail(wsa_error(e)),
            }
        }
        Kind::Dgram => {
            let u = match udp_of(h, &s) {
                Ok(u) => u,
                Err(e) => return wsa_fail(e),
            };
            let peer = s.peer;
            let once = || loop {
                let (ip, port, data) = inet::udp_recv(u, peek)?;
                // A connected datagram socket only takes its peer's datagrams.
                if peer.is_some_and(|p| p != (ip, port)) {
                    if peek {
                        inet::udp_recv(u, false);
                    }
                    continue;
                }
                return Some((ip, port, data));
            };
            let got = if s.nonblocking { once() } else { wait(s.recv_timeout, once) };
            let Some((ip, port, data)) = got else {
                return wsa_fail(if s.nonblocking { WSAEWOULDBLOCK } else { WSAETIMEDOUT });
            };
            let n = data.len().min(len);
            if !write_user(buf, &data[..n]) {
                return wsa_fail(WSAEFAULT);
            }
            if let Some((addr, alen)) = from {
                give_addr(addr, alen, ip, port);
            }
            if n < data.len() {
                return wsa_fail(WSAEMSGSIZE);
            }
            n as u64
        }
    }
}

fn recv(f: &mut Frame) -> u64 {
    receive(f, None)
}

fn recvfrom(f: &mut Frame) -> u64 {
    let (a, l) = (arg(f, 4), arg(f, 5));
    receive(f, Some((a, l)))
}

fn shutdown(f: &mut Frame) -> u64 {
    let h = arg(f, 0);
    let Some(s) = get(h) else { return wsa_fail(WSAENOTSOCK) };
    let how = arg(f, 1) as u32;
    if how == 0 || how == 2 {
        update(h, |s| s.shut_recv = true);
    }
    if how >= 1 {
        if let Some(t) = s.tcp {
            inet::tcp_shutdown(t);
        }
    }
    0
}

const FIONBIO: u32 = 0x8004_667E;
const FIONREAD: u32 = 0x4004_667F;

fn ioctlsocket(f: &mut Frame) -> u64 {
    let h = arg(f, 0);
    let Some(s) = get(h) else { return wsa_fail(WSAENOTSOCK) };
    let (cmd, argp) = (arg(f, 1) as u32, arg(f, 2));
    match cmd {
        FIONBIO => {
            let Some(v) = read_user(argp, 4) else { return wsa_fail(WSAEFAULT) };
            update(h, |s| s.nonblocking = v != [0, 0, 0, 0]);
            0
        }
        FIONREAD => {
            let n = match (s.tcp, s.udp) {
                (Some(t), _) => inet::tcp_available(t),
                (_, Some(u)) => inet::udp_recv(u, true).map_or(0, |d| d.2.len()),
                _ => 0,
            };
            if write_u32(argp, n as u32) { 0 } else { wsa_fail(WSAEFAULT) }
        }
        _ => wsa_fail(WSAEINVAL),
    }
}

const SOL_SOCKET: u32 = 0xFFFF;
const SO_SNDTIMEO: u32 = 0x1005;
const SO_RCVTIMEO: u32 = 0x1006;
const SO_ERROR: u32 = 0x1007;
const SO_TYPE: u32 = 0x1008;

fn setsockopt(f: &mut Frame) -> u64 {
    let h = arg(f, 0);
    if get(h).is_none() {
        return wsa_fail(WSAENOTSOCK);
    }
    let (level, name, val) = (arg(f, 1) as u32, arg(f, 2) as u32, arg(f, 3));
    if level == SOL_SOCKET && (name == SO_RCVTIMEO || name == SO_SNDTIMEO) {
        let Some(v) = read_user(val, 4) else { return wsa_fail(WSAEFAULT) };
        let ms = u32::from_le_bytes(v.try_into().unwrap());
        update(h, |s| if name == SO_RCVTIMEO { s.recv_timeout = ms } else { s.send_timeout = ms });
    }
    // Everything else (keep-alive, no-delay, buffer sizes, reuse) is accepted and ignored.
    0
}

fn getsockopt(f: &mut Frame) -> u64 {
    let h = arg(f, 0);
    let Some(s) = get(h) else { return wsa_fail(WSAENOTSOCK) };
    let (level, name, val, len) = (arg(f, 1) as u32, arg(f, 2) as u32, arg(f, 3), arg(f, 4));
    let v: u32 = match (level, name) {
        (SOL_SOCKET, SO_ERROR) => {
            let e = match (s.connecting, s.tcp) {
                (true, Some(t)) => match connect_result(t) {
                    Some(Err(e)) => e,
                    _ => 0,
                },
                _ => s.error,
            };
            update(h, |s| s.error = 0);
            e
        }
        (SOL_SOCKET, SO_TYPE) => if s.kind == Kind::Stream { SOCK_STREAM } else { SOCK_DGRAM },
        (SOL_SOCKET, SO_RCVTIMEO) => s.recv_timeout,
        (SOL_SOCKET, SO_SNDTIMEO) => s.send_timeout,
        (SOL_SOCKET, 0x1001 | 0x1002) => 65536, // buffer sizes
        _ => 0,
    };
    if write_u32(val, v) && (len == 0 || write_u32(len, 4)) { 0 } else { wsa_fail(WSAEFAULT) }
}

fn getsockname(f: &mut Frame) -> u64 {
    let h = arg(f, 0);
    let Some(s) = get(h) else { return wsa_fail(WSAENOTSOCK) };
    let (ip, port) = match (s.tcp, s.udp) {
        (Some(t), _) => inet::tcp_addresses(t).map_or(([0; 4], 0), |a| (a.0, a.1)),
        (_, Some(u)) => ([0; 4], inet::udp_port(u).unwrap_or(0)),
        _ => return wsa_fail(WSAEINVAL),
    };
    if give_addr(arg(f, 1), arg(f, 2), ip, port) { 0 } else { wsa_fail(WSAEFAULT) }
}

fn getpeername(f: &mut Frame) -> u64 {
    let h = arg(f, 0);
    let Some(s) = get(h) else { return wsa_fail(WSAENOTSOCK) };
    let peer = match (s.tcp, s.peer) {
        (Some(t), _) if connect_result(t) == Some(Ok(())) => inet::tcp_addresses(t).map(|a| (a.2, a.3)),
        (_, Some(p)) => Some(p),
        _ => None,
    };
    let Some((ip, port)) = peer else { return wsa_fail(WSAENOTCONN) };
    if give_addr(arg(f, 1), arg(f, 2), ip, port) { 0 } else { wsa_fail(WSAEFAULT) }
}

// ---- Waiting on several sockets --------------------------------------------------------------

/// (readable, writable, failed) right now.
fn readiness(h: u64) -> Option<(bool, bool, bool)> {
    let s = SOCKS.lock().get(&h).cloned()?;
    Some(match (s.kind, s.tcp, s.udp) {
        (Kind::Stream, Some(t), _) => match connect_result(t) {
            None => (false, false, false),
            Some(Err(_)) if s.connecting => (false, false, true),
            _ => (inet::tcp_readable(t), inet::tcp_writable(t), false),
        },
        (Kind::Stream, None, _) => (false, false, false),
        (Kind::Dgram, _, Some(u)) => (inet::udp_readable(u), true, false),
        (Kind::Dgram, _, None) => (false, true, false),
    })
}

fn read_fd_set(ptr: u64) -> Vec<u64> {
    if ptr == 0 {
        return Vec::new();
    }
    let Some(b) = read_user(ptr, 4) else { return Vec::new() };
    let n = u32::from_le_bytes(b.try_into().unwrap()).min(64) as u64;
    let Some(arr) = read_user(ptr + 8, n * 8) else { return Vec::new() };
    arr.chunks_exact(8).map(|c| u64::from_le_bytes(c.try_into().unwrap())).collect()
}

fn write_fd_set(ptr: u64, set: &[u64]) {
    if ptr == 0 {
        return;
    }
    write_u32(ptr, set.len() as u32);
    for (i, h) in set.iter().enumerate() {
        write_u64(ptr + 8 + i as u64 * 8, *h);
    }
}

/// select(nfds, read set, write set, error set, timeout).
fn select(f: &mut Frame) -> u64 {
    let (rp, wp, ep, tp) = (arg(f, 1), arg(f, 2), arg(f, 3), arg(f, 4));
    let (r, w, e) = (read_fd_set(rp), read_fd_set(wp), read_fd_set(ep));
    if r.is_empty() && w.is_empty() && e.is_empty() {
        return wsa_fail(WSAEINVAL);
    }
    let pid = current_pid();
    let all_ours = r.iter().chain(&w).chain(&e).all(|h| SOCKS.lock().get(h).is_some_and(|s| s.pid == pid));
    if !all_ours {
        return wsa_fail(WSAENOTSOCK);
    }
    let ms = if tp == 0 {
        None
    } else {
        let Some(t) = read_user(tp, 8) else { return wsa_fail(WSAEFAULT) };
        let sec = i32::from_le_bytes(t[0..4].try_into().unwrap()).max(0) as u64;
        let usec = i32::from_le_bytes(t[4..8].try_into().unwrap()).max(0) as u64;
        Some(sec * 1000 + usec.div_ceil(1000))
    };
    let check = || {
        let rr: Vec<u64> = r.iter().copied().filter(|h| readiness(*h).is_some_and(|x| x.0)).collect();
        let ww: Vec<u64> = w.iter().copied().filter(|h| readiness(*h).is_some_and(|x| x.1)).collect();
        let ee: Vec<u64> = e.iter().copied().filter(|h| readiness(*h).is_some_and(|x| x.2)).collect();
        (rr.len() + ww.len() + ee.len() > 0).then_some((rr, ww, ee))
    };
    let got = match ms {
        Some(0) => check(),
        Some(ms) => wait(ms.min(u32::MAX as u64 - 1) as u32, check),
        None => wait(0, check),
    };
    let (rr, ww, ee) = got.unwrap_or_default();
    write_fd_set(rp, &rr);
    write_fd_set(wp, &ww);
    write_fd_set(ep, &ee);
    (rr.len() + ww.len() + ee.len()) as u64
}

/// __WSAFDIsSet(socket, fd_set*): the FD_ISSET macro.
fn wsa_fd_is_set(f: &mut Frame) -> u64 {
    read_fd_set(arg(f, 1)).contains(&arg(f, 0)) as u64
}

/// WSAPoll(WSAPOLLFD array, count, timeout ms).
fn wsa_poll(f: &mut Frame) -> u64 {
    let (fds, n, timeout) = (arg(f, 0), arg(f, 1).min(1024), arg(f, 2) as i32);
    let Some(raw) = read_user(fds, n * 16) else { return wsa_fail(WSAEFAULT) };
    let entries: Vec<(u64, u16)> = raw.chunks_exact(16).map(|c| (u64::from_le_bytes(c[..8].try_into().unwrap()), u16::from_le_bytes([c[8], c[9]]))).collect();
    let check = || {
        let mut out = Vec::with_capacity(entries.len());
        let mut ready = 0;
        for (h, events) in &entries {
            let mut rev = 0u16;
            match readiness(*h) {
                None => rev = 0x4, // POLLNVAL
                Some((r, w, e)) => {
                    if r && events & 0x300 != 0 {
                        rev |= 0x100; // POLLRDNORM
                    }
                    if w && events & 0x30 != 0 {
                        rev |= 0x10; // POLLWRNORM
                    }
                    if e {
                        rev |= 0x1; // POLLERR
                    }
                }
            }
            ready += (rev != 0) as u64;
            out.push(rev);
        }
        (ready > 0).then_some((ready, out))
    };
    let got = match timeout {
        0 => check(),
        t if t < 0 => wait(0, check),
        t => wait(t as u32, check),
    };
    let (ready, revents) = got.unwrap_or((0, alloc::vec![0; entries.len()]));
    for (i, r) in revents.iter().enumerate() {
        write_user(fds + i as u64 * 16 + 10, &r.to_le_bytes());
    }
    ready
}

// ---- Names ---------------------------------------------------------------------------------

fn read_name(ptr: u64, wide: bool) -> Option<String> {
    if ptr == 0 {
        return None;
    }
    if wide {
        super::files::read_path(ptr, true)
    } else {
        read_cstr(ptr, 1024).map(|b| String::from_utf8_lossy(&b).into_owned())
    }
}

fn lookup(name: &str) -> Result<Vec<[u8; 4]>, u32> {
    if !super::sandbox::network() {
        return Err(WSAEACCES);
    }
    let app = super::net_name();
    if !crate::firewall::may_lookup(&app, name) {
        return Err(WSAHOST_NOT_FOUND);
    }
    inet::resolve(name, &|| end_if_killed()).map_err(|e| match e {
        NetError::NotFound | NetError::InvalidArgument => WSAHOST_NOT_FOUND,
        _ => WSATRY_AGAIN,
    })
}

/// Put bytes in the app's heap; returns their address.
fn app_copy(data: &[u8]) -> u64 {
    let p = heap_alloc_bytes(data.len() as u64);
    if p != 0 {
        write_user(p, data);
    }
    p
}

/// gethostbyname(name) -> hostent*.
fn gethostbyname(f: &mut Frame) -> u64 {
    let Some(name) = read_name(arg(f, 0), false) else {
        set_last_error(WSAEFAULT);
        return 0;
    };
    let ips = match lookup(&name) {
        Ok(i) => i,
        Err(e) => {
            set_last_error(e);
            return 0;
        }
    };
    let name_p = app_copy(&[name.as_bytes(), &[0]].concat());
    let addrs: Vec<u64> = ips.iter().map(|ip| app_copy(ip)).collect();
    let mut list: Vec<u8> = addrs.iter().flat_map(|a| a.to_le_bytes()).collect();
    list.extend_from_slice(&[0; 8]);
    let list_p = app_copy(&list);
    let aliases_p = app_copy(&[0; 8]);
    let mut he = [0u8; 32];
    he[0..8].copy_from_slice(&name_p.to_le_bytes());
    he[8..16].copy_from_slice(&aliases_p.to_le_bytes());
    he[16..18].copy_from_slice(&(AF_INET as u16).to_le_bytes());
    he[18..20].copy_from_slice(&4u16.to_le_bytes());
    he[24..32].copy_from_slice(&list_p.to_le_bytes());
    app_copy(&he)
}

fn gethostname(f: &mut Frame) -> u64 {
    let (buf, len) = (arg(f, 0), arg(f, 1) as u32 as usize);
    let name = b"zarusos\0";
    if len < name.len() {
        return wsa_fail(WSAEFAULT);
    }
    if write_user(buf, name) { 0 } else { wsa_fail(WSAEFAULT) }
}

fn service_port(s: &str) -> Option<u16> {
    if let Ok(p) = s.parse() {
        return Some(p);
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

/// getaddrinfo / GetAddrInfoW(node, service, hints, result**).
fn get_addr_info(f: &mut Frame, wide: bool) -> u64 {
    let (node, service, hints, res) = (read_name(arg(f, 0), wide), read_name(arg(f, 1), wide), arg(f, 2), arg(f, 3));
    let (mut flags, mut family, mut socktype, mut protocol) = (0, 0, 0, 0);
    if hints != 0 {
        let Some(h) = read_user(hints, 16) else { return WSAEFAULT as u64 };
        let v = |i: usize| u32::from_le_bytes(h[i..i + 4].try_into().unwrap());
        (flags, family, socktype, protocol) = (v(0), v(4), v(8), v(12));
    }
    if family != 0 && family != AF_INET {
        set_last_error(WSAEAFNOSUPPORT);
        return WSAEAFNOSUPPORT as u64;
    }
    let port = match service.as_deref() {
        None => 0,
        Some(s) => match service_port(s) {
            Some(p) => p,
            None => {
                set_last_error(WSANO_DATA);
                return 10109; // WSATYPE_NOT_FOUND
            }
        },
    };
    let ips = match node.as_deref() {
        None => alloc::vec![if flags & 1 != 0 { [0; 4] } else { [127, 0, 0, 1] }],
        Some(n) => match lookup(n) {
            Ok(i) => i,
            Err(e) => {
                set_last_error(e);
                return e as u64;
            }
        },
    };
    if socktype == 0 {
        socktype = SOCK_STREAM;
    }
    if protocol == 0 {
        protocol = if socktype == SOCK_DGRAM { 17 } else { 6 };
    }
    // AI_CANONNAME: give the name back as asked.
    let canon = match (&node, flags & 2 != 0) {
        (Some(n), true) => {
            if wide {
                app_copy(&n.encode_utf16().chain([0]).flat_map(|c| c.to_le_bytes()).collect::<Vec<u8>>())
            } else {
                app_copy(&[n.as_bytes(), &[0]].concat())
            }
        }
        _ => 0,
    };
    // Build the list back to front so each entry knows the next.
    let mut next = 0u64;
    for (i, ip) in ips.iter().enumerate().rev() {
        let addr = app_copy(&sockaddr(*ip, port));
        let mut ai = [0u8; 48];
        ai[4..8].copy_from_slice(&AF_INET.to_le_bytes());
        ai[8..12].copy_from_slice(&socktype.to_le_bytes());
        ai[12..16].copy_from_slice(&protocol.to_le_bytes());
        ai[16..24].copy_from_slice(&16u64.to_le_bytes());
        if i == 0 {
            ai[24..32].copy_from_slice(&canon.to_le_bytes());
        }
        ai[32..40].copy_from_slice(&addr.to_le_bytes());
        ai[40..48].copy_from_slice(&next.to_le_bytes());
        next = app_copy(&ai);
        if next == 0 {
            return 8; // WSA_NOT_ENOUGH_MEMORY
        }
    }
    if !write_u64(res, next) {
        return WSAEFAULT as u64;
    }
    0
}

fn getaddrinfo(f: &mut Frame) -> u64 {
    get_addr_info(f, false)
}
fn get_addr_info_w(f: &mut Frame) -> u64 {
    get_addr_info(f, true)
}

/// freeaddrinfo: our app heap is never handed back block by block, so nothing to do.
fn freeaddrinfo(_: &mut Frame) -> u64 {
    0
}

// ---- Byte order and address text ------------------------------------------------------------

fn htons(f: &mut Frame) -> u64 {
    (arg(f, 0) as u16).swap_bytes() as u64
}
fn htonl(f: &mut Frame) -> u64 {
    (arg(f, 0) as u32).swap_bytes() as u64
}

fn inet_addr(f: &mut Frame) -> u64 {
    let Some(s) = read_name(arg(f, 0), false) else { return 0xFFFF_FFFF };
    match inet::parse_ip(s.trim()) {
        Some(ip) => u32::from_le_bytes(ip) as u64,
        None => 0xFFFF_FFFF, // INADDR_NONE
    }
}

fn inet_ntoa(f: &mut Frame) -> u64 {
    let ip = (arg(f, 0) as u32).to_le_bytes();
    app_copy(&[crate::net::ip_str(&ip).as_bytes(), &[0]].concat())
}

/// inet_pton(family, text, out) / InetPtonW.
fn pton(f: &mut Frame, wide: bool) -> u64 {
    if arg(f, 0) as u32 != AF_INET {
        set_last_error(WSAEAFNOSUPPORT);
        return SOCKET_ERROR;
    }
    let Some(s) = read_name(arg(f, 1), wide) else { return wsa_fail(WSAEFAULT) };
    match inet::parse_ip(&s) {
        Some(ip) => write_user(arg(f, 2), &ip) as u64,
        None => 0,
    }
}
fn inet_pton(f: &mut Frame) -> u64 {
    pton(f, false)
}
fn inet_pton_w(f: &mut Frame) -> u64 {
    pton(f, true)
}

/// inet_ntop(family, addr, buffer, size) / InetNtopW.
fn ntop(f: &mut Frame, wide: bool) -> u64 {
    if arg(f, 0) as u32 != AF_INET {
        set_last_error(WSAEAFNOSUPPORT);
        return 0;
    }
    let Some(b) = read_user(arg(f, 1), 4) else {
        set_last_error(WSAEFAULT);
        return 0;
    };
    let text = crate::net::ip_str(&[b[0], b[1], b[2], b[3]]);
    let bytes: Vec<u8> = if wide { text.encode_utf16().chain([0]).flat_map(|c| c.to_le_bytes()).collect() } else { [text.as_bytes(), &[0]].concat() };
    let chars = text.len() as u64 + 1;
    if (arg(f, 3) as u32 as u64) < chars || !write_user(arg(f, 2), &bytes) {
        set_last_error(WSAEINVAL);
        return 0;
    }
    arg(f, 2)
}
fn inet_ntop(f: &mut Frame) -> u64 {
    ntop(f, false)
}
fn inet_ntop_w(f: &mut Frame) -> u64 {
    ntop(f, true)
}

/// WSASocketA/W(af, type, protocol, info, group, flags).
fn wsa_socket(f: &mut Frame) -> u64 {
    socket(f)
}

fn wsa_cancel_blocking(_: &mut Frame) -> u64 {
    wsa_fail(WSAEINTR)
}

fn unsupported_badf(_: &mut Frame) -> u64 {
    wsa_fail(WSAEBADF)
}

pub static FUNCS: &[(&str, Func)] = &[
    ("WSAStartup", wsa_startup),
    ("WSACleanup", wsa_cleanup),
    ("WSAGetLastError", wsa_get_last_error),
    ("WSASetLastError", wsa_set_last_error),
    ("WSACancelBlockingCall", wsa_cancel_blocking),
    ("socket", socket),
    ("WSASocketA", wsa_socket),
    ("WSASocketW", wsa_socket),
    ("closesocket", closesocket),
    ("bind", bind),
    ("listen", listen),
    ("accept", accept),
    ("WSAAccept", accept),
    ("connect", connect),
    ("send", send),
    ("sendto", sendto),
    ("recv", recv),
    ("recvfrom", recvfrom),
    ("shutdown", shutdown),
    ("ioctlsocket", ioctlsocket),
    ("setsockopt", setsockopt),
    ("getsockopt", getsockopt),
    ("getsockname", getsockname),
    ("getpeername", getpeername),
    ("select", select),
    ("__WSAFDIsSet", wsa_fd_is_set),
    ("WSAPoll", wsa_poll),
    ("gethostbyname", gethostbyname),
    ("gethostbyaddr", unsupported_badf),
    ("gethostname", gethostname),
    ("getaddrinfo", getaddrinfo),
    ("GetAddrInfoW", get_addr_info_w),
    ("freeaddrinfo", freeaddrinfo),
    ("FreeAddrInfoW", freeaddrinfo),
    ("htons", htons),
    ("ntohs", htons),
    ("htonl", htonl),
    ("ntohl", htonl),
    ("inet_addr", inet_addr),
    ("inet_ntoa", inet_ntoa),
    ("inet_pton", inet_pton),
    ("InetPtonW", inet_pton_w),
    ("inet_ntop", inet_ntop),
    ("InetNtopW", inet_ntop_w),
];

/// ws2_32.dll / wsock32.dll functions imported by number.
pub fn by_ordinal(dll: &str, name: &str) -> Option<&'static str> {
    let dll = dll.to_ascii_lowercase();
    if dll != "ws2_32.dll" && dll != "wsock32.dll" {
        return None;
    }
    Some(match name.strip_prefix('#')?.parse::<u32>().ok()? {
        1 => "accept",
        2 => "bind",
        3 => "closesocket",
        4 => "connect",
        5 => "getpeername",
        6 => "getsockname",
        7 => "getsockopt",
        8 => "htonl",
        9 => "htons",
        10 => "ioctlsocket",
        11 => "inet_addr",
        12 => "inet_ntoa",
        13 => "listen",
        14 => "ntohl",
        15 => "ntohs",
        16 => "recv",
        17 => "recvfrom",
        18 => "select",
        19 => "send",
        20 => "sendto",
        21 => "setsockopt",
        22 => "shutdown",
        23 => "socket",
        51 => "gethostbyaddr",
        52 => "gethostbyname",
        57 => "gethostname",
        111 => "WSAGetLastError",
        112 => "WSASetLastError",
        113 => "WSACancelBlockingCall",
        115 => "WSAStartup",
        116 => "WSACleanup",
        151 => "__WSAFDIsSet",
        _ => return None,
    })
}
