//! The 3D driver's kernel half: a device (\\.\ZarusGpu) that answers the Linux i915
//! requests Mesa's Intel Vulkan driver (anv) makes, so anv runs unchanged on top of a
//! small shim in its DLL. Interface (both halves keep to it):
//! /mnt/project-files/gpu3d/interface.md, also summed up here:
//!
//! - one open handle = one DRM file: its buffers, address spaces (VMs), contexts and
//!   sync objects, all gone when it closes or its program ends;
//! - NtDeviceIoControlFile with code 0x4C470000 | (DRM number & 0xFFF) << 2, the same
//!   struct as Linux (x86-64) in and out; on failure the Linux errno comes back in
//!   IoStatus.Information;
//! - MMAP_OFFSET maps the buffer into the program at once and returns that address in
//!   `offset`; code 0x4C47FFF0 {addr, size} unmaps it again (the whole mapping).
//!
//! Struct layouts and numbers: Linux include/uapi/drm/i915_drm.h and drm.h (MIT licence,
//! copies in Mesa's include/drm-uapi). The answers follow i915 on Kaby Lake GT2.
//! Buffers: gpu_vm.rs. Running work: gpu_ctx.rs (render engine only; the engine list
//! we report has just that one).

use super::ctx::{Hang, HwContext};
use super::vm::{Bo, Cache, Vm};
use super::*;
use alloc::collections::BTreeMap;
use alloc::sync::Arc;

const PAGE: u64 = 4096;

// Linux errno values.
const ENOENT: i32 = 2;
const EIO: i32 = 5;
const ENOMEM: i32 = 12;
const EFAULT: i32 = 14;
const EBUSY: i32 = 16;
const ENODEV: i32 = 19;
const EINVAL: i32 = 22;
const ENOTTY: i32 = 25;
const ETIME: i32 = 62;

/// The device code of a DRM request number, and the unmap request.
pub const CODE_BASE: u32 = 0x4C47_0000;
pub const CODE_UNMAP: u32 = 0x4C47_FFF0;

// DRM request numbers (core, then i915's at 0x40 + its own number).
const GEM_CLOSE: u32 = 0x09;
const SYNCOBJ_CREATE: u32 = 0xBF;
const SYNCOBJ_DESTROY: u32 = 0xC0;
const SYNCOBJ_WAIT: u32 = 0xC3;
const SYNCOBJ_RESET: u32 = 0xC4;
const SYNCOBJ_SIGNAL: u32 = 0xC5;
const SYNCOBJ_TIMELINE_WAIT: u32 = 0xCA;
const SYNCOBJ_QUERY: u32 = 0xCB;
const SYNCOBJ_TRANSFER: u32 = 0xCC;
const SYNCOBJ_TIMELINE_SIGNAL: u32 = 0xCD;
const I915: u32 = 0x40;
const GETPARAM: u32 = I915 + 0x06;
const GEM_EXECBUFFER2: u32 = I915 + 0x29;
const GEM_BUSY: u32 = I915 + 0x17;
const GEM_CREATE: u32 = I915 + 0x1b;
const GEM_MMAP: u32 = I915 + 0x1e;
const GEM_SET_DOMAIN: u32 = I915 + 0x1f;
const GEM_SET_TILING: u32 = I915 + 0x21;
const GEM_GET_TILING: u32 = I915 + 0x22;
const GEM_GET_APERTURE: u32 = I915 + 0x23;
const GEM_MMAP_GTT: u32 = I915 + 0x24; // = MMAP_OFFSET
const GEM_MADVISE: u32 = I915 + 0x26;
const GEM_WAIT: u32 = I915 + 0x2c;
const GEM_CONTEXT_CREATE: u32 = I915 + 0x2d;
const GEM_CONTEXT_DESTROY: u32 = I915 + 0x2e;
const GEM_SET_CACHING: u32 = I915 + 0x2f;
const GEM_GET_CACHING: u32 = I915 + 0x30;
const REG_READ: u32 = I915 + 0x31;
const GET_RESET_STATS: u32 = I915 + 0x32;
const GEM_USERPTR: u32 = I915 + 0x33;
const GEM_CONTEXT_GETPARAM: u32 = I915 + 0x34;
const GEM_CONTEXT_SETPARAM: u32 = I915 + 0x35;
const QUERY: u32 = I915 + 0x39;
const GEM_VM_CREATE: u32 = I915 + 0x3a;
const GEM_VM_DESTROY: u32 = I915 + 0x3b;
const GEM_CREATE_EXT: u32 = I915 + 0x3c;

// Context parameters.
const CP_GTT_SIZE: u64 = 0x3;
const CP_BANNABLE: u64 = 0x5;
const CP_PRIORITY: u64 = 0x6;
const CP_RECOVERABLE: u64 = 0x8;
const CP_VM: u64 = 0x9;
const CP_ENGINES: u64 = 0xa;
const CP_PERSISTENCE: u64 = 0xb;

// Execbuffer flags.
const EXEC_RING_MASK: u64 = 0x3f;
const EXEC_BATCH_FIRST: u64 = 1 << 18;
const EXEC_FENCE_ARRAY: u64 = 1 << 19;
const EXEC_USE_EXTENSIONS: u64 = 1 << 21;
const EXEC_FENCE_IN: u64 = 1 << 16;
const EXEC_FENCE_OUT: u64 = 1 << 17;
const EXEC_FENCE_SUBMIT: u64 = 1 << 20;
const FENCE_WAIT: u32 = 1;
const FENCE_SIGNAL: u32 = 2;
const OBJ_PINNED: u64 = 1 << 4;

const SYNC_WAIT_ALL: u32 = 1;
const SYNC_WAIT_FOR_SUBMIT: u32 = 2;
const SYNC_WAIT_AVAILABLE: u32 = 4;

/// Done when its context has run past `seq` (or at once).
#[derive(Clone)]
enum Fence {
    Done,
    Gpu(Arc<Mutex<HwContext>>, u64),
}

impl Fence {
    fn done(&self) -> bool {
        match self {
            Fence::Done => true,
            Fence::Gpu(c, s) => c.lock().seqno_done(*s),
        }
    }

    /// Hung work counts as done (its waiters get EIO elsewhere, not a frozen program).
    fn hung(&self) -> bool {
        match self {
            Fence::Done => false,
            Fence::Gpu(c, _) => c.lock().banned(),
        }
    }
}

