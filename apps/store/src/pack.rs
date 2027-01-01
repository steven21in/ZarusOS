//! The files of a large app as they come: all in one large file at the server, each packed by
//! itself (zlib). Only those that are missing here are asked for. Whether they are the right
//! ones, the kernel says.

use miniz_oxide::inflate::stream::{InflateState, inflate};
use miniz_oxide::{DataFormat, MZError, MZFlush, MZStatus};
use std::collections::VecDeque;

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Part {
    /// Where it is in the pack, how long it is there, and how long unpacked.
    pub at: u64,
    pub packed: u64,
    pub size: u64,
}

impl Part {
    pub fn read(line: &str) -> Option<Part> {
        let mut p = line.split(' ').map(str::parse::<u64>);
        Some(Part { at: p.next()?.ok()?, packed: p.next()?.ok()?, size: p.next()?.ok()? }).filter(|p| p.packed > 0)
    }
}

pub struct Pack {
    /// Those to come, the first one on its way.
    parts: VecDeque<Part>,
    /// What came of it, packed and unpacked.
    got: u64,
    made: u64,
    state: Box<InflateState>,
    out: Vec<u8>,
}

const WRONG: &str = "What came isn't what belongs to this app.";

impl Pack {
    pub fn new(parts: VecDeque<Part>) -> Pack {
        Pack { parts, got: 0, made: 0, state: InflateState::new_boxed(DataFormat::Zlib), out: vec![0; 256 << 10] }
    }

    /// The part of the large file to ask for next: from where, how many bytes. As many files
    /// as lie one after the other. None: all of them came.
    pub fn wants(&self) -> Option<(u64, u64)> {
        let first = self.parts.front()?;
        let mut end = first.at;
        for p in &self.parts {
            if p.at != end {
                break;
            }
            end += p.packed;
        }
        Some((first.at + self.got, end - first.at - self.got))
    }

    /// Is it between two files?
    pub fn between(&self) -> bool {
        self.got == 0
    }

    /// The next bytes; `to` gets what they hold. Ok(false): it doesn't want any more.
    pub fn take(&mut self, mut d: &[u8], to: &mut dyn FnMut(&[u8]) -> bool) -> Result<bool, String> {
        while !d.is_empty() {
            let Some(p) = self.parts.front().copied() else { return Err(WRONG.into()) };
            let (mut now, later) = d.split_at(d.len().min((p.packed - self.got) as usize));
            d = later;
            self.got += now.len() as u64;
            let mut end = false;
            loop {
                let r = inflate(&mut self.state, now, &mut self.out, MZFlush::None);
                now = &now[r.bytes_consumed..];
                self.made += r.bytes_written as u64;
                if self.made > p.size {
                    return Err(WRONG.into());
                }
                if r.bytes_written > 0 && !to(&self.out[..r.bytes_written]) {
                    return Ok(false);
                }
                match r.status {
                    Ok(MZStatus::StreamEnd) => {
                        end = true;
                        break;
                    }
                    // (Buf: nothing to do until more comes.)
                    Ok(_) | Err(MZError::Buf) if now.is_empty() && r.bytes_written < self.out.len() => break,
                    Ok(_) if r.bytes_consumed + r.bytes_written > 0 => {}
                    _ => return Err(WRONG.into()),
                }
            }
            if end != (self.got == p.packed) || !now.is_empty() || end && self.made != p.size {
                return Err(WRONG.into());
            }
            if end {
                self.parts.pop_front();
                (self.got, self.made) = (0, 0);
                self.state.reset(DataFormat::Zlib);
            }
        }
        Ok(true)
    }
}
