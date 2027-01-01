//! The list of the newest Zarus OS: one text file, signed with the reserve key alone. The
//! kernel (src/sysupdate.rs) checks it, `zsign` signs it on the PC (tools/sysrelease.py).
//!
//! ```text
//!     zarus-system 1
//!     sig <the reserve key's signature of everything after the line "--">
//!     --
//!     number 3
//!     version 0.8
//!     date 2027-01-12
//!     new Wi-Fi finds networks faster after sleep
//!     fixed The pointer no longer jumps when a window opens
//!     pack https://github.com/.../zarus-os-0.8.pack 620000000
//!     file KERNEL 8800000 <sha256>
//!     file DRAW.EXE 1900000 <sha256>
//!     file WINE/NLS/LOCALE.NLS 800000 <sha256>
//! ```
//!
//! All files of a version lie one after the other in one large file, the pack, in the order
//! of the list: a system fetches only the parts it needs. KERNEL is the kernel; the others
//! belong in \ZARUS\. What is signed begins with other words than zStore's list, so that
//! neither is ever taken for the other.

use crate::{Key, LIST_MAX, Refused, number, signed, unhex};
use alloc::string::String;
use alloc::vec::Vec;

pub const FIRST_LINE: &str = "zarus-system 1";
/// The kernel's name on the list.
pub const KERNEL: &str = "KERNEL";
/// The largest file (FAT32 has no larger ones), and the largest kernel.
pub const FILE_MAX: u64 = u32::MAX as u64;
pub const KERNEL_MAX: u64 = 64 << 20;
/// Folders and files of \ZARUS\ that belong to one computer: no version brings them.
const KEPT: [&str; 12] = ["LISTS.TXT", "OLD", "NEXT", "APPS", "START.TXT", "STORE.TXT", "ZSTORE.TXT", "UPDATE.TXT", "SYSTEM.TXT", "KERNELA.EFI", "KERNELB.EFI", "LOCALCA.PEM"];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    New,
    Better,
    Fixed,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Part {
    /// With "/" between folders.
    pub name: String,
    /// Where it begins in the pack.
    pub at: u64,
    pub size: u64,
    pub sha256: Key,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Release {
    pub number: u64,
    pub version: String,
    pub date: String,
    pub news: Vec<(Kind, String)>,
    /// The pack's address.
    pub pack: String,
    pub files: Vec<Part>,
}

pub fn message(body: &[u8]) -> Vec<u8> {
    [b"zarus system 1\n", body].concat()
}

/// Check the list in `data` and read it. `seen`: the highest number there was before.
pub fn open(data: &[u8], reserve: &Key, seen: u64) -> Result<Release, Refused> {
    let form = Refused::Form;
    if data.len() > LIST_MAX {
        return Err(form);
    }
    let cut = data.windows(4).position(|w| w == b"\n--\n").ok_or(form)?;
    let (head, body) = (core::str::from_utf8(&data[..cut]).map_err(|_| form)?, &data[cut + 4..]);
    let sig = head.strip_prefix(FIRST_LINE).and_then(|t| t.strip_prefix("\nsig ")).and_then(unhex).ok_or(form)?;
    if !signed(reserve, &message(body), &sig) {
        return Err(Refused::Signature);
    }
    let r = read(core::str::from_utf8(body).map_err(|_| form)?).ok_or(form)?;
    if r.number < seen { Err(Refused::Old) } else { Ok(r) }
}

/// The list itself. Lines it doesn't know are for later systems; one that it knows and
/// can't read makes the whole list no good.
pub fn read(body: &str) -> Option<Release> {
    let mut r = Release { number: 0, version: String::new(), date: String::new(), news: Vec::new(), pack: String::new(), files: Vec::new() };
    let (mut pack, mut at) = (0u64, 0u64);
    for l in body.lines() {
        let (k, v) = l.split_once(' ').unwrap_or((l, ""));
        match k {
            "number" => r.number = v.parse().ok()?,
            "version" => r.version = v.into(),
            "date" => r.date = v.into(),
            "new" => r.news.push((Kind::New, v.into())),
            "better" => r.news.push((Kind::Better, v.into())),
            "fixed" => r.news.push((Kind::Fixed, v.into())),
            "pack" => {
                let (url, size) = v.split_once(' ')?;
                (r.pack, pack) = (url.into(), size.parse().ok()?);
            }
            "file" => {
                let mut p = v.split(' ');
                let f = Part { name: p.next()?.into(), at, size: p.next()?.parse().ok()?, sha256: unhex(p.next()?)? };
                let most = if f.name == KERNEL { KERNEL_MAX } else { FILE_MAX };
                if p.next().is_some() || !fine(&f.name) || !(1..=most).contains(&f.size) {
                    return None;
                }
                at = at.checked_add(f.size)?;
                r.files.push(f);
            }
            _ => {}
        }
    }
    let kernels = r.files.iter().filter(|f| f.name == KERNEL).count();
    let mut names: Vec<String> = r.files.iter().map(|f| f.name.to_ascii_uppercase()).collect();
    names.sort_unstable();
    let twice = names.windows(2).any(|w| w[0] == w[1]);
    (r.number > 0 && number(&r.version).is_some() && kernels == 1 && !twice && pack == at && !r.pack.is_empty()).then_some(r)
}

/// May a file of a version be called that? Only below \ZARUS\, and none of the files
/// this computer keeps there for itself.
fn fine(name: &str) -> bool {
    let first = name.split('/').next().unwrap_or("");
    crate::file_name(name) && !KEPT.iter().any(|k| k.eq_ignore_ascii_case(first))
}
