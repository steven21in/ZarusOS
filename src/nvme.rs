//! NVMe driver for the internal SSD (Windows 10 lives there too).
//!
//! SAFETY RULE: the whole SSD is READ-ONLY except one fenced area, our own
//! partition. Writes are possible only after `fence()` has found exactly one GPT
//! partition that holds a FAT32 volume with our LABEL, lies inside the disk's
//! usable area, overlaps no other partition and has no `EFI\Microsoft` folder (so
//! it can't be Windows' boot partition). Every write is then given relative to that
//! partition, checked against its length, and checked again against the fence just
//! before the command is built. The one exception is making that partition when the owner
//! installs from a USB stick: newpart.rs, only in space no partition uses.
//!
//! Polled (no interrupts): one admin queue pair and one I/O queue pair of 64 entries;
//! transfers of up to 64 KiB per command through a PRP list.

use crate::memory::frames;
use crate::pci;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use spin::Mutex;

const QSIZE: u16 = 64;
const PAGE: usize = 4096;

const ADMIN_CREATE_SQ: u8 = 0x01;
const ADMIN_CREATE_CQ: u8 = 0x05;
const ADMIN_IDENTIFY: u8 = 0x06;
const IO_FLUSH: u8 = 0x00;
const IO_WRITE: u8 = 0x01;
const IO_READ: u8 = 0x02;
/// Pages per transfer (64 KiB).
const XFER_PAGES: usize = 16;
/// The volume label that marks our partition.
pub const LABEL: &str = "ZARUSOS";

pub mod newpart;

fn is_ours(p: &Partition) -> bool {
    p.format == "FAT32" && (p.label.eq_ignore_ascii_case(LABEL) || crate::oldnames::is_label(&p.label))
}

struct Queue {
    sq: u64,
    cq: u64,
    tail: u16,
    head: u16,
    phase: bool,
    sq_bell: u64,
    cq_bell: u64,
}

struct Nvme {
    admin: Queue,
    io: Queue,
    cid: u16,
    /// Bounce pages (not contiguous) and the PRP list page that names them.
    bufs: [u64; XFER_PAGES],
    prp_list: u64,
    /// Namespace 1: block size and count.
    block: usize,
    blocks: u64,
    model: String,
    firmware: String,
    location: (u8, u8, u8),
}

static DRIVE: Mutex<Option<Nvme>> = Mutex::new(None);
static INIT: Mutex<()> = Mutex::new(());
/// A start that failed is not tried again (no SSD in QEMU, ...).
static INIT_ERROR: Mutex<Option<String>> = Mutex::new(None);

fn page() -> Option<u64> {
    frames::alloc_frame()
}

unsafe fn r32(a: u64) -> u32 {
    unsafe { (a as *const u32).read_volatile() }
}
unsafe fn w32(a: u64, v: u32) {
    unsafe { (a as *mut u32).write_volatile(v) }
}
unsafe fn r64(a: u64) -> u64 {
    unsafe { r32(a) as u64 | (r32(a + 4) as u64) << 32 }
}
unsafe fn w64(a: u64, v: u64) {
    unsafe {
        w32(a, v as u32);
        w32(a + 4, (v >> 32) as u32);
    }
}

fn ascii(b: &[u8]) -> String {
    String::from_utf8_lossy(b).trim().into()
}

impl Queue {
    fn new(base: u64, qid: u64, stride: u64) -> Option<Queue> {
        Some(Queue {
            sq: page()?,
            cq: page()?,
            tail: 0,
            head: 0,
            phase: true,
            sq_bell: base + 0x1000 + (2 * qid) * stride,
            cq_bell: base + 0x1000 + (2 * qid + 1) * stride,
        })
    }

