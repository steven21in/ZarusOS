//! What the pages use of the kernel's parts that isn't asked for: constants, and small sums
//! with what was. The same as in the kernel's files of these names.

use crate::wire::Take;
use alloc::format;
use alloc::string::String;

pub mod accounts {
    use super::*;
    use crate::framebuffer::Color;
    use alloc::vec::Vec;

    pub const MAX: usize = 6;

    #[derive(Clone)]
    pub struct Account {
        pub name: String,
        pub color: u8,
        pub admin: bool,
        pub guest: bool,
        /// There is one. (What it is stays in the kernel.)
        pub pin: bool,
    }

    fn all() -> (usize, Vec<Account>) {
        let (now, people) = crate::more::people();
        (now, people.into_iter().map(|(name, color, admin, guest, pin)| Account { name, color, admin, guest, pin }).collect())
    }
    pub fn list() -> Vec<Account> {
        all().1
    }
    pub fn current() -> usize {
        all().0
    }
    pub fn current_account() -> Account {
        let (now, mut all) = all();
        all.swap_remove(now)
    }
    pub fn get(i: usize) -> Option<Account> {
        list().get(i).cloned()
    }
    pub fn guest_index() -> Option<usize> {
        list().iter().position(|a| a.guest)
    }
    pub fn is_admin() -> bool {
        crate::more::admin()
    }
    pub fn initial(name: &str) -> String {
        name.chars().next().map(|c| c.to_uppercase().collect()).unwrap_or_else(|| String::from("?"))
    }
    pub fn color(a: &Account) -> Color {
        crate::accounts::COLORS[a.color as usize % crate::accounts::COLORS.len()]
    }
}

pub mod avscan {
    use super::*;

    #[derive(Clone, PartialEq, Eq)]
    pub enum Kind {
        Quick,
        Full,
        Folder(String),
    }

    impl Take<'_> for Kind {
        fn take(from: &mut &[u8]) -> Option<Self> {
            Some(match u8::take(from)? {
                0 => Kind::Quick,
                1 => Kind::Full,
                _ => Kind::Folder(Take::take(from)?),
            })
        }
    }

    impl Kind {
        pub fn name(&self) -> String {
            match self {
                Kind::Quick => String::from("Quick scan"),
                Kind::Full => String::from("Full scan"),
                Kind::Folder(f) => format!("Scan of {f}"),
            }
        }
    }

    #[derive(Clone)]
    pub enum Ev {
        /// What, files looked at, found, milliseconds, stopped by the person.
        Scan(Kind, u64, u64, u64, bool),
        /// Worked, what it said.
        Lists(bool, String),
    }

    impl Take<'_> for Ev {
        fn take(from: &mut &[u8]) -> Option<Self> {
            Some(match u8::take(from)? {
                0 => Ev::Scan(Take::take(from)?, Take::take(from)?, Take::take(from)?, Take::take(from)?, Take::take(from)?),
                _ => Ev::Lists(Take::take(from)?, Take::take(from)?),
            })
        }
    }

    impl crate::avscan::Progress {
        /// Tenths of a percent.
        pub fn permille(&self) -> u32 {
            if self.counting || self.bytes == 0 {
                return 0;
            }
            (self.done_bytes.saturating_mul(1000) / self.bytes).min(1000) as u32
        }
    }
}

pub mod battery {
    use super::*;

    impl crate::battery::State {
        /// "Charging" / "Fully charged" / "On battery".
        pub fn source(&self) -> &'static str {
            if !self.ac {
                "Power source: Battery"
            } else if self.full_flag || self.percent >= 100 {
                "Fully charged"
            } else if self.current > 0 {
                "Charging"
            } else {
                "Power adapter (not charging)"
            }
        }

        /// Time to empty (on battery) or to full (charging), as text.
        pub fn time_text(&self) -> Option<String> {
            let cur = self.current as i32;
            let mins = if !self.ac && cur < 0 {
                self.remaining as i32 * 60 / -cur
            } else if self.ac && cur > 0 && self.remaining < self.full {
                (self.full - self.remaining) as i32 * 60 / cur
            } else {
                return None;
            };
            if !(1..=48 * 60).contains(&mins) {
                return None;
            }
            let t = if mins >= 60 { format!("{} h {} min", mins / 60, mins % 60) } else { format!("{mins} min") };
            Some(if self.ac { format!("{t} until full") } else { format!("{t} remaining") })
        }
    }
}

