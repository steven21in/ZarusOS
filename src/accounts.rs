//! The people who use this Surface: a name, a picture colour, whether they may change
//! settings, and their own PIN. Each person's Face ID is in its own file (face.rs,
//! by slot = the account's place in the list). Kept in ACCOUNTS.BIN on the stick.
//!
//! The first account is the owner. Built from the old single PIN the first time.

use crate::framebuffer::Color;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU8, Ordering};
use spin::Mutex;

const FILE: &[u8; 11] = b"ACCOUNTSBIN";
const MAGIC: &[u8; 8] = b"LZACC001";
pub const MAX: usize = 6;
pub const NAME_MAX: usize = 24;

pub type Pin = ([u8; 8], [u8; 20]);

#[derive(Clone)]
pub struct Account {
    pub name: String,
    /// `COLORS` index.
    pub color: u8,
    /// May change settings and add or remove people.
    pub admin: bool,
    /// The guest account: no PIN, nothing kept.
    pub guest: bool,
    pub pin: Option<Pin>,
}

/// Picture colours.
pub const COLORS: [Color; 6] = [
    Color(0x5A, 0x6E, 0xAA),
    Color(0xD2, 0x78, 0x3C),
    Color(0x3C, 0xAA, 0x6E),
    Color(0xB4, 0x50, 0xA0),
    Color(0xC8, 0x46, 0x46),
    Color(0x46, 0xA0, 0xC8),
];

static LIST: Mutex<Vec<Account>> = Mutex::new(Vec::new());
/// The signed-in person (index into the list).
static CURRENT: AtomicU8 = AtomicU8::new(0);

pub fn list() -> Vec<Account> {
    let l = LIST.lock();
    if l.is_empty() {
        return alloc::vec![owner(None)];
    }
    l.clone()
}

fn owner(pin: Option<Pin>) -> Account {
    Account { name: String::from("Owner"), color: 0, admin: true, guest: false, pin }
}

pub fn current() -> usize {
    (CURRENT.load(Ordering::Relaxed) as usize).min(list().len() - 1)
}

/// The signed-in person may change settings (and use the Terminal).
pub fn is_admin() -> bool {
    let a = current_account();
    a.admin && !a.guest
}

/// ACCOUNTS.BIN was there but couldn't be read: never overwrite it with less.
static UNREADABLE: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

pub fn current_account() -> Account {
    list()[current()].clone()
}

pub fn set_current(i: usize) {
    if i < list().len() {
        CURRENT.store(i as u8, Ordering::Relaxed);
        crate::face::set_slot(i as u8);
        save();
    }
}

pub fn get(i: usize) -> Option<Account> {
    list().get(i).cloned()
}

/// The first letter of the name, for the picture.
pub fn initial(name: &str) -> String {
    name.chars().next().map(|c| c.to_uppercase().collect()).unwrap_or_else(|| String::from("?"))
}

pub fn color(a: &Account) -> Color {
    COLORS[a.color as usize % COLORS.len()]
}

/// Change account `i` (and save).
pub fn update(i: usize, f: impl FnOnce(&mut Account)) {
    {
        let mut l = LIST.lock();
        if l.is_empty() {
            l.push(owner(None));
        }
        if let Some(a) = l.get_mut(i) {
            f(a);
        }
    }
    save();
}

/// Add a person; returns their place, or None when the list is full.
pub fn add(a: Account) -> Option<usize> {
    let i = {
        let mut l = LIST.lock();
        if l.is_empty() {
            l.push(owner(None));
        }
        if l.len() >= MAX {
            return None;
        }
        // The guest stays last.
        let at = l.iter().position(|x| x.guest).unwrap_or(l.len());
        let at = if a.guest { l.len() } else { at };
        l.insert(at, a);
        at
    };
    save();
    Some(i)
}

