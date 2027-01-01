//! Zarus OS's starter: the file the firmware starts (`\EFI\BOOT\BOOTX64.EFI`) once the
//! first update was made with src/safeupdate.rs. It starts one of the two kernels in
//! `\ZARUS\`, as START.TXT says (src/startfile.rs):
//!
//! - normally the good one;
//! - after an update the new one, at most TRIES times. A new kernel that works says so in
//!   START.TXT; one that crashes, hangs or can't even be loaded never does, so the good
//!   one starts again.
//!
//! It stays the same from update to update, so a bad build can't break it, and it only
//! touches START.TXT (and the firmware's BootNext, so a crashed trial comes back here).
//! Without a readable START.TXT it starts whichever kernel it can.
//!
//! A disk without \ZARUS has its kernels in another folder at the top: the one with START.TXT.
//!
//! Build: `cargo build --release` here, then copy target/x86_64-unknown-uefi/release/
//! starter.efi to apps/bin/. With a change, raise the number in MARK, or it isn't replaced.

#![no_std]
#![no_main]

#[path = "../../../src/startfile.rs"]
#[allow(dead_code)] // (the kernel uses the rest)
mod startfile;

use startfile::{FILE, KERNELS, LEN, Phase, State};
use uefi::boot::{self, LoadImageSource, OpenProtocolAttributes, OpenProtocolParams};
use uefi::prelude::*;
use uefi::proto::BootPolicy;
use uefi::proto::device_path::{DevicePath, build};
use uefi::proto::loaded_image::LoadedImage;
use uefi::proto::media::file::{Directory, File, FileAttribute, FileMode, RegularFile};
use uefi::runtime::{self, VariableAttributes, VariableVendor};
use uefi::{CStr16, cstr16};

/// How src/safeupdate.rs recognises this file, and its version.
#[used]
#[unsafe(no_mangle)]
static MARK: [u8; 13] = *b"LZSTARTER=02;";

/// A new kernel that hangs while the firmware is still in charge is restarted after this
/// many seconds (from ExitBootServices on, the kernel watches itself).
const WATCHDOG_S: usize = 120;

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    // Back to the firmware, which goes on with its next boot entry.
    // SAFETY: nothing of ours is used after this.
    let _ = unsafe { boot::exit(boot::image_handle(), Status::ABORTED, 0, core::ptr::null_mut()) };
    loop {
        core::hint::spin_loop();
    }
}

/// The name of the folder with the kernels.
struct Folder {
    name: [u16; 16],
    len: usize,
}

impl Folder {
    fn new(name: &[u16]) -> Option<Folder> {
        let mut f = Folder { name: [0; 16], len: name.len() };
        f.name.get_mut(..name.len())?.copy_from_slice(name);
        Some(f)
    }

    /// `\ZARUS`, or the folder that has START.TXT.
    fn find() -> Folder {
        let mut usual = Folder { name: [0; 16], len: 5 };
        usual.name.iter_mut().zip(b"ZARUS").for_each(|(u, &b)| *u = b as u16);
        with_root(|root| {
            if usual.open(root, FileMode::Read).is_some() {
                return None;
            }
            let mut buf = Aligned([0; 1024]);
            while let Ok(Some(e)) = root.read_entry(&mut buf.0) {
                let name = e.file_name().to_u16_slice();
                if !e.attribute().contains(FileAttribute::DIRECTORY) || name.first() == Some(&(b'.' as u16)) {
                    continue;
                }
                // (Opening a file doesn't disturb where the list is.)
                if let Some(f) = Folder::new(name).filter(|f| f.open(root, FileMode::Read).is_some()) {
                    return Some(f);
                }
            }
            None
        })
        .unwrap_or(usual)
    }

    /// `\FOLDER\<name>` for the firmware.
    fn path<'a>(&self, name: &str, buf: &'a mut [u16; 40]) -> Option<&'a CStr16> {
        const SLASH: u16 = b'\\' as u16;
        let mut n = 0;
        for c in [SLASH].into_iter().chain(self.name[..self.len].iter().copied()).chain([SLASH]).chain(name.bytes().map(u16::from)).chain([0]) {
            *buf.get_mut(n)? = c;
            n += 1;
        }
        CStr16::from_u16_with_nul(&buf[..n]).ok()
    }

    fn open(&self, root: &mut Directory, mode: FileMode) -> Option<RegularFile> {
        let mut buf = [0u16; 40];
        root.open(self.path(FILE, &mut buf)?, mode, FileAttribute::empty()).ok()?.into_regular_file()
    }
}

