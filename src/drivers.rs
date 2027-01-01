//! What starts in which order, once the processors run: first what the desktop can't do
//! without (the disk we started from, touch), then the desktop, then everything else (Wi-Fi,
//! which needs nothing of the others, beside USB, its network adapter, Bluetooth and the drives on USB).
//!
//! Every step has a thread of its own and a time after which the start goes on without it, so
//! a device that is slow, missing or broken doesn't keep the desktop away. A step that comes
//! after the desktop may even panic: see `contain`. The `drivers` command shows how it went.
//!
//! What isn't here starts when something asks for it (camera, sensors) or with the desktop
//! (the graphics chip's pointer and frames, sound).

use crate::framebuffer::colors;
use crate::{acpi, bootdev, sched, tagged, time, touch, xhci};
use alloc::format;
use alloc::string::String;
use core::sync::atomic::{AtomicU8, AtomicU32, AtomicU64, Ordering};
use spin::Mutex;

/// The steps, in the order they normally start in (from a USB stick, USB comes first).
pub const DISK: usize = 0;
pub const TOUCH: usize = 1;
pub const DESKTOP: usize = 2;
pub const WIFI: usize = 3;
pub const USB: usize = 4;
pub const NETWORK: usize = 5;
pub const BLUETOOTH: usize = 6;
pub const DRIVES: usize = 7;

/// How long the desktop waits for the disk and for touch, at most.
const DISK_MS: u64 = 8000;
const TOUCH_MS: u64 = 3000;
/// How long the drivers after the desktop wait for the one before.
const LATER_MS: u64 = 10_000;

const NOT_YET: u8 = 0;
const STARTING: u8 = 1;
const READY: u8 = 2;
const FAILED: u8 = 3;
const CRASHED: u8 = 4;

struct Step {
    name: &'static str,
    state: AtomicU8,
    began: AtomicU32,
    took: AtomicU32,
    /// The thread starting it (0: none right now).
    thread: AtomicU64,
    /// What it found, or what went wrong.
    said: Mutex<String>,
}

const fn step(name: &'static str) -> Step {
    Step { name, state: AtomicU8::new(NOT_YET), began: AtomicU32::new(0), took: AtomicU32::new(0), thread: AtomicU64::new(0), said: Mutex::new(String::new()) }
}

static STEPS: [Step; 8] = [step("Disk"), step("Touch"), step("Desktop"), step("Wi-Fi"), step("USB"), step("USB network"), step("Bluetooth"), step("USB drives")];

/// Start everything, in the background.
pub fn start(info: acpi::Info) {
    sched::spawn_named_sized("Start-up", 128 * 1024, move || in_order(info));
}

fn in_order(info: acpi::Info) {
    let ssd = bootdev::booted().0;
    if ssd {
        begin(DISK, || crate::fat::stick_volume().map(|_| String::from("the SSD")));
    }
    begin(TOUCH, move || touch::start(&info));
    // Without its own disk the desktop has no settings, so from a stick USB can't wait.
    let from_ssd = ssd && (wait(DISK, DISK_MS) || STEPS[DISK].state.load(Ordering::SeqCst) == STARTING);
    if !from_ssd {
        begin_usb();
        wait(USB, DISK_MS);
        begin(DRIVES, xhci::start_storage);
        wait(DRIVES, DISK_MS);
        begin(DISK, || {
            crate::growstick::run();
            crate::fat::stick_volume().map(|_| String::from("the USB stick"))
        });
        wait(DISK, DISK_MS);
    }
    wait(TOUCH, TOUCH_MS);

    run_here(DESKTOP, || {
        crate::ui::start();
        Ok(String::from("started; its first screen follows"))
    });
    // Housekeeping: free the stacks of threads that have exited.
    sched::spawn_named("Housekeeping", || loop {
        sched::reap();
        sched::sleep_ms(1000);
    });
    #[cfg(feature = "ui-demo")]
    sched::spawn_named("Start-up demo", crate::ui::demo);
    #[cfg(feature = "net-demo")]
    sched::spawn_named("Network demo", crate::desktop::net_demo);

    // Its chip isn't on USB, which can take seconds with a hub. (Its driver starts by itself
    // once a saved network is found: `run_here` there.)
    crate::wifi::autostart();
    if from_ssd {
        begin_usb();
    }
    wait(USB, LATER_MS);
    begin(NETWORK, xhci::start_network);
    wait(NETWORK, LATER_MS);
    begin(BLUETOOTH, xhci::start_bluetooth);
    wait(BLUETOOTH, LATER_MS);
    if from_ssd {
        // Last: nothing waits for a drive we didn't start from.
        begin(DRIVES, xhci::start_storage);
        wait(DRIVES, LATER_MS); // (only says so if it takes long)
    }
}

fn begin_usb() {
    begin(USB, xhci::start);
}

/// Start step `k` on a thread of its own.
fn begin(k: usize, f: impl FnOnce() -> Result<String, String> + Send + 'static) {
    let s = &STEPS[k];
    s.state.store(STARTING, Ordering::SeqCst);
    s.began.store(time::uptime_ms() as u32, Ordering::Relaxed);
    sched::spawn_named_sized(s.name, 128 * 1024, move || {
        run_here(k, f);
    });
}

