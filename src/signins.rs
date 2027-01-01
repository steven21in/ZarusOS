//! Every sign-in on the lock screen, right or wrong: who, how and when (Settings >
//! Account > History). Kept in SIGNINS.TXT on the stick, the newest `KEEP`, one a line:
//! `day minute how name`. It never leaves the Surface.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};
use spin::Mutex;

const FILE: &str = "SIGNINS.TXT";
const KEEP: usize = 200;

#[derive(Clone, Copy, PartialEq)]
pub enum How {
    Face,
    Pin,
    /// The Sign In button (no PIN set).
    Button,
    WrongPin,
    WrongFace,
}

impl How {
    pub const ALL: [How; 5] = [How::Face, How::Pin, How::Button, How::WrongPin, How::WrongFace];

}

#[derive(Clone)]
pub struct Entry {
    /// Days since 2000-01-01, minutes since midnight.
    pub day: u32,
    pub minute: u16,
    pub how: How,
    pub who: String,
}

static LIST: Mutex<Vec<Entry>> = Mutex::new(Vec::new());
static READ: AtomicBool = AtomicBool::new(false);

pub fn load() {
    let data = crate::fat::boot_volume().and_then(|(v, _)| v.read_path(FILE));
    let mut old = Vec::new();
    if let Ok(Some(b)) = data {
        for l in String::from_utf8_lossy(&b).lines() {
            let mut w = l.splitn(4, ' ');
            let mut n = || w.next().and_then(|v| v.parse::<u32>().ok());
            let (Some(day), Some(minute), Some(how)) = (n(), n(), n()) else { continue };
            let Some(&how) = How::ALL.get(how as usize) else { continue };
            old.push(Entry { day, minute: minute.min(1439) as u16, how, who: String::from(w.next().unwrap_or("")) });
        }
    }
    let mut l = LIST.lock();
    old.append(&mut l);
    *l = old;
    READ.store(true, Ordering::SeqCst);
}

/// Person `who` (accounts index) signed in, or someone failed to as them.
pub fn note(who: usize, how: How) {
    let Some(day) = crate::photos::today() else { return };
    let minute = crate::time::clock().map_or(0, |(h, m)| h as u16 * 60 + m as u16);
    let who = crate::accounts::get(who).map_or(String::new(), |a| a.name);
    {
        let mut l = LIST.lock();
        // Face ID looking again and again counts once a minute.
        if how == How::WrongFace && l.last().is_some_and(|e| e.how == how && e.day == day && e.minute == minute && e.who == who) {
            return;
        }
        l.push(Entry { day, minute, how, who });
        let over = l.len().saturating_sub(KEEP);
        l.drain(..over);
    }
    save();
}

/// The newest first.
pub fn list() -> Vec<Entry> {
    LIST.lock().iter().rev().cloned().collect()
}

pub fn clear() {
    LIST.lock().clear();
    save();
}

fn save() {
    static SAVING: Mutex<()> = Mutex::new(());
    let _ = crate::sched::spawn(|| {
        // Before the old list is read, saving would lose it.
        while !READ.load(Ordering::SeqCst) || SAVING.try_lock().map(|_g| write()).is_none() {
            crate::sched::sleep_ms(50);
        }
    });
}

fn write() {
    let mut t = String::new();
    for e in LIST.lock().iter() {
        t += &format!("{} {} {} {}\n", e.day, e.minute, How::ALL.iter().position(|h| *h == e.how).unwrap_or(0), e.who);
    }
    if let Err(e) = crate::fat::boot_volume().and_then(|(v, _)| v.write_path(FILE, t.as_bytes())) {
        crate::println!("sign-ins: not saved: {e}");
    }
}
