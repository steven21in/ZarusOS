//! Power button and sleep.
//!
//! On the Surface Go the power button is wired to the chipset's PWRBTN# pin (GPD3 on
//! Sunrise Point-LP). Its input state can be read from the pad's config register, so a
//! thread polls it: a short press puts the machine to sleep, the next one wakes it.
//!
//! "Sleep" here is done by the OS: the screen goes black and its backlight off, input
//! is ignored, and idle processors halt. The firmware's S3 suspend isn't used (the
//! Surface Go is a Modern Standby machine and its firmware sleep needs AML we don't run).

use alloc::string::String;
use alloc::vec::Vec;
use core::arch::x86_64::__cpuid;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use x86_64::registers::model_specific::Msr;

/// The last power messages with their time, kept for `power log` (the network log
/// shows only what is printed while someone listens).
static LOG: spin::Mutex<Vec<String>> = spin::Mutex::new(Vec::new());

macro_rules! plog {
    ($($arg:tt)*) => {{
        let line = alloc::format!($($arg)*);
        {
            let mut l = LOG.lock();
            if l.len() >= 60 {
                l.remove(0);
            }
            l.push(alloc::format!("{} {}", crate::time::uptime_ms(), line));
        }
        crate::println!("{}", line);
    }};
}

/// `power log`: the last power messages (uptime ms first).
pub fn log_text() -> String {
    LOG.lock().join("\n")
}

/// GPD community (sideband port 0xAD), pad 3 = PWRBTN#. DW0 bit 1 = input (1 = released).
const PWRBTN_DW0: u64 = 0xFD00_0000 + (0xAD << 16) + 0x400 + 3 * 8;

/// Intel GPU (gen9) south display backlight PWM registers.
const BLC_PWM_PCH_CTL1: u64 = 0xC8250;
const BLC_PWM_PCH_CTL2: u64 = 0xC8254;
const BLC_PWM_CPU_CTL: u64 = 0x48254;

/// Graphics (GT) power saving registers, gen9.
const GEN6_RC_CONTROL: u64 = 0xA090;
const GEN6_RC6_WAKE_RATE_LIMIT: u64 = 0xA09C;
const GEN6_RC_EVALUATION_INTERVAL: u64 = 0xA0A8;
const GEN6_RC_IDLE_HYSTERESIS: u64 = 0xA0AC;
const GEN6_RC_SLEEP: u64 = 0xA0B0;
const GEN6_RC6_THRESHOLD: u64 = 0xA0B8;
const GEN9_MEDIA_PG_IDLE_HYSTERESIS: u64 = 0xA0C4;
const GEN9_RENDER_PG_IDLE_HYSTERESIS: u64 = 0xA0C8;
const GEN9_PG_ENABLE: u64 = 0xA210;
const GUC_MAX_IDLE_COUNT: u64 = 0xC3E4;
const GEN6_GT_GFX_RC6: u64 = 0x138108;
/// Render, blitter, video, video-enhance engine register bases (RING_MAX_IDLE at +0x54).
const ENGINE_BASES: [u64; 4] = [0x2000, 0x22000, 0x12000, 0x1A000];

static ASLEEP: AtomicBool = AtomicBool::new(false);

/// GPU register base (0 = none) and the backlight setting saved while asleep.
static GPU_MMIO: AtomicU64 = AtomicU64::new(0);
static SAVED_PWM: AtomicU64 = AtomicU64::new(0);
/// Display planes we switched off for sleep: bit n = pipe n's primary plane.
static PLANES_OFF: AtomicU32 = AtomicU32::new(0);
/// Readings taken while asleep (summed), shown on wake so a test without the
/// network cable can still be read off the screen.
static SLEEP_WATTS_MILLI: AtomicU64 = AtomicU64::new(0);
static SLEEP_READINGS: AtomicU64 = AtomicU64::new(0);
/// Test switch (`power usb stop|keep`): halt the USB controllers while asleep.
pub static STOP_USB_IN_SLEEP: AtomicBool = AtomicBool::new(false);
static USB_STOPPED: AtomicBool = AtomicBool::new(false);
static LAST_SLEEP_READING: spin::Mutex<String> = spin::Mutex::new(String::new());
/// `power pipe 0|1|2|3`: how much of the eDP display pipe sleep switches off.
/// 0 = nothing (planes only), 1 = transcoder + pipe, 2 = also the DDI function,
/// 3 = transcoder + pipe and display power well 2 (0.93 W asleep, but since 2026-12-10
/// the panel stays dark after wake: the eDP link isn't trained again). Default 0: the
/// screen comes back every time (verified on the Surface), about 1.27 W asleep.
static SLEEP_PIPE: AtomicU32 = AtomicU32::new(0);
/// Saved (TRANS_CONF, TRANS_DDI_FUNC_CTL) of the eDP transcoder while it is off; 0 = not off.
static PIPE_SAVED: AtomicU64 = AtomicU64::new(0);

/// `power usb stop|keep`.
pub fn set_usb_in_sleep(stop: bool) -> String {
    STOP_USB_IN_SLEEP.store(stop, Ordering::Relaxed);
    String::from(if stop {
        "USB will be suspended while asleep (network console and Bluetooth pause; results show on wake)"
    } else {
        "USB keeps running while asleep"
    })
}

/// Gen9 primary plane control / surface address, pipes A, B, C.
const PLANE_CTL: [u64; 3] = [0x70180, 0x71180, 0x72180];
const PLANE_SURF: [u64; 3] = [0x7019C, 0x7119C, 0x7219C];

/// Stop the display engine reading the (black) picture from memory while asleep:
/// that memory traffic keeps the processor package out of its deeper sleep states.
/// Writing the surface address register makes a plane change take effect.
fn display_planes(on: bool) {
    for pipe in 0..3 {
        let (Some(ctl), Some(surf)) = (gpu_reg(PLANE_CTL[pipe]), gpu_reg(PLANE_SURF[pipe])) else { return };
        // SAFETY: GPU display registers of the primary plane of this pipe.
        unsafe {
            let v = ctl.read_volatile();
            if v == u32::MAX {
                continue;
            }
            if on {
                if PLANES_OFF.load(Ordering::Relaxed) & (1 << pipe) != 0 {
                    // DC5 may have wiped the plane's registers: put them all back
                    // (stride, position, size, offset, control), then the surface
                    // address last, which makes the hardware take the new values.
                    let saved = PLANE_SAVED.lock()[pipe];
                    for (k, off) in PLANE_REGS.iter().enumerate() {
                        if let Some(r) = gpu_reg(PLANE_CTL[pipe] + off) {
                            r.write_volatile(saved[k]);
                        }
                    }
                    ctl.write_volatile(saved[0] | 1 << 31);
                    surf.write_volatile(saved[PLANE_REGS.len()]);
                    plog!("power: plane {pipe} restored (surface {:#x}, now {:#x})", saved[PLANE_REGS.len()], surf.read_volatile());
                }
            } else if v & (1 << 31) != 0 {
                let mut saved = [0u32; 7];
                for (k, off) in PLANE_REGS.iter().enumerate() {
                    if let Some(r) = gpu_reg(PLANE_CTL[pipe] + off) {
                        saved[k] = r.read_volatile();
                    }
                }
                saved[PLANE_REGS.len()] = surf.read_volatile();
                PLANE_SAVED.lock()[pipe] = saved;
                PLANES_OFF.fetch_or(1 << pipe, Ordering::Relaxed);
                ctl.write_volatile(v & !(1 << 31));
                surf.write_volatile(saved[PLANE_REGS.len()]);
            }
        }
    }
    if on {
        PLANES_OFF.store(0, Ordering::Relaxed);
    }
}

/// Primary plane registers (offsets from PLANE_CTL) kept over sleep: control,
/// stride, position, size, offset, colour key... then the surface address (saved apart).
const PLANE_REGS: [u64; 6] = [0x0, 0x8, 0xC, 0x10, 0x24, 0x4];
static PLANE_SAVED: spin::Mutex<[[u32; 7]; 3]> = spin::Mutex::new([[0; 7]; 3]);