    /// Submit one 64-byte command and wait for its completion. Ok(dw0) or Err(status).
    fn run(&mut self, cmd: [u32; 16], timeout_ms: u64) -> Result<u32, u16> {
        let slot = self.sq + self.tail as u64 * 64;
        for (i, d) in cmd.iter().enumerate() {
            unsafe { w32(slot + i as u64 * 4, *d) };
        }
        self.tail = (self.tail + 1) % QSIZE;
        core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
        unsafe { w32(self.sq_bell, self.tail as u32) };
        let mut waited = 0u64;
        loop {
            let e = self.cq + self.head as u64 * 16;
            let dw3 = unsafe { r32(e + 12) };
            if ((dw3 >> 16) & 1 == 1) == self.phase {
                let dw0 = unsafe { r32(e) };
                self.head = (self.head + 1) % QSIZE;
                if self.head == 0 {
                    self.phase = !self.phase;
                }
                unsafe { w32(self.cq_bell, self.head as u32) };
                let status = ((dw3 >> 17) & 0x7FFF) as u16;
                return if status == 0 { Ok(dw0) } else { Err(status) };
            }
            waited += 1;
            if waited > timeout_ms * 100 {
                return Err(0xFFFF);
            }
            crate::time::busy_wait_us(10);
        }
    }
}

fn cmd(op: u8, cid: u16, nsid: u32, prp1: u64, prp2: u64, cdw10: u32, cdw11: u32, cdw12: u32) -> [u32; 16] {
    let mut c = [0u32; 16];
    c[0] = op as u32 | (cid as u32) << 16;
    c[1] = nsid;
    c[6] = prp1 as u32;
    c[7] = (prp1 >> 32) as u32;
    c[8] = prp2 as u32;
    c[9] = (prp2 >> 32) as u32;
    c[10] = cdw10;
    c[11] = cdw11;
    c[12] = cdw12;
    c
}

/// Find the NVMe controller and bring up a read-only queue pair. Safe to call again.
pub fn init() -> Result<(), String> {
    if DRIVE.lock().is_some() {
        return Ok(());
    }
    // One start at a time: several threads look for the disk we started from at once,
    // and a second start would reset the controller under the first.
    let _one = INIT.lock();
    if DRIVE.lock().is_some() {
        return Ok(());
    }
    if let Some(e) = INIT_ERROR.lock().clone() {
        return Err(e);
    }
    let r = start();
    if let Err(e) = &r {
        *INIT_ERROR.lock() = Some(e.clone());
    }
    if let Err(e) = &r {
        crate::println!("nvme: {e}");
    }
    r
}

fn start() -> Result<(), String> {
    let dev = pci::scan()
        .into_iter()
        .find(|d| d.class == 0x01 && d.subclass == 0x08)
        .ok_or_else(|| String::from("no NVMe controller found"))?;
    dev.enable();
    let base = dev.bar(0).ok_or_else(|| String::from("NVMe has no memory BAR"))?;
    let cap = unsafe { r64(base) };
    let stride = 4u64 << ((cap >> 32) & 0xF);
    let timeout_ms = (((cap >> 24) & 0xFF).max(1)) * 500;
    let mps_min = (cap >> 48) & 0xF;
    if mps_min != 0 {
        return Err(format!("NVMe needs pages over 4 KiB (MPSMIN {mps_min})"));
    }

    // Reset (CC.EN = 0) so we own the queues. A reset changes no data on the disk.
    unsafe {
        let cc = r32(base + 0x14);
        if cc & 1 != 0 {
            w32(base + 0x14, cc & !1);
        }
    }
    wait_ready(base, false, timeout_ms)?;

    let admin = Queue::new(base, 0, stride).ok_or_else(|| String::from("out of memory"))?;
    unsafe {
        w32(base + 0x24, ((QSIZE as u32 - 1) << 16) | (QSIZE as u32 - 1));
        w64(base + 0x28, admin.sq);
        w64(base + 0x30, admin.cq);
        // IOCQES 16 B (4), IOSQES 64 B (6), MPS 4 KiB, NVM command set, enable.
        w32(base + 0x14, (4 << 20) | (6 << 16) | 1);
    }
    wait_ready(base, true, timeout_ms)?;

    let io = Queue::new(base, 1, stride).ok_or_else(|| String::from("out of memory"))?;
    let mut bufs = [0u64; XFER_PAGES];
    for b in bufs.iter_mut() {
        *b = page().ok_or_else(|| String::from("out of memory"))?;
    }
    let prp_list = page().ok_or_else(|| String::from("out of memory"))?;
    let buf = bufs[0];
    let mut n = Nvme {
        admin,
        io,
        cid: 0,
        bufs,
        prp_list,
        block: 512,
        blocks: 0,
        model: String::new(),
        firmware: String::new(),
        location: (dev.bus, dev.dev, dev.func),
    };

    // Identify controller: model and firmware (the serial number is not kept).
    n.admin_cmd(ADMIN_IDENTIFY, 0, buf, 1, 0)?;
    let id = unsafe { core::slice::from_raw_parts(buf as *const u8, PAGE) };
    n.model = ascii(&id[24..64]);
    n.firmware = ascii(&id[64..72]);

    // Identify namespace 1: size and block size.
    n.admin_cmd(ADMIN_IDENTIFY, 1, buf, 0, 0)?;
    let ns = unsafe { core::slice::from_raw_parts(buf as *const u8, PAGE) };
    n.blocks = u64::from_le_bytes(ns[0..8].try_into().unwrap());
    let flbas = (ns[26] & 0xF) as usize;
    let lbaf = u32::from_le_bytes(ns[128 + 4 * flbas..132 + 4 * flbas].try_into().unwrap());
    let lbads = (lbaf >> 16) & 0xFF;
    if !(9..=12).contains(&lbads) {
        return Err(format!("unsupported block size 2^{lbads}"));
    }
    n.block = 1 << lbads;

    // I/O completion queue 1, then submission queue 1 (physically contiguous, polled).
    let (cq, sq) = (n.io.cq, n.io.sq);
    n.admin_cmd(ADMIN_CREATE_CQ, 0, cq, ((QSIZE as u32 - 1) << 16) | 1, 1)?;
    n.admin_cmd(ADMIN_CREATE_SQ, 0, sq, ((QSIZE as u32 - 1) << 16) | 1, (1 << 16) | 1)?;

    crate::println!(
        "nvme: {} ({}), {} GB, {}-byte blocks, read-only outside our own partition",
        n.model,
        n.firmware,
        n.blocks * n.block as u64 / 1_000_000_000,
        n.block
    );
    *DRIVE.lock() = Some(n);
    Ok(())
}