struct BoE {
    bo: Bo,
    caching: AtomicU32,
    tiling: AtomicU32,
    /// The last work that used it.
    last: Mutex<Option<Fence>>,
}

/// A buffer bound in a VM: from `va`, `n` pages.
struct Bound {
    handle: u32,
    va: u64,
    n: usize,
}

struct VmE {
    vm: Vm,
    /// By start address; at most one buffer per range.
    by_va: BTreeMap<u64, Bound>,
    /// Handle -> start address.
    by_handle: BTreeMap<u32, u64>,
}

impl VmE {
    /// Make `handle`'s pages appear at `va` (anv's chosen place); whatever was there goes.
    fn bind(&mut self, handle: u32, bo: &Bo, va: u64) -> Result<(), i32> {
        let n = bo.pages.len();
        if self.by_handle.get(&handle) == Some(&va) && self.by_va.get(&va).is_some_and(|b| b.handle == handle && b.n == n) {
            return Ok(());
        }
        if let Some(old) = self.by_handle.remove(&handle) {
            if let Some(b) = self.by_va.remove(&old) {
                self.vm.unmap(b.va, b.n);
            }
        }
        let end = va + n as u64 * PAGE;
        // Bindings overlapping the new range lose their record (their pages get covered).
        let over: Vec<u64> = self.by_va.range(..end).filter(|(_, b)| b.va + b.n as u64 * PAGE > va).map(|(a, _)| *a).collect();
        for a in over {
            if let Some(b) = self.by_va.remove(&a) {
                self.by_handle.remove(&b.handle);
                // Parts outside the new range are taken away too.
                if b.va < va {
                    self.vm.unmap(b.va, ((va - b.va) / PAGE) as usize);
                }
                let bend = b.va + b.n as u64 * PAGE;
                if bend > end {
                    self.vm.unmap(end, ((bend - end) / PAGE) as usize);
                }
            }
        }
        self.vm.map(va, &bo.pages, cache_of(bo)).map_err(|_| ENOMEM)?;
        self.by_va.insert(va, Bound { handle, va, n });
        self.by_handle.insert(handle, va);
        Ok(())
    }

    /// `handle` leaves this VM (call only once its work is done).
    fn unbind(&mut self, handle: u32) {
        if let Some(va) = self.by_handle.remove(&handle) {
            if let Some(b) = self.by_va.remove(&va) {
                self.vm.unmap(b.va, b.n);
            }
        }
    }
}

fn cache_of(_bo: &Bo) -> Cache {
    // Kaby Lake shares its last level cache with the processor: write-back there is
    // coherent both ways (i915's I915_CACHE_LLC), and HAS_LLC tells anv so.
    Cache::WriteBack
}

struct CtxE {
    vm: u32,
    hw: Option<Arc<Mutex<HwContext>>>,
}

#[derive(Default)]
struct SyncObj {
    /// Binary payload (or the timeline's last point).
    fence: Option<Fence>,
    /// Timeline points and their fences, in order.
    points: BTreeMap<u64, Fence>,
}

impl SyncObj {
    /// The fence for `point` (0 = binary): the first one at or after it.
    fn at(&self, point: u64) -> Option<Fence> {
        if point == 0 {
            return self.fence.clone();
        }
        self.points.range(point..).next().map(|(_, f)| f.clone())
    }

    /// The highest point already reached.
    fn value(&self) -> u64 {
        let mut v = 0;
        for (p, f) in &self.points {
            if f.done() || f.hung() {
                v = *p;
            } else {
                break;
            }
        }
        v
    }

    fn put(&mut self, point: u64, f: Fence) {
        if point == 0 {
            self.fence = Some(f);
        } else {
            self.points.insert(point, f.clone());
            self.fence = Some(f);
            // Points long reached need no keeping, except the last.
            while self.points.len() > 64 {
                let first = *self.points.keys().next().unwrap();
                if !self.points[&first].done() {
                    break;
                }
                self.points.remove(&first);
            }
        }
    }
}

struct DrmFile {
    pid: u64,
    next: u32,
    bos: BTreeMap<u32, Arc<BoE>>,
    vms: BTreeMap<u32, VmE>,
    ctxs: BTreeMap<u32, CtxE>,
    syncs: BTreeMap<u32, SyncObj>,
    /// Program mappings (address -> handle) from MMAP_OFFSET.
    maps: BTreeMap<u64, u32>,
    /// Closed buffers still in use by the GPU, with the VMs to take them out of.
    zombies: Vec<(Option<Fence>, u32, Arc<BoE>)>,
    resets: u32,
}

impl DrmFile {
    fn id(&mut self) -> u32 {
        self.next += 1;
        self.next
    }

    /// Context 0 and its VM, made at the first need.
    fn default_ctx(&mut self) -> Result<(), i32> {
        if self.ctxs.contains_key(&0) {
            return Ok(());
        }
        let vm = self.new_vm()?;
        self.ctxs.insert(0, CtxE { vm, hw: None });
        Ok(())
    }

    fn new_vm(&mut self) -> Result<u32, i32> {
        let vm = Vm::new().map_err(|_| ENOMEM)?;
        let id = self.id();
        self.vms.insert(id, VmE { vm, by_va: BTreeMap::new(), by_handle: BTreeMap::new() });
        Ok(id)
    }

    /// Free what the GPU is done with.
    fn reap(&mut self) {
        let mut i = 0;
        while i < self.zombies.len() {
            let ready = self.zombies[i].0.as_ref().is_none_or(|f| f.done() || f.hung());
            if ready {
                let (_, h, _bo) = self.zombies.swap_remove(i);
                for v in self.vms.values_mut() {
                    v.unbind(h);
                }
            } else {
                i += 1;
            }
        }
    }
}

static FILES: Mutex<BTreeMap<u64, DrmFile>> = Mutex::new(BTreeMap::new());
static NEXT_FILE: AtomicU64 = AtomicU64::new(1);
static REQUESTS: AtomicU64 = AtomicU64::new(0);
static FAILED: AtomicU64 = AtomicU64::new(0);
static SUBMITS: AtomicU64 = AtomicU64::new(0);

