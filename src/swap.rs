//! Swap: when memory runs low, pages that Windows programs haven't used for a
//! while move out to a swap file on the USB stick, and come back the moment the
//! program touches them again.
//!
//! - The file is SWAP.BIN in the stick's top folder (programs can't read *.BIN there).
//!   Its clusters are reserved without being written (fat::reserve_root_file), and
//!   pages go straight to their blocks. Never on the internal SSD (the owner's choice:
//!   it may hold data worth keeping).
//! - Every page is encrypted (AES-128 in counter mode) with a key made at start-up and
//!   kept only in memory, so what lands on the stick is unreadable, even to someone
//!   who takes the stick, and worthless after a restart.
//! - A page moved out has its page-table entry not present, marked with MARK, holding
//!   its slot and a write number (bits 12..31 slot, 32..51 write number) and keeping
//!   its rights (writable, user, no-execute) for the way back.
//! - It is for Windows programs, which can't be closed: nobody knows what they have unsaved.
//!   Zarus OS's own apps and the browser are closed instead (memkeep.rs), except one with
//!   unsaved work. The program not seen for the longest time (resting.rs) comes first.
//! - What goes is what a program didn't use for UNUSED_MS, also while it runs or is on
//!   screen: the processor marks each page it uses, and that mark is taken off at each look.
//! - They are moved while their address space is "frozen": none of their threads may start
//!   until it is done (sched.rs), and no processor still has it loaded, so no stale TLB
//!   entry can write to a page after it left. It is done in short parts, so that a program
//!   shown meanwhile goes on at once. Window pictures (the GUI area) always stay.
//! - Coming back: the page fault handler (interrupts.rs) and the kernel's checks of
//!   program memory (paging::user_range_ok) call `swap_in`.
//!
//! Shell: `swap` (status), `swap on [MiB]`, `swap out NAME` (move a program out now,
//! for testing).

use crate::memory::paging;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use spin::Mutex;
use x86_64::instructions::interrupts;

/// Page-table bit 9 (free for the OS): "this page is in the swap file".
pub const MARK: u64 = 1 << 9;
const PRESENT: u64 = 1;
const WRITABLE: u64 = 1 << 1;
const USER: u64 = 1 << 2;
const ACCESSED: u64 = 1 << 5;
const NX: u64 = 1 << 63;
const SLOT_BITS: u64 = 20;
/// The write number in the entry of a page that's out. It is kept around bit 38 of the
/// entry, which is always set: older processors peek at the memory an entry names even
/// when it's marked absent (L1TF), so it must name an address (over 256 GiB) where there
/// is none.
const COUNT_BITS: u64 = 19;

fn spread(n: u64) -> u64 {
    n & 63 | 1 << 6 | (n >> 6) << 7
}

fn gather(bits: u64) -> u64 {
    bits & 63 | (bits >> 7 & ((1 << (COUNT_BITS - 6)) - 1)) << 6
}
const PAGE: usize = 4096;
/// Where the page is, in its entry.
const FRAME: u64 = 0x000F_FFFF_FFFF_F000;
/// Sizes of the swap file to choose from (MiB), and the one chosen (Settings > Advanced):
/// it counts when swap starts.
pub const SIZES: [u64; 4] = [512, 1024, 2048, 3072];
pub static SIZE: AtomicU8 = AtomicU8::new(1);
/// What stays free on the drive beside the swap file: apps from zStore, updates and people's
/// own files need room. (It took the last 128 MiB of 135, and zStore couldn't install.)
const LEAVE: u64 = 128 << 20;
/// A page must have been unused this long before it moves out.
const UNUSED_MS: u64 = 10_000;
/// Pages moved out in one go (the program can't run meanwhile).
const PART: usize = 256;
/// Window pictures and the font copy (user/gui.rs) never move out.
const GUI_FROM: u64 = 0x130_0000_0000 - (4 << 20);
const GUI_TO: u64 = 0x180_0000_0000;