fn wait_ready(base: u64, ready: bool, timeout_ms: u64) -> Result<(), String> {
    for _ in 0..timeout_ms {
        let csts = unsafe { r32(base + 0x1C) };
        if csts & 2 != 0 {
            return Err(String::from("NVMe controller fatal status"));
        }
        if (csts & 1 == 1) == ready {
            return Ok(());
        }
        crate::time::busy_wait_us(1000);
    }
    Err(format!("NVMe did not become {}", if ready { "ready" } else { "idle" }))
}

impl Nvme {
    fn next_cid(&mut self) -> u16 {
        self.cid = self.cid.wrapping_add(1);
        self.cid
    }

    fn admin_cmd(&mut self, op: u8, nsid: u32, prp1: u64, cdw10: u32, cdw11: u32) -> Result<u32, String> {
        debug_assert!(matches!(op, ADMIN_IDENTIFY | ADMIN_CREATE_CQ | ADMIN_CREATE_SQ));
        let cid = self.next_cid();
        self.admin
            .run(cmd(op, cid, nsid, prp1, 0, cdw10, cdw11, 0), 2000)
            .map_err(|s| format!("NVMe admin command {op:#x} failed, status {s:#x}"))
    }

    /// One Read or Write of `blocks` blocks at `lba`, using the first pages of the
    /// bounce buffers. Writes must already have been checked against the fence.
    fn xfer(&mut self, op: u8, lba: u64, blocks: usize) -> Result<(), String> {
        let bytes = blocks * self.block;
        if blocks == 0 || bytes > XFER_PAGES * PAGE {
            return Err(String::from("transfer size out of range"));
        }
        if lba + blocks as u64 > self.blocks {
            return Err(String::from("past the end of the disk"));
        }
        let pages = bytes.div_ceil(PAGE);
        let prp2 = match pages {
            1 => 0,
            2 => self.bufs[1],
            _ => {
                let list = unsafe { core::slice::from_raw_parts_mut(self.prp_list as *mut u64, PAGE / 8) };
                for (k, b) in self.bufs[1..pages].iter().enumerate() {
                    list[k] = *b;
                }
                self.prp_list
            }
        };
        let cid = self.next_cid();
        let c = cmd(op, cid, 1, self.bufs[0], prp2, lba as u32, (lba >> 32) as u32, blocks as u32 - 1);
        let what = if op == IO_WRITE { "write" } else { "read" };
        self.io.run(c, 5000).map(|_| ()).map_err(|s| format!("NVMe {what} at {lba} failed, status {s:#x}"))
    }

