//! Built-in Wi-Fi: the Qualcomm Atheros QCA6174 on PCIe (168c:003e).
//!
//! Modelled on Linux's ath10k driver (drivers/net/wireless/ath/ath10k), which is the
//! reference for every register and message here. The chip runs its own firmware; the
//! host talks to it through "copy engines" (CE), small DMA rings in host memory.
//!
//! Step 1 (this file so far): wake the chip, reset it (cold, then warm, as Linux does for
//! QCA6174), set up the copy engines, read the chip id, use the diagnostic window to read
//! the chip's memory, and ask the boot ROM (BMI) who it is. Polled; no interrupts.

use crate::memory::frames;
use crate::{crypto, net, pci, println, sched, time};
use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering::Relaxed};
use spin::Mutex;

/// Firmware and board (radio calibration) files from linux-firmware, see firmware/ath10k.
// The chip's firmware and board data: files on the stick (\ZARUS\), see sysfiles.rs.
fn firmware_file() -> &'static [u8] {
    crate::sysfiles::bytes(crate::sysfiles::WIFI_FW)
}

// Register map (QCA6174, ath10k hw.c qca6174_regs and hw.h).
const RTC_SOC_BASE: u32 = 0x0800;
const SOC_CORE_BASE: u32 = 0x3_a000;
const PCIE_LOCAL_BASE: u32 = 0x8_0000;
const FW_INDICATOR: u32 = 0x3_a028;
const CE_BASE: [u32; 8] = [0x34400, 0x34800, 0x34c00, 0x35000, 0x35400, 0x35800, 0x35c00, 0x36000];

const RTC_STATE: u32 = 0x0000; // in PCIE_LOCAL
const RTC_STATE_ON: u32 = 3;
const PCIE_SOC_WAKE: u32 = 0x0004; // in PCIE_LOCAL
const SOC_GLOBAL_RESET: u32 = 0x0008; // in PCIE_LOCAL
const SOC_RESET_CONTROL: u32 = 0x0000; // in RTC_SOC
const RESET_CE: u32 = 0x1;
const RESET_CPU_WARM: u32 = 0x40;
const SOC_LF_TIMER_CONTROL0: u32 = 0x0050; // in RTC_SOC
const SOC_CHIP_ID: u32 = 0x00f0; // in RTC_SOC
const CORE_CTRL: u32 = 0x0000; // in SOC_CORE
const CORE_CTRL_CPU_INTR: u32 = 0x2000;
const PCIE_INTR_ENABLE: u32 = 0x0008; // in SOC_CORE
const PCIE_INTR_CLR: u32 = 0x0014; // in SOC_CORE
const PCIE_INTR_FIRMWARE: u32 = 0x400;
const PCIE_INTR_CE_ALL: u32 = 0x7_f800;

const FW_IND_EVENT_PENDING: u32 = 1;
const FW_IND_INITIALIZED: u32 = 2;

// Copy engine registers (ath10k hw.c qcax_ce_regs), relative to each CE's base.
const SR_BA: u32 = 0x00;
const SR_SIZE: u32 = 0x04;
const DR_BA: u32 = 0x08;
const DR_SIZE: u32 = 0x0c;
const CE_CTRL1: u32 = 0x10;
const HOST_IE: u32 = 0x2c;
const HOST_WM: u32 = 0x30;
const MISC_IE: u32 = 0x34;
const SR_WR_INDEX: u32 = 0x3c;
const DST_WR_INDEX: u32 = 0x40;
const CURRENT_SRRI: u32 = 0x44;
const CURRENT_DRRI: u32 = 0x48;
const SRC_WATERMARK: u32 = 0x4c;
const DST_WATERMARK: u32 = 0x50;

/// The host's side of each copy engine: (source entries, largest send, destination entries).
/// From ath10k pci.c pci_host_ce_config_wlan, with QCA6174's CE5 override (unused).
const HOST_CE: [(u32, u32, u32); 8] = [
    (16, 256, 0),    // CE0: host->target HTC control (and BMI)
    (0, 2048, 512),  // CE1: target->host HTT + HTC control (and BMI)
    (0, 2048, 128),  // CE2: target->host WMI
    (32, 2048, 0),   // CE3: host->target WMI
    (32, 256, 0),    // CE4: host->target HTT
    (0, 0, 0),       // CE5: unused on QCA6174
    (0, 0, 0),       // CE6: target autonomous
    (2, 2048, 2),    // CE7: diagnostic window
];
const CE_DIAG: usize = 7;
const DIAG_LIMIT: usize = 2048;

/// Target address of the "host interest" area, where the firmware keeps settings for us.
const HOST_INTEREST: u32 = 0x0040_0800;
const HI_INTERCONNECT_STATE: u32 = 0xf8;
const HI_BOARD_DATA: u32 = 0x54;
/// Offset of config_flags in the target's struct pcie_state.
const PCIE_STATE_CONFIG_FLAGS: u32 = 32;

const BMI_DONE: u32 = 1;
const BMI_READ_MEMORY: u32 = 2;
const BMI_WRITE_MEMORY: u32 = 3;
const BMI_EXECUTE: u32 = 4;
const BMI_GET_TARGET_INFO: u32 = 8;
const BMI_LZ_STREAM_START: u32 = 13;
const BMI_LZ_DATA: u32 = 14;
const BMI_MAX_DATA: usize = 256;
const BMI_PARAM_GET_EEPROM_BOARD_ID: u32 = 0x10;

// Host interest items (ath10k targaddrs.h struct host_interest).
const HI_APP_HOST_INTEREST: u32 = 0x00;
const HI_OPTION_FLAG: u32 = 0x10;
const HI_SERIAL_ENABLE: u32 = 0x14;
const HI_BE: u32 = 0x44;
const HI_BOARD_DATA_INITIALIZED: u32 = 0x58;
const HI_BOARD_EXT_DATA: u32 = 0xac;
const HI_HCI_UART_PWR_MGMT_PARAMS_EXT: u32 = 0xbc;
const HI_OPTION_FLAG2: u32 = 0xcc;
const HI_EARLY_ALLOC: u32 = 0x100;
const HI_FW_SWAP: u32 = 0x104;

/// Where firmware and the OTP program are loaded (QCA6174_HW_3_0_PATCH_LOAD_ADDR).
const PATCH_LOAD_ADDR: u32 = 0x1234;
const BOARD_DATA_SIZE: usize = 8192;

const HTC_MSG_READY: u16 = 1;

struct Ring {
    n: u32,
    base: u64,
    sw: u32,
    wr: u32,
    hw: u32,
    /// The buffer (physical address) handed over in each entry.
    bufs: Vec<u64>,
}

impl Ring {
    fn new(entries: u32) -> Ring {
        let n = entries.next_power_of_two();
        assert!(n * 8 <= 4096, "copy engine ring too big for one page");
        Ring { n, base: dma_page(), sw: 0, wr: 0, hw: 0, bufs: alloc::vec![0; n as usize] }
    }
    fn mask(&self) -> u32 {
        self.n - 1
    }
    fn desc(&self, i: u32) -> u64 {
        self.base + i as u64 * 8
    }
}

#[derive(Default)]
struct Ce {
    src: Option<Ring>,
    dst: Option<Ring>,
}

pub struct Wifi {
    mmio: u64,
    ce: [Ce; 8],
    bounce: u64,
    bmi_req: u64,
    bmi_resp: u64,
    pub chip_id: u32,
    #[allow(dead_code)]
    pub subsystem: (u16, u16),
    /// HTC transmit credits per endpoint, and the size of one credit.
    credits: [u32; 9],
    credit_size: u32,
    total_credits: u32,
    /// One send buffer per source ring entry, per copy engine.
    tx_pages: [Vec<u64>; 8],
    htc_seq: u8,
    wmi_ep: u8,
    htt_ep: u8,
    pub mac: [u8; 6],
    /// WMI service bitmap from the service ready event.
    services: Vec<u32>,
    /// Regulatory capabilities from the service ready event (raw TLV value).
    reg_caps: Vec<u8>,
    /// Messages received while waiting for something else: (endpoint, payload).
    pending: Vec<(u8, Vec<u8>)>,
    other_events: Vec<u32>,
    vdev_ready: bool,
    /// Join state the firmware holds until we undo it: vdev started, AP peer, vdev up.
    vdev_started: bool,
    ap_peer: Option<[u8; 6]>,
    vdev_up: bool,
    /// HTT receive ring (array of buffer addresses), its fill index word, and the buffers.
    rx_ring: u64,
    rx_idx: u64,
    rx_bufs: Vec<u64>,
    /// Receive ring: next entry to read, and how many buffers we have handed over in all.
    rx_rd: u32,
    rx_fill: u32,
    /// The firmware reports frames by buffer address (in-order mode) instead of ring order.
    rx_in_order: bool,
    /// Data frames received (native Wi-Fi format: 802.11 header, LLC/SNAP, payload).
    rx_frames: VecDeque<Vec<u8>>,
    rx_dropped: u32,
    /// HTT peer map messages: (peer id, MAC address).
    peer_map: Vec<(u16, [u8; 6])>,
    /// Transmit completions: (msdu id, status: 0 ok, 1 discarded, 2 no ack).
    tx_done: Vec<(u16, u8)>,
    /// Send buffers for frames, one 4 KiB page per msdu id.
    tx_pool: Vec<u64>,
    tx_next: u16,
    mgmt_seq: u16,
    /// HTT security indications (the firmware confirms an installed key).
    sec_ind: u32,
    /// The network we joined, if any.
    link: Option<Link>,
}

/// What the last bring-up found, for the `wifi` command.
static REPORT: Mutex<Vec<String>> = Mutex::new(Vec::new());
static STARTED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
static WIFI: Mutex<Option<Wifi>> = Mutex::new(None);

/// Whether the Wi-Fi driver has been started (`wifi`).
pub fn started() -> bool {
    STARTED.load(core::sync::atomic::Ordering::Relaxed)
}

/// Short status for the status bar: "Wi-Fi off", "Wi-Fi on" or the network's name.
/// None while the driver is busy (the caller keeps what it showed before).
pub fn status_short() -> Option<String> {
    if !started() {
        return Some(String::from("Wi-Fi off"));
    }
    // The service loop holds the driver half the time: show what we saw last.
    let Some(g) = WIFI.try_lock() else {
        return Some(LAST_STATUS.lock().clone()).filter(|s| !s.is_empty());
    };
    let s = match g.as_ref().and_then(|w| w.link.as_ref()) {
        Some(l) => l.ssid.clone(),
        None => String::from("Wi-Fi on"),
    };
    *LAST_STATUS.lock() = s.clone();
    Some(s)
}
static LAST_STATUS: Mutex<String> = Mutex::new(String::new());

/// What a join is doing now ("Connecting to ...", "Getting an address..."), or why the
/// last one failed; empty once connected. Shown in the Wi-Fi window.
static STEP: Mutex<String> = Mutex::new(String::new());

pub fn join_step() -> String {
    STEP.lock().clone()
}

fn step(s: &str) {
    *STEP.lock() = String::from(s);
}

/// Turn a driver error into the line the Wi-Fi window shows.
fn step_failed(e: &str) {
    let why = match e {
        e if e.contains("handshake") || e.contains("key frame") => "the password may be wrong",
        e if e.contains("DHCP") => "the router gave no address",
        e if e.contains("did not answer") => "the network did not answer",
        e if stuck(e) => "the Wi-Fi chip doesn't answer",
        e if e.contains("refused") => "the network refused the connection",
        e => e.get(..e.char_indices().nth(40).map_or(e.len(), |(i, _)| i)).unwrap_or(e),
    };
    step(&format!("Couldn't connect: {why}"));
}

/// The joined network's name (None: not joined, or the driver is busy).
pub fn current_ssid() -> Option<String> {
    if !started() {
        return None;
    }
    let g = WIFI.try_lock()?;
    g.as_ref().and_then(|w| w.link.as_ref()).map(|l| l.ssid.clone())
}

fn note(s: String) {
    println!("wifi: {s}");
    REPORT.lock().push(s);
}

/// A zeroed 4 KiB page below 4 GiB: the chip only does 32-bit DMA.
fn dma_page() -> u64 {
    let mut too_high = Vec::new();
    let page = loop {
        let f = frames::alloc_frame().expect("out of memory for Wi-Fi");
        if f + 4096 <= 1 << 32 {
            break f;
        }
        too_high.push(f);
    };
    let mut f = frames::FRAMES.lock();
    for p in too_high {
        f.free(p);
    }
    page
}

impl Wifi {
    fn r32(&self, addr: u32) -> u32 {
        // SAFETY: BAR0 is mapped uncached and every address we use is inside it.
        unsafe { ((self.mmio + addr as u64) as *const u32).read_volatile() }
    }
    fn w32(&self, addr: u32, v: u32) {
        // SAFETY: as above.
        unsafe { ((self.mmio + addr as u64) as *mut u32).write_volatile(v) }
    }
    fn soc_r(&self, a: u32) -> u32 {
        self.r32(RTC_SOC_BASE + a)
    }
    fn soc_w(&self, a: u32, v: u32) {
        self.w32(RTC_SOC_BASE + a, v)
    }
    fn local_r(&self, a: u32) -> u32 {
        self.r32(PCIE_LOCAL_BASE + a)
    }
    fn local_w(&self, a: u32, v: u32) {
        self.w32(PCIE_LOCAL_BASE + a, v)
    }

    /// Keep the chip's SoC awake (ath10k_pci_force_wake).
    fn force_wake(&self) -> Result<(), String> {
        self.local_w(PCIE_SOC_WAKE, 1);
        let end = time::deadline(30);
        while time::rdtsc() < end {
            if self.local_r(RTC_STATE) & 7 == RTC_STATE_ON {
                return Ok(());
            }
            time::busy_wait_us(10);
        }
        Err(format!("chip did not wake up (RTC state {:#x})", self.local_r(RTC_STATE)))
    }

    fn irq_disable(&self) {
        self.w32(SOC_CORE_BASE + PCIE_INTR_ENABLE, 0);
        for &base in &CE_BASE {
            self.w32(base + HOST_IE, self.r32(base + HOST_IE) & !1);
            self.w32(base + MISC_IE, self.r32(base + MISC_IE) & !0x7e0);
            self.w32(base + HOST_WM, self.r32(base + HOST_WM) & !0x1e);
        }
    }

    // ---- copy engines (ath10k ce.c) ----

    fn ce_deinit(&self) {
        for &base in &CE_BASE {
            for reg in [SR_BA, SR_SIZE, DR_BA, DR_SIZE] {
                self.w32(base + reg, 0);
            }
        }
    }

    fn ce_init_all(&mut self) {
        for id in 0..8 {
            let (src_n, src_max, dst_n) = HOST_CE[id];
            let base = CE_BASE[id];
            if src_n > 0 {
                let mut ring = self.ce[id].src.take().unwrap_or_else(|| Ring::new(src_n));
                // SAFETY: the ring page is ours.
                unsafe { core::ptr::write_bytes(ring.base as *mut u8, 0, ring.n as usize * 8) };
                ring.sw = self.r32(base + CURRENT_SRRI) & ring.mask();
                ring.hw = ring.sw;
                ring.wr = self.r32(base + SR_WR_INDEX) & ring.mask();
                self.w32(base + SR_BA, ring.base as u32);
                self.w32(base + SR_SIZE, ring.n);
                let c = self.r32(base + CE_CTRL1);
                self.w32(base + CE_CTRL1, (c & !0xffff & !(1 << 16)) | (src_max & 0xffff));
                self.w32(base + SRC_WATERMARK, ring.n & 0xffff); // low 0, high n
                self.ce[id].src = Some(ring);
            }
            if dst_n > 0 {
                let mut ring = self.ce[id].dst.take().unwrap_or_else(|| Ring::new(dst_n));
                // SAFETY: the ring page is ours.
                unsafe { core::ptr::write_bytes(ring.base as *mut u8, 0, ring.n as usize * 8) };
                ring.sw = self.r32(base + CURRENT_DRRI) & ring.mask();
                ring.wr = self.r32(base + DST_WR_INDEX) & ring.mask();
                self.w32(base + DR_BA, ring.base as u32);
                self.w32(base + DR_SIZE, ring.n);
                let c = self.r32(base + CE_CTRL1);
                self.w32(base + CE_CTRL1, c & !(1 << 17));
                self.w32(base + DST_WATERMARK, ring.n & 0xffff);
                self.ce[id].dst = Some(ring);
            }
        }
    }

    /// Queue `len` bytes at `buf` (a CE address) for sending on copy engine `id`.
    fn ce_send(&mut self, id: usize, buf: u32, len: u32, transfer_id: u32) -> Result<(), String> {
        let ctrl = CE_BASE[id];
        let ring = self.ce[id].src.as_mut().ok_or("no source ring")?;
        let mask = ring.mask();
        if (ring.sw.wrapping_sub(1).wrapping_sub(ring.wr)) & mask == 0 {
            return Err(format!("CE{id} send ring full"));
        }
        let d = ring.desc(ring.wr);
        let flags = (transfer_id << 2) & 0xfffc;
        // SAFETY: descriptor memory is ours; the chip reads it after the index update.
        unsafe {
            (d as *mut u32).write_volatile(buf);
            ((d + 4) as *mut u32).write_volatile((len & 0xffff) | flags << 16);
        }
        ring.bufs[ring.wr as usize] = buf as u64;
        ring.wr = (ring.wr + 1) & mask;
        let wr = ring.wr;
        core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
        self.w32(ctrl + SR_WR_INDEX, wr);
        Ok(())
    }

    /// One finished send on copy engine `id`, if any: the buffer it sent.
    fn ce_send_done(&mut self, id: usize) -> Option<u64> {
        let ctrl = CE_BASE[id];
        let hw_now = self.r32(ctrl + CURRENT_SRRI);
        let ring = self.ce[id].src.as_mut()?;
        if ring.hw == ring.sw {
            if hw_now == 0xffff_ffff {
                return None;
            }
            ring.hw = hw_now & ring.mask();
        }
        if ring.hw == ring.sw {
            return None;
        }
        let buf = ring.bufs[ring.sw as usize];
        // SAFETY: descriptor memory is ours.
        unsafe { ((ring.desc(ring.sw) + 4) as *mut u32).write_volatile(0) };
        ring.sw = (ring.sw + 1) & ring.mask();
        Some(buf)
    }

    /// Give copy engine `id` a buffer (a CE address) to receive into.
    fn ce_post_rx(&mut self, id: usize, buf: u32) -> Result<(), String> {
        let ctrl = CE_BASE[id];
        let ring = self.ce[id].dst.as_mut().ok_or("no destination ring")?;
        let mask = ring.mask();
        if (ring.sw.wrapping_sub(1).wrapping_sub(ring.wr)) & mask == 0 {
            return Err(format!("CE{id} receive ring full"));
        }
        let d = ring.desc(ring.wr);
        // SAFETY: descriptor memory is ours.
        unsafe {
            (d as *mut u32).write_volatile(buf);
            ((d + 4) as *mut u32).write_volatile(0);
        }
        ring.bufs[ring.wr as usize] = buf as u64;
        ring.wr = (ring.wr + 1) & mask;
        let wr = ring.wr;
        core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
        self.w32(ctrl + DST_WR_INDEX, wr);
        Ok(())
    }

    /// One completed receive on copy engine `id`: (buffer, length).
    fn ce_recv(&mut self, id: usize) -> Option<(u64, usize)> {
        let ring = self.ce[id].dst.as_mut()?;
        let d = ring.desc(ring.sw);
        // SAFETY: descriptor memory is ours; the chip writes the length last.
        let nbytes = unsafe { ((d + 4) as *const u32).read_volatile() } & 0xffff;
        if nbytes == 0 {
            return None;
        }
        // SAFETY: as above.
        unsafe { ((d + 4) as *mut u32).write_volatile(0) };
        let buf = ring.bufs[ring.sw as usize];
        ring.sw = (ring.sw + 1) & ring.mask();
        Some((buf, nbytes as usize))
    }

    fn wait_send(&mut self, id: usize, ms: u64) -> Result<(), String> {
        let end = time::deadline(ms);
        while time::rdtsc() < end {
            if self.ce_send_done(id).is_some() {
                return Ok(());
            }
            time::busy_wait_us(10);
        }
        Err(format!("CE{id} send timed out"))
    }

    fn wait_recv(&mut self, id: usize, ms: u64) -> Result<(u64, usize), String> {
        let end = time::deadline(ms);
        while time::rdtsc() < end {
            if let Some(r) = self.ce_recv(id) {
                return Ok(r);
            }
            time::busy_wait_us(10);
        }
        Err(format!("CE{id} receive timed out"))
    }

    // ---- diagnostic window: read and write the chip's memory ----

