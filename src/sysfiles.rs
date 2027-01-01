//! System files kept beside the kernel on the boot stick, in `\ZARUS\`: chip
//! firmware, the start-up animation and the test apps. Read once by the UEFI
//! firmware's own file system before we take over (so they are there from the first
//! instant, before our USB driver runs), into memory that stays ours. The programs among
//! them (`LATER`) are only looked for then, and read when one is opened.
//!
//! A missing file only turns its feature off (Wi-Fi says its firmware is missing,
//! no animation, ...). `update` brings new or changed ones from the PC.

use core::sync::atomic::{AtomicU64, Ordering};

/// The folder on the stick, and its files (8.3 names: our FAT code writes short names).
pub const DIR: &str = "ZARUS";
pub const ANIM: usize = 0;
pub const WIFI_FW: usize = 1;
pub const WIFI_BOARD2: usize = 2;
pub const WIFI_BOARD: usize = 3;
pub const BT_PATCH: usize = 4;
pub const BT_NVM: usize = 5;
pub const MSVCRT: usize = 6;
pub const HELLO: usize = 7;
pub const CTEST: usize = 8;
pub const USER32: usize = 9;
pub const WINTEST: usize = 10;
/// The tracker list (firewall.rs): names that never resolve.
pub const TRACKERS: usize = 11;
/// Threat lists (firewall.rs), fetched by `python tools/zarus.py feeds`.
pub const THREATIP: usize = 12;
pub const THREATDN: usize = 13;
/// Exception-handling test programs (apps/cxxtest: C++ throw/catch; apps/sehtest: C
/// __try/__except and processor faults).
pub const CXXTEST: usize = 14;
pub const SEHTEST: usize = 15;
/// Trusted root certificate authorities for Windows programs (src/nt/certs.rs).
pub const CACERTS: usize = 16;
/// Known-malware file fingerprints (malscan.rs), fetched by `zarus.py feeds`.
pub const MALHASH: usize = 17;
/// Extra trusted authorities the owner added (a company's or a test server's own CA),
/// PEM. Trusted by every Windows program, Chromium browsers included (certs.rs). Put
/// on the stick by hand; the PC's tools don't send it.
pub const LOCALCA: usize = 18;
/// Malware pattern rules (apps/scanner), made by `zarus.py rules`.
pub const RULES: usize = 19;
/// The Draw app's program (apps/draw, shown by drawapp.rs).
pub const DRAW: usize = 20;
/// The start-up tune (sound.rs), made by tools/chime/mktunes.py.
pub const CHIME: usize = 21;
/// Zarus OS's own browser, the app (apps/browser). Not in every copy: store::there.
pub const BROWSER: usize = 22;
/// The Text Editor's program (apps/editor, shown by editapp.rs).
pub const EDITOR: usize = 23;
/// Publishers the owner's Windows PC trusts for signing programs (apps/scanner), copied
/// from its certificate store by the PC's tools on every publish.
pub const CODEROOT: usize = 24;
/// The program of Music (apps/player, shown by musicapp.rs).
pub const PLAYER: usize = 25;
/// The words the on-screen keyboards suggest (typing.rs), made by tools/mkwords.py.
pub const WORDS: usize = 26;
/// The Gallery's program (apps/gallery, shown by galleryapp.rs).
pub const GALLERY: usize = 27;
/// The malware scanner's program (apps/scanner, asked by user/scanner.rs).
pub const SCANNER: usize = 28;
/// Face ID's networks, a program (apps/faceid, asked by user/faceprog.rs).
pub const FACEID: usize = 29;
/// zStore's program (apps/store, shown by storeapp.rs).
pub const STORE: usize = 30;
/// The program of Files (apps/files, shown by filesapp.rs).
pub const FILES: usize = 31;
/// Settings' window (apps/settings).
pub const SETTINGS: usize = 32;
/// What fetches new versions of the system (apps/updater, asked by user/getprog.rs).
pub const UPDATER: usize = 33;
/// The cameras' driver, a program (apps/camdrv, asked by user/camprog.rs).
pub const CAMDRV: usize = 34;
/// Wine's DLLs, for Windows programs: the first of them stands for all. People get them from
/// zStore (store.rs `wine_dir`); a system set up from a PC may have its own.
pub const WINE: usize = 35;
/// Files that may be missing without anything being wrong (threat lists before the
/// first `zarus.py feeds`; certificates before the PC's tools know them; the test programs,
/// which the image for everybody comes without).
pub const OPTIONAL: [usize; 26] = [HELLO, CTEST, WINTEST, CXXTEST, SEHTEST, THREATIP, THREATDN, CACERTS, MALHASH, LOCALCA, RULES, CHIME, BROWSER, EDITOR, CODEROOT, PLAYER, WORDS, GALLERY, SCANNER, FACEID, STORE, FILES, SETTINGS, UPDATER, CAMDRV, WINE];
pub const NAMES: [&str; 36] = ["ANIM.BIN", "WIFIFW.BIN", "WIFIBRD2.BIN", "WIFIBRD.BIN", "BTPATCH.BIN", "BTNVM.BIN", "MSVCRT.DLL", "HELLO.EXE", "CTEST.EXE", "USER32.DLL", "WINTEST.EXE", "TRACKERS.TXT", "THREATIP.TXT", "THREATDN.TXT", "CXXTEST.EXE", "SEHTEST.EXE", "CACERTS.PEM", "MALHASH.BIN", "LOCALCA.PEM", "RULES.BIN", "DRAW.EXE", "CHIME.WAV", "BROWSER.EXE", "EDITOR.EXE", "CODEROOT.BIN", "PLAYER.EXE", "WORDS.BIN", "GALLERY.EXE", "SCANNER.EXE", "FACEID.EXE", "STORE.EXE", "FILES.EXE", "SETTINGS.EXE", "UPDATER.EXE", "CAMDRV.EXE", "WINE\\NTDLL.DLL"];

