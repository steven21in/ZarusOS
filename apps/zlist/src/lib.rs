//! zStore's list of apps: one text file, signed. The kernel (src/store.rs) checks it, zStore
//! (apps/store) shows it, `zsign` signs it on the PC.
//!
//! ```text
//!     zstore-list 1
//!     key 2 <the everyday key> <the reserve key's signature of it>     (only after a change of keys)
//!     sig <the everyday key's signature of everything after the line "--">
//!     --
//!     number 7
//!     date 2026-12-30
//!     app draw
//!     name Draw
//!     version 1.0.0
//!     ...
//! ```
//!
//! A large app (Daybreak with its engine) is many files. It has, in place of the line "file",
//!
//! ```text
//!     pack https://github.com/.../daybreak-1.0.0.pack 201000000 <sha256>
//!     part BROWSER.EXE 1900000 <sha256> 800000
//!     part locales/en-US.pak 700000 <sha256> 200000
//! ```
//!
//! The pack is all of them, each made smaller by itself (zlib), one after the other in the
//! order of the list; a part's line says its size and SHA-256 as it is installed, then how
//! long it is in the pack. The first part is the program. (A system from before this doesn't
//! know the lines, so there the app isn't on the list.)
//!
//! Numbers only go up: a list older than one seen before is refused, or somebody between us
//! and the server could bring back an app with a known hole. The reserve key names a new
//! everyday key with a higher number; lists then count from there, so that whoever had the
//! old key can't have used up the numbers.

#![cfg_attr(not(any(test, feature = "sign")), no_std)]
extern crate alloc;

pub mod lists;
pub mod system;

use alloc::string::String;
use alloc::vec::Vec;
use ed25519_compact::{PublicKey, Signature};

pub const FIRST_LINE: &str = "zstore-list 1";
/// A longer list isn't looked at.
pub const LIST_MAX: usize = 1 << 20;
/// The largest app.
pub const APP_MAX: u64 = 64 << 20;
/// The largest app of many files (as installed), and how many they may be.
pub const PACK_MAX: u64 = 1 << 30;
pub const PARTS_MAX: usize = 500;
/// The largest picture of an app's page.
pub const SHOT_MAX: u64 = 4 << 20;

pub type Key = [u8; 32];

/// What is trusted now: the everyday key, its number, and the newest list seen with it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Trust {
    pub key_number: u32,
    pub key: Key,
    pub list: u64,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Refused {
    /// Not a list, or one of a later kind.
    Form,
    /// Not signed by the key that is trusted.
    Signature,
    /// Older than one seen before.
    Old,
}

/// A file to fetch: what it must be, whoever sends it.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Fetch {
    pub url: String,
    pub size: u64,
    pub sha256: Key,
}

/// One file of an app that has many.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Part {
    /// With "/" between folders.
    pub name: String,
    pub size: u64,
    pub sha256: Key,
    /// Where it is in the pack, and how long it is there.
    pub at: u64,
    pub packed: u64,
}

#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct App {
    /// Lower-case letters, digits and "-".
    pub id: String,
    pub name: String,
    pub by: String,
    /// What it is, in a few words.
    pub line: String,
    /// The same in paragraphs.
    pub about: Vec<String>,
    pub version: String,
    /// What to fetch: the program, or the pack with `parts`.
    pub file: Fetch,
    pub parts: Vec<Part>,
    /// The calls it was made for (`INTERFACE` in apps/lzapp), and the first Zarus OS with them.
    pub interface: u32,
    pub system: String,
    pub licence: String,
    pub code: String,
    /// What it may use, and whether it goes to the internet.
    pub uses: String,
    pub internet: String,
    pub news: Vec<String>,
    pub shots: Vec<Fetch>,
}

#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct List {
    pub number: u64,
    pub date: String,
    pub apps: Vec<App>,
}

pub fn unhex<const N: usize>(t: &str) -> Option<[u8; N]> {
    let b = t.as_bytes();
    if b.len() != N * 2 || !b.iter().all(u8::is_ascii_hexdigit) {
        return None;
    }
    let mut out = [0; N];
    for (o, p) in out.iter_mut().zip(b.chunks(2)) {
        *o = u8::from_str_radix(core::str::from_utf8(p).ok()?, 16).ok()?;
    }
    Some(out)
}

