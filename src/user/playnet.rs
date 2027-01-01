//! Music's, zStore's and Software Update's way to the internet: connections PLAYER.EXE,
//! STORE.EXE and UPDATER.EXE ask for by name, through the firewall as "Music", "zStore" and
//! "Software Update". What is said over them
//! (HTTP, TLS) is the program's work (apps/common/src/http.rs). A call's number is good only
//! for the program that made it.

use crate::inet::{self, NetError, TcpState};
use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};
use spin::Mutex;

/// The programs' names in the firewall.
pub const MUSIC: &str = "Music";
pub const ZSTORE: &str = "zStore";
/// (UPDATER.EXE, getprog.rs.)
pub const UPDATES: &str = "Software Update";
/// Connections a program has at a time.
const MOST: usize = 8;

enum Call {
    /// Its name is being looked up.
    Asking,
    Tcp(u64),
    Failed(String),
}

/// By number: whose it is, and how it goes.
static CALLS: Mutex<BTreeMap<u64, (&'static str, Call)>> = Mutex::new(BTreeMap::new());
static NEXT: AtomicU64 = AtomicU64::new(1);

fn why(e: NetError) -> &'static str {
    match e {
        NetError::NoNetwork => "There is no internet connection.",
        NetError::NotFound | NetError::InvalidArgument => "This server wasn't found.",
        NetError::Refused => "The server refused the connection.",
        _ => "The server doesn't answer.",
    }
}

fn reach(app: &'static str, name: &str, port: u16) -> Result<u64, String> {
    let blocked = || alloc::format!("The firewall doesn't let {app} go there.");
    let ip = match inet::parse_ip(name) {
        Some(ip) => ip,
        None => {
            if !crate::firewall::may_lookup(app, name) {
                return Err(blocked());
            }
            let all = inet::resolve(name, &|| ()).map_err(|e| String::from(why(e)))?;
            *all.first().ok_or_else(|| String::from(why(NetError::NotFound)))?
        }
    };
    if !crate::firewall::may_connect(app, ip, port, true) {
        return Err(blocked());
    }
    let t = inet::tcp_connect(ip, port).map_err(|e| String::from(why(e)))?;
    crate::firewall::opened_tcp(app, t, ip, port);
    Ok(t)
}

fn end(t: u64) {
    crate::firewall::closed_tcp(t);
    inet::tcp_close(t);
}

/// Connect to "name:port"; the call's number. How it goes, `state` tells.
pub fn connect(app: &'static str, to: &str) -> Result<u64, String> {
    let (name, port) = to.rsplit_once(':').and_then(|(n, p)| Some((String::from(n), p.parse::<u16>().ok()?))).ok_or("This isn't an internet address.")?;
    let k = {
        let mut all = CALLS.lock();
        if all.values().filter(|c| c.0 == app).count() >= MOST {
            return Err(String::from("Too many connections are open."));
        }
        let k = NEXT.fetch_add(1, Ordering::Relaxed);
        all.insert(k, (app, Call::Asking));
        k
    };
    // Looking up a name, and the firewall's question, take their time.
    crate::sched::spawn_named("App's network", move || {
        let r = reach(app, &name, port);
        let mut late = None;
        {
            let mut all = CALLS.lock();
            match (all.get_mut(&k), r) {
                (Some(c), Ok(t)) => c.1 = Call::Tcp(t),
                (Some(c), Err(e)) => c.1 = Call::Failed(e),
                // (Hung up meanwhile.)
                (None, Ok(t)) => late = Some(t),
                (None, Err(_)) => {}
            }
        }
        late.into_iter().for_each(end);
    });
    Ok(k)
}

fn tcp(app: &str, k: u64) -> Option<u64> {
    match CALLS.lock().get(&k) {
        Some((a, Call::Tcp(t))) if *a == app => Some(*t),
        _ => None,
    }
}

/// 0 waiting, 1 open, 2 the other side has finished; or why it failed.
pub fn state(app: &str, k: u64) -> Result<u64, String> {
    let t = match CALLS.lock().get(&k).filter(|c| c.0 == app).map(|c| &c.1) {
        Some(Call::Asking) => return Ok(0),
        Some(Call::Tcp(t)) => *t,
        Some(Call::Failed(e)) => return Err(e.clone()),
        None => return Err(String::from(why(NetError::Closed))),
    };
    match inet::tcp_state(t) {
        Some((TcpState::SynSent, _)) => Ok(0),
        Some((_, Some(e))) if inet::tcp_available(t) == 0 => Err(String::from(why(e))),
        Some((TcpState::Established, _)) => Ok(1),
        // (What came before the end is still there to be taken.)
        Some(_) => Ok(2),
        None => Err(String::from(why(NetError::Closed))),
    }
}

pub fn send(app: &str, k: u64, d: &[u8]) -> usize {
    tcp(app, k).and_then(|t| inet::tcp_send(t, d).ok()).unwrap_or(0)
}

pub fn receive(app: &str, k: u64, most: usize) -> Vec<u8> {
    tcp(app, k).and_then(|t| inet::tcp_recv(t, most, false).ok()).unwrap_or_default()
}

pub fn hang_up(app: &str, k: u64) {
    let was = {
        let mut all = CALLS.lock();
        if all.get(&k).is_some_and(|c| c.0 == app) { all.remove(&k) } else { None }
    };
    if let Some((_, Call::Tcp(t))) = was {
        end(t);
    }
}

/// The program ended: so do its calls.
pub fn ended(app: &str) {
    let all: Vec<u64> = CALLS.lock().iter().filter(|c| c.1.0 == app).map(|c| *c.0).collect();
    all.into_iter().for_each(|k| hang_up(app, k));
}

