//! The firewall: what may reach this device, and where programs may go.
//!
//! - Inbound: nothing. No program can listen (Winsock refuses listen/accept) and the
//!   network stack answers any unexpected connection with a reset, or with silence in
//!   stealth mode (the default) so a scan can't even tell the device is there.
//! - Outbound, per program, checked in this order (first answer wins):
//!   1. "Block all new connections" (panic button).
//!   2. Threat lists: addresses of known botnet servers / hijacked networks
//!      (\ZARUS\THREATIP.TXT) and names of malware sites (\ZARUS\THREATDN.TXT),
//!      fetched from Spamhaus and abuse.ch by `python tools/zarus.py feeds`.
//!   3. Rules (newest first): `allow|block APP|* HOST[:PORT[-PORT]] [tcp|udp]
//!      [HH:MM-HH:MM] [1h|restart]`. HOST is a name (`example.com` also covers
//!      `www.example.com`), an address, a range (`192.168.0.0/16`) or `*`.
//!   4. Local network: blocked on networks marked Public, or everywhere with the
//!      "block local network" option.
//!   5. "Block bare addresses": a program going to an address it never looked up
//!      (typical of malware with hard-coded servers).
//!   6. The program's own mode: allow, ask, block, or only between two times.
//!   7. The firewall's mode: Allow (default), Ask for every new destination, Lockdown.
//!   A program first needs the "internet" permission from the privacy question.
//! - Names: trackers (\ZARUS\TRACKERS.TXT) and malware names don't resolve for
//!   anyone. Answers that point a public name at a local address are dropped (DNS
//!   rebinding, used to reach routers from web pages).
//!
//! Rules and switches are kept in FIREWALL.BIN in the stick's top folder (programs
//! can neither read nor change *.BIN files there). Shell: `firewall`.

use alloc::collections::{BTreeMap, BTreeSet, VecDeque};
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering};
use spin::Mutex;
use x86_64::instructions::interrupts;

const FILE: &str = "FIREWALL.BIN";
const LOG_KEEP: usize = 100;