/// Gen9 eDP transcoder and the registers around it.
const TRANS_DDI_FUNC_CTL_EDP: u64 = 0x6F400;
const TRANS_CONF_EDP: u64 = 0x7F008;
const DISPLAY_REGS: [(u64, &str); 30] = [
    (0x45008, "DBUF_CTL"), (0x6001C, "PIPESRC_A"), (0x7027C, "PLANE_BUF_CFG_1_A"), (0x70040, "PIPE_FRMCOUNT_A"),
    (0x701AC, "PLANE_SURFLIVE_1_A"), (0x70188, "PLANE_STRIDE_1_A"), (0x70190, "PLANE_SIZE_1_A"),
    (0x70180, "PLANE_CTL_1_A"), (0x7019C, "PLANE_SURF_1_A"), (0xC8254, "BLC_PWM_PCH_CTL2"),
    (0x6F400, "TRANS_DDI_FUNC_CTL_EDP"), (0x7F008, "TRANS_CONF_EDP"),
    (0x60400, "TRANS_DDI_FUNC_CTL_A"), (0x70008, "PIPECONF_A"), (0x71008, "PIPECONF_B"), (0x72008, "PIPECONF_C"),
    (0x64000, "DDI_BUF_CTL_A"), (0x64040, "DP_TP_CTL_A"), (0xC7200, "PP_STATUS"), (0xC7204, "PP_CONTROL"),
    (0x6C058, "DPLL_CTRL1"), (0x6C05C, "DPLL_CTRL2"), (0x46010, "LCPLL1_CTL"), (0x46000, "CDCLK_CTL"),
    (0x45404, "PWR_WELL_CTL2"), (0x70240, "PLANE_WM_1_A"), (0x45504, "DC_STATE_EN"),
    (0x45400, "PWR_WELL_CTL1"), (0x8002C, "DC5_DC6_COUNT"), (0x80030, "DC3_DC5_COUNT"),
];
/// Power well control: BIOS and driver request registers. Bit 31 = power well 2 request,
/// bit 30 = its state. Well 2 feeds pipes B/C and the VGA/audio logic; the eDP pipe
/// (transcoder EDP on pipe A) runs on well 1, so well 2 can go off while asleep.
const PWR_WELL_CTL1: u64 = 0x45400;
const PWR_WELL_CTL2: u64 = 0x45404;
/// Which of PWR_WELL_CTL1/2 had the well 2 request set before sleep (bit 0/1).
static PW2_SAVED: AtomicU32 = AtomicU32::new(0);

/// `power display`: the display engine registers that matter for power.
pub fn display_info() -> String {
    if gpu_reg(0).is_none() {
        return String::from("no Intel display controller");
    }
    let mut s = String::from("display:");
    for (off, name) in DISPLAY_REGS {
        // SAFETY: GPU display registers, read only.
        let v = unsafe { gpu_reg(off).unwrap().read_volatile() };
        s += &alloc::format!(" {name} {v:#010x}");
    }
    // Watermarks of pipe A's planes (level 0..7 of plane 1 and the cursor).
    s += "\nplane 1 A wm:";
    for l in 0..8u64 {
        s += &alloc::format!(" {:#x}", unsafe { gpu_reg(0x70240 + 4 * l).unwrap().read_volatile() });
    }
    s += "\ncursor A wm:";
    for l in 0..8u64 {
        s += &alloc::format!(" {:#x}", unsafe { gpu_reg(0x70140 + 4 * l).unwrap().read_volatile() });
    }
    s
}

/// `power pipe 0|1|2|3`.
pub fn set_sleep_pipe(level: u32) -> String {
    SLEEP_PIPE.store(level.min(3), Ordering::Relaxed);
    String::from(match level {
        0 => "sleep keeps the display pipe running (planes off only)",
        1 => "sleep will also switch off the eDP transcoder and pipe (test: screen may need a reboot)",
        2 => "sleep will also switch off the eDP transcoder, pipe and DDI function (test: screen may need a reboot)",
        _ => "sleep will switch off the eDP transcoder and pipe, and release display power well 2 (test: screen may need a reboot)",
    })
}

/// Switch the eDP transcoder (and with level 2 its DDI function) off for sleep, or back on.
fn display_pipe(on: bool) {
    let (Some(conf), Some(func)) = (gpu_reg(TRANS_CONF_EDP), gpu_reg(TRANS_DDI_FUNC_CTL_EDP)) else { return };
    // SAFETY: GPU display registers. Only the enable bits are changed, and the saved values
    // are written back on wake.
    unsafe {
        if on {
            let saved = PIPE_SAVED.swap(0, Ordering::Relaxed);
            if saved == 0 {
                return;
            }
            let (c, f) = (saved as u32, (saved >> 32) as u32);
            power_well2(true);
            func.write_volatile(f);
            conf.write_volatile(c);
            let ok = wait_bit(conf, 1 << 30, true, 100);
            plog!("power: eDP transcoder back on (state {}, conf {:#x}, ddi {:#x})", if ok { "running" } else { "NOT running" }, conf.read_volatile(), func.read_volatile());
            return;
        }
        let level = SLEEP_PIPE.load(Ordering::Relaxed);
        let (c, f) = (conf.read_volatile(), func.read_volatile());
        if level == 0 || c == u32::MAX || c & (1 << 31) == 0 || f & (1 << 31) == 0 {
            return;
        }
        PIPE_SAVED.store(c as u64 | (f as u64) << 32, Ordering::Relaxed);
        conf.write_volatile(c & !(1 << 31));
        let off = wait_bit(conf, 1 << 30, false, 100);
        if level == 2 {
            func.write_volatile(f & !(1 << 31));
        }
        if level >= 3 {
            power_well2(false);
        }
        plog!("power: eDP transcoder off ({}), conf {:#x}, ddi {:#x}", if off { "stopped" } else { "still running" }, conf.read_volatile(), func.read_volatile());
    }
}

/// The display data buffer the planes read through. Leaving DC5 can leave it powered
/// down (i915 checks it on DC exit); with it off the planes show nothing.
const DBUF_CTL: u64 = 0x45008;
fn dbuf_on() {
    let Some(r) = gpu_reg(DBUF_CTL) else { return };
    // SAFETY: display buffer power control: request bit 31, state bit 30.
    unsafe {
        let v = r.read_volatile();
        if v == u32::MAX || v & (1 << 30) != 0 {
            plog!("power: wake: display buffer on ({v:#x})");
            return;
        }
        r.write_volatile(v | 1 << 31);
        let ok = wait_bit(r, 1 << 30, true, 10);
        plog!("power: wake: display buffer was OFF ({v:#x}), switched on: {} ({:#x})", if ok { "ok" } else { "FAILED" }, r.read_volatile());
    }
}

/// Short display state for the log, before sleep and after wake.
fn display_brief(when: &str) {
    let rd = |o: u64| gpu_reg(o).map_or(0, |r| unsafe { r.read_volatile() });
    let f0 = rd(0x70040);
    crate::time::busy_wait_us(40_000);
    let f1 = rd(0x70040);
    plog!(
        "power: display {when}: dbuf {:#x} pipesrc {:#x} bufcfg {:#x} surflive {:#x} plane {:#x} trans {:#x} pp {:#x} frames +{} in 40 ms",
        rd(DBUF_CTL), rd(0x6001C), rd(0x7027C), rd(0x701AC), rd(0x70180), rd(TRANS_CONF_EDP), rd(0xC7200), f1.wrapping_sub(f0)
    );
}

/// Release display power well 2 (both request bits), or restore the requests saved.
fn power_well2(on: bool) {
    let (Some(c1), Some(c2)) = (gpu_reg(PWR_WELL_CTL1), gpu_reg(PWR_WELL_CTL2)) else { return };
    // SAFETY: display power well registers; only the well 2 request bit changes.
    unsafe {
        if on {
            let saved = PW2_SAVED.swap(0, Ordering::Relaxed);
            if saved == 0 {
                return;
            }
            if saved & 1 != 0 {
                c1.write_volatile(c1.read_volatile() | 1 << 31);
            }
            if saved & 2 != 0 {
                c2.write_volatile(c2.read_volatile() | 1 << 31);
            }
            let ok = wait_bit(c2, 1 << 30, true, 20);
            plog!("power: display power well 2 back on ({}, ctl1 {:#x} ctl2 {:#x})", if ok { "ok" } else { "NOT on" }, c1.read_volatile(), c2.read_volatile());
            return;
        }
        let (v1, v2) = (c1.read_volatile(), c2.read_volatile());
        let saved = (v1 >> 31 & 1) | (v2 >> 31 & 1) << 1;
        PW2_SAVED.store(saved, Ordering::Relaxed);
        if saved & 1 != 0 {
            c1.write_volatile(v1 & !(1 << 31));
        }
        if saved & 2 != 0 {
            c2.write_volatile(v2 & !(1 << 31));
        }
        let off = wait_bit(c2, 1 << 30, false, 20);
        plog!("power: display power well 2 released (requests {saved:#x}; {}, ctl1 {:#x} ctl2 {:#x})", if off { "off" } else { "still on" }, c1.read_volatile(), c2.read_volatile());
    }
}

/// Wait up to `ms` for `mask` in `reg` to be set (or clear).
unsafe fn wait_bit(reg: *mut u32, mask: u32, set: bool, ms: u64) -> bool {
    for _ in 0..ms * 10 {
        // SAFETY: caller passes a mapped register.
        if (unsafe { reg.read_volatile() } & mask != 0) == set {
            return true;
        }
        crate::time::busy_wait_us(100);
    }
    false
}