struct Area {
    disk: usize,
    /// First block of each cluster of SWAP.BIN.
    clusters: Vec<u64>,
    /// 512-byte blocks per cluster.
    per_cluster: usize,
    /// One bit per page slot: in use.
    used: Vec<u64>,
    slots: usize,
    in_use: usize,
    /// Where to look for a free slot next.
    hint: usize,
    keys: [[u8; 16]; 11],
}

static AREA: Mutex<Option<Area>> = Mutex::new(None);
/// One swap transfer at a time (the stick is one device anyway).
static IO: Mutex<()> = Mutex::new(());
/// Those waiting for it. They sleep: a stick takes milliseconds for a page.
static IO_LINE: crate::line::Line = crate::line::Line::new();
/// Pages moved with one transfer, where they lie side by side in the file.
const GROUP: usize = 16;
static STARTED: AtomicBool = AtomicBool::new(false);
/// The address space being moved out (sched.rs doesn't start its threads).
pub static FROZEN: AtomicU64 = AtomicU64::new(0);
static WRITES: AtomicU64 = AtomicU64::new(1);
pub static PAGES_OUT: AtomicU64 = AtomicU64::new(0);
pub static PAGES_IN: AtomicU64 = AtomicU64::new(0);

/// Run `f` with no other swap transfer under way.
fn alone<R>(f: impl FnOnce() -> R) -> R {
    let g = IO_LINE.wait(|| IO.try_lock(), || false);
    let r = f();
    drop(g);
    IO_LINE.next();
    r
}

fn with_area<R>(f: impl FnOnce(&mut Area) -> R) -> Option<R> {
    interrupts::without_interrupts(|| AREA.lock().as_mut().map(f))
}

/// The block where page slot `slot` starts.
fn slot_lba(a: &Area, slot: usize) -> u64 {
    let per_page = PAGE / 512;
    let pages_per_cluster = (a.per_cluster / per_page).max(1);
    a.clusters[slot / pages_per_cluster] + ((slot % pages_per_cluster) * per_page) as u64
}

fn take_slot(a: &mut Area) -> Option<usize> {
    for k in 0..a.slots {
        let s = (a.hint + k) % a.slots;
        if a.used[s / 64] & (1 << (s % 64)) == 0 {
            a.used[s / 64] |= 1 << (s % 64);
            a.in_use += 1;
            a.hint = s + 1;
            return Some(s);
        }
    }
    None
}

fn free_slot(a: &mut Area, s: usize) {
    if s < a.slots && a.used[s / 64] & (1 << (s % 64)) != 0 {
        a.used[s / 64] &= !(1 << (s % 64));
        a.in_use -= 1;
    }
}

/// Encrypt or decrypt (the same in counter mode) one page for `slot`, write number `n`.
fn crypt(keys: &[[u8; 16]; 11], slot: u64, n: u64, page: &mut [u8]) {
    for (i, chunk) in page.chunks_mut(16).enumerate() {
        let mut ctr = [0u8; 16];
        ctr[..4].copy_from_slice(&(n as u32).to_le_bytes());
        ctr[4..8].copy_from_slice(&(slot as u32).to_le_bytes());
        ctr[8..16].copy_from_slice(&(i as u64).to_le_bytes());
        crate::crypto::aes128_encrypt_rk(keys, &mut ctr);
        for (b, k) in chunk.iter_mut().zip(ctr) {
            *b ^= k;
        }
    }
}

fn disk_read(disk: usize, lba: u64, blocks: usize) -> Option<Vec<u8>> {
    crate::disks::read(disk, lba, blocks).ok()
}

fn disk_write(disk: usize, lba: u64, data: &[u8]) -> bool {
    crate::disks::write(disk, lba, data).is_ok()
}

/// The swap file's size and how much of it is in use, in bytes.
pub fn usage() -> Option<(u64, u64)> {
    with_area(|a| ((a.slots * PAGE) as u64, (a.in_use * PAGE) as u64))
}