/// Is this NT path our device?
pub fn is_device(nt_path: &str) -> bool {
    let l = nt_path.to_ascii_lowercase();
    l == "\\??\\zarusgpu" || l == "\\device\\zarusgpu" || l == "\\\\.\\zarusgpu"
}

/// NtCreateFile of the device: a new DRM file, or None without an Intel GPU.
pub fn open() -> Option<u64> {
    init();
    if MMIO.load(Ordering::Relaxed) == 0 || find().is_none() {
        return None;
    }
    let id = NEXT_FILE.fetch_add(1, Ordering::Relaxed);
    let f = DrmFile {
        pid: crate::user::current_pid(),
        next: 0,
        bos: BTreeMap::new(),
        vms: BTreeMap::new(),
        ctxs: BTreeMap::new(),
        syncs: BTreeMap::new(),
        maps: BTreeMap::new(),
        zombies: Vec::new(),
        resets: 0,
    };
    crate::blackbox::open();
    FILES.lock().insert(id, f);
    Some(id)
}

/// The handle closed (or its program ended): everything goes once the GPU is done.
pub fn close(id: u64) {
    let Some(f) = FILES.lock().remove(&id) else { return };
    // Program mappings stay valid by themselves (they keep their pages); the rest must
    // wait for the GPU. On a thread of its own: closing must not block.
    let _ = crate::sched::spawn(move || {
        let mut f = f;
        let mut waits: Vec<Fence> = f.bos.values().filter_map(|b| b.last.lock().clone()).collect();
        waits.extend(f.zombies.iter().filter_map(|z| z.0.clone()));
        let t0 = crate::time::uptime_us();
        while !waits.iter().all(|w| w.done() || w.hung()) && crate::time::uptime_us() - t0 < 5_000_000 {
            crate::sched::sleep_ms(2);
        }
        // Buffers leave their VMs before either goes; contexts before their VMs.
        let handles: Vec<u32> = f.bos.keys().copied().collect();
        for v in f.vms.values_mut() {
            for h in &handles {
                v.unbind(*h);
            }
        }
        f.zombies.clear();
        f.reap();
        f.ctxs.clear();
        f.bos.clear();
        f.vms.clear();
    });
}

/// Every DRM file of an ended program.
pub fn process_ended(pid: u64) {
    let ids: Vec<u64> = FILES.lock().iter().filter(|(_, f)| f.pid == pid).map(|(i, _)| *i).collect();
    for id in ids {
        close(id);
    }
}

fn rd_struct<const N: usize>(at: u64) -> Result<[u8; N], i32> {
    let v = crate::user::read_user(at, N as u64).ok_or(EFAULT)?;
    let mut a = [0u8; N];
    a.copy_from_slice(&v);
    Ok(a)
}

fn put(at: u64, b: &[u8]) -> Result<(), i32> {
    crate::user::write_user(at, b).then_some(()).ok_or(EFAULT)
}

fn u32_at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}

fn u64_at(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap())
}

fn set32(b: &mut [u8], o: usize, v: u32) {
    b[o..o + 4].copy_from_slice(&v.to_le_bytes());
}

fn set64(b: &mut [u8], o: usize, v: u64) {
    b[o..o + 8].copy_from_slice(&v.to_le_bytes());
}

/// One request on file `id`. Ok, or the Linux errno.
pub fn ioctl(id: u64, code: u32, inb: u64, inlen: u64) -> Result<(), i32> {
    REQUESTS.fetch_add(1, Ordering::Relaxed);
    let r = request(id, code, inb, inlen);
    if r.is_err() {
        FAILED.fetch_add(1, Ordering::Relaxed);
    }
    r
}