pub mod cleanup {
    pub fn to_free(r: &crate::cleanup::Report) -> u64 {
        (0..4).filter(|&k| crate::cleanup::ticked(k)).map(|k| r.junk[k].0).sum()
    }
}

pub mod firewall {
    use super::*;
    use crate::firewall::{Dir, Proto};

    #[derive(Clone, Copy, PartialEq, Eq)]
    pub enum AppMode {
        Allow,
        Ask,
        Block,
        /// Internet only between these minutes of the day.
        Hours(u16, u16),
    }

    impl Take<'_> for AppMode {
        fn take(from: &mut &[u8]) -> Option<Self> {
            Some(match u8::take(from)? {
                0 => AppMode::Allow,
                1 => AppMode::Ask,
                2 => AppMode::Block,
                _ => AppMode::Hours(Take::take(from)?, Take::take(from)?),
            })
        }
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    pub enum Expiry {
        Never,
        /// Until this uptime in ms.
        Hour(u64),
        /// Until the next restart.
        Restart,
    }

    impl Take<'_> for Expiry {
        fn take(from: &mut &[u8]) -> Option<Self> {
            Some(match u8::take(from)? {
                0 => Expiry::Never,
                1 => Expiry::Hour(Take::take(from)?),
                _ => Expiry::Restart,
            })
        }
    }

    impl Dir {
        pub fn short(self) -> &'static str {
            match self {
                Dir::Out => "Out",
                Dir::In => "In",
                Dir::Both => "Both",
            }
        }
    }

    impl Proto {
        pub fn name(self) -> &'static str {
            match self {
                Proto::Tcp => "TCP",
                Proto::Udp => "UDP",
                Proto::Any => "Any",
            }
        }
    }
}

pub mod malscan {
    use super::*;

    pub const UNCHECKED: &str = "Couldn't be checked";

    pub fn hex(h: &[u8]) -> String {
        h.iter().map(|b| format!("{b:02x}")).collect()
    }
}

pub mod nvme {
    /// What a new partition for Zarus OS needs at least, and has room enough with (blocks).
    pub mod newpart {
        pub const LEAST: u64 = 12 << 21;
        pub const GOOD: u64 = 24 << 21;
    }
}

pub mod privacy {
    pub const CAMERA: u8 = 0;
    pub const NETWORK: u8 = 2;
    pub const FILES: u8 = 3;
    pub const PROTECTED: u8 = 4;
    // Modes.
    pub const ALWAYS: u8 = 0;
    pub const DENIED: u8 = 2;
    // How something ended.
    pub const ONCE: u8 = 1;
    pub const BLOCKED: u8 = 2;
}

pub mod signins {
    use crate::signins::How;

    impl How {
        pub fn ok(self) -> bool {
            !matches!(self, How::WrongPin | How::WrongFace)
        }

        pub fn text(self) -> &'static str {
            match self {
                How::Face => "Face ID",
                How::Pin => "PIN",
                How::Button => "No PIN",
                How::WrongPin => "Wrong PIN",
                How::WrongFace => "Face not recognised",
            }
        }
    }
}

pub mod ssdinstall {
    use super::*;

    /// Free blocks of the SSD.
    #[derive(Clone)]
    pub struct Room {
        pub first: u64,
        pub last: u64,
    }

    impl Room {
        pub fn blocks(&self) -> u64 {
            self.last + 1 - self.first
        }
    }

    #[derive(Clone)]
    pub enum Place {
        /// A partition of ours is there already (its size in blocks).
        Ours(u64),
        Free(Room),
        /// The largest free space is too small (blocks).
        Small(u64),
        /// No SSD, or one we leave alone, and why.
        No(String),
    }

    impl Take<'_> for Place {
        fn take(from: &mut &[u8]) -> Option<Self> {
            Some(match u8::take(from)? {
                0 => Place::Ours(Take::take(from)?),
                1 => Place::Free(Room { first: Take::take(from)?, last: Take::take(from)? }),
                2 => Place::Small(Take::take(from)?),
                _ => Place::No(Take::take(from)?),
            })
        }
    }

    #[derive(Clone)]
    pub enum Stage {
        Idle,
        /// What it is doing, and how far it is (0 to 1000).
        Working(&'static str, u32),
        Done,
        Failed(String),
        Removed,
    }

    impl Take<'_> for Stage {
        fn take(from: &mut &[u8]) -> Option<Self> {
            Some(match u8::take(from)? {
                0 => Stage::Idle,
                1 => Stage::Working(Take::take(from)?, Take::take(from)?),
                2 => Stage::Done,
                4 => Stage::Removed,
                _ => Stage::Failed(Take::take(from)?),
            })
        }
    }
}