/// Programs: nothing needs them before someone opens one. Most of the folder's size, and
/// the test programs are never read at all.
const LATER: [usize; 20] = [MSVCRT, HELLO, CTEST, USER32, WINTEST, CXXTEST, SEHTEST, DRAW, BROWSER, EDITOR, PLAYER, GALLERY, SCANNER, FACEID, STORE, FILES, SETTINGS, UPDATER, CAMDRV, WINE];

/// Where file `k` is in memory (0: not read), and how long it is (0: there is none).
static ADDR: [AtomicU64; NAMES.len()] = [const { AtomicU64::new(0) }; NAMES.len()];
static LEN: [AtomicU64; NAMES.len()] = [const { AtomicU64::new(0) }; NAMES.len()];

/// PREFS.TXT (prefs.rs) as it was at start-up, for the few choices needed before our own
/// drivers can read the disk.
static PREFS: spin::Once<&'static [u8]> = spin::Once::new();
/// STORE.TXT (store.rs) as it was at start-up: which apps are here, for the dock.
static STORE_TXT: spin::Once<&'static [u8]> = spin::Once::new();

/// Before ExitBootServices: read the files into LOADER_DATA pages (ours to keep; the frame
/// allocator only takes free memory), or only look how long they are (`LATER`). Returns how
/// many were found.
pub fn load_from_firmware() -> usize {
    use uefi::boot;
    use uefi::proto::media::file::Directory;
    let Ok(mut fs) = boot::get_image_file_system(boot::image_handle()) else { return 0 };
    let Ok(mut root) = fs.open_volume() else { return 0 };
    let read = |root: &mut Directory, parts: &[&str], later: bool| {
        let mut path = [0u8; 40];
        let mut n = 0;
        for b in parts.iter().flat_map(|p| p.bytes()) {
            path[n] = b;
            n += 1;
        }
        let path = core::str::from_utf8(&path[..n]).ok()?;
        if later { size_from_firmware(root, path).map(|n| (0, n)) } else { read_from_firmware(root, path).map(|d| (d.as_ptr() as u64, d.len())) }
    };
    let folder = crate::oldnames::system_folder(&mut root);
    let mut found = 0;
    // After an update that didn't work out, the files it replaced are still in \ZARUS\OLD.
    let old = crate::safeupdate::old_files_first();
    for (k, name) in NAMES.iter().enumerate() {
        let later = LATER.contains(&k);
        let kept = if old { read(&mut root, &["\\", folder, "\\", crate::safeupdate::OLD, "\\", name], later) } else { None };
        if let Some((at, len)) = kept.or_else(|| read(&mut root, &["\\", folder, "\\", name], later)) {
            ADDR[k].store(at, Ordering::Relaxed);
            LEN[k].store(len as u64, Ordering::Relaxed);
            found += 1;
        }
    }
    if let Some((at, n)) = read(&mut root, &["\\", folder, "\\STORE.TXT"], false) {
        // SAFETY: LOADER_DATA pages nobody else uses, never freed.
        STORE_TXT.call_once(|| unsafe { core::slice::from_raw_parts(at as *const u8, n) });
    }
    if let Some(p) = read_from_firmware(&mut root, "\\PREFS.TXT") {
        PREFS.call_once(|| p);
    }
    found
}

