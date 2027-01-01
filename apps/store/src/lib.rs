//! zStore's workings and window, without anything that needs Zarus OS: the same code runs in
//! the tests on a PC.
//!
//! It fetches the list of apps, the apps and the pictures of their pages, and shows them.
//! It decides nothing about them: whether a list or an app is good, the kernel says
//! (src/store.rs), and that is where it goes. Only the pictures are compared here.
//!
//! - `model`: what the kernel says there is
//! - `fetch`: what is on its way
//! - `ui`: the window
extern crate alloc;

#[path = "../../common/src/canvas.rs"]
pub mod canvas;
#[cfg(test)]
mod fake;
pub mod fetch;
#[path = "../../../src/field.rs"]
pub mod field;
#[path = "../../common/src/http.rs"]
pub mod http;
#[path = "../../editor/src/keys.rs"]
pub mod keys;
#[path = "../../common/src/look.rs"]
pub mod look;
pub mod model;
pub mod pack;
pub mod pics;
#[cfg(test)]
mod tests;
pub mod ui;

use canvas::Rect;

/// What `http` says about us.
pub const ASKS: &str = "User-Agent: zStore/1.0\r\n";

/// How a connection is doing (as in apps/player/src/lib.rs, for `http`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Link {
    Waiting,
    Open,
    /// The other side said its last; what came may still wait to be taken.
    Ended,
    Failed(String),
}

/// What the desktop does for zStore.
pub trait Host {
    /// Everything there is to show (`store::report`).
    fn apps(&mut self) -> String;
    fn list_url(&mut self) -> String;
    /// The list that came: checked and kept, or why not.
    fn offer(&mut self, list: &[u8]) -> Result<(), String>;
    /// Get ready to take an app: "address size", then for a large one a line for each file
    /// that is missing (`pack::Part`).
    fn begin(&mut self, id: &str) -> Result<String, String>;
    fn piece(&mut self, d: &[u8]) -> bool;
    /// All of it came: checked and installed, or why not.
    fn finish(&mut self) -> Result<(), String>;
    /// `throw`: the person doesn't want it any more.
    fn stop(&mut self, throw: bool);
    fn back(&mut self, id: &str) -> Result<(), String>;
    fn remove(&mut self, id: &str) -> Result<(), String>;
    /// The app whose page the desktop wants to be shown ("": none).
    fn page(&mut self) -> String;
    fn open(&mut self, id: &str);
    /// The app's icon, `side` wide: colours with how solid each is in the top byte.
    fn icon(&mut self, id: &str, side: i32) -> Option<Vec<u32>>;
    fn sha256(&mut self, d: &[u8]) -> [u8; 32];

    fn connect(&mut self, name: &str, port: u16) -> Result<u64, String>;
    fn link(&mut self, k: u64) -> Link;
    fn send(&mut self, k: u64, d: &[u8]) -> usize;
    fn receive(&mut self, k: u64, d: &mut [u8]) -> usize;
    fn hang_up(&mut self, k: u64);
    /// Seconds since 1970 (0: not known), and the time of day as the person reads it.
    fn clock(&mut self) -> u64;
    fn time_of_day(&mut self) -> String;

    fn copy(&mut self, t: &str);
    fn paste(&mut self) -> Option<String>;
    fn now(&mut self) -> u64;
    fn px(&mut self) -> &mut [u32];
    fn present(&mut self, r: Rect);
}