pub mod sysupdate {
    use super::*;
    use alloc::vec::Vec;
    use crate::kernel::version::Kind;

    #[derive(Clone, Copy, PartialEq)]
    pub enum Stage {
        Idle,
        Looking,
        /// Bytes so far, of all.
        Downloading(u64, u64),
        Checking(u64, u64),
        Ready,
        Installing,
    }

    impl Take<'_> for Stage {
        fn take(from: &mut &[u8]) -> Option<Self> {
            Some(match u8::take(from)? {
                0 => Stage::Idle,
                1 => Stage::Looking,
                2 => Stage::Downloading(Take::take(from)?, Take::take(from)?),
                3 => Stage::Checking(Take::take(from)?, Take::take(from)?),
                4 => Stage::Ready,
                _ => Stage::Installing,
            })
        }
    }

    /// What the page says about a new version.
    #[derive(Clone)]
    pub struct Release {
        pub version: String,
        pub date: String,
        pub news: Vec<(Kind, String)>,
    }

    impl Take<'_> for Release {
        fn take(from: &mut &[u8]) -> Option<Self> {
            Some(Release { version: Take::take(from)?, date: Take::take(from)?, news: Take::take(from)? })
        }
    }
}

pub mod theme {
    use crate::framebuffer::Color;
    use core::sync::atomic::{AtomicU32, Ordering::Relaxed};

    static TOLD: AtomicU32 = AtomicU32::new(0x0A84FF);

    /// What LzGuiLook says: the accent colour, and whether the look is light.
    pub fn set(told: u32) {
        TOLD.store(told & 0xFF_FFFF, Relaxed);
        crate::lightlook::ON.store(told & 1 << 24 != 0, Relaxed);
    }

    /// A shade of the standard blue as the same shade of the accent colour.
    pub fn tint(c: Color) -> Color {
        if accent() == Color(0x0A, 0x84, 0xFF) { c } else { crate::lightlook::tint(c, accent()) }
    }

    pub fn accent() -> Color {
        let v = TOLD.load(Relaxed);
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

pub mod face {
    pub const TASK_PREVIEW: u8 = 1;
    pub const TASK_SETUP: u8 = 2;
    pub const TASK_CHECK: u8 = 3;
    /// The size of the picture with the oval (the infrared camera's).
    pub const OVAL_PIC: (usize, usize) = (640, 480);
}

/// The numbers of the settings on the Advanced page.
pub mod advanced {
    pub const PALMS: usize = 0;
    pub const GRIP: usize = 1;
    pub const STILL: usize = 2;
    pub const STEADY: usize = 3;
    pub const POINT: usize = 4;
    pub const READING: usize = 5;
    pub const LATE: usize = 6;
    pub const SPRINGS: usize = 7;
    pub const SMOOTH: usize = 8;
    pub const MAGNIFIER: usize = 9;
    pub const URGENT: usize = 10;
    pub const SWAP: usize = 11;
}

/// How notifications show (`SHOWS`).
pub mod notices {
    pub const OFF: u8 = 0;
    pub const SILENT: u8 = 1;
    pub const POPUP: u8 = 2;
}

/// What `CHOICE` is from here on, below a picture of `NAMES`.
pub mod wallpaper {
    pub const PLAIN: u8 = 20;
    pub const PHOTO: u8 = 40;
}

/// What the graphics chip can do (places in `USES`).
pub mod uses {
    pub const POINTER: usize = 0;
    pub const FRAMES_USE: usize = 1;
    pub const ANIMATIONS: usize = 2;
    pub const GLASS: usize = 3;
    pub const DRAG: usize = 4;
    pub const PROGRAMS: usize = 5;
    pub const PAGES: usize = 6;
}

/// Keys for text boxes: there are none here, the kernel types in Settings' search box.
pub mod input {
    pub fn type_into(_: &mut crate::field::Field, _: ()) -> bool {
        false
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