    /// Target CPU address to copy engine address (ath10k_pci_qca6174_targ_cpu_to_ce_addr).
    fn targ_to_ce(&self, addr: u32) -> u32 {
        let high = (self.r32(SOC_CORE_BASE + CORE_CTRL) & 0x7ff) << 21;
        high | if addr >= 0x10_0000 { 0x10_0000 } else { 0 } | (addr & 0xf_ffff)
    }

    fn diag_read(&mut self, addr: u32, out: &mut [u8]) -> Result<(), String> {
        let mut ce_addr = self.targ_to_ce(addr);
        for chunk in out.chunks_mut(DIAG_LIMIT) {
            let bounce = self.bounce as u32;
            self.ce_post_rx(CE_DIAG, bounce)?;
            self.ce_send(CE_DIAG, ce_addr, chunk.len() as u32, 0)?;
            self.wait_send(CE_DIAG, 20)?;
            let (_, n) = self.wait_recv(CE_DIAG, 20)?;
            if n != chunk.len() {
                return Err(format!("diag read got {n} of {} bytes", chunk.len()));
            }
            // SAFETY: the bounce page is ours and holds at least `n` bytes.
            unsafe { core::ptr::copy_nonoverlapping(self.bounce as *const u8, chunk.as_mut_ptr(), n) };
            ce_addr += n as u32;
        }
        Ok(())
    }

    fn diag_read32(&mut self, addr: u32) -> Result<u32, String> {
        let mut b = [0u8; 4];
        self.diag_read(addr, &mut b)?;
        Ok(u32::from_le_bytes(b))
    }

    #[allow(dead_code)]
    fn diag_write(&mut self, addr: u32, data: &[u8]) -> Result<(), String> {
        let mut ce_addr = self.targ_to_ce(addr);
        for chunk in data.chunks(DIAG_LIMIT) {
            // SAFETY: the bounce page is ours.
            unsafe { core::ptr::copy_nonoverlapping(chunk.as_ptr(), self.bounce as *mut u8, chunk.len()) };
            self.ce_post_rx(CE_DIAG, ce_addr)?;
            self.ce_send(CE_DIAG, self.bounce as u32, chunk.len() as u32, 0)?;
            self.wait_send(CE_DIAG, 20)?;
            let (_, n) = self.wait_recv(CE_DIAG, 20)?;
            if n != chunk.len() {
                return Err(format!("diag write moved {n} of {} bytes", chunk.len()));
            }
            ce_addr += n as u32;
        }
        Ok(())
    }

    #[allow(dead_code)]
    fn diag_write32(&mut self, addr: u32, v: u32) -> Result<(), String> {
        self.diag_write(addr, &v.to_le_bytes())
    }

    // ---- reset (ath10k pci.c) ----

    fn wait_for_target_init(&self) -> Result<u32, String> {
        let end = time::deadline(3000);
        let mut val;
        loop {
            // A reset drops our wake request: ask again, or the SoC registers read as 0.
            // (Linux wakes the chip around every register access on QCA6174.)
            let _ = self.force_wake();
            val = self.r32(FW_INDICATOR);
            if val != 0xffff_ffff && val & (FW_IND_EVENT_PENDING | FW_IND_INITIALIZED) != 0 {
                break;
            }
            if time::rdtsc() > end {
                self.intx_off();
                return Err(format!(
                    "chip did not finish starting (indicator {val:#x}, RTC state {:#x}, wake {:#x})",
                    self.local_r(RTC_STATE),
                    self.local_r(PCIE_SOC_WAKE)
                ));
            }
            // ath10k repeats this while waiting ("fix potential race"); the IO APIC
            // input stays masked, so no interrupt reaches the CPU.
            self.w32(SOC_CORE_BASE + PCIE_INTR_ENABLE, PCIE_INTR_FIRMWARE | PCIE_INTR_CE_ALL);
            let _ = self.r32(SOC_CORE_BASE + PCIE_INTR_ENABLE);
            sched::sleep_ms(10);
        }
        self.intx_off();
        if val & FW_IND_EVENT_PENDING != 0 {
            return Err(format!("chip crashed while starting (indicator {val:#x})"));
        }
        Ok(val)
    }

    fn intx_off(&self) {
        self.w32(SOC_CORE_BASE + PCIE_INTR_ENABLE, 0);
        self.w32(SOC_CORE_BASE + PCIE_INTR_CLR, PCIE_INTR_FIRMWARE | PCIE_INTR_CE_ALL);
        let _ = self.r32(SOC_CORE_BASE + PCIE_INTR_ENABLE);
    }

    fn cold_reset(&self) {
        let v = self.local_r(SOC_GLOBAL_RESET);
        self.local_w(SOC_GLOBAL_RESET, v | 1);
        sched::sleep_ms(20);
        self.local_w(SOC_GLOBAL_RESET, v & !1);
        sched::sleep_ms(20);
        let _ = self.force_wake();
    }

    fn warm_reset(&mut self) -> Result<(), String> {
        self.irq_disable();
        // si0 reset mask is 0 on QCA6174, so that part is a no-op.
        self.warm_reset_cpu();
        self.ce_init_all();
        let _ = self.wait_for_target_init();

        let lf = self.soc_r(SOC_LF_TIMER_CONTROL0);
        self.soc_w(SOC_LF_TIMER_CONTROL0, lf & !4);
        let v = self.soc_r(SOC_RESET_CONTROL);
        self.soc_w(SOC_RESET_CONTROL, v | RESET_CE);
        sched::sleep_ms(10);
        self.soc_w(SOC_RESET_CONTROL, v & !RESET_CE);

        self.warm_reset_cpu();
        self.ce_init_all();
        self.wait_for_target_init().map(|_| ())
    }

    fn warm_reset_cpu(&self) {
        self.w32(FW_INDICATOR, 0);
        let v = self.soc_r(SOC_RESET_CONTROL);
        self.soc_w(SOC_RESET_CONTROL, v | RESET_CPU_WARM);
    }

    /// QCA6174 needs a cold reset followed by a warm reset (ath10k_pci_qca6174_chip_reset).
    fn chip_reset(&mut self) -> Result<(), String> {
        self.cold_reset();
        self.ce_init_all();
        self.wait_for_target_init().map_err(|e| format!("after cold reset: {e}"))?;
        self.warm_reset().map_err(|e| format!("after warm reset: {e}"))
    }

    // ---- BMI: the boot ROM's message interface, over CE0 (out) and CE1 (in) ----

    fn bmi(&mut self, req: &[u8], resp_len: usize) -> Result<Vec<u8>, String> {
        let (req_page, resp_page) = (self.bmi_req, self.bmi_resp);
        assert!(req.len() <= 4096);
        // SAFETY: both pages are ours.
        unsafe { core::ptr::copy_nonoverlapping(req.as_ptr(), req_page as *mut u8, req.len()) };
        let result = (|| {
            if resp_len > 0 {
                self.ce_post_rx(1, resp_page as u32)?;
            }
            self.ce_send(0, req_page as u32, req.len() as u32, 0xffff_ffff)?;
            self.wait_send(0, 3000)?;
            if resp_len == 0 {
                return Ok(Vec::new());
            }
            let (_, n) = self.wait_recv(1, 3000)?;
            let n = n.min(resp_len);
            // SAFETY: the response page is ours.
            Ok(unsafe { core::slice::from_raw_parts(resp_page as *const u8, n) }.to_vec())
        })();
        if result.is_err() {
            // The chip may still write to these pages: never reuse them.
            self.bmi_req = dma_page();
            self.bmi_resp = dma_page();
        }
        result
    }
}


// ---- step 2: hand the chip its settings, load the firmware, start it ----

/// The target-side copy engine table (ath10k pci_target_ce_config_wlan, first 7 entries,
/// with QCA6174's CE5 override): pipe, direction (1 in, 2 out, 3 both), entries, max bytes, flags.
const TARGET_CE: [[u32; 5]; 7] = [
    [0, 2, 32, 256, 0],
    [1, 1, 32, 2048, 0],
    [2, 1, 64, 2048, 0],
    [3, 2, 32, 2048, 0],
    [4, 2, 256, 256, 0],
    [5, 2, 32, 2048, 0],
    [6, 3, 32, 4096, 0],
];

/// Which copy engine carries each HTC service: (service id, direction, pipe).
/// ath10k pci_target_service_to_ce_map_wlan with QCA6174's override (HTT in -> pipe 1).
const SERVICE_PIPES: [[u32; 3]; 17] = [
    [0x104, 2, 3], [0x104, 1, 2], // WMI data VO
    [0x102, 2, 3], [0x102, 1, 2], // WMI data BK
    [0x101, 2, 3], [0x101, 1, 2], // WMI data BE
    [0x103, 2, 3], [0x103, 1, 2], // WMI data VI
    [0x100, 2, 3], [0x100, 1, 2], // WMI control
    [0x001, 2, 0], [0x001, 1, 1], // HTC control
    [0xfe00, 2, 0], [0xfe00, 1, 1], // test raw streams
    [0x300, 2, 4], [0x300, 1, 1], // HTT data
    [0, 0, 0],
];

impl Wifi {
    /// ath10k_pci_init_config: tell the ROM how we set up the copy engines.
    fn init_config(&mut self) -> Result<(), String> {
        let pcie_state = self.diag_read32(HOST_INTEREST + HI_INTERCONNECT_STATE)?;
        if pcie_state == 0 {
            return Err(String::from("chip gave no PCIe state address"));
        }
        let pipe_cfg = self.diag_read32(pcie_state)?;
        let svc_map = self.diag_read32(pcie_state + 4)?;
        if pipe_cfg == 0 || svc_map == 0 {
            return Err(format!("chip gave no copy engine table addresses ({pipe_cfg:#x}, {svc_map:#x})"));
        }
        let mut cfg = Vec::new();
        for e in TARGET_CE {
            for v in e {
                cfg.extend_from_slice(&v.to_le_bytes());
            }
            cfg.extend_from_slice(&0u32.to_le_bytes()); // reserved
        }
        self.diag_write(pipe_cfg, &cfg)?;
        let mut map = Vec::new();
        for e in SERVICE_PIPES {
            for v in e {
                map.extend_from_slice(&v.to_le_bytes());
            }
        }
        self.diag_write(svc_map, &map)?;
        // pcie_state.config_flags: no L1 power saving on the link.
        let config_flags_addr = pcie_state + PCIE_STATE_CONFIG_FLAGS;
        let flags = self.diag_read32(config_flags_addr)?;
        self.diag_write32(config_flags_addr, flags & !1)?;
        // Early allocation: 9 IRAM banks on QCA6174 hw3.x.
        let ealloc = self.diag_read32(HOST_INTEREST + HI_EARLY_ALLOC)?;
        self.diag_write32(HOST_INTEREST + HI_EARLY_ALLOC, ealloc | 0x6d8a << 16 | 9)?;
        // Tell the ROM to go ahead.
        let flag2 = self.diag_read32(HOST_INTEREST + HI_OPTION_FLAG2)?;
        self.diag_write32(HOST_INTEREST + HI_OPTION_FLAG2, flag2 | 0x10)
    }

    fn wake_target_cpu(&self) {
        let v = self.r32(SOC_CORE_BASE + CORE_CTRL);
        self.w32(SOC_CORE_BASE + CORE_CTRL, v | CORE_CTRL_CPU_INTR);
    }

    fn bmi_cmd(&mut self, words: &[u32], payload: &[u8], resp_len: usize) -> Result<Vec<u8>, String> {
        let mut req = Vec::with_capacity(words.len() * 4 + payload.len());
        for w in words {
            req.extend_from_slice(&w.to_le_bytes());
        }
        req.extend_from_slice(payload);
        self.bmi(&req, resp_len)
    }

    fn bmi_read32(&mut self, item: u32) -> Result<u32, String> {
        let r = self.bmi_cmd(&[BMI_READ_MEMORY, HOST_INTEREST + item, 4], &[], 4)?;
        r.get(..4).map(|b| u32::from_le_bytes(b.try_into().unwrap())).ok_or_else(|| String::from("short BMI read"))
    }

    fn bmi_write_mem(&mut self, mut addr: u32, data: &[u8]) -> Result<(), String> {
        for chunk in data.chunks(BMI_MAX_DATA - 12) {
            let mut p = chunk.to_vec();
            p.resize((p.len() + 3) & !3, 0);
            self.bmi_cmd(&[BMI_WRITE_MEMORY, addr, p.len() as u32], &p, 0)?;
            addr += chunk.len() as u32;
        }
        Ok(())
    }

    fn bmi_write32(&mut self, item: u32, v: u32) -> Result<(), String> {
        self.bmi_write_mem(HOST_INTEREST + item, &v.to_le_bytes())
    }

    fn bmi_execute(&mut self, addr: u32, param: u32) -> Result<u32, String> {
        let r = self.bmi_cmd(&[BMI_EXECUTE, addr, param], &[], 4)?;
        r.get(..4).map(|b| u32::from_le_bytes(b.try_into().unwrap())).ok_or_else(|| String::from("short BMI execute reply"))
    }

    /// ath10k_bmi_fast_download: stream an image to `addr`, the target unpacks it.
    fn bmi_fast_download(&mut self, addr: u32, data: &[u8]) -> Result<(), String> {
        self.bmi_cmd(&[BMI_LZ_STREAM_START, addr], &[], 0)?;
        let head = data.len() & !3;
        for chunk in data[..head].chunks(BMI_MAX_DATA - 8) {
            self.bmi_cmd(&[BMI_LZ_DATA, chunk.len() as u32], chunk, 0)?;
        }
        if head < data.len() {
            let mut tail = [0u8; 4];
            tail[..data.len() - head].copy_from_slice(&data[head..]);
            self.bmi_cmd(&[BMI_LZ_DATA, 4], &tail, 0)?;
        }
        // Close the stream (and flush the target's caches) by opening a dummy one.
        self.bmi_cmd(&[BMI_LZ_STREAM_START, 0], &[], 0).map(|_| ())
    }

    /// The BMI part of ath10k_core_probe_fw + ath10k_core_start for QCA6174.
    fn boot_firmware(&mut self, fw: &FirmwareFile, subsystem: (u16, u16)) -> Result<(), String> {
        note(format!(
            "firmware {}: image {} KiB, OTP {} KiB, features {:#x}, WMI op {}, HTT op {}",
            fw.version, fw.image.len() / 1024, fw.otp.len() / 1024, fw.features, fw.wmi_op, fw.htt_op
        ));
        // Board id from the chip's OTP memory, which picks the board data in board-2.bin.
        let mut board_name = None;
        if !fw.otp.is_empty() {
            self.bmi_fast_download(PATCH_LOAD_ADDR, fw.otp)?;
            let r = self.bmi_execute(PATCH_LOAD_ADDR, BMI_PARAM_GET_EEPROM_BOARD_ID)?;
            let (board_id, chip_id) = ((r >> 10) & 0x1f, (r >> 15) & 3);
            note(format!("OTP board id {board_id}, chip id {chip_id} (result {r:#x})"));
            if r & 0xff == 0 && board_id != 0 {
                board_name = Some(format!("bus=pci,bmi-chip-id={chip_id},bmi-board-id={board_id}"));
            }
        }
        let (board, which) = find_board(board_name.as_deref(), subsystem.0, subsystem.1);
        note(format!("board data {} bytes from {which}", board.len()));

        // ath10k_init_configure_target
        self.bmi_write32(HI_APP_HOST_INTEREST, 2)?; // HTC protocol version
        let opt = self.bmi_read32(HI_OPTION_FLAG)?;
        // one device, firmware mode "AP" (as ath10k does), MAC address method 1
        self.bmi_write32(HI_OPTION_FLAG, opt | 1 << 9 | 2 << 12 | 1 << 3)?;
        self.bmi_write32(HI_BE, 0)?;
        self.bmi_write32(HI_FW_SWAP, 0)?;
        self.bmi_write32(HI_HCI_UART_PWR_MGMT_PARAMS_EXT, 0x003e)?;

        // ath10k_download_and_run_otp: board data, then run OTP for calibration.
        let ext = self.bmi_read32(HI_BOARD_EXT_DATA)?;
        if ext != 0 {
            note(format!("chip wants extended board data at {ext:#x}; QCA6174 has none, skipping"));
        }
        let board_addr = self.bmi_read32(HI_BOARD_DATA)?;
        self.bmi_write_mem(board_addr, &board[..board.len().min(BOARD_DATA_SIZE)])?;
        self.bmi_write32(HI_BOARD_DATA_INITIALIZED, 1)?;
        if !fw.otp.is_empty() {
            self.bmi_fast_download(PATCH_LOAD_ADDR, fw.otp)?;
            let r = self.bmi_execute(PATCH_LOAD_ADDR, 0)?;
            note(format!("OTP calibration result {r:#x} (this firmware ignores it)"));
        }

        // ath10k_download_fw
        let t0 = time::uptime_ms();
        self.bmi_fast_download(PATCH_LOAD_ADDR, fw.image)?;
        note(format!("firmware image sent in {} ms", time::uptime_ms() - t0));
        self.bmi_write32(HI_SERIAL_ENABLE, 0)?; // ath10k_init_uart, no UART prints
        // ath10k_bmi_done: the ROM jumps into the firmware.
        self.bmi_cmd(&[BMI_DONE], &[], 0)?;
        Ok(())
    }

    /// Hand receive buffers to the copy engines the target sends on (ath10k_pci_rx_post).
    fn rx_post_all(&mut self) -> Result<(), String> {
        for id in [1usize, 2] {
            for _ in 0..32 {
                let page = dma_page();
                self.ce_post_rx(id, page as u32)?;
                self.ce_post_rx(id, page as u32 + 2048)?;
            }
        }
        Ok(())
    }

    /// The next message from the target, with HTT data-path messages (received frames,
    /// transmit completions, peer maps) handled here rather than returned.
    fn htc_poll(&mut self) -> Option<(u8, Vec<u8>)> {
        loop {
            let (eid, msg) = self.htc_poll_raw()?;
            if self.htt_ep != 0 && eid == self.htt_ep && self.htt_event(&msg) {
                continue;
            }
            return Some((eid, msg));
        }
    }

    /// The next message from the target on CE1 or CE2, if any: (endpoint, payload).
    /// Handles the HTC header and trailer, and gives the buffer back to the chip.
    fn htc_poll_raw(&mut self) -> Option<(u8, Vec<u8>)> {
        for id in [1usize, 2] {
            if let Some((buf, n)) = self.ce_recv(id) {
                // SAFETY: the buffer is ours again and holds `n` bytes.
                let data = unsafe { core::slice::from_raw_parts(buf as *const u8, n) }.to_vec();
                let _ = self.ce_post_rx(id, buf as u32);
                if data.len() < 8 {
                    continue;
                }
                let eid = data[0];
                let flags = data[1];
                let len = u16::from_le_bytes([data[2], data[3]]) as usize;
                let trailer = if flags & 2 != 0 { data[4] as usize } else { 0 };
                let end = (8 + len).min(data.len());
                let body_end = end.saturating_sub(trailer).max(8);
                if trailer > 0 {
                    self.htc_trailer(&data[body_end..end]);
                }
                return Some((eid, data[8..body_end].to_vec()));
            }
        }
        None
    }

    fn htc_trailer(&mut self, mut t: &[u8]) {
        while t.len() >= 2 {
            let (id, len) = (t[0], t[1] as usize);
            let Some(body) = t.get(2..2 + len) else { break };
            if id == 1 {
                for c in body.chunks(2) {
                    if c.len() == 2 && (c[0] as usize) < self.credits.len() {
                        self.credits[c[0] as usize] += c[1] as u32;
                    }
                }
            }
            t = &t[2 + len..];
        }
    }

    /// ath10k_htc_wait_target: the firmware says hello on endpoint 0.
    fn htc_wait_ready(&mut self) -> Result<(), String> {
        self.rx_post_all()?;
        let end = time::deadline(3000);
        while time::rdtsc() < end {
            if let Some((eid, msg)) = self.htc_poll() {
                if eid == 0 && msg.len() >= 8 && u16::from_le_bytes([msg[0], msg[1]]) == HTC_MSG_READY {
                    let credits = u16::from_le_bytes([msg[2], msg[3]]);
                    let size = u16::from_le_bytes([msg[4], msg[5]]);
                    self.credit_size = size as u32;
                    self.total_credits = credits as u32;
                    note(format!("firmware is running: HTC ready, {credits} credits of {size} bytes, {} endpoints", msg[6]));
                    return Ok(());
                }
                note(format!("unexpected message on endpoint {eid} before HTC ready ({} bytes)", msg.len()));
            }
            let ind = self.r32(FW_INDICATOR);
            if ind & FW_IND_EVENT_PENDING != 0 {
                return Err(format!("firmware crashed while starting (indicator {ind:#x})"));
            }
            sched::sleep_ms(1);
        }
        Err(format!("firmware did not say HTC ready (indicator {:#x})", self.r32(FW_INDICATOR)))
    }
}