fn request(id: u64, code: u32, a: u64, len: u64) -> Result<(), i32> {
    if code == CODE_UNMAP {
        let b = rd_struct::<16>(a)?;
        let addr = u64_at(&b, 0);
        Bo::unmap_from_process(addr, 0).map_err(|_| EINVAL)?;
        with(id, |f| {
            f.maps.remove(&addr);
            Ok(())
        })?;
        return Ok(());
    }
    if code & 0xFFFF_0000 != CODE_BASE || code & 3 != 0 {
        return Err(ENOTTY);
    }
    let nr = (code >> 2) & 0xFFF;
    let need = |n: u64| if len < n { Err(EINVAL) } else { Ok(()) };
    match nr {
        GETPARAM => {
            need(16)?;
            let b = rd_struct::<16>(a)?;
            let v = getparam(u32_at(&b, 0))?;
            put(u64_at(&b, 8), &v.to_le_bytes())
        }
        QUERY => {
            need(16)?;
            query(a)
        }
        GEM_GET_APERTURE => {
            need(16)?;
            let mut b = [0u8; 16];
            set64(&mut b, 0, 1 << 48);
            set64(&mut b, 8, 1 << 48);
            put(a, &b)
        }
        GEM_CREATE | GEM_CREATE_EXT => {
            need(16)?;
            let mut b = rd_struct::<16>(a)?;
            let size = u64_at(&b, 0);
            if size == 0 {
                return Err(EINVAL);
            }
            let bo = Bo::new(size).map_err(|_| ENOMEM)?;
            let real = bo.size;
            let h = with(id, |f| {
                let h = f.id();
                f.bos.insert(h, Arc::new(BoE { bo, caching: AtomicU32::new(1), tiling: AtomicU32::new(0), last: Mutex::new(None) }));
                Ok(h)
            })?;
            set64(&mut b, 0, real);
            set32(&mut b, 8, h);
            put(a, &b)
        }
        GEM_USERPTR => {
            need(24)?;
            let mut b = rd_struct::<24>(a)?;
            let (ptr, size, flags) = (u64_at(&b, 0), u64_at(&b, 8), u32_at(&b, 16));
            if size == 0 || ptr % PAGE != 0 || size % PAGE != 0 || flags & 1 != 0 {
                return Err(EINVAL);
            }
            let pml4 = crate::user::with_process(|p| p.pml4).ok_or(EFAULT)?;
            let bo = Bo::from_user(pml4, ptr, size).map_err(|_| EFAULT)?;
            let h = with(id, |f| {
                let h = f.id();
                f.bos.insert(h, Arc::new(BoE { bo, caching: AtomicU32::new(1), tiling: AtomicU32::new(0), last: Mutex::new(None) }));
                Ok(h)
            })?;
            set32(&mut b, 20, h);
            put(a, &b)
        }
        GEM_CLOSE => {
            need(8)?;
            let h = u32_at(&rd_struct::<8>(a)?, 0);
            with(id, |f| {
                let bo = f.bos.remove(&h).ok_or(ENOENT)?;
                let last = bo.last.lock().clone();
                f.zombies.push((last, h, bo));
                f.reap();
                Ok(())
            })
        }
        GEM_MMAP_GTT => {
            need(32)?;
            let mut b = rd_struct::<32>(a)?;
            let (h, flags) = (u32_at(&b, 0), u64_at(&b, 16));
            let bo = with(id, |f| f.bos.get(&h).cloned().ok_or(ENOENT))?;
            // GTT (0) and WC (1) are write-combined; WB (2) and FIXED (4) write-back.
            let wc = matches!(flags, 0 | 1);
            if flags == 3 || flags > 4 {
                return Err(EINVAL);
            }
            let addr = bo.bo.map_into_process(wc).map_err(|_| ENOMEM)?;
            with(id, |f| {
                f.maps.insert(addr, h);
                Ok(())
            })?;
            set64(&mut b, 8, addr);
            put(a, &b)
        }
        GEM_MMAP => {
            // The older call: {handle, pad, offset, size, addr_ptr, flags}; mapped whole.
            need(40)?;
            let mut b = rd_struct::<40>(a)?;
            let (h, off) = (u32_at(&b, 0), u64_at(&b, 8));
            let bo = with(id, |f| f.bos.get(&h).cloned().ok_or(ENOENT))?;
            let wc = u64_at(&b, 32) & 1 != 0;
            let addr = bo.bo.map_into_process(wc).map_err(|_| ENOMEM)?;
            with(id, |f| {
                f.maps.insert(addr, h);
                Ok(())
            })?;
            set64(&mut b, 24, addr + off);
            put(a, &b)
        }
        GEM_SET_TILING => {
            need(16)?;
            let mut b = rd_struct::<16>(a)?;
            let h = u32_at(&b, 0);
            let e = with(id, |f| f.bos.get(&h).cloned().ok_or(ENOENT))?;
            e.tiling.store(u32_at(&b, 4), Ordering::Relaxed);
            set32(&mut b, 12, 0); // no bit 6 swizzling
            put(a, &b)
        }
        GEM_GET_TILING => {
            need(16)?;
            let mut b = rd_struct::<16>(a)?;
            let h = u32_at(&b, 0);
            let t = with(id, |f| f.bos.get(&h).map(|e| e.tiling.load(Ordering::Relaxed)).ok_or(ENOENT))?;
            set32(&mut b, 4, t);
            set32(&mut b, 8, 0);
            set32(&mut b, 12, 0);
            put(a, &b)
        }
        GEM_SET_CACHING | GEM_GET_CACHING => {
            need(8)?;
            let mut b = rd_struct::<8>(a)?;
            let h = u32_at(&b, 0);
            let e = with(id, |f| f.bos.get(&h).cloned().ok_or(ENOENT))?;
            if nr == GEM_SET_CACHING {
                e.caching.store(u32_at(&b, 4), Ordering::Relaxed);
                Ok(())
            } else {
                set32(&mut b, 4, e.caching.load(Ordering::Relaxed));
                put(a, &b)
            }
        }
        GEM_SET_DOMAIN => {
            // Coherent through the shared cache; only wait for the GPU like i915 does.
            need(12)?;
            let h = u32_at(&rd_struct::<12>(a)?, 0);
            let e = with(id, |f| f.bos.get(&h).cloned().ok_or(ENOENT))?;
            let last = e.last.lock().clone();
            wait_fences(&last.into_iter().collect::<Vec<_>>(), true, u64::MAX).map(|_| ())
        }
        GEM_MADVISE => {
            need(12)?;
            let mut b = rd_struct::<12>(a)?;
            with(id, |f| f.bos.get(&u32_at(&b, 0)).map(|_| ()).ok_or(ENOENT))?;
            set32(&mut b, 8, 1); // retained
            put(a, &b)
        }
        GEM_BUSY => {
            need(8)?;
            let mut b = rd_struct::<8>(a)?;
            let e = with(id, |f| f.bos.get(&u32_at(&b, 0)).cloned().ok_or(ENOENT))?;
            let busy = e.last.lock().as_ref().is_some_and(|f| !f.done() && !f.hung());
            set32(&mut b, 4, if busy { 1 | 1 << 16 } else { 0 });
            put(a, &b)
        }
        GEM_WAIT => {
            need(16)?;
            let mut b = rd_struct::<16>(a)?;
            let e = with(id, |f| f.bos.get(&u32_at(&b, 0)).cloned().ok_or(ENOENT))?;
            let t = u64_at(&b, 8) as i64;
            let last = e.last.lock().clone();
            let start = now_ns();
            let deadline = if t < 0 { u64::MAX } else { start.saturating_add(t as u64) };
            let r = wait_fences(&last.into_iter().collect::<Vec<_>>(), true, deadline);
            if t >= 0 {
                let left = (t as u64).saturating_sub(now_ns() - start);
                set64(&mut b, 8, left);
                put(a, &b)?;
            }
            r.map(|_| ())
        }
        GEM_CONTEXT_CREATE => {
            // Old form {ctx_id, pad}; the new one (with extensions) is 16 bytes.
            need(8)?;
            let mut b = [0u8; 16];
            let n = len.min(16) as usize;
            b[..n].copy_from_slice(&crate::user::read_user(a, n as u64).ok_or(EFAULT)?);
            let (flags, ext) = (u32_at(&b, 4), if n >= 16 { u64_at(&b, 8) } else { 0 });
            let h = with(id, |f| {
                f.default_ctx()?;
                let h = f.id();
                let vm = f.ctxs[&0].vm;
                f.ctxs.insert(h, CtxE { vm, hw: None });
                Ok(h)
            })?;
            if flags & 1 != 0 {
                let mut e = ext;
                let mut hops = 0;
                while e != 0 && hops < 16 {
                    let x = rd_struct::<56>(e)?;
                    // I915_CONTEXT_CREATE_EXT_SETPARAM: the param struct after the 32-byte header.
                    if u32_at(&x, 8) == 0 {
                        if let Err(err) = set_ctx_param(id, h, u64_at(&x, 40), u64_at(&x, 48), u32_at(&x, 36)) {
                            let _ = with(id, |f| {
                                f.ctxs.remove(&h);
                                Ok(())
                            });
                            return Err(err);
                        }
                    }
                    e = u64_at(&x, 0);
                    hops += 1;
                }
            }
            set32(&mut b, 0, h);
            put(a, &b[..4])
        }
        GEM_CONTEXT_DESTROY => {
            need(8)?;
            let h = u32_at(&rd_struct::<8>(a)?, 0);
            if h == 0 {
                return Err(ENOENT);
            }
            // A context with work still queued finishes it (its image stays until then).
            with(id, |f| f.ctxs.remove(&h).map(|_| ()).ok_or(ENOENT))
        }
        GEM_CONTEXT_GETPARAM => {
            need(24)?;
            let mut b = rd_struct::<24>(a)?;
            let (h, p) = (u32_at(&b, 0), u64_at(&b, 8));
            let v = with(id, |f| {
                f.default_ctx()?;
                let c = f.ctxs.get(&h).ok_or(ENOENT)?;
                match p {
                    CP_GTT_SIZE => Ok(1u64 << 48),
                    CP_VM => Ok(c.vm as u64),
                    CP_BANNABLE | CP_RECOVERABLE | CP_PERSISTENCE => Ok(1),
                    CP_PRIORITY => Ok(0),
                    _ => Err(EINVAL),
                }
            })?;
            set64(&mut b, 16, v);
            put(a, &b)
        }
        GEM_CONTEXT_SETPARAM => {
            need(24)?;
            let b = rd_struct::<24>(a)?;
            set_ctx_param(id, u32_at(&b, 0), u64_at(&b, 8), u64_at(&b, 16), u32_at(&b, 4))
        }
        GEM_VM_CREATE => {
            need(16)?;
            let mut b = rd_struct::<16>(a)?;
            let v = with(id, |f| f.new_vm())?;
            set32(&mut b, 12, v);
            put(a, &b)
        }
        GEM_VM_DESTROY => {
            need(16)?;
            let v = u32_at(&rd_struct::<16>(a)?, 12);
            with(id, |f| {
                if f.ctxs.values().any(|c| c.vm == v) {
                    return Err(EBUSY);
                }
                f.reap();
                if f.zombies.is_empty() {
                    f.vms.remove(&v).map(|_| ()).ok_or(ENOENT)
                } else {
                    Err(EBUSY)
                }
            })
        }
        GEM_EXECBUFFER2 => {
            need(64)?;
            execbuffer(id, a)
        }
        GET_RESET_STATS => {
            need(24)?;
            let mut b = rd_struct::<24>(a)?;
            let h = u32_at(&b, 0);
            let (resets, banned) = with(id, |f| {
                let c = f.ctxs.get(&h).ok_or(ENOENT)?;
                Ok((f.resets, c.hw.as_ref().is_some_and(|c| c.lock().banned())))
            })?;
            set32(&mut b, 8, resets);
            set32(&mut b, 12, banned as u32);
            set32(&mut b, 16, 0);
            put(a, &b)
        }
        REG_READ => {
            need(16)?;
            let mut b = rd_struct::<16>(a)?;
            // Only the render engine's time stamp (0x2358; bit 0 asks for all 64 bits).
            if u64_at(&b, 0) & !1 != 0x2358 {
                return Err(EINVAL);
            }
            set64(&mut b, 8, timestamp());
            put(a, &b)
        }
        SYNCOBJ_CREATE => {
            need(8)?;
            let mut b = rd_struct::<8>(a)?;
            let signaled = u32_at(&b, 4) & 1 != 0;
            let h = with(id, |f| {
                let h = f.id();
                f.syncs.insert(h, SyncObj { fence: signaled.then_some(Fence::Done), points: BTreeMap::new() });
                Ok(h)
            })?;
            set32(&mut b, 0, h);
            put(a, &b)
        }
        SYNCOBJ_DESTROY => {
            need(8)?;
            let h = u32_at(&rd_struct::<8>(a)?, 0);
            with(id, |f| f.syncs.remove(&h).map(|_| ()).ok_or(ENOENT))
        }
        SYNCOBJ_RESET | SYNCOBJ_SIGNAL => {
            need(16)?;
            let b = rd_struct::<16>(a)?;
            let hs = read_u32s(u64_at(&b, 0), u32_at(&b, 8))?;
            with(id, |f| {
                for h in &hs {
                    let s = f.syncs.get_mut(h).ok_or(ENOENT)?;
                    s.fence = (nr == SYNCOBJ_SIGNAL).then_some(Fence::Done);
                }
                Ok(())
            })
        }
        SYNCOBJ_TIMELINE_SIGNAL => {
            need(24)?;
            let b = rd_struct::<24>(a)?;
            let n = u32_at(&b, 16);
            let (hs, ps) = (read_u32s(u64_at(&b, 0), n)?, read_u64s(u64_at(&b, 8), n)?);
            with(id, |f| {
                for (h, p) in hs.iter().zip(ps.iter()) {
                    f.syncs.get_mut(h).ok_or(ENOENT)?.put(*p, Fence::Done);
                }
                Ok(())
            })
        }
        SYNCOBJ_QUERY => {
            need(24)?;
            let b = rd_struct::<24>(a)?;
            let n = u32_at(&b, 16);
            let hs = read_u32s(u64_at(&b, 0), n)?;
            let vals = with(id, |f| hs.iter().map(|h| f.syncs.get(h).map(|s| s.value()).ok_or(ENOENT)).collect::<Result<Vec<u64>, i32>>())?;
            let mut out = Vec::with_capacity(vals.len() * 8);
            for v in vals {
                out.extend_from_slice(&v.to_le_bytes());
            }
            put(u64_at(&b, 8), &out)
        }
        SYNCOBJ_TRANSFER => {
            need(32)?;
            let b = rd_struct::<32>(a)?;
            let (src, dst, sp, dp) = (u32_at(&b, 0), u32_at(&b, 4), u64_at(&b, 8), u64_at(&b, 16));
            with(id, |f| {
                let fence = f.syncs.get(&src).ok_or(ENOENT)?.at(sp).ok_or(EINVAL)?;
                f.syncs.get_mut(&dst).ok_or(ENOENT)?.put(dp, fence);
                Ok(())
            })
        }
        SYNCOBJ_WAIT | SYNCOBJ_TIMELINE_WAIT => {
            let tl = nr == SYNCOBJ_TIMELINE_WAIT;
            need(if tl { 48 } else { 40 })?;
            let mut b = rd_struct::<48>(a).or_else(|_| rd_struct::<40>(a).map(|s| {
                let mut x = [0u8; 48];
                x[..40].copy_from_slice(&s);
                x
            }))?;
            let o = if tl { 8 } else { 0 };
            let (timeout, n, flags) = (u64_at(&b, 8 + o) as i64, u32_at(&b, 16 + o), u32_at(&b, 20 + o));
            let hs = read_u32s(u64_at(&b, 0), n)?;
            let ps = if tl { read_u64s(u64_at(&b, 8), n)? } else { alloc::vec![0; n as usize] };
            let deadline = if timeout < 0 { u64::MAX } else { timeout as u64 };
            let first = sync_wait(id, &hs, &ps, flags, deadline)?;
            set32(&mut b, 24 + o, first);
            put(a, &b[..if tl { 48 } else { 40 }])
        }
        _ => Err(ENOTTY),
    }
}

