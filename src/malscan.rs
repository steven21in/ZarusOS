//! Malware scanner, stage 1: known-malware fingerprints (the owner chose a built-in
//! scanner, 2026-12-21).
//!
//! Every Windows program, DLL and installer is checked before it runs or installs:
//! its SHA-256 against \ZARUS\MALHASH.BIN, the fingerprints of known malware files
//! from abuse.ch MalwareBazaar (CC0), fetched on the PC by `python tools/zarus.py
//! feeds` and sent with the next update. A match is blocked, logged, and the person is
//! asked whether to delete the file.
//!
//! MALHASH.BIN: "# LZMH1" line, "# key: value" header lines, "#END", zero padding to a
//! multiple of 8 bytes, then the sorted first 8 bytes of each SHA-256 as little-endian
//! 64-bit numbers (~1 million files in ~8 MB; looked up in place, nothing parsed or
//! allocated, as the firewall's THREATDN.TXT).
//!
//! The EICAR test file (the industry's harmless "is my antivirus on?" file) is always
//! caught, with or without the list. Its text is kept here only as a SHA-256, so this
//! source file never itself looks like the test file to a Windows antivirus.
//!
//! Stage 2 (2026-12-23): pattern rules for variants the list doesn't know yet:
//! YARA rules from open-licensed sets (\ZARUS\RULES.BIN, made by `zarus.py rules`),
//! run on files up to RULES_MAX by a program of its own (user/scanner.rs, apps/scanner). Messages name the rule and its author, as
//! the rules' licence (signature-base: DRL 1.1) asks.
//!
//! Who signed a file is checked by the same program. The ransomware guard is ransom.rs.

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU8, AtomicU64, Ordering};
use crate::user::scanner::{self, Answer};
use spin::Mutex;

/// NTSTATUS for "Operation did not complete successfully because the file contains a
/// virus or potentially unwanted software".
pub const STATUS_VIRUS_INFECTED: u32 = 0xC000_0906;

/// Scanning on: Settings > Antivirus > Protection, kept in prefs.rs (the shell's
/// `scan off` lasts until restart).
pub static ON: AtomicU8 = AtomicU8::new(1);

fn on() -> bool {
    ON.load(Ordering::Relaxed) != 0
}
include!(concat!(env!("OUT_DIR"), "/own.rs"));

/// Files checked and blocked since start-up.
static CHECKED: AtomicU64 = AtomicU64::new(0);

/// SHA-256 of the 68-byte EICAR test text.
const EICAR_SHA256: [u8; 32] = [
    0x27, 0x5a, 0x02, 0x1b, 0xbf, 0xb6, 0x48, 0x9e, 0x54, 0xd4, 0x71, 0x89, 0x9f, 0x7d, 0xb9, 0xd1, 0x66, 0x3f, 0xc6, 0x95, 0xec, 0x2f, 0xe2,
    0xa2, 0xc4, 0x53, 0x8a, 0xab, 0xf6, 0x51, 0xfd, 0x0f,
];

/// Files bigger than this get the fingerprint check only (a rule scan reads the whole
/// file at ~60 MB/s on a fast PC, slower on the Surface).
const RULES_MAX: usize = 64 << 20;

/// A file the scanner's program broke on, twice: it isn't opened.
pub const UNCHECKED: &str = "Couldn't be checked";

/// What was found.
#[derive(Clone)]
pub struct Threat {
    /// "Known malware", "Malware pattern", "EICAR test file" or `UNCHECKED`.
    pub name: &'static str,
    pub sha256: [u8; 32],
    /// For a pattern: the rule ("name|source|author").
    pub rule: Option<String>,
}

/// One blocked file, for the log.
#[derive(Clone)]
pub struct Blocked {
    pub path: String,
    pub threat: Threat,
    /// Seconds since start-up.
    pub at: u64,
    /// Found by Scan Now (not stopped while opening).
    pub scan: bool,
}

static LOG: Mutex<Vec<Blocked>> = Mutex::new(Vec::new());
const LOG_KEEP: usize = 50;

/// Files already found clean this session, by (path, size, sample): Wine maps the same
/// DLLs into every program it starts, and they needn't be hashed each time.
static CLEAN: Mutex<BTreeMap<(String, usize, u32), ()>> = Mutex::new(BTreeMap::new());
/// Our own programs found clean (`guard_own`): where their copy in memory is, and its length.
static OWN_CLEAN: Mutex<BTreeSet<(u64, usize)>> = Mutex::new(BTreeSet::new());

pub fn hex(h: &[u8]) -> String {
    h.iter().map(|b| format!("{b:02x}")).collect()
}

