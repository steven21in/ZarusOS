//! Settings > Display & Brightness > Graphics: one switch for each thing the graphics
//! chip does, so any of them can go back to the processor. Kept in PREFS.TXT
//! (`graphics-off`, one bit per use switched off), so a new use starts out on; the few
//! that start out off are kept the other way round (`graphics-on`).

use super::*;
use core::sync::atomic::{AtomicU8, AtomicU64};

/// The uses, in the order of their bits: name and what it does.
pub const USES: [(&str, &str); 7] = [
    ("Pointer", "The display draws the pointer on its own plane, so it never waits for a redraw."),
    ("Tear-free screen", "Finished pictures go on screen at the display's refresh. The switches below need it."),
    ("Window animations", "Opening, closing and minimising windows are scaled and faded by the chip."),
    ("Menu glass", "The frosted glass behind menus and the dock folders is blurred by the chip."),
    ("Window dragging", "A window being dragged moves on its own layer, without redrawing what is under it."),
    ("App and browser pictures", "Pictures of apps, the browser and Video are copied to the screen by the chip."),
    ("Web pages", "The chip draws Daybreak's pages, not only copies them. On trial, so it starts off; it applies when Daybreak opens."),
];
pub const POINTER: usize = 0;
pub const FRAMES_USE: usize = 1;
pub const ANIMATIONS: usize = 2;
pub const GLASS: usize = 3;
pub const DRAG: usize = 4;
pub const PROGRAMS: usize = 5;
/// Pages are drawn by Chromium's drawing process with the 3D driver (apps/engine).
pub const PAGES: usize = 6;

/// The uses that start switched off, and which of them were switched on (PREFS.TXT
/// `graphics-on`): the 3D driver can still stop the Surface (2026-12-30).
const START_OFF: u8 = 1 << PAGES;
pub static ON: AtomicU8 = AtomicU8::new(0);

/// One bit per use switched off (prefs.rs keeps it).
pub static OFF: AtomicU8 = AtomicU8::new(0);
/// The highest value + 1, for prefs.rs.
pub const OFF_VALUES: u8 = 1 << USES.len();

pub fn wanted(k: usize) -> bool {
    let bit = 1u8 << k;
    if START_OFF & bit != 0 { ON.load(Ordering::Relaxed) & bit != 0 } else { OFF.load(Ordering::Relaxed) & bit == 0 }
}

/// Daybreak's drawing process, once it has opened the 3D driver's device.
static PAGES_PID: AtomicU64 = AtomicU64::new(0);

/// The calling program is Daybreak's drawing process and opened the device.
pub fn pages_start() {
    let pid = crate::user::current_pid();
    if PAGES_PID.swap(pid, Ordering::Relaxed) != pid {
        crate::println!("[engine] pages are drawn by the graphics chip (drawing process {pid})");
    }
}

/// Should Daybreak's pages be drawn by the chip, and can they be?
pub fn pages_wanted() -> bool {
    wanted(PAGES) && MMIO.load(Ordering::Relaxed) != 0 && crate::nt::files::has_vulkan()
}

/// Is use `k` really done by the chip now? (Wanted, and what it needs works.)
pub fn active(k: usize) -> bool {
    if MMIO.load(Ordering::Relaxed) == 0 {
        return false;
    }
    let frames = frames_gpu();
    match k {
        POINTER => cursor_shown(),
        FRAMES_USE => frames,
        ANIMATIONS => frames && compose_ok() && crate::desktop::FLY_GPU.load(Ordering::Relaxed),
        GLASS => frost_ok() && crate::desktop::FROST_GPU.load(Ordering::Relaxed),
        DRAG => frames && crate::desktop::DRAG_LAYERS.load(Ordering::Relaxed),
        PROGRAMS => progpic::usable(),
        PAGES => drm::used_by(PAGES_PID.load(Ordering::Relaxed)),
        _ => false,
    }
}

/// What a use's line says now.
pub fn state(k: usize) -> &'static str {
    if MMIO.load(Ordering::Relaxed) == 0 {
        return "No chip";
    }
    if active(k) {
        "On chip"
    } else if !wanted(k) {
        "Processor"
    } else if k == PAGES {
        if crate::user::web::engine_runs() { "Processor" } else { "Daybreak is closed" }
    } else if k > FRAMES_USE && k != GLASS && !wanted(FRAMES_USE) {
        "Needs tear-free"
    } else {
        "Not ready"
    }
}

/// The plain switches, from the saved bits (prefs.rs calls this once it has read them).
pub fn apply_flags() {
    crate::desktop::FLY_GPU.store(wanted(ANIMATIONS), Ordering::Relaxed);
    crate::desktop::FROST_GPU.store(wanted(GLASS), Ordering::Relaxed);
    crate::desktop::DRAG_LAYERS.store(wanted(DRAG), Ordering::Relaxed);
    progpic::ON.store(wanted(PROGRAMS), Ordering::Relaxed);
}

/// Switch use `k` on or off, keep it, and make it so. Pointer and screen changes run on
/// a thread of their own (they take the console).
pub fn set(k: usize, on: bool) {
    if k >= USES.len() {
        return;
    }
    let bit = 1u8 << k;
    let (kept, set) = if START_OFF & bit != 0 { (&ON, on) } else { (&OFF, !on) };
    if set {
        kept.fetch_or(bit, Ordering::Relaxed);
    } else {
        kept.fetch_and(!bit, Ordering::Relaxed);
    }
    crate::prefs::save();
    apply_flags();
    match k {
        POINTER => {
            let _ = crate::sched::spawn(move || {
                let r = cursor(if on { "on" } else { "off" });
                crate::serial_log!("graphics: {r}");
            });
        }
        FRAMES_USE => {
            let _ = crate::sched::spawn(move || {
                let r = if on { frames_start_now() } else { frames("off") };
                crate::serial_log!("graphics: {r}");
            });
        }
        _ => {}
    }
    crate::serial_log!("graphics: {} {}", USES[k].0, if on { "on the chip" } else { "on the processor" });
}

/// The tear-free screen switched on from Settings: as at start-up, with the checks that
/// haven't run yet.
fn frames_start_now() -> String {
    if !tested() {
        return frames_at_start();
    }
    let r = frames("on");
    if !r.starts_with("frames: on") {
        return r;
    }
    let c = if compose_ok() { String::from("compose: ready") } else { compose_setup() };
    let f = if frost_ok() { String::from("frost: ready") } else { frost_setup() };
    format!("{r}; {c}; {f}; {}", progpic::check())
}

/// `gpu uses`: each use and where it runs.
pub fn report() -> String {
    let mut t = String::from("graphics chip uses (Settings > Display & Brightness > Graphics):");
    for (k, (n, _)) in USES.iter().enumerate() {
        t += &format!("\n  {n}: {}{}", state(k), if wanted(k) { "" } else { " (switched off)" });
    }
    t
}
