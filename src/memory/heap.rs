//! The kernel heap, so we can use `Box`, `Vec`, `String` and friends.

use super::paging;
use linked_list_allocator::LockedHeap;

pub const HEAP_START: u64 = 0xFFFF_9000_0000_0000;
/// Room for the back buffers (1800x1200x4 = 8.6 MB each) and the window animations,
/// which hold a few full-screen pictures at once.
pub const HEAP_SIZE: u64 = 256 * 1024 * 1024;

static ALLOCATOR: LockedHeap = LockedHeap::empty();

/// The heap, with this processor's thread kept from being switched out while it holds
/// the heap's lock. Otherwise a thread switched out holding it left every processor
/// that then asked for memory with interrupts off (inside another lock) spinning
/// forever: the whole system froze (seen with Brave: all four processors waiting in
/// the allocator). Interrupts stay on (turning them off for each allocation, which can
/// take a while on a fragmented heap, made key presses get lost).
struct Heap;

#[global_allocator]
static HEAP: Heap = Heap;

/// Per processor: allocations in progress there (the scheduler doesn't switch the
/// running thread away while this isn't 0).
pub static IN_HEAP: [core::sync::atomic::AtomicU32; crate::smp::MAX_CPUS] = [const { core::sync::atomic::AtomicU32::new(0) }; crate::smp::MAX_CPUS];

/// Is an allocation under way on this processor (it may hold the heap's lock)?
pub fn in_progress_here() -> bool {
    x86_64::instructions::interrupts::without_interrupts(|| IN_HEAP[crate::smp::current()].load(core::sync::atomic::Ordering::SeqCst) != 0)
}

fn guarded<R>(f: impl FnOnce() -> R) -> R {
    use core::sync::atomic::Ordering;
    use x86_64::instructions::interrupts;
    // Marked with interrupts off so the mark and the processor it's on match; from
    // then on this thread stays on this processor until the mark is taken off.
    let c = interrupts::without_interrupts(|| {
        let c = crate::smp::current();
        IN_HEAP[c].fetch_add(1, Ordering::SeqCst);
        c
    });
    let r = f();
    IN_HEAP[c].fetch_sub(1, Ordering::SeqCst);
    r
}

// ---- Small pieces ----------------------------------------------------------------------------
//
// The list behind ALLOCATOR is one chain of every hole in the heap, in order of address, and
// both taking and giving back walk along it: with thousands of holes each small piece took
// longer than the system call it was for, one processor at a time. So pieces up to 2 KiB come
// from piles of ready ones of the same size: one pile for each processor, and a shared one
// that evens them out. They are cut from blocks of 64 KiB, which stay with their size.

/// The sizes, and where a request for `n` 16-byte steps goes.
const SIZES: [usize; 12] = [16, 32, 48, 64, 96, 128, 192, 256, 512, 768, 1024, 2048];
const LARGEST: usize = SIZES[SIZES.len() - 1];
const fn classes() -> [u8; LARGEST / 16 + 1] {
    let mut t = [0u8; LARGEST / 16 + 1];
    let (mut i, mut k) = (0, 0);
    while i < t.len() {
        if i * 16 > SIZES[k] {
            k += 1;
        }
        t[i] = k as u8;
        i += 1;
    }
    t
}
static CLASS: [u8; LARGEST / 16 + 1] = classes();
const BLOCK: usize = 64 << 10;
/// So many move between a processor's pile and the shared one at a time.
const HANDFUL: usize = 32;

/// A pile of free pieces: each holds the address of the next.
struct Pile {
    first: usize,
    count: usize,
}

impl Pile {
    fn take(&mut self) -> usize {
        let p = self.first;
        if p != 0 {
            // SAFETY: a free piece of at least 16 bytes in a pile holds the next one's address.
            self.first = unsafe { *(p as *const usize) };
            self.count -= 1;
        }
        p
    }

    /// SAFETY: `p` is a free piece of this pile's size that nobody uses.
    unsafe fn put(&mut self, p: usize) {
        unsafe { *(p as *mut usize) = self.first };
        self.first = p;
        self.count += 1;
    }
}

type Piles = [spin::Mutex<Pile>; SIZES.len()];
const NO_PILES: Piles = [const { spin::Mutex::new(Pile { first: 0, count: 0 }) }; SIZES.len()];
/// (Each processor's on cache lines of its own.)
#[repr(align(128))]
struct Own(Piles);
static OWN: [Own; crate::smp::MAX_CPUS] = [const { Own(NO_PILES) }; crate::smp::MAX_CPUS];
static SHARED: Piles = NO_PILES;
/// Bytes of the blocks the pieces were cut from.
static BLOCKS: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// Which size a request gets; None: too large. The same for the same layout, always.
fn class_of(l: &core::alloc::Layout) -> Option<usize> {
    // (Pieces of a power of two lie on multiples of it, as the blocks do.)
    let size = if l.align() > 16 { l.size().max(l.align()).next_power_of_two() } else { l.size() };
    if size > LARGEST {
        return None;
    }
    Some(CLASS[size.div_ceil(16)] as usize)
}