/// The fingerprint list in place: its header text and the hashes.
fn list() -> Option<(&'static str, &'static [u8])> {
    let b = crate::sysfiles::get(crate::sysfiles::MALHASH)?;
    if !b.starts_with(b"# LZMH1\n") {
        return None;
    }
    let end = b.windows(5).position(|w| w == b"#END\n").map_or(b.len(), |p| p + 5);
    let head = core::str::from_utf8(&b[..end]).unwrap_or("");
    let start = end.next_multiple_of(8).min(b.len());
    let hashes = &b[start..];
    Some((head, &hashes[..hashes.len() / 8 * 8]))
}

fn header(t: &str, key: &str) -> Option<String> {
    t.lines().find_map(|l| l.strip_prefix("# ")?.strip_prefix(key)?.strip_prefix(": ").map(String::from))
}

/// Is this SHA-256 on the list? (A binary search of the sorted 8-byte prefixes.)
fn listed(h: &[u8; 32]) -> bool {
    let Some((_, hashes)) = list() else { return false };
    let want = u64::from_le_bytes(h[..8].try_into().unwrap());
    let (mut lo, mut hi) = (0usize, hashes.len() / 8);
    while lo < hi {
        let mid = (lo + hi) / 2;
        let v = u64::from_le_bytes(hashes[mid * 8..mid * 8 + 8].try_into().unwrap());
        match v.cmp(&want) {
            core::cmp::Ordering::Less => lo = mid + 1,
            core::cmp::Ordering::Greater => hi = mid,
            core::cmp::Ordering::Equal => return true,
        }
    }
    false
}

/// The EICAR test file: its 68-byte text, optionally followed by white space, at most
/// 128 bytes in all (as its specification says).
fn eicar(data: &[u8]) -> bool {
    data.len() >= 68 && data.len() <= 128 && data[68..].iter().all(|b| b.is_ascii_whitespace() || *b == 0x1a) && crate::crypto::sha256(&data[..68]) == EICAR_SHA256
}

/// Check file contents. None: nothing known found (or scanning is off).
pub fn check(data: &[u8]) -> Option<Threat> {
    if !on() || data.is_empty() {
        return None;
    }
    CHECKED.fetch_add(1, Ordering::Relaxed);
    if eicar(data) {
        return Some(Threat { name: "EICAR test file", sha256: EICAR_SHA256, rule: None });
    }
    let h = crate::crypto::sha256(data);
    if listed(&h) {
        return Some(Threat { name: "Known malware", sha256: h, rule: None });
    }
    match rules_match(data) {
        Some(rules) => rules.into_iter().next().map(|rule| Threat { name: "Malware pattern", sha256: h, rule: Some(rule) }),
        None => Some(Threat { name: UNCHECKED, sha256: h, rule: None }),
    }
}

/// The pattern rules that match `data` ("name|source|author" each). None: the scanner's
/// program broke on it. (Without the program, as without rules, nothing matches.)
fn rules_match(data: &[u8]) -> Option<Vec<String>> {
    if data.len() > RULES_MAX || rules_head().is_none() {
        return Some(Vec::new());
    }
    match scanner::rules(data) {
        Answer::Found(t) => Some(t.lines().map(String::from).collect()),
        Answer::Missing => Some(Vec::new()),
        Answer::Broke => None,
    }
}

/// RULES.BIN's header text, and how many rules it has.
fn rules_head() -> Option<(&'static str, usize)> {
    let b = crate::sysfiles::get(crate::sysfiles::RULES)?;
    if !b.starts_with(b"# LZYR1\n") {
        return None;
    }
    let end = b.windows(5).position(|w| w == b"#END\n")? + 5;
    let count = b.get(end.next_multiple_of(8)..)?.first_chunk::<4>()?;
    Some((core::str::from_utf8(&b[..end]).ok()?, u32::from_le_bytes(*count) as usize))
}

/// For messages: "RuleName (signature-base, by Author)".
pub fn describe(label: &str) -> String {
    let mut p = label.splitn(3, '|');
    let (name, source, author) = (p.next().unwrap_or(""), p.next().unwrap_or(""), p.next().unwrap_or(""));
    if author.is_empty() { format!("{name} ({source})") } else { format!("{name} ({source}, by {author})") }
}

/// Who signed a program or installer (Authenticode; apps/scanner/src/codesign.rs).
pub enum Signer {
    /// No signature at all.
    Unsigned,
    /// Signed by this publisher, and every check passed.
    Verified(String),
    /// Signed, but the signature can't be trusted, and why (shown to the person).
    Bad(String),
}