    fn flush(&mut self) -> Result<(), String> {
        let cid = self.next_cid();
        self.io.run(cmd(IO_FLUSH, cid, 1, 0, 0, 0, 0, 0), 10_000).map(|_| ()).map_err(|s| format!("NVMe flush failed, status {s:#x}"))
    }

    fn copy_out(&self, bytes: usize, out: &mut Vec<u8>) {
        let mut left = bytes;
        for b in self.bufs.iter() {
            if left == 0 {
                break;
            }
            let n = left.min(PAGE);
            out.extend_from_slice(unsafe { core::slice::from_raw_parts(*b as *const u8, n) });
            left -= n;
        }
    }

    fn copy_in(&mut self, data: &[u8]) {
        for (chunk, b) in data.chunks(PAGE).zip(self.bufs.iter()) {
            unsafe { core::slice::from_raw_parts_mut(*b as *mut u8, chunk.len()) }.copy_from_slice(chunk);
        }
    }
}

/// Read `count` blocks from `lba`. Blocks are `block_size()` bytes.
pub fn read(lba: u64, count: usize) -> Result<Vec<u8>, String> {
    init()?;
    let mut g = DRIVE.lock();
    let n = g.as_mut().ok_or_else(|| String::from("no SSD"))?;
    let per = XFER_PAGES * PAGE / n.block;
    let mut out = Vec::with_capacity(count * n.block);
    let mut at = lba;
    let end = lba + count as u64;
    while at < end {
        let take = per.min((end - at) as usize);
        n.xfer(IO_READ, at, take)?;
        n.copy_out(take * n.block, &mut out);
        at += take as u64;
    }
    Ok(out)
}

/// Our partition on the SSD: the only blocks that may ever be written.
#[derive(Clone, Copy)]
pub struct Fence {
    /// First and last block (inclusive), absolute.
    pub first: u64,
    pub last: u64,
    /// The partition's own GUID (to recognise it as the one the firmware started).
    pub guid: [u8; 16],
}

impl Fence {
    pub fn blocks(&self) -> u64 {
        self.last - self.first + 1
    }
}

/// The partition `fence()` is looking at or has checked, and whether it passed every
/// check (only then are writes allowed inside it).
static FENCE: Mutex<Option<(Fence, bool)>> = Mutex::new(None);

/// Our partition, once `fence()` has checked it.
pub fn our_partition() -> Option<Fence> {
    FENCE.lock().and_then(|(f, armed)| armed.then_some(f))
}

/// Read blocks of our partition (`lba` counted from its start).
pub fn part_read(lba: u64, count: usize) -> Result<Vec<u8>, String> {
    let f = FENCE.lock().map(|(f, _)| f).ok_or_else(|| String::from("no Zarus OS partition on the SSD"))?;
    if lba.checked_add(count as u64).is_none_or(|e| e > f.blocks()) {
        return Err(String::from("read past the end of the Zarus OS partition"));
    }
    read(f.first + lba, count)
}

/// Write whole blocks into our partition (`lba` counted from its start), then flush
/// the drive's cache. Anything outside the partition is refused.
pub fn part_write(lba: u64, data: &[u8]) -> Result<(), String> {
    let f = our_partition().ok_or_else(|| String::from("the SSD is read-only (no Zarus OS partition)"))?;
    let mut g = DRIVE.lock();
    let n = g.as_mut().ok_or_else(|| String::from("no SSD"))?;
    if data.is_empty() || data.len() % n.block != 0 {
        return Err(String::from("write must be whole blocks"));
    }
    let count = (data.len() / n.block) as u64;
    if lba.checked_add(count).is_none_or(|e| e > f.blocks()) {
        crate::println!("nvme: REFUSED write of {count} blocks at {lba} (partition has {})", f.blocks());
        return Err(String::from("write past the end of the Zarus OS partition: refused"));
    }
    let per = XFER_PAGES * PAGE / n.block;
    let mut at = f.first + lba;
    for chunk in data.chunks(per * n.block) {
        let blocks = chunk.len() / n.block;
        // Second check, on the absolute numbers about to go into the command.
        let fence = our_partition().ok_or_else(|| String::from("fence gone"))?;
        if at < fence.first || at + blocks as u64 - 1 > fence.last {
            crate::println!("nvme: REFUSED write at absolute block {at} (outside {}..={})", fence.first, fence.last);
            return Err(String::from("write outside the Zarus OS partition: refused"));
        }
        n.copy_in(chunk);
        n.xfer(IO_WRITE, at, blocks)?;
        at += blocks as u64;
    }
    WRITTEN.fetch_add(count, Ordering::Relaxed);
    if BULK.load(Ordering::Relaxed) { Ok(()) } else { n.flush() }
}

