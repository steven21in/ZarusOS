//! Zarus OS kernel.
//!
//! Boot flow:
//!   1. The Surface's UEFI firmware loads us from \EFI\BOOT\BOOTX64.EFI.
//!   2. While firmware services are still available we pick a display mode, find the
//!      ACPI tables and measure the CPU's timestamp counter speed.
//!   3. We exit boot services: from here on the machine is entirely ours.
//!   4. Step 1: our own GDT, exception handlers and a text console.
//!   5. Step 2: frame allocator, page tables, heap, then a fresh stack; ACPI, APIC
//!      timer, the scheduler, and finally the other CPU cores.

#![no_std]
#![no_main]
#![feature(abi_x86_interrupt)]

extern crate alloc;

// What the apps use too (apps/common).
pub(crate) use lzcommon::{calendar, enhance, gallerylock, gif, mjpeg, pictures};

use lzcommon::crypto;
mod accounts;
mod spring;
mod photos;
mod sysfiles;
mod notices;
mod advanced;
mod prefs;
mod privacy;
mod acpi;
mod battery;
mod bootanim;
mod bootdev;
mod disks;
mod drivers;
mod ssdinstall;
mod startfile;
mod store;
mod fwcfg;
mod bluetooth;
mod camera;
mod camlink;
mod camlearn;
mod camsmart;
mod cleanup;
mod clipboard;
mod face;
mod facenet;
mod floats;
mod apic;
mod crash;
mod blackbox;
mod freeze;
mod desktop;
mod fat;
mod field;
mod files;
mod framebuffer;
mod growstick;
mod gesture;
mod gpu;
mod gates;
mod gdt;
mod hda;
mod hid;
mod i2c;
mod inet;
mod install;
mod avscan;
mod malscan;
mod ransom;
mod firewall;
mod shell;
mod swap;
mod syslog;
mod sysupdate;
mod listsync;
mod term;
mod thermal;
mod i2c_hid;
mod icons;
mod idle;
mod input;
mod line;
mod interrupts;
mod ish;
mod memory;
mod ec;
mod pci;
mod recycle;
mod memkeep;
mod resting;
mod power;
mod print;
mod probe;
mod net;
mod nt;
mod nvme;
mod oldnames;
mod safeupdate;
mod sched;
mod signins;
mod limiter;
mod sound;
mod tunes;
mod serial;
mod smp;
mod time;
mod touch;
mod typing;
mod ui;
mod user;
mod vault;
mod vaultfile;
mod loupe;
mod version;
mod zones;
mod nettime;
mod usbnet;
mod usbstorage;
mod lightlook;
mod theme;
mod wallpaper;
mod wifi;
mod xhci;

use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};
use core::time::Duration;
use framebuffer::{FrameBufferInfo, PixelOrder, colors};
use memory::{frames, heap, paging};
use uefi::boot;
use uefi::prelude::*;
use uefi::proto::console::gop::{GraphicsOutput, PixelFormat};
use uefi::table::cfg::ConfigTableEntry;

const OS_NAME: &str = "Zarus OS";
const OS_VERSION: &str = crate::version::VERSION;

/// Things found during early boot that the main kernel needs later.
static RSDP: AtomicU64 = AtomicU64::new(0);
/// How many of the \ZARUS\ system files the firmware found for us.
static SYS_FOUND: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);
static TRAMPOLINE_PAGE: AtomicU64 = AtomicU64::new(0);
static IDENTITY_MAPPED: AtomicU64 = AtomicU64::new(0);