fn with<R>(id: u64, f: impl FnOnce(&mut DrmFile) -> Result<R, i32>) -> Result<R, i32> {
    let mut g = FILES.lock();
    let file = g.get_mut(&id).ok_or(ENODEV)?;
    f(file)
}

fn read_u32s(at: u64, n: u32) -> Result<Vec<u32>, i32> {
    if n > 4096 {
        return Err(EINVAL);
    }
    let b = crate::user::read_user(at, n as u64 * 4).ok_or(EFAULT)?;
    Ok(b.chunks_exact(4).map(|c| u32::from_le_bytes(c.try_into().unwrap())).collect())
}

fn read_u64s(at: u64, n: u32) -> Result<Vec<u64>, i32> {
    if n > 4096 {
        return Err(EINVAL);
    }
    let b = crate::user::read_user(at, n as u64 * 8).ok_or(EFAULT)?;
    Ok(b.chunks_exact(8).map(|c| u64::from_le_bytes(c.try_into().unwrap())).collect())
}

/// Nanoseconds on the clock programs see as QueryPerformanceCounter (10 MHz), which the
/// shim uses for CLOCK_MONOTONIC: absolute sync object timeouts are on it.
fn now_ns() -> u64 {
    crate::time::ticks().saturating_mul(100)
}

