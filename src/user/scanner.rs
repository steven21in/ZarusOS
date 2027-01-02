//! SCANNER.EXE (apps/scanner), the malware scanner's program: it matches the pattern rules
//! and checks who signed a file, both of which mean taking apart files nobody trusts. If
//! one breaks it, the program ends and not the kernel (helper.rs). malscan.rs decides what
//! happens to a file; the fingerprints and the EICAR test stay there, as they only need a
//! hash. A file that breaks it twice counts as one that couldn't be checked, and isn't opened.

use super::helper::{self, Def, Helper, Source};
use crate::sysfiles;
use alloc::string::String;

// Keep in step with apps/scanner/src/main.rs.
const RULES: u64 = 1;
const ROOTS: u64 = 2;

/// (It does 60 MB a second on a fast PC; an emulator needs far longer.)
pub static SCANNER: Helper = Helper::new(Def { file: sysfiles::SCANNER, word: "scanner", tag: "[malscan]", idle_ms: 30_000, busy: || false, job_ms: 30_000, per_second: 256 << 10, source });

fn source(what: u64) -> Option<Source> {
    match what {
        RULES => Some(Source::Memory(sysfiles::bytes(sysfiles::RULES))),
        ROOTS => Some(Source::Memory(sysfiles::bytes(sysfiles::CODEROOT))),
        _ => None,
    }
}

/// How a check went.
pub enum Answer {
    Found(String),
    Broke,
    Missing,
}

fn ask(kind: u64, data: &[u8]) -> Answer {
    match SCANNER.ask(kind, data) {
        // Without control characters (but new lines).
        helper::Answer::Found(b) => Answer::Found(String::from_utf8_lossy(&b).chars().filter(|c| *c == '\n' || !c.is_control()).collect()),
        helper::Answer::Broke => Answer::Broke,
        helper::Answer::Missing => Answer::Missing,
    }
}

/// The rules that match `data` ("name|source|author", a line each).
pub fn rules(data: &[u8]) -> Answer {
    ask(1, data)
}

/// Who signed `data`: "V" and the publisher, "B" and what is wrong, or "U".
pub fn signer(data: &[u8]) -> Answer {
    ask(2, data)
}

/// Is the program there, and does it start?
pub fn there() -> bool {
    SCANNER.there()
}

/// The rules, the trusted roots or the program itself changed.
pub fn lists_changed() {
    SCANNER.changed();
}
