//! Settings > Notifications: the apps that send them on the left, and what the picked one
//! may do on the right: pop up, stay silent or nothing, with or without a sound,
//! and which one
//! (notices.rs keeps the choices).

use super::*;
use crate::notices;
use crate::tunes::TUNES;
use crate::codes::notepage::{SHOW, SOUND, TRY, TUNE};

/// How many had come in when the page was last drawn: another one redraws it.
static SHOWN: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

pub(in super::super) fn wants_redraw() -> bool {
    notices::sent_all() != SHOWN.load(Ordering::Relaxed)
}

fn color(k: usize) -> Color {
    let (r, g, b) = notices::SOURCES[k].color;
    Color(r, g, b)
}

pub(super) fn describe() -> Pg {
    SHOWN.store(notices::sent_all(), Ordering::Relaxed);
    let all = &notices::SOURCES;
    let sel = pick(P_NOTICES, all.len());
    let rows = all
        .iter()
        .enumerate()
        .filter(|(_, s)| crate::more::app_there(s.icon)) // (an app's icon is its number)
        .map(|(k, s)| {
            let c = match notices::shows(k) {
                notices::OFF => RED,
                notices::POPUP => GREEN,
                _ => colors::DIM,
            };
            row(Pic::Symbol(s.icon, color(k)), s.name, s.about, &notices::text(k), c, k, sel)
        })
        .collect();
    let guest = crate::accounts::current_account().guest;
    let (s, how, loud) = (&all[sel], notices::shows(sel), notices::sound(sel));
    let mut what = Vec::new();
    if guest {
        what.push(kv("When something happens", notices::text(sel)));
        what.push(note("Guests can't change this."));
    } else {
        let from = s.warning as usize;
        what.push(choice("When something happens", &notices::SHOWS[from..], (how as usize).saturating_sub(from), SHOW + from as u16));
        if how != notices::OFF {
            what.push(switch("Play a sound", loud, Target::Set(SOUND)));
            if loud {
                let look = |t: usize| if t == notices::tune(sel) { Look::Blue } else { Look::Plain };
let all: Vec<_> = TUNES.iter().enumerate().map(|(t, tune)| button(tune.name, look(t), TUNE + t as u16)).collect();
                what.extend(all.chunks(4).map(|four| It::Buttons(four.to_vec())));
            }
        }
    }
    what.push(note(match how {
        notices::OFF => "Nothing shows and nothing is kept in the list. Only the System Log has it.",
        notices::SILENT => "The dot in the menu bar turns blue, and it waits in the list there. Nothing covers your apps.",
        _ => "A card shows at the top of the screen for 4 seconds, then it waits in the list.",
    }));
    if how != notices::OFF && loud && crate::sound::MUTED.load(Ordering::Relaxed) != 0 {
        what.push(note("The sound is muted now, so you won't hear it."));
    }
    if s.warning {
        what.push(note("These warnings can be silent, but not off."));
    }
    if how != notices::OFF {
        what.push(It::Buttons(vec![button("Try it", Look::Blue, TRY)]));
    }
    let mut last: Vec<It> = crate::more::latest_notes(sel, 5).into_iter().map(|(title, body, at)| It::Event(color(sel), format!("{title}: {body}"), at)).collect();
    if last.is_empty() {
        last.push(note("Nothing in the list from here."));
    }
    last.insert(0, kv("Since start-up", format!("{}", notices::sent(sel))));
    let with = |f: &dyn Fn(usize) -> bool| (0..all.len()).filter(|&k| f(k)).count();
    Pg {
        status: format!(
            "{} pop up, {} with a sound, {} off",
            with(&|k| notices::shows(k) == notices::POPUP),
            with(&|k| notices::sound(k) && notices::shows(k) != notices::OFF),
            with(&|k| notices::shows(k) == notices::OFF)
        ),
        list: "Apps",
        rows,
        cards: vec![
            wide(&s.name.to_uppercase(), color(sel), what),
            wide("LATEST", IOS_BLUE, last),
        ],
        ..Pg::default()
    }
}