pub fn asleep() -> bool {
    ASLEEP.load(Ordering::Relaxed)
}

fn button_down() -> bool {
    // SAFETY: PCH sideband register below 4 GiB (identity mapped); read only.
    let dw0 = unsafe { (PWRBTN_DW0 as *const u32).read_volatile() };
    dw0 != u32::MAX && dw0 & 2 == 0
}

fn gpu_reg(off: u64) -> Option<*mut u32> {
    match GPU_MMIO.load(Ordering::Relaxed) {
        0 => None,
        base => Some((base + off) as *mut u32),
    }
}

fn find_gpu() {
    let Some(gpu) = crate::pci::scan().into_iter().find(|d| d.vendor == 0x8086 && d.class == 0x03 && d.bus == 0) else {
        plog!("power: no Intel display controller, backlight stays on in sleep");
        return;
    };
    if let Some(bar) = gpu.bar(0) {
        GPU_MMIO.store(bar, Ordering::Relaxed);
        let (c1, c2, cpu) = ((bar + BLC_PWM_PCH_CTL1) as *const u32, (bar + BLC_PWM_PCH_CTL2) as *const u32, (bar + BLC_PWM_CPU_CTL) as *const u32);
        // SAFETY: GPU registers, mapped by bar().
        let (c1, c2, cpu) = unsafe { (c1.read_volatile(), c2.read_volatile(), cpu.read_volatile()) };
        plog!("power: backlight PWM: PCH ctl1 {c1:#010x} ctl2 {c2:#010x}, CPU ctl {cpu:#010x}");
        enable_gpu_rc6();
        plog!("power: {}", load_dmc());
    }
}

/// Let the graphics core power itself down when idle (RC6 + render/media power gating),
/// the way Linux's i915 driver does on Skylake/Kaby Lake. Without a graphics driver the
/// GT stays powered up, and that keeps the whole processor package out of its deeper
/// sleep states. We don't use the GT (the screen is the display engine's job), so it
/// can stay asleep for good.
fn enable_gpu_rc6() {
    let w = |off: u64, v: u32| {
        if let Some(r) = gpu_reg(off) {
            // SAFETY: GT power management registers, values as in i915's gen9 RC6 setup.
            unsafe { r.write_volatile(v) }
        }
    };
    // SAFETY: as above, read only.
    let before = gpu_reg(GEN6_RC_CONTROL).map_or(0, |r| unsafe { r.read_volatile() });
    w(GEN6_RC_CONTROL, 0);
    w(GEN6_RC6_WAKE_RATE_LIMIT, 54 << 16); // i915 gen9 (85 in the low half is Gen11's)
    w(GEN6_RC_EVALUATION_INTERVAL, 125_000);
    w(GEN6_RC_IDLE_HYSTERESIS, 25);
    for base in ENGINE_BASES {
        w(base + 0x54, 10);
    }
    w(GUC_MAX_IDLE_COUNT, 0xA);
    w(GEN6_RC_SLEEP, 0);
    w(GEN9_MEDIA_PG_IDLE_HYSTERESIS, 250);
    w(GEN9_RENDER_PG_IDLE_HYSTERESIS, 250);
    w(GEN6_RC6_THRESHOLD, 37_500);
    // HW control | EI mode 1 | RC6 enable.
    w(GEN6_RC_CONTROL, 1 << 31 | 1 << 27 | 1 << 18);
    w(GEN9_PG_ENABLE, 0b11);
    plog!("power: graphics RC6 enabled (RC control was {before:#010x})");
}

/// Display microcontroller (DMC) firmware from linux-firmware (i915/kbl_dmc_ver1_04.bin).
/// The display engine needs it to save its state and power down (display C-states);
/// without it, the processor package can't go below its C2 sleep state.
static DMC_FW: &[u8] = include_bytes!("../firmware/i915/kbl_dmc_ver1_04.bin");
static DMC_LOADED: AtomicBool = AtomicBool::new(false);
/// Display C-state to allow while asleep (`power dc 0|5|6`), used only once the display
/// firmware is loaded. DC5 with the eDP pipe off measured 0.94 W asleep (1.22 W without);
/// DC6 was never entered and gained nothing.
static SLEEP_DC: AtomicU32 = AtomicU32::new(5);
const DC_STATE_EN: u64 = 0x45504;
const DC_STATE_DEBUG: u64 = 0x45520;

