//! The newest protection lists (what malware is, and where it comes from): one text file, signed
//! with the everyday key like zStore's list. The kernel (src/listsync.rs) checks it, `zsign`
//! signs it on the PC (tools/zstore.py lists).
//!
//! ```text
//!     zarus-lists 1
//!     key ...                              (as in zStore's list)
//!     sig <the everyday key's signature of everything after the line "--">
//!     --
//!     number 12
//!     date 2027-01-12
//!     file MALHASH.BIN 8400000 <sha256> https://github.com/.../malhash.bin
//! ```

use crate::{Key, Refused, Trust, proven, unhex};
use alloc::string::String;
use alloc::vec::Vec;

pub const FIRST_LINE: &str = "zarus-lists 1";
/// The files there can be, below \ZARUS\: no list names another.
pub const NAMES: [&str; 5] = ["THREATIP.TXT", "THREATDN.TXT", "MALHASH.BIN", "RULES.BIN", "LISTS/LICENSES.TXT"];
/// A longer one isn't taken. (They are held in memory.)
pub const FILE_MAX: u64 = 96 << 20;

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct File {
    pub name: &'static str,
    pub size: u64,
    pub sha256: Key,
    pub url: String,
}

#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Lists {
    pub number: u64,
    pub date: String,
    pub files: Vec<File>,
}

pub fn message(body: &[u8]) -> Vec<u8> {
    [b"zarus lists 1\n", body].concat()
}

/// Check the list in `data` and read it. `trust.list`: the highest number there was before.
pub fn open(data: &[u8], reserve: &Key, trust: &Trust) -> Result<(Lists, Trust), Refused> {
    if data.len() > crate::LIST_MAX {
        return Err(Refused::Form);
    }
    let (body, mut now) = proven(data, FIRST_LINE, message, reserve, trust)?;
    let l = read(body).ok_or(Refused::Form)?;
    if l.number < now.list {
        return Err(Refused::Old);
    }
    now.list = l.number;
    Ok((l, now))
}

/// The list itself. Lines and files it doesn't know are for later systems.
pub fn read(body: &str) -> Option<Lists> {
    let mut l = Lists::default();
    for (k, v) in body.lines().filter_map(|l| l.split_once(' ')) {
        match k {
            "number" => l.number = v.parse().ok()?,
            "date" => l.date = v.into(),
            "file" => {
                let mut p = v.split(' ');
                let name = p.next()?;
                let (size, sha256, url) = (p.next()?.parse().ok()?, unhex(p.next()?)?, p.next()?.into());
                if p.next().is_some() || !(1..=FILE_MAX).contains(&size) {
                    return None;
                }
                let Some(name) = NAMES.iter().copied().find(|n| *n == name) else { continue };
                if l.files.iter().any(|f| f.name == name) {
                    return None;
                }
                l.files.push(File { name, size, sha256, url });
            }
            _ => {}
        }
    }
    (l.number > 0 && !l.files.is_empty()).then_some(l)
}
