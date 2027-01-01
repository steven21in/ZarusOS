//! Where input from the drivers goes. The USB and Bluetooth drivers, the network console
//! and the Wi-Fi driver hand keys, pointer reports, command lines and password questions to
//! the functions here; the shell connects itself once at boot (`connect`, in `main`, before
//! any driver runs). The drivers then don't depend on the shell, so dependencies point down
//! the layers. Calls go straight through (no queue), so timing is the same as a direct call.

use crate::clipboard::Board;
use crate::field::{self, Edit, Field, To};
use crate::hid::PointerReport;
use crate::xhci::Key;
use alloc::string::String;
use spin::{Mutex, Once};

/// The shell's entry points for input.
pub struct Sinks {
    /// A key from a physical keyboard (USB or Bluetooth).
    pub key: fn(Key),
    /// A report from a mouse or touchpad.
    pub pointer: fn(PointerReport),
    /// A whole command line, as if typed and followed by Enter (network console).
    /// Returns the line's number for `lines_done`.
    pub line: fn(&str) -> u32,
    /// How many of those lines the shell has finished.
    pub lines_done: fn() -> u32,
    /// The desktop's state as `UISTATE {json}`, for UI tests (desktop/uistate.rs).
    pub ui_state: fn() -> String,
    /// Ask the user to type a secret; the answer goes to the given function.
    pub ask_secret: fn(&str, fn(String)),
}

static SINKS: Once<Sinks> = Once::new();

/// Connect the shell. Only the first call counts.
pub fn connect(sinks: Sinks) {
    SINKS.call_once(|| sinks);
}

pub fn key(k: Key) {
    if let Some(s) = SINKS.get() {
        (s.key)(k);
    }
}

pub fn pointer(r: PointerReport) {
    if let Some(s) = SINKS.get() {
        (s.pointer)(r);
    }
}

/// Type a command line; returns its number (0 before the shell is connected).
pub fn line(text: &str) -> u32 {
    SINKS.get().map_or(0, |s| (s.line)(text))
}

/// Lines from `line` the shell has finished: line N is over once this reaches N.
pub fn lines_done() -> u32 {
    SINKS.get().map_or(0, |s| (s.lines_done)())
}

pub fn ui_state() -> String {
    SINKS.get().map_or_else(|| String::from("UISTATE {\"started\":false}"), |s| (s.ui_state)())
}

pub fn ask_secret(question: &str, then: fn(String)) {
    if let Some(s) = SINKS.get() {
        (s.ask_secret)(question, then);
    }
}

/// What `key` does in a text box besides typing a letter.
pub fn edit_of(key: Key) -> Option<Edit> {
    match key {
        Key::Backspace => Some(Edit::Remove(To::Left)),
        Key::Left => Some(Edit::Go(To::Left, false)),
        Key::Right => Some(Edit::Go(To::Right, false)),
        Key::Shortcut(mods, code) => field::edit(mods, code),
        _ => None,
    }
}

/// A key for the text box in use. False: not one for a text box (Enter, Escape, Tab...).
pub fn type_into(f: &mut Field, key: Key) -> bool {
    match (key, edit_of(key)) {
        (Key::Char(c), _) => f.insert(c),
        (_, Some(e)) => f.edit(e, &mut Board),
        _ => return false,
    }
    *TYPED.lock() = f.marked();
    true
}

/// The text box typed in last (`Field::marked`), for the UI tests.
static TYPED: Mutex<String> = Mutex::new(String::new());

/// A program's text box was typed in.
pub fn note_typed(t: &str) {
    *TYPED.lock() = String::from(t);
}

pub fn typed() -> String {
    TYPED.lock().clone()
}
