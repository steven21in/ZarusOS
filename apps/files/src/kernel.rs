//! The other parts of the kernel that the files of Files name, as far as they need them.

use crate::host::{self, Op};

/// What the kernel says about the clock, the settings and the screen, read again when Files
/// comes to the front.
pub mod info {
    use super::*;
    use alloc::string::String;
    use spin::Mutex;

    static TOLD: Mutex<String> = Mutex::new(String::new());

    pub fn read() {
        if let Ok(t) = host::text(Op::Info, &[]) {
            *TOLD.lock() = t;
        }
    }

    pub fn number(key: &str) -> usize {
        host::number(&TOLD.lock(), key)
    }
}

pub mod recycle {
    use alloc::string::String;
    use alloc::vec::Vec;

    #[derive(Clone)]
    pub struct BinItem {
        pub id: String,
        pub name: String,
        pub folder: Vec<String>,
        pub dir: bool,
        pub size: u64,
        pub date: u16,
        pub time: u16,
    }
}

pub mod fat {
    /// Today, as FAT writes it. (The time isn't needed here.)
    pub fn now_fat() -> (u16, u16) {
        (super::info::number("fat") as u16, 0)
    }
}

/// Where the suggested words go (src/wordbar.rs): told in the report.
pub mod wordbar {
    use crate::field::Field;
    use alloc::string::String;
    use spin::Mutex;

    static SPOT: Mutex<String> = Mutex::new(String::new());

    pub fn on_screen(f: &Field, x: usize, y: usize, h: usize) {
        *SPOT.lock() = f.spot((x as i32, y as i32, h as i32), true, false);
    }

    pub fn nowhere() {
        SPOT.lock().clear();
    }

    pub fn spot() -> String {
        SPOT.lock().clone()
    }
}

/// Keys for text boxes, as src/input.rs has them.
pub mod input {
    use super::xhci::Key;
    use crate::field::{self, Clip, Edit, Field, To};
    use crate::host::{self, Op};
    use alloc::string::String;
    use spin::Mutex;

    struct Board;

    impl Clip for Board {
        fn get(&mut self) -> Option<String> {
            host::text(Op::Clip, &[]).ok().filter(|t| !t.is_empty())
        }
        fn set(&mut self, text: &str) {
            let _ = host::send(Op::SetClip, &[], text.as_bytes());
        }
    }

    /// The text box typed in last (`Field::marked`), for the UI tests.
    static TYPED: Mutex<String> = Mutex::new(String::new());

    /// A key for the text box in use. False: not one for a text box (Enter, Escape, Tab...).
    pub fn type_into(f: &mut Field, key: Key) -> bool {
        let e = match key {
            Key::Char(c) => {
                f.insert(c);
                None
            }
            Key::Backspace => Some(Edit::Remove(To::Left)),
            Key::Left => Some(Edit::Go(To::Left, false)),
            Key::Right => Some(Edit::Go(To::Right, false)),
            Key::Shortcut(mods, code) => match field::edit(mods, code) {
                None => return false,
                e => e,
            },
            _ => return false,
        };
        if let Some(e) = e {
            f.edit(e, &mut Board);
        }
        *TYPED.lock() = f.marked();
        true
    }

    pub fn typed() -> String {
        TYPED.lock().clone()
    }
}

pub mod prefs {
    use super::*;
    use alloc::format;
    use alloc::string::String;

    /// "17:05" or "5:05 pm".
    pub fn time_text(h: u8, m: u8) -> String {
        if info::number("clock12") == 0 { format!("{h:02}:{m:02}") } else { format!("{}:{m:02} {}", (h + 11) % 12 + 1, if h < 12 { "am" } else { "pm" }) }
    }

    /// Day and month: "22 Dec", "22/12" or "12/22".
    pub fn day_text(month: u8, day: u8) -> String {
        const MON: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
        match info::number("dates") {
            0 => format!("{day} {}", MON[(month as usize).clamp(1, 12) - 1]),
            1 => format!("{day}/{month}"),
            _ => format!("{month}/{day}"),
        }
    }
}

pub mod theme {
    use crate::framebuffer::Color;
    use core::sync::atomic::{AtomicU32, Ordering::Relaxed};

    static ACCENT: AtomicU32 = AtomicU32::new(0x0A84FF);

    /// What LzGuiLook says: the accent colour, and whether the look is light.
    pub fn set(told: u32) {
        ACCENT.store(told & 0xFF_FFFF, Relaxed);
        crate::lightlook::ON.store(told & 1 << 24 != 0, Relaxed);
    }

    /// A shade of the standard blue as the same shade of the accent colour.
    pub fn tint(c: Color) -> Color {
        if accent() == Color(0x0A, 0x84, 0xFF) { c } else { crate::lightlook::tint(c, accent()) }
    }

    pub fn accent() -> Color {
        let v = ACCENT.load(Relaxed);
        Color((v >> 16) as u8, (v >> 8) as u8, v as u8)
    }
}

pub mod touch {
    #[derive(Clone, Copy)]
    pub enum TouchEvent {
        Down { slot: usize, x: i32, y: i32 },
        Move { slot: usize, x: i32, y: i32 },
        Up { slot: usize },
    }
}

pub mod ui {
    /// The finger number of the mouse (src/ui.rs).
    pub const POINTER_SLOT: usize = 15;
}

pub mod xhci {
    use core::sync::atomic::AtomicU8;

    #[derive(Clone, Copy, PartialEq, Eq)]
    pub enum Key {
        Char(char),
        Enter,
        Backspace,
        Escape,
        Up,
        Down,
        Left,
        Right,
        Tab,
        Shortcut(u8, u8),
    }

    pub const MOD_CTRL: u8 = 1;
    pub const MOD_SHIFT: u8 = 2;
    /// Held with the last key or touch.
    pub static MODS_HELD: AtomicU8 = AtomicU8::new(0);
}