/// Set up the swap file (`mib` MiB) on the stick. Slow the first time (the FAT is
/// updated), so not on a thread that must stay responsive.
pub fn enable(mib: u64) -> Result<(), String> {
    // A larger file may lie elsewhere on the disk, and the old place is given back.
    if with_area(|a| a.in_use > 0) == Some(true) {
        return Err(String::from("in use now, so its size stays"));
    }
    // On the disk we started from (the SSD partition once installed there).
    let (v, _) = crate::fat::boot_volume()?;
    // (Asked first: the file used to be made all the same, and only took up room.)
    if !v.holds_pages() {
        return Err(String::from("the stick's clusters are smaller than a page"));
    }
    let (clusters, per_cluster) = v.reserve_root_file(b"SWAP    BIN", mib << 20, LEAVE)?;
    let slots = clusters.len() * per_cluster * 512 / PAGE;
    let key: [u8; 16] = crate::crypto::random32()[..16].try_into().unwrap();
    let area = Area { disk: v.disk(), clusters, per_cluster, used: vec![0; slots.div_ceil(64)], slots, in_use: 0, hint: 0, keys: crate::crypto::aes128_round_keys(&key) };
    interrupts::without_interrupts(|| {
        let mut g = AREA.lock();
        // Slots in use stay valid only with the same file and key: keep the old one.
        if g.as_ref().is_none_or(|a| a.in_use == 0) {
            *g = Some(area);
        }
    });
    Ok(())
}

/// Start swap the first time a program runs: the swap file and the watcher.
pub fn start() {
    if STARTED.swap(true, Ordering::SeqCst) {
        return;
    }
    crate::sched::spawn_named("swap", || {
        // Started by the first program, which may be one typed in the Terminal.
        crate::term::hush();
        // As chosen, or less on a nearly full stick.
        let mut mib = SIZES[SIZE.load(Ordering::Relaxed) as usize % SIZES.len()];
        loop {
            match enable(mib) {
                Ok(()) => {
                    crate::println!("swap: {mib} MiB on the {} (SWAP.BIN, encrypted)", if crate::disks::booted_from_ssd() { "SSD" } else { "USB stick" });
                    break;
                }
                Err(e) if e.contains("full") && mib > 64 => mib /= 2,
                Err(e) => {
                    crate::println!("swap: off ({e})");
                    break;
                }
            }
        }
        watch();
    });
}

/// Move pages out when memory runs low (`round`). Where that isn't enough, apps are closed
/// (memkeep.rs).
fn watch() {
    let low = low_mark();
    loop {
        // (Memory can go quickly: look more often when little more than that is left.)
        if paging::free_bytes() < low * 2 {
            crate::sched::sleep_ms(500);
        } else {
            crate::sched::sleep_lazy(2000, 2048);
        }
        crate::nt::image::expire(false);
        let free = paging::free_bytes();
        if free >= low {
            continue;
        }
        round(low - free);
        crate::memkeep::look(low);
    }
}

/// Memory is low when less than this is free.
fn low_mark() -> u64 {
    (crate::memory::frames::total_ram() / 8).clamp(256 << 20, 1 << 30)
}

/// Free `bytes`: unused DLLs first, then what Windows programs haven't used for a while.
/// Returns the pages moved out, and of how many programs.
fn round(bytes: u64) -> (usize, usize) {
    crate::nt::image::expire(true);
    let closable = crate::desktop::closed_instead();
    let unseen = crate::resting::unseen();
    let mut order: Vec<(u64, u64)> = crate::user::address_spaces().into_iter().filter(|(pid, _)| !closable.contains(pid)).collect();
    order.sort_by_key(|(pid, _)| core::cmp::Reverse(unseen.iter().find(|u| u.0 == *pid).map_or(0, |u| u.1)));
    let mut looked = LOOKED.lock();
    looked.retain(|l| order.iter().any(|o| o.0 == l.0));
    let (mut want, mut moved, mut programs) = ((bytes / PAGE as u64) as usize + PART, 0, 0);
    for (pid, pml4) in order {
        let now = crate::time::uptime_ms();
        let at = looked.iter().position(|l| l.0 == pid);
        let since = at.map_or(u64::MAX, |i| now - looked[i].1);
        if since < UNUSED_MS {
            continue; // (it isn't known yet what it needs)
        }
        // After a long time without a look, almost everything was used since: begin anew.
        let n = if since > UNUSED_MS * 6 {
            move_out(pml4, usize::MAX, What::Mark)
        } else if want > 0 {
            move_out(pml4, want, What::Unused)
        } else {
            continue;
        };
        match at {
            Some(i) => looked[i].1 = now,
            None => looked.push((pid, now)),
        }
        (want, moved, programs) = (want.saturating_sub(n), moved + n, programs + (n > 0) as usize);
    }
    (moved, programs)
}