/// What the firmware writes a folder's entries to.
#[repr(align(8))]
struct Aligned([u8; 1024]);

fn with_root<R>(f: impl FnOnce(&mut Directory) -> Option<R>) -> Option<R> {
    let mut fs = boot::get_image_file_system(boot::image_handle()).ok()?;
    let mut root = fs.open_volume().ok()?;
    f(&mut root)
}

fn read_state(folder: &Folder) -> Option<State> {
    with_root(|root| {
        let mut b = [0u8; LEN];
        let n = folder.open(root, FileMode::Read)?.read(&mut b).ok()?;
        State::parse(&b[..n])
    })
}

/// Write the state over the old one. True only if it reads back the same.
fn write_state(folder: &Folder, s: State) -> bool {
    let done = with_root(|root| {
        let mut f = folder.open(root, FileMode::ReadWrite)?;
        f.write(&s.encode()).ok()?;
        f.flush().ok()
    });
    done.is_some() && read_state(folder) == Some(s)
}

/// The firmware starts this same entry next time too, whatever its boot order says: a
/// trial that crashes must come back here.
fn come_back() {
    let mut cur = [0u8; 2];
    let vendor = VariableVendor::GLOBAL_VARIABLE;
    if runtime::get_variable(cstr16!("BootCurrent"), &vendor, &mut cur).is_ok() {
        let attrs = VariableAttributes::NON_VOLATILE | VariableAttributes::BOOTSERVICE_ACCESS | VariableAttributes::RUNTIME_ACCESS;
        let _ = runtime::set_variable(cstr16!("BootNext"), &vendor, attrs, &cur);
    }
}

/// Start kernel `k`. Returns only if it couldn't be loaded or gave up.
fn start(folder: &Folder, k: usize) {
    let run = || -> Option<()> {
        let device = boot::open_protocol_exclusive::<LoadedImage>(boot::image_handle()).ok()?.device()?;
        let mut name = [0u16; 40];
        let file = build::media::FilePath { path_name: folder.path(KERNELS[k], &mut name)? };
        let mut buf = [core::mem::MaybeUninit::uninit(); 1024];
        let image = {
            // SAFETY: only read, and closed before anything else runs.
            let dp = unsafe {
                boot::open_protocol::<DevicePath>(
                    OpenProtocolParams { handle: device, agent: boot::image_handle(), controller: None },
                    OpenProtocolAttributes::GetProtocol,
                )
            }
            .ok()?;
            let mut b = build::DevicePathBuilder::with_buf(&mut buf);
            for node in dp.node_iter() {
                b = b.push(&node).ok()?;
            }
            let full = b.push(&file).ok()?.finalize().ok()?;
            boot::load_image(boot::image_handle(), LoadImageSource::FromDevicePath { device_path: full, boot_policy: BootPolicy::ExactMatch }).ok()?
        };
        let _ = boot::set_watchdog_timer(WATCHDOG_S, 0x1_0000, None);
        let _ = boot::start_image(image);
        None
    };
    run();
}

#[entry]
fn main() -> Status {
    let folder = &Folder::find();
    let mut state = read_state(folder).unwrap_or(State { good: 0, phase: Phase::Idle, left: 0 });
    if state.phase == Phase::Trial {
        if state.left > 0 {
            // Counted before it starts: whatever happens then, this try is used up. If it
            // can't be counted, it could go on for ever, so no try.
            state.left -= 1;
            if write_state(folder, state) {
                come_back();
                start(folder, 1 - state.good);
            }
        }
        state.phase = Phase::Failed;
        write_state(folder, state);
    }
    start(folder, state.good);
    // The good one is damaged: better the other than nothing.
    start(folder, 1 - state.good);
    let _ = uefi::system::with_stdout(|out| out.output_string(cstr16!("Zarus OS can't be started: neither kernel in \\ZARUS\\ could be loaded.\r\nStart from the USB stick (Volume Down + Power) to repair it.\r\n")));
    boot::stall(core::time::Duration::from_secs(10));
    Status::LOAD_ERROR
}