pub fn signer(data: &[u8]) -> Signer {
    match scanner::signer(data) {
        Answer::Found(t) => match t.split_at_checked(1) {
            Some(("U", _)) => Signer::Unsigned,
            Some(("V", name)) => Signer::Verified(String::from(name)),
            Some(("B", why)) => Signer::Bad(String::from(why)),
            _ => Signer::Bad(String::from("the signature can't be read")),
        },
        Answer::Broke => Signer::Bad(String::from("the scanner stopped while it checked the signature")),
        Answer::Missing => Signer::Bad(String::from("the scanner's program is missing")),
    }
}

/// Code-signing roots in CODEROOT.BIN (Settings > Antivirus > Protection); None: no file.
/// (Its form: apps/scanner/src/codesign.rs.)
pub fn root_count() -> Option<usize> {
    let mut r = crate::sysfiles::get(crate::sysfiles::CODEROOT)?.strip_prefix(b"LZCR1\n")?;
    let mut n = 0;
    while r.len() >= 6 {
        let len = u32::from_le_bytes([r[2], r[3], r[4], r[5]]) as usize;
        n += (r[0] == b'R' && r[1] & 1 != 0) as usize;
        r = r.get(6 + len..)?;
    }
    Some(n)
}

/// The fingerprint check alone, for a file too big to hold (Scan Now).
pub fn check_hash(h: &[u8; 32]) -> Option<Threat> {
    if !on() {
        return None;
    }
    CHECKED.fetch_add(1, Ordering::Relaxed);
    listed(h).then(|| Threat { name: "Known malware", sha256: *h, rule: None })
}

/// Scan Now found `t` in `path`: kept in the log (History offers to delete it), no
/// question asked now (a scan may find many).
pub fn record(path: &str, t: Threat) {
    let rule = t.rule.as_deref().map(describe).unwrap_or_default();
    crate::println!("[malscan] FOUND {path}: {} {rule} (sha256 {})", t.name, hex(&t.sha256));
    push(Blocked { path: String::from(path), threat: t, at: crate::time::uptime_ms() / 1000, scan: true });
}

fn push(b: Blocked) {
    let mut l = LOG.lock();
    l.retain(|o| !(o.path == b.path && o.threat.sha256 == b.threat.sha256));
    l.push(b);
    if l.len() > LOG_KEEP {
        l.remove(0);
    }
    crate::avscan::GENERATION.fetch_add(1, Ordering::Relaxed);
}

/// Files checked since start-up.
pub fn checked() -> u64 {
    CHECKED.load(Ordering::Relaxed)
}

/// Settings > Antivirus > History: Clear history.
pub fn clear_log() {
    LOG.lock().clear();
}

/// Settings > Antivirus > History: Delete a blocked file (after asking). Err: why not.
pub fn delete_found(path: &str) -> Result<(), String> {
    delete(path)?;
    LOG.lock().retain(|b| b.path != path);
    crate::avscan::GENERATION.fetch_add(1, Ordering::Relaxed);
    Ok(())
}

/// `guard` for a file hashed while it streamed in (too big to hold in memory), by its
/// SHA-256 and length. (The EICAR file is under 129 bytes, so it never streams.)
pub fn guard_hash(path: &str, h: [u8; 32], len: usize) -> Result<(), String> {
    if !on() || len == 0 {
        return Ok(());
    }
    CHECKED.fetch_add(1, Ordering::Relaxed);
    if listed(&h) {
        return Err(blocked(path, Threat { name: "Known malware", sha256: h, rule: None }));
    }
    Ok(())
}

/// Check `data` from file `path` (stick path) before it runs or installs. Err: it was
/// blocked (logged, and the person is asked whether to delete it); the message says why.
pub fn guard(path: &str, data: &[u8]) -> Result<(), String> {
    match check(data) {
        None => Ok(()),
        Some(t) => Err(blocked(path, t)),
    }
}

/// `guard` for a file opened again and again (a DLL Wine maps into each program):
/// files our own updates ship (\ZARUS\) aren't checked, and a file found clean is
/// remembered by its path, size and a sample of its bytes until restart.
pub fn guard_cached(path: &str, data: &[u8]) -> Result<(), String> {
    let lower = path.trim_start_matches('\\').to_ascii_lowercase();
    if lower.starts_with("zarus\\") || !on() {
        return Ok(());
    }
    let n = data.len();
    let sample = crate::sysfiles::crc32(&data[..n.min(4096)]) ^ crate::sysfiles::crc32(&data[n.saturating_sub(4096)..]).rotate_left(1);
    let key = (lower, n, sample);
    if CLEAN.lock().contains_key(&key) {
        return Ok(());
    }
    guard(path, data)?;
    let mut c = CLEAN.lock();
    if c.len() > 2000 {
        c.clear();
    }
    c.insert(key, ());
    Ok(())
}