/// How long the file at `path` is (None: missing or empty).
fn size_from_firmware(root: &mut uefi::proto::media::file::Directory, path: &str) -> Option<usize> {
    use uefi::proto::media::file::{File, FileAttribute, FileMode, RegularFile};
    let mut wide = [0u16; 40];
    let p16 = uefi::CStr16::from_str_with_buf(path, &mut wide).ok()?;
    let mut f = root.open(p16, FileMode::Read, FileAttribute::empty()).ok()?.into_regular_file()?;
    f.set_position(RegularFile::END_OF_FILE).ok()?;
    f.get_position().ok().map(|n| n as usize).filter(|&n| n != 0)
}

pub(crate) fn read_from_firmware(root: &mut uefi::proto::media::file::Directory, path: &str) -> Option<&'static [u8]> {
    use uefi::boot::{self, AllocateType, MemoryType};
    use uefi::proto::media::file::{File, FileAttribute, FileMode, RegularFile};
    let mut wide = [0u16; 40];
    let p16 = uefi::CStr16::from_str_with_buf(path, &mut wide).ok()?;
    let mut f = root.open(p16, FileMode::Read, FileAttribute::empty()).ok()?.into_regular_file()?;
    f.set_position(RegularFile::END_OF_FILE).ok()?;
    let size = f.get_position().unwrap_or(0) as usize;
    if size == 0 || size > 64 << 20 || f.set_position(0).is_err() {
        return None;
    }
    let mem = boot::allocate_pages(AllocateType::AnyPages, MemoryType::LOADER_DATA, size.div_ceil(4096)).ok()?;
    // SAFETY: freshly allocated pages, `size` bytes long, ours from now on.
    let buf: &'static mut [u8] = unsafe { core::slice::from_raw_parts_mut(mem.as_ptr(), size) };
    let mut got = 0;
    while got < size {
        match f.read(&mut buf[got..]) {
            Ok(0) | Err(_) => break,
            Ok(r) => got += r,
        }
    }
    (got == size).then_some(buf)
}

/// STORE.TXT as it was at start-up.
pub fn store_at_start() -> &'static [u8] {
    STORE_TXT.get().copied().unwrap_or(&[])
}

/// PREFS.TXT as it was at start-up.
pub fn prefs() -> &'static [u8] {
    PREFS.get().copied().unwrap_or(&[])
}

/// Is there a file `k`?
pub fn there(k: usize) -> bool {
    LEN[k].load(Ordering::Relaxed) != 0
}

/// File `k` (None: missing on the stick). The first time, one of `LATER` is read from the
/// disk, which takes a moment; after that it stays in memory.
pub fn get(k: usize) -> Option<&'static [u8]> {
    if ADDR[k].load(Ordering::SeqCst) == 0 && there(k) && LATER.contains(&k) {
        read_later(k);
    }
    let (a, n) = (ADDR[k].load(Ordering::SeqCst), LEN[k].load(Ordering::SeqCst));
    // SAFETY: set once at start-up to LOADER_DATA pages nobody else uses; never freed.
    (a != 0 && n != 0).then(|| unsafe { core::slice::from_raw_parts(a as *const u8, n as usize) })
}

fn read_later(k: usize) {
    let size = LEN[k].load(Ordering::SeqCst) as usize;
    let old = alloc::format!("{DIR}\\{}\\{}", crate::safeupdate::OLD, NAMES[k]);
    let new = alloc::format!("{DIR}\\{}", NAMES[k]);
    // Back from an update that didn't work out: ours is the old one, until that is put back
    // over the new one (it may be on its way just now, hence a second look).
    let from: &[&str] = if crate::safeupdate::old_files_first() { &[&old, &new, &old, &new] } else { &[&new] };
    for path in from {
        match crate::fat::stick_volume().and_then(|v| v.read_path(path)) {
            Ok(Some(d)) if d.len() == size => {
                crate::serial_log!("[sys] {path} read ({} KiB)", size / 1024);
                return replace_with(k, d);
            }
            Ok(Some(d)) => crate::println!("[sys] {path} is {} bytes long, not {size}", d.len()),
            Ok(None) => {}
            Err(e) => crate::println!("[sys] {path} can't be read: {e}"),
        }
    }
}

/// File `k` changed on the stick while running (an update that didn't need a
/// restart): later `get`s see the new copy. The old copy stays in memory (callers
/// may still hold it).
pub fn replace(k: usize, data: alloc::vec::Vec<u8>) {
    if LATER.contains(&k) {
        // The disk has the new one: read when it is next asked for.
        ADDR[k].store(0, Ordering::SeqCst);
        LEN[k].store(data.len() as u64, Ordering::SeqCst);
    } else {
        replace_with(k, data);
    }
    if matches!(k, RULES | CODEROOT | SCANNER) {
        crate::user::scanner::lists_changed();
    }
    if k == FACEID {
        crate::user::faceprog::FACE.changed();
    }
    if k == UPDATER {
        crate::user::getprog::GET.changed();
    }
    if k == CAMDRV {
        crate::user::camprog::changed();
    }
}