/// Remove person `i` (never the owner). Their Face ID goes too; the ones after move up.
pub fn remove(i: usize) {
    if i == 0 {
        return;
    }
    let n = {
        let mut l = LIST.lock();
        if i >= l.len() {
            return;
        }
        l.remove(i);
        l.len()
    };
    let cur = CURRENT.load(Ordering::Relaxed) as usize;
    if cur == i {
        CURRENT.store(0, Ordering::Relaxed);
    } else if cur > i {
        CURRENT.store(cur as u8 - 1, Ordering::Relaxed);
    }
    crate::face::remove_slot(i as u8, n as u8);
    crate::photos::remove_slot(i, n);
    crate::vault::remove_slot(i, n);
    crate::typing::remove_slot(i, n);
    crate::face::set_slot(CURRENT.load(Ordering::Relaxed));
    save();
}

pub fn guest_index() -> Option<usize> {
    list().iter().position(|a| a.guest)
}

/// Read ACCOUNTS.BIN, or start from the old PIN (from SETTINGS.BIN).
pub fn load(old_pin: Option<Pin>) {
    let read = crate::fat::boot_volume().and_then(|(v, _)| match v.root_file(FILE)? {
        Some(e) => v.read_file(&e).map(Some),
        None => Ok(None),
    });
    let mut out = Vec::new();
    let mut cur = 0u8;
    let mut bad = false;
    match &read {
        Err(e) if !e.contains("no USB storage") => bad = true,
        Ok(Some(b)) if b.len() < 10 || &b[..8] != MAGIC => bad = true,
        _ => {}
    }
    if let Ok(Some(b)) = read {
        if b.len() >= 10 && &b[..8] == MAGIC {
            let n = b[8] as usize;
            cur = b[9];
            let mut p = 10;
            for _ in 0..n.min(MAX) {
                let Some(&len) = b.get(p) else { break };
                let len = len as usize;
                let Some(name) = b.get(p + 1..p + 1 + len) else { break };
                p += 1 + len;
                let Some(rest) = b.get(p..p + 32) else { break };
                let pin = (rest[3] != 0).then(|| (rest[4..12].try_into().unwrap(), rest[12..32].try_into().unwrap()));
                out.push(Account { name: String::from(core::str::from_utf8(name).unwrap_or("?")), color: rest[0], admin: rest[1] != 0, guest: rest[2] != 0, pin });
                p += 32;
            }
        }
    }
    if bad {
        crate::println!("accounts: ACCOUNTS.BIN could not be read; changes won't be saved until restart");
        UNREADABLE.store(true, Ordering::Relaxed);
    }
    if out.is_empty() {
        out.push(owner(old_pin));
    }
    if cur as usize >= out.len() {
        cur = 0;
    }
    *LIST.lock() = out;
    CURRENT.store(cur, Ordering::Relaxed);
    crate::face::set_slot(cur);
}

/// Write ACCOUNTS.BIN (in the background).
pub fn save() {
    if UNREADABLE.load(Ordering::Relaxed) {
        crate::println!("accounts: not saved (ACCOUNTS.BIN was unreadable at start)");
        return;
    }
    let l = list();
    let mut b = Vec::new();
    b.extend_from_slice(MAGIC);
    b.push(l.len() as u8);
    b.push(CURRENT.load(Ordering::Relaxed));
    for a in &l {
        let name = a.name.as_bytes();
        let len = name.len().min(NAME_MAX * 4);
        b.push(len as u8);
        b.extend_from_slice(&name[..len]);
        b.push(a.color);
        b.push(a.admin as u8);
        b.push(a.guest as u8);
        match a.pin {
            Some((salt, hash)) => {
                b.push(1);
                b.extend_from_slice(&salt);
                b.extend_from_slice(&hash);
            }
            None => b.extend_from_slice(&[0; 29]),
        }
    }
    let _ = crate::sched::spawn(move || {
        if let Err(e) = crate::fat::boot_volume().and_then(|(v, _)| v.write_root_file(FILE, &b)) {
            crate::println!("accounts: not saved: {e}");
        }
    });
}
