//! Which Zarus OS this is, and what its last versions brought (WHATSNEW.txt).

use alloc::vec::Vec;

/// Major and minor version, the top one of WHATSNEW.txt.
pub const VERSION: &str = env!("OS_VERSION");
/// When the code was from (year, month, day, then hour and minute in UTC); a "+" after it:
/// built with changes that weren't committed.
pub const BUILD: &str = env!("OS_BUILD");
/// The day of BUILD as "2026-12-23" (empty if unknown).
pub const BUILD_DATE: &str = env!("OS_BUILD_DATE");
/// Version and commit, as Linux writes a kernel's.
pub const KERNEL: &str = concat!(env!("OS_VERSION"), ".0-g", env!("OS_COMMIT"));

#[derive(Clone, Copy, PartialEq)]
pub enum Kind {
    New,
    Better,
    Fixed,
}

pub struct Release {
    pub version: &'static str,
    /// "2026-12-23".
    pub date: &'static str,
    pub changes: Vec<(Kind, &'static str)>,
}

/// Every version, the newest first.
pub fn releases() -> Vec<Release> {
    let mut out: Vec<Release> = Vec::new();
    for line in include_str!("../WHATSNEW.txt").lines().filter(|l| !l.starts_with('#')) {
        let Some((word, rest)) = line.split_once(' ') else { continue };
        let kind = match word {
            "new" => Kind::New,
            "better" => Kind::Better,
            "fixed" => Kind::Fixed,
            _ => {
                out.push(Release { version: word, date: rest.trim(), changes: Vec::new() });
                continue;
            }
        };
        if let Some(r) = out.last_mut() {
            r.changes.push((kind, rest.trim()));
        }
    }
    out
}
