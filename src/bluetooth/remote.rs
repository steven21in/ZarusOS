//! A speaker's buttons, and its own volume (AVRCP): its Play, Next and volume buttons work
//! here, and where it can, the volume of this Surface is the speaker's own.

use super::speaker::Session;
use crate::sound;
use crate::{println, xhci};
use alloc::vec::Vec;
use core::sync::atomic::Ordering;

#[derive(Default)]
pub(super) struct Remote {
    /// The channel, once it is open and we asked for the volume there.
    chan: Option<u16>,
    label: u8,
    /// The speaker sets its volume: this one now, in percent.
    level: Option<u8>,
    /// The Surface's own volume, for when the speaker is gone.
    home: Option<u8>,
    /// It wants to know when music starts or stops: with this label, and what it knows.
    waits: Option<(u8, bool)>,
    /// Volume and state were looked at then.
    looked: u64,
}

/// AV/C: what kind of command or answer.
const CONTROL: u8 = 0;
const NOTIFY: u8 = 3;
const NOT_HERE: u8 = 8;
const ACCEPTED: u8 = 9;
const REJECTED: u8 = 10;
const STABLE: u8 = 12;
const CHANGED: u8 = 13;
const INTERIM: u8 = 15;

/// Requests of AVRCP itself.
const CAPABILITIES: u8 = 0x10;
const PLAY_STATUS: u8 = 0x30;
const REGISTER: u8 = 0x31;
const SET_VOLUME: u8 = 0x50;
/// What can be registered for.
const ON_PLAY: u8 = 1;
const ON_VOLUME: u8 = 13;
/// Who wrote AVRCP down: "Bluetooth SIG".
const SIG: [u8; 3] = [0, 0x19, 0x58];

/// A speaker at volume 0 is given this at most.
const START: u8 = 40;

fn percent(v: u8) -> u8 {
    ((v as u32 & 0x7F) * 100 / 127) as u8
}
fn theirs(percent: u8) -> u8 {
    (percent as u32 * 127).div_ceil(100) as u8
}

/// The key a button stands for. Play and Pause are one key here, so one that wants what
/// is already so does nothing.
fn key(button: u8) -> Option<u16> {
    let plays = sound::heard();
    Some(match button {
        0x41 => xhci::MEDIA_LOUDER,
        0x42 => xhci::MEDIA_QUIETER,
        0x43 => xhci::MEDIA_MUTE,
        0x44 if !plays => xhci::MEDIA_PLAY,
        0x46 if plays => xhci::MEDIA_PLAY,
        0x45 => xhci::MEDIA_STOP,
        0x4B => xhci::MEDIA_NEXT,
        0x4C => xhci::MEDIA_PREVIOUS,
        _ => return None,
    })
}

impl Session {
    fn remote_send(&self, chan: u16, label: u8, answer: bool, body: &[u8]) {
        let mut p = alloc::vec![label << 4 | (answer as u8) << 1, 0x11, 0x0E];
        p.extend_from_slice(body);
        if let Ok(t) = self.theirs(chan)
            && let Err(e) = self.send(t, &p)
        {
            println!("bt: speaker: {e}");
        }
    }

    /// One of AVRCP's own requests or answers.
    fn remote_say(&self, chan: u16, label: u8, answer: bool, kind: u8, what: u8, d: &[u8]) {
        let mut b = alloc::vec![kind, 0x48, 0, SIG[0], SIG[1], SIG[2], what, 0];
        b.extend_from_slice(&(d.len() as u16).to_be_bytes());
        b.extend_from_slice(d);
        self.remote_send(chan, label, answer, &b);
    }

    fn remote_ask(&mut self, chan: u16, kind: u8, what: u8, d: &[u8]) {
        self.remote.label = (self.remote.label + 1) & 15;
        self.remote_say(chan, self.remote.label, false, kind, what, d);
    }

    pub(super) fn remote_packet(&mut self, chan: u16, p: &[u8]) {
        // (In pieces: nothing we ask for comes so.)
        if p.len() < 6 || p[0] >> 2 & 3 != 0 {
            return;
        }
        let (label, answer, b) = (p[0] >> 4, p[0] & 2 != 0, &p[3..]);
        if p[1..3] != [0x11, 0x0E] {
            if !answer {
                let r = [p[0] | 3, p[1], p[2]];
                if let Ok(t) = self.theirs(chan) {
                    let _ = self.send(t, &r);
                }
            }
            return;
        }
        // AVRCP's own: who wrote it, what, and its length.
        let own = (b[2] == 0 && b.len() >= 10 && b[3..6] == SIG).then(|| (b[6], &b[10..]));
        match (answer, own) {
            (true, Some((what, d))) => self.remote_answer(chan, b[0], what, d),
            (true, None) => {}
            (false, Some((what, d))) => self.remote_asked(chan, label, what, d),
            (false, None) => {
                let mut r: Vec<u8> = b.to_vec();
                r[0] = NOT_HERE;
                match b[2] {
                    // A button goes down, and up again.
                    0x7C if b.len() >= 5 => {
                        r[0] = ACCEPTED;
                        if b[3] & 0x80 == 0
                            && let Some(k) = key(b[3])
                        {
                            crate::desktop::media_key(k);
                        }
                    }
                    // What we are: a panel with buttons.
                    0x30 => r = alloc::vec![STABLE, 0xFF, 0x30, 7, 0x48, SIG[0], SIG[1], SIG[2]],
                    0x31 => r = alloc::vec![STABLE, 0xFF, 0x31, 7, 0x48, 0xFF, 0xFF, 0xFF],
                    _ => {}
                }
                self.remote_send(chan, label, true, &r);
            }
        }
    }