#[entry]
fn efi_main() -> Status {
    let start_tsc = time::rdtsc();
    serial::init();
    println!("{OS_NAME} {OS_VERSION}: starting");

    if safeupdate::test_fault(b'1') {
        return Status::ABORTED;
    }

    let tsc_per_ms = calibrate_tsc();
    let fb = match setup_display() {
        Ok(fb) => fb,
        Err(e) => {
            println!("no usable display: {e:?}");
            return Status::UNSUPPORTED;
        }
    };
    let rsdp = uefi::system::with_config_table(|tables| {
        let find = |guid| tables.iter().find(|t| t.guid == guid).map(|t| t.address as u64);
        find(ConfigTableEntry::ACPI2_GUID).or_else(|| find(ConfigTableEntry::ACPI_GUID))
    });
    RSDP.store(rsdp.unwrap_or(0), Ordering::Relaxed);
    // Is this a new kernel's first start, or did the last update not work out?
    safeupdate::early();
    // Where we started from; "Restart into Windows"; the SSD install's boot entry.
    bootdev::early();
    // Firmware, animation and test apps beside us on the stick (\ZARUS\).
    let sys_found = sysfiles::load_from_firmware();
    SYS_FOUND.store(sys_found, Ordering::Relaxed);

    // Point of no return: firmware services are gone after this call.
    // SAFETY: we hold no firmware protocols or pool allocations past this point.
    let memory_map = unsafe { boot::exit_boot_services(None) };
    x86_64::instructions::interrupts::disable();
    time::set_calibration(start_tsc, tsc_per_ms);

    gdt::init();
    interrupts::load();
    framebuffer::init(fb);

    // Memory: frames, our own page tables, then the heap.
    TRAMPOLINE_PAGE.store(frames::init(&memory_map).unwrap_or(0), Ordering::Relaxed);
    let fb_bytes = (fb.stride * fb.height * 4) as u64;
    IDENTITY_MAPPED.store(paging::init((fb.base as u64, fb.base as u64 + fb_bytes)), Ordering::Relaxed);
    heap::init();
    blackbox::read_last();
    blackbox::clear_if_unused();
    // Before any driver runs: drivers send input to the shell, and power tells the desktop
    // about sleep, through these hooks rather than by calling them directly.
    input::connect(input::Sinks {
        key: ui::physical_key,
        pointer: ui::pointer_input,
        line: ui::type_line_counted,
        lines_done: ui::lines_done,
        ui_state: desktop::uistate::report,
        ask_secret: ui::ask_secret,
    });
    power::set_sleep_hooks(power::SleepHooks { before_sleep: desktop::before_sleep, after_wake: desktop::after_wake, long_press: desktop::power_menu });
    let back_buffer = Vec::leak(alloc::vec![0u32; fb.stride * fb.height]);
    let term_buffer = Vec::leak(alloc::vec![0u32; fb.stride * fb.height]);
    framebuffer::with_console(|c| c.enable_back_buffer(back_buffer, term_buffer));
    // A start-up picture instead of the boot text (which still goes to the terminal).
    desktop::splash();

    // Leave the firmware's stack so its memory can be reclaimed.
    let stack = paging::alloc_stack(128 * 1024);
    // SAFETY: the new stack is mapped and unused; kernel_main never returns.
    unsafe {
        core::arch::asm!(
            "mov rsp, {stack}",
            "call {main}",
            stack = in(reg) stack.top(),
            main = sym kernel_main,
            options(noreturn)
        )
    }
}