/// Blocks written to our partition since the start: how far an install is.
pub static WRITTEN: AtomicU64 = AtomicU64::new(0);
/// An install writes to a partition nothing starts from yet: one flush at its end will do.
pub static BULK: AtomicBool = AtomicBool::new(false);

/// Make the drive write its cache out (before a restart or power-off).
pub fn flush() {
    if our_partition().is_none() {
        return;
    }
    if let Some(n) = DRIVE.lock().as_mut() {
        let _ = n.flush();
    }
}

pub fn block_size() -> usize {
    DRIVE.lock().as_ref().map_or(512, |n| n.block)
}

/// One partition from the GPT.
pub struct Partition {
    /// Its place in the table, from 1.
    pub number: u32,
    pub name: String,
    pub kind: &'static str,
    pub first: u64,
    pub last: u64,
    /// What its first sector says it holds.
    pub format: &'static str,
    /// The partition's own GUID.
    pub guid: [u8; 16],
    /// FAT volume label (empty if none).
    pub label: String,
}

fn guid_kind(g: &[u8]) -> &'static str {
    const KINDS: [([u8; 16], &str); 5] = [
        ([0x28, 0x73, 0x2A, 0xC1, 0x1F, 0xF8, 0xD2, 0x11, 0xBA, 0x4B, 0x00, 0xA0, 0xC9, 0x3E, 0xC9, 0x3B], "EFI system"),
        ([0xA2, 0xA0, 0xD0, 0xEB, 0xE5, 0xB9, 0x33, 0x44, 0x87, 0xC0, 0x68, 0xB6, 0xB7, 0x26, 0x99, 0xC7], "Basic data"),
        ([0x16, 0xE3, 0xC9, 0xE3, 0x5C, 0x0B, 0xB8, 0x4D, 0x81, 0x7D, 0xF9, 0x2D, 0xF0, 0x02, 0x15, 0xAE], "Microsoft reserved"),
        ([0xA4, 0xBB, 0x94, 0xDE, 0xD1, 0x06, 0x40, 0x4D, 0xA1, 0x6A, 0xBF, 0xD5, 0x01, 0x79, 0xD6, 0xAC], "Windows recovery"),
        ([0xAF, 0x3D, 0xC6, 0x0F, 0x83, 0x84, 0x72, 0x47, 0x8E, 0x79, 0x3D, 0x69, 0xD8, 0x47, 0x7D, 0xE4], "Linux"),
    ];
    KINDS.iter().find(|(k, _)| k == g).map_or("other", |(_, n)| n)
}

fn sniff(boot: &[u8]) -> &'static str {
    if boot.len() < 512 {
        return "?";
    }
    if &boot[3..11] == b"-FVE-FS-" {
        "BitLocker (locked)"
    } else if &boot[3..11] == b"NTFS    " {
        "NTFS"
    } else if &boot[82..90] == b"FAT32   " {
        "FAT32"
    } else if &boot[54..59] == b"FAT16" || &boot[54..59] == b"FAT12" {
        "FAT"
    } else if &boot[3..11] == b"EXFAT   " {
        "exFAT"
    } else if boot.iter().all(|b| *b == 0) {
        "empty"
    } else {
        "unknown"
    }
}