/// Do step `k` on this thread, and keep how it went.
pub fn run_here(k: usize, f: impl FnOnce() -> Result<String, String>) {
    let s = &STEPS[k];
    let t0 = time::uptime_ms();
    s.began.store(t0 as u32, Ordering::Relaxed);
    s.state.store(STARTING, Ordering::SeqCst);
    s.thread.store(sched::current_id(), Ordering::SeqCst);
    test_fault(s.name);
    let r = f();
    s.thread.store(0, Ordering::SeqCst);
    let took = time::uptime_ms() - t0;
    s.took.store(took as u32, Ordering::Relaxed);
    let (state, text) = match r {
        Ok(t) => (READY, t),
        Err(t) => (FAILED, t),
    };
    if state == READY {
        tagged!(colors::OK, "  [ ok ] ", "{:<11} {text} ({took} ms, at {} ms)", s.name, t0 + took);
    } else {
        tagged!(colors::WARN, "  [warn] ", "{:<11} {text} ({took} ms, at {} ms)", s.name, t0 + took);
    }
    *s.said.lock() = text;
    s.state.store(state, Ordering::SeqCst);
}

/// What step `k` found, or what went wrong.
pub fn said(k: usize) -> String {
    STEPS[k].said.lock().clone()
}

/// Wait until step `k` is over, `limit` ms at most. True: it is ready.
fn wait(k: usize, limit: u64) -> bool {
    let s = &STEPS[k];
    let until = time::uptime_ms() + limit;
    loop {
        match s.state.load(Ordering::SeqCst) {
            STARTING if time::uptime_ms() < until => sched::sleep_ms(5),
            STARTING => {
                tagged!(colors::WARN, "  [warn] ", "{:<11} still starting after {limit} ms: going on without it", s.name);
                return false;
            }
            state => return state == READY,
        }
    }
}

/// A kernel panic, on the thread that panicked: can the rest of the system go on? Only when
/// it was a step that comes after the desktop, and nothing the others need is stuck with it.
/// Then that thread is parked for good (this doesn't return) and its device stays off.
/// Faults of the processor (a bad address) still stop everything.
pub fn contain(info: &core::panic::PanicInfo) {
    // Interrupts off: it may hold the lock of the screen, the scheduler or the memory.
    if !x86_64::instructions::interrupts::are_enabled() || crate::memory::heap::in_progress_here() {
        return;
    }
    // A new version must not pass its trial like this: the old one comes back instead.
    if crate::safeupdate::on_trial() {
        return;
    }
    let me = sched::current_id();
    let Some(k) = (DESKTOP + 1..STEPS.len()).find(|&k| STEPS[k].thread.load(Ordering::SeqCst) == me) else { return };
    // USB goes with it if it held that; not when our own disk is there.
    if xhci::held_by(me) || crate::usbstorage::held_by(me) {
        if !bootdev::booted().0 {
            return;
        }
        xhci::give_up();
    }
    let s = &STEPS[k];
    s.thread.store(0, Ordering::SeqCst);
    s.took.store((time::uptime_ms() as u32).wrapping_sub(s.began.load(Ordering::Relaxed)), Ordering::Relaxed);
    let text = format!("{info}").replace('\n', " ");
    tagged!(colors::WARN, "  [warn] ", "{:<11} crashed while starting and stays off: {text}", s.name);
    *s.said.lock() = text;
    s.state.store(CRASHED, Ordering::SeqCst);
    sched::spawn(move || {
        sched::sleep_ms(3000);
        crate::desktop::notify(None, "Zarus OS", &format!("{} couldn't start and stays off until the next restart. Everything else works.", STEPS[k].name));
    });
    loop {
        sched::sleep_ms(3_600_000);
    }
}

/// `drivers`: how the start went.
pub fn info() {
    crate::println!("In starting order (ms since power-on of Zarus OS):");
    for s in &STEPS {
        let (began, took) = (s.began.load(Ordering::Relaxed), s.took.load(Ordering::Relaxed));
        let said = s.said.lock().clone();
        match s.state.load(Ordering::SeqCst) {
            NOT_YET => crate::println!("  {:<12} not started", s.name),
            STARTING => crate::println!("  {:<12} starting since {began}", s.name),
            state => {
                let word = ["ready", "failed", "crashed"][(state - READY) as usize];
                crate::println!("  {:<12} {word:<8} {began:>6} + {took:<5} {said}", s.name);
            }
        }
    }
}

/// A line `driver-test=Bluetooth crash` (or `slow`, `crash-usb`: while it holds the USB lock)
/// in PREFS.TXT makes that step go wrong, to test the above.
fn test_fault(name: &str) {
    let prefs = String::from_utf8_lossy(crate::sysfiles::prefs());
    let Some(kind) = prefs.lines().find_map(|l| l.trim().strip_prefix("driver-test=")?.strip_prefix(name)) else { return };
    match kind.trim() {
        "slow" => sched::sleep_ms(20_000),
        "crash" => panic!("broken on purpose ({name})"),
        "crash-usb" => {
            xhci::with_usb(|_| panic!("broken on purpose with the USB lock ({name})"));
        }
        _ => {}
    }
}