extern "sysv64" fn kernel_main() -> ! {
    syslog::enable();
    net::enable_log(); // the heap is ready: keep a copy of the console for the network
    let fb = framebuffer::with_console(|c| (c.width(), c.height())).unwrap_or((0, 0));
    draw_boot_screen();

    ok("Display", format_args!("{} x {}, back buffer, write-combining", fb.0, fb.1));
    ok("Processor", format_args!("{}", cpu_brand().as_str()));
    let optional_found = sysfiles::OPTIONAL.iter().filter(|&&k| sysfiles::there(k)).count();
    ok("System files", format_args!("{} of {} in \\{}\\ on the {} (+{optional_found} of {} threat lists)", SYS_FOUND.load(Ordering::Relaxed) - optional_found, sysfiles::NAMES.len() - sysfiles::OPTIONAL.len(), sysfiles::DIR, if bootdev::booted().0 { "SSD" } else { "stick" }, sysfiles::OPTIONAL.len()));

    if let Some(line) = bootdev::report() {
        ok("Boot entry", format_args!("{line}"));
    }
    if let Some(line) = safeupdate::report() {
        ok("Update", format_args!("{line}"));
    }
    safeupdate::test_crash(b'2');

    let reclaimed = frames::reclaim_boot_services_memory();
    let (total, managed) = {
        let f = frames::FRAMES.lock();
        (f.total_ram, f.managed)
    };
    ok(
        "Memory",
        format_args!(
            "{} MiB RAM, {} MiB free for us (incl. {} MiB reclaimed from firmware), 32-bit programs: {}",
            total >> 20,
            managed >> 20,
            reclaimed >> 20,
            match frames::wow_bytes() >> 20 {
                0 => alloc::format!("off (no free low memory)"),
                n => alloc::format!("{n} MiB kept for them"),
            }
        ),
    );
    ok(
        "Paging",
        format_args!(
            "own page tables, {} GiB identity mapped, guard pages on stacks",
            IDENTITY_MAPPED.load(Ordering::Relaxed) >> 30
        ),
    );
    {
        let v: Vec<u64> = (1..=1000).collect();
        let sum: u64 = v.iter().sum();
        assert_eq!(sum, 500_500);
    }
    ok("Heap", format_args!("{} MiB kernel heap, Vec and Box working", heap::HEAP_SIZE >> 20));

    let info = match acpi::parse(RSDP.load(Ordering::Relaxed)) {
        Ok(info) => info,
        Err(e) => crash::crash("ACPI tables not usable", format_args!("{e}")),
    };
    ok(
        "ACPI",
        format_args!(
            "{} tables (rev {}), {} CPU threads, {} IO APIC",
            info.oem(),
            info.revision,
            info.cpus.len(),
            info.io_apics.len()
        ),
    );

    apic::init_local(info.local_apic_address);
    smp::register_boot_cpu();
    apic::disable_legacy_pic();
    let inputs: u32 = info.io_apics.iter().map(|io| apic::init_io_apic(io.address)).sum();
    apic::calibrate_timer(time::tsc_per_ms());
    ok(
        "Interrupts",
        format_args!(
            "{} mode, legacy PIC off, {inputs} IO APIC inputs masked",
            if apic::is_x2apic() { "x2APIC" } else { "xAPIC" }
        ),
    );
    ok(
        "Timer",
        format_args!(
            "APIC timer {} kHz, {} Hz tick, TSC {} MHz",
            apic::timer_ticks_per_ms(),
            apic::TIMER_HZ,
            time::tsc_per_ms() / 1000
        ),
    );

    memory::paging::prepare_shared_upper_half();
    sched::init();
    sched::init_cpu(0);
    power::init_idle();
    power::full_speed(0);
    let ids: Vec<u32> = info.cpus.iter().map(|c| c.apic_id).collect();
    let page = TRAMPOLINE_PAGE.load(Ordering::Relaxed);
    let online = if page == 0 {
        tagged!(colors::WARN, "  [warn] ", "no free page below 1 MiB, running on one CPU");
        1
    } else {
        smp::start_all(&ids, page)
    };
    ok("CPU cores", format_args!("{online} of {} online", ids.len()));

    // Prove that exceptions are caught and that we can return from them.
    x86_64::instructions::interrupts::int3();

    #[cfg(feature = "crash-demo")]
    {
        println!("  crash-demo: writing to an unmapped address...");
        // SAFETY: deliberately invalid, to show the page fault crash screen.
        unsafe { (0x7fff_dead_0000 as *mut u64).write_volatile(42) };
    }

    ok("Scheduler", format_args!("preemptive, round robin, threads on all cores"));
    KERNEL_READY_MS.store(time::uptime_ms(), core::sync::atomic::Ordering::Relaxed);
    cprint!(colors::ACCENT, "\n  Kernel ready in {} ms\n", time::uptime_ms());

    prefs::load_early();
    bootanim::start();
    sound::chime();
    freeze::init_cpu(0);
    apic::start_timer();
    safeupdate::start();
    sysupdate::start();
    listsync::start();
    safeupdate::test_crash(b'3');
    drivers::start(info);
    sched::idle_loop()
}