/// Wait until all (or any) fences are done, or the absolute deadline (ns). Ok(index of a
/// done one), or ETIME; EIO if the GPU hung on one we needed.
fn wait_fences(fs: &[Fence], all: bool, deadline: u64) -> Result<u32, i32> {
    loop {
        let mut first = None;
        let mut left = false;
        for (i, f) in fs.iter().enumerate() {
            if f.done() {
                first.get_or_insert(i as u32);
            } else if f.hung() {
                return Err(EIO);
            } else {
                left = true;
            }
        }
        if !left || (!all && first.is_some()) {
            return Ok(first.unwrap_or(0));
        }
        if now_ns() >= deadline {
            return Err(ETIME);
        }
        crate::sched::sleep_ms(1);
    }
}

/// SYNCOBJ_WAIT: fences may not exist yet (WAIT_FOR_SUBMIT: wait for them too).
fn sync_wait(id: u64, hs: &[u32], ps: &[u64], flags: u32, deadline: u64) -> Result<u32, i32> {
    loop {
        let fences = with(id, |f| hs.iter().zip(ps.iter()).map(|(h, p)| f.syncs.get(h).map(|s| s.at(*p)).ok_or(ENOENT)).collect::<Result<Vec<Option<Fence>>, i32>>())?;
        if fences.iter().all(|f| f.is_some()) || flags & (SYNC_WAIT_FOR_SUBMIT | SYNC_WAIT_AVAILABLE) == 0 {
            if fences.iter().any(|f| f.is_none()) {
                return Err(EINVAL);
            }
            if flags & SYNC_WAIT_AVAILABLE != 0 {
                return Ok(0);
            }
            let fs: Vec<Fence> = fences.into_iter().map(|f| f.unwrap()).collect();
            return wait_fences(&fs, flags & SYNC_WAIT_ALL != 0, deadline);
        }
        if flags & SYNC_WAIT_ALL == 0 {
            if let Some(i) = fences.iter().position(|f| f.as_ref().is_some_and(|f| f.done())) {
                return Ok(i as u32);
            }
        }
        if now_ns() >= deadline {
            return Err(ETIME);
        }
        crate::sched::sleep_ms(1);
    }
}

fn set_ctx_param(id: u64, h: u32, p: u64, v: u64, size: u32) -> Result<(), i32> {
    match p {
        CP_VM => with(id, |f| {
            if !f.vms.contains_key(&(v as u32)) {
                return Err(ENOENT);
            }
            let c = f.ctxs.get_mut(&h).ok_or(ENOENT)?;
            if c.hw.is_some() {
                return Err(EBUSY);
            }
            c.vm = v as u32;
            Ok(())
        }),
        CP_ENGINES => {
            // {extensions, then class/instance pairs}: render (class 0) only.
            if size == 0 {
                return Ok(());
            }
            if !(8..=8 + 4 * 64).contains(&size) {
                return Err(EINVAL);
            }
            let b = crate::user::read_user(v, size as u64).ok_or(EFAULT)?;
            if b[8..].chunks_exact(4).any(|e| u16::from_le_bytes([e[0], e[1]]) != 0) {
                return Err(EINVAL);
            }
            with(id, |f| f.ctxs.get(&h).map(|_| ()).ok_or(ENOENT))
        }
        CP_RECOVERABLE | CP_PRIORITY | CP_BANNABLE | CP_PERSISTENCE => with(id, |f| f.ctxs.get(&h).map(|_| ()).ok_or(ENOENT)),
        _ => Err(EINVAL),
    }
}