// ---- Types (also used by Settings > Firewall) ----------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    /// Programs with the internet permission go anywhere not blocked.
    Allow,
    /// Ask the first time a program goes somewhere new.
    Ask,
    /// Only what a rule allows.
    Lockdown,
}
#[allow(dead_code)] // used by Settings > Firewall
impl Mode {
    pub const ALL: [Mode; 3] = [Mode::Allow, Mode::Ask, Mode::Lockdown];
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Profile {
    /// Home / own network: the local network is reachable.
    Trusted,
    /// Café, hotel...: programs can't reach other devices on it.
    Public,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Opt {
    Trackers = 0,
    Malware = 1,
    Stealth = 2,
    BlockLan = 3,
    BlockBareIp = 4,
}
#[allow(dead_code)] // used by Settings > Firewall
impl Opt {
    pub const ALL: [Opt; 5] = [Opt::Trackers, Opt::Malware, Opt::Stealth, Opt::BlockLan, Opt::BlockBareIp];
}

/// Direction of a rule. Incoming connections are always refused (nothing can
/// listen), so only Out and Both rules decide anything today.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Dir {
    Out,
    In,
    Both,
}
#[allow(dead_code)] // used by Settings > Firewall
impl Dir {
    pub const ALL: [Dir; 3] = [Dir::Out, Dir::In, Dir::Both];
    pub fn short(self) -> &'static str {
        match self {
            Dir::Out => "Out",
            Dir::In => "In",
            Dir::Both => "Both",
        }
    }
}
pub const OPTS: [(Opt, &str); 5] = [
    (Opt::Trackers, "Block trackers"),
    (Opt::Malware, "Block known malware sites"),
    (Opt::Stealth, "Stealth (don't answer probes)"),
    (Opt::BlockLan, "Block the local network everywhere"),
    (Opt::BlockBareIp, "Block programs going to bare addresses"),
];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Proto {
    Any,
    Tcp,
    Udp,
}
#[allow(dead_code)] // used by Settings > Firewall
impl Proto {
    pub const ALL: [Proto; 3] = [Proto::Tcp, Proto::Udp, Proto::Any];
    pub fn name(self) -> &'static str {
        match self {
            Proto::Tcp => "TCP",
            Proto::Udp => "UDP",
            Proto::Any => "Any",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Expiry {
    Never,
    /// Until this uptime in ms (`crate::time::uptime_ms() + 3_600_000` for an hour);
    /// not kept over a restart.
    Hour(u64),
    /// Until the next restart.
    Restart,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum AppMode {
    Allow,
    Ask,
    Block,
    /// Internet only between these minutes of the day (start, end; may wrap midnight).
    Hours(u16, u16),
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Rule {
    pub allow: bool,
    pub app: String,
    pub dir: Dir,
    pub host: String,
    /// Port range (inclusive); None: every port.
    pub ports: Option<(u16, u16)>,
    pub proto: Proto,
    /// Only between these minutes of the day.
    pub hours: Option<(u16, u16)>,
    pub expires: Expiry,
    /// Times it decided something since start-up.
    pub hits: u64,
}

impl Rule {
    pub fn new(allow: bool, app: &str, host: &str, ports: Option<(u16, u16)>) -> Rule {
        Rule { allow, app: String::from(app), dir: Dir::Out, host: String::from(host), ports, proto: Proto::Any, hours: None, expires: Expiry::Never, hits: 0 }
    }

    /// "Allow chrome.exe to example.com:443 tcp 09:00-17:00 (until restart)".
    pub fn describe(&self) -> String {
        let mut t = format!("{} {} {} {}", if self.allow { "allow" } else { "block" }, self.app, if self.dir == Dir::Out { "->" } else if self.dir == Dir::In { "<-" } else { "<->" }, self.host);
        match self.ports {
            Some((a, b)) if a == b => t.push_str(&format!(":{a}")),
            Some((a, b)) => t.push_str(&format!(":{a}-{b}")),
            None => {}
        }
        match self.proto {
            Proto::Tcp => t.push_str(" tcp"),
            Proto::Udp => t.push_str(" udp"),
            Proto::Any => {}
        }
        if let Some((a, b)) = self.hours {
            t.push_str(&format!(" {}-{}", hhmm(a), hhmm(b)));
        }
        match self.expires {
            Expiry::Never => {}
            Expiry::Restart => t.push_str(" (until restart)"),
            Expiry::Hour(at) => t.push_str(&format!(" ({} min left)", at.saturating_sub(crate::time::uptime_ms()) / 60_000 + 1)),
        }
        t
    }
}

#[derive(Clone)]
pub struct Event {
    /// FAT date and time.
    pub at: (u16, u16),
    pub app: String,
    pub what: String,
    pub blocked: bool,
}

/// An open connection, for the connections list.
#[allow(dead_code)] // fields for Settings > Firewall
#[derive(Clone)]
pub struct Conn {
    /// TCP connection id (for `cut`); 0 for UDP.
    pub id: u64,
    pub app: String,
    /// The name it was looked up as, else the address.
    pub host: String,
    pub ip: [u8; 4],
    pub port: u16,
    pub proto: Proto,
    pub state: &'static str,
    pub tx: u64,
    pub rx: u64,
    pub secs: u32,
}

/// What a program did on the network since start-up.
#[derive(Clone)]
pub struct AppNet {
    pub app: String,
    pub mode: AppMode,
    /// Places it went (newest last, at most 20).
    pub hosts: Vec<String>,
    pub bytes: u64,
    pub attempts: u32,
    pub blocked: u32,
}

/// A threat / tracker list and where it came from.
#[allow(dead_code)] // fields for Settings > Firewall
#[derive(Clone)]
pub struct Feed {
    pub name: &'static str,
    pub source: String,
    /// "YYYY-MM-DD HH:MM" (UTC) from the file's header, or "built in".
    pub updated: String,
    pub entries: usize,
    /// Found on the stick (false: missing, using what's built in or nothing).
    pub ok: bool,
}

// ---- State ---------------------------------------------------------------------------------

struct Lists {
    loaded: bool,
    /// Lower-case names (trackers; malware names).
    trackers: BTreeSet<String>,
    bad_names: BTreeSet<String>,
    /// Malware names as sorted 8-byte hashes (first 8 bytes of SHA-1 of the name,
    /// little endian), straight from \ZARUS\THREATDN.TXT in its compact form.
    bad_hashes: &'static [u8],
    /// The same, made at start-up from a list in the plain text form (one allocation:
    /// hundreds of thousands of small ones would slow every later kernel allocation).
    bad_hash_vec: Vec<u64>,
    /// (network, mask) of known bad addresses.
    bad_ips: Vec<(u32, u32)>,
    feeds: Vec<Feed>,
}

struct ConnInfo {
    app: String,
    host: String,
    tx: u64,
    rx: u64,
}

struct State {
    loaded: bool,
    rules: Vec<Rule>,
    lists: Lists,
    /// Address -> names it was looked up as (for rules by name at connect time).
    names: BTreeMap<[u8; 4], Vec<String>>,
    log: VecDeque<Event>,
    /// Network (Wi-Fi name, or "Ethernet") -> profile.
    profiles: BTreeMap<String, Profile>,
    /// Lower-case program name -> mode.
    app_modes: BTreeMap<String, AppMode>,
    apps: BTreeMap<String, AppNet>,
    /// TCP connection id -> who opened it.
    conns: BTreeMap<u64, ConnInfo>,
    /// (app, ip, port) -> (bytes, last uptime ms) for UDP.
    udp: BTreeMap<(String, [u8; 4], u16), (u64, u64)>,
    /// Blocked per hour of today, and which day that is.
    hourly: [u32; 24],
    hourly_day: u16,
}

static STATE: Mutex<State> = Mutex::new(State {
    loaded: false,
    rules: Vec::new(),
    lists: Lists { loaded: false, trackers: BTreeSet::new(), bad_names: BTreeSet::new(), bad_hashes: &[], bad_hash_vec: Vec::new(), bad_ips: Vec::new(), feeds: Vec::new() },
    names: BTreeMap::new(),
    log: VecDeque::new(),
    profiles: BTreeMap::new(),
    app_modes: BTreeMap::new(),
    apps: BTreeMap::new(),
    conns: BTreeMap::new(),
    udp: BTreeMap::new(),
    hourly: [0; 24],
    hourly_day: 0,
});
static MODE: AtomicU8 = AtomicU8::new(0);
/// Trackers, malware, stealth on; local network and bare addresses off.
static OPT_ON: [AtomicBool; 5] = [AtomicBool::new(true), AtomicBool::new(true), AtomicBool::new(true), AtomicBool::new(false), AtomicBool::new(false)];
/// Notify when a program is blocked (default on).
static NOTIFY: AtomicBool = AtomicBool::new(true);
/// Panic button: no new outgoing connections at all.
static BLOCK_NEW: AtomicBool = AtomicBool::new(false);
pub static BLOCKED_IN: AtomicU64 = AtomicU64::new(0);
pub static BLOCKED_OUT: AtomicU64 = AtomicU64::new(0);
pub static TRACKERS_BLOCKED: AtomicU64 = AtomicU64::new(0);
pub static MALWARE_BLOCKED: AtomicU64 = AtomicU64::new(0);
/// Bumped on every change (a Settings page can redraw when it moves).
pub static GENERATION: AtomicU32 = AtomicU32::new(0);

fn with<R>(f: impl FnOnce(&mut State) -> R) -> R {
    interrupts::without_interrupts(|| f(&mut STATE.lock()))
}

fn changed() {
    GENERATION.fetch_add(1, Ordering::Relaxed);
}

fn ip_str(ip: [u8; 4]) -> String {
    format!("{}.{}.{}.{}", ip[0], ip[1], ip[2], ip[3])
}

fn hhmm(m: u16) -> String {
    format!("{:02}:{:02}", m / 60, m % 60)
}

fn parse_hhmm(s: &str) -> Option<u16> {
    let (h, m) = s.split_once(':')?;
    let (h, m): (u16, u16) = (h.parse().ok()?, m.parse().ok()?);
    (h < 24 && m < 60).then_some(h * 60 + m)
}

/// Local minute of the day (the RTC holds local time).
fn minute_now() -> u16 {
    let (_, t) = crate::fat::now_fat();
    (t >> 11) * 60 + ((t >> 5) & 63)
}

fn in_window((a, b): (u16, u16), m: u16) -> bool {
    if a <= b {
        a <= m && m < b
    } else {
        m >= a || m < b
    }
}

/// 10/8, 172.16/12, 192.168/16, 100.64/10 (carrier NAT), link-local, loopback, 0/8.
fn is_local(ip: [u8; 4]) -> bool {
    matches!(ip, [10, ..] | [127, ..] | [0, ..] | [169, 254, ..] | [192, 168, ..]) || (ip[0] == 172 && (16..32).contains(&ip[1])) || (ip[0] == 100 && (64..128).contains(&ip[1]))
}

/// Built-in tracker names, used when \ZARUS\TRACKERS.TXT is missing.
const DEFAULT_TRACKERS: &[&str] = &[
    "doubleclick.net",
    "google-analytics.com",
    "googletagmanager.com",
    "googlesyndication.com",
    "googleadservices.com",
    "app-measurement.com",
    "scorecardresearch.com",
    "quantserve.com",
    "hotjar.com",
    "mixpanel.com",
    "segment.io",
    "amplitude.com",
    "adnxs.com",
    "criteo.com",
    "taboola.com",
    "outbrain.com",
    "branch.io",
    "appsflyer.com",
    "adjust.com",
    "crashlytics.com",
];

/// Header line `# key: value` of a list file.
fn header(text: &str, key: &str) -> Option<String> {
    text.lines().take(20).find_map(|l| {
        let l = l.strip_prefix('#')?.trim();
        let (k, v) = l.split_once(':')?;
        k.trim().eq_ignore_ascii_case(key).then(|| String::from(v.trim()))
    })
}

/// Entries of a list file: first word of each line, `#` / `;` comments dropped,
/// hosts-file style `0.0.0.0 name` taken as `name`.
fn entries(text: &str) -> impl Iterator<Item = &str> {
    text.lines().filter_map(|l| {
        let l = l.split(['#', ';']).next().unwrap_or("").trim();
        let mut w = l.split_whitespace();
        let first = w.next()?;
        let e = if matches!(first, "0.0.0.0" | "127.0.0.1") { w.next()? } else { first };
        (!e.is_empty()).then_some(e)
    })
}

/// Read the lists (hundreds of thousands of names) with interrupts on and no lock
/// held, then put them in place. Every check calls this first.
fn ensure_lists() {
    // Built on a thread of its own (hashing hundreds of thousands of names takes a
    // moment): callers never wait, the lists simply apply once they are ready.
    static STARTED: AtomicBool = AtomicBool::new(false);
    if with(|s| s.lists.loaded) || STARTED.swap(true, Ordering::SeqCst) {
        return;
    }
    let _ = crate::sched::spawn(build_and_install_lists);
}

/// The tracker or threat lists changed on the stick (an update without a restart):
/// build them again and swap them in.
pub fn reload_lists() {
    let _ = crate::sched::spawn(|| {
        let mut l = Lists { loaded: false, trackers: BTreeSet::new(), bad_names: BTreeSet::new(), bad_hashes: &[], bad_hash_vec: Vec::new(), bad_ips: Vec::new(), feeds: Vec::new() };
        build_lists(&mut l);
        l.loaded = true;
        with(|s| s.lists = l);
    });
}

fn build_and_install_lists() {
    let mut l = Lists { loaded: false, trackers: BTreeSet::new(), bad_names: BTreeSet::new(), bad_hashes: &[], bad_hash_vec: Vec::new(), bad_ips: Vec::new(), feeds: Vec::new() };
    build_lists(&mut l);
    l.loaded = true;
    with(|s| {
        if !s.lists.loaded {
            s.lists = l;
        }
    });
}

/// Under the lock: the lists are already there (ensure_lists ran); if not, nothing is
/// blocked by them this time rather than parsing with interrupts off.
fn load_lists(_l: &mut Lists) {}

fn build_lists(l: &mut Lists) {
    use crate::sysfiles::{get, THREATDN, THREATIP, TRACKERS};
    // Trackers.
    let (source, updated, ok) = match get(TRACKERS) {
        Some(b) => {
            let t = String::from_utf8_lossy(b);
            for e in entries(&t) {
                if e.contains('.') {
                    l.trackers.insert(e.trim_end_matches('.').to_ascii_lowercase());
                }
            }
            (header(&t, "source").unwrap_or_else(|| String::from("Zarus OS tracker list")), header(&t, "updated").unwrap_or_default(), true)
        }
        None => {
            l.trackers.extend(DEFAULT_TRACKERS.iter().map(|s| String::from(*s)));
            (String::from("built in"), String::from("built in"), false)
        }
    };
    l.feeds.push(Feed { name: "Trackers", source, updated, entries: l.trackers.len(), ok });
    // Bad addresses.
    let mut feed = Feed { name: "Malware addresses", source: String::from("none: run `python tools/zarus.py feeds` on the PC"), updated: String::new(), entries: 0, ok: false };
    if let Some(b) = get(THREATIP) {
        let t = String::from_utf8_lossy(b);
        for e in entries(&t) {
            let (a, bits) = e.split_once('/').map_or((e, 32), |(a, b)| (a, b.parse().unwrap_or(33)));
            if let (Some(ip), true) = (crate::inet::parse_ip(a), bits <= 32 && bits >= 8) {
                let mask = u32::MAX << (32 - bits);
                l.bad_ips.push((u32::from_be_bytes(ip) & mask, mask));
            }
        }
        feed = Feed { name: "Malware addresses", source: header(&t, "source").unwrap_or_default(), updated: header(&t, "updated").unwrap_or_default(), entries: l.bad_ips.len(), ok: true };
    }
    l.feeds.push(feed);
    // Bad names.
    let mut feed = Feed { name: "Malware sites", source: String::from("none: run `python tools/zarus.py feeds` on the PC"), updated: String::new(), entries: 0, ok: false };
    if let Some(b) = get(THREATDN) {
        if b.starts_with(b"# LZDH1\n") {
            // Compact form: text header up to "#END\n", padding to 8 bytes, hashes.
            let end = b.windows(5).position(|w| w == b"#END\n").map_or(b.len(), |p| p + 5);
            let t = String::from_utf8_lossy(&b[..end]);
            let start = end.next_multiple_of(8).min(b.len());
            let hashes = &b[start..];
            l.bad_hashes = &hashes[..hashes.len() / 8 * 8];
            feed = Feed { name: "Malware sites", source: header(&t, "source").unwrap_or_default(), updated: header(&t, "updated").unwrap_or_default(), entries: l.bad_hashes.len() / 8, ok: true };
        } else {
            let t = String::from_utf8_lossy(b);
            let mut v: Vec<u64> = Vec::with_capacity(b.len() / 16);
            let mut name = [0u8; 253];
            for e in entries(&t) {
                let e = e.trim_end_matches('.');
                if e.len() > name.len() {
                    continue;
                }
                let n = &mut name[..e.len()];
                n.copy_from_slice(e.as_bytes());
                n.make_ascii_lowercase();
                let Ok(n) = core::str::from_utf8(n) else { continue };
                if valid_host(n) && !SHARED.contains(&n) {
                    v.push(name_hash(n));
                }
            }
            v.sort_unstable();
            v.dedup();
            v.shrink_to_fit();
            feed = Feed { name: "Malware sites", source: header(&t, "source").unwrap_or_default(), updated: header(&t, "updated").unwrap_or_default(), entries: v.len(), ok: true };
            l.bad_hash_vec = v;
        }
    }
    l.feeds.push(feed);
}

/// Hosting services where anyone can have a site: a listed name under them blocks
/// only that site (and below), never the whole service, and they are never listed
/// themselves. Keep in step with SHARED_HOSTS in tools/zarus.py.
pub const SHARED: &[&str] = &[
    "sites.google.com", "docs.google.com", "drive.google.com", "storage.googleapis.com", "translate.goog", "appspot.com",
    "blogspot.com", "github.io", "githubusercontent.com", "gitlab.io", "firebaseapp.com", "web.app", "pages.dev", "workers.dev",
    "r2.dev", "netlify.app", "vercel.app", "herokuapp.com", "glitch.me", "azurewebsites.net", "blob.core.windows.net",
    "web.core.windows.net", "s3.amazonaws.com", "cloudfront.net", "dropbox.com", "dl.dropboxusercontent.com", "onedrive.live.com",
    "1drv.ms", "sharepoint.com", "ipfs.io", "dweb.link", "cloudflare-ipfs.com", "gateway.pinata.cloud", "weebly.com",
    "weeblysite.com", "wixsite.com", "000webhostapp.com", "wordpress.com", "ngrok.io", "ngrok-free.app", "duckdns.org",
];

/// Well-known services that threat lists have named by mistake: they and every name
/// below them are never taken for malware sites (trackers are still blocked). Netflix's
/// video servers (*.oca.nflxvideo.net, *.ftl.nflxvideo.net) were blocked as malware on
/// 2026-12-30. Keep in step with NEVER_MALWARE in tools/zarus.py.
pub const NEVER_MALWARE: &[&str] = &["netflix.com", "netflix.net", "nflxvideo.net", "nflxso.net", "nflximg.net", "nflximg.com", "nflxext.com"];

/// Is `name` one of NEVER_MALWARE or below one?
fn never_malware(name: &str) -> bool {
    NEVER_MALWARE.iter().any(|g| name == *g || name.strip_suffix(g).is_some_and(|r| r.ends_with('.')))
}

/// A host name made of letters, digits, '-' and '_' labels, with at least one dot.
fn valid_host(n: &str) -> bool {
    n.len() <= 253
        && n.contains('.')
        && n.split('.').all(|l| !l.is_empty() && l.len() <= 63 && !l.starts_with('-') && !l.ends_with('-') && l.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_'))
}

fn name_hash(n: &str) -> u64 {
    let h = crate::crypto::sha1(n.as_bytes());
    u64::from_le_bytes(h[..8].try_into().unwrap())
}

fn in_hashes(hashes: &[u8], h: u64) -> bool {
    let (mut lo, mut hi) = (0usize, hashes.len() / 8);
    while lo < hi {
        let mid = (lo + hi) / 2;
        let v = u64::from_le_bytes(hashes[mid * 8..mid * 8 + 8].try_into().unwrap());
        match v.cmp(&h) {
            core::cmp::Ordering::Equal => return true,
            core::cmp::Ordering::Less => lo = mid + 1,
            core::cmp::Ordering::Greater => hi = mid,
        }
    }
    false
}

/// Is `name` a malware site: it or a name above it listed, stopping at a shared
/// hosting service (so `evil.github.io` doesn't take all of github.io with it).
fn malware_name(l: &Lists, name: &str) -> bool {
    if never_malware(name) {
        return false;
    }
    let mut n = name;
    loop {
        if SHARED.contains(&n) {
            return false;
        }
        let h = || name_hash(n);
        if l.bad_names.contains(n) || (!l.bad_hashes.is_empty() && in_hashes(l.bad_hashes, h())) || (!l.bad_hash_vec.is_empty() && l.bad_hash_vec.binary_search(&h()).is_ok()) {
            return true;
        }
        match n.split_once('.') {
            Some((_, rest)) if rest.contains('.') => n = rest,
            _ => return false,
        }
    }
}

/// Is `name` or a name above it (`example.com` for `a.b.example.com`) in `set`?
fn listed(set: &BTreeSet<String>, name: &str) -> bool {
    let mut n = name;
    loop {
        if set.contains(n) {
            return true;
        }
        match n.split_once('.') {
            Some((_, rest)) if rest.contains('.') => n = rest,
            _ => return false,
        }
    }
}

fn bad_ip(l: &Lists, ip: [u8; 4]) -> bool {
    let v = u32::from_be_bytes(ip);
    l.bad_ips.iter().any(|&(net, mask)| v & mask == net)
}

/// Read FIREWALL.BIN once (when the stick is there). Not under the state lock.
fn load() {
    if with(|s| s.loaded) {
        return;
    }
    let data = crate::files::stick().and_then(|(disk, start)| crate::fat::Volume::open_at(disk, start).ok()).and_then(|v| v.read_path(FILE).ok().flatten());
    with(|s| {
        if s.loaded {
            return;
        }
        s.loaded = true;
        let Some(data) = data else { return };
        for line in String::from_utf8_lossy(&data).lines() {
            let f: Vec<&str> = line.split('\t').collect();
            let num = |k: usize| f.get(k).and_then(|v| v.parse::<u16>().ok());
            match f.as_slice() {
                // Old format (one port).
                ["R", a, app, host, port] => {
                    let p = port.parse::<u16>().ok().filter(|&p| p != 0);
                    s.rules.push(Rule::new(*a == "allow", app, host, p.map(|p| (p, p))));
                }
                ["R2", a, app, host, _, _, proto, _, _, ..] => {
                    let mut r = Rule::new(*a == "allow", app, host, None);
                    r.dir = match f.get(9).copied() {
                        Some("in") => Dir::In,
                        Some("both") => Dir::Both,
                        _ => Dir::Out,
                    };
                    if let (Some(p1), Some(p2)) = (num(4), num(5)) {
                        r.ports = (p1 != 0).then_some((p1, p2.max(p1)));
                    }
                    r.proto = match *proto {
                        "tcp" => Proto::Tcp,
                        "udp" => Proto::Udp,
                        _ => Proto::Any,
                    };
                    if let (Some(h1), Some(h2)) = (num(7), num(8)) {
                        r.hours = (h1 < 1440 && h2 < 1440).then_some((h1, h2));
                    }
                    s.rules.push(r);
                }
                ["T", on] => OPT_ON[Opt::Trackers as usize].store(*on != "0", Ordering::Relaxed),
                ["N", on] => NOTIFY.store(*on != "0", Ordering::Relaxed),
                ["M", m] => MODE.store(m.parse().unwrap_or(0).min(2), Ordering::Relaxed),
                ["O", k, on] => {
                    if let Some(o) = k.parse::<usize>().ok().and_then(|k| OPT_ON.get(k)) {
                        o.store(*on != "0", Ordering::Relaxed);
                    }
                }
                ["P", net, p] => {
                    s.profiles.insert(String::from(*net), if *p == "trusted" { Profile::Trusted } else { Profile::Public });
                }
                ["A", app, m, _, _] => {
                    let mode = match *m {
                        "allow" => AppMode::Allow,
                        "ask" => AppMode::Ask,
                        "block" => AppMode::Block,
                        _ => AppMode::Hours(num(3).unwrap_or(0).min(1439), num(4).unwrap_or(0).min(1439)),
                    };
                    s.app_modes.insert(String::from(*app), mode);
                }
                _ => {}
            }
        }
    });
}

/// Write FIREWALL.BIN (on its own thread: callers may hold locks).
fn save() {
    changed();
    let _ = crate::sched::spawn(|| {
        let text = with(|s| {
            let mut t = format!("T\t{}\nN\t{}\nM\t{}\n", OPT_ON[0].load(Ordering::Relaxed) as u8, NOTIFY.load(Ordering::Relaxed) as u8, MODE.load(Ordering::Relaxed));
            for (k, o) in OPT_ON.iter().enumerate() {
                t.push_str(&format!("O\t{k}\t{}\n", o.load(Ordering::Relaxed) as u8));
            }
            for (net, p) in &s.profiles {
                t.push_str(&format!("P\t{net}\t{}\n", if *p == Profile::Trusted { "trusted" } else { "public" }));
            }
            for (app, m) in &s.app_modes {
                let (w, a, b) = match *m {
                    AppMode::Allow => ("allow", 0, 0),
                    AppMode::Ask => ("ask", 0, 0),
                    AppMode::Block => ("block", 0, 0),
                    AppMode::Hours(a, b) => ("hours", a, b),
                };
                t.push_str(&format!("A\t{app}\t{w}\t{a}\t{b}\n"));
            }
            for r in s.rules.iter().filter(|r| r.expires == Expiry::Never) {
                let (p1, p2) = r.ports.unwrap_or((0, 0));
                let (h1, h2) = r.hours.unwrap_or((9999, 9999));
                let proto = match r.proto {
                    Proto::Tcp => "tcp",
                    Proto::Udp => "udp",
                    Proto::Any => "any",
                };
                let dir = match r.dir {
                    Dir::Out => "out",
                    Dir::In => "in",
                    Dir::Both => "both",
                };
                t.push_str(&format!("R2\t{}\t{}\t{}\t{p1}\t{p2}\t{proto}\t{h1}\t{h2}\t{dir}\n", if r.allow { "allow" } else { "block" }, r.app, r.host));
            }
            t
        });
        static ONE: Mutex<()> = Mutex::new(());
        let _one = ONE.lock();
        if let Some((disk, start)) = crate::files::stick() {
            if let Ok(v) = crate::fat::Volume::open_at(disk, start) {
                if let Err(e) = v.write_path(FILE, text.as_bytes()) {
                    crate::println!("firewall: couldn't save: {e}");
                }
            }
        }
    });
}

fn push_log(s: &mut State, app: &str, what: String, blocked: bool) -> bool {
    // One notice per program and destination in a row.
    let fresh = !s.log.back().is_some_and(|e| e.app == app && e.what == what);
    let at = crate::fat::now_fat();
    s.log.push_back(Event { at, app: String::from(app), what, blocked });
    while s.log.len() > LOG_KEEP {
        s.log.pop_front();
    }
    if blocked {
        if s.hourly_day != at.0 {
            s.hourly = [0; 24];
            s.hourly_day = at.0;
        }
        s.hourly[((at.1 >> 11) as usize).min(23)] += 1;
    }
    fresh
}

fn log(app: &str, what: String, blocked: bool) {
    let shown = what.clone();
    let fresh = with(|s| {
        if blocked && !app.is_empty() {
            if let Some(a) = s.apps.get_mut(&app.to_ascii_lowercase()) {
                a.blocked += 1;
            }
        }
        push_log(s, app, what, blocked)
    });
    changed();
    if blocked && fresh && NOTIFY.load(Ordering::Relaxed) && !app.is_empty() {
        crate::desktop::notify(None, "Firewall", &format!("Blocked {} from reaching {shown}.", crate::desktop::shown_app(app)));
    }
}

fn blocked(app: &str, what: String) -> bool {
    BLOCKED_OUT.fetch_add(1, Ordering::Relaxed);
    log(app, what, true);
    false
}

/// Is `name` (lower case) `pattern` or under it (`www.example.com` under `example.com`)?
fn under(name: &str, pattern: &str) -> bool {
    let pattern = pattern.trim_start_matches("*.");
    name == pattern || (name.len() > pattern.len() && name.ends_with(pattern) && name.as_bytes()[name.len() - pattern.len() - 1] == b'.')
}

fn ip_matches(ip: [u8; 4], pattern: &str) -> bool {
    let (addr, bits) = pattern.split_once('/').map_or((pattern, 32), |(a, b)| (a, b.parse().unwrap_or(33)));
    let Some(net) = crate::inet::parse_ip(addr) else { return false };
    if bits > 32 {
        return false;
    }
    let mask = if bits == 0 { 0 } else { u32::MAX << (32 - bits) };
    u32::from_be_bytes(ip) & mask == u32::from_be_bytes(net) & mask
}

/// The rule for `app` going to `names` / `ip` on `port` (first live match); counts a hit.
fn rule_for(s: &mut State, app: &str, names: &[String], ip: Option<[u8; 4]>, port: Option<u16>, proto: Proto) -> Option<Rule> {
    let now = crate::time::uptime_ms();
    s.rules.retain(|r| !matches!(r.expires, Expiry::Hour(t) if t <= now));
    let m = minute_now();
    let r = s.rules.iter_mut().find(|r| {
        r.dir != Dir::In
            && (r.app == "*" || r.app.eq_ignore_ascii_case(app))
            && (r.ports.is_none() || port.is_none_or(|p| r.ports.is_some_and(|(a, b)| a <= p && p <= b)))
            && (r.proto == Proto::Any || proto == Proto::Any || r.proto == proto)
            && r.hours.is_none_or(|h| in_window(h, m))
            && (r.host == "*" || names.iter().any(|n| under(n, &r.host.to_ascii_lowercase())) || ip.is_some_and(|ip| ip_matches(ip, &r.host)))
    })?;
    r.hits += 1;
    Some(r.clone())
}

fn note_app(s: &mut State, app: &str, host: &str) {
    let a = s.apps.entry(app.to_ascii_lowercase()).or_insert_with(|| AppNet { app: String::from(app), mode: AppMode::Allow, hosts: Vec::new(), bytes: 0, attempts: 0, blocked: 0 });
    a.attempts += 1;
    if !a.hosts.iter().any(|h| h == host) {
        a.hosts.push(String::from(host));
        if a.hosts.len() > 20 {
            a.hosts.remove(0);
        }
    }
}

// ---- Checks (network stack and Winsock) ----------------------------------------------------

/// Stealth: send nothing back to unexpected packets.
pub fn stealth() -> bool {
    option(Opt::Stealth)
}

/// Name lookup (all programs and the OS): is `name` a tracker or a malware site?
/// Blocked ones are logged. (Called before asking DNS.)
pub fn tracker(name: &str) -> bool {
    ensure_lists();
    let name = name.trim_end_matches('.').to_ascii_lowercase();
    let (t_on, m_on) = (option(Opt::Trackers), option(Opt::Malware));
    if !t_on && !m_on {
        return false;
    }
    let (t, m) = with(|s| {
        load_lists(&mut s.lists);
        (t_on && listed(&s.lists.trackers, &name), m_on && malware_name(&s.lists, &name))
    });
    let app = crate::user::net_name();
    if m {
        MALWARE_BLOCKED.fetch_add(1, Ordering::Relaxed);
        log(&app, format!("{name} (malware site)"), true);
    } else if t {
        TRACKERS_BLOCKED.fetch_add(1, Ordering::Relaxed);
        log(&app, format!("{name} (tracker)"), true);
    }
    t || m
}

/// Names that may point at local addresses (the router, printers, `.local` devices).
fn local_name(name: &str) -> bool {
    !name.contains('.') || [".local", ".lan", ".home", ".home.arpa", ".internal", ".box", ".router", ".localdomain"].iter().any(|s| name.ends_with(s))
}

/// A DNS answer for `name`: drop known malware addresses and, for public names, local
/// addresses (DNS rebinding). False: nothing is left, treat the name as not found.
pub fn answer_ok(name: &str, ips: &mut Vec<[u8; 4]>) -> bool {
    ensure_lists();
    let before = ips.len();
    let malware = option(Opt::Malware) && !never_malware(&name.trim_end_matches('.').to_ascii_lowercase());
    let bad = with(|s| {
        load_lists(&mut s.lists);
        if malware {
            ips.retain(|ip| !bad_ip(&s.lists, *ip));
        }
        before - ips.len()
    });
    if bad > 0 {
        MALWARE_BLOCKED.fetch_add(1, Ordering::Relaxed);
        log(&crate::user::net_name(), format!("{name} (known malware address)"), true);
    }
    if !local_name(name) {
        let n = ips.len();
        ips.retain(|ip| !is_local(*ip));
        if ips.len() < n {
            log(&crate::user::net_name(), format!("{name} pointed at a local address (DNS rebinding)"), true);
        }
    }
    !ips.is_empty() || before == 0
}

/// A name was looked up and gave these addresses (so rules by name work later).
pub fn resolved(name: &str, ips: &[[u8; 4]]) {
    let name = name.trim_end_matches('.').to_ascii_lowercase();
    with(|s| {
        for ip in ips {
            let v = s.names.entry(*ip).or_default();
            if !v.contains(&name) {
                v.push(name.clone());
                if v.len() > 8 {
                    v.remove(0);
                }
            }
        }
        if s.names.len() > 4096 {
            s.names.clear();
        }
    });
}

/// May program `app` look up `name`? (Rules by name; checked before asking DNS.)
pub fn may_lookup(app: &str, name: &str) -> bool {
    load();
    if BLOCK_NEW.load(Ordering::Relaxed) {
        return blocked(app, format!("{name} (all new connections blocked)"));
    }
    let n = [name.trim_end_matches('.').to_ascii_lowercase()];
    match with(|s| rule_for(s, app, &n, None, None, Proto::Any)) {
        Some(r) if !r.allow && r.ports.is_none() && r.proto == Proto::Any => blocked(app, n[0].clone()),
        _ => true,
    }
}

/// The current network's name for profiles: the Wi-Fi network, else "Ethernet".
pub fn network() -> String {
    crate::wifi::current_ssid().unwrap_or_else(|| String::from("Ethernet"))
}

/// Would `app` be asked about before it may reach one of `hosts`? (For what the system does
/// by itself: a question comes when somebody taps something, never out of nowhere.)
pub fn would_ask(app: &str, hosts: &[&str]) -> bool {
    load();
    with(|s| {
        let asks = match s.app_modes.get(&app.to_ascii_lowercase()).copied().unwrap_or(AppMode::Allow) {
            AppMode::Ask => true,
            AppMode::Block => false,
            _ => mode() == Mode::Ask,
        };
        asks && hosts.iter().any(|h| rule_for(s, app, &[String::from(*h)], None, Some(443), Proto::Tcp).is_none())
    })
}

/// Ask the person about `app` going to `shown`. True: allowed (and remembered when
/// they said always).
fn ask(app: &str, shown: &str, host_rule: &str) -> bool {
    // A web browser reaches a new site with nearly every page: asked site by site it
    // would ask without end (Brave on the Surface: 20 questions in two minutes). So a
    // browser is asked once about the internet as a whole; trackers and malware sites
    // are still blocked by name (blocked_name) whatever the answer.
    let browser = crate::nt::profiles::is_browser(app) || app.eq_ignore_ascii_case("browser.exe");
    let host_rule = if browser { "*" } else { host_rule };
    // The system's own updates come from a few places of GitHub's and nowhere else
    // (sysupdate.rs): one answer for these. (A program that only has that name asks from a
    // process of its own.)
    let updates = app == crate::user::playnet::UPDATES && crate::user::net_name().is_empty();
    let mut places = alloc::vec![host_rule];
    if updates {
        places.extend(crate::store::HOSTS.iter().filter(|h| **h != host_rule));
    }
    static ANSWER: AtomicU32 = AtomicU32::new(9);
    static ASKING: Mutex<()> = Mutex::new(());
    let _one = ASKING.lock();
    // Answered while we waited for the question before ours?
    if let Some(r) = with(|s| rule_for(s, app, &[String::from(host_rule)], None, None, Proto::Any)) {
        return r.allow;
    }
    // A browser the person already lets use the internet "Always" (Settings > Privacy)
    // isn't asked a second time here: an unanswered question holds every page it
    // loads, and Brave on the Surface sat stuck behind one (2026-12-30).
    if browser && crate::privacy::mode(app, crate::privacy::NETWORK) == crate::privacy::ALWAYS {
        add_rule(Rule::new(true, app, host_rule, None));
        crate::println!("firewall: {app} may use the internet (Always in Privacy); trackers and malware sites stay blocked");
        return true;
    }
    ANSWER.store(9, Ordering::SeqCst);
    if crate::power::asleep() {
        crate::power::wake_soon();
    }
    crate::idle::activity();
    let name = crate::desktop::shown_app(app);
    let (title, body) = if browser {
        (
            format!("\"{name}\" wants to use the internet (first {shown})"),
            "Firewall: this is a web browser, so the answer is for every site. Allow Once (for an hour), Always Allow, or Don't Allow. Trackers and malware sites stay blocked.",
        )
    } else if updates {
        (
            format!("\"{name}\" wants to look at GitHub for new versions of {}", crate::OS_NAME),
            "Firewall: the answer is for the places updates come from, nothing else. Allow Once (for an hour), Allow Always, or Don't Allow.",
        )
    } else {
        (format!("\"{name}\" wants to connect to {shown}"), "Firewall: Allow Once (for an hour), Always Allow, or Don't Allow (blocks it from now on).")
    };
    crate::desktop::ask_permission(&title, body, crate::privacy::NETWORK, |k| ANSWER.store(k as u32, Ordering::SeqCst));
    let until = crate::time::uptime_ms() + 60_000;
    let mut k = 9;
    while crate::time::uptime_ms() < until {
        k = ANSWER.load(Ordering::SeqCst);
        if k != 9 {
            break;
        }
        crate::sched::sleep_ms(50);
    }
    match k {
        0..=2 => {
            for host in places {
                let mut r = Rule::new(k != 2, app, host, None);
                if k == 0 {
                    r.expires = Expiry::Hour(crate::time::uptime_ms() + 3_600_000);
                }
                add_rule(r);
            }
            k != 2
        }
        _ => {
            crate::desktop::close_permission();
            false
        }
    }
}

/// May program `app` connect (tcp) / send (udp) to `ip`:`port`?
pub fn may_connect(app: &str, ip: [u8; 4], port: u16, tcp: bool) -> bool {
    ensure_lists();
    load();
    let proto = if tcp { Proto::Tcp } else { Proto::Udp };
    let net = network();
    let (names, rule, bad, profile, app_mode) = with(|s| {
        load_lists(&mut s.lists);
        let names = s.names.get(&ip).cloned().unwrap_or_default();
        let rule = rule_for(s, app, &names, Some(ip), Some(port), proto);
        let bad = option(Opt::Malware) && bad_ip(&s.lists, ip);
        let profile = s.profiles.get(&net).copied().unwrap_or(if net == "Ethernet" { Profile::Trusted } else { Profile::Public });
        let app_mode = s.app_modes.get(&app.to_ascii_lowercase()).copied().unwrap_or(AppMode::Allow);
        (names, rule, bad, profile, app_mode)
    });
    let host = names.first().cloned().unwrap_or_else(|| ip_str(ip));
    let shown = format!("{host} port {port}");
    with(|s| note_app(s, app, &host));
    if BLOCK_NEW.load(Ordering::Relaxed) {
        return blocked(app, format!("{shown} (all new connections blocked)"));
    }
    if bad {
        MALWARE_BLOCKED.fetch_add(1, Ordering::Relaxed);
        return blocked(app, format!("{shown} (known malware address)"));
    }
    if let Some(r) = rule {
        return r.allow || blocked(app, shown);
    }
    if is_local(ip) && ip[0] != 127 && (option(Opt::BlockLan) || profile == Profile::Public) {
        return blocked(app, format!("{shown} (local network; {net} is {})", if profile == Profile::Public { "public" } else { "blocked" }));
    }
    if option(Opt::BlockBareIp) && names.is_empty() && !is_local(ip) {
        return blocked(app, format!("{shown} (address never looked up)"));
    }
    match app_mode {
        AppMode::Block => return blocked(app, format!("{shown} ({app} is blocked)")),
        AppMode::Hours(a, b) if !in_window((a, b), minute_now()) => return blocked(app, format!("{shown} (allowed {}-{} only)", hhmm(a), hhmm(b))),
        AppMode::Ask => return ask(app, &shown, &host) || blocked(app, shown),
        _ => {}
    }
    match mode() {
        Mode::Allow => true,
        Mode::Lockdown => blocked(app, format!("{shown} (lockdown)")),
        Mode::Ask => ask(app, &shown, &host) || blocked(app, shown),
    }
}

/// A program's TCP connection was opened (after may_connect said yes).
pub fn opened_tcp(app: &str, id: u64, ip: [u8; 4], _port: u16) {
    with(|s| {
        let host = s.names.get(&ip).and_then(|n| n.first().cloned()).unwrap_or_else(|| ip_str(ip));
        s.conns.insert(id, ConnInfo { app: String::from(app), host, tx: 0, rx: 0 });
    });
    changed();
}

/// A program closed its TCP connection: count its bytes for the program.
pub fn closed_tcp(id: u64) {
    let Some(&(_, _, _, _, tx, rx, _)) = crate::inet::tcp_list().iter().find(|c| c.0 == id) else { return };
    with(|s| {
        if let Some(c) = s.conns.remove(&id) {
            if let Some(a) = s.apps.get_mut(&c.app.to_ascii_lowercase()) {
                a.bytes += tx + rx;
            }
        }
    });
    changed();
}

/// A program sent a UDP packet.
pub fn sent_udp(app: &str, ip: [u8; 4], port: u16, len: usize) {
    with(|s| {
        let now = crate::time::uptime_ms();
        let e = s.udp.entry((String::from(app), ip, port)).or_insert((0, now));
        e.0 += len as u64;
        e.1 = now;
        if let Some(a) = s.apps.get_mut(&app.to_ascii_lowercase()) {
            a.bytes += len as u64;
        }
        if s.udp.len() > 256 {
            s.udp.retain(|_, v| now.saturating_sub(v.1) < 60_000);
        }
    });
}

/// An unexpected connection or packet came in and was refused. (Called with the
/// network stack's lock held.)
pub fn inbound_refused(src: [u8; 4], port: u16, tcp: bool) {
    let n = BLOCKED_IN.fetch_add(1, Ordering::Relaxed);
    // Log the first few and then every 100th (a scan would fill the log otherwise).
    if n < 20 || n % 100 == 0 {
        let what = format!("incoming {} from {} to port {port}", if tcp { "connection" } else { "packet" }, ip_str(src));
        interrupts::without_interrupts(|| {
            if let Some(mut s) = STATE.try_lock() {
                push_log(&mut s, "", what, true);
            }
        });
        changed();
    }
}

// ---- For Settings and the shell ------------------------------------------------------------

pub fn mode() -> Mode {
    match MODE.load(Ordering::Relaxed) {
        1 => Mode::Ask,
        2 => Mode::Lockdown,
        _ => Mode::Allow,
    }
}

pub fn set_mode(m: Mode) {
    load();
    MODE.store(m as u8, Ordering::Relaxed);
    save();
}

/// The current network's profile.
pub fn profile() -> (String, Profile) {
    load();
    let net = network();
    let p = with(|s| s.profiles.get(&net).copied()).unwrap_or(if net == "Ethernet" { Profile::Trusted } else { Profile::Public });
    (net, p)
}

pub fn set_profile(net: &str, p: Profile) {
    load();
    with(|s| s.profiles.insert(String::from(net), p));
    save();
}

pub fn option(o: Opt) -> bool {
    OPT_ON[o as usize].load(Ordering::Relaxed)
}

pub fn set_option(o: Opt, on: bool) {
    load();
    OPT_ON[o as usize].store(on, Ordering::Relaxed);
    save();
}

pub fn rules() -> Vec<Rule> {
    load();
    with(|s| s.rules.clone())
}

pub fn add_rule(r: Rule) {
    load();
    with(|s| {
        s.rules.retain(|x| !(x.app == r.app && x.host == r.host && x.ports == r.ports && x.proto == r.proto));
        // Newest first: a new rule wins over older, broader ones.
        s.rules.insert(0, r);
    });
    save();
}

pub fn remove_rule(k: usize) -> bool {
    load();
    let gone = with(|s| (k < s.rules.len()).then(|| s.rules.remove(k)));
    if let Some(r) = &gone {
        // In the log, so that a rule that isn't there any more can be explained.
        crate::println!("[firewall] rule taken away: {} {} -> {}", if r.allow { "allow" } else { "block" }, r.app, r.host);
        save();
    }
    gone.is_some()
}

/// An uninstalled program: drop its rules and its app setting. Returns how many went.
pub fn forget_app(app: &str) -> usize {
    load();
    let n = with(|s| {
        let before = s.rules.len() + s.app_modes.len();
        s.rules.retain(|r| !r.app.eq_ignore_ascii_case(app));
        s.app_modes.remove(&app.to_ascii_lowercase());
        before - s.rules.len() - s.app_modes.len()
    });
    if n > 0 {
        crate::println!("[firewall] {app} is gone, and {n} of its rules and settings");
        save();
    }
    n
}

/// Move rule `from` to place `to` (0 = first, wins over all).
pub fn move_rule(from: usize, to: usize) -> bool {
    load();
    let ok = with(|s| {
        if from >= s.rules.len() {
            return false;
        }
        let r = s.rules.remove(from);
        let to = to.min(s.rules.len());
        s.rules.insert(to, r);
        true
    });
    if ok {
        save();
    }
    ok
}

pub fn events() -> Vec<Event> {
    with(|s| s.log.iter().rev().cloned().collect())
}

/// Open connections of programs (TCP) and UDP traffic in the last minute.
pub fn connections() -> Vec<Conn> {
    let live = crate::inet::tcp_list();
    let now = crate::time::uptime_ms();
    with(|s| {
        // Connections that went away: count their bytes for the program.
        let gone: Vec<u64> = s.conns.keys().filter(|id| !live.iter().any(|l| l.0 == **id)).copied().collect();
        for id in gone {
            if let Some(c) = s.conns.remove(&id) {
                if let Some(a) = s.apps.get_mut(&c.app.to_ascii_lowercase()) {
                    a.bytes += c.tx + c.rx;
                }
            }
        }
        let mut out = Vec::new();
        for &(id, ip, port, state, tx, rx, secs) in &live {
            let Some(c) = s.conns.get_mut(&id) else { continue };
            c.tx = tx;
            c.rx = rx;
            out.push(Conn { id, app: c.app.clone(), host: c.host.clone(), ip, port, proto: Proto::Tcp, state: match state {
                crate::inet::TcpState::SynSent => "Connecting",
                crate::inet::TcpState::Established => "Open",
                crate::inet::TcpState::Closed => "Closed",
                _ => "Closing",
            }, tx, rx, secs });
        }
        for ((app, ip, port), (bytes, last)) in &s.udp {
            if now.saturating_sub(*last) < 60_000 {
                let host = s.names.get(ip).and_then(|n| n.first().cloned()).unwrap_or_else(|| ip_str(*ip));
                out.push(Conn { id: 0, app: app.clone(), host, ip: *ip, port: *port, proto: Proto::Udp, state: "Sent", tx: *bytes, rx: 0, secs: (now.saturating_sub(*last) / 1000) as u32 });
            }
        }
        out
    })
}

/// Cut a TCP connection at once.
pub fn cut(id: u64) -> bool {
    let known = with(|s| s.conns.contains_key(&id));
    if known {
        crate::inet::tcp_abort(id);
        let app = with(|s| s.conns.get(&id).map(|c| (c.app.clone(), c.host.clone())));
        if let Some((app, host)) = app {
            log(&app, format!("{host}: connection cut by you"), true);
        }
    }
    known
}

/// Panic button: block every new outgoing connection (and cut the open ones).
pub fn block_new_all(on: bool) {
    BLOCK_NEW.store(on, Ordering::Relaxed);
    if on {
        let ids: Vec<u64> = with(|s| s.conns.keys().copied().collect());
        for id in ids {
            crate::inet::tcp_abort(id);
        }
    }
    changed();
}

pub fn blocking_new() -> bool {
    BLOCK_NEW.load(Ordering::Relaxed)
}

/// Programs that used the network since start-up, and their modes.
pub fn apps() -> Vec<AppNet> {
    load();
    let _ = connections();
    with(|s| {
        let mut v: Vec<AppNet> = s.apps.values().cloned().collect();
        for (k, m) in &s.app_modes {
            match v.iter_mut().find(|a| a.app.eq_ignore_ascii_case(k)) {
                Some(a) => a.mode = *m,
                None => v.push(AppNet { app: k.clone(), mode: *m, hosts: Vec::new(), bytes: 0, attempts: 0, blocked: 0 }),
            }
        }
        for c in s.conns.values() {
            if let Some(a) = v.iter_mut().find(|a| a.app.eq_ignore_ascii_case(&c.app)) {
                a.bytes += c.tx + c.rx;
            }
        }
        v
    })
}

pub fn set_app_mode(app: &str, m: AppMode) {
    load();
    with(|s| {
        if m == AppMode::Allow {
            s.app_modes.remove(&app.to_ascii_lowercase())
        } else {
            s.app_modes.insert(app.to_ascii_lowercase(), m)
        }
    });
    save();
}

/// Blocked attempts per hour of today (local time).
pub fn hourly() -> [u32; 24] {
    let day = crate::fat::now_fat().0;
    with(|s| if s.hourly_day == day { s.hourly } else { [0; 24] })
}

/// The tracker and threat lists in use.
pub fn feeds() -> Vec<Feed> {
    ensure_lists();
    with(|s| {
        load_lists(&mut s.lists);
        s.lists.feeds.clone()
    })
    .into_iter()
    .chain(crate::malscan::feeds())
    .collect()
}

/// "Update now": the lists come over HTTPS from Spamhaus, abuse.ch and GitHub, which
/// this OS can't speak yet, so the PC fetches them (its `zarus.py serve` runs `feeds`
/// and `rules`) and the network thread copies them over; progress shows on the page
/// (net::lists_status). Err: it can't start (no PC connected).
pub fn update_now() -> Result<(), String> {
    crate::net::request_lists_update()
}

/// Names on the tracker list.
pub fn tracker_count() -> usize {
    ensure_lists();
    with(|s| {
        load_lists(&mut s.lists);
        s.lists.trackers.len()
    })
}

/// One line about the threat lists, e.g. "1,234 malware addresses and 5,678 malware
/// sites, updated 2026-12-14 18:00 UTC".
pub fn threat_summary() -> String {
    let f = feeds();
    let (ip, dn) = (f.iter().find(|f| f.name == "Malware addresses"), f.iter().find(|f| f.name == "Malware sites"));
    let n = |f: Option<&Feed>| f.map_or(0, |f| f.entries);
    if n(ip) + n(dn) == 0 {
        return String::from("No threat lists yet: they arrive with the next system update");
    }
    let when = ip.into_iter().chain(dn).map(|f| f.updated.as_str()).filter(|u| !u.is_empty()).max().unwrap_or("?");
    format!("{} malware addresses and {} malware sites, updated {when} UTC", n(ip), n(dn))
}

/// Settings' Clear: forget the activity log.
pub fn clear_log() {
    with(|s| s.log.clear());
    changed();
}

pub fn trackers_on() -> bool {
    option(Opt::Trackers)
}

#[allow(dead_code)] // shell and future callers
pub fn set_trackers(on: bool) {
    set_option(Opt::Trackers, on);
}

pub fn notify_on() -> bool {
    NOTIFY.load(Ordering::Relaxed)
}

pub fn set_notify(on: bool) {
    load();
    NOTIFY.store(on, Ordering::Relaxed);
    save();
}

fn when(at: (u16, u16)) -> String {
    let (_, t) = at;
    crate::prefs::time_text((t >> 11) as u8, ((t >> 5) & 63) as u8)
}

fn size(b: u64) -> String {
    if b >= 1 << 20 {
        format!("{} MB", b >> 20)
    } else if b >= 1024 {
        format!("{} KB", b >> 10)
    } else {
        format!("{b} B")
    }
}

fn on_off(w: Option<&str>) -> Option<bool> {
    match w {
        Some("on") => Some(true),
        Some("off") => Some(false),
        _ => None,
    }
}

const HELP: &str = "  firewall allow|block APP|* HOST[:PORT[-PORT]] [tcp|udp] [HH:MM-HH:MM] [1h|restart]\n  \
del N, move N M, mode allow|ask|lockdown, profile trusted|public, app NAME allow|ask|block|HH:MM-HH:MM,\n  \
trackers|malware|stealth|lan|bareip on|off, panic on|off, notify on|off, conns, cut ID, apps, feeds, hourly, log, clear";

/// `firewall` shell command.
pub fn command(args: &str) {
    ensure_lists();
    let mut w = args.split_whitespace();
    let opt_cmd = |o: Opt, word: Option<&str>| match on_off(word) {
        Some(on) => {
            set_option(o, on);
            crate::println!("firewall: {} {}", OPTS[o as usize].1, if on { "on" } else { "off" });
        }
        None => crate::println!("{}: {}", OPTS[o as usize].1, if option(o) { "on" } else { "off" }),
    };
    match w.next() {
        Some(a @ ("allow" | "block")) => {
            let (Some(app), Some(target)) = (w.next(), w.next()) else {
                crate::println!("firewall {a} APP|* HOST[:PORT[-PORT]] [tcp|udp] [HH:MM-HH:MM] [1h|restart]");
                return;
            };
            let (host, ports) = match target.rsplit_once(':') {
                Some((h, p)) if !h.is_empty() => {
                    let (p1, p2) = p.split_once('-').unwrap_or((p, p));
                    match (p1.parse::<u16>(), p2.parse::<u16>()) {
                        (Ok(x), Ok(y)) if x <= y => (h, Some((x, y))),
                        _ => {
                            crate::println!("firewall: bad port {p}");
                            return;
                        }
                    }
                }
                _ => (target, None),
            };
            let mut r = Rule::new(a == "allow", app, host, ports);
            for extra in w {
                match extra {
                    "tcp" => r.proto = Proto::Tcp,
                    "udp" => r.proto = Proto::Udp,
                    "restart" => r.expires = Expiry::Restart,
                    h if h.ends_with('h') && h[..h.len() - 1].parse::<u64>().is_ok() => {
                        r.expires = Expiry::Hour(crate::time::uptime_ms() + h[..h.len() - 1].parse::<u64>().unwrap_or(1) * 3_600_000);
                    }
                    t => match t.split_once('-').and_then(|(x, y)| Some((parse_hhmm(x)?, parse_hhmm(y)?))) {
                        Some(win) => r.hours = Some(win),
                        None => {
                            crate::println!("firewall: don't know `{t}`");
                            return;
                        }
                    },
                }
            }
            crate::println!("firewall: {}", r.describe());
            add_rule(r);
        }
        Some("del") => match w.next().and_then(|n| n.parse::<usize>().ok()) {
            Some(n) if n >= 1 && remove_rule(n - 1) => crate::println!("firewall: rule {n} removed"),
            _ => crate::println!("firewall del N (see `firewall` for the numbers)"),
        },
        Some("move") => match (w.next().and_then(|n| n.parse::<usize>().ok()), w.next().and_then(|n| n.parse::<usize>().ok())) {
            (Some(a), Some(b)) if a >= 1 && b >= 1 && move_rule(a - 1, b - 1) => crate::println!("firewall: rule {a} is now {b}"),
            _ => crate::println!("firewall move N M"),
        },
        Some("mode") => match w.next() {
            Some("allow") => set_mode(Mode::Allow),
            Some("ask") => set_mode(Mode::Ask),
            Some("lockdown") => set_mode(Mode::Lockdown),
            _ => crate::println!("firewall mode: {:?} (allow | ask | lockdown)", mode()),
        },
        Some("profile") => {
            let (net, p) = profile();
            match w.next() {
                Some("trusted") => set_profile(&net, Profile::Trusted),
                Some("public") => set_profile(&net, Profile::Public),
                _ => crate::println!("{net}: {p:?} (firewall profile trusted|public)"),
            }
        }
        Some("app") => {
            let Some(app) = w.next() else {
                crate::println!("firewall app NAME allow|ask|block|HH:MM-HH:MM");
                return;
            };
            let m = match w.next() {
                Some("allow") => AppMode::Allow,
                Some("ask") => AppMode::Ask,
                Some("block") => AppMode::Block,
                Some(t) => match t.split_once('-').and_then(|(x, y)| Some((parse_hhmm(x)?, parse_hhmm(y)?))) {
                    Some((a, b)) => AppMode::Hours(a, b),
                    None => {
                        crate::println!("firewall app NAME allow|ask|block|HH:MM-HH:MM");
                        return;
                    }
                },
                None => {
                    let m = with(|s| s.app_modes.get(&app.to_ascii_lowercase()).copied()).unwrap_or(AppMode::Allow);
                    crate::println!("{app}: {m:?}");
                    return;
                }
            };
            set_app_mode(app, m);
            crate::println!("firewall: {app} {m:?}");
        }
        Some("trackers") => match w.next() {
            Some(name) if on_off(Some(name)).is_none() => {
                let hit = with(|s| {
                    load_lists(&mut s.lists);
                    listed(&s.lists.trackers, &name.to_ascii_lowercase())
                });
                crate::println!("{name}: {}", if hit { "on the tracker list" } else { "not a tracker" });
            }
            None => crate::println!("{}: {} ({} names)", OPTS[0].1, if trackers_on() { "on" } else { "off" }, tracker_count()),
            word => opt_cmd(Opt::Trackers, word),
        },
        Some("malware") => match w.next() {
            Some(name) if on_off(Some(name)).is_none() => {
                let name = name.to_ascii_lowercase();
                let hit = with(|s| {
                    load_lists(&mut s.lists);
                    match crate::inet::parse_ip(&name) {
                        Some(ip) => bad_ip(&s.lists, ip),
                        None => malware_name(&s.lists, &name),
                    }
                });
                crate::println!("{name}: {}", if hit { "on a malware list" } else { "not listed" });
            }
            word => opt_cmd(Opt::Malware, word),
        },
        Some("stealth") => opt_cmd(Opt::Stealth, w.next()),
        Some("lan") => opt_cmd(Opt::BlockLan, w.next()),
        Some("bareip") => opt_cmd(Opt::BlockBareIp, w.next()),
        Some("panic") => {
            let on = w.next() != Some("off");
            block_new_all(on);
            crate::println!("firewall: new connections {}", if on { "ALL BLOCKED (firewall panic off to undo)" } else { "allowed again" });
        }
        Some("notify") => set_notify(w.next() != Some("off")),
        Some("conns") => {
            let c = connections();
            if c.is_empty() {
                crate::println!("  no program connections");
            }
            for c in c {
                crate::println!("  {:>4} {} {:?} {}:{} {} sent {} got {} ({} s)", c.id, c.app, c.proto, c.host, c.port, c.state, size(c.tx), size(c.rx), c.secs);
            }
        }
        Some("cut") => match w.next().and_then(|n| n.parse::<u64>().ok()) {
            Some(id) if cut(id) => crate::println!("firewall: connection {id} cut"),
            _ => crate::println!("firewall cut ID (see `firewall conns`)"),
        },
        Some("apps") => {
            for a in apps() {
                crate::println!("  {} {:?}: {} tries, {} blocked, {}; {}", a.app, a.mode, a.attempts, a.blocked, size(a.bytes), a.hosts.join(", "));
            }
        }
        Some("feeds") => {
            crate::println!("  {}", threat_summary());
            for f in feeds() {
                crate::println!("  {}: {} entries, {}, updated {}", f.name, f.entries, f.source, if f.updated.is_empty() { "?" } else { &f.updated });
            }
            if let Err(e) = update_now() {
                crate::println!("  to update: {e}");
            }
        }
        Some("hourly") => {
            let h = hourly();
            let line: Vec<String> = h.iter().enumerate().filter(|(_, n)| **n > 0).map(|(k, n)| format!("{k:02}h {n}")).collect();
            crate::println!("  blocked today: {}", if line.is_empty() { String::from("nothing") } else { line.join(", ") });
        }
        Some("clear") => clear_log(),
        Some("log") => {
            for e in events().iter().take(30) {
                crate::println!("  {} {} {}{}", when(e.at), if e.blocked { "blocked" } else { "allowed" }, if e.app.is_empty() { String::new() } else { format!("{} -> ", e.app) }, e.what);
            }
        }
        Some(other) => crate::println!("firewall: don't know `{other}`\n{HELP}"),
        None => {
            load();
            let (net, p) = profile();
            crate::println!(
                "firewall: mode {:?}; {net} is {p:?}; incoming always refused ({} so far, stealth {}); blocked {} trackers, {} malware, {} other{}",
                mode(),
                BLOCKED_IN.load(Ordering::Relaxed),
                if stealth() { "on" } else { "off" },
                TRACKERS_BLOCKED.load(Ordering::Relaxed),
                MALWARE_BLOCKED.load(Ordering::Relaxed),
                BLOCKED_OUT.load(Ordering::Relaxed),
                if blocking_new() { "; ALL NEW CONNECTIONS BLOCKED" } else { "" }
            );
            let opts: Vec<String> = OPTS.iter().map(|(o, n)| format!("{n} {}", if option(*o) { "on" } else { "off" })).collect();
            crate::println!("  {}", opts.join(", "));
            let r = rules();
            if r.is_empty() {
                crate::println!("  no rules: programs with the internet permission may go anywhere not blocked");
            }
            for (k, r) in r.iter().enumerate() {
                crate::println!("  {}. {} ({} hits)", k + 1, r.describe(), r.hits);
            }
            crate::println!("{HELP}");
        }
    }
}