/// Which pages `move_out` takes.
#[derive(Clone, Copy, PartialEq)]
enum What {
    All,
    /// Those not used since the last look.
    Unused,
    /// None: it only begins to watch which ones are used.
    Mark,
}

/// When each program (its id) was looked at last (ms).
static LOOKED: Mutex<Vec<(u64, u64)>> = Mutex::new(Vec::new());

/// Stop the threads of `pml4` for a moment. False: they are too busy.
fn freeze(pml4: u64) -> bool {
    let until = crate::time::uptime_ms() + 500;
    loop {
        if FROZEN.compare_exchange(0, pml4, Ordering::SeqCst, Ordering::SeqCst).is_err() {
            return false;
        }
        // One stopped halfway through a call may hold a lock that the disk needs.
        if crate::sched::all_asleep(pml4) {
            return true;
        }
        FROZEN.store(0, Ordering::SeqCst);
        if crate::time::uptime_ms() > until {
            return false;
        }
        crate::sched::sleep_ms(4);
    }
}

/// Move up to `max` pages of address space `pml4` out to the swap file. Returns how many moved.
fn move_out(pml4: u64, max: usize, what: What) -> usize {
    let (mut moved, mut from) = (0, 0);
    while moved < max {
        let (n, next) = move_part(pml4, PART.min(max - moved), what, from);
        moved += n;
        match next {
            Some(va) => from = va,
            None => break,
        }
    }
    moved
}

/// One part of `move_out`, from address `from` on: how many pages moved, and where the next
/// part begins, if there is one.
fn move_part(pml4: u64, max: usize, what: What, from: u64) -> (usize, Option<u64>) {
    if with_area(|_| ()).is_none() || !freeze(pml4) {
        return (0, None);
    }
    let mut moved = 0;
    let mut next = None;
    let mut pick: Vec<*mut u64> = Vec::new();
    for (va, pte) in paging::user_leaves(pml4) {
        if va < from {
            continue;
        }
        if pick.len() >= max {
            next = Some(va);
            break;
        }
        if (GUI_FROM..GUI_TO).contains(&va) {
            continue;
        }
        // SAFETY: entries of a frozen address space nobody has loaded.
        let raw = unsafe { pte.read_volatile() };
        if raw & PRESENT == 0 || raw & paging::SHARED != 0 {
            continue;
        }
        if what != What::All && raw & ACCESSED != 0 {
            unsafe { pte.write_volatile(raw & !ACCESSED) }; // used lately: next time
            continue;
        }
        if what == What::Mark {
            continue;
        }
        pick.push(pte);
    }
    for group in pick.chunks(GROUP) {
        let Some(n) = alone(|| put_out(group)) else {
            next = None; // swap file full, or the disk failed
            break;
        };
        moved += n;
    }
    FROZEN.store(0, Ordering::SeqCst);
    (moved, next)
}

