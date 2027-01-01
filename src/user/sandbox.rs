//! The sandbox every Windows program runs in.
//!
//! Already by design (see mod.rs, paging.rs): each program has its own address space
//! in user mode (ring 3); the kernel's memory is mapped supervisor-only, so a program
//! can't read or write it; data pages can't run (NX); the kernel checks every pointer
//! a program hands it (user_range_ok); the CPU stops the kernel from ever running a
//! program's code (SMEP, interrupts.rs); a program can only end its own threads.
//!
//! Added here, per program, limited to begin with:
//! - Files: C:\ is the program's own private folder on the stick
//!   (\AppData\<name>\), unless the person allows "files on the USB stick". Even then
//!   the OS's own files (\EFI, \ZARUS, *.BIN in the top folder) can't be changed,
//!   and the *.BIN files (keys, accounts, settings) can't be read.
//! - Internet: no sockets or name lookups unless allowed.
//! - Memory: at most APP_MEMORY_LIMIT (paging.rs); threads: MAX_THREADS (threads.rs).
//!
//! The person decides in the privacy question (Allow Once, Allow Always, Don't Allow)
//! or in Settings > Privacy (`privacy set NAME.exe internet|files always|ask|denied`).
//! The answer holds for the rest of the run (Allow Once: this run only).

use super::with_process;
use alloc::collections::BTreeMap;
use alloc::string::String;
use spin::Mutex;
use x86_64::instructions::interrupts;

/// Per process: 0 not asked yet, 1 allowed, 2 refused; [internet, files, protected folders].
pub type Answers = [u8; 3];
static ANSWERS: Mutex<BTreeMap<u64, Answers>> = Mutex::new(BTreeMap::new());

/// Setup programs an install is running: pid -> (the setup file on the stick, the
/// folder it installs into, e.g. "Apps\\Hello Test"). A setup program sees its private
/// folder as C:\\ like any program (so what it puts in Start menus, temp folders and
/// so on stays there), plus its own file to read and its install folder to fill. It
/// is never asked about the whole stick.
/// (setup file, install folder, private folder): a helper program a setup starts
/// (Inno Setup's setup.tmp) gets the same three.
static SETUPS: Mutex<BTreeMap<u64, (String, String, String)>> = Mutex::new(BTreeMap::new());

pub fn set_setup(pid: u64, file: &str, dir: &str, jail: &str) {
    interrupts::without_interrupts(|| SETUPS.lock().insert(pid, (String::from(file), String::from(dir), String::from(jail))));
}

/// The calling program's (setup file, install folder) if an install runs it.
pub fn setup() -> Option<(String, String)> {
    setup_all().map(|(f, d, _)| (f, d))
}

/// As setup(), with the private folder.
pub fn setup_all() -> Option<(String, String, String)> {
    let pid = with_process(|p| p.pid)?;
    interrupts::without_interrupts(|| SETUPS.lock().get(&pid).cloned())
}

fn ask(dev: u8) -> bool {
    // The browser engine's helpers: what they are says what they may do.
    use crate::nt::lock::{Lock, mine};
    match mine() {
        Lock::None => {}
        Lock::Network if dev == crate::privacy::NETWORK => {}
        _ => return dev != crate::privacy::NETWORK && dev != crate::privacy::FILES && dev != crate::privacy::PROTECTED,
    }
    let Some((pid, name)) = with_process(|p| (p.pid, p.name.clone())) else {
        return true; // the shell itself (not a program)
    };
    if (dev == crate::privacy::FILES || dev == crate::privacy::PROTECTED) && setup().is_some() {
        return false;
    }
    let k = (dev - crate::privacy::NETWORK) as usize;
    if let Some(a) = interrupts::without_interrupts(|| ANSWERS.lock().get(&pid).map(|a| a[k])).filter(|&a| a != 0) {
        return a == 1;
    }
    // Only one question at a time per program (several threads may ask at once).
    static ASKING: Mutex<()> = Mutex::new(());
    let _one = ASKING.lock();
    if let Some(a) = interrupts::without_interrupts(|| ANSWERS.lock().get(&pid).map(|a| a[k])).filter(|&a| a != 0) {
        return a == 1;
    }
    let ok = match crate::privacy::request(&name, dev) {
        Ok(how) => {
            crate::privacy::note_use(&name, dev, how);
            true
        }
        Err(e) => {
            crate::println!("{e}");
            false
        }
    };
    interrupts::without_interrupts(|| ANSWERS.lock().entry(pid).or_default()[k] = if ok { 1 } else { 2 });
    ok
}

/// May the calling program use the internet?
pub fn network() -> bool {
    ask(crate::privacy::NETWORK)
}

/// May the calling program change files in the protected folders (ransom.rs)?
pub fn protected() -> bool {
    ask(crate::privacy::PROTECTED)
}

/// The calling program's private folder on the stick (`AppData\<name>`), or None when
/// it may use the whole stick (or the caller isn't a program).
pub fn jail() -> Option<String> {
    with_process(|p| p.pid)?;
    if ask(crate::privacy::FILES) {
        return None;
    }
    jail_name()
}

/// The private folder, whatever the person allowed.
pub fn private_folder() -> Option<String> {
    let j = jail_name()?;
    super::files::ensure_folder(&j);
    Some(j)
}

/// Like jail(), without asking: the private folder unless the whole stick was
/// already allowed for this run.
pub fn jail_quiet() -> Option<String> {
    let pid = with_process(|p| p.pid)?;
    let k = (crate::privacy::FILES - crate::privacy::NETWORK) as usize;
    if interrupts::without_interrupts(|| ANSWERS.lock().get(&pid).map(|a| a[k])) == Some(1) {
        return None;
    }
    let j = jail_name()?;
    super::files::ensure_folder(&j);
    Some(j)
}

/// The caller's answers so far (a program it starts shares them: same questions,
/// same person, so they aren't asked again).
pub fn answers() -> Answers {
    let Some(pid) = with_process(|p| p.pid) else { return [0; 3] };
    interrupts::without_interrupts(|| ANSWERS.lock().get(&pid).copied()).unwrap_or([0; 3])
}

/// Give program `pid` the answers its starter had (see answers()).
pub fn share_answers(pid: u64, a: Answers) {
    if a != [0; 3] {
        interrupts::without_interrupts(|| ANSWERS.lock().insert(pid, a));
    }
}

fn jail_name() -> Option<String> {
    if let Some((_, _, j)) = setup_all() {
        return Some(j);
    }
    let name = with_process(|p| p.name.clone())?;
    let stem = name.rsplit(['\\', '/']).next().unwrap_or(&name);
    let stem = stem.strip_suffix(".exe").or_else(|| stem.strip_suffix(".EXE")).unwrap_or(stem);
    let stem: String = stem.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ' ' | '.')).take(40).collect();
    let stem = if stem.is_empty() { String::from("app") } else { stem };
    Some(alloc::format!("AppData\\{stem}"))
}

/// The guard stopped this program: no more changes to protected folders this run.
pub fn refuse_protected(pid: u64) {
    let k = (crate::privacy::PROTECTED - crate::privacy::NETWORK) as usize;
    interrupts::without_interrupts(|| ANSWERS.lock().entry(pid).or_default()[k] = 2);
}

pub fn process_ended(pid: u64) {
    interrupts::without_interrupts(|| ANSWERS.lock().remove(&pid));
    interrupts::without_interrupts(|| SETUPS.lock().remove(&pid));
}