fn le32(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

/// Load the DMC firmware into the display engine (as i915's intel_dmc does for gen9).
fn load_dmc() -> String {
    let f = DMC_FW;
    let css_len = le32(f, 4) as usize * 4;
    if le32(f, 0) != 9 || css_len + 16 > f.len() {
        return String::from("DMC firmware: bad file");
    }
    let pkg_len = f[css_len] as usize * 4;
    let entries = le32(f, css_len + 12) as usize;
    // Kaby Lake package: one entry for every stepping ("*").
    let Some(off) = (0..entries).map(|i| css_len + 16 + i * 12).find(|&e| f[e + 2] == b'*' || f[e + 2] == b'C').map(|e| le32(f, e + 4) as usize) else {
        return String::from("DMC firmware: no entry for this chip");
    };
    let h = css_len + pkg_len + off * 4;
    if le32(f, h) != 0x4040_3E3E || f[h + 5] != 1 {
        return String::from("DMC firmware: bad header");
    }
    let hlen = f[h + 4] as usize;
    let fw_dwords = le32(f, h + 12) as usize;
    let mmio_count = (le32(f, h + 20) as usize).min(8);
    let payload = h + hlen;
    if payload + fw_dwords * 4 > f.len() {
        return String::from("DMC firmware: truncated");
    }
    let (Some(_), Some(base)) = (gpu_reg(0), Some(GPU_MMIO.load(Ordering::Relaxed))) else {
        return String::from("DMC firmware: no GPU");
    };
    // SAFETY: GPU MMIO, mapped by bar(): DMC program memory at 0x80000 and the MMIO
    // writes the firmware header lists (all inside the display engine's DMC range).
    unsafe {
        for i in 0..fw_dwords {
            ((base + 0x80000 + i as u64 * 4) as *mut u32).write_volatile(le32(f, payload + i * 4));
        }
        for i in 0..mmio_count {
            let (a, d) = (le32(f, h + 24 + i * 4) as u64, le32(f, h + 56 + i * 4));
            if (0x8F000..0x90000).contains(&a) {
                ((base + a) as *mut u32).write_volatile(d);
            }
        }
        let dbg = (base + DC_STATE_DEBUG) as *mut u32;
        dbg.write_volatile(dbg.read_volatile() | 3);
        let ok = ((base + 0x80000) as *const u32).read_volatile() == le32(f, payload);
        DMC_LOADED.store(ok, Ordering::Relaxed);
        alloc::format!(
            "display firmware (DMC {}.{}) {}; DC state {:#x}",
            le32(f, h + 16) >> 16,
            le32(f, h + 16) & 0xFFFF,
            if ok { "loaded" } else { "did NOT load" },
            ((base + DC_STATE_EN) as *const u32).read_volatile()
        )
    }
}

/// Allow display C-state `level` (0 = none, 5 = DC5, 6 = DC6). Like i915, rewrite until
/// the register reads back what we wrote.
fn set_dc_state(level: u32) {
    let Some(reg) = gpu_reg(DC_STATE_EN) else { return };
    let bits = match level { 5 => 1, 6 => 2, _ => 0 };
    // SAFETY: display power register.
    unsafe {
        let want = (reg.read_volatile() & !3) | bits;
        for _ in 0..100 {
            reg.write_volatile(want);
            crate::time::busy_wait_us(10);
            if reg.read_volatile() & 3 == bits {
                break;
            }
        }
    }
}

fn sleep_dc() -> u32 {
    if DMC_LOADED.load(Ordering::Relaxed) { SLEEP_DC.load(Ordering::Relaxed) } else { 0 }
}

/// `power dc 0|5|6`: which display C-state sleep may use.
pub fn set_sleep_dc(level: u32) -> String {
    if !DMC_LOADED.load(Ordering::Relaxed) && level != 0 {
        return String::from("display firmware isn't loaded, so display C-states can't be used");
    }
    SLEEP_DC.store(level, Ordering::Relaxed);
    alloc::format!("sleep will allow display C-state {}", if level == 0 { String::from("none") } else { alloc::format!("DC{level}") })
}

/// Screen brightness in percent (1-100), from the backlight PWM duty cycle.
pub fn brightness() -> Option<u32> {
    let Some(ctl2) = gpu_reg(BLC_PWM_PCH_CTL2) else {
        return Some(PRETEND_LIGHT.load(Ordering::Relaxed)).filter(|&p| p != 0);
    };
    // SAFETY: GPU backlight register, read only.
    let v = match SAVED_PWM.load(Ordering::Relaxed) {
        0 => unsafe { ctl2.read_volatile() },
        saved => saved as u32,
    };
    let (period, duty) = (v >> 16, v & 0xFFFF);
    (v != u32::MAX && period != 0).then(|| (duty * 100 + period / 2) / period)
}

/// `power backlight N`: a pretend backlight at N% where there is no real one (QEMU tests).
/// 0: none.
static PRETEND_LIGHT: AtomicU32 = AtomicU32::new(0);

pub fn pretend_backlight(percent: Option<u32>) -> String {
    if gpu_reg(BLC_PWM_PCH_CTL2).is_none()
        && let Some(p) = percent
    {
        PRETEND_LIGHT.store(p.min(100), Ordering::Relaxed);
    }
    brightness().map_or(String::from("backlight: none"), |b| alloc::format!("backlight {b}%"))
}

/// Set the screen brightness in percent (kept at 2% or more so the screen never goes black).
pub fn set_brightness(percent: u32) {
    let percent = percent.clamp(2, 100);
    let Some(ctl2) = gpu_reg(BLC_PWM_PCH_CTL2) else {
        if PRETEND_LIGHT.load(Ordering::Relaxed) != 0 {
            PRETEND_LIGHT.store(percent, Ordering::Relaxed);
        }
        return;
    };
    let saved = SAVED_PWM.load(Ordering::Relaxed);
    // SAFETY: GPU backlight register; only the duty cycle (low 16 bits) changes.
    let v = if saved != 0 { saved as u32 } else { unsafe { ctl2.read_volatile() } };
    let period = v >> 16;
    if v == u32::MAX || period == 0 {
        return;
    }
    let nv = period << 16 | (period * percent / 100).max(1);
    if saved != 0 {
        // Asleep: takes effect on wake.
        SAVED_PWM.store(nv as u64, Ordering::Relaxed);
    } else {
        unsafe { ctl2.write_volatile(nv) };
    }
}

/// Backlight off (duty 0) or back to what it was.
fn backlight(on: bool) {
    let Some(ctl2) = gpu_reg(BLC_PWM_PCH_CTL2) else { return };
    // SAFETY: GPU backlight register; writes only change the PWM duty cycle.
    unsafe {
        if on {
            let saved = SAVED_PWM.swap(0, Ordering::Relaxed);
            if saved != 0 {
                ctl2.write_volatile(saved as u32);
            }
        } else {
            let v = ctl2.read_volatile();
            if v != u32::MAX && v & 0xFFFF != 0 && v >> 16 != 0 {
                SAVED_PWM.store(v as u64, Ordering::Relaxed);
                ctl2.write_volatile(v & 0xFFFF_0000);
            }
        }
    }
}

/// PCI devices we put into D3 (low power) for sleep: (bus, dev, func, PM capability).
static PARKED: spin::Mutex<Vec<(u8, u8, u8, u8)>> = spin::Mutex::new(Vec::new());

/// Devices the firmware left powered that no driver of ours uses: the Wi-Fi chip when
/// Wi-Fi isn't started, audio, camera and thermal. Storage, USB, display, chipset
/// bridges, the ME and serial buses (touch) are left alone.
fn park_devices(park: bool) {
    let mut parked = PARKED.lock();
    if !park {
        for &(b, d, f, cap) in parked.iter() {
            let v = crate::pci::read32(b, d, f, cap + 4);
            crate::pci::write32(b, d, f, cap + 4, v & !3);
        }
        if !parked.is_empty() {
            crate::time::busy_wait_us(10_000);
        }
        parked.clear();
        return;
    }
    let mut names: Vec<String> = Vec::new();
    for dev in crate::pci::scan() {
        let wanted = match dev.class {
            0x02 => !crate::wifi::started(),
            // Audio and camera only: class 0x11 includes the LPSS I2C controllers (touch).
            0x04 => true,
            _ => false,
        };
        if !wanted || dev.read(0x04) >> 16 & 0x10 == 0 {
            continue;
        }
        let mut cap = (dev.read(0x34) & 0xFC) as u8;
        while cap != 0 {
            let h = dev.read(cap);
            if h & 0xFF == 1 {
                let pmcsr = dev.read(cap + 4);
                if pmcsr & 3 == 0 {
                    dev.write(cap + 4, (pmcsr & !3) | 3);
                    parked.push((dev.bus, dev.dev, dev.func, cap));
                    names.push(alloc::format!("{:02x}:{:02x}.{} {:04x}:{:04x}", dev.bus, dev.dev, dev.func, dev.vendor, dev.device));
                }
                break;
            }
            cap = ((h >> 8) & 0xFC) as u8;
        }
    }
    plog!("power: unused devices to low power: {}", if names.is_empty() { String::from("none") } else { names.join(", ") });
}

/// What the desktop wants done around sleep (lock before, face check after). Set once at boot
/// from `main`, so power doesn't depend on the desktop.
pub struct SleepHooks {
    pub before_sleep: fn(),
    pub after_wake: fn(),
    /// The button held for a moment: offer restart / shut down.
    pub long_press: fn(),
}
static SLEEP_HOOKS: spin::Once<SleepHooks> = spin::Once::new();

pub fn set_sleep_hooks(hooks: SleepHooks) {
    SLEEP_HOOKS.call_once(|| hooks);
}

/// Full restart through the Intel reset control register.
pub fn reboot() -> ! {
    crate::nt::live::sync();
    crate::safeupdate::leaving();
    crate::nvme::flush();
    crate::bootdev::come_back_here();
    crate::touch::park_for_restart();
    reset_now()
}

/// The restart itself, with nothing saved first: also from a crash or an interrupt.
pub fn reset_now() -> ! {
    crate::blackbox::stop();
    // SAFETY: the Intel reset control register; 0x06 asks for a full reset.
    unsafe { x86_64::instructions::port::Port::<u8>::new(0xCF9).write(0x06) };
    loop {
        x86_64::instructions::hlt();
    }
}

/// Sleep and wake one at a time (a sleep starting inside a wake left it asleep).
static TRANSITION: spin::Mutex<()> = spin::Mutex::new(());

pub fn sleep() {
    let _one = TRANSITION.lock();
    if ASLEEP.swap(true, Ordering::SeqCst) {
        return;
    }
    crate::idle::going_to_sleep();
    crate::nt::live::sync();
    if let Some(h) = SLEEP_HOOKS.get() {
        (h.before_sleep)();
    }
    plog!("power: going to sleep (press the power button to wake)");
    if crate::framebuffer::with_console(|c| c.set_asleep(true)) != Some(true) {
        plog!("power: no back buffer, screen stays on");
    }
    display_brief("before sleep");
    plog!("power: picture before sleep: {}", crate::framebuffer::with_console(|c| c.picture_report()).unwrap_or_default());
    backlight(false);
    display_planes(false);
    display_pipe(false);
    crate::sound::suspend();
    park_devices(true);
    plog!("power: display planes off (pipe mask {:#x})", PLANES_OFF.load(Ordering::Relaxed));
    let dc = sleep_dc();
    if dc != 0 {
        set_dc_state(dc);
        plog!("power: display C-state DC{dc} allowed ({:#x})", gpu_reg(DC_STATE_EN).map_or(0, |r| unsafe { r.read_volatile() }));
    }
    SLEEP_WATTS_MILLI.store(0, Ordering::Relaxed);
    SLEEP_READINGS.store(0, Ordering::Relaxed);
    LAST_SLEEP_READING.lock().clear();
    crate::sched::spawn_named("Sleep meter", sleep_meter);
    if STOP_USB_IN_SLEEP.load(Ordering::Relaxed) {
        crate::sched::spawn(|| {
            // Let the log lines above reach the PC first.
            crate::sched::sleep_ms(1500);
            if asleep() {
                plog!("power: stopping USB until wake");
                crate::sched::sleep_ms(300);
                USB_STOPPED.store(true, Ordering::Relaxed);
                let r = crate::xhci::suspend();
                plog!("power: USB suspended: {r}");
            }
        });
    }
}

/// Wake from an input event: one wake thread at a time, however many reports come
/// in while it starts (a moving touchpad sends ~100 a second).
pub fn wake_soon() {
    static PENDING: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
    if PENDING.swap(true, Ordering::SeqCst) {
        return;
    }
    crate::sched::spawn(|| {
        wake();
        PENDING.store(false, Ordering::SeqCst);
    });
}

pub fn wake() {
    // Counts as use before anything else: the sleep timer must not see the Surface
    // awake with the old idle time and send it straight back to sleep.
    crate::idle::activity();
    let _one = TRANSITION.lock();
    if !ASLEEP.swap(false, Ordering::SeqCst) {
        return;
    }
    crate::resting::wake_programs();
    plog!("power: waking");
    park_devices(false);
    crate::sound::resume();
    plog!("power: devices back");
    if USB_STOPPED.swap(false, Ordering::Relaxed) {
        let r = crate::xhci::resume();
        plog!("power: USB resumed: {r}");
    }
    // Display registers can't be touched while the display engine may be powered down.
    if sleep_dc() != 0 {
        set_dc_state(0);
        crate::time::busy_wait_us(1000);
    }
    dbuf_on();
    display_pipe(true);
    plog!("power: wake: planes");
    display_planes(true);
    backlight(true);
    display_brief("after wake");
    plog!("power: wake: picture");
    crate::framebuffer::with_console(|c| c.set_asleep(false));
    plog!("power: wake: picture {}", crate::framebuffer::with_console(|c| c.picture_report()).unwrap_or_default());
    crate::sched::spawn(|| {
        crate::sched::sleep_ms(500);
        plog!("power: 0.5 s after wake: {}", crate::framebuffer::with_console(|c| c.picture_report()).unwrap_or_default());
    });
    plog!("power: wake: desktop");
    crate::idle::activity();
    if let Some(h) = SLEEP_HOOKS.get() {
        (h.after_wake)();
    }
    let n = SLEEP_READINGS.load(Ordering::Relaxed);
    if n > 0 {
        let mw = SLEEP_WATTS_MILLI.load(Ordering::Relaxed) / n;
        plog!("power: awake (processor used {}.{:02} W on average while asleep)", mw / 1000, mw % 1000 / 10);
        plog!("power: last asleep reading: {}", LAST_SLEEP_READING.lock());
    } else {
        plog!("power: awake");
    }
}

/// Poll the power button: a short press toggles sleep; held for 1.5 s it opens the
/// power menu (restart, shut down). Holding it much longer still switches the
/// Surface off in hardware.
const LONG_PRESS_MS: u64 = 1500;

/// Why the Surface last restarted, as read at start-up.
static LAST_RESET: spin::Mutex<String> = spin::Mutex::new(String::new());

pub fn last_reset() -> String {
    LAST_RESET.lock().clone()
}

pub fn button_loop() {
    plog!("power: wake-up sources the firmware left armed (now off): {}", crate::acpi::disarm_wake_at_boot());
    // (Reading it clears it. Said again once the network is up: the log on the PC misses
    // most of what is written this early.)
    let why = crate::acpi::reset_cause();
    plog!("power: last reset: {why}");
    *LAST_RESET.lock() = why;
    if crate::blackbox::has_last() {
        plog!("{}", crate::blackbox::last());
    }
    crate::sched::spawn(|| {
        crate::sched::sleep_ms(60_000);
        if crate::blackbox::has_last() {
            plog!("{}", crate::blackbox::last());
        }
        plog!("power: last reset, again: {}", last_reset());
    });
    find_gpu();
    crate::ec::init();
    // SAFETY: see button_down.
    if unsafe { (PWRBTN_DW0 as *const u32).read_volatile() } == u32::MAX {
        plog!("power: can't read the power button pin, no sleep on button");
        loop {
            crate::sched::sleep_lazy(20, 32);
            crate::ec::tick();
        }
    }
    let mut down_since: Option<u64> = None;
    let mut menu_shown = false;
    // A pin that reads "pressed" from the start (QEMU) is not a press.
    let mut seen_up = false;
    loop {
        crate::sched::sleep_lazy(20, 32);
        crate::ec::tick();
        let now = crate::time::uptime_ms();
        match (button_down(), down_since) {
            (true, None) => {
                down_since = Some(now);
                menu_shown = false;
            }
            (false, None) => seen_up = true,
            (true, Some(t0)) if seen_up && !menu_shown && !asleep() && now - t0 >= LONG_PRESS_MS => {
                menu_shown = true;
                plog!("power: button held, power menu");
                if let Some(h) = SLEEP_HOOKS.get() {
                    (h.long_press)();
                }
            }
            (false, Some(t0)) => {
                down_since = None;
                let held = now - t0;
                if !menu_shown && (40..LONG_PRESS_MS).contains(&held) {
                    plog!("power: button pressed ({held} ms)");
                    if asleep() { wake() } else { sleep() }
                }
            }
            _ => {}
        }
    }
}

// ---------------------------------------------------------------------------
// Idle: halt in the deepest C-state the processor offers (MWAIT), not just HLT.
// ---------------------------------------------------------------------------

/// MWAIT hint for idle, or NO_MWAIT to use HLT.
const NO_MWAIT: u32 = u32::MAX;
static IDLE_HINT: AtomicU32 = AtomicU32::new(NO_MWAIT);
static DEEPEST_HINT: AtomicU32 = AtomicU32::new(NO_MWAIT);
static MONITOR_LINE: AtomicU64 = AtomicU64::new(0);

/// Pick the idle method. MWAIT is used only if the local APIC timer keeps running in
/// deep C-states (ARAT), or the scheduler tick would stop.
pub fn init_idle() {
    let has_monitor = __cpuid(1).ecx & (1 << 3) != 0;
    let arat = __cpuid(0).eax >= 6 && __cpuid(6).eax & (1 << 2) != 0;
    if !has_monitor || !arat || __cpuid(0).eax < 5 {
        plog!("power: idle uses HLT (MWAIT {has_monitor}, always-running APIC timer {arat})");
        return;
    }
    let leaf5 = __cpuid(5);
    // EDX: number of MWAIT sub-states for C0..C7, 4 bits each. Hint = (C - 1) << 4 | sub.
    let mut hint = NO_MWAIT;
    for c in (1..8u32).rev() {
        let n = (leaf5.edx >> (4 * c)) & 0xF;
        if n > 0 {
            hint = ((c - 1) << 4) | (n - 1);
            break;
        }
    }
    if leaf5.ecx & 1 == 0 || hint == NO_MWAIT {
        plog!("power: idle uses HLT (no MWAIT C-states listed)");
        return;
    }
    DEEPEST_HINT.store(hint, Ordering::Relaxed);
    IDLE_HINT.store(hint, Ordering::Relaxed);
    plog!("power: idle uses MWAIT, deepest hint {hint:#04x} (C-state sub-states {:#010x})", leaf5.edx);
}

/// `power idle hlt|deep`: switch idle method (to compare power use).
pub fn set_idle(deep: bool) -> String {
    let d = DEEPEST_HINT.load(Ordering::Relaxed);
    if deep && d == NO_MWAIT {
        return String::from("this processor has no MWAIT C-states, idle stays HLT");
    }
    IDLE_HINT.store(if deep { d } else { NO_MWAIT }, Ordering::Relaxed);
    alloc::format!("idle now uses {}", if deep { "MWAIT (deep C-states)" } else { "HLT" })
}

/// Does idling use the deep C-states? None: this processor can't.
pub fn deep_idle() -> Option<bool> {
    (DEEPEST_HINT.load(Ordering::Relaxed) != NO_MWAIT).then(|| IDLE_HINT.load(Ordering::Relaxed) != NO_MWAIT)
}

/// One round of the idle loop: wait for the next interrupt with as little power as possible.
pub fn idle() {
    let hint = IDLE_HINT.load(Ordering::Relaxed);
    if hint == NO_MWAIT {
        x86_64::instructions::interrupts::enable_and_hlt();
        return;
    }
    x86_64::instructions::interrupts::disable();
    // SAFETY: MONITOR/MWAIT are supported (checked in init_idle). ECX bit 0 makes an
    // interrupt end the wait even with interrupts disabled; it's taken right after.
    unsafe {
        core::arch::asm!("monitor", in("rax") MONITOR_LINE.as_ptr(), in("ecx") 0, in("edx") 0, options(nostack));
        core::arch::asm!("mwait", in("eax") hint, in("ecx") 1, options(nostack));
    }
    x86_64::instructions::interrupts::enable();
}

// ---------------------------------------------------------------------------
// Power meter: processor package energy (RAPL) and package C-state residency.
// ---------------------------------------------------------------------------

/// Intel client processors from Haswell on have the RAPL and residency MSRs we read.
pub fn has_meter() -> bool {
    let v = __cpuid(0);
    let intel = v.ebx == 0x756E_6547 && v.edx == 0x4965_6E69 && v.ecx == 0x6C65_746E;
    let sig = __cpuid(1).eax;
    let family = (sig >> 8) & 0xF;
    let model = ((sig >> 4) & 0xF) | ((sig >> 12) & 0xF0);
    intel && family == 6 && matches!(model, 0x3C | 0x45 | 0x46 | 0x3D | 0x47 | 0x4E | 0x5E | 0x8E | 0x9E | 0x66 | 0x7D | 0x7E | 0xA5 | 0xA6)
}

pub fn rdmsr(n: u32) -> u64 {
    // SAFETY: only called after has_meter() said these MSRs exist.
    unsafe { Msr::new(n).read() }
}

/// Package C2, C3, C6, C7, C8, C9, C10 residency counters (tick at the TSC rate).
const PKG_RESIDENCY: [(u32, &str); 7] = [(0x60D, "C2"), (0x3F8, "C3"), (0x3F9, "C6"), (0x3FA, "C7"), (0x630, "C8"), (0x631, "C9"), (0x632, "C10")];

#[derive(Clone, Copy)]
struct Sample {
    tsc: u64,
    energy: u32,
    res: [u64; 7],
    /// Graphics RC6 residency counter (1.28 us units), if the GPU is mapped.
    rc6: u32,
}

// ---------------------------------------------------------------------------
// Processor speed
// ---------------------------------------------------------------------------

const PLATFORM_INFO: u32 = 0xCE;
const MPERF: u32 = 0xE7;
const APERF: u32 = 0xE8;
const PERF_STATUS: u32 = 0x198;
const PERF_CTL: u32 = 0x199;
const HWP_ENABLED: u32 = 0x770;
const HWP_LIMITS: u32 = 0x771;
const HWP_WISH: u32 = 0x774;

/// What each processor was set to when it started: PERF_CTL or the HWP wish before,
/// after (0: nothing read).
static SPEED_SET: [(AtomicU64, AtomicU64); crate::smp::MAX_CPUS] = [const { (AtomicU64::new(0), AtomicU64::new(0)) }; crate::smp::MAX_CPUS];
/// Each processor's last APERF and MPERF, and its speed between the last two looks in
/// percent of its rated speed (0: not known).
static SPEED_NOW: [(AtomicU64, AtomicU64, AtomicU64); crate::smp::MAX_CPUS] =
    [const { (AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0)) }; crate::smp::MAX_CPUS];