/// Move the pages behind these entries of a frozen program out. Returns how many moved;
/// None if not all that could have.
fn put_out(ptes: &[*mut u64]) -> Option<usize> {
    struct Out {
        pte: *mut u64,
        raw: u64,
        slot: usize,
        n: u64,
        lba: u64,
    }
    let mut out: Vec<Out> = Vec::new();
    let mut data = Vec::new();
    let (mut moved, mut whole, mut disk) = (0, true, 0);
    for &pte in ptes {
        // SAFETY: entries of a frozen address space nobody has loaded.
        let raw = unsafe { pte.read_volatile() };
        let frame = raw & FRAME;
        // (Not one the GPU uses, paging::pin_user_page.)
        if raw & PRESENT == 0 || paging::is_pinned(frame) {
            continue;
        }
        let n = WRITES.fetch_add(1, Ordering::Relaxed) & ((1 << COUNT_BITS) - 1);
        let Some((slot, lba, d)) = with_area(|a| take_slot(a).map(|s| (s, slot_lba(a, s), a.disk))).flatten() else {
            whole = false;
            break;
        };
        disk = d;
        let at = data.len();
        // SAFETY: the frame behind a present entry, identity mapped.
        data.extend_from_slice(unsafe { core::slice::from_raw_parts(frame as *const u8, PAGE) });
        with_area(|a| crypt(&a.keys, slot as u64, n, &mut data[at..]));
        out.push(Out { pte, raw, slot, n, lba });
    }
    let mut i = 0;
    while i < out.len() {
        let mut j = i + 1;
        while j < out.len() && out[j].lba == out[j - 1].lba + (PAGE / 512) as u64 {
            j += 1;
        }
        let ok = disk_write(disk, out[i].lba, &data[i * PAGE..j * PAGE]);
        whole &= ok;
        for o in &out[i..j] {
            if !ok {
                with_area(|a| free_slot(a, o.slot));
                continue;
            }
            let keep = o.raw & (WRITABLE | USER | NX);
            // SAFETY: as above.
            unsafe { o.pte.write_volatile(keep | MARK | (o.slot as u64) << 12 | spread(o.n) << 32) };
            paging::free_pages(&[o.raw & FRAME]);
            moved += 1;
        }
        i = j;
    }
    PAGES_OUT.fetch_add(moved as u64, Ordering::Relaxed);
    whole.then_some(moved)
}

/// Run `f` while no page is on its way out to the swap file (paging::pin_user_page).
pub fn hold<R>(f: impl FnOnce() -> R) -> R {
    alone(f)
}

/// Bring app page `va` of `pml4` back if it is in the swap file. True when the page
/// is present afterwards.
pub fn swap_in(pml4: u64, va: u64) -> bool {
    let va = va & !(PAGE as u64 - 1);
    let Some(pte) = paging::leaf(pml4, va) else { return false };
    // Or a page of a shared DLL that this program didn't touch before.
    // SAFETY: as below.
    if unsafe { pte.read_volatile() } & (PRESENT | paging::IMAGE) == paging::IMAGE {
        return crate::nt::image::page_in(pml4, va);
    }
    alone(|| bring_in(pml4, va))
}

/// What a page's entry says about where it is in the file: (slot, write number). None: it
/// isn't there.
fn place(raw: u64) -> Option<(usize, u64)> {
    (raw & PRESENT == 0 && raw & MARK != 0).then(|| (((raw >> 12) & ((1 << SLOT_BITS) - 1)) as usize, gather(raw >> 32)))
}