/// A FAT32 volume's label. Windows' format leaves "NO NAME" in the boot sector and
/// puts the real label in the top folder (an entry with the volume-label flag).
fn fat_label(first: u64, boot: &[u8]) -> String {
    let in_boot = ascii(&boot[71..82]);
    let le16 = |o: usize| u16::from_le_bytes([boot[o], boot[o + 1]]) as u64;
    let le32 = |o: usize| u32::from_le_bytes([boot[o], boot[o + 1], boot[o + 2], boot[o + 3]]) as u64;
    let (per_cluster, reserved, fats, fat_size, root) = (boot[13] as u64, le16(14), boot[16] as u64, le32(36), le32(44));
    if le16(11) != 512 || per_cluster == 0 || root < 2 {
        return in_boot;
    }
    let lba = first + reserved + fats * fat_size + (root - 2) * per_cluster;
    let Ok(dir) = read(lba, per_cluster.min(64) as usize) else { return in_boot };
    for e in dir.chunks(32) {
        if e[0] == 0 {
            break;
        }
        if e[0] != 0xE5 && e[11] & 0x0F == 0x08 {
            return ascii(&e[0..11]);
        }
    }
    in_boot
}

/// The partitions in the SSD's GPT.
pub fn partitions() -> Result<Vec<Partition>, String> {
    let bs = {
        init()?;
        block_size()
    };
    let hdr = read(1, 1)?;
    if &hdr[0..8] != b"EFI PART" {
        return Err(String::from("no GPT partition table"));
    }
    let entries_lba = u64::from_le_bytes(hdr[72..80].try_into().unwrap());
    let count = u32::from_le_bytes(hdr[80..84].try_into().unwrap()).min(128) as usize;
    let size = u32::from_le_bytes(hdr[84..88].try_into().unwrap()) as usize;
    if !(128..=512).contains(&size) {
        return Err(String::from("odd GPT entry size"));
    }
    let blocks = (count * size).div_ceil(bs);
    let table = read(entries_lba, blocks)?;
    let mut out = Vec::new();
    for i in 0..count {
        let e = &table[i * size..(i + 1) * size];
        if e[0..16].iter().all(|b| *b == 0) {
            continue;
        }
        let first = u64::from_le_bytes(e[32..40].try_into().unwrap());
        let last = u64::from_le_bytes(e[40..48].try_into().unwrap());
        let name: String = char::decode_utf16(e[56..128].chunks(2).map(|c| u16::from_le_bytes([c[0], c[1]])))
            .map(|c| c.unwrap_or('?'))
            .take_while(|c| *c != '\0')
            .collect();
        let boot = read(first, 1).unwrap_or_default();
        let format = if boot.is_empty() { "unreadable" } else { sniff(&boot) };
        let label = if format == "FAT32" { fat_label(first, &boot) } else { String::new() };
        let guid: [u8; 16] = e[16..32].try_into().unwrap();
        out.push(Partition { number: i as u32 + 1, name, kind: guid_kind(&e[0..16]), first, last, format, guid, label });
    }
    Ok(out)
}

/// Find our partition and allow writes inside it, after every check passes:
/// exactly one FAT32 volume with our LABEL, inside the GPT's usable blocks,
/// overlapping no other partition, without an `EFI\Microsoft` folder. Otherwise the
/// SSD stays read-only. Safe to call again.
pub fn fence() -> Result<Fence, String> {
    if let Some(f) = our_partition() {
        return Ok(f);
    }
    // A failed check is remembered (it reads the whole partition table); `ssd` and
    // `install ssd` look again.
    let _one = FENCE_CHECK.lock();
    if let Some(f) = our_partition() {
        return Ok(f);
    }
    if let Some(e) = FENCE_ERROR.lock().clone() {
        return Err(e);
    }
    let r = check_fence();
    if let Err(e) = &r {
        *FENCE_ERROR.lock() = Some(e.clone());
    }
    r
}

static FENCE_ERROR: Mutex<Option<String>> = Mutex::new(None);
static FENCE_CHECK: Mutex<()> = Mutex::new(());

/// Look for our partition again (after Windows made it, or a failed check).
pub fn fence_again() -> Result<Fence, String> {
    *FENCE_ERROR.lock() = None;
    *INIT_ERROR.lock() = None;
    fence()
}