/// `guard` for one of our own programs, `data` being the copy that sysfiles.rs keeps in
/// memory. That copy never changes (a new file gets a new one), so where it is tells
/// whether this very program was checked before: a file put in its place is checked too.
/// Byte for byte what this kernel was built with, a program needs only that: Face ID's is
/// started for the lock screen, which shouldn't wait for the scanner. The scanner can't
/// match rules on itself, so of it only the fingerprint is checked, too.
pub fn guard_own(name: &str, data: &'static [u8]) -> Result<(), String> {
    let key = (data.as_ptr() as u64, data.len());
    if !on() || OWN_CLEAN.lock().contains(&key) {
        return Ok(());
    }
    let path = format!("{}\\{name}", crate::sysfiles::DIR);
    let hash = crate::crypto::sha256(data);
    if OWN.contains(&hash) || name == crate::sysfiles::NAMES[crate::sysfiles::SCANNER] {
        guard_hash(&path, hash, data.len())?;
    } else {
        guard(&path, data)?;
    }
    crate::serial_log!("[malscan] {path} checked");
    OWN_CLEAN.lock().insert(key);
    Ok(())
}

/// New fingerprints or rules arrived (Update Now): files found clean before must be
/// checked again.
pub fn lists_changed() {
    CLEAN.lock().clear();
    OWN_CLEAN.lock().clear();
}

/// The ransomware guard (ransom.rs) stopped program `app`: kept in the log.
pub fn note_guard(app: &str, first_file: &str) {
    push(Blocked { path: format!("{app} (changing \\{first_file})"), threat: Threat { name: "Ransomware behaviour", sha256: [0; 32], rule: None }, at: crate::time::uptime_ms() / 1000, scan: false });
}

/// A file was blocked: log it, tell the person, offer to delete it.
fn blocked(path: &str, t: Threat) -> String {
    let file = String::from(path.rsplit('\\').next().unwrap_or(path));
    let rule = t.rule.as_deref().map(describe).unwrap_or_default();
    crate::println!("[malscan] BLOCKED {path}: {} {rule} (sha256 {})", t.name, hex(&t.sha256));
    push(Blocked { path: String::from(path), threat: t.clone(), at: crate::time::uptime_ms() / 1000, scan: false });
    let why = match (&t.rule, t.name) {
        (Some(r), _) => format!("It matches the malware rule {}.", describe(r)),
        (None, "EICAR test file") => String::from("It is the EICAR antivirus test file (harmless, made to test this)."),
        (None, UNCHECKED) => String::from("The scanner stopped working twice while it checked this file, which can be a fault of the scanner or done on purpose."),
        _ => String::from("Its fingerprint is on the MalwareBazaar list of known malware."),
    };
    if crate::avscan::NOTIFY.load(Ordering::Relaxed) != 0 {
        crate::desktop::notify(None, if t.name == UNCHECKED { "File blocked" } else { "Malware blocked" }, &format!("{file}: {}", t.name));
    }
    // Asked on its own thread: callers may be deep in an install or a program start.
    let (p, f) = (String::from(path), file.clone());
    crate::sched::spawn(move || {
        crate::idle::activity();
        crate::desktop::ask_confirm(&format!("\"{f}\" was blocked"), &format!("{why} It wasn't opened. Delete it from the disk?"), "Delete", move || {
            match delete(&p) {
                Ok(()) => crate::desktop::notify(None, "Malware deleted", &p),
                Err(e) => crate::println!("[malscan] couldn't delete {p}: {e}"),
            }
        });
    });
    format!("{file} was blocked: {}. It wasn't opened.", t.name.to_ascii_lowercase())
}

/// Delete a blocked file for good (not to the Recycle Bin, where it could be put back).
fn delete(path: &str) -> Result<(), String> {
    let v = crate::fat::boot_volume().map(|(v, _)| v)?;
    match v.lookup(path)? {
        (_, Some(e)) if !e.is_dir => v.delete_entry(&e),
        _ => Err(String::from("it's no longer there")),
    }
}

/// For Settings > Firewall's THREAT LISTS: the fingerprints, and the pattern rules.
pub fn feeds() -> [crate::firewall::Feed; 2] {
    [feed(), rules_feed()]
}