/// i915's I915_PARAM_* answers for Kaby Lake GT2 (what anv asks for).
fn getparam(p: u32) -> Result<i32, i32> {
    let id = crate::pci::read32(0, 2, 0, 0);
    let rev = crate::pci::read32(0, 2, 0, 8) & 0xFF;
    Ok(match p {
        4 => (id >> 16) as i32, // CHIPSET_ID
        32 => rev as i32,       // REVISION
        5 | 9 | 15 | 16 | 19 | 25 | 26 | 37 | 43 | 44 | 45 | 48 | 49 | 55 => 1, // GEM, EXECBUF2, RELAXED_DELTA, GEN7_SOL_RESET, WAIT_TIMEOUT, NO_RELOC, HANDLE_LUT, SOFTPIN, EXEC_ASYNC/FENCE/CAPTURE, BATCH_FIRST, FENCE_ARRAY, TIMELINE_FENCES
        17 => 1,                // HAS_LLC
        18 => 2,                // HAS_ALIASING_PPGTT: full
        11 => 1,                // HAS_BLT (old check)
        10 | 22 | 31 => 0,      // HAS_BSD, HAS_VEBOX, HAS_BSD2: only the render engine
        28 => 10,               // CMD_PARSER_VERSION
        30 | 40 => 4,           // MMAP_VERSION, MMAP_GTT_VERSION
        33 => 3,                // SUBSLICE_TOTAL
        34 => 24,               // EU_TOTAL
        35 => 1,                // HAS_GPU_RESET
        46 => 1,                // SLICE_MASK
        47 => 0b111,            // SUBSLICE_MASK
        50 => 1,                // HAS_CONTEXT_ISOLATION (render)
        51 => 12_000_000,       // CS_TIMESTAMP_FREQUENCY (Gen9: 12 MHz)
        56 => 0,                // HAS_USERPTR_PROBE
        _ => return Err(EINVAL),
    })
}

/// DRM_IOCTL_I915_QUERY: engines, topology, memory.
fn query(a: u64) -> Result<(), i32> {
    let q = rd_struct::<16>(a)?;
    if u32_at(&q, 4) != 0 {
        return Err(EINVAL);
    }
    let (n, items) = (u32_at(&q, 0), u64_at(&q, 8));
    if n > 64 {
        return Err(EINVAL);
    }
    for i in 0..n as u64 {
        let at = items + i * 24;
        let mut it = rd_struct::<24>(at)?;
        let (qid, length, data) = (u64_at(&it, 0), u32_at(&it, 8) as i32, u64_at(&it, 16));
        let body: Option<Vec<u8>> = match qid {
            // TOPOLOGY_INFO (1) and GEOMETRY_SUBSLICES (6): 1 slice, 3 subslices of 8 EUs.
            1 | 6 => {
                let mut t = alloc::vec![0u8; 16 + 1 + 1 + 3];
                let h = [0u16, 1, 3, 8, 1, 1, 2, 1];
                for (k, v) in h.iter().enumerate() {
                    t[k * 2..k * 2 + 2].copy_from_slice(&v.to_le_bytes());
                }
                t[16] = 1; // slice 0
                t[17] = 0b111; // subslices 0-2
                t[18] = 0xFF; // 8 EUs each
                t[19] = 0xFF;
                t[20] = 0xFF;
                Some(t)
            }
            // ENGINE_INFO (2): the render engine.
            2 => {
                let mut t = alloc::vec![0u8; 16 + 56];
                t[0] = 1;
                // engine class 0, instance 0; flags, capabilities 0; logical instance 0.
                Some(t)
            }
            // MEMORY_REGIONS (4): system memory.
            4 => {
                let mut t = alloc::vec![0u8; 16 + 88];
                t[0] = 1;
                let total = crate::memory::frames::total_ram();
                t[16 + 8..16 + 16].copy_from_slice(&total.to_le_bytes());
                t[16 + 16..16 + 24].copy_from_slice(&crate::memory::paging::free_bytes().to_le_bytes());
                Some(t)
            }
            _ => None,
        };
        let new_len: i32 = match body {
            None => -EINVAL,
            Some(b) if length == 0 => b.len() as i32,
            Some(b) if (length as usize) < b.len() => {
                let _ = b;
                -EINVAL
            }
            Some(b) => {
                put(data, &b)?;
                b.len() as i32
            }
        };
        set32(&mut it, 8, new_len as u32);
        put(at, &it)?;
    }
    Ok(())
}

/// The render engine's time stamp counter (64 bits from two reads).
fn timestamp() -> u64 {
    let m = MMIO.load(Ordering::Relaxed);
    if m == 0 {
        return 0;
    }
    // Render engine registers: awake (forcewake) for the read, as i915 does.
    forcewake(m, || loop {
        let hi = rd(m, 0x235C);
        let lo = rd(m, 0x2358);
        if rd(m, 0x235C) == hi {
            return (hi as u64) << 32 | lo as u64;
        }
    })
    .unwrap_or(0)
}

/// A refused EXECBUFFER2, with why in the log (the first 40 of them).
fn refuse(e: i32, why: &str) -> i32 {
    static N: AtomicU32 = AtomicU32::new(0);
    if N.fetch_add(1, Ordering::Relaxed) < 40 {
        crate::println!("[gpu] execbuffer refused (error {e}): {why}");
    }
    e
}