// ---- step 3: HTC services and WMI (the firmware's command interface, TLV flavour) ----

const HTC_MSG_CONNECT_SERVICE: u16 = 2;
const HTC_MSG_CONNECT_SERVICE_RESP: u16 = 3;
const HTC_MSG_SETUP_COMPLETE_EX: u16 = 5;
const SVC_WMI_CONTROL: u16 = 0x100;
const SVC_HTT_DATA: u16 = 0x300;

const WMI_INIT_CMDID: u32 = 0x1;
const WMI_SERVICE_READY_EVENTID: u32 = 0x1;
const WMI_READY_EVENTID: u32 = 0x2;

const TAG_ARRAY_UINT32: u16 = 0x10;
const TAG_ARRAY_STRUCT: u16 = 0x12;
const TAG_SERVICE_READY_EVENT: u16 = 0x20;
const TAG_HAL_REG_CAPABILITIES: u16 = 0x21;
const TAG_HOST_MEM_REQ: u16 = 0x22;
const TAG_READY_EVENT: u16 = 0x23;
const TAG_INIT_CMD: u16 = 0x4a;
const TAG_RESOURCE_CONFIG: u16 = 0x4b;
const TAG_HOST_MEMORY_CHUNK: u16 = 0x4c;

const WMI_SERVICE_RX_FULL_REORDER: usize = 65;

/// WMI TLV ABI version we speak (ath10k wmi-tlv.c).
const WMI_ABI: [u32; 6] = [1 << 24, 53, 0x5F41_4351, 0x0000_4C4D, 0, 0];

const NUM_VDEVS: u32 = 4;
const NUM_PEERS: u32 = 33;

fn le32(b: &[u8], o: usize) -> u32 {
    b.get(o..o + 4).map(|x| u32::from_le_bytes(x.try_into().unwrap())).unwrap_or(0)
}

/// Split a TLV buffer into (tag, value) pairs.
fn tlvs(mut b: &[u8]) -> Vec<(u16, &[u8])> {
    let mut out = Vec::new();
    while b.len() >= 4 {
        let len = u16::from_le_bytes([b[0], b[1]]) as usize;
        let tag = u16::from_le_bytes([b[2], b[3]]);
        let Some(v) = b.get(4..4 + len) else { break };
        out.push((tag, v));
        b = &b[4 + len..];
    }
    out
}

/// Builds a TLV command body.
struct Tlv(Vec<u8>);

impl Tlv {
    fn new() -> Tlv {
        Tlv(Vec::new())
    }
    fn put(&mut self, tag: u16, value: &[u8]) -> &mut Tlv {
        self.0.extend_from_slice(&(value.len() as u16).to_le_bytes());
        self.0.extend_from_slice(&tag.to_le_bytes());
        self.0.extend_from_slice(value);
        self
    }
    fn words(&mut self, tag: u16, words: &[u32]) -> &mut Tlv {
        let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        self.put(tag, &bytes)
    }
}

impl Wifi {
    /// Copy `data` into this copy engine's send buffer for the next entry and send it.
    fn ce_send_copy(&mut self, id: usize, data: &[u8], transfer_id: u32) -> Result<(), String> {
        while self.ce_send_done(id).is_some() {}
        let n = self.ce[id].src.as_ref().ok_or("no source ring")?.n as usize;
        if self.tx_pages[id].is_empty() {
            self.tx_pages[id] = (0..n).map(|_| dma_page()).collect();
        }
        if data.len() > 4096 {
            return Err(format!("message of {} bytes is too big", data.len()));
        }
        let wr = self.ce[id].src.as_ref().unwrap().wr as usize;
        let page = self.tx_pages[id][wr];
        // SAFETY: the page is ours and the ring entry using it has completed.
        unsafe { core::ptr::copy_nonoverlapping(data.as_ptr(), page as *mut u8, data.len()) };
        self.ce_send(id, page as u32, data.len() as u32, transfer_id)
    }

    fn htc_send(&mut self, eid: u8, payload: &[u8]) -> Result<(), String> {
        let pipe = match eid {
            0 => 0,
            e if e == self.wmi_ep => 3,
            e if e == self.htt_ep => 4,
            _ => return Err(format!("no pipe for endpoint {eid}")),
        };
        let mut m = Vec::with_capacity(8 + payload.len());
        // Ask for a credit report with every message on a flow-controlled endpoint (WMI),
        // as ath10k does; without it this firmware never hands credits back.
        let flags = if eid != 0 && eid == self.wmi_ep { 0x01 } else { 0 };
        m.extend_from_slice(&[eid, flags]);
        m.extend_from_slice(&(payload.len() as u16).to_le_bytes());
        m.extend_from_slice(&[0, self.htc_seq, 0, 0]);
        self.htc_seq = self.htc_seq.wrapping_add(1);
        m.extend_from_slice(payload);
        if eid == self.wmi_ep && eid != 0 {
            // WMI is flow controlled: each message costs credits the firmware hands back.
            let cost = (m.len() as u32).div_ceil(self.credit_size.max(1));
            let end = time::deadline(2000);
            while self.credits[eid as usize] < cost {
                if time::rdtsc() > end {
                    return Err(String::from("firmware gave no WMI credits back"));
                }
                if let Some((e, msg)) = self.htc_poll() {
                    self.pending.push((e, msg));
                } else {
                    sched::sleep_ms(1);
                }
            }
            self.credits[eid as usize] -= cost;
        }
        self.ce_send_copy(pipe, &m, eid as u32)
    }

    /// Wait for a message on endpoint 0 with HTC message id `want`.
    fn htc_wait_ctrl(&mut self, want: u16, ms: u64) -> Result<Vec<u8>, String> {
        let end = time::deadline(ms);
        while time::rdtsc() < end {
            match self.htc_poll() {
                Some((0, msg)) if msg.len() >= 2 && u16::from_le_bytes([msg[0], msg[1]]) == want => return Ok(msg),
                Some(other) => self.pending.push(other),
                None => sched::sleep_ms(1),
            }
        }
        Err(format!("no HTC control message {want} from the firmware"))
    }

    fn htc_connect(&mut self, service: u16) -> Result<u8, String> {
        let mut flags: u16 = 0;
        if service == SVC_WMI_CONTROL {
            flags |= (self.total_credits.min(255) as u16) << 8; // receive allocation
        } else {
            flags |= 1 << 3; // no credit flow control
        }
        let mut m = Vec::new();
        m.extend_from_slice(&HTC_MSG_CONNECT_SERVICE.to_le_bytes());
        m.extend_from_slice(&service.to_le_bytes());
        m.extend_from_slice(&flags.to_le_bytes());
        m.extend_from_slice(&[0, 0]);
        self.htc_send(0, &m)?;
        let r = self.htc_wait_ctrl(HTC_MSG_CONNECT_SERVICE_RESP, 1000)?;
        if r.len() < 8 || r[4] != 0 {
            return Err(format!("firmware refused service {service:#x} (status {})", r.get(4).copied().unwrap_or(255)));
        }
        let eid = r[5];
        if service == SVC_WMI_CONTROL {
            self.credits[eid as usize % 9] = self.total_credits;
        }
        Ok(eid)
    }

    fn wmi_send(&mut self, cmd: u32, body: &[u8]) -> Result<(), String> {
        let mut m = Vec::with_capacity(4 + body.len());
        m.extend_from_slice(&cmd.to_le_bytes());
        m.extend_from_slice(body);
        let ep = self.wmi_ep;
        self.htc_send(ep, &m)
    }

    /// Next WMI event (id, TLV body), waiting up to `ms`. Other messages are kept.
    fn wmi_event(&mut self, ms: u64) -> Option<(u32, Vec<u8>)> {
        let end = time::deadline(ms);
        loop {
            if let Some(i) = self.pending.iter().position(|(e, _)| *e == self.wmi_ep) {
                let (_, m) = self.pending.remove(i);
                if m.len() >= 4 {
                    return Some((le32(&m, 0) & 0xff_ffff, m[4..].to_vec()));
                }
                continue;
            }
            match self.htc_poll() {
                Some(msg) => self.pending.push(msg),
                None if time::rdtsc() > end => return None,
                None => sched::sleep_ms(1),
            }
            while self.pending.len() > 256 {
                self.pending.remove(0);
            }
        }
    }

    fn wmi_wait(&mut self, id: u32, ms: u64) -> Result<Vec<u8>, String> {
        let end = time::deadline(ms);
        while time::rdtsc() < end {
            if let Some((ev, body)) = self.wmi_event(10) {
                if ev == id {
                    return Ok(body);
                }
                self.other_event(ev);
            }
        }
        Err(format!("no WMI event {id:#x} from the firmware"))
    }

    /// Remember an event id nobody waited for (once each), for diagnostics.
    fn other_event(&mut self, ev: u32) {
        if !self.other_events.contains(&ev) && self.other_events.len() < 32 {
            self.other_events.push(ev);
        }
    }

    fn has_service(&self, bit: usize) -> bool {
        self.services.get(bit / 32).is_some_and(|w| w >> (bit % 32) & 1 != 0)
    }

    /// ath10k_core_start after HTC ready, up to the WMI ready event.
    fn start_wmi(&mut self) -> Result<(), String> {
        self.htt_ep = self.htc_connect(SVC_HTT_DATA)?;
        self.wmi_ep = self.htc_connect(SVC_WMI_CONTROL)?;
        let mut m = Vec::new();
        m.extend_from_slice(&HTC_MSG_SETUP_COMPLETE_EX.to_le_bytes());
        m.extend_from_slice(&[0u8; 2 + 4 + 4]); // pad, flags, bundle size + pad
        self.htc_send(0, &m[..12])?;
        note(format!("services connected: WMI on endpoint {}, HTT on endpoint {}", self.wmi_ep, self.htt_ep));

        let ready = self.wmi_wait(WMI_SERVICE_READY_EVENTID, 3000)?;
        let mut mem_reqs = Vec::new();
        for (tag, v) in tlvs(&ready) {
            match tag {
                TAG_SERVICE_READY_EVENT => {
                    note(format!(
                        "firmware build {:#x}, ABI {}.{}, {} RF chains, max {} scan channels, phy caps {:#x}",
                        le32(v, 0), le32(v, 4) >> 24, le32(v, 8), le32(v, 36), le32(v, 76), le32(v, 28)
                    ));
                }
                TAG_ARRAY_UINT32 if self.services.is_empty() => {
                    self.services = v.chunks(4).map(|c| le32(c, 0)).collect();
                }
                TAG_ARRAY_STRUCT => {
                    for (t, r) in tlvs(v) {
                        if t == TAG_HOST_MEM_REQ {
                            mem_reqs.push([le32(r, 0), le32(r, 4), le32(r, 8), le32(r, 12)]);
                        }
                    }
                }
                TAG_HAL_REG_CAPABILITIES => self.reg_caps = v.to_vec(),
                _ => {}
            }
        }

        // Host memory the firmware asked for (ath10k_wmi_event_service_ready_work).
        let mut chunks = Vec::new();
        for [req_id, unit_size, info, num_units] in mem_reqs {
            let units = if info & 0b110 != 0 {
                NUM_PEERS + 1
            } else if info & 1 != 0 {
                NUM_VDEVS + 1
            } else {
                num_units
            };
            let bytes = units as u64 * ((unit_size as u64 + 3) & !3);
            let pages = bytes.div_ceil(4096);
            let addr = frames::alloc_contiguous(pages, 1 << 32)
                .ok_or_else(|| format!("no {} KiB of contiguous memory for the firmware", bytes / 1024))?;
            note(format!("firmware memory request {req_id}: {units} x {unit_size} bytes at {addr:#x}"));
            chunks.push((req_id, addr as u32, bytes as u32));
        }

        let full_reorder = self.has_service(WMI_SERVICE_RX_FULL_REORDER);
        let mut cfg = [0u32; 49];
        let set = |cfg: &mut [u32; 49], i: usize, v: u32| cfg[i] = v;
        set(&mut cfg, 0, NUM_VDEVS);
        set(&mut cfg, 1, NUM_PEERS);
        if full_reorder {
            set(&mut cfg, 2, NUM_VDEVS);
            set(&mut cfg, 3, NUM_VDEVS);
        }
        set(&mut cfg, 4, 2); // peer keys
        set(&mut cfg, 5, NUM_PEERS * 2); // tids
        set(&mut cfg, 6, 0x10); // ast skid limit
        set(&mut cfg, 7, 7); // tx chains
        set(&mut cfg, 8, 7); // rx chains
        cfg[9] = 0x64;
        cfg[10] = 0x64;
        cfg[11] = 0x64;
        cfg[12] = 0x28;
        cfg[13] = 1; // rx decap: native wifi
        cfg[14] = 4; // scan max pending
        cfg[15] = NUM_VDEVS; // bmiss offload
        cfg[16] = NUM_VDEVS; // roam offload
        cfg[17] = 8; // roam ap profiles
        cfg[21] = 0x400; // tx dbg log size
        cfg[22] = 0x20; // wds entries
        cfg[27] = 2; // gtk offload
        cfg[28] = 1024 + 32; // msdu descriptors
        cfg[29] = 2; // max frag entries
        cfg[30] = 1; // tdls vdevs
        cfg[31] = 0x20; // tdls conn table
        cfg[32] = 2; // beacon tx offload
        cfg[33] = 5; // multicast filters
        cfg[34] = 22; // wow filters
        cfg[35] = 6; // keep alive patterns
        cfg[37] = 1;
        cfg[38] = 1;
        cfg[43] = 1 << 9; // host capab: mgmt bundle tx completion
        // cfg has 44 fields; trim the spare words.
        let cfg = &cfg[..44];

        let mut init = Vec::new();
        for w in WMI_ABI {
            init.extend_from_slice(&w.to_le_bytes());
        }
        init.extend_from_slice(&(chunks.len() as u32).to_le_bytes());
        let mut chunk_tlvs = Tlv::new();
        for (req_id, addr, bytes) in &chunks {
            chunk_tlvs.words(TAG_HOST_MEMORY_CHUNK, &[*req_id, *addr, *bytes, 0]);
        }
        let mut body = Tlv::new();
        body.put(TAG_INIT_CMD, &init);
        body.words(TAG_RESOURCE_CONFIG, cfg);
        body.put(TAG_ARRAY_STRUCT, &chunk_tlvs.0);
        let body = body.0;
        self.wmi_send(WMI_INIT_CMDID, &body)?;

        let ready = self.wmi_wait(WMI_READY_EVENTID, 3000)?;
        for (tag, v) in tlvs(&ready) {
            if tag == TAG_READY_EVENT && v.len() >= 24 + 8 {
                // abi (6 words), then struct wmi_mac_addr (6 bytes + 2 pad), then status
                self.mac.copy_from_slice(&v[24..30]);
                let status = le32(v, 32);
                note(format!(
                    "firmware ready: MAC address {}, status {status}",
                    self.mac.iter().map(|b| format!("{b:02x}")).collect::<Vec<_>>().join(":")
                ));
            }
        }
        if !self.other_events.is_empty() {
            let ids: Vec<String> = self.other_events.iter().map(|e| format!("{e:#x}")).collect();
            note(format!("other firmware events so far: {}", ids.join(" ")));
            self.other_events.clear();
        }
        self.htt_setup()
    }
}


// ---- step 4: scan for networks ----

const WMI_START_SCAN_CMDID: u32 = 0x3001;
const WMI_SCAN_CHAN_LIST_CMDID: u32 = 0x3003;
const WMI_VDEV_CREATE_CMDID: u32 = 0x5001;
const WMI_PDEV_SET_REGDOMAIN_CMDID: u32 = 0x4001;
const TAG_PDEV_SET_REGDOMAIN_CMD: u16 = 0x51;
const WMI_SCAN_EVENTID: u32 = 0x3001;
const WMI_MGMT_RX_EVENTID: u32 = 0x7001;

const TAG_ARRAY_BYTE: u16 = 0x11;
const TAG_ARRAY_FIXED_STRUCT: u16 = 0x13;
const TAG_SCAN_EVENT: u16 = 0x24;
const TAG_MGMT_RX_HDR: u16 = 0x2c;
const TAG_START_SCAN_CMD: u16 = 0x4d;
const TAG_SCAN_CHAN_LIST_CMD: u16 = 0x4f;
const TAG_CHANNEL: u16 = 0x50;
const TAG_VDEV_CREATE_CMD: u16 = 0x56;

/// Channels we listen on: 2.4 GHz 1-13 and the 5 GHz channels allowed nearly everywhere.
const CHANNELS: [u32; 22] = [
    2412, 2417, 2422, 2427, 2432, 2437, 2442, 2447, 2452, 2457, 2462, 2467, 2472,
    5180, 5200, 5220, 5240, 5745, 5765, 5785, 5805, 5825,
];

/// A network heard during a scan.
#[derive(Clone)]
pub struct Bss {
    pub bssid: [u8; 6],
    pub ssid: String,
    pub channel: u32,
    pub rssi: i32,
    /// "WPA2", "WPA", "WEP" or "open".
    pub security: &'static str,
    /// The full beacon / probe response body (fixed fields + IEs), for connecting later.
    #[allow(dead_code)]
    pub ies: Vec<u8>,
}

fn mac_str(m: &[u8]) -> String {
    m.iter().map(|b| format!("{b:02x}")).collect::<Vec<_>>().join(":")
}

/// Parse a beacon or probe response (802.11 management frame).
fn parse_beacon(frame: &[u8], channel: u32, rssi: i32) -> Option<Bss> {
    if frame.len() < 36 {
        return None;
    }
    let subtype = (frame[0] >> 4) & 0xf;
    if frame[0] & 0x0c != 0 || !(subtype == 8 || subtype == 5) {
        return None; // not a management beacon / probe response
    }
    let bssid: [u8; 6] = frame[16..22].try_into().ok()?;
    let capability = u16::from_le_bytes([frame[34], frame[35]]);
    let mut ssid = String::new();
    let (mut rsn, mut wpa, mut ds_channel) = (false, false, None);
    let mut ies = &frame[36..];
    while ies.len() >= 2 {
        let (id, len) = (ies[0], ies[1] as usize);
        let Some(v) = ies.get(2..2 + len) else { break };
        match id {
            0 => ssid = v.iter().map(|&c| if (0x20..0x7f).contains(&c) { c as char } else { '?' }).collect(),
            3 if len == 1 => ds_channel = Some(v[0] as u32),
            48 => rsn = true,
            221 if v.starts_with(&[0x00, 0x50, 0xf2, 0x01]) => wpa = true,
            _ => {}
        }
        ies = &ies[2 + len..];
    }
    let security = if rsn {
        "WPA2"
    } else if wpa {
        "WPA"
    } else if capability & 0x10 != 0 {
        "WEP"
    } else {
        "open"
    };
    Some(Bss { bssid, ssid, channel: ds_channel.unwrap_or(channel), rssi, security, ies: frame[24..].to_vec() })
}

impl Wifi {
    /// Chip and ring state, for when something hangs.
    fn diagnostics(&mut self) -> String {
        let mut out = format!(
            "indicator {:#x}, WMI credits {} of {}, pending {}, reg caps rd {:#x}/{:#x}",
            self.r32(FW_INDICATOR),
            self.credits[self.wmi_ep as usize % 9],
            self.total_credits,
            self.pending.len(),
            le32(&self.reg_caps, 0),
            le32(&self.reg_caps, 4)
        );
        for id in [0usize, 1, 2, 3, 4] {
            let base = CE_BASE[id];
            if let Some(r) = &self.ce[id].src {
                out += &format!("; CE{id} send sw {} wr {} hw {}", r.sw, r.wr, self.r32(base + CURRENT_SRRI));
            }
            if let Some(r) = &self.ce[id].dst {
                out += &format!("; CE{id} recv sw {} wr {} hw {}", r.sw, r.wr, self.r32(base + CURRENT_DRRI));
            }
        }
        if !self.other_events.is_empty() {
            let ids: Vec<String> = self.other_events.iter().map(|e| format!("{e:#x}")).collect();
            out += &format!("; other events {}", ids.join(" "));
        }
        out
    }

