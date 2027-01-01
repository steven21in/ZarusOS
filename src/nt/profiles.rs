//! Launch profiles: programs we know need Wine and particular start options here.
//!
//! Chromium browsers (Brave, Chrome) run on Wine in one process for now, drawing with
//! GDI on the processor:
//! - `--single-process --no-sandbox`: each extra process would load the 350 MB
//!   chrome.dll again (minutes each), and the Chromium sandbox needs job objects and
//!   restricted tokens we don't have yet. Our own sandbox still jails the program.
//! - `--disable-gpu --disable-software-rasterizer --disable-gpu-compositing`: no
//!   Direct3D here, and Brave ships no ANGLE (libEGL/libGLESv2) DLLs.
//! - `--disable-direct-composition`: the Windows 11 path wants DXGI swap chains;
//!   without it Chromium paints with plain BitBlt.
//! - `--optimization-guide-performance-class=2`: skips the device-class probe that
//!   starts the on-device AI service, which can't run inside a single process.

use alloc::string::String;

const CHROMIUM: &str = "--single-process --no-sandbox --disable-gpu --disable-software-rasterizer \
--disable-gpu-compositing --disable-direct-composition --optimization-guide-performance-class=2 --no-first-run";

/// Start options for program file `name` ("brave.exe"), if it has a profile.
fn options(name: &str) -> Option<&'static str> {
    let n = name.rsplit(['\\', '/']).next().unwrap_or(name).to_ascii_lowercase();
    match n.as_str() {
        "brave.exe" | "chrome.exe" => Some(CHROMIUM),
        _ => None,
    }
}

/// Whether program file `name` is a web browser we know (Brave, Chrome).
pub fn is_browser(name: &str) -> bool {
    options(name).is_some()
}

/// Whether program file `name` must run on Wine (it needs more of Windows than our
/// own kernel32 layer has).
pub fn needs_wine(name: &str) -> bool {
    options(name).is_some()
}

/// Whether program file `name` starts with its files kept in its private folder
/// (AppData\\NAME) rather than asking for the whole stick: browsers keep their profile
/// there and need nothing else.
pub fn private_files(name: &str) -> bool {
    options(name).is_some()
}

/// Whether program file `name` carries its own trusted root certificates (Chromium's
/// Chrome Root Store), so Wine's store needs none of ours (certs.rs).
pub fn own_roots(name: &str) -> bool {
    options(name).is_some()
}

/// Whether program file `name` is refused its crash-report helper (Chromium's
/// crashpad handler). Without it Chromium logs that it can't register and goes on.
/// The helper hung Brave's start now and then: Brave waits for its answer on a pipe,
/// and the helper waited on a handle it no longer had. It also costs a process, and
/// would only send crash reports to the browser maker.
pub fn no_crash_handler(name: &str) -> bool {
    options(name).is_some()
}

/// `args` with the profile's start options in front (each one only if the user didn't
/// give it already).
pub fn with_options(name: &str, args: &str) -> String {
    let mut out = String::new();
    if let Some(opts) = options(name) {
        for o in opts.split(' ') {
            let key = o.split('=').next().unwrap_or(o);
            if !args.split(' ').any(|a| a.split('=').next() == Some(key)) {
                out.push_str(o);
                out.push(' ');
            }
        }
    }
    out.push_str(args.trim());
    String::from(out.trim_end())
}