/// When each processor last looked (ms since start).
static SPEED_AT: [AtomicU64; crate::smp::MAX_CPUS] = [const { AtomicU64::new(0) }; crate::smp::MAX_CPUS];
static SPEED_KNOWN: AtomicBool = AtomicBool::new(false);
/// While hot (thermal.rs): no faster than this, in 100 MHz (0: no limit), and what each
/// processor was last told.
static SPEED_CAP: AtomicU32 = AtomicU32::new(0);
static SPEED_CAP_SET: [AtomicU32; crate::smp::MAX_CPUS] = [const { AtomicU32::new(0) }; crate::smp::MAX_CPUS];

pub fn speed_cap() -> u32 {
    SPEED_CAP.load(Ordering::Relaxed)
}

/// Each processor follows within about a second of being busy (`note_speed`).
pub fn set_speed_cap(cap: u32) {
    SPEED_CAP.store(cap, Ordering::Relaxed);
}

/// The rated speed in 100 MHz (16 where the processor doesn't tell, as on the Surface Go).
pub fn rated_speed() -> u32 {
    if !SPEED_KNOWN.load(Ordering::Acquire) {
        return 16;
    }
    (rdmsr(PLATFORM_INFO) >> 8) as u32 & 0xFF
}

/// Set this processor's own speed to the limit, or back to what `full_speed` chose.
fn follow_cap(cpu: usize) {
    let cap = speed_cap();
    let full = SPEED_SET[cpu].1.load(Ordering::Relaxed);
    if full == 0 || SPEED_CAP_SET[cpu].swap(cap, Ordering::Relaxed) == cap {
        return;
    }
    let by_hardware = __cpuid(6).eax & (1 << 7) != 0 && rdmsr(HWP_ENABLED) & 1 != 0;
    let mut v = full;
    // Highest speed; and with HWP also the lowest (bits 0-7) and the wished one (16-23).
    for at in if by_hardware { &[8, 0, 16][..] } else { &[8][..] } {
        if cap != 0 && (v >> at) & 0xFF > u64::from(cap) {
            v = v & !(0xFF << at) | u64::from(cap) << at;
        }
    }
    // SAFETY: the register full_speed wrote (SPEED_KNOWN), with a slower speed or its own value.
    unsafe { Msr::new(if by_hardware { HWP_WISH } else { PERF_CTL }).write(v) };
}