fn rules_feed() -> crate::firewall::Feed {
    match rules_head().filter(|_| scanner::there()) {
        Some((head, count)) => crate::firewall::Feed { name: "Malware patterns", source: header(head, "source").unwrap_or_default(), updated: header(head, "updated").unwrap_or_default(), entries: count, ok: true },
        None => crate::firewall::Feed { name: "Malware patterns", source: String::new(), updated: String::new(), entries: 0, ok: false },
    }
}

pub fn feed() -> crate::firewall::Feed {
    match list() {
        Some((head, hashes)) => crate::firewall::Feed {
            name: "Malware files",
            source: header(head, "source").unwrap_or_default(),
            updated: header(head, "updated").unwrap_or_default(),
            entries: hashes.len() / 8,
            ok: true,
        },
        None => crate::firewall::Feed { name: "Malware files", source: String::new(), updated: String::new(), entries: 0, ok: false },
    }
}

/// Files blocked since start-up (newest last).
pub fn history() -> Vec<Blocked> {
    LOG.lock().clone()
}

/// Shell: `scan` (status), `scan FILE` (check one file), `scan on|off`, `scan log`,
/// and Scan Now's `scan quick|full|stop|progress`, `scan folder NAME` (avscan.rs).
pub fn command(rest: &str) {
    let rest = rest.trim();
    match rest {
        "" => {
            let f = feed();
            crate::println!("malware scanner: {}", if on() { "on" } else { "OFF" });
            if f.ok {
                crate::println!("  fingerprints: {} known malware files ({}, {} UTC)", f.entries, f.source, f.updated);
            } else {
                crate::println!("  fingerprints: none yet (run `python tools/zarus.py feeds` on the PC, then an update); EICAR test still caught");
            }
            let r = rules_feed();
            if r.ok {
                crate::println!("  pattern rules: {} ({}, {} UTC)", r.entries, r.source, r.updated);
            } else if !scanner::there() {
                crate::println!("  pattern rules: off, because \\ZARUS\\SCANNER.EXE is missing or doesn't start (update Zarus OS)");
            } else {
                crate::println!("  pattern rules: none yet (run `python tools/zarus.py rules` on the PC, then an update)");
            }
            crate::println!("  checked {} files since start-up, blocked {}", CHECKED.load(Ordering::Relaxed), LOG.lock().len());
        }
        "on" | "off" => {
            ON.store((rest == "on") as u8, Ordering::Relaxed);
            crate::println!("malware scanner {}", rest);
        }
        "quick" | "full" | "stop" | "progress" => crate::avscan::command(rest),
        r if r.starts_with("folder ") => crate::avscan::command(r),
        "log" => {
            let l = LOG.lock();
            if l.is_empty() {
                crate::println!("nothing blocked since start-up");
            }
            for b in l.iter() {
                if b.threat.sha256 == [0; 32] {
                    crate::println!("  {} s: {} ({})", b.at, b.path, b.threat.name);
                } else {
                    crate::println!("  {} s: {} ({}, sha256 {})", b.at, b.path, b.threat.name, hex(&b.threat.sha256));
                }
            }
        }
        path => {
            let v = match crate::fat::boot_volume() {
                Ok((v, _)) => v,
                Err(e) => return crate::println!("scan: {e}"),
            };
            let data = match v.read_path(path) {
                Ok(Some(d)) => d,
                Ok(None) => return crate::println!("scan: {path} isn't there"),
                Err(e) => return crate::println!("scan: {e}"),
            };
            let t0 = crate::time::uptime_ms();
            let h = crate::crypto::sha256(&data);
            let ms = crate::time::uptime_ms() - t0;
            crate::println!("{path}: {} bytes, sha256 {} ({ms} ms)", data.len(), hex(&h));
            let t0 = crate::time::uptime_ms();
            let rules = rules_match(&data);
            let ms = crate::time::uptime_ms() - t0;
            for r in rules.iter().flatten() {
                crate::println!("  rule: {}", describe(r));
            }
            match &rules {
                Some(r) => crate::println!("  pattern rules: {} matched ({ms} ms)", r.len()),
                None => crate::println!("  pattern rules: the scanner stopped twice on this file ({ms} ms)"),
            }
            match check(&data) {
                Some(t) => crate::println!("  FOUND: {}", t.name),
                None => crate::println!("  nothing known found"),
            }
            let t0 = crate::time::uptime_ms();
            let sig = signer(&data);
            let ms = crate::time::uptime_ms() - t0;
            match sig {
                Signer::Unsigned => crate::println!("  publisher: not signed ({ms} ms)"),
                Signer::Verified(p) => crate::println!("  publisher: {p} (verified, {ms} ms)"),
                Signer::Bad(why) => crate::println!("  publisher: signature NOT trusted: {why} ({ms} ms)"),
            }
        }
    }
}