pub fn hex(b: &[u8]) -> String {
    b.iter().flat_map(|v| [v >> 4, v & 15]).map(|d| char::from_digit(d as u32, 16).unwrap_or('0')).collect()
}

/// What is signed: with its kind before it, so that one is never taken for the other.
pub fn list_message(body: &[u8]) -> Vec<u8> {
    [b"zstore list 1\n", body].concat()
}

pub fn key_message(number: u32, key: &Key) -> Vec<u8> {
    alloc::format!("zstore key 1\n{number} {}\n", hex(key)).into_bytes()
}

fn signed(key: &Key, message: &[u8], sig: &[u8; 64]) -> bool {
    PublicKey::new(*key).verify(message, &Signature::new(*sig)).is_ok()
}

/// Check the list in `data` and read it: also what is trusted from now on.
pub fn open(data: &[u8], reserve: &Key, trust: &Trust) -> Result<(List, Trust), Refused> {
    let (body, mut now) = proven(data, FIRST_LINE, list_message, reserve, trust)?;
    let list = read(body).ok_or(Refused::Form)?;
    if list.number < now.list {
        return Err(Refused::Old);
    }
    now.list = list.number;
    Ok((list, now))
}

/// What is after the line "--" in a list that the everyday key signed, and the key that counts
/// now. (Not yet whether the list is newer than the last one.)
fn proven<'a>(data: &'a [u8], first: &str, message: fn(&[u8]) -> Vec<u8>, reserve: &Key, trust: &Trust) -> Result<(&'a str, Trust), Refused> {
    let form = Refused::Form;
    if data.len() > LIST_MAX {
        return Err(form);
    }
    let cut = data.windows(4).position(|w| w == b"\n--\n").ok_or(form)?;
    let (head, body) = (core::str::from_utf8(&data[..cut]).map_err(|_| form)?, &data[cut + 4..]);
    let mut lines = head.lines();
    if lines.next() != Some(first) {
        return Err(form);
    }
    let (mut now, mut sig) = (*trust, None);
    for l in lines {
        let p: Vec<&str> = l.split(' ').collect();
        match p[..] {
            ["key", number, key, by] => {
                let (number, key, by) = (number.parse().map_err(|_| form)?, unhex(key).ok_or(form)?, unhex(by).ok_or(form)?);
                if !signed(reserve, &key_message(number, &key), &by) {
                    return Err(Refused::Signature);
                }
                if number < trust.key_number {
                    return Err(Refused::Old);
                }
                if number > trust.key_number {
                    now = Trust { key_number: number, key, list: 0 };
                } else if key != trust.key {
                    return Err(Refused::Signature);
                }
            }
            ["sig", s] => sig = Some(unhex(s).ok_or(form)?),
            _ => return Err(form),
        }
    }
    if !signed(&now.key, &message(body), &sig.ok_or(form)?) {
        return Err(Refused::Signature);
    }
    Ok((core::str::from_utf8(body).map_err(|_| form)?, now))
}

impl App {
    /// The program itself: its size and SHA-256.
    pub fn program(&self) -> (u64, Key) {
        self.parts.first().map_or((self.file.size, self.file.sha256), |p| (p.size, p.sha256))
    }

    /// Its size once it is installed.
    pub fn size(&self) -> u64 {
        if self.parts.is_empty() { self.file.size } else { self.parts.iter().map(|p| p.size).sum() }
    }

    /// Can it be fetched as the list says?
    fn whole(&self) -> bool {
        if self.parts.is_empty() {
            return (1..=APP_MAX).contains(&self.file.size);
        }
        let mut names: Vec<String> = self.parts.iter().map(|p| p.name.to_ascii_uppercase()).collect();
        names.sort_unstable();
        let end = self.parts.last().map_or(0, |p| p.at + p.packed);
        let twice = names.windows(2).any(|w| w[0] == w[1]);
        !twice && self.parts.len() <= PARTS_MAX && self.parts[0].size <= APP_MAX && self.size() <= PACK_MAX && end == self.file.size
    }
}

