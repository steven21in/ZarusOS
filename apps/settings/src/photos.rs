//! Profile pictures and the settings of sign-in photos.

pub use crate::kernel::photos::*;
use alloc::sync::Arc;
use alloc::vec::Vec;
use spin::Mutex;

/// How wide and high a profile picture is.
pub const SIZE: usize = 160;

/// Person `i`'s picture. (Asked for once, until one changes.)
pub fn photo(i: usize) -> Option<Arc<Vec<u32>>> {
    static KNOWN: Mutex<(u32, Vec<(usize, Option<Arc<Vec<u32>>>)>)> = Mutex::new((u32::MAX, Vec::new()));
    let now = crate::more::photo_generation();
    let mut known = KNOWN.lock();
    if known.0 != now {
        *known = (now, Vec::new());
    }
    if let Some((_, p)) = known.1.iter().find(|p| p.0 == i) {
        return p.clone();
    }
    let p = crate::more::photo(i);
    known.1.push((i, p.clone()));
    p
}

/// It as a circle; false (nothing drawn) when they have none.
pub fn draw_round(i: usize, cx: usize, cy: usize, r: usize) -> bool {
    let p = photo(i);
    if let Some(p) = &p {
        crate::desktop::draw_round_px(p, SIZE, cx, cy, r);
    }
    p.is_some()
}