/// GEM_EXECBUFFER2: softpinned buffers only (anv on Gen9 never relocates).
fn execbuffer(id: u64, a: u64) -> Result<(), i32> {
    let b = rd_struct::<64>(a)?;
    let (objs_at, count, start, blen) = (u64_at(&b, 0), u32_at(&b, 8), u32_at(&b, 12), u32_at(&b, 16));
    let (ncl, cl_at, flags, ctx_id) = (u32_at(&b, 28), u64_at(&b, 32), u64_at(&b, 40), u64_at(&b, 48) as u32);
    if count == 0 || count > 16384 || flags & (EXEC_FENCE_IN | EXEC_FENCE_OUT | EXEC_FENCE_SUBMIT) != 0 {
        return Err(refuse(EINVAL, &format!("{count} buffers, flags {flags:#x}")));
    }
    // Engine index (with the ENGINES list: 0 = render) or the old ring numbers.
    if flags & EXEC_RING_MASK > 1 {
        return Err(refuse(EINVAL, &format!("engine {} (only the render engine)", flags & EXEC_RING_MASK)));
    }
    // drm_i915_gem_exec_object2 is 56 bytes.
    let raw = crate::user::read_user(objs_at, count as u64 * 56).ok_or(EFAULT)?;
    let mut objs = Vec::with_capacity(count as usize);
    for o in raw.chunks_exact(56) {
        let (h, nrel, off, of) = (u32_at(o, 0), u32_at(o, 4), u64_at(o, 24), u64_at(o, 32));
        if nrel != 0 || of & OBJ_PINNED == 0 || off & 0xFFF != 0 {
            return Err(refuse(EINVAL, &format!("buffer {h}: {nrel} relocations, flags {of:#x}, address {off:#x} (fixed page addresses only)")));
        }
        objs.push((h, off & ((1 << 48) - 1)));
    }
    // Fences: waits before, signals after.
    let mut waits: Vec<(u32, u64)> = Vec::new();
    let mut signals: Vec<(u32, u64)> = Vec::new();
    if flags & EXEC_FENCE_ARRAY != 0 && flags & EXEC_USE_EXTENSIONS == 0 {
        let f = crate::user::read_user(cl_at, ncl as u64 * 8).ok_or(EFAULT)?;
        for e in f.chunks_exact(8) {
            let (h, fl) = (u32_at(e, 0), u32_at(e, 4));
            if fl & FENCE_WAIT != 0 {
                waits.push((h, 0));
            }
            if fl & FENCE_SIGNAL != 0 {
                signals.push((h, 0));
            }
        }
    }
    if flags & EXEC_USE_EXTENSIONS != 0 {
        let mut e = cl_at;
        let mut hops = 0;
        while e != 0 && hops < 8 {
            let x = rd_struct::<56>(e)?;
            if u32_at(&x, 8) == 0 {
                // TIMELINE_FENCES: count, handles (exec_fence), points.
                let (n, hs, vs) = (u64_at(&x, 32), u64_at(&x, 40), u64_at(&x, 48));
                if n > 4096 {
                    return Err(refuse(EINVAL, &format!("{n} timeline fences")));
                }
                let f = crate::user::read_user(hs, n * 8).ok_or(EFAULT)?;
                let pts = read_u64s(vs, n as u32)?;
                for (k, e) in f.chunks_exact(8).enumerate() {
                    let (h, fl) = (u32_at(e, 0), u32_at(e, 4));
                    if fl & FENCE_WAIT != 0 {
                        waits.push((h, pts[k]));
                    }
                    if fl & FENCE_SIGNAL != 0 {
                        signals.push((h, pts[k]));
                    }
                }
            }
            e = u64_at(&x, 0);
            hops += 1;
        }
    }
    if !waits.is_empty() {
        let hs: Vec<u32> = waits.iter().map(|w| w.0).collect();
        let ps: Vec<u64> = waits.iter().map(|w| w.1).collect();
        // Earlier work of ours runs in order anyway; waiting here keeps it simple.
        sync_wait(id, &hs, &ps, SYNC_WAIT_ALL | SYNC_WAIT_FOR_SUBMIT, now_ns() + 10_000_000_000)?;
    }
    with(id, |f| {
        f.reap();
        f.default_ctx()?;
        let c = f.ctxs.get(&ctx_id).ok_or(ENOENT)?;
        let vm_id = c.vm;
        let batch = if flags & EXEC_BATCH_FIRST != 0 { objs[0] } else { objs[objs.len() - 1] };
        let mut used: Vec<Arc<BoE>> = Vec::with_capacity(objs.len());
        for (h, _) in &objs {
            used.push(f.bos.get(h).cloned().ok_or(ENOENT)?);
        }
        let batch_size = f.bos[&batch.0].bo.size;
        let vm = f.vms.get_mut(&vm_id).ok_or(ENOENT)?;
        for ((h, off), e) in objs.iter().zip(used.iter()) {
            vm.bind(*h, &e.bo, *off)?;
        }
        let pml4 = vm.vm.pml4_phys();
        let _ = vm.vm.take_changed(); // each submit invalidates the GPU's TLBs
        let c = f.ctxs.get_mut(&ctx_id).ok_or(ENOENT)?;
        let hw = match &c.hw {
            Some(hw) => hw.clone(),
            None => {
                let hw = Arc::new(Mutex::new(HwContext::new(pml4).map_err(|e| refuse(super::ctx::errno_of(&e), &e))?));
                c.hw = Some(hw.clone());
                hw
            }
        };
        let len = if blen == 0 { (batch_size.saturating_sub(start as u64)) as u32 } else { blen };
        if start as u64 >= batch_size || len == 0 {
            return Err(refuse(EINVAL, &format!("batch start {start} length {len} in a {batch_size}-byte buffer")));
        }
        let seq = hw.lock().submit(batch.1 + start as u64, len, 0).map_err(|e| refuse(super::ctx::errno_of(&e), &e))?;
        SUBMITS.fetch_add(1, Ordering::Relaxed);
        let fence = Fence::Gpu(hw, seq);
        for e in &used {
            *e.last.lock() = Some(fence.clone());
        }
        for (h, p) in &signals {
            f.syncs.get_mut(h).ok_or(ENOENT)?.put(*p, fence.clone());
        }
        Ok(())
    })
}

/// Has program `pid` the device open?
pub fn used_by(pid: u64) -> bool {
    FILES.lock().values().any(|f| f.pid == pid)
}

/// `gpu drm`: what the device has done.
pub fn info() -> String {
    let g = FILES.lock();
    let files: Vec<String> = g
        .iter()
        .map(|(i, f)| format!("file {i} (pid {}): {} buffers, {} VMs, {} contexts, {} sync objects, {} mappings", f.pid, f.bos.len(), f.vms.len(), f.ctxs.len(), f.syncs.len(), f.maps.len()))
        .collect();
    format!(
        "3D device \\\\.\\ZarusGpu: {} requests ({} failed), {} batches run; {}",
        REQUESTS.load(Ordering::Relaxed),
        FAILED.load(Ordering::Relaxed),
        SUBMITS.load(Ordering::Relaxed),
        if files.is_empty() { String::from("nothing open") } else { files.join("; ") }
    )
}

#[allow(dead_code)]
fn hang_errno(h: Hang) -> i32 {
    h.errno()
}