/// The list itself (what is after the line "--"). Lines it doesn't know are for later
/// systems; an app without what is needed to install it is left out.
pub fn read(body: &str) -> Option<List> {
    let mut list = List::default();
    // (Those that name a pack, and where one's parts so far end; None: one can't be read.)
    let (mut packs, mut end) = (Vec::new(), None);
    for l in body.lines().map(str::trim_end).filter(|l| !l.is_empty()) {
        let (k, v) = l.split_once(' ').unwrap_or((l, ""));
        if k == "app" {
            list.apps.push(App { id: v.into(), ..App::default() });
            packs.push(false);
            end = Some(0);
            continue;
        }
        let Some(a) = list.apps.last_mut() else {
            match k {
                "number" => list.number = v.parse().ok()?,
                "date" => list.date = v.into(),
                _ => {}
            }
            continue;
        };
        match k {
            "name" => a.name = v.into(),
            "by" => a.by = v.into(),
            "line" => a.line = v.into(),
            "about" => a.about.push(v.into()),
            "version" => a.version = v.into(),
            "file" => a.file = fetch(v).unwrap_or_default(),
            "pack" => {
                a.file = fetch(v).unwrap_or_default();
                *packs.last_mut()? = true;
            }
            "part" => {
                let p = end.and_then(|at| part(v, at));
                end = p.as_ref().map(|p| p.at + p.packed);
                match p {
                    Some(p) => a.parts.push(p),
                    None => a.file = Fetch::default(),
                }
            }
            "interface" => a.interface = v.parse().unwrap_or(0),
            "system" => a.system = v.into(),
            "licence" => a.licence = v.into(),
            "code" => a.code = v.into(),
            "uses" => a.uses = v.into(),
            "internet" => a.internet = v.into(),
            "news" => a.news.push(v.into()),
            "shot" => a.shots.extend(fetch(v).filter(|f| f.size <= SHOT_MAX)),
            _ => {}
        }
    }
    let good_id = |t: &str| !t.is_empty() && t.len() <= 24 && t.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    let mut packs = packs.into_iter();
    list.apps.retain(|a| packs.next() == Some(!a.parts.is_empty()) && good_id(&a.id) && !a.name.is_empty() && number(&a.version).is_some() && a.whole() && a.interface > 0);
    (list.number > 0).then_some(list)
}

/// "address size sha256".
fn fetch(t: &str) -> Option<Fetch> {
    let mut p = t.split(' ');
    let f = Fetch { url: p.next()?.into(), size: p.next()?.parse().ok()?, sha256: unhex(p.next()?)? };
    p.next().is_none().then_some(f)
}

/// "name size sha256 packed", `at` in the pack.
fn part(t: &str, at: u64) -> Option<Part> {
    let mut p = t.split(' ');
    let f = Part { name: p.next()?.into(), size: p.next()?.parse().ok()?, sha256: unhex(p.next()?)?, at, packed: p.next()?.parse().ok()? };
    (p.next().is_none() && file_name(&f.name) && (1..=PACK_MAX).contains(&f.size) && (1..=PACK_MAX).contains(&f.packed)).then_some(f)
}

/// Is this a file below a folder of its own, wherever that is, and never outside it?
pub(crate) fn file_name(name: &str) -> bool {
    let letters = |p: &str| p.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.+~$&@()#".contains(&b));
    name.len() <= 200 && name.split('/').all(|p| !p.is_empty() && !p.starts_with('.') && !p.ends_with('.') && letters(p))
}

/// "1.4.2" as numbers to compare; None: no version.
pub fn number(version: &str) -> Option<[u32; 4]> {
    let mut n = [0; 4];
    let mut p = version.split('.');
    for (k, slot) in n.iter_mut().enumerate() {
        match p.next() {
            Some(t) if !t.is_empty() && t.len() <= 9 && t.bytes().all(|b| b.is_ascii_digit()) => *slot = t.parse().ok()?,
            Some(_) => return None,
            None if k == 0 => return None,
            None => break,
        }
    }
    p.next().is_none().then_some(n)
}

/// Is version `a` later than `b`?
pub fn newer(a: &str, b: &str) -> bool {
    number(a) > number(b)
}

#[cfg(test)]
mod tests;