    fn ensure_vdev(&mut self) -> Result<(), String> {
        if self.vdev_ready {
            return Ok(());
        }
        // Regulatory domain from the chip's own EEPROM, as ath10k_regd_update sends it
        // (no conformance test limits: 0xff). Without it the radio may stay 5 GHz-only.
        let rd = le32(&self.reg_caps, 0) & 0xffff;
        let mut body = Tlv::new();
        body.words(TAG_PDEV_SET_REGDOMAIN_CMD, &[0, rd, rd, rd, 0xff, 0xff]);
        self.wmi_send(WMI_PDEV_SET_REGDOMAIN_CMDID, &body.0)?;

        // Channel list for the firmware's scanner (ath10k_update_channel_list).
        let mut chans = Tlv::new();
        for &mhz in &CHANNELS {
            let mode = if mhz < 3000 { 5 } else { 4 }; // 11ng / 11na HT20
            let flags = mode | 1 << 11 | if mhz > 3000 { 1 << 7 } else { 0 }; // HT allowed, 5 GHz passive
            let power = 40u32; // 20 dBm in half-dB steps
            chans.words(TAG_CHANNEL, &[mhz, mhz, 0, flags, power << 8 | power << 16, power << 8]);
        }
        let mut body = Tlv::new();
        body.words(TAG_SCAN_CHAN_LIST_CMD, &[CHANNELS.len() as u32]);
        body.put(TAG_ARRAY_STRUCT, &chans.0);
        self.wmi_send(WMI_SCAN_CHAN_LIST_CMDID, &body.0)?;

        // One station interface, vdev 0, with the chip's own MAC address.
        let mut cmd = Vec::new();
        for w in [0u32, 2, 0] {
            cmd.extend_from_slice(&w.to_le_bytes());
        }
        cmd.extend_from_slice(&self.mac);
        cmd.extend_from_slice(&[0, 0]);
        let mut body = Tlv::new();
        body.put(TAG_VDEV_CREATE_CMD, &cmd);
        self.wmi_send(WMI_VDEV_CREATE_CMDID, &body.0)?;
        self.vdev_ready = true;
        Ok(())
    }

    /// Listen on every channel (passive scan) and collect the networks heard.
    fn scan(&mut self) -> Result<Vec<Bss>, String> {
        self.ensure_vdev()?;
        let mut common = [0u32; 15];
        common[0] = 0xA000; // scan id: the firmware only reports host scans (0xA000 prefix)
        common[1] = 1 | 0xA000; // request id
        common[2] = 0; // vdev
        common[3] = 1; // priority low
        common[4] = 0x1 | 0x2 | 0x4 | 0x8 | 0x10 | 0x100; // events we want
        common[5] = 50; // active dwell
        common[6] = 150; // passive dwell
        common[7] = 50;
        common[8] = 500;
        common[12] = 20000; // max scan time
        common[13] = 5; // probe delay
        common[14] = (0x1 | 0x10) ^ 0x20; // passive, channel stats; TLV inverts the probe filter flag
        let mut cmd: Vec<u32> = common.to_vec();
        cmd.extend_from_slice(&[0, CHANNELS.len() as u32, 1, 0, 0, 3]); // burst, chans, bssids, ssids, ie len, probes
        cmd.extend_from_slice(&[0, 0, 0, 0]); // mac addr + mask (not randomised)
        let mut body = Tlv::new();
        body.words(TAG_START_SCAN_CMD, &cmd);
        body.words(TAG_ARRAY_UINT32, &CHANNELS);
        body.put(TAG_ARRAY_FIXED_STRUCT, &[]);
        body.put(TAG_ARRAY_FIXED_STRUCT, &[0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0, 0]);
        body.put(TAG_ARRAY_BYTE, &[]);
        self.wmi_send(WMI_START_SCAN_CMDID, &body.0)?;
        sched::sleep_ms(50);
        note(format!("scan: start sent; {}", self.diagnostics()));

        let mut found: Vec<Bss> = Vec::new();
        let mut seen: Vec<(u32, usize)> = Vec::new();
        let end = time::deadline(25_000);
        while time::rdtsc() < end {
            let Some((ev, body)) = self.wmi_event(100) else { continue };
            match seen.iter_mut().find(|(e, _)| *e == ev) {
                Some((_, n)) => *n += 1,
                None => {
                    note(format!("scan: first WMI event {ev:#x} ({} bytes)", body.len()));
                    seen.push((ev, 1));
                }
            }
            match ev {
                WMI_SCAN_EVENTID => {
                    for (tag, v) in tlvs(&body) {
                        if tag != TAG_SCAN_EVENT {
                            continue;
                        }
                        let (kind, reason) = (le32(v, 0), le32(v, 4));
                        if kind & 0x40 != 0 {
                            return Err(format!("firmware could not start the scan (reason {reason})"));
                        }
                        if kind & 0x2 != 0 {
                            found.sort_by(|a, b| b.rssi.cmp(&a.rssi));
                            return Ok(found);
                        }
                    }
                }
                WMI_MGMT_RX_EVENTID => {
                    let (mut hdr, mut frame) = (None, None);
                    for (tag, v) in tlvs(&body) {
                        match tag {
                            TAG_MGMT_RX_HDR => hdr = Some(v),
                            TAG_ARRAY_BYTE => frame = Some(v),
                            _ => {}
                        }
                    }
                    let (Some(h), Some(f)) = (hdr, frame) else { continue };
                    let len = (le32(h, 16) as usize).min(f.len());
                    let rssi = le32(h, 4) as i32 - 95; // SNR over the noise floor
                    if let Some(bss) = parse_beacon(&f[..len], le32(h, 0), rssi) {
                        match found.iter_mut().find(|b| b.bssid == bss.bssid) {
                            Some(old) => {
                                if bss.rssi > old.rssi || old.ssid.is_empty() {
                                    *old = bss;
                                }
                            }
                            None => found.push(bss),
                        }
                    }
                }
                other => self.other_event(other),
            }
        }
        let ev: Vec<String> = seen.iter().map(|(e, n)| format!("{e:#x} x{n}")).collect();
        note(format!("scan: events {}, {} networks so far", ev.join(", "), found.len()));
        note(self.diagnostics());
        Err(String::from("scan did not finish in 25 s"))
    }
}


// ---- HTT: the data path. The firmware needs a host receive ring before it hands us frames ----

const HTT_RX_RING_ENTRIES: u32 = 256;
/// Buffers in the ring: what may come in while our thread waits its turn.
const HTT_RX_FILL: u32 = 240;

impl Wifi {
    /// Wait for a message on the HTT endpoint whose first byte (message type) is `want`.
    fn htt_wait(&mut self, want: u8, ms: u64) -> Result<Vec<u8>, String> {
        let end = time::deadline(ms);
        while time::rdtsc() < end {
            if let Some(i) = self.pending.iter().position(|(e, m)| *e == self.htt_ep && m.first() == Some(&want)) {
                return Ok(self.pending.remove(i).1);
            }
            match self.htc_poll() {
                Some(m) => self.pending.push(m),
                None => sched::sleep_ms(1),
            }
        }
        Err(format!("no HTT message {want} from the firmware"))
    }

    /// ath10k_htt_setup: version handshake, receive ring, aggregation limits.
    fn htt_setup(&mut self) -> Result<(), String> {
        let ep = self.htt_ep;
        self.htc_send(ep, &[0, 0, 0, 0])?; // VERSION_REQ
        let conf = self.htt_wait(0, 1000)?; // VERSION_CONF
        note(format!("HTT version {}.{}", conf.get(2).copied().unwrap_or(0), conf.get(1).copied().unwrap_or(0)));

        // The receive ring: an array of buffer addresses plus a "fill index" word the
        // firmware reads to see how many buffers we have given it.
        let ring = dma_page();
        let idx_page = dma_page();
        let mut bufs = Vec::new();
        for i in 0..HTT_RX_FILL {
            let b = if i % 2 == 0 { dma_page() } else { bufs[i as usize - 1] + 2048 };
            bufs.push(b);
            // SAFETY: the ring page is ours.
            unsafe { ((ring + i as u64 * 4) as *mut u32).write_volatile(b as u32) };
        }
        // SAFETY: the index page is ours.
        unsafe { (idx_page as *mut u32).write_volatile(HTT_RX_FILL) };
        self.rx_ring = ring;
        self.rx_idx = idx_page;
        self.rx_bufs = bufs;
        self.rx_rd = 0;
        self.rx_fill = HTT_RX_FILL;

        let flags: u16 = 0xffff; // every descriptor part and every frame kind
        // Offsets (in 4-byte words) of the parts of struct htt_rx_desc_v1, as ath10k computes them.
        let offsets: [u16; 10] = [59, 75, 21, 31, 3, 20, 6, 10, 1, 2];
        let mut m = alloc::vec![2u8, 1, 0, 0]; // RX_RING_CFG, one ring
        m.extend_from_slice(&(idx_page as u32).to_le_bytes());
        m.extend_from_slice(&(ring as u32).to_le_bytes());
        m.extend_from_slice(&(HTT_RX_RING_ENTRIES as u16).to_le_bytes());
        m.extend_from_slice(&2048u16.to_le_bytes());
        m.extend_from_slice(&flags.to_le_bytes());
        m.extend_from_slice(&(HTT_RX_FILL as u16).to_le_bytes());
        for o in offsets {
            m.extend_from_slice(&o.to_le_bytes());
        }
        self.htc_send(ep, &m)?;
        self.htc_send(ep, &[5, 64, 3, 0])?; // AGGR_CFG: 64 A-MPDU, 3 A-MSDU subframes
        note(format!("HTT receive ring set up: {HTT_RX_FILL} buffers"));
        Ok(())
    }
}

// ---- step 5: the data path (HTT receive ring and transmit) ----

/// Byte offsets inside a receive buffer (struct htt_rx_desc_v1, then the frame).
const RXD_ATTENTION: u64 = 4;
const RXD_FRAG_INFO: u64 = 8;
const RXD_MSDU_START: u64 = 24;
const RXD_PAYLOAD: u64 = 300;
const RX_MSDU_MAX: u32 = 1920 - 300;
const RX_ATT_MSDU_DONE: u32 = 1 << 31;
/// FCS, decrypt, MPDU length and MSDU length errors.
const RX_ATT_ERRORS: u32 = 1 << 30 | 1 << 29 | 1 << 27 | 1 << 17;
const TX_POOL: usize = 256;
/// Received frames kept until they are looked at.
const RX_WAITING: usize = 512;

fn rd32(addr: u64) -> u32 {
    // SAFETY: callers pass addresses inside our own DMA pages.
    unsafe { (addr as *const u32).read_volatile() }
}

fn wr32(addr: u64, v: u32) {
    // SAFETY: callers pass addresses inside our own DMA pages.
    unsafe { (addr as *mut u32).write_volatile(v) }
}

impl Wifi {
    /// Handle an HTT message from the firmware. False means "not ours, pass it on".
    fn htt_event(&mut self, m: &[u8]) -> bool {
        match m.first().copied() {
            None | Some(0) => return false, // version confirmation: htt_wait wants it
            Some(1) => self.rx_drain(),
            Some(4) if m.len() >= 4 => {
                let id = u16::from_le_bytes([m[2], m[3]]);
                self.peer_map.retain(|(i, _)| *i != id);
            }
            Some(3) if m.len() >= 10 => {
                let id = u16::from_le_bytes([m[2], m[3]]);
                let addr: [u8; 6] = m[4..10].try_into().unwrap();
                self.peer_map.push((id, addr));
            }
            Some(7) if m.len() >= 3 => {
                let status = m[1] & 7;
                for i in 0..m[2] as usize {
                    if let Some(b) = m.get(4 + 2 * i..6 + 2 * i) {
                        self.tx_done.push((u16::from_le_bytes([b[0], b[1]]), status));
                        if status != 0 {
                            TX_FAIL.fetch_add(1, Relaxed);
                        }
                    }
                }
            }
            Some(0xb) => self.sec_ind += 1,
            Some(0xe) if m.len() >= 12 => {
                self.tx_done.push((le32(m, 4) as u16, le32(m, 8) as u8));
            }
            Some(0x12) => {
                if !self.rx_in_order {
                    note(String::from("firmware delivers frames in-order (by buffer address)"));
                    self.rx_in_order = true;
                }
                self.rx_in_order_ind(m);
            }
            Some(_) => {}
        }
        while self.tx_done.len() > 64 {
            self.tx_done.remove(0);
        }
        true
    }

    /// Give a receive buffer back to the firmware at the end of the filled part of the ring.
    fn rx_recycle(&mut self, buf: u64) {
        wr32(buf + RXD_ATTENTION, 0);
        wr32(self.rx_ring + (self.rx_fill % HTT_RX_RING_ENTRIES) as u64 * 4, buf as u32);
        self.rx_fill = self.rx_fill.wrapping_add(1);
        wr32(self.rx_idx, self.rx_fill % HTT_RX_RING_ENTRIES);
    }

    fn rx_keep(&mut self, att: u32, data: Vec<u8>) {
        if att & RX_ATT_ERRORS != 0 || data.is_empty() {
            self.rx_dropped += 1;
            return;
        }
        if self.rx_frames.len() >= RX_WAITING {
            self.rx_frames.pop_front();
            self.rx_dropped += 1;
        }
        self.rx_frames.push_back(data);
    }

    /// Take finished frames off the receive ring in order (ath10k_htt_rx_amsdu_pop).
    fn rx_drain(&mut self) {
        if self.rx_ring == 0 || self.rx_in_order {
            return;
        }
        for _ in 0..HTT_RX_FILL {
            let slot = self.rx_rd % HTT_RX_RING_ENTRIES;
            let buf = rd32(self.rx_ring + slot as u64 * 4) as u64;
            let att = rd32(buf + RXD_ATTENTION);
            if att & RX_ATT_MSDU_DONE == 0 {
                break;
            }
            let len = (rd32(buf + RXD_MSDU_START) & 0x3fff).min(RX_MSDU_MAX) as usize;
            let chained = (rd32(buf + RXD_FRAG_INFO) >> 16) & 0xff;
            // SAFETY: the buffer is ours and the firmware has finished writing it.
            let data = unsafe { core::slice::from_raw_parts((buf + RXD_PAYLOAD) as *const u8, len) }.to_vec();
            self.rx_rd = self.rx_rd.wrapping_add(1);
            self.rx_recycle(buf);
            // Long frames continue in more buffers (no descriptor). We drop those for now.
            for _ in 0..chained {
                let slot = self.rx_rd % HTT_RX_RING_ENTRIES;
                let next = rd32(self.rx_ring + slot as u64 * 4) as u64;
                self.rx_rd = self.rx_rd.wrapping_add(1);
                self.rx_recycle(next);
            }
            self.rx_keep(if chained > 0 { RX_ATT_ERRORS } else { att }, data);
        }
    }

    /// In-order indication: a list of (buffer address, length) (ath10k_htt_rx_pop_paddr32_list).
    fn rx_in_order_ind(&mut self, m: &[u8]) {
        if m.len() < 8 {
            return;
        }
        let offload = m[1] & 1 != 0;
        let count = u16::from_le_bytes([m[6], m[7]]) as usize;
        for i in 0..count {
            let Some(d) = m.get(8 + 8 * i..16 + 8 * i) else { break };
            let buf = le32(d, 0) as u64;
            let len = (u16::from_le_bytes([d[4], d[5]]) as u32).min(RX_MSDU_MAX) as usize;
            if !self.rx_bufs.contains(&buf) {
                continue;
            }
            let att = rd32(buf + RXD_ATTENTION);
            // SAFETY: one of our receive buffers, handed back to us by this message.
            let data = unsafe { core::slice::from_raw_parts((buf + RXD_PAYLOAD) as *const u8, len) }.to_vec();
            self.rx_recycle(buf);
            if offload || att & RX_ATT_MSDU_DONE == 0 {
                self.rx_dropped += 1;
            } else {
                self.rx_keep(att, data);
            }
        }
    }

    /// Send one 802.11 frame through HTT (ath10k_htt_tx_32). `mgmt` frames carry their
    /// full 802.11 header; data frames use the native Wi-Fi format (3-address header, no
    /// QoS field, then LLC/SNAP). Returns the msdu id the completion will name.
    fn htt_tx(&mut self, frame: &[u8], mgmt: bool) -> Result<u16, String> {
        if frame.len() > 4096 - 64 {
            return Err(String::from("frame too big"));
        }
        if self.tx_pool.is_empty() {
            self.tx_pool = (0..TX_POOL).map(|_| dma_page()).collect();
        }
        let id = self.tx_next % TX_POOL as u16;
        self.tx_next = self.tx_next.wrapping_add(1);
        let page = self.tx_pool[id as usize];
        let data = page + 64;
        // SAFETY: the page is ours; its last frame has long been sent.
        unsafe { core::ptr::copy_nonoverlapping(frame.as_ptr(), data as *mut u8, frame.len()) };
        // Fragment list for data frames: (address, length) pairs, ending with zeros.
        wr32(page, data as u32);
        wr32(page + 4, frame.len() as u32);
        wr32(page + 8, 0);
        wr32(page + 12, 0);
        let (kind, tid, frags) = if mgmt { (3u8, 17u16, data) } else { (1, 16, page) };
        let flags0: u8 = 1 | kind << 5; // 802.11 header present, packet type
        let flags1: u16 = tid << 6 | 1 << 11; // vdev 0, extended tid, no tx inspection
        let mut m = Vec::with_capacity(16 + 52);
        m.push(1); // TX_FRM
        m.push(flags0);
        m.extend_from_slice(&flags1.to_le_bytes());
        m.extend_from_slice(&(frame.len() as u16).to_le_bytes());
        m.extend_from_slice(&id.to_le_bytes());
        m.extend_from_slice(&(frags as u32).to_le_bytes());
        m.extend_from_slice(&0xffffu16.to_le_bytes()); // peer id: invalid (firmware looks it up)
        m.extend_from_slice(&0u16.to_le_bytes()); // frequency: the vdev's own channel
        // The firmware classifies the frame from these first bytes.
        let prefetch = frame.len().min(50).div_ceil(4) * 4;
        m.extend_from_slice(&frame[..frame.len().min(prefetch)]);
        m.resize(16 + prefetch, 0);
        let ep = self.htt_ep;
        self.htc_send(ep, &m)?;
        Ok(id)
    }

    /// Wait for the firmware to report frame `id` sent. Some(status) or None on timeout.
    fn wait_tx(&mut self, id: u16, ms: u64) -> Option<u8> {
        let end = time::deadline(ms);
        loop {
            if let Some(i) = self.tx_done.iter().position(|(d, _)| *d == id) {
                return Some(self.tx_done.remove(i).1);
            }
            if time::rdtsc() > end {
                return None;
            }
            self.pump(5);
        }
    }

    /// Let messages flow for up to `ms`: WMI events go to `pending`, HTT is handled.
    fn pump(&mut self, ms: u64) {
        let end = time::deadline(ms);
        loop {
            match self.htc_poll() {
                Some(m) => {
                    self.pending.push(m);
                    while self.pending.len() > 256 {
                        self.pending.remove(0);
                    }
                }
                None if time::rdtsc() > end => return,
                None => sched::sleep_ms(1),
            }
        }
    }
}


// ---- step 6: join a network (open or WPA2-Personal) ----

const WMI_VDEV_START_REQUEST_CMDID: u32 = 0x5003;
const WMI_VDEV_UP_CMDID: u32 = 0x5005;
const WMI_VDEV_INSTALL_KEY_CMDID: u32 = 0x5009;
const WMI_PEER_CREATE_CMDID: u32 = 0x6001;
const WMI_PEER_SET_PARAM_CMDID: u32 = 0x6004;
const WMI_PEER_ASSOC_CMDID: u32 = 0x6005;
const WMI_STA_POWERSAVE_MODE_CMDID: u32 = 0x9001;
const WMI_VDEV_START_RESP_EVENTID: u32 = 0x5001;
const TAG_VDEV_START_RESPONSE_EVENT: u16 = 0x28;
const TAG_VDEV_START_REQUEST_CMD: u16 = 0x58;
const TAG_VDEV_UP_CMD: u16 = 0x5c;
const TAG_VDEV_INSTALL_KEY_CMD: u16 = 0x60;
const TAG_PEER_CREATE_CMD: u16 = 0x61;
const TAG_PEER_SET_PARAM_CMD: u16 = 0x64;
const TAG_PEER_ASSOC_COMPLETE_CMD: u16 = 0x65;
const TAG_VHT_RATE_SET: u16 = 0x66;
const TAG_STA_POWERSAVE_MODE_CMD: u16 = 0x6c;
const WMI_VDEV_STOP_CMDID: u32 = 0x5006;
const WMI_VDEV_DOWN_CMDID: u32 = 0x5007;
const WMI_PEER_DELETE_CMDID: u32 = 0x6002;
const WMI_VDEV_STOPPED_EVENTID: u32 = 0x5002;
const TAG_VDEV_STOP_CMD: u16 = 0x5d;
const TAG_VDEV_DOWN_CMD: u16 = 0x5e;
const TAG_PEER_DELETE_CMD: u16 = 0x62;
const WMI_SERVICE_MGMT_TX_WMI: usize = 76;
const PEER_AUTHORIZE: u32 = 3;
const PEER_FLAG_AUTH: u32 = 0x1;
const PEER_FLAG_NEED_PTK_4_WAY: u32 = 0x4;
const CIPHER_AES_CCM: u32 = 4;

