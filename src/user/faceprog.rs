//! FACEID.EXE (apps/faceid), Face ID's two networks in a program of their own (helper.rs):
//! it finds the faces in a picture and turns one into a face vector. face.rs keeps the
//! saved faces, compares, and decides. If the program breaks, that look at the camera has
//! no vector, and the PIN works as always.

use super::helper::{Answer, Def, Helper, Source};
use crate::camera::{IR_H, IR_W};
use crate::facenet::{DET, Det, VEC};
use crate::sysfiles;
use alloc::vec::Vec;

/// (Kept once it runs: unlocking shouldn't wait for the networks to be read. A look takes
/// a tenth of a second on the Surface; an emulator needs seconds.)
pub static FACE: Helper = Helper::new(Def { file: sysfiles::FACEID, word: "faceid", tag: "[face]", idle_ms: 0, busy: || false, job_ms: 30_000, per_second: 1 << 20, source });

/// The networks (`zarus.py models`).
pub const DET_FILE: &str = "ZARUS\\MODELS\\FACEDET.BIN";
pub const REC_FILE: &str = "ZARUS\\MODELS\\FACEREC.BIN";

// Keep in step with apps/faceid/src/main.rs.
fn source(what: u64) -> Option<Source> {
    match what {
        1 => Some(Source::File(DET_FILE)),
        2 => Some(Source::File(REC_FILE)),
        _ => None,
    }
}
const WARM: u64 = 1;
const FIND: u64 = 2;
const EMBED: u64 = 3;
const OK: u8 = 0;
const NO_NETS: u8 = 1;

/// Why there is no answer.
#[derive(Clone, Copy, PartialEq)]
pub enum Fault {
    /// The networks' files are missing or no good.
    NoNets,
    /// The program is missing or doesn't start.
    NoProgram,
    /// It broke on this picture.
    Broke,
}

fn ask(kind: u64, data: &[u8]) -> Result<Vec<f32>, Fault> {
    let b = match FACE.ask(kind, data) {
        Answer::Found(b) => b,
        Answer::Broke => return Err(Fault::Broke),
        Answer::Missing => return Err(Fault::NoProgram),
    };
    match b.split_first() {
        Some((&OK, rest)) => {
            let f: Vec<f32> = rest.chunks_exact(4).map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect();
            // (A number that isn't one would slip through every "less than".)
            if f.iter().all(|x| x.is_finite()) { Ok(f) } else { Err(Fault::Broke) }
        }
        Some((&NO_NETS, _)) => Err(Fault::NoNets),
        _ => Err(Fault::Broke),
    }
}

/// Have the program started and the networks read.
pub fn warm() -> Result<(), Fault> {
    ask(WARM, &[]).map(|_| ())
}

/// The faces in the grey picture `px` (the IR camera's size), best first.
pub fn find(px: &[u8]) -> Result<Vec<Det>, Fault> {
    debug_assert_eq!(px.len(), IR_W * IR_H);
    Ok(ask(FIND, px)?.as_chunks::<DET>().0.iter().map(Det::from_floats).collect())
}

/// Face `d` of the picture as a vector of length 1.
pub fn embed(px: &[u8], d: &Det) -> Result<[f32; VEC], Fault> {
    let mut data = Vec::with_capacity(px.len() + 4 * DET);
    data.extend_from_slice(px);
    d.to_floats().iter().for_each(|x| data.extend_from_slice(&x.to_le_bytes()));
    let v: [f32; VEC] = ask(EMBED, &data)?.try_into().map_err(|_| Fault::Broke)?;
    // A longer one would look like everybody.
    let len: f32 = v.iter().map(|x| x * x).sum();
    if (0.99..1.01).contains(&len) { Ok(v) } else { Err(Fault::Broke) }
}