    fn remote_asked(&mut self, chan: u16, label: u8, what: u8, d: &[u8]) {
        let plays = sound::heard();
        // (1 plays, 2 is paused.)
        let state = if plays { 1 } else { 2 };
        match (what, d.first()) {
            (CAPABILITIES, Some(2)) => self.remote_say(chan, label, true, STABLE, what, &[2, 1, SIG[0], SIG[1], SIG[2]]),
            (CAPABILITIES, Some(3)) => self.remote_say(chan, label, true, STABLE, what, &[3, 1, ON_PLAY]),
            (PLAY_STATUS, _) => self.remote_say(chan, label, true, STABLE, what, &[0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, state]),
            (REGISTER, Some(&ON_PLAY)) => {
                self.remote_say(chan, label, true, INTERIM, what, &[ON_PLAY, state]);
                self.remote.waits = Some((label, plays));
            }
            (CAPABILITIES | REGISTER, _) => self.remote_say(chan, label, true, REJECTED, what, &[1]), // no such thing
            _ => self.remote_say(chan, label, true, REJECTED, what, &[0]),                            // unknown request
        }
    }

    fn remote_answer(&mut self, chan: u16, kind: u8, what: u8, d: &[u8]) {
        match (what, kind, d) {
            (REGISTER, INTERIM | CHANGED, &[ON_VOLUME, v, ..]) => {
                let first = self.remote.level.is_none();
                if kind == CHANGED {
                    // It tells once each time it is asked.
                    self.remote_ask(chan, NOTIFY, REGISTER, &[ON_VOLUME, 0, 0, 0, 0]);
                }
                if first {
                    let home = sound::volume();
                    self.remote.home = Some(home);
                    println!("bt: the speaker sets its own volume, {}% now", percent(v));
                    // At 0 it may only not know: then a little.
                    let level = if v & 0x7F == 0 { home.min(START) } else { percent(v) };
                    self.remote.level = Some(if v & 0x7F == 0 { 0 } else { level });
                    sound::VOLUME.store(level, Ordering::Relaxed);
                    sound::set_away_volume(true);
                } else if kind == CHANGED && self.remote.level != Some(percent(v)) {
                    let level = percent(v);
                    self.remote.level = Some(level);
                    let _ = crate::sched::spawn(move || crate::desktop::levels::speaker_volume(level));
                }
            }
            (REGISTER, NOT_HERE | REJECTED, _) if self.remote.level.is_none() => println!("bt: the speaker leaves the volume to this Surface"),
            _ => {}
        }
    }

    /// Now and then: the channel may be new, the volume or the music may have changed.
    pub(super) fn remote_look(&mut self, chan: Option<u16>, now: u64) {
        if now < self.remote.looked + 50 {
            return;
        }
        self.remote.looked = now;
        let Some(chan) = chan else {
            self.remote.chan = None;
            return;
        };
        if self.remote.chan != Some(chan) {
            self.remote.chan = Some(chan);
            self.remote.waits = None;
            self.remote_ask(chan, NOTIFY, REGISTER, &[ON_VOLUME, 0, 0, 0, 0]);
        }
        let v = sound::volume().min(100);
        if self.remote.level.is_some_and(|l| l != v) {
            self.remote.level = Some(v);
            self.remote_ask(chan, CONTROL, SET_VOLUME, &[theirs(v)]);
        }
        let plays = sound::heard();
        if let Some((label, _)) = self.remote.waits.filter(|w| w.1 != plays) {
            self.remote.waits = None;
            self.remote_say(chan, label, true, CHANGED, REGISTER, &[ON_PLAY, if plays { 1 } else { 2 }]);
        }
    }

    /// The speaker is gone: the Surface's own volume again.
    pub(super) fn remote_over(&mut self) {
        sound::set_away_volume(false);
        if let Some(v) = self.remote.home.take() {
            crate::prefs::set(&sound::VOLUME, v);
        }
    }
}
