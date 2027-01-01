//! Face ID in Settings (approved mockup, 2026-12-22): what a tap on its page does. The page
//! itself is drawn by SETTINGS.EXE (apps/settings), and the camera's picture and its guide by
//! face.rs while the camera runs (`crate::desktop::face_view` tells it where). Long jobs
//! (set-up, check, preview) run as shell commands.

use super::*;
use crate::face;
use super::settings::codes::faceapp::{HDR_TOGGLE, HDR_MAIN, TAB, PREVIEW, CHECK, MIRROR, STOP, STRICT, OPT, SET_UP, IMPROVE, REMOVE, UNLEARN, SHOT, DEBUG_LOG};

pub(crate) static TAB_NOW: AtomicU8 = AtomicU8::new(0);

fn run(cmd: &str) {
    ui::type_line(cmd);
}

pub(super) fn tap(d: &mut Desk, code: u16) {
    let mut o = face::opts();
    match code {
        HDR_TOGGLE => {
            if face::looks().is_none() {
                run("face enrol");
            } else {
                o.lock_screen = !o.lock_screen;
                face::set_opts(o);
            }
        }
        HDR_MAIN | IMPROVE if face::looks().is_some() => run("face improve"),
        HDR_MAIN | SET_UP | IMPROVE => run("face enrol"),
        c if (TAB..TAB + 4).contains(&c) => TAB_NOW.store((c - TAB) as u8, Ordering::Relaxed),
        PREVIEW => run("face preview 60"),
        CHECK => run("face check"),
        STOP => face::stop(),
        MIRROR => {
            o.mirror = !o.mirror;
            face::set_opts(o);
        }
        c if (STRICT..STRICT + 3).contains(&c) => {
            o.strict = (c - STRICT) as u8;
            face::set_opts(o);
        }
        c if (OPT..OPT + 6).contains(&c) => {
            let f = match c - OPT {
                0 => &mut o.depth,
                1 => &mut o.facing,
                2 => &mut o.lock_screen,
                3 => &mut o.welcome,
                4 => &mut o.learn_good,
                _ => &mut o.learn_pin,
            };
            *f = !*f;
            face::set_opts(o);
        }
        REMOVE => ask_in(d, "Remove your face?", "Face ID forgets your face on this Surface. You can set it up again at any time.", "Remove", || ui::type_line("face forget")),
        UNLEARN => run("face unlearn"),
        SHOT => run("face shot"),
        DEBUG_LOG => {
            let on = !face::DEBUG.load(Ordering::Relaxed);
            face::DEBUG.store(on, Ordering::Relaxed);
        }
        _ => return,
    }
    settings::draw(d);
}