/// Ask for the rated speed on this processor. The firmware may leave it at a slower one,
/// and nothing else here ever changes it; unused, a processor sleeps deeply either way.
pub fn full_speed(cpu: usize) {
    let leaf6 = if __cpuid(0).eax >= 6 { __cpuid(6) } else { return };
    // SpeedStep, and the two counters that tell the real speed.
    if !has_meter() || __cpuid(1).ecx & (1 << 7) == 0 || leaf6.ecx & 1 == 0 {
        return;
    }
    let by_hardware = leaf6.eax & (1 << 7) != 0 && rdmsr(HWP_ENABLED) & 1 != 0;
    let (msr, before, wanted) = if by_hardware {
        // The highest allowed (bits 8-15) may not be below what the processor can do.
        let (now, top) = (rdmsr(HWP_WISH), rdmsr(HWP_LIMITS) & 0xFF);
        (HWP_WISH, now, if (now >> 8) & 0xFF < top { now & !0xFF00 | top << 8 } else { now })
    } else {
        let (now, rated) = (rdmsr(PERF_CTL), (rdmsr(PLATFORM_INFO) >> 8) & 0xFF);
        (PERF_CTL, now, if (now >> 8) & 0xFF < rated { now & !0xFF00 | rated << 8 } else { now })
    };
    if wanted != before {
        // SAFETY: a speed the processor itself reports as its own; checked to exist above.
        unsafe { Msr::new(msr).write(wanted) };
    }
    SPEED_SET[cpu].0.store(before, Ordering::Relaxed);
    SPEED_SET[cpu].1.store(wanted, Ordering::Relaxed);
    SPEED_KNOWN.store(true, Ordering::Release);
}

/// From the timer interrupt, about once a second: how fast this processor really ran.
pub fn note_speed(cpu: usize) {
    if !SPEED_KNOWN.load(Ordering::Acquire) {
        return;
    }
    follow_cap(cpu);
    let (a, m) = (rdmsr(APERF), rdmsr(MPERF));
    let s = &SPEED_NOW[cpu];
    let (da, dm) = (a.wrapping_sub(s.0.swap(a, Ordering::Relaxed)), m.wrapping_sub(s.1.swap(m, Ordering::Relaxed)));
    s.2.store((da as u128 * 100 / dm.max(1) as u128) as u64, Ordering::Relaxed);
    SPEED_AT[cpu].store(crate::time::uptime_ms(), Ordering::Relaxed);
}

/// How fast the processors really ran in the last seconds while they worked, in MHz: the
/// fastest of them.
pub fn real_speed() -> Option<u32> {
    if !SPEED_KNOWN.load(Ordering::Acquire) {
        return None;
    }
    let ms = crate::time::uptime_ms();
    let fresh = SPEED_AT.iter().zip(&SPEED_NOW).filter(|(at, _)| {
        let at = at.load(Ordering::Relaxed);
        at != 0 && ms.saturating_sub(at) < 3000
    });
    fresh.map(|(_, s)| s.2.load(Ordering::Relaxed) as u32 * rated_speed()).max()
}

/// Clear one of the processor's "this happened" notes (`bit` of register `n`, one of its
/// temperature status registers): writing 0 there clears it, the other bits stay.
pub fn clear_note(n: u32, bit: u32) {
    // SAFETY: the register was just read, and only a set note is written as 0.
    unsafe {
        let mut m = Msr::new(n);
        let v = m.read();
        if v & (1 << bit) != 0 {
            m.write(v & !(1 << bit));
        }
    }
}

/// `cpu`: the speed asked for and the speed got.
pub fn speed(cpu: usize) -> String {
    if !SPEED_KNOWN.load(Ordering::Acquire) {
        return String::new();
    }
    let (before, now) = (SPEED_SET[cpu].0.load(Ordering::Relaxed), SPEED_SET[cpu].1.load(Ordering::Relaxed));
    let rated = (rdmsr(PLATFORM_INFO) >> 8) & 0xFF;
    alloc::format!(
        ", ran at {}% of {} MHz in the last second it was busy (speed setting {before:#x} at start, now {now:#x}; this one at {} MHz)",
        SPEED_NOW[cpu].2.load(Ordering::Relaxed), rated * 100, ((rdmsr(PERF_STATUS) >> 8) & 0xFF) * 100
    )
}

fn sample() -> Sample {
    let mut res = [0u64; 7];
    for (i, &(msr, _)) in PKG_RESIDENCY.iter().enumerate() {
        res[i] = rdmsr(msr);
    }
    // SAFETY: GPU register read, no side effects.
    let rc6 = gpu_reg(GEN6_GT_GFX_RC6).map_or(0, |r| unsafe { r.read_volatile() });
    Sample { tsc: crate::time::rdtsc(), energy: rdmsr(0x611) as u32, res, rc6 }
}

fn describe(a: Sample, b: Sample) -> String {
    describe_w(a, b).0
}