fn replace_with(k: usize, data: alloc::vec::Vec<u8>) {
    let data: &'static mut [u8] = alloc::boxed::Box::leak(data.into_boxed_slice());
    LEN[k].store(0, Ordering::SeqCst);
    ADDR[k].store(data.as_ptr() as u64, Ordering::SeqCst);
    LEN[k].store(data.len() as u64, Ordering::SeqCst);
}

/// Files whose new copy only takes effect at the next start (chip firmware is
/// loaded into the chips once).
pub fn needs_restart(k: usize) -> bool {
    matches!(k, WIFI_FW | WIFI_BOARD2 | WIFI_BOARD | BT_PATCH | BT_NVM)
}

/// The same as `get`, empty when missing.
pub fn bytes(k: usize) -> &'static [u8] {
    get(k).unwrap_or(&[])
}

/// CRC-32 (the zlib one), to tell whether the PC has a newer copy.
pub fn crc32(data: &[u8]) -> u32 {
    crc32_more(0, data)
}

/// The CRC-32 of what gave `crc` (0: nothing yet) with `data` after it.
fn crc32_more(crc: u32, data: &[u8]) -> u32 {
    let mut c = !crc;
    for &b in data {
        c ^= b as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
        }
    }
    !c
}

/// Is file `k` `size` bytes long with this CRC-32? Looks at the disk for one that isn't in memory.
pub fn same(vol: &crate::fat::Volume, k: usize, size: usize, crc: u32) -> bool {
    if ADDR[k].load(Ordering::SeqCst) == 0 {
        return there(k) && same_on_disk(vol, &alloc::format!("{DIR}\\{}", NAMES[k]), size, crc);
    }
    get(k).is_some_and(|d| d.len() == size && crc32(d) == crc)
}

/// Is the file at `path` on the disk `size` bytes long with this CRC-32? Read in pieces:
/// some system files are too big to hold whole just to look at them.
pub fn same_on_disk(vol: &crate::fat::Volume, path: &str, size: usize, crc: u32) -> bool {
    let Ok((_, Some(e))) = vol.lookup(path) else { return false };
    if e.is_dir || e.size as usize != size {
        return false;
    }
    let mut buf = alloc::vec![0u8; size.min(1 << 20)];
    let (mut at, mut c) = (0, 0);
    while at < size {
        match vol.read_file_range(e.first, size as u64, at as u64, &mut buf) {
            Ok(n) if n > 0 => {
                c = crc32_more(c, &buf[..n]);
                at += n;
            }
            _ => return false,
        }
    }
    c == crc
}

/// Shell `sysfiles`: which files were found and their sizes.
pub fn info() {
    for (k, name) in NAMES.iter().enumerate() {
        if there(k) && ADDR[k].load(Ordering::SeqCst) == 0 {
            crate::println!("  \\{DIR}\\{name}: {} KiB, read when it is opened", LEN[k].load(Ordering::SeqCst) / 1024);
            continue;
        }
        match get(k) {
            Some(d) => crate::println!("  \\{DIR}\\{name}: {} KiB, crc {:08x}", d.len() / 1024, crc32(d)),
            None => crate::println!("  \\{DIR}\\{name}: missing"),
        }
    }
    // Wine's DLLs are read from the stick when a program needs them, not at start-up.
    let dir = crate::store::wine_dir();
    let wine = crate::fat::stick_volume().ok().and_then(|v| {
        let count = |path: &str| -> Option<(usize, u64)> {
            let (_, e) = v.lookup(path).ok()?;
            let list = v.list_dir(e?.first).ok()?;
            let files: alloc::vec::Vec<_> = list.iter().filter(|e| !e.is_dir).collect();
            Some((files.len(), files.iter().map(|e| e.size as u64).sum()))
        };
        let (a, sa) = count(&dir)?;
        let (b, sb) = count(&alloc::format!("{dir}\\NLS")).unwrap_or((0, 0));
        Some((a + b, sa + sb))
    });
    match wine {
        Some((n, size)) => crate::println!("  \\{dir}: {n} files, {} KiB (Wine's DLLs, for `wine NAME.EXE`)", size / 1024),
        None => crate::println!("  Wine's DLLs: missing (Windows programs in zStore, or `zarus.py wine` on the PC, then cycle)"),
    }
}