fn check_fence() -> Result<Fence, String> {
    init()?;
    if block_size() != 512 {
        return Err(String::from("SSD blocks aren't 512 bytes"));
    }
    let hdr = read(1, 1)?;
    if &hdr[0..8] != b"EFI PART" {
        return Err(String::from("no GPT partition table"));
    }
    let first_usable = u64::from_le_bytes(hdr[40..48].try_into().unwrap());
    let last_usable = u64::from_le_bytes(hdr[48..56].try_into().unwrap());
    let parts = partitions()?;
    let ours: Vec<&Partition> = parts.iter().filter(|p| is_ours(p)).collect();
    let p = match ours.as_slice() {
        [] => return Err(format!("no FAT32 partition labelled {LABEL}")),
        [p] => *p,
        _ => return Err(format!("{} partitions are labelled {LABEL}: refusing to pick one", ours.len())),
    };
    if p.first < first_usable || p.last > last_usable || p.last < p.first {
        return Err(String::from("our partition lies outside the disk's usable area"));
    }
    if let Some(o) = parts.iter().find(|o| !core::ptr::eq(*o, p) && o.first <= p.last && p.first <= o.last) {
        return Err(format!("our partition overlaps \"{}\"", o.name));
    }
    let f = Fence { first: p.first, last: p.last, guid: p.guid };
    // Readable (not yet writable) so the FAT code can look inside it.
    *FENCE.lock() = Some((f, false));
    let windows = crate::fat::Volume::open_at(crate::disks::SSD, 0).and_then(|v| match v.lookup("EFI")? {
        (_, Some(e)) if e.is_dir => v.lookup("EFI\\Microsoft").map(|(_, m)| m.is_some()),
        _ => Ok(false),
    });
    match windows {
        Ok(false) => {}
        Ok(true) => {
            *FENCE.lock() = None;
            return Err(String::from("our partition has an EFI\\Microsoft folder (Windows' boot files?): refusing"));
        }
        Err(e) => {
            *FENCE.lock() = None;
            return Err(format!("can't read our partition: {e}"));
        }
    }
    *FENCE.lock() = Some((f, true));
    crate::println!("nvme: writes allowed only in partition {}, blocks {}..={} ({} MB)", p.label, f.first, f.last, f.blocks() / 2048);
    Ok(f)
}

fn size_text(bytes: u64) -> String {
    if bytes >= 1 << 30 {
        format!("{:.1} GB", bytes as f64 / 1e9)
    } else {
        format!("{} MB", bytes / 1_000_000)
    }
}

/// `ssd`: the drive and its partitions. `ssd read LBA`: hex dump of one block.
pub fn command(arg: Option<&str>, arg2: Option<&str>) {
    match arg {
        Some("read") => {
            let lba = arg2.and_then(|a| a.parse().ok()).unwrap_or(0);
            match read(lba, 1) {
                Ok(b) => {
                    for (k, row) in b.chunks(16).take(16).enumerate() {
                        let hex: String = row.iter().map(|x| format!("{x:02x} ")).collect();
                        let txt: String =
                            row.iter().map(|x| if (0x20..0x7F).contains(x) { *x as char } else { '.' }).collect();
                        crate::println!("{:04x}  {hex} {txt}", k * 16);
                    }
                }
                Err(e) => crate::println!("{e}"),
            }
        }
        _ => {
            if let Err(e) = init() {
                crate::println!("ssd: {e}");
                return;
            }
            if let Some(n) = DRIVE.lock().as_ref() {
                let (b, d, f) = n.location;
                crate::println!(
                    "SSD {} (firmware {}), {}, {}-byte blocks, PCI {b:02x}:{d:02x}.{f}",
                    n.model,
                    n.firmware,
                    size_text(n.blocks * n.block as u64),
                    n.block
                );
            }
            match fence_again() {
                Ok(f) => crate::println!("  writes allowed ONLY in our partition: blocks {}..={}; everything else read-only", f.first, f.last),
                Err(e) => crate::println!("  read-only ({e})"),
            }
            let bs = block_size() as u64;
            match partitions() {
                Ok(parts) => {
                    for (i, p) in parts.iter().enumerate() {
                        crate::println!(
                            "  {}  {:<22} {:<18} {:>9}  {} {}  blocks {}..={}",
                            i + 1,
                            if p.name.is_empty() { "(no name)" } else { p.name.as_str() },
                            p.kind,
                            size_text((p.last - p.first + 1) * bs),
                            p.format,
                            p.label,
                            p.first,
                            p.last
                        );
                    }
                }
                Err(e) => crate::println!("  {e}"),
            }
        }
    }
}

/// Size in blocks of the partition `fence()` is looking at or has checked.
pub fn part_blocks() -> Option<u64> {
    FENCE.lock().map(|(f, _)| f.blocks())
}