/// RSN suite selectors (00-0F-AC-n).
const SUITE_CCMP: [u8; 4] = [0x00, 0x0f, 0xac, 4];
const SUITE_PSK: [u8; 4] = [0x00, 0x0f, 0xac, 2];

/// The network we are joined to.
#[allow(dead_code)]
pub struct Link {
    pub ssid: String,
    pub bssid: [u8; 6],
    pub channel: u32,
    pub aid: u16,
    pub secure: bool,
    /// Key confirmation / encryption keys from the 4-way handshake (for group key renewals).
    kck: [u8; 16],
    kek: [u8; 16],
    pub ip: [u8; 4],
    pub mask: [u8; 4],
    pub router: [u8; 4],
    pub dns: [u8; 4],
}

/// MAC address as WMI wants it: 6 bytes and 2 bytes of padding.
fn mac8(m: &[u8; 6]) -> [u8; 8] {
    [m[0], m[1], m[2], m[3], m[4], m[5], 0, 0]
}

fn channel_mhz(ch: u32) -> u32 {
    match ch {
        14 => 2484,
        1..=13 => 2407 + 5 * ch,
        _ => 5000 + 5 * ch,
    }
}

/// Information elements of a beacon body (after the 12 bytes of fixed fields).
fn ies_of(body: &[u8]) -> Vec<(u8, &[u8])> {
    let mut out = Vec::new();
    let mut p = body.get(12..).unwrap_or(&[]);
    while p.len() >= 2 {
        let (id, len) = (p[0], p[1] as usize);
        let Some(v) = p.get(2..2 + len) else { break };
        out.push((id, v));
        p = &p[2 + len..];
    }
    out
}

/// Check the network's RSN element and build ours (CCMP + PSK), or say why we can't join.
fn our_rsn_ie(ap: &[u8]) -> Result<Vec<u8>, String> {
    let bad = || String::from("the network's security settings could not be read");
    let group: [u8; 4] = ap.get(2..6).ok_or_else(bad)?.try_into().unwrap();
    let mut p = 6;
    let suites = |p: &mut usize| -> Option<Vec<[u8; 4]>> {
        let n = u16::from_le_bytes(ap.get(*p..*p + 2)?.try_into().ok()?) as usize;
        let list = (0..n).map(|i| ap.get(*p + 2 + 4 * i..*p + 6 + 4 * i).map(|s| s.try_into().unwrap())).collect();
        *p += 2 + 4 * n;
        list
    };
    let pairwise = suites(&mut p).ok_or_else(bad)?;
    let akms = suites(&mut p).ok_or_else(bad)?;
    let caps = ap.get(p..p + 2).map(|c| u16::from_le_bytes([c[0], c[1]])).unwrap_or(0);
    if !pairwise.contains(&SUITE_CCMP) {
        return Err(String::from("the network does not offer AES (CCMP) encryption"));
    }
    if !akms.contains(&SUITE_PSK) {
        return Err(String::from("the network does not use a WPA2 password (maybe WPA3-only or enterprise)"));
    }
    if group != SUITE_CCMP {
        return Err(String::from("the network uses TKIP for broadcasts (WPA/WPA2 mixed mode), not supported yet"));
    }
    if caps & 0x40 != 0 {
        return Err(String::from("the network requires protected management frames (WPA3), not supported yet"));
    }
    let mut ie = alloc::vec![48u8, 20, 1, 0];
    ie.extend_from_slice(&SUITE_CCMP); // group
    ie.extend_from_slice(&[1, 0]);
    ie.extend_from_slice(&SUITE_CCMP); // pairwise
    ie.extend_from_slice(&[1, 0]);
    ie.extend_from_slice(&SUITE_PSK);
    ie.extend_from_slice(&[0, 0]); // capabilities
    Ok(ie)
}

/// An EAPOL-Key frame (802.1X version 1, RSN descriptor), MIC filled in if `kck` is given.
fn eapol_key(info: u16, replay: &[u8], nonce: &[u8; 32], data: &[u8], kck: &[u8]) -> Vec<u8> {
    let body_len = 95 + data.len();
    let mut f = alloc::vec![1u8, 3];
    f.extend_from_slice(&(body_len as u16).to_be_bytes());
    f.push(2); // RSN key descriptor
    f.extend_from_slice(&info.to_be_bytes());
    f.extend_from_slice(&0u16.to_be_bytes()); // key length: 0 from the station
    f.extend_from_slice(replay);
    f.extend_from_slice(nonce);
    f.extend_from_slice(&[0u8; 16 + 8 + 8 + 16]); // IV, RSC, id, MIC
    f.extend_from_slice(&(data.len() as u16).to_be_bytes());
    f.extend_from_slice(data);
    let mic = crypto::eapol_mic(kck, &f);
    f[81..97].copy_from_slice(&mic);
    f
}

fn eapol_mic_ok(frame: &[u8], kck: &[u8]) -> bool {
    if frame.len() < 99 {
        return false;
    }
    let mut copy = frame.to_vec();
    copy[81..97].fill(0);
    crypto::eapol_mic(kck, &copy)[..] == frame[81..97]
}

/// The payload of a received native Wi-Fi data frame: (source address, ethertype, payload).
fn parse_data_frame(f: &[u8]) -> Option<([u8; 6], u16, &[u8])> {
    if f.len() < 24 || f[0] & 0x0c != 0x08 {
        return None;
    }
    let mut hdr = 24;
    if f[1] & 3 == 3 {
        hdr += 6;
    }
    if f[0] & 0x80 != 0 {
        hdr += 2;
    }
    // Source address: addr3 when coming from the AP (FromDS), else addr2.
    let sa: [u8; 6] = if f[1] & 2 != 0 { f[16..22].try_into().ok()? } else { f[10..16].try_into().ok()? };
    let llc = f.get(hdr..hdr + 8)?;
    if llc[..6] != [0xaa, 0xaa, 0x03, 0, 0, 0] {
        return None;
    }
    Some((sa, u16::from_be_bytes([llc[6], llc[7]]), &f[hdr + 8..]))
}

impl Wifi {
    fn wmi_tlv(&mut self, cmd: u32, tag: u16, value: &[u8]) -> Result<(), String> {
        let mut body = Tlv::new();
        body.put(tag, value);
        self.wmi_send(cmd, &body.0)
    }

    /// Wait for a management frame of `subtype` from `bssid`, via the WMI mgmt rx event.
    /// A deauthentication or disassociation from it ends the wait with an error.
    fn wait_mgmt(&mut self, subtype: u8, bssid: &[u8; 6], ms: u64) -> Result<Option<Vec<u8>>, String> {
        let end = time::deadline(ms);
        while time::rdtsc() < end {
            let Some((ev, body)) = self.wmi_event(10) else { continue };
            if ev != WMI_MGMT_RX_EVENTID {
                self.other_event(ev);
                continue;
            }
            let (mut hdr, mut frame) = (None, None);
            for (tag, v) in tlvs(&body) {
                match tag {
                    TAG_MGMT_RX_HDR => hdr = Some(v),
                    TAG_ARRAY_BYTE => frame = Some(v),
                    _ => {}
                }
            }
            let (Some(h), Some(f)) = (hdr, frame) else { continue };
            let f = &f[..(le32(h, 16) as usize).min(f.len())];
            // Beacons from our access point: how strong it is now (Wi-Fi window graph).
            if f.len() >= 24 && f[0] == 0x80 && f[10..16] == bssid[..] {
                note_signal(le32(h, 4) as i32 - 95);
            }
            if f.len() < 24 || f[10..16] != bssid[..] || f[4..10] != self.mac[..] {
                continue;
            }
            let st = f[0] >> 4;
            if st == 12 || st == 10 {
                let reason = f.get(24..26).map(|r| u16::from_le_bytes([r[0], r[1]])).unwrap_or(0);
                let what = if st == 12 { "deauthenticated" } else { "disassociated" };
                return Err(format!("the access point {what} us (reason {reason})"));
            }
            if st == subtype {
                return Ok(Some(f.to_vec()));
            }
        }
        Ok(None)
    }

    /// The next EAPOL frame from the access point.
    fn wait_eapol(&mut self, bssid: &[u8; 6], ms: u64) -> Result<Option<Vec<u8>>, String> {
        let end = time::deadline(ms);
        loop {
            while let Some(f) = self.rx_frames.pop_front() {
                if let Some((sa, 0x888e, payload)) = parse_data_frame(&f) {
                    if sa == *bssid && payload.len() >= 4 {
                        let len = (4 + u16::from_be_bytes([payload[2], payload[3]]) as usize).min(payload.len());
                        return Ok(Some(payload[..len].to_vec()));
                    }
                }
            }
            if time::rdtsc() > end {
                return Ok(None);
            }
            // Mgmt frames (a deauth) arrive as WMI events; anything else is kept.
            if let Some((ev, body)) = self.wmi_event(5) {
                if ev == WMI_MGMT_RX_EVENTID {
                    self.pending.insert(0, (self.wmi_ep, [&ev.to_le_bytes()[..], &body].concat()));
                    if let Err(e) = self.wait_mgmt(0xff, bssid, 20) {
                        return Err(e);
                    }
                } else {
                    self.other_event(ev);
                }
            }
        }
    }

    fn send_eapol(&mut self, bssid: &[u8; 6], eapol: &[u8]) -> Result<u16, String> {
        let mut f = alloc::vec![0x08u8, 0x01, 0, 0]; // data, to the AP
        f.extend_from_slice(bssid);
        f.extend_from_slice(&self.mac);
        f.extend_from_slice(bssid);
        f.extend_from_slice(&[0, 0]);
        f.extend_from_slice(&[0xaa, 0xaa, 0x03, 0, 0, 0, 0x88, 0x8e]);
        f.extend_from_slice(eapol);
        self.htt_tx(&f, false)
    }

    fn mgmt_frame(&mut self, subtype: u8, bssid: &[u8; 6], body: &[u8]) -> Vec<u8> {
        let mut f = alloc::vec![subtype << 4, 0, 0, 0];
        f.extend_from_slice(bssid);
        f.extend_from_slice(&self.mac);
        f.extend_from_slice(bssid);
        f.extend_from_slice(&(self.mgmt_seq << 4).to_le_bytes());
        self.mgmt_seq = (self.mgmt_seq + 1) & 0xfff;
        f.extend_from_slice(body);
        f
    }

    fn install_key(&mut self, bssid: &[u8; 6], idx: u32, group: bool, key: &[u8]) -> Result<(), String> {
        let mut c = Vec::new();
        c.extend_from_slice(&0u32.to_le_bytes()); // vdev
        c.extend_from_slice(&mac8(bssid));
        c.extend_from_slice(&idx.to_le_bytes());
        c.extend_from_slice(&(group as u32).to_le_bytes()); // 0 pairwise, 1 group
        c.extend_from_slice(&CIPHER_AES_CCM.to_le_bytes());
        c.extend_from_slice(&[0u8; 24 + 32]); // sequence counters
        c.extend_from_slice(&(key.len() as u32).to_le_bytes());
        c.extend_from_slice(&[0u8; 8]); // no MIC keys for CCMP
        let mut body = Tlv::new();
        body.put(TAG_VDEV_INSTALL_KEY_CMD, &c);
        let mut k = key.to_vec();
        k.resize(key.len().div_ceil(4) * 4, 0);
        body.put(TAG_ARRAY_BYTE, &k);
        let before = self.sec_ind;
        self.wmi_send(WMI_VDEV_INSTALL_KEY_CMDID, &body.0)?;
        let end = time::deadline(1000);
        while self.sec_ind == before && time::rdtsc() < end {
            self.pump(5);
        }
        if self.sec_ind == before {
            note(format!("{} key sent (no confirmation from the firmware)", if group { "group" } else { "pairwise" }));
        }
        Ok(())
    }

    /// `join`, and after one that failed the firmware is told at once that it is over.
    fn join_or_leave(&mut self, bss: &Bss, pmk: Option<[u8; 32]>) -> Result<(), String> {
        let r = self.join(bss, pmk);
        if self.link.is_none() && !r.as_ref().is_err_and(|e| stuck(e)) {
            self.leave();
        }
        r
    }

    /// Join `bss`. `pmk` is needed for WPA2 networks.
    fn join(&mut self, bss: &Bss, pmk: Option<[u8; 32]>) -> Result<(), String> {
        if self.link.is_some() {
            // Switching networks: drop this one first (leave() below tells the firmware).
            crate::inet::down(crate::inet::Iface::Wifi);
        }
        step(&format!("Connecting to {}...", bss.ssid));
        self.ensure_vdev()?;
        // A failed join or a disconnect left the vdev started: a second VDEV_START on it
        // gets no answer and the firmware stops handing back WMI credits.
        self.leave();
        if self.has_service(WMI_SERVICE_MGMT_TX_WMI) {
            note(String::from("firmware prefers management frames over WMI (not used yet)"));
        }
        let bssid = bss.bssid;
        let ies = ies_of(&bss.ies);
        let rsn = ies.iter().find(|(id, _)| *id == 48).map(|(_, v)| *v);
        let our_rsn = match rsn {
            Some(ap) => Some(our_rsn_ie(ap)?),
            None if bss.security == "open" => None,
            None => return Err(format!("{} security is not supported", bss.security)),
        };
        if our_rsn.is_some() && pmk.is_none() {
            return Err(String::from("no password for this network"));
        }
        let mhz = channel_mhz(bss.channel);
        let five = mhz > 3000;
        let bcn_int = bss.ies.get(8..10).map(|b| u16::from_le_bytes([b[0], b[1]]) as u32).unwrap_or(100);

        // Power save off, so the radio stays awake for the AP's frames.
        let mut c = Vec::new();
        c.extend_from_slice(&0u32.to_le_bytes());
        c.extend_from_slice(&0u32.to_le_bytes());
        self.wmi_tlv(WMI_STA_POWERSAVE_MODE_CMDID, TAG_STA_POWERSAVE_MODE_CMD, &c)?;

        // Tune the station interface to the AP's channel (legacy 11a / 11g rates).
        let mode = if five { 0 } else { 1 };
        let mut cmd = Vec::new();
        for w in [0u32, 0, bcn_int, 1, 0, 0] {
            cmd.extend_from_slice(&w.to_le_bytes()); // vdev, requestor, beacon int, dtim, flags, ssid len
        }
        cmd.extend_from_slice(&[0u8; 32]);
        cmd.extend_from_slice(&[0u8; 16]); // beacon rate, power, NoA count, hw ack
        let power = 40u32;
        let mut body = Tlv::new();
        body.put(TAG_VDEV_START_REQUEST_CMD, &cmd);
        body.words(TAG_CHANNEL, &[mhz, mhz, 0, mode, power << 8 | power << 16, power << 8]);
        body.put(TAG_ARRAY_STRUCT, &[]);
        self.wmi_send(WMI_VDEV_START_REQUEST_CMDID, &body.0)?;
        self.vdev_started = true;
        let resp = self.wmi_wait(WMI_VDEV_START_RESP_EVENTID, 2000)?;
        if let Some((_, v)) = tlvs(&resp).into_iter().find(|(t, _)| *t == TAG_VDEV_START_RESPONSE_EVENT) {
            if le32(v, 12) != 0 {
                self.vdev_started = false;
                return Err(format!("firmware could not tune to channel {} (status {})", bss.channel, le32(v, 12)));
            }
        }
        note(format!("tuned to channel {} ({mhz} MHz)", bss.channel));

        // The AP as a peer of our interface.
        let mut c = Vec::new();
        c.extend_from_slice(&0u32.to_le_bytes());
        c.extend_from_slice(&mac8(&bssid));
        c.extend_from_slice(&0u32.to_le_bytes());
        self.wmi_tlv(WMI_PEER_CREATE_CMDID, TAG_PEER_CREATE_CMD, &c)?;
        self.ap_peer = Some(bssid);
        let end = time::deadline(1000);
        while !self.peer_map.iter().any(|(_, a)| *a == bssid) && time::rdtsc() < end {
            self.pump(5);
        }
        match self.peer_map.iter().find(|(_, a)| *a == bssid) {
            Some((id, _)) => note(format!("access point added as peer {id}")),
            None => note(String::from("access point added as a peer (no peer id reported)")),
        }

        // Open System authentication.
        step(&format!("Joining {}...", bss.ssid));
        let mut authed = false;
        for attempt in 0..3 {
            let f = self.mgmt_frame(11, &bssid, &[0, 0, 1, 0, 0, 0]);
            let id = self.htt_tx(&f, true)?;
            let sent = self.wait_tx(id, 300);
            if let Some(resp) = self.wait_mgmt(11, &bssid, 500)? {
                let status = resp.get(28..30).map(|s| u16::from_le_bytes([s[0], s[1]])).unwrap_or(0xffff);
                if status != 0 {
                    return Err(format!("the access point refused authentication (status {status})"));
                }
                authed = true;
                break;
            }
            note(format!("no answer to authentication (try {}, send status {sent:?})", attempt + 1));
        }
        if !authed {
            return Err(String::from("the access point did not answer"));
        }

        // Association request: capabilities, listen interval, SSID, rates, RSN.
        let mut capab: u16 = 0x0001; // ESS
        if our_rsn.is_some() {
            capab |= 0x0010;
        }
        if !five {
            capab |= 0x0020 | 0x0400; // short preamble, short slot time
        }
        let mut b = Vec::new();
        b.extend_from_slice(&capab.to_le_bytes());
        b.extend_from_slice(&10u16.to_le_bytes());
        b.push(0);
        b.push(bss.ssid.len() as u8);
        b.extend_from_slice(bss.ssid.as_bytes());
        let mut rates = Vec::new();
        for id in [1u8, 50] {
            if let Some((_, v)) = ies.iter().find(|(i, _)| *i == id) {
                b.push(id);
                b.push(v.len() as u8);
                b.extend_from_slice(v);
                rates.extend(v.iter().map(|r| r & 0x7f));
            }
        }
        if let Some(ie) = &our_rsn {
            b.extend_from_slice(ie);
        }
        let mut assoc = None;
        for attempt in 0..3 {
            let f = self.mgmt_frame(0, &bssid, &b);
            let id = self.htt_tx(&f, true)?;
            let sent = self.wait_tx(id, 300);
            if let Some(resp) = self.wait_mgmt(1, &bssid, 500)? {
                assoc = Some(resp);
                break;
            }
            note(format!("no answer to association (try {}, send status {sent:?})", attempt + 1));
        }
        let resp = assoc.ok_or("the access point did not answer the association request")?;
        let field = |o: usize| resp.get(o..o + 2).map(|s| u16::from_le_bytes([s[0], s[1]])).unwrap_or(0xffff);
        let (ap_caps, status, aid) = (field(24), field(26), field(28) & 0x3fff);
        if status != 0 {
            return Err(format!("the access point refused association (status {status})"));
        }
        note(format!("associated, id {aid}"));

        // Tell the firmware about the AP: legacy rates, and whether keys follow.
        let mut legacy: Vec<u8> = rates
            .iter()
            .map(|&r| if !five && matches!(r, 2 | 4 | 11 | 22) { r | 0x80 } else { r })
            .collect();
        legacy.truncate(44);
        let mut c = Vec::new();
        c.extend_from_slice(&mac8(&bssid));
        let flags = PEER_FLAG_AUTH | if our_rsn.is_some() { PEER_FLAG_NEED_PTK_4_WAY } else { 0 };
        for w in [0u32, 1, aid as u32, flags, ap_caps as u32, 10, 0, 0, 0, 0, 1, 0, mode, 0, 0, legacy.len() as u32, 0] {
            c.extend_from_slice(&w.to_le_bytes());
        }
        let mut body = Tlv::new();
        body.put(TAG_PEER_ASSOC_COMPLETE_CMD, &c);
        let mut lr = legacy.clone();
        lr.resize(legacy.len().div_ceil(4) * 4, 0);
        body.put(TAG_ARRAY_BYTE, &lr);
        body.put(TAG_ARRAY_BYTE, &[]);
        body.words(TAG_VHT_RATE_SET, &[0, 0, 0, 0]);
        self.wmi_send(WMI_PEER_ASSOC_CMDID, &body.0)?;

        let mut c = Vec::new();
        c.extend_from_slice(&0u32.to_le_bytes());
        c.extend_from_slice(&(aid as u32).to_le_bytes());
        c.extend_from_slice(&mac8(&bssid));
        self.wmi_tlv(WMI_VDEV_UP_CMDID, TAG_VDEV_UP_CMD, &c)?;
        self.vdev_up = true;

        let (mut kck, mut kek) = ([0u8; 16], [0u8; 16]);
        if let (Some(rsn_ie), Some(pmk)) = (&our_rsn, pmk) {
            step("Checking the password...");
            (kck, kek) = self.four_way(&bssid, &pmk, rsn_ie)?;
        }

        let mut c = Vec::new();
        c.extend_from_slice(&0u32.to_le_bytes());
        c.extend_from_slice(&mac8(&bssid));
        c.extend_from_slice(&PEER_AUTHORIZE.to_le_bytes());
        c.extend_from_slice(&1u32.to_le_bytes());
        self.wmi_tlv(WMI_PEER_SET_PARAM_CMDID, TAG_PEER_SET_PARAM_CMD, &c)?;
        self.link = Some(Link {
            ssid: bss.ssid.clone(),
            bssid,
            channel: bss.channel,
            aid,
            secure: our_rsn.is_some(),
            kck,
            kek,
            ip: [0; 4],
            mask: [0; 4],
            router: [0; 4],
            dns: [0; 4],
        });
        note(format!("connected to \"{}\" ({})", bss.ssid, if our_rsn.is_some() { "WPA2" } else { "open" }));
        crate::desktop::notify(Some(3), "Wi-Fi", &format!("Connected to {}", bss.ssid));
        JOINED_AT.store(time::uptime_ms(), Relaxed);
        SIGNAL_HIST.lock().clear();
        note_signal(bss.rssi);
        *LINK_SECURITY.lock() = bss.security;
        let opts = options(&bss.ssid);
        match opts.static_ip {
            Some([ip, mask, router, dns]) => {
                step("Using the address you set...");
                let link = self.link.as_mut().ok_or("not connected")?;
                (link.ip, link.mask, link.router, link.dns) = (ip, mask, router, dns);
                crate::inet::configure(crate::inet::Iface::Wifi, self.mac, ip, mask, router, dns);
                note(format!("manual address {} (router {}, DNS {})", net::ip_str(&ip), net::ip_str(&router), net::ip_str(&dns)));
            }
            None => {
                step("Getting an address...");
                self.dhcp()?;
                DHCP_AT.store(time::uptime_ms(), Relaxed);
                if let (Some(dns), Some(link)) = (opts.dns, self.link.as_mut()) {
                    link.dns = dns;
                    crate::inet::configure(crate::inet::Iface::Wifi, self.mac, link.ip, link.mask, link.router, dns);
                }
            }
        }
        step("");
        Ok(())
    }