/// `swap_in`'s transfer. The pages after it come too where they follow it in the file: they
/// went out together, and a stick reads 64 KB almost as quickly as 4.
fn bring_in(pml4: u64, va: u64) -> bool {
    // SAFETY (all reads here): the entry of a page table of this address space.
    let entry = |va: u64| paging::leaf(pml4, va).map(|e| unsafe { e.read_volatile() });
    let Some(raw) = entry(va) else { return false };
    if raw & PRESENT != 0 {
        return true; // another thread brought it back meanwhile
    }
    let Some((slot, _)) = place(raw) else { return false };
    let Some((disk, lba)) = with_area(|a| (a.disk, slot_lba(a, slot))) else { return false };
    let mut group = vec![raw];
    while group.len() < GROUP {
        let k = group.len();
        let Some(r) = entry(va + (k * PAGE) as u64).filter(|r| r & paging::IMAGE == 0 && place(*r).is_some_and(|p| p.0 == slot + k)) else { break };
        if with_area(|a| slot_lba(a, slot + k)) != Some(lba + (k * PAGE / 512) as u64) {
            break;
        }
        group.push(r);
    }
    let Some(mut data) = disk_read(disk, lba, group.len() * PAGE / 512) else {
        crate::println!("swap: can't read page {va:#x} back from the disk");
        return false;
    };
    for (k, (page, &raw)) in data.chunks_exact_mut(PAGE).zip(&group).enumerate() {
        let Some((slot, n)) = place(raw) else { break };
        with_area(|a| crypt(&a.keys, slot as u64, n, page));
        let Some(frame) = crate::memory::frames::alloc_frame() else { return k > 0 };
        // SAFETY: a fresh frame, identity mapped.
        unsafe { core::ptr::copy_nonoverlapping(page.as_ptr(), frame as *mut u8, PAGE) };
        if paging::exchange(pml4, va + (k * PAGE) as u64, raw, frame | PRESENT | raw & (WRITABLE | USER | NX)) {
            with_area(|a| free_slot(a, slot));
            PAGES_IN.fetch_add(1, Ordering::Relaxed);
        } else {
            paging::free_pages(&[frame]); // the program let go of it meanwhile
        }
    }
    true
}

/// A swapped page's address space ended: its slot is free (`bits` = entry >> 12).
pub fn forget(bits: u64) {
    with_area(|a| free_slot(a, (bits & ((1 << SLOT_BITS) - 1)) as usize));
}

/// `swap` shell command.
pub fn command(args: &str) {
    let mut w = args.split_whitespace();
    match w.next() {
        Some("on") => {
            let mib = w.next().and_then(|m| m.parse().ok()).unwrap_or(SIZES[1]).clamp(16, 4096);
            match enable(mib) {
                Ok(()) => crate::println!("swap: {mib} MiB on the USB stick"),
                Err(e) => crate::println!("swap: {e}"),
            }
        }
        Some("out") => {
            let name = w.next().unwrap_or("");
            let found: Vec<(u64, u64)> = crate::user::address_spaces().into_iter().filter(|(pid, _)| crate::user::list().iter().any(|(p, n)| p == pid && (n.eq_ignore_ascii_case(name) || n.strip_suffix(".exe").is_some_and(|s| s.eq_ignore_ascii_case(name))))).collect();
            if found.is_empty() {
                crate::println!("swap out NAME: no running program '{name}'");
            }
            for (pid, pml4) in found {
                let before = paging::user_bytes(pml4);
                let n = move_out(pml4, usize::MAX, What::All);
                crate::println!("swap: moved {n} pages ({} KiB) of process {pid} to the stick (it used {} KiB)", n * 4, before / 1024);
            }
        }
        // As when that much memory was missing.
        Some("short") => {
            let mib = w.next().and_then(|m| m.parse().ok()).unwrap_or(16u64);
            let (pages, programs) = round(mib.min(4096) << 20);
            crate::println!("swap: moved {pages} pages of {programs} programs");
        }
        _ => {
            match with_area(|a| (a.slots, a.in_use)) {
                Some((slots, used)) => crate::println!(
                    "swap: {} MiB on the USB stick, {} KiB in use; {} pages out, {} back in; {} MiB memory free",
                    slots * PAGE / (1 << 20),
                    used * PAGE / 1024,
                    PAGES_OUT.load(Ordering::Relaxed),
                    PAGES_IN.load(Ordering::Relaxed),
                    paging::free_bytes() >> 20
                ),
                None => crate::println!("swap: off (starts with the first Windows program; `swap on [MiB]`)"),
            }
            crate::println!("  swap on [MiB], swap out NAME (move a program out now, for testing), swap short [MiB] (as if that much was missing)");
        }
    }
}