fn describe_w(a: Sample, b: Sample) -> (String, f64) {
    let dt = (b.tsc - a.tsc).max(1);
    let secs = dt as f64 / (crate::time::tsc_per_ms() as f64 * 1000.0);
    let unit = 1.0 / (1u64 << ((rdmsr(0x606) >> 8) & 0x1F)) as f64;
    let joules = b.energy.wrapping_sub(a.energy) as f64 * unit;
    let mut s = alloc::format!("package {:.2} W; deep idle", joules / secs);
    for (i, &(_, name)) in PKG_RESIDENCY.iter().enumerate() {
        let pct = b.res[i].wrapping_sub(a.res[i]) as f64 * 100.0 / dt as f64;
        s += &alloc::format!(" {name} {pct:.0}%");
    }
    if gpu_reg(0).is_some() {
        let pct = b.rc6.wrapping_sub(a.rc6) as f64 * 1.28 / 10.0 / (secs * 1000.0);
        s += &alloc::format!("; graphics RC6 {pct:.0}%");
    }
    (s, joules / secs)
}

/// `power meter`: measure for `ms` milliseconds.
pub fn meter(ms: u64) -> String {
    if !has_meter() {
        return String::from("no power meter on this processor");
    }
    let a = sample();
    crate::sched::sleep_ms(ms);
    let b = sample();
    let limit = rdmsr(0xE2);
    alloc::format!("{} (over {} ms; C-state config {limit:#x}; idle {})", describe(a, b), ms,
        if IDLE_HINT.load(Ordering::Relaxed) == NO_MWAIT { "HLT" } else { "MWAIT" })
}

/// While asleep, log the power use every 10 s (to the network console).
fn sleep_meter() {
    if !has_meter() {
        return;
    }
    while asleep() {
        let a = sample();
        crate::sched::sleep_ms(10_000);
        if !asleep() {
            break;
        }
        let (text, watts) = describe_w(a, sample());
        SLEEP_WATTS_MILLI.fetch_add((watts * 1000.0) as u64, Ordering::Relaxed);
        SLEEP_READINGS.fetch_add(1, Ordering::Relaxed);
        plog!("power: asleep, {text}");
        *LAST_SLEEP_READING.lock() = text;
    }
}

// ---------------------------------------------------------------------------
// Chipset (PCH) power management controller: who keeps the package awake.
// ---------------------------------------------------------------------------

/// The PMC's register block (PWRMBASE): from PCI 00:1f.2 if visible, else the usual address.
fn pmc_base() -> Option<u64> {
    let v = crate::pci::read32(0, 0x1F, 2, 0);
    let base = if v & 0xFFFF == 0x8086 { (crate::pci::read32(0, 0x1F, 2, 0x48) & !0xFFF) as u64 } else { 0xFE00_0000 };
    // SAFETY: PMC registers below 4 GiB, identity mapped; read only.
    let probe = unsafe { ((base + 0x30C) as *const u32).read_volatile() };
    (base != 0 && probe != u32::MAX).then_some(base)
}

/// Sunrise Point LTR (latency tolerance) report owners, PMC offsets 0x360 + 4 * index (Sunrise Point).
const LTR_IPS: [&str; 18] = ["SPA", "SPB", "SATA", "GbE", "xHCI", "res5", "ME", "EVA", "SPC", "Audio", "res10", "LPSS", "SPD", "SPE", "Camera", "eSPI", "SCC", "ISH"];
static SAVED_LTR_IGNORE: AtomicU64 = AtomicU64::new(u64::MAX);

/// Decode one LTR half (16 bits): requirement valid bit 15, scale 12:10, value 9:0.
fn ltr_ns(h: u32) -> Option<u64> {
    (h & 0x8000 != 0).then(|| ((h & 0x3FF) as u64) << (5 * ((h >> 10) & 7)))
}

/// `power pch`: latency each chipset block asks for, and the LTR ignore mask.
pub fn pch_info() -> String {
    let Some(base) = pmc_base() else {
        let v = crate::pci::read32(0, 0x1F, 2, 0);
        let bar = crate::pci::read32(0, 0x1F, 2, 0x48);
        // SAFETY: as in pmc_base.
        let probe = unsafe { ((0xFE00_0000u64 + 0x30C) as *const u32).read_volatile() };
        return alloc::format!("PMC registers not found (00:1f.2 id {v:#010x}, bar {bar:#010x}; 0xfe00030c reads {probe:#010x})");
    };
    let r = |off: u64| unsafe { ((base + off) as *const u32).read_volatile() };
    let mut s = alloc::format!("PMC at {base:#x}; LTR ignore {:#07x}; SLP_S0 residency {:#x}\nlatency asked (snoop / no snoop):", r(0x30C), r(0x13C));
    for (i, name) in LTR_IPS.iter().enumerate() {
        let v = r(0x360 + 4 * i as u64);
        let (a, b) = (ltr_ns(v & 0xFFFF), ltr_ns(v >> 16));
        if a.is_some() || b.is_some() {
            let f = |x: Option<u64>| x.map_or(String::from("-"), |n| if n >= 1000 { alloc::format!("{} us", n / 1000) } else { alloc::format!("{n} ns") });
            s += &alloc::format!(" {name} {}/{}", f(a), f(b));
        }
    }
    s
}

/// `power ltr ignore|obey`: make the PMC ignore every block's latency request (test only).
pub fn ltr_ignore(ignore: bool) -> String {
    let Some(base) = pmc_base() else { return String::from("PMC registers not found") };
    let reg = (base + 0x30C) as *mut u32;
    // SAFETY: PMC LTR ignore register (as Linux's intel_pmc_core ltr_ignore writes it).
    unsafe {
        if ignore {
            if SAVED_LTR_IGNORE.load(Ordering::Relaxed) == u64::MAX {
                SAVED_LTR_IGNORE.store(reg.read_volatile() as u64, Ordering::Relaxed);
            }
            reg.write_volatile(reg.read_volatile() | 0x3FFFF);
        } else {
            let saved = SAVED_LTR_IGNORE.swap(u64::MAX, Ordering::Relaxed);
            if saved != u64::MAX {
                reg.write_volatile(saved as u32);
            }
        }
        alloc::format!("LTR ignore now {:#07x}", reg.read_volatile())
    }
}

// ---------------------------------------------------------------------------
// PCI Express link power saving (ASPM). Firmware may leave it off and expect the OS
// to switch it on; links without it keep the processor package out of deep sleep.
// ---------------------------------------------------------------------------

fn find_cap(d: &crate::pci::Device, id: u8) -> Option<u8> {
    if d.read(0x04) >> 16 & 0x10 == 0 {
        return None;
    }
    let mut cap = (d.read(0x34) & 0xFC) as u8;
    let mut n = 0;
    while cap != 0 && n < 48 {
        let h = d.read(cap);
        if h & 0xFF == id as u32 {
            return Some(cap);
        }
        cap = ((h >> 8) & 0xFC) as u8;
        n += 1;
    }
    None
}

/// `power pcie`: every PCI Express link: what power saving it supports and has on.
pub fn pcie_info() -> String {
    let mut out: Vec<String> = Vec::new();
    for d in crate::pci::scan() {
        let Some(cap) = find_cap(&d, 0x10) else { continue };
        let kind = (d.read(cap) >> 20) & 0xF;
        let kind = match kind { 0 => "endpoint", 1 => "legacy endpoint", 4 => "root port", 9 => "integrated", 10 => "event collector", _ => "other" };
        if kind == "integrated" || kind == "event collector" {
            continue;
        }
        let lcap = d.read(cap + 0x0C);
        let lctl = d.read(cap + 0x10);
        let dctl2 = d.read(cap + 0x28);
        let aspm = |v: u32| match v & 3 { 0 => "none", 1 => "L0s", 2 => "L1", _ => "L0s+L1" };
        let pm = find_cap(&d, 0x01).map_or(String::from("?"), |p| alloc::format!("D{}", d.read(p + 4) & 3));
        let sec = if kind == "root port" { alloc::format!(" -> bus {}", (d.read(0x18) >> 8) & 0xFF) } else { String::new() };
        out.push(alloc::format!(
            "{:02x}:{:02x}.{} {:04x}:{:04x} class {:02x}.{:02x} {kind}{sec}: ASPM supported {}, on {}; link {}x gen{}; LTR {}; power {pm}",
            d.bus, d.dev, d.func, d.vendor, d.device, d.class, d.subclass,
            aspm(lcap >> 10), aspm(lctl),
            (lctl >> 20) & 0x3F, (lctl >> 16) & 0xF,
            if dctl2 & (1 << 10) != 0 { "on" } else { "off" },
        ));
    }
    if out.is_empty() { String::from("no PCI Express links found") } else { out.join("\n") }
}