/// One free piece of size `k`, or 0.
fn small(k: usize) -> usize {
    use x86_64::instructions::interrupts::without_interrupts;
    let ready = without_interrupts(|| {
        let mut own = OWN[crate::smp::current()].0[k].lock();
        if own.first == 0 {
            let mut all = SHARED[k].lock();
            for _ in 0..HANDFUL {
                match all.take() {
                    0 => break,
                    // SAFETY: just taken from the pile of the same size.
                    p => unsafe { own.put(p) },
                }
            }
        }
        own.take()
    });
    if ready != 0 {
        return ready;
    }
    let block = core::alloc::Layout::from_size_align(BLOCK, 4096).unwrap();
    // SAFETY: a layout that isn't empty.
    let at = guarded(|| unsafe { core::alloc::GlobalAlloc::alloc(&ALLOCATOR, block) }) as usize;
    if at == 0 {
        return 0;
    }
    BLOCKS.fetch_add(BLOCK as u64, core::sync::atomic::Ordering::Relaxed);
    let n = BLOCK / SIZES[k];
    // Chained outside the lock; the last one's end meets the pile.
    for i in 1..n {
        let next = if i + 1 < n { at + (i + 1) * SIZES[k] } else { 0 };
        // SAFETY: inside the new block, which nobody else knows.
        unsafe { *((at + i * SIZES[k]) as *mut usize) = next };
    }
    without_interrupts(|| {
        let mut all = SHARED[k].lock();
        // SAFETY: the last piece of the new chain.
        unsafe { *((at + (n - 1) * SIZES[k]) as *mut usize) = all.first };
        all.first = at + SIZES[k];
        all.count += n - 1;
    });
    at
}

/// SAFETY: `p` came from `small(k)` and nobody uses it.
unsafe fn small_back(p: usize, k: usize) {
    x86_64::instructions::interrupts::without_interrupts(|| {
        let mut own = OWN[crate::smp::current()].0[k].lock();
        unsafe { own.put(p) };
        if own.count >= 2 * HANDFUL {
            let mut all = SHARED[k].lock();
            for _ in 0..HANDFUL {
                unsafe { all.put(own.take()) };
            }
        }
    });
}

// SAFETY: small pieces come from the piles above, each in one hand at a time; the rest from
// LockedHeap, which is a correct allocator (with the no-switch mark around each call).
unsafe impl core::alloc::GlobalAlloc for Heap {
    unsafe fn alloc(&self, layout: core::alloc::Layout) -> *mut u8 {
        match class_of(&layout) {
            Some(k) => small(k) as *mut u8,
            None => guarded(|| unsafe { core::alloc::GlobalAlloc::alloc(&ALLOCATOR, layout) }),
        }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: core::alloc::Layout) {
        match class_of(&layout) {
            Some(k) => unsafe { small_back(ptr as usize, k) },
            None => guarded(|| unsafe { core::alloc::GlobalAlloc::dealloc(&ALLOCATOR, ptr, layout) }),
        }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: core::alloc::Layout, size: usize) -> *mut u8 {
        // SAFETY: the caller's size and the old alignment make a valid layout.
        let new = unsafe { core::alloc::Layout::from_size_align_unchecked(size, layout.align()) };
        if class_of(&layout).is_some_and(|k| class_of(&new) == Some(k)) {
            return ptr;
        }
        unsafe {
            let to = self.alloc(new);
            if !to.is_null() {
                core::ptr::copy_nonoverlapping(ptr, to, size.min(layout.size()));
                self.dealloc(ptr, layout);
            }
            to
        }
    }
}

/// Bytes of small pieces that wait in the piles.
fn piled() -> u64 {
    x86_64::instructions::interrupts::without_interrupts(|| {
        let own = OWN.iter().flat_map(|o| o.0.iter().enumerate());
        own.chain(SHARED.iter().enumerate()).map(|(k, p)| (p.lock().count * SIZES[k]) as u64).sum()
    })
}

/// How long taking and giving back 64 bytes takes, in ns: from the piles, and from the one
/// long list behind them (what every small piece took before).
pub fn speed() -> (u64, u64) {
    let l = core::alloc::Layout::new::<[u64; 8]>();
    let time = |a: &dyn core::alloc::GlobalAlloc| {
        // (Twice: the first round only fills the piles.)
        let mut ns = 0;
        for _ in 0..2 {
            let mut kept = [core::ptr::null_mut(); 32];
            let t = crate::time::rdtsc();
            for p in &mut kept {
                // SAFETY: a layout that isn't empty; each goes back once, below.
                *p = unsafe { a.alloc(l) };
            }
            for p in kept.into_iter().filter(|p| !p.is_null()) {
                unsafe { a.dealloc(p, l) };
            }
            ns = (crate::time::rdtsc() - t) * 1_000_000 / crate::time::tsc_per_ms().max(1) / 32;
        }
        ns
    };
    (time(&Heap), guarded(|| time(&ALLOCATOR)))
}

pub fn init() {
    paging::map_new(HEAP_START, HEAP_SIZE);
    // SAFETY: the range was just mapped and is used for nothing else.
    unsafe { ALLOCATOR.lock().init(HEAP_START as *mut u8, HEAP_SIZE as usize) };
}

/// Bytes of the blocks small pieces are cut from.
pub fn blocks() -> u64 {
    BLOCKS.load(core::sync::atomic::Ordering::Relaxed)
}

/// Bytes of the heap in use right now (the heap itself is reserved whole at boot).
pub fn used() -> u64 {
    x86_64::instructions::interrupts::without_interrupts(|| ALLOCATOR.lock().used() as u64).saturating_sub(piled())
}

/// Memory really in use: pages handed out, counting the heap by what is in it.
pub fn in_use(allocated: u64) -> u64 {
    allocated.saturating_sub(HEAP_SIZE) + used()
}