    /// ath10k's disassociation order: vdev down, delete the AP peer (wait for its unmap),
    /// stop the vdev (wait for the stopped event). Leaves the interface ready to join again.
    fn leave(&mut self) {
        self.link = None;
        if core::mem::take(&mut self.vdev_up) {
            let _ = self.wmi_tlv(WMI_VDEV_DOWN_CMDID, TAG_VDEV_DOWN_CMD, &0u32.to_le_bytes());
        }
        if let Some(bssid) = self.ap_peer.take() {
            let mut c = 0u32.to_le_bytes().to_vec();
            c.extend_from_slice(&mac8(&bssid));
            if self.wmi_tlv(WMI_PEER_DELETE_CMDID, TAG_PEER_DELETE_CMD, &c).is_ok() {
                let end = time::deadline(500);
                while self.peer_map.iter().any(|(_, a)| *a == bssid) && time::rdtsc() < end {
                    self.pump(5);
                }
            }
            self.peer_map.retain(|(_, a)| *a != bssid);
        }
        if core::mem::take(&mut self.vdev_started) {
            if self.wmi_tlv(WMI_VDEV_STOP_CMDID, TAG_VDEV_STOP_CMD, &0u32.to_le_bytes()).is_ok() {
                if let Err(e) = self.wmi_wait(WMI_VDEV_STOPPED_EVENTID, 1000) {
                    note(format!("leaving the network: {e}"));
                }
            }
        }
    }

    /// The WPA2 4-way handshake (IEEE 802.11 12.7.6), then key installation.
    fn four_way(&mut self, bssid: &[u8; 6], pmk: &[u8; 32], rsn_ie: &[u8]) -> Result<([u8; 16], [u8; 16]), String> {
        let m1 = self.wait_eapol(bssid, 3000)?.ok_or("the access point did not start the key handshake")?;
        if m1.len() < 99 || m1[1] != 3 {
            return Err(String::from("first handshake message is not an EAPOL key frame"));
        }
        let info = u16::from_be_bytes([m1[5], m1[6]]);
        if info & 0x0008 == 0 || info & 0x0080 == 0 || info & 0x0100 != 0 {
            return Err(format!("unexpected first handshake message (key info {info:#06x})"));
        }
        let anonce: [u8; 32] = m1[17..49].try_into().unwrap();
        let snonce = crypto::random32();
        let (a1, a2) = if bssid[..] < self.mac[..] { (*bssid, self.mac) } else { (self.mac, *bssid) };
        let (n1, n2) = if anonce < snonce { (anonce, snonce) } else { (snonce, anonce) };
        let data = [&a1[..], &a2, &n1, &n2].concat();
        let ptk = crypto::prf(pmk, b"Pairwise key expansion", &data, 48);
        let (kck, kek, tk) = (&ptk[..16], &ptk[16..32], &ptk[32..48]);

        let m2 = eapol_key(0x010a, &m1[9..17], &snonce, rsn_ie, kck);
        self.send_eapol(bssid, &m2)?;
        note(String::from("handshake 1/4 received, 2/4 sent"));

        let m3 = loop {
            // A router that doesn't like our answer says nothing, or ends it (reason 15 or 2):
            // both mean that its password is another one.
            let m = self
                .wait_eapol(bssid, 6000)
                .map_err(|e| format!("no handshake message 3 (wrong password?): {e}"))?
                .ok_or("no handshake message 3 (wrong password?)")?;
            let i = u16::from_be_bytes([m[5], m[6]]);
            if i & 0x0100 == 0 {
                // A repeated message 1: the AP did not get our answer. Send it again.
                self.send_eapol(bssid, &m2)?;
                continue;
            }
            break m;
        };
        if !eapol_mic_ok(&m3, kck) {
            return Err(String::from("the password is wrong (handshake check failed)"));
        }
        if m3[17..49] != anonce {
            return Err(String::from("handshake message 3 does not match message 1"));
        }
        let dlen = u16::from_be_bytes([m3[97], m3[98]]) as usize;
        let wrapped = m3.get(99..99 + dlen).ok_or("handshake message 3 is cut short")?;
        let kek: [u8; 16] = kek.try_into().unwrap();
        let plain = crypto::aes_key_unwrap(&kek, wrapped).ok_or("could not unwrap the group key")?;
        let mut gtk = None;
        let mut p = &plain[..];
        while p.len() >= 2 {
            let (id, len) = (p[0], p[1] as usize);
            let Some(v) = p.get(2..2 + len) else { break };
            if id == 0xdd && len >= 6 && v[..4] == [0x00, 0x0f, 0xac, 1] {
                gtk = Some(((v[4] & 3) as u32, v[6..].to_vec()));
            }
            if id == 0xdd && len == 0 {
                break; // padding
            }
            p = &p[2 + len..];
        }
        let (gtk_idx, gtk) = gtk.ok_or("handshake message 3 carried no group key")?;

        let m4 = eapol_key(0x030a, &m3[9..17], &[0u8; 32], &[], kck);
        let id = self.send_eapol(bssid, &m4)?;
        let st = self.wait_tx(id, 500);
        note(format!("handshake 3/4 received, 4/4 sent (status {st:?})"));

        self.install_key(bssid, 0, false, tk)?;
        self.install_key(bssid, gtk_idx, true, &gtk[..gtk.len().min(16)])?;
        note(format!("keys installed (group key {gtk_idx})"));
        Ok((kck.try_into().unwrap(), kek))
    }
}

// ---- step 7: IP over Wi-Fi (DHCP, ARP replies, group key renewals) ----

/// Option `code` from a DHCP reply, if present.
fn dhcp_option(p: &[u8], code: u8) -> Option<&[u8]> {
    let mut i = 240;
    while i + 1 < p.len() && p[i] != 255 {
        if p[i] == 0 {
            i += 1;
            continue;
        }
        let len = p[i + 1] as usize;
        let v = p.get(i + 2..i + 2 + len)?;
        if p[i] == code {
            return Some(v);
        }
        i += 2 + len;
    }
    None
}

impl Wifi {
    /// Send an Ethernet frame (dst, src, type, payload) as a native Wi-Fi frame to the AP.
    fn send_ethernet(&mut self, eth: &[u8]) -> Result<u16, String> {
        let link = self.link.as_ref().ok_or("not connected")?;
        let bssid = link.bssid;
        let mut f = alloc::vec![0x08u8, 0x01, 0, 0];
        f.extend_from_slice(&bssid);
        f.extend_from_slice(&self.mac);
        f.extend_from_slice(&eth[0..6]); // final destination
        f.extend_from_slice(&[0, 0]);
        f.extend_from_slice(&[0xaa, 0xaa, 0x03, 0, 0, 0]);
        f.extend_from_slice(&eth[12..]); // ethertype + payload
        TX_PKTS.fetch_add(1, Relaxed);
        TX_BYTES.fetch_add(eth.len() as u64, Relaxed);
        self.htt_tx(&f, false)
    }

    /// Received IPv4 UDP datagrams for `port`: (source IP, payload). Other frames are
    /// handled (ARP, EAPOL) or dropped.
    fn recv_udp(&mut self, port: u16) -> Option<([u8; 4], Vec<u8>)> {
        while let Some(f) = self.rx_frames.pop_front() {
            RX_PKTS.fetch_add(1, Relaxed);
            RX_BYTES.fetch_add(f.len() as u64, Relaxed);
            let Some((sa, kind, payload)) = parse_data_frame(&f) else { continue };
            match kind {
                0x0806 => {
                    self.answer_arp(sa, payload);
                    crate::inet::input(crate::inet::Iface::Wifi, 0x0806, payload);
                }
                0x888e => {
                    let eapol = payload.to_vec();
                    self.group_rekey(&eapol);
                }
                0x0800 if payload.len() >= 28 => {
                    let ihl = (payload[0] & 0xf) as usize * 4;
                    if payload[9] != 17 || payload.len() < ihl + 8 {
                        crate::inet::input(crate::inet::Iface::Wifi, 0x0800, payload);
                        continue;
                    }
                    let u = &payload[ihl..];
                    if u16::from_be_bytes([u[2], u[3]]) != port || port == 0 {
                        crate::inet::input(crate::inet::Iface::Wifi, 0x0800, payload);
                        continue;
                    }
                    let ulen = (u16::from_be_bytes([u[4], u[5]]) as usize).clamp(8, u.len());
                    let src: [u8; 4] = payload[12..16].try_into().unwrap();
                    return Some((src, u[8..ulen].to_vec()));
                }
                _ => {}
            }
        }
        None
    }

    /// Answer "who has <our IP>?" so the router can reach us.
    fn answer_arp(&mut self, _sa: [u8; 6], a: &[u8]) {
        let Some(ip) = self.link.as_ref().map(|l| l.ip) else { return };
        if a.len() < 28 || ip == [0; 4] || a[6..8] != [0, 1] || a[24..28] != ip {
            return;
        }
        let mut r = Vec::with_capacity(42);
        r.extend_from_slice(&a[8..14]);
        r.extend_from_slice(&self.mac);
        r.extend_from_slice(&[0x08, 0x06, 0, 1, 0x08, 0, 6, 4, 0, 2]);
        r.extend_from_slice(&self.mac);
        r.extend_from_slice(&ip);
        r.extend_from_slice(&a[8..18]);
        let _ = self.send_ethernet(&r);
    }

    /// Group key handshake (the AP renews the broadcast key now and then).
    fn group_rekey(&mut self, m: &[u8]) {
        let Some(link) = self.link.as_ref() else { return };
        let (bssid, kck, kek) = (link.bssid, link.kck, link.kek);
        if m.len() < 99 || m[1] != 3 {
            return;
        }
        let info = u16::from_be_bytes([m[5], m[6]]);
        if info & 0x0008 != 0 || info & 0x0100 == 0 || !eapol_mic_ok(m, &kck) {
            return;
        }
        let dlen = u16::from_be_bytes([m[97], m[98]]) as usize;
        let Some(plain) = m.get(99..99 + dlen).and_then(|w| crypto::aes_key_unwrap(&kek, w)) else { return };
        let mut p = &plain[..];
        while p.len() >= 2 {
            let (id, len) = (p[0], p[1] as usize);
            let Some(v) = p.get(2..2 + len) else { break };
            if id == 0xdd && len >= 22 && v[..4] == [0x00, 0x0f, 0xac, 1] {
                let idx = (v[4] & 3) as u32;
                let gtk = v[6..22].to_vec();
                let reply = eapol_key(0x0302, &m[9..17], &[0u8; 32], &[], &kck);
                let _ = self.send_eapol(&bssid, &reply);
                let _ = self.install_key(&bssid, idx, true, &gtk);
                note(format!("group key renewed (key {idx})"));
                return;
            }
            p = &p[2 + len..];
        }
    }

    /// Get an IPv4 address from the network's DHCP server.
    fn dhcp(&mut self) -> Result<(), String> {
        let mac = self.mac;
        let xid = u32::from_be_bytes([mac[2], mac[3], mac[4], mac[5]]) ^ time::rdtsc() as u32;
        let bcast = |p: &[u8]| net::udp_frame(mac, [0xff; 6], [0; 4], [255; 4], 68, 67, p);
        for attempt in 0..4 {
            self.send_ethernet(&bcast(&net::dhcp_packet(mac, xid, 1, &[])))?;
            let mut offer = None;
            let end = time::deadline(3000);
            while offer.is_none() && time::rdtsc() < end {
                self.pump(10);
                while let Some((_, p)) = self.recv_udp(68) {
                    if let Some((2, yi, server, _)) = net::parse_dhcp(&p, xid) {
                        offer = Some((yi, server));
                    }
                }
            }
            let Some((yi, server)) = offer else {
                note(format!("no DHCP offer yet (try {}, {} frames dropped)", attempt + 1, self.rx_dropped));
                continue;
            };
            let mut extra = alloc::vec![50u8, 4];
            extra.extend_from_slice(&yi);
            extra.extend_from_slice(&[54, 4]);
            extra.extend_from_slice(&server);
            self.send_ethernet(&bcast(&net::dhcp_packet(mac, xid, 3, &extra)))?;
            let end = time::deadline(3000);
            while time::rdtsc() < end {
                self.pump(10);
                while let Some((_, p)) = self.recv_udp(68) {
                    match net::parse_dhcp(&p, xid) {
                        Some((5, yi, server, mask)) => {
                            let router = dhcp_option(&p, 3).and_then(|v| v.get(..4)).map(|v| [v[0], v[1], v[2], v[3]]);
                            let dns = dhcp_option(&p, 6).and_then(|v| v.get(..4)).map(|v| [v[0], v[1], v[2], v[3]]);
                            let lease = dhcp_option(&p, 51).and_then(|v| v.get(..4)).map(|v| u32::from_be_bytes([v[0], v[1], v[2], v[3]]));
                            LEASE_S.store(lease.unwrap_or(0) as u64, Relaxed);
                            let link = self.link.as_mut().ok_or("not connected")?;
                            link.ip = yi;
                            link.mask = mask;
                            link.router = router.unwrap_or([0; 4]);
                            link.dns = dns.unwrap_or([0; 4]);
                            crate::inet::configure(crate::inet::Iface::Wifi, mac, yi, mask, link.router, link.dns);
                            note(format!(
                                "IP address {} (mask {}) from DHCP server {}, router {}, DNS {}",
                                net::ip_str(&yi),
                                net::ip_str(&mask),
                                net::ip_str(&server),
                                router.map(|r| net::ip_str(&r)).unwrap_or_else(|| String::from("none")),
                                dns.map(|r| net::ip_str(&r)).unwrap_or_else(|| String::from("none")),
                            ));
                            return Ok(());
                        }
                        Some((6, ..)) => return Err(String::from("the DHCP server refused (NAK)")),
                        _ => {}
                    }
                }
            }
        }
        Err(String::from("no address from DHCP"))
    }

    /// Background upkeep while connected: received frames, ARP, key renewals.
    fn service(&mut self) {
        let end = time::deadline(20);
        while time::rdtsc() < end {
            match self.htc_poll() {
                Some((eid, m)) if eid == self.wmi_ep && m.len() >= 4 && le32(&m, 0) & 0xff_ffff == WMI_MGMT_RX_EVENTID => {
                    // Watch for the AP throwing us out.
                    self.pending.insert(0, (eid, m));
                    if let Some(bssid) = self.link.as_ref().map(|l| l.bssid) {
                        if let Err(e) = self.wait_mgmt(0xff, &bssid, 1) {
                            note(format!("disconnected: {e}"));
                            step("Disconnected by the network. Tap it to connect again.");
                            self.leave();
                            crate::inet::down(crate::inet::Iface::Wifi);
                            return;
                        }
                    }
                }
                Some(_) => {}
                None => break,
            }
            // (At once: only so many frames wait for it, the rest would be lost.)
            while self.recv_udp(0).is_some() {}
        }
        while self.recv_udp(0).is_some() {}
        for f in crate::inet::outgoing(crate::inet::Iface::Wifi) {
            // The chip takes 31 at a time; a frame that finds no room waits for some.
            for _ in 0..5 {
                if self.send_ethernet(&f).is_ok() {
                    break;
                }
                sched::sleep_ms(1);
            }
        }
    }
}

static SERVING: AtomicBool = AtomicBool::new(false);

/// There is a link: have it serviced. (After switching networks the loop already runs.)
fn serve() {
    if !SERVING.swap(true, Relaxed) {
        sched::spawn_named("Wi-Fi", service_loop);
    }
}

/// Keeps the connection serviced in the background.
fn service_loop() {
    use crate::inet::{carry, carry_no_more, take_rest, Iface};
    carry(Iface::Wifi);
    loop {
        // (Always 20 ms here kept every connection to about 8 Mbit/s.)
        take_rest(Iface::Wifi, 20);
        if let Some(mut g) = WIFI.try_lock() {
            match g.as_mut() {
                Some(w) if w.link.is_some() => w.service(),
                _ => {
                    carry_no_more(Iface::Wifi);
                    // (While the chip is still locked: a link made after this starts a new loop.)
                    SERVING.store(false, Relaxed);
                    return;
                }
            }
        }
    }
}

// ---- saved network keys (WIFIKEYS.BIN on the boot stick: SSID + PMK, never the password) ----

const KEY_FILE: &[u8; 11] = b"WIFIKEYSBIN";
const KEY_MAGIC: &[u8; 8] = b"LZWIFI1\0";

fn load_keys() -> Vec<(String, [u8; 32])> {
    let Ok((vol, _)) = crate::fat::boot_volume() else { return Vec::new() };
    let Ok(Some(e)) = vol.root_file(KEY_FILE) else { return Vec::new() };
    let Ok(d) = vol.read_file(&e) else { return Vec::new() };
    let mut out = Vec::new();
    if d.starts_with(KEY_MAGIC) {
        let mut p = 8;
        while let Some(&n) = d.get(p) {
            let Some(ssid) = d.get(p + 1..p + 1 + n as usize) else { break };
            let Some(pmk) = d.get(p + 1 + n as usize..p + 33 + n as usize) else { break };
            out.push((String::from_utf8_lossy(ssid).into_owned(), pmk.try_into().unwrap()));
            p += 33 + n as usize;
        }
    }
    out
}

fn save_key(ssid: &str, pmk: &[u8; 32]) -> Result<(), String> {
    let mut keys = load_keys();
    keys.retain(|(s, _)| s != ssid);
    keys.push((String::from(ssid), *pmk));
    let mut d = KEY_MAGIC.to_vec();
    for (s, k) in &keys {
        d.push(s.len() as u8);
        d.extend_from_slice(s.as_bytes());
        d.extend_from_slice(k);
    }
    let (vol, _) = crate::fat::boot_volume()?;
    vol.write_root_file(KEY_FILE, &d)
}

/// The network `wifi connect` is asking a password for.
static JOIN_SSID: Mutex<String> = Mutex::new(String::new());

