//! `\ZARUS\START.TXT`: which of the two kernels starts, and how an update is going.
//! Shared by the kernel (safeupdate.rs) and the starter (apps/starter), so no heap here.
//!
//! One line of a fixed length, so the starter can write over it in place: the disk
//! changes a single block, all at once.

/// In \ZARUS\.
pub const FILE: &str = "START.TXT";
/// The two kernels, in \ZARUS\.
pub const KERNELS: [&str; 2] = ["KERNELA.EFI", "KERNELB.EFI"];
pub const LEN: usize = 64;
/// How often a new kernel may try to start.
pub const TRIES: u8 = 2;
const HEAD: &[u8] = b"LZSTART1 good=";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Phase {
    /// Nothing going on: the good kernel starts.
    Idle,
    /// An update is being written. Still so at a start: it was cut off.
    Writing,
    /// The other kernel is new and may try to start `left` more times.
    Trial,
    /// The new kernel didn't start: back to the good one.
    Failed,
    /// The new kernel is the good one now; the old system files can go.
    Clean,
}

const PHASES: [(Phase, &[u8]); 5] = [
    (Phase::Idle, b"idle   "),
    (Phase::Writing, b"writing"),
    (Phase::Trial, b"trial  "),
    (Phase::Failed, b"failed "),
    (Phase::Clean, b"clean  "),
];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct State {
    /// The kernel known to work (index into KERNELS).
    pub good: usize,
    pub phase: Phase,
    /// Tries left in a trial.
    pub left: u8,
}

impl State {
    pub fn encode(&self) -> [u8; LEN] {
        let mut out = [b' '; LEN];
        let name = PHASES.iter().find(|p| p.0 == self.phase).map_or(PHASES[0].1, |p| p.1);
        let mut at = 0;
        for part in [HEAD, &[b'A' + (self.good & 1) as u8], b" phase=", name, b" left=", &[b'0' + self.left.min(9)]] {
            out[at..at + part.len()].copy_from_slice(part);
            at += part.len();
        }
        out[LEN - 2..].copy_from_slice(b"\r\n");
        out
    }

    pub fn parse(b: &[u8]) -> Option<State> {
        let b = b.strip_prefix(HEAD)?;
        let good = match b.first()? {
            b'A' => 0,
            b'B' => 1,
            _ => return None,
        };
        let b = b[1..].strip_prefix(b" phase=")?;
        let phase = PHASES.iter().find(|p| b.starts_with(p.1))?.0;
        let left = b[PHASES[0].1.len()..].strip_prefix(b" left=")?.first()?.checked_sub(b'0').filter(|n| *n <= 9)?;
        Some(State { good, phase, left })
    }
}
