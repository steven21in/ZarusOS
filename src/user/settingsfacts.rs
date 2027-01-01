//! What Settings asks for that no other part of the kernel says by itself (`mod more` in
//! apps/settings/src/facts.rs).

use crate::framebuffer::{self, RasterHeight};
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::Ordering::Relaxed;

pub(crate) use crate::accounts::is_admin as admin;
pub(crate) use crate::desktop::latest_notes;
pub(crate) use crate::ui::{osk_mode, physical_keyboard_in_use as physical_keyboard};
pub(crate) use crate::face::{fit_now as face_fit, idle_guide as face_guide};
pub(crate) use crate::memory::paging::free_bytes as paging_free;
pub(crate) use crate::photos::{generation as photo_generation, photo};
pub(crate) use crate::time::{date, local_seconds};

pub struct System {
    pub version: &'static str,
    pub build: &'static str,
    pub build_date: &'static str,
    pub kernel: &'static str,
    pub ready_ms: u64,
    pub cpu: String,
    /// The screen has red and blue the other way round.
    pub swapped: bool,
}

pub struct Drive {
    pub name: String,
    pub detail: String,
    pub start: Result<(), &'static str>,
    pub total: u64,
    pub free: Option<u64>,
}

pub fn system() -> System {
    use crate::version;
    System {
        version: version::VERSION,
        build: version::BUILD,
        build_date: version::BUILD_DATE,
        kernel: version::KERNEL,
        ready_ms: crate::KERNEL_READY_MS.load(Relaxed),
        cpu: cpu_name(),
        swapped: crate::desktop::progwin::swapped(),
    }
}

/// "Intel(R) Pentium(R) Gold 4415Y CPU @ 1.60GHz" -> "Intel Pentium Gold 4415Y".
fn cpu_name() -> String {
    let b = crate::cpu_brand();
    let raw = b.as_str();
    let raw = raw.split(" @ ").next().unwrap_or(raw);
    let mut s = String::new();
    for w in raw.replace("(R)", "").replace("(TM)", "").split_whitespace() {
        if w == "CPU" {
            continue;
        }
        if !s.is_empty() {
            s.push(' ');
        }
        s.push_str(w);
    }
    s
}

pub fn people() -> (usize, Vec<(String, u8, bool, bool, bool)>) {
    // (Only whether there is a PIN: what is kept of it stays here.)
    let all = crate::accounts::list().into_iter().map(|a| (a.name, a.color, a.admin, a.guest, a.pin.is_some())).collect();
    (crate::accounts::current(), all)
}

pub fn tries(most: usize) -> (usize, Vec<(u8, String, String)>) {
    let all = crate::photos::attempts();
    // (Only an administrator sees them.)
    let shown = if admin() { most } else { 0 };
    (all.len(), all.iter().take(shown).map(|t| (t.how, t.what(), t.when())).collect())
}

pub fn wallpaper_now(w: usize, h: usize) -> Option<Vec<u32>> {
    let p = crate::wallpaper::now()?;
    if w == 0 || h == 0 || w > 4096 || h > 4096 {
        return None;
    }
    // (Four places of the picture for each pixel: hill edges stay smooth.)
    framebuffer::with_console(|c| {
        (0..w * h)
            .map(|k| {
                let (x, y) = (k % w * 2, k / w * 2);
                let s = [(0, 0), (1, 0), (0, 1), (1, 1)].iter().fold([0u32; 3], |s, (dx, dy)| {
                    let v = c.decode(p.raw((x + dx) * p.w / (2 * w), (y + dy) * p.h / (2 * h)));
                    [s[0] + v.0 as u32, s[1] + v.1 as u32, s[2] + v.2 as u32]
                });
                (s[0] / 4) << 16 | (s[1] / 4) << 8 | s[2] / 4
            })
            .collect()
    })
}

pub fn sizes() -> (usize, bool) {
    crate::desktop::settings::sizes()
}

pub fn processors() -> (usize, u64, u64) {
    let on = crate::smp::online();
    let sum = |f: fn(usize) -> u64| (0..on.min(crate::smp::MAX_CPUS)).map(f).sum();
    (on, sum(|c| crate::sched::STATS[c].time.load(Relaxed)), sum(|c| crate::sched::STATS[c].idle_time.load(Relaxed)))
}

/// All of it, what the kernel manages, and what of that is used.
pub fn memory() -> (u64, u64, u64) {
    let (total, managed, used) = x86_64::instructions::interrupts::without_interrupts(|| {
        let f = crate::memory::frames::FRAMES.lock();
        (f.total_ram, f.managed, f.allocated)
    });
    (total, managed, crate::memory::heap::in_use(used).min(managed))
}

pub fn programs_memory() -> u64 {
    crate::user::processes().iter().map(|p| p.mem).sum()
}

pub fn app_there(tile: usize) -> bool {
    crate::desktop::app_there(tile)
}

pub fn graphics_id() -> u32 {
    crate::pci::read32(0, 2, 0, 0)
}

pub fn power_history() -> (Vec<u32>, u32, String, Vec<(String, u64)>, u64) {
    let h = crate::power::HISTORY.lock();
    let mut used: Vec<(String, u64)> = h.by_who.iter().filter(|x| *x.1 > 0).map(|(k, v)| (k.clone(), *v)).collect();
    used.sort_by(|a, b| b.1.cmp(&a.1));
    (h.readings.iter().map(|x| x.mw).collect(), h.peak_mw, h.peak_who.clone(), used, h.total_mj.max(1))
}

pub fn drives() -> Vec<Drive> {
    let (all, ..) = crate::files::view();
    all.into_iter().map(|l| Drive { name: l.name, detail: l.detail, start: l.start.map(|_| ()), total: l.total, free: l.free }).collect()
}

pub fn letters(font: usize, text: &str, height: usize, bold: bool) -> (usize, Vec<u8>) {
    if font >= crate::theme::FONTS.len() {
        return (0, Vec::new());
    }
    let size = [RasterHeight::Size16, RasterHeight::Size24, RasterHeight::Size32].into_iter().find(|s| s.val() >= height).unwrap_or(RasterHeight::Size32);
    let (w, _, mask) = framebuffer::text_mask_in(font, text, size, bold);
    (w, mask)
}

pub fn fetch_fonts() -> bool {
    crate::theme::fetch_all();
    (0..crate::theme::FONTS.len()).all(framebuffer::has_font)
}