/// `wifi connect <name>`: join a network from the last scan.
pub fn connect_command(name: &str) {
    if name.is_empty() {
        println!("Usage: wifi connect <network name>  (run wifi scan first)");
        return;
    }
    if current_ssid().as_deref() == Some(name) {
        println!("Already connected to \"{name}\".");
        return;
    }
    let Some(bss) = NETWORKS.lock().iter().filter(|b| b.ssid == name).max_by_key(|b| b.rssi).cloned() else {
        println!("\"{name}\" was not in the last scan. Run wifi scan, then try again.");
        return;
    };
    if bss.security == "open" {
        start_join(bss, None, false);
        return;
    }
    if let Some((_, pmk)) = load_keys().into_iter().find(|(s, _)| s == name) {
        println!("Using the saved key for \"{name}\".");
        start_join(bss, Some(pmk), false);
        return;
    }
    if crate::desktop::ask_wifi_password(name) {
        return;
    }
    *JOIN_SSID.lock() = String::from(name);
    crate::input::ask_secret(&format!("Type the password for \"{name}\" and press Enter (empty cancels):"), password_entered);
}

fn password_entered(pass: String) {
    let ssid = core::mem::take(&mut *JOIN_SSID.lock());
    join_with_password(ssid, pass);
}

/// The password for `ssid` (from the Wi-Fi password sheet or the Terminal): save its key, join.
pub fn join_with_password(ssid: String, pass: String) {
    let mut bytes = pass.into_bytes();
    if bytes.is_empty() {
        println!("Cancelled.");
        return;
    }
    if bytes.len() < 8 || bytes.len() > 63 {
        bytes.fill(0);
        println!("A WPA2 password has 8 to 63 characters. Try wifi connect again.");
        return;
    }
    let pmk = crypto::wpa_pmk(&bytes, ssid.as_bytes());
    bytes.fill(0);
    let Some(bss) = NETWORKS.lock().iter().filter(|b| b.ssid == ssid).max_by_key(|b| b.rssi).cloned() else { return };
    start_join(bss, Some(pmk), true);
}

/// Join in the background. `new`: the password was just typed; its key is kept once it worked.
fn start_join(bss: Bss, pmk: Option<[u8; 32]>, new: bool) {
    println!("Connecting to \"{}\" on channel {}...", bss.ssid, bss.channel);
    sched::spawn(move || {
        let result = with_chip(|w| w.join_or_leave(&bss, pmk));
        if WIFI.lock().as_ref().is_some_and(|w| w.link.is_some()) {
            serve();
            if let (true, Some(pmk)) = (new, pmk) {
                match save_key(&bss.ssid, &pmk) {
                    Ok(()) => println!("Key saved (the password itself is not stored)."),
                    Err(e) => println!("Could not save the key: {e}"),
                }
                forget_saved_cache();
            }
        }
        match result {
            Some(Ok(())) => {}
            Some(Err(e)) => {
                note(format!("connect failed: {e}"));
                step_failed(&e);
            }
            None => println!("wifi: not running"),
        }
    });
}

/// After start-up: if a saved network is in range, join it (like reconnecting at boot).
/// A network not heard in the first scan, or a join that fails (the router can be slow
/// to answer just after the chip starts), is tried again a few times, further apart.
fn auto_connect() {
    if OFF.load(Relaxed) {
        return;
    }
    let mut keys = load_keys();
    keys.retain(|(s, _)| options(s).auto);
    if keys.is_empty() {
        first_look();
        return;
    }
    for (attempt, wait_s) in [0u64, 5, 15, 30, 60].into_iter().enumerate() {
        if wait_s > 0 {
            sched::sleep_ms(wait_s * 1000);
        }
        if WIFI.lock().as_ref().is_some_and(|w| w.link.is_some()) {
            return; // joined by hand meanwhile
        }
        let list = match look() {
            Some(Ok(list)) => list,
            Some(Err(e)) => {
                note(format!("scan for saved networks failed: {e}"));
                continue;
            }
            None => return,
        };
        // The scan list is sorted strongest first.
        let Some((bss, pmk)) = list.iter().find_map(|b| keys.iter().find(|(s, _)| *s == b.ssid).map(|(_, k)| (b.clone(), *k))) else {
            note(format!("no saved network in range ({} networks heard, try {})", list.len(), attempt + 1));
            continue;
        };
        note(format!("saved network \"{}\" in range, connecting (try {})", bss.ssid, attempt + 1));
        println!("Connecting to \"{}\" on channel {}...", bss.ssid, bss.channel);
        let result = with_chip(|w| w.join_or_leave(&bss, Some(pmk)));
        if WIFI.lock().as_ref().is_some_and(|w| w.link.is_some()) {
            serve();
            return;
        }
        match result {
            Some(Err(e)) => {
                note(format!("connect failed: {e}"));
                step_failed(&e);
                // (Twice, in case the router only was slow.)
                if e.contains("wrong password") && attempt > 0 {
                    return;
                }
            }
            Some(Ok(())) => note(String::from("connect ended without a link")),
            None => return,
        }
    }
    note(String::from("gave up joining a saved network; pick one from the Wi-Fi menu"));
}

/// `wifi forget`: delete the saved network keys.
pub fn forget_command() {
    // Overwrite the keys before freeing the file, so they don't linger on the stick.
    let wipe = |v: &crate::fat::Volume| match v.root_file(KEY_FILE)? {
        Some(e) => {
            let n = v.read_file(&e)?.len();
            v.write_root_file(KEY_FILE, &alloc::vec![0u8; n])?;
            v.delete_root_file(KEY_FILE)
        }
        None => Ok(()),
    };
    match crate::fat::boot_volume().and_then(|(v, _)| wipe(&v)) {
        Ok(()) => {
            forget_saved_cache();
            println!("Saved Wi-Fi keys deleted.")
        }
        Err(e) => println!("Could not delete the keys: {e}"),
    }
}

/// The parts of firmware-N.bin we use (ath10k_core_fetch_firmware_api_n).
struct FirmwareFile {
    version: String,
    image: &'static [u8],
    otp: &'static [u8],
    features: u32,
    wmi_op: u32,
    htt_op: u32,
}

impl FirmwareFile {
    fn parse(file: &'static [u8]) -> Result<FirmwareFile, String> {
        let magic = b"QCA-ATH10K\0";
        if !file.starts_with(magic) {
            return Err(String::from("firmware file has the wrong format"));
        }
        let mut fw = FirmwareFile { version: String::new(), image: &[], otp: &[], features: 0, wmi_op: 0, htt_op: 0 };
        let mut off = (magic.len() + 3) & !3;
        let rd = |o: usize| u32::from_le_bytes(file[o..o + 4].try_into().unwrap());
        while off + 8 <= file.len() {
            let (id, len) = (rd(off), rd(off + 4) as usize);
            off += 8;
            let data = file.get(off..off + len).ok_or("firmware file is cut short")?;
            off += (len + 3) & !3;
            match id {
                0 => fw.version = String::from_utf8_lossy(data).into_owned(),
                2 => fw.features = data.iter().take(4).enumerate().map(|(i, &b)| (b as u32) << (8 * i)).sum(),
                3 => fw.image = data,
                4 => fw.otp = data,
                5 if len >= 4 => fw.wmi_op = u32::from_le_bytes(data[..4].try_into().unwrap()),
                6 if len >= 4 => fw.htt_op = u32::from_le_bytes(data[..4].try_into().unwrap()),
                _ => {}
            }
        }
        if fw.image.is_empty() {
            return Err(String::from("firmware file has no firmware image"));
        }
        Ok(fw)
    }
}

/// Find the board data for this machine in board-2.bin ("bus=pci,vendor=...,subsystem-...").
fn find_board(bmi_name: Option<&str>, sub_vendor: u16, sub_device: u16) -> (&'static [u8], String) {
    let by_ids = format!(
        "bus=pci,vendor=168c,device=003e,subsystem-vendor={sub_vendor:04x},subsystem-device={sub_device:04x}"
    );
    // ath10k tries the OTP board id name first when the chip has one.
    for want in bmi_name.into_iter().chain(core::iter::once(by_ids.as_str())) {
        if let Some(data) = find_board_entry(want) {
            return (data, format!("board-2.bin entry {want}"));
        }
    }
    (crate::sysfiles::bytes(crate::sysfiles::WIFI_BOARD), format!("board.bin (no board-2.bin entry for {sub_vendor:04x}:{sub_device:04x})"))
}

fn find_board_entry(want: &str) -> Option<&'static [u8]> {
    let magic = b"QCA-ATH10K-BOARD\0";
    let board2 = crate::sysfiles::bytes(crate::sysfiles::WIFI_BOARD2);
    if board2.starts_with(magic) {
        let mut off = (magic.len() + 3) & !3;
        let rd = |b: &[u8], o: usize| u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]) as usize;
        while off + 8 <= board2.len() {
            let (id, len) = (rd(board2, off), rd(board2, off + 4));
            off += 8;
            let Some(body) = board2.get(off..off + len) else { break };
            off += (len + 3) & !3;
            if id != 0 {
                continue;
            }
            let (mut p, mut name, mut data) = (0, &b""[..], &b""[..]);
            while p + 8 <= body.len() {
                let (sid, slen) = (rd(body, p), rd(body, p + 4));
                p += 8;
                let Some(sub) = body.get(p..p + slen) else { break };
                p += (slen + 3) & !3;
                match sid {
                    0 => name = sub,
                    1 => data = sub,
                    _ => {}
                }
            }
            if name == want.as_bytes() && !data.is_empty() {
                return Some(data);
            }
        }
    }
    None
}

impl Wifi {
    /// Every page this one got from `dma_page`.
    fn pages(&self) -> Vec<u64> {
        let mut p = alloc::vec![self.bounce, self.bmi_req, self.bmi_resp, self.rx_ring, self.rx_idx];
        for ce in &self.ce {
            p.extend(ce.src.iter().chain(&ce.dst).map(|r| r.base));
            p.extend(ce.dst.iter().flat_map(|r| &r.bufs));
        }
        p.extend(self.tx_pages.iter().flatten().chain(&self.rx_bufs).chain(&self.tx_pool));
        // (Receive buffers are half a page each.)
        p.iter_mut().for_each(|a| *a &= !4095);
        p.sort_unstable();
        p.dedup();
        p.retain(|&a| a != 0);
        p
    }
}

/// Errors after which the chip's firmware answers nothing more until the chip is reset.
fn stuck(e: &str) -> bool {
    e.contains("WMI credits") || e.contains("no WMI event")
}

static RESTARTING: AtomicBool = AtomicBool::new(false);

/// Reset the chip and load its firmware anew, as after switching the computer on.
fn restart_chip() -> Result<(), String> {
    if RESTARTING.swap(true, Relaxed) {
        return Err(String::from("the Wi-Fi chip is restarting"));
    }
    let old = WIFI.lock().take();
    crate::inet::down(crate::inet::Iface::Wifi);
    step("Restarting the Wi-Fi chip...");
    let r = bring_up(old);
    match &r {
        Ok(()) => note(String::from("the chip was restarted")),
        Err(e) => {
            note(format!("the chip couldn't be restarted: {e}"));
            STARTED.store(false, Relaxed); // the switch in the Wi-Fi window tries again
        }
    }
    RESTARTING.store(false, Relaxed);
    r
}

/// Do `f` with the chip. If its firmware has stopped answering, restart it and do `f` once more.
fn with_chip<T>(mut f: impl FnMut(&mut Wifi) -> Result<T, String>) -> Option<Result<T, String>> {
    let first = WIFI.lock().as_mut().map(&mut f);
    match first {
        Some(Err(e)) if stuck(&e) => {
            note(format!("the chip stopped answering ({e}), restarting it"));
            Some(restart_chip().and_then(|()| WIFI.lock().as_mut().map_or_else(|| Err(String::from("the Wi-Fi chip is off")), &mut f)))
        }
        r => r,
    }
}

/// Start the chip. `old`: it ran before, and this is what it used.
fn bring_up(old: Option<Wifi>) -> Result<(), String> {
    let dev = pci::scan()
        .into_iter()
        .find(|d| d.vendor == 0x168c && d.device == 0x003e)
        .ok_or("no QCA6174 Wi-Fi chip on the PCI bus")?;
    let sub = dev.read(0x2c);
    let subsystem = (sub as u16, (sub >> 16) as u16);
    note(format!(
        "QCA6174 at {:02x}:{:02x}.{}, subsystem {:04x}:{:04x}",
        dev.bus, dev.dev, dev.func, subsystem.0, subsystem.1
    ));

    let mmio = dev.bar(0).ok_or("Wi-Fi chip has no memory BAR")?;
    dev.enable();
    // Keep PCI retries from interfering with CPU C3 state (ath10k does this too).
    let v = dev.read(0x40);
    if v & 0xff00 != 0 {
        dev.write(0x40, v & 0xffff_00ff);
    }
    // Turn off ASPM (link power saving) on our end, as ath10k does while it runs.
    let mut cap = (dev.read(0x34) & 0xfc) as u8;
    while cap != 0 {
        let h = dev.read(cap);
        if h & 0xff == 0x10 {
            let lnk = dev.read(cap + 0x10);
            dev.write(cap + 0x10, lnk & !3);
            break;
        }
        cap = ((h >> 8) & 0xfc) as u8;
    }

    let mut w = Wifi {
        mmio,
        ce: Default::default(),
        bounce: dma_page(),
        bmi_req: dma_page(),
        bmi_resp: dma_page(),
        chip_id: 0,
        subsystem,
        credits: [0; 9],
        credit_size: 0,
        total_credits: 0,
        tx_pages: Default::default(),
        htc_seq: 0,
        wmi_ep: 0,
        htt_ep: 0,
        mac: [0; 6],
        services: Vec::new(),
        reg_caps: Vec::new(),
        pending: Vec::new(),
        other_events: Vec::new(),
        vdev_ready: false,
        vdev_started: false,
        ap_peer: None,
        vdev_up: false,
        rx_ring: 0,
        rx_idx: 0,
        rx_bufs: Vec::new(),
        rx_rd: 0,
        rx_fill: 0,
        rx_in_order: false,
        rx_frames: VecDeque::new(),
        rx_dropped: 0,
        peer_map: Vec::new(),
        tx_done: Vec::new(),
        tx_pool: Vec::new(),
        tx_next: 0,
        mgmt_seq: 0,
        sec_ind: 0,
        link: None,
    };
    w.force_wake()?;
    w.ce_deinit();
    w.irq_disable();
    let before = w.soc_r(SOC_CHIP_ID);
    let t0 = time::uptime_ms();
    w.chip_reset()?;
    if let Some(old) = old {
        // (Only now: until the reset the chip could still write to them.)
        let pages = old.pages();
        let mut f = frames::FRAMES.lock();
        for p in pages {
            f.free(p);
        }
    }
    w.chip_id = w.soc_r(SOC_CHIP_ID);
    let rev = (w.chip_id >> 8) & 0xf;
    let name = match rev {
        8 => "hw3.0",
        9 => "hw3.1",
        10 => "hw3.2",
        2..=5 => "hw2.x",
        _ => "unknown revision",
    };
    note(format!(
        "reset done in {} ms, chip id {:#010x} ({name}; before reset {before:#x}), indicator {:#x}",
        time::uptime_ms() - t0,
        w.chip_id,
        w.r32(FW_INDICATOR)
    ));

    w.init_config()?;
    w.wake_target_cpu();
    note(String::from("copy engine setup sent to the chip"));

    let info = w.bmi(&BMI_GET_TARGET_INFO.to_le_bytes(), 8)?;
    if info.len() < 8 {
        return Err(format!("boot ROM answered {} bytes", info.len()));
    }
    let version = u32::from_le_bytes(info[0..4].try_into().unwrap());
    note(format!("boot ROM answers: target version {version:#010x}, type {}", u32::from_le_bytes(info[4..8].try_into().unwrap())));

    if firmware_file().is_empty() {
        return Err(String::from("the Wi-Fi firmware is missing on the stick (\\ZARUS\\WIFIFW.BIN)"));
    }
    let fw = FirmwareFile::parse(firmware_file())?;
    let t0 = time::uptime_ms();
    w.boot_firmware(&fw, subsystem)?;
    note(format!("firmware loaded and started in {} ms", time::uptime_ms() - t0));
    w.htc_wait_ready()?;
    w.start_wmi()?;
    *WIFI.lock() = Some(w);
    Ok(())
}

/// Networks from the last scan.
static NETWORKS: Mutex<Vec<Bss>> = Mutex::new(Vec::new());

/// A scan is under way, or comes as soon as the chip is on.
static SCANNING: AtomicBool = AtomicBool::new(false);

pub fn scanning() -> bool {
    SCANNING.load(Relaxed)
}

/// Scan, and keep what was heard for the Wi-Fi page.
fn look() -> Option<Result<Vec<Bss>, String>> {
    SCANNING.store(true, Relaxed);
    let r = with_chip(|w| w.scan());
    if let Some(Ok(list)) = &r {
        *NETWORKS.lock() = list.clone();
        SCAN_AT.store(time::uptime_ms(), Relaxed);
    }
    SCANNING.store(false, Relaxed);
    r
}

/// Wi-Fi was switched on and there is no network to join by itself: show what is near. The
/// first scan after the chip started can come back empty, so up to three.
fn first_look() {
    for wait_s in [0u64, 3, 10] {
        sched::sleep_ms(wait_s * 1000);
        if OFF.load(Relaxed) || WIFI.lock().as_ref().is_none_or(|w| w.link.is_some()) {
            break;
        }
        match look() {
            Some(Ok(list)) if !list.is_empty() => return,
            Some(Ok(_)) => note(String::from("the scan heard no network")),
            Some(Err(e)) => note(format!("scan failed: {e}")),
            None => break,
        }
    }
    SCANNING.store(false, Relaxed);
}

/// `wifi scan`: list nearby networks (in the background; results print when done).
pub fn scan_command() {
    match WIFI.try_lock() {
        None => {
            println!("Wi-Fi is busy, try again in a moment.");
            return;
        }
        Some(w) if w.is_none() => {
            println!("Wi-Fi is not running yet. Type wifi first.");
            return;
        }
        Some(_) => {}
    }
    println!("Scanning (about 5 seconds)...");
    sched::spawn(|| {
        match look() {
            Some(Ok(list)) => {
                println!("wifi: {} networks", list.len());
                for b in &list {
                    let name = if b.ssid.is_empty() { "(hidden)" } else { b.ssid.as_str() };
                    println!("  {:>4} dBm  ch {:>3}  {:<5} {}  {}", b.rssi, b.channel, b.security, mac_str(&b.bssid), name);
                }
            }
            Some(Err(e)) => println!("wifi: scan failed: {e}"),
            None => println!("wifi: not running"),
        }
    });
}

/// At start-up: turn Wi-Fi on by itself when a network was saved before, so it
/// reconnects without anyone opening the Wi-Fi screen. Without a saved network the chip
/// stays off (and asleep) until asked for.
pub fn autostart() {
    sched::spawn_named("Wi-Fi start", || {
        // Give the boot stick a moment to be ready before reading the saved keys.
        for _ in 0..10 {
            if !load_keys().is_empty() {
                if !started() {
                    note(String::from("saved network found, turning Wi-Fi on"));
                    command();
                }
                return;
            }
            sched::sleep_ms(1000);
        }
    });
}

/// `wifi`: start the chip the first time, show what we know after that.
pub fn command() {
    if !STARTED.swap(true, core::sync::atomic::Ordering::SeqCst) {
        println!("Starting Wi-Fi (results follow)...");
        SCANNING.store(true, Relaxed);
        sched::spawn(|| {
            let mut ok = false;
            crate::drivers::run_here(crate::drivers::WIFI, || {
                let r = bring_up(None);
                ok = r.is_ok();
                r.map(|_| String::from("the chip is on"))
            });
            if !ok {
                let e = crate::drivers::said(crate::drivers::WIFI);
                note(format!("stopped: {e}"));
                SCANNING.store(false, Relaxed);
                return;
            }
            auto_connect();
        });
        return;
    }
    let report = REPORT.lock();
    if report.is_empty() {
        println!("Wi-Fi is still starting.");
    }
    for line in report.iter() {
        println!("{line}");
    }
}

// ---- What the Wi-Fi window shows: link details, traffic, signal, saved networks ----

