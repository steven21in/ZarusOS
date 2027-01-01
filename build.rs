//! Puts the version (top of WHATSNEW.txt) and the build (which commit, from when) into
//! the kernel, for Settings > About, and the fingerprints of our own programs (apps/bin),
//! which malscan.rs knows them by.

extern crate alloc;

use std::process::Command;

#[allow(dead_code)]
#[path = "apps/common/src/crypto.rs"]
mod crypto;

fn git(args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).output().ok().filter(|o| o.status.success())?;
    Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=WHATSNEW.txt");
    println!("cargo:rerun-if-changed=src");
    println!("cargo:rerun-if-changed=Cargo.lock");
    // Every commit, checkout and pull writes a line there.
    if let Some(log) = git(&["rev-parse", "--git-path", "logs/HEAD"]).filter(|p| std::path::Path::new(p).exists()) {
        println!("cargo:rerun-if-changed={log}");
    }
    println!("cargo:rerun-if-changed=apps/bin");
    let mut own: Vec<_> = std::fs::read_dir("apps/bin").expect("apps/bin").map(|e| e.expect("apps/bin").path()).filter(|p| p.extension().is_some_and(|e| e == "exe")).collect();
    own.sort();
    let own: Vec<_> = own.iter().map(|p| crypto::sha256(&std::fs::read(p).expect("a program in apps/bin"))).collect();
    let out = std::path::Path::new(&std::env::var("OUT_DIR").expect("OUT_DIR")).join("own.rs");
    std::fs::write(out, format!("/// SHA-256 of our own programs, as this kernel was built with them.\nstatic OWN: [[u8; 32]; {}] = {own:?};\n", own.len())).expect("own.rs");

    let news = std::fs::read_to_string("WHATSNEW.txt").expect("WHATSNEW.txt");
    let version = news.lines().find(|l| l.starts_with(|c: char| c.is_ascii_digit())).and_then(|l| l.split_whitespace().next());
    println!("cargo:rustc-env=OS_VERSION={}", version.expect("WHATSNEW.txt has no version line like \"0.3  2026-12-23\""));

    // The versions of zStore's apps that come with the system (src/store.rs). One whose code
    // isn't here doesn't.
    for app in ["draw", "editor", "player", "browser"] {
        let file = format!("apps/{app}/Cargo.toml");
        println!("cargo:rerun-if-changed={file}");
        let toml = std::fs::read_to_string(&file).unwrap_or_default();
        let version = toml.lines().find_map(|l| l.strip_prefix("version = \"")?.strip_suffix('"')).unwrap_or("0");
        println!("cargo:rustc-env={}_VERSION={version}", app.to_uppercase());
    }

    // The commit's own time, so that the same code always gets the same build number.
    let time = |f: &str| git(&["show", "-s", "--date", &format!("format-local:{f}"), "--format=%cd", "HEAD"]);
    // Not in a git folder (a source archive): no build number.
    // SAFETY: the only thread.
    unsafe { std::env::set_var("TZ", "UTC") };
    let build = time("%y%m%d.%H%M").unwrap_or_else(|| "unknown".into());
    let date = time("%Y-%m-%d").unwrap_or_default();
    let commit = git(&["rev-parse", "--short=7", "HEAD"]).unwrap_or_else(|| "unknown".into());
    // Files changed since that commit.
    let changed = git(&["status", "--porcelain", "--untracked-files=no"]).is_some_and(|s| !s.is_empty());
    println!("cargo:rustc-env=OS_BUILD={build}{}", if changed { "+" } else { "" });
    println!("cargo:rustc-env=OS_BUILD_DATE={date}");
    println!("cargo:rustc-env=OS_COMMIT={commit}");
}
