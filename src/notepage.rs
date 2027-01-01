//! Settings > Notifications: the apps that send them on the left, and what the picked one
//! may do on the right: pop up, stay silent or nothing, with or without a sound,
//! and which one (notices.rs keeps the choices).
//! SETTINGS.EXE (apps/settings) draws the page, here is what a tap does.

use super::*;
use crate::notices;
use crate::tunes::TUNES;
use super::super::codes::notepage::{SHOW, SOUND, TRY, TUNE};

// Touch codes inside `Target::Set`.
pub(in super::super) const FIRST: u16 = 20980;
pub(in super::super) const LAST: u16 = 20999;

/// How many had come in when the page was last drawn: another one redraws it.
fn play(k: usize) {
    crate::sound::notify_again();
    crate::sound::notify(notices::tune(k));
}

pub(in super::super) fn tap(d: &mut Desk, code: u16) {
    let k = pick(P_NOTICES, notices::SOURCES.len());
    let guest = crate::accounts::current_account().guest;
    match code {
        c if (SHOW..SHOW + 3).contains(&c) && !guest => {
            notices::set_shows(k, (c - SHOW) as u8);
        }
        SOUND if !guest => {
            let on = !notices::sound(k);
            notices::set_sound(k, on);
            if on {
                play(k);
            }
        }
        c if (TUNE..TUNE + TUNES.len() as u16).contains(&c) && !guest => {
            notices::set_tune(k, (c - TUNE) as usize);
            play(k);
        }
        TRY => {
            super::super::super::try_note(k);
            return;
        }
        _ => return,
    }
    super::super::draw(d);
}