static TX_PKTS: AtomicU64 = AtomicU64::new(0);
static TX_BYTES: AtomicU64 = AtomicU64::new(0);
static TX_FAIL: AtomicU64 = AtomicU64::new(0);
static RX_PKTS: AtomicU64 = AtomicU64::new(0);
static RX_BYTES: AtomicU64 = AtomicU64::new(0);
/// When we joined, when DHCP answered, and the lease it gave (seconds).
static JOINED_AT: AtomicU64 = AtomicU64::new(0);
static DHCP_AT: AtomicU64 = AtomicU64::new(0);
static LEASE_S: AtomicU64 = AtomicU64::new(0);
/// The joined network's security ("WPA2", "open").
static LINK_SECURITY: Mutex<&'static str> = Mutex::new("");
/// Latest signal from our access point (dBm, 0 = not heard), and a reading per ~5 s.
static SIGNAL: AtomicI32 = AtomicI32::new(0);
static SIGNAL_HIST: Mutex<VecDeque<i8>> = Mutex::new(VecDeque::new());
static SIGNAL_AT: AtomicU64 = AtomicU64::new(0);
/// When the last scan finished.
static SCAN_AT: AtomicU64 = AtomicU64::new(0);
/// Turned off in the Wi-Fi window: no network, no auto-join (the chip stays idle).
static OFF: AtomicBool = AtomicBool::new(false);
/// What the last `wifi test` found, one line per check (ok?, text).
static TEST: Mutex<Vec<(bool, String)>> = Mutex::new(Vec::new());
static TESTING: AtomicBool = AtomicBool::new(false);

fn note_signal(dbm: i32) {
    if !(-120..0).contains(&dbm) {
        return;
    }
    SIGNAL.store(dbm, Relaxed);
    let now = time::uptime_ms();
    if now.saturating_sub(SIGNAL_AT.load(Relaxed)) >= 5000 {
        SIGNAL_AT.store(now, Relaxed);
        let mut h = SIGNAL_HIST.lock();
        if h.len() >= 60 {
            h.pop_front();
        }
        h.push_back(dbm as i8);
    }
}

/// The joined network, as the Wi-Fi window shows it.
#[derive(Clone, Default)]
pub struct LinkInfo {
    pub ssid: String,
    pub bssid: [u8; 6],
    pub channel: u32,
    pub mhz: u32,
    pub security: &'static str,
    pub ip: [u8; 4],
    pub mask: [u8; 4],
    pub router: [u8; 4],
    pub dns: [u8; 4],
    /// Milliseconds since joining.
    pub up_ms: u64,
    /// Seconds left on the DHCP lease (None: manual address or not known).
    pub lease_left_s: Option<u64>,
    pub manual: bool,
}

static LAST_LINK: Mutex<Option<LinkInfo>> = Mutex::new(None);

/// The joined network (None: not joined). While the driver is busy, what we saw last.
pub fn link_info() -> Option<LinkInfo> {
    if !started() || OFF.load(Relaxed) {
        return None;
    }
    if DEMO.load(Relaxed) {
        return LAST_LINK.lock().clone();
    }
    let Some(g) = WIFI.try_lock() else { return LAST_LINK.lock().clone() };
    let info = g.as_ref().and_then(|w| w.link.as_ref()).map(|l| {
        let now = time::uptime_ms();
        let manual = options(&l.ssid).static_ip.is_some();
        let lease = LEASE_S.load(Relaxed);
        let since = now.saturating_sub(DHCP_AT.load(Relaxed)) / 1000;
        LinkInfo {
            ssid: l.ssid.clone(),
            bssid: l.bssid,
            channel: l.channel,
            mhz: channel_mhz(l.channel),
            security: *LINK_SECURITY.lock(),
            ip: l.ip,
            mask: l.mask,
            router: l.router,
            dns: l.dns,
            up_ms: now.saturating_sub(JOINED_AT.load(Relaxed)),
            lease_left_s: (!manual && lease > 0).then(|| lease.saturating_sub(since)),
            manual,
        }
    });
    drop(g);
    *LAST_LINK.lock() = info.clone();
    info
}

/// This Surface's Wi-Fi address (None until the chip has started).
static MAC_CACHE: Mutex<Option<[u8; 6]>> = Mutex::new(None);

pub fn mac() -> Option<[u8; 6]> {
    if let Some(m) = *MAC_CACHE.lock() {
        return Some(m);
    }
    let m = WIFI.try_lock()?.as_ref().map(|w| w.mac)?;
    *MAC_CACHE.lock() = Some(m);
    Some(m)
}

/// Signal now (dBm, None if not heard) and the readings of the last ~5 minutes.
pub fn signal() -> (Option<i32>, Vec<i8>) {
    let s = SIGNAL.load(Relaxed);
    ((s != 0).then_some(s), SIGNAL_HIST.lock().iter().copied().collect())
}

/// (packets sent, bytes sent, packets not acknowledged, packets received, bytes received).
pub fn traffic() -> (u64, u64, u64, u64, u64) {
    (TX_PKTS.load(Relaxed), TX_BYTES.load(Relaxed), TX_FAIL.load(Relaxed), RX_PKTS.load(Relaxed), RX_BYTES.load(Relaxed))
}

/// Milliseconds since the last scan finished (None: no scan yet).
pub fn scan_age_ms() -> Option<u64> {
    let at = SCAN_AT.load(Relaxed);
    (at != 0).then(|| time::uptime_ms().saturating_sub(at))
}

/// Turned off in the Wi-Fi window.
pub fn is_off() -> bool {
    OFF.load(Relaxed)
}

/// A network name heard in the last scan, with every access point that sends it.
#[derive(Clone)]
pub struct Network {
    /// Empty: a hidden network.
    pub ssid: String,
    pub rssi: i32,
    pub security: &'static str,
    pub channel: u32,
    pub mhz: u32,
    /// (access point address, signal dBm, channel), strongest first.
    pub aps: Vec<([u8; 6], i32, u32)>,
}

/// Every network from the last scan, strongest first. Hidden ones are listed one per AP.
pub fn networks_full() -> Vec<Network> {
    let mut v: Vec<Network> = Vec::new();
    for b in NETWORKS.lock().iter() {
        let n = v.iter_mut().find(|n| !b.ssid.is_empty() && n.ssid == b.ssid);
        match n {
            Some(n) => {
                n.aps.push((b.bssid, b.rssi, b.channel));
                if b.rssi > n.rssi {
                    (n.rssi, n.channel, n.mhz) = (b.rssi, b.channel, channel_mhz(b.channel));
                }
            }
            None => v.push(Network {
                ssid: b.ssid.clone(),
                rssi: b.rssi,
                security: b.security,
                channel: b.channel,
                mhz: channel_mhz(b.channel),
                aps: alloc::vec![(b.bssid, b.rssi, b.channel)],
            }),
        }
    }
    for n in v.iter_mut() {
        n.aps.sort_by_key(|a| -a.1);
    }
    v.sort_by_key(|n| -n.rssi);
    v
}

// ---- Per-network options (WIFIOPTS.TXT on the boot disk; no secrets in it) ----
// One line per network: name, TAB, "auto" or "manual", TAB, address mask router dns
// ("-" for automatic), TAB, dns server ("-" for the router's).

const OPT_FILE: &[u8; 11] = b"WIFIOPTSTXT";

#[derive(Clone)]
pub struct Options {
    /// Join by itself when in range.
    pub auto: bool,
    /// Manual address: ip, mask, router, dns.
    pub static_ip: Option<[[u8; 4]; 4]>,
    /// DNS server instead of the one DHCP gives.
    pub dns: Option<[u8; 4]>,
}

impl Default for Options {
    fn default() -> Self {
        Options { auto: true, static_ip: None, dns: None }
    }
}

static OPTS_CACHE: Mutex<Option<Vec<(String, Options)>>> = Mutex::new(None);

fn load_options() -> Vec<(String, Options)> {
    if let Some(c) = OPTS_CACHE.lock().clone() {
        return c;
    }
    let mut out = Vec::new();
    let text = crate::fat::boot_volume()
        .ok()
        .and_then(|(vol, _)| vol.root_file(OPT_FILE).ok().flatten().and_then(|e| vol.read_file(&e).ok()))
        .unwrap_or_default();
    for line in String::from_utf8_lossy(&text).lines() {
        let f: Vec<&str> = line.split('\t').collect();
        if f.len() < 4 || f[0].is_empty() {
            continue;
        }
        let ips: Vec<[u8; 4]> = f[2].split(' ').filter_map(crate::inet::parse_ip).collect();
        out.push((
            String::from(f[0]),
            Options {
                auto: f[1] != "manual",
                static_ip: (ips.len() == 4).then(|| [ips[0], ips[1], ips[2], ips[3]]),
                dns: crate::inet::parse_ip(f[3]),
            },
        ));
    }
    *OPTS_CACHE.lock() = Some(out.clone());
    out
}

/// The options of network `ssid` (defaults if none were set).
pub fn options(ssid: &str) -> Options {
    load_options().into_iter().find(|(s, _)| s == ssid).map(|(_, o)| o).unwrap_or_default()
}

fn set_options(ssid: &str, o: Option<Options>) -> Result<(), String> {
    let mut all = load_options();
    all.retain(|(s, _)| s != ssid);
    if let Some(o) = o {
        all.push((String::from(ssid), o));
    }
    let mut text = String::new();
    for (s, o) in &all {
        let ip = match o.static_ip {
            Some(a) => a.iter().map(net::ip_str).collect::<Vec<_>>().join(" "),
            None => String::from("-"),
        };
        let dns = o.dns.map(|d| net::ip_str(&d)).unwrap_or_else(|| String::from("-"));
        text += &format!("{s}\t{}\t{ip}\t{dns}\n", if o.auto { "auto" } else { "manual" });
    }
    *OPTS_CACHE.lock() = Some(all);
    let (vol, _) = crate::fat::boot_volume()?;
    vol.write_root_file(OPT_FILE, text.as_bytes())
}

/// Saved networks (a key is stored), with their options.
static SAVED_CACHE: Mutex<(u64, Vec<String>)> = Mutex::new((0, Vec::new()));

pub fn saved_networks() -> Vec<(String, Options)> {
    let now = time::uptime_ms();
    let names = {
        let mut c = SAVED_CACHE.lock();
        if !DEMO.load(Relaxed) && (c.0 == 0 || now.saturating_sub(c.0) > 10_000) {
            *c = (now.max(1), load_keys().into_iter().map(|(s, _)| s).collect());
        }
        c.1.clone()
    };
    names.into_iter().map(|s| {
        let o = options(&s);
        (s, o)
    }).collect()
}

/// saved_networks() reads the key file again on its next call.
fn forget_saved_cache() {
    SAVED_CACHE.lock().0 = 0;
}

/// Remove one saved network: its key and its options.
fn forget_one(name: &str) -> Result<(), String> {
    let mut keys = load_keys();
    let before = keys.len();
    keys.retain(|(s, _)| s != name);
    let (vol, _) = crate::fat::boot_volume()?;
    if keys.len() != before {
        let mut d = KEY_MAGIC.to_vec();
        for (s, k) in &keys {
            d.push(s.len() as u8);
            d.extend_from_slice(s.as_bytes());
            d.extend_from_slice(k);
        }
        vol.write_root_file(KEY_FILE, &d)?;
    }
    set_options(name, None)
}

/// Leave the network (stay on, don't rejoin until asked).
fn disconnect() {
    sched::spawn(|| {
        let mut g = WIFI.lock();
        if let Some(w) = g.as_mut() {
            if w.link.is_some() {
                let name = w.link.as_ref().map(|l| l.ssid.clone()).unwrap_or_default();
                w.leave();
                crate::inet::down(crate::inet::Iface::Wifi);
                drop(g);
                *LAST_LINK.lock() = None;
                SIGNAL.store(0, Relaxed);
                note(format!("left \"{name}\""));
                step("Disconnected. Tap a network to join it.");
            }
        }
    });
}

fn scan_now() {
    sched::spawn(|| {
        let _ = look();
    });
}

/// `wifi test`: is the network working? Link, address, router, DNS, a web server.
fn run_test() {
    if TESTING.swap(true, Relaxed) {
        return;
    }
    TEST.lock().clear();
    sched::spawn(|| {
        let add = |ok: bool, t: String| TEST.lock().push((ok, t));
        let link = link_info();
        match &link {
            Some(l) => add(true, format!("Joined \"{}\" on channel {}", l.ssid, l.channel)),
            None => add(false, String::from("Not joined to a network")),
        }
        let ip = crate::inet::address(crate::inet::Iface::Wifi);
        match ip {
            Some(a) => add(true, format!("Address {}", net::ip_str(&a))),
            None => add(false, String::from("No address from the router")),
        }
        if let (Some(l), Some(_)) = (&link, ip) {
            let t = time::uptime_ms();
            let ok = crate::inet::probe_neighbour(crate::inet::Iface::Wifi, l.router, 2000);
            add(ok, if ok { format!("Router {} answered in {} ms", net::ip_str(&l.router), time::uptime_ms() - t) } else { format!("Router {} did not answer", net::ip_str(&l.router)) });
            let t = time::uptime_ms();
            match crate::inet::resolve("example.com", &|| {}) {
                Ok(ips) => {
                    add(true, format!("Name lookup works ({} ms)", time::uptime_ms() - t));
                    let t = time::uptime_ms();
                    let ok = match crate::inet::tcp_connect(ips[0], 80) {
                        Ok(id) => {
                            let end = time::uptime_ms() + 5000;
                            let mut ok = false;
                            while time::uptime_ms() < end {
                                match crate::inet::tcp_state(id) {
                                    Some((crate::inet::TcpState::SynSent, _)) => sched::sleep_ms(10),
                                    Some((crate::inet::TcpState::Established, _)) => {
                                        ok = true;
                                        break;
                                    }
                                    _ => break,
                                }
                            }
                            crate::inet::tcp_abort(id);
                            ok
                        }
                        Err(_) => false,
                    };
                    add(ok, if ok { format!("Internet reachable ({} ms)", time::uptime_ms() - t) } else { String::from("Internet not reachable (or the firewall blocked it)") });
                }
                Err(e) => add(false, format!("Name lookup failed ({e:?})")),
            }
        }
        TESTING.store(false, Relaxed);
    });
}

/// The last network test: (still running?, lines).
pub fn test_result() -> (bool, Vec<(bool, String)>) {
    (TESTING.load(Relaxed), TEST.lock().clone())
}

/// `wifi off|on|disconnect|test|auto NAME on/off|ip NAME auto/IP MASK ROUTER DNS|dns NAME auto/IP|hidden NAME|forget NAME`.
pub fn ui_command(args: &str) {
    let mut w = args.split_whitespace();
    let verb = w.next().unwrap_or("");
    let rest: Vec<&str> = w.collect();
    match verb {
        "off" => {
            OFF.store(true, Relaxed);
            disconnect();
            step("Wi-Fi is off.");
        }
        "on" => {
            OFF.store(false, Relaxed);
            step("");
            if !started() {
                command();
            } else {
                sched::spawn(auto_connect);
            }
        }
        "disconnect" => disconnect(),
        "test" => run_test(),
        "rescan" => scan_now(),
        "auto" => {
            // auto NAME... on|off (the name may have spaces).
            let (on, name) = match rest.split_last() {
                Some((v, n)) => (*v == "on", n.join(" ")),
                None => return,
            };
            let mut o = options(&name);
            o.auto = on;
            report(set_options(&name, Some(o)));
        }
        "ip" | "dns" => {
            // ip NAME | auto  /  ip NAME | IP MASK ROUTER DNS  /  dns NAME | auto|IP
            let line = rest.join(" ");
            let Some((name, v)) = line.split_once('|') else {
                println!("Usage: wifi {verb} NAME | auto");
                return;
            };
            let (name, v) = (name.trim(), v.trim());
            let mut o = options(name);
            if verb == "dns" {
                o.dns = if v == "auto" { None } else {
                    match crate::inet::parse_ip(v) {
                        Some(ip) => Some(ip),
                        None => return println!("\"{v}\" is not an address like 1.1.1.1"),
                    }
                };
            } else if v == "auto" {
                o.static_ip = None;
            } else {
                let ips: Vec<[u8; 4]> = v.split_whitespace().filter_map(crate::inet::parse_ip).collect();
                if ips.len() != 4 {
                    return println!("Give address, mask, router and DNS, like 192.168.0.50 255.255.255.0 192.168.0.1 192.168.0.1");
                }
                o.static_ip = Some([ips[0], ips[1], ips[2], ips[3]]);
            }
            report(set_options(name, Some(o)));
            println!("Saved. It is used the next time you join \"{name}\".");
        }
        "hidden" => {
            let name = rest.join(" ");
            if name.is_empty() {
                return println!("Usage: wifi hidden NAME");
            }
            // A hidden network sends beacons without its name: give the strongest one ours.
            let found = {
                let mut list = NETWORKS.lock();
                let pick = list.iter().filter(|b| b.ssid.is_empty()).max_by_key(|b| b.rssi).map(|b| b.bssid);
                match pick {
                    Some(id) => {
                        for b in list.iter_mut().filter(|b| b.bssid == id) {
                            b.ssid = name.clone();
                        }
                        true
                    }
                    None => false,
                }
            };
            if found {
                connect_command(&name);
            } else {
                step("No hidden network was heard. Scan again near the router.");
            }
        }
        "forget" if !rest.is_empty() => {
            let name = rest.join(" ");
            if current_ssid().as_deref() == Some(name.as_str()) {
                disconnect();
            }
            report(forget_one(&name));
            forget_saved_cache();
        }
        _ => println!("wifi off | on | disconnect | test | rescan | auto NAME on|off | ip NAME | auto | dns NAME | auto | hidden NAME | forget NAME"),
    }
}

fn report(r: Result<(), String>) {
    if let Err(e) = r {
        println!("Could not save: {e}");
    }
}

/// Sample data instead of the chip (`net-demo` builds, for QEMU screenshots).
static DEMO: AtomicBool = AtomicBool::new(false);

#[cfg(feature = "net-demo")]
pub fn demo() {
    let bss = |b: [u8; 6], ssid: &str, ch: u32, rssi: i32, sec: &'static str| Bss { bssid: b, ssid: String::from(ssid), channel: ch, rssi, security: sec, ies: Vec::new() };
    *NETWORKS.lock() = alloc::vec![
        bss([0xac, 0x15, 0xa2, 0x10, 0x20, 0x38], "Home 5G", 48, -48, "WPA2"),
        bss([0xec, 0x75, 0x0c, 0x11, 0x21, 0xb6], "Home 5G", 44, -71, "WPA2"),
        bss([0x10, 0x20, 0x30, 0x40, 0x50, 0x60], "Neighbour_5G", 149, -63, "WPA2"),
        bss([0x12, 0x22, 0x32, 0x42, 0x52, 0x62], "Office-Guest", 36, -70, "WPA2"),
        bss([0x14, 0x24, 0x34, 0x44, 0x54, 0x64], "Cafe Free WiFi", 6, -81, "open"),
        bss([0x16, 0x26, 0x36, 0x46, 0x56, 0x66], "", 44, -84, "WPA2"),
    ];
    NETWORKS.lock().extend((1..13u8).map(|i| bss([0x18, 0x28, 0x38, 0x48, 0x58, i], &format!("Flat {i}"), 11, -84 - i as i32, "WPA2")));
    SCAN_AT.store(time::uptime_ms(), Relaxed);
    STARTED.store(true, Relaxed);
    DEMO.store(true, Relaxed);
    *SAVED_CACHE.lock() = (1, alloc::vec![String::from("Home 5G"), String::from("Office-Guest")]);
    *LAST_LINK.lock() = Some(LinkInfo {
        ssid: String::from("Home 5G"),
        bssid: [0xac, 0x15, 0xa2, 0x10, 0x20, 0x38],
        channel: 48,
        mhz: 5240,
        security: "WPA2",
        ip: [192, 168, 0, 225],
        mask: [255, 255, 255, 0],
        router: [192, 168, 0, 1],
        dns: [192, 168, 0, 1],
        up_ms: 4_440_000,
        lease_left_s: Some(39_600),
        manual: false,
    });
    let mut h = SIGNAL_HIST.lock();
    for i in 0..60i32 {
        let wobble = [0, 2, 3, 1, -2, -4, -1, 2, 1, -3][(i % 10) as usize];
        h.push_back((-50 + wobble - if (40..46).contains(&i) { 9 } else { 0 }) as i8);
    }
    SIGNAL.store(-48, Relaxed);
    TX_PKTS.store(52_340, Relaxed);
    TX_BYTES.store(9_600_000, Relaxed);
    TX_FAIL.store(1_100, Relaxed);
    RX_PKTS.store(141_200, Relaxed);
    RX_BYTES.store(182_000_000, Relaxed);
    *TEST.lock() = alloc::vec![
        (true, String::from("Joined \"Home 5G\" on channel 48")),
        (true, String::from("Address 192.168.0.225")),
        (true, String::from("Router 192.168.0.1 answered in 4 ms")),
        (true, String::from("Name lookup works (38 ms)")),
        (false, String::from("Internet not reachable (or the firewall blocked it)")),
    ];
    *MAC_CACHE.lock() = Some([0x02, 0x11, 0x22, 0x33, 0x44, 0x55]);
}