/// `power aspm l1|off`: switch ASPM L1 on (or off) for every link whose two ends both
/// support it, except the link to the internal drive (storage class), which we leave
/// exactly as the firmware set it.
pub fn set_aspm(on: bool) -> String {
    let mut done: Vec<String> = Vec::new();
    l1_links(|rp, rcap, below| {
        let set = |d: &crate::pci::Device, c: u8| {
            let v = d.read(c + 0x10);
            d.write(c + 0x10, if on { (v & !3) | 2 } else { v & !3 });
        };
        // Enable: upstream end first; disable: downstream end first.
        if on {
            set(rp, rcap);
            below.iter().for_each(|&(d, c)| set(d, c));
        } else {
            below.iter().for_each(|&(d, c)| set(d, c));
            set(rp, rcap);
        }
        done.push(alloc::format!("{:02x}:{:02x}.{}", rp.bus, rp.dev, rp.func));
    });
    L1.store(L1_UNKNOWN, Ordering::Relaxed);
    alloc::format!("ASPM L1 {} on links: {}", if on { "switched on" } else { "switched off" }, if done.is_empty() { String::from("none") } else { done.join(", ") })
}

/// Every link `set_aspm` may change: the root port, its PCI Express capability, and the
/// same of the devices behind it.
fn l1_links(mut f: impl FnMut(&crate::pci::Device, u8, &[(&crate::pci::Device, u8)])) {
    let devs = crate::pci::scan();
    for rp in devs.iter().filter(|d| d.bus == 0 && d.class == 0x06 && d.subclass == 0x04) {
        let Some(rcap) = find_cap(rp, 0x10) else { continue };
        let bus = ((rp.read(0x18) >> 8) & 0xFF) as u8;
        let below: Vec<&crate::pci::Device> = devs.iter().filter(|d| d.bus == bus && bus != 0).collect();
        if below.is_empty() || below.iter().any(|d| d.class == 0x01) {
            continue;
        }
        let supports = |d: &crate::pci::Device, c: u8| (d.read(c + 0x0C) >> 10) & 2 != 0;
        let caps: Vec<(&crate::pci::Device, u8)> = below.iter().filter_map(|d| find_cap(d, 0x10).map(|c| (*d, c))).collect();
        if supports(rp, rcap) && caps.iter().all(|&(d, c)| supports(d, c)) {
            f(rp, rcap, &caps);
        }
    }
}

const L1_UNKNOWN: u32 = 0;
/// What `aspm` found: 1 no such link, 2 off, 3 on. (Looking takes a scan of the PCI bus.)
static L1: AtomicU32 = AtomicU32::new(L1_UNKNOWN);

/// Is ASPM L1 on, on every link that has it? None: no link has it.
pub fn aspm() -> Option<bool> {
    if L1.load(Ordering::Relaxed) == L1_UNKNOWN {
        let (mut links, mut on) = (0, 0);
        l1_links(|rp, rcap, _| {
            links += 1;
            on += (rp.read(rcap + 0x10) >> 1) & 1;
        });
        L1.store(if links == 0 { 1 } else { 2 + (on == links) as u32 }, Ordering::Relaxed);
    }
    match L1.load(Ordering::Relaxed) {
        2 => Some(false),
        3 => Some(true),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Power history for Activity Monitor's Power tab: one reading a second, and the
// energy each program (or part of Zarus OS) used since start-up.
// ---------------------------------------------------------------------------

/// Seconds of history kept for the graph.
pub const HISTORY_SECS: usize = 120;

/// One second of the graph.
#[derive(Clone, Copy, Default)]
pub struct Reading {
    /// Package power in milliwatts.
    pub mw: u32,
    /// Share of time in the deepest package states (C8-C10) and lighter ones (C2-C7), percent.
    pub deep: u8,
    pub light: u8,
}

pub struct History {
    pub readings: alloc::collections::VecDeque<Reading>,
    /// Highest reading since start-up, and the program busiest at that moment.
    pub peak_mw: u32,
    pub peak_who: String,
    /// Energy since the history started, in millijoules, and for how long (ms).
    pub total_mj: u64,
    pub total_ms: u64,
    /// Energy by who used it (program name, or a Zarus OS thread's name), millijoules.
    /// "" = the processors idle (the package's power while nothing ran).
    pub by_who: alloc::collections::BTreeMap<String, u64>,
}

pub static HISTORY: spin::Mutex<History> = spin::Mutex::new(History {
    readings: alloc::collections::VecDeque::new(),
    peak_mw: 0,
    peak_who: String::new(),
    total_mj: 0,
    total_ms: 0,
    by_who: alloc::collections::BTreeMap::new(),
});
static HISTORY_STARTED: AtomicBool = AtomicBool::new(false);

/// Is there a power meter (and so a Power tab with figures)?
pub fn meter_present() -> bool {
    has_meter() || DEMO.load(Ordering::Relaxed)
}
static DEMO: AtomicBool = AtomicBool::new(false);

/// Start the one-a-second reader (once; desktop start-up).
pub fn start_history() {
    if !has_meter() || HISTORY_STARTED.swap(true, Ordering::Relaxed) {
        return;
    }
    crate::sched::spawn_named("Power history", || {
        let mut a = sample();
        let mut runs = thread_runs();
        loop {
            crate::sched::sleep_ms(1000);
            if asleep() {
                // Asleep: start afresh on waking (sleep has its own meter).
                a = sample();
                runs = thread_runs();
                continue;
            }
            let b = sample();
            let now = thread_runs();
            let dt = (b.tsc - a.tsc).max(1);
            let secs = dt as f64 / (crate::time::tsc_per_ms() as f64 * 1000.0);
            let unit = 1.0 / (1u64 << ((rdmsr(0x606) >> 8) & 0x1F)) as f64;
            let joules = b.energy.wrapping_sub(a.energy) as f64 * unit;
            let res = |r: core::ops::Range<usize>| -> u8 {
                let t: u64 = r.map(|i| b.res[i].wrapping_sub(a.res[i])).sum();
                (t * 100 / dt).min(100) as u8
            };
            let deep = res(4..7);
            let light = res(0..4).min(100 - deep);
            // Share the energy by processor time; what's left is idle.
            let span = dt * crate::smp::online().max(1) as u64;
            let mut shares: alloc::collections::BTreeMap<String, u64> = alloc::collections::BTreeMap::new();
            for (id, (who, run)) in &now {
                let before = runs.get(id).map_or(0, |x| x.1);
                *shares.entry(who.clone()).or_default() += run.saturating_sub(before);
            }
            record(joules, secs, deep, light, shares, span);
            a = b;
            runs = now;
        }
    });
}

/// Every thread's (who, processor time): who = its program's name, or its own name.
fn thread_runs() -> alloc::collections::BTreeMap<u64, (String, u64)> {
    let (threads, _, _) = crate::sched::threads();
    let mut owner = alloc::collections::BTreeMap::new();
    for p in crate::user::processes() {
        for t in p.threads {
            owner.insert(t, p.name.clone());
        }
    }
    threads.iter().map(|t| (t.id, (owner.get(&t.id).cloned().unwrap_or_else(|| String::from(t.name)), t.run_tsc))).collect()
}

fn record(joules: f64, secs: f64, deep: u8, light: u8, shares: alloc::collections::BTreeMap<String, u64>, span: u64) {
    let mj = (joules * 1000.0) as u64;
    let mw = (joules / secs * 1000.0) as u32;
    let mut h = HISTORY.lock();
    if h.readings.len() >= HISTORY_SECS {
        h.readings.pop_front();
    }
    h.readings.push_back(Reading { mw, deep, light });
    h.total_mj += mj;
    h.total_ms += (secs * 1000.0) as u64;
    let mut given = 0;
    let mut busiest = (0, String::new());
    for (who, run) in shares {
        if run == 0 {
            continue;
        }
        let e = mj * run.min(span) / span.max(1);
        given += e;
        if run > busiest.0 {
            busiest = (run, who.clone());
        }
        *h.by_who.entry(who).or_default() += e;
    }
    *h.by_who.entry(String::new()).or_default() += mj.saturating_sub(given);
    if mw > h.peak_mw {
        h.peak_mw = mw;
        h.peak_who = busiest.1;
    }
}

/// `power demo`: made-up readings for trying the Power tab where there's no meter (QEMU).
pub fn demo() -> String {
    DEMO.store(true, Ordering::Relaxed);
    let names = ["KeePass.exe", "Desktop task", "Touch task", "Wi-Fi task"];
    for k in 0..HISTORY_SECS as u64 {
        let w = 1.6 + if (30..40).contains(&k) { 4.5 - (k as f64 - 33.0).abs() * 0.6 } else { 0.0 } + (k % 7) as f64 * 0.05;
        let mut shares = alloc::collections::BTreeMap::new();
        for (i, n) in names.iter().enumerate() {
            let busy = if i == 0 && (30..40).contains(&k) { 600 } else { 40 / (i as u64 + 1) };
            shares.insert(String::from(*n), busy);
        }
        record(w, 1.0, 55, 20, shares, 1000);
    }
    String::from("power: 120 s of made-up readings for the Power tab")
}