fn ok(what: &str, details: core::fmt::Arguments) {
    tagged!(colors::OK, "  [ ok ] ", "{what:<11} {details}");
    desktop::splash_step(what);
}

/// Make sure we have a high-resolution RGB/BGR mode (at most 1920x1200; the Surface Go
/// panel is 1800x1200) and return where its framebuffer lives.
fn setup_display() -> uefi::Result<FrameBufferInfo> {
    let handle = boot::get_handle_for_protocol::<GraphicsOutput>()?;
    let mut gop = boot::open_protocol_exclusive::<GraphicsOutput>(handle)?;

    let best = gop
        .modes()
        .filter(|m| matches!(m.info().pixel_format(), PixelFormat::Rgb | PixelFormat::Bgr))
        .filter(|m| {
            let (w, h) = m.info().resolution();
            w <= 1920 && h <= 1200
        })
        .max_by_key(|m| {
            let (w, h) = m.info().resolution();
            w * h
        });
    // On the Surface the firmware already runs the panel at its native 1800x1200,
    // and switching to a non-native mode would only blur it, so keep a high-res mode.
    let (_, current_height) = gop.current_mode_info().resolution();
    if let Some(mode) = best.filter(|_| current_height < 1000) {
        gop.set_mode(&mode)?;
    }

    let info = gop.current_mode_info();
    let (width, height) = info.resolution();
    let order = match info.pixel_format() {
        PixelFormat::Rgb => PixelOrder::Rgb,
        PixelFormat::Bgr => PixelOrder::Bgr,
        _ => return Err(Status::UNSUPPORTED.into()),
    };
    let base = gop.frame_buffer().as_mut_ptr() as *mut u32;
    Ok(FrameBufferInfo { base, width, height, stride: info.stride(), order })
}

fn draw_boot_screen() {
    framebuffer::with_console(|c| {
        // Accent bar across the top of the screen.
        let (w, h) = (c.width(), c.height());
        c.fill_rect(0, 0, w, (h / 120).max(4), colors::ACCENT);
        c.set_bold(true);
    });
    println!("\n{OS_NAME}");
    framebuffer::with_console(|c| c.set_bold(false));
    cprint!(colors::DIM, "version {OS_VERSION}, built in Rust for the Surface Go\n\n");
}

/// Timestamp counter ticks per millisecond, measured against the firmware's timer.
fn calibrate_tsc() -> u64 {
    let before = time::rdtsc();
    boot::stall(Duration::from_millis(10));
    (time::rdtsc() - before) / 10
}

/// How long start-up took (shown in the System app).
pub static KERNEL_READY_MS: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// The CPU's marketing name, e.g. "Intel(R) Pentium(R) Gold 4415Y CPU @ 1.60GHz".
pub fn cpu_brand() -> CpuBrand {
    use core::arch::x86_64::__cpuid;
    let mut brand = CpuBrand { bytes: [0; 48] };
    if __cpuid(0x8000_0000).eax >= 0x8000_0004 {
        for (i, leaf) in (0x8000_0002u32..=0x8000_0004).enumerate() {
            let r = __cpuid(leaf);
            for (j, reg) in [r.eax, r.ebx, r.ecx, r.edx].iter().enumerate() {
                brand.bytes[i * 16 + j * 4..][..4].copy_from_slice(&reg.to_le_bytes());
            }
        }
    }
    brand
}

pub struct CpuBrand {
    bytes: [u8; 48],
}

impl CpuBrand {
    pub fn as_str(&self) -> &str {
        let end = self.bytes.iter().position(|&b| b == 0).unwrap_or(48);
        core::str::from_utf8(&self.bytes[..end]).unwrap_or("unknown").trim()
    }
}
