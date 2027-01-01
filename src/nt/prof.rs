//! Start-up profiler for Windows programs: where a program's first seconds go.
//!
//! Every Windows program is measured from the moment it is started:
//! - each system call it makes (count, time inside, and how much of that time a
//!   processor really worked rather than waited), for all its threads and for its
//!   main thread on its own;
//! - samples of where its own code (and Wine's DLLs in it) was running, taken on every
//!   timer tick (250 a second per processor) until its first picture is on screen;
//! - the shared NT process table lock (how often a call had to wait for it) and swap.
//!
//! When the program shows its first picture (or ends first), a `[startup]` report
//! goes to the console and the serial/network log. `ntprof` shows the same for every
//! running Windows program; `ntprof PID` asks that program for a fresh report.

use super::*;
use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

#[derive(Clone, Copy, Default)]
struct Cost {
    count: u64,
    /// Time stamp counter ticks from entry to return.
    wall: u64,
    /// Of those, ticks this thread actually ran (the rest it waited or was queued).
    cpu: u64,
}

impl Cost {
    fn add(&mut self, wall: u64, cpu: u64) {
        self.count += 1;
        self.wall += wall;
        self.cpu += cpu.min(wall);
    }
}

#[derive(Default)]
struct ThreadStat {
    /// When it made its first system call, and its running time then.
    first_at: u64,
    first_run: u64,
    /// Its running time at its last system call's return.
    last_run: u64,
    sys: Cost,
}

struct Prof {
    name: String,
    pml4: u64,
    start: u64,
    calls: BTreeMap<u64, Cost>,
    main: BTreeMap<u64, Cost>,
    threads: BTreeMap<u64, ThreadStat>,
    marks: Vec<(u64, String)>,
    /// File opens by name (NtCreateFile/NtOpenFile/attribute queries).
    opens: BTreeMap<String, Cost>,
    reported: bool,
    want_report: bool,
    /// Counters (PROCS_*, SWAP_*) when it started.
    base: [u64; 5],
}

static PROFS: Mutex<BTreeMap<u64, Prof>> = Mutex::new(BTreeMap::new());

/// The shared NT process table lock: uses, uses that had to wait, ticks waited.
/// Who holds the process table's lock: the place in the source, how often, how long in
/// all and at most (time stamp ticks). All programs together, since the start.
struct Holder {
    place: AtomicU64,
    count: AtomicU64,
    tsc: AtomicU64,
    longest: AtomicU64,
}
static HOLDERS: [Holder; 256] =
    [const { Holder { place: AtomicU64::new(0), count: AtomicU64::new(0), tsc: AtomicU64::new(0), longest: AtomicU64::new(0) } }; 256];

pub fn procs_held(from: &'static core::panic::Location<'static>, tsc: u64) {
    let key = from as *const _ as u64;
    let first = (key >> 3).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 56;
    for i in 0..8 {
        let h = &HOLDERS[(first as usize + i) % HOLDERS.len()];
        let was = h.place.load(Ordering::Relaxed);
        if was == key || was == 0 && h.place.compare_exchange(0, key, Ordering::Relaxed, Ordering::Relaxed).is_ok() {
            h.count.fetch_add(1, Ordering::Relaxed);
            h.tsc.fetch_add(tsc, Ordering::Relaxed);
            h.longest.fetch_max(tsc, Ordering::Relaxed);
            return;
        }
    }
}

/// `ntprof lock`: the places that held the process table longest.
pub fn holders(n: usize) -> String {
    use core::fmt::Write;
    let mut all: Vec<_> = HOLDERS
        .iter()
        .filter(|h| h.place.load(Ordering::Relaxed) != 0)
        .map(|h| (h.tsc.load(Ordering::Relaxed), h.count.load(Ordering::Relaxed), h.longest.load(Ordering::Relaxed), h.place.load(Ordering::Relaxed)))
        .collect();
    all.sort_unstable_by(|a, b| b.cmp(a));
    let us = |t: u64| t * 1000 / crate::time::tsc_per_ms().max(1);
    let mut s = String::from("NT table lock held longest by:");
    for (tsc, count, longest, place) in all.into_iter().take(n) {
        // SAFETY: only addresses of 'static Locations are stored (procs_held).
        let at = unsafe { &*(place as *const core::panic::Location<'static>) };
        let _ = write!(s, "\n  {}:{} {} ms in {} uses, at most {} us", at.file(), at.line(), us(tsc) / 1000, count, us(longest));
    }
    s
}

pub static PROCS_USES: AtomicU64 = AtomicU64::new(0);
pub static PROCS_WAITS: AtomicU64 = AtomicU64::new(0);
pub static PROCS_WAIT_TSC: AtomicU64 = AtomicU64::new(0);
/// Pages brought back from the swap file, and ticks spent on it.
pub static SWAP_INS: AtomicU64 = AtomicU64::new(0);
pub static SWAP_TSC: AtomicU64 = AtomicU64::new(0);

fn counters() -> [u64; 5] {
    [
        PROCS_USES.load(Ordering::Relaxed),
        PROCS_WAITS.load(Ordering::Relaxed),
        PROCS_WAIT_TSC.load(Ordering::Relaxed),
        SWAP_INS.load(Ordering::Relaxed),
        SWAP_TSC.load(Ordering::Relaxed),
    ]
}

// ---- Code samples ----------------------------------------------------------------------------

/// Address spaces being sampled (0 = free slot).
static WATCH: [AtomicU64; 16] = [const { AtomicU64::new(0) }; 16];
const RING: usize = 1 << 16;
/// (address space, thread id << 48 | address). An address of 0 = the thread was in the
/// kernel (a system call or an interrupt).
static SAMPLES: [[AtomicU64; 2]; RING] = [const { [AtomicU64::new(0), AtomicU64::new(0)] }; RING];
static NEXT: AtomicUsize = AtomicUsize::new(0);

fn watch(pml4: u64, on: bool) {
    for w in &WATCH {
        if on {
            if w.compare_exchange(0, pml4, Ordering::SeqCst, Ordering::SeqCst).is_ok() {
                return;
            }
        } else if w.compare_exchange(pml4, 0, Ordering::SeqCst, Ordering::SeqCst).is_ok() {
            return;
        }
    }
}

/// From the timer interrupt (interrupts off): the interrupted thread `tid` of address
/// space `cr3`, its registers saved at `frame` (512 bytes of SSE state, then a Frame).
pub fn sample(cr3: u64, tid: u64, frame: u64) {
    if cr3 == 0 || !WATCH.iter().any(|w| w.load(Ordering::Relaxed) == cr3) {
        return;
    }
    // SAFETY: the interrupt entry saved a whole Frame there.
    let regs = unsafe { &*((frame + 512) as *const crate::user::Frame) };
    let rip = if regs.cs & 3 == 3 { regs.rip & 0xFFFF_FFFF_FFFF } else { 0 };
    let i = NEXT.fetch_add(1, Ordering::Relaxed) % RING;
    SAMPLES[i][0].store(cr3, Ordering::Relaxed);
    SAMPLES[i][1].store(tid << 48 | rip, Ordering::Relaxed);
}

// ---- Recording -------------------------------------------------------------------------------

/// A Windows program `pid` (its first thread has the same id) is starting.
pub fn started(pid: u64, name: &str, pml4: u64) {
    let p = Prof {
        name: String::from(name),
        pml4,
        start: crate::time::rdtsc(),
        calls: BTreeMap::new(),
        main: BTreeMap::new(),
        threads: BTreeMap::new(),
        marks: Vec::new(),
        opens: BTreeMap::new(),
        reported: false,
        want_report: false,
        base: counters(),
    };
    interrupts::without_interrupts(|| PROFS.lock().insert(pid, p));
    watch(pml4, true);
}

/// Something worth a line in the report happened in the calling program.
pub fn mark(what: &str) {
    let pid = crate::user::current_pid();
    let now = crate::time::rdtsc();
    interrupts::without_interrupts(|| {
        if let Some(p) = PROFS.lock().get_mut(&pid) {
            if p.marks.len() < 40 {
                p.marks.push((now, String::from(what)));
            }
        }
    });
}

/// A file open (or attribute look-up) of `name` took `wall` ticks (`found`: it exists).
pub fn file_open(name: &str, wall: u64, found: bool) {
    let pid = crate::user::current_pid();
    interrupts::without_interrupts(|| {
        if let Some(p) = PROFS.lock().get_mut(&pid) {
            if p.opens.len() < 4000 || p.opens.contains_key(name) {
                let key = if found { String::from(name) } else { alloc::format!("{name} (missing)") };
                p.opens.entry(key).or_default().add(wall, 0);
            }
        }
    });
}

/// The key a system call is counted under: its number; a unix call by its DLL and
/// function number.
pub fn key(f: &NtFrame) -> u64 {
    let n = f.regs.rax;
    if n == kuser::UNIX_CALL {
        0xF000_0000_0000_0000 | (f.regs.rcx & 0x0FFF_FFFF_FFFF_0000) | (f.regs.rdx & 0xFFFF)
    } else {
        n
    }
}

/// At the start of a system call: (time stamp counter, this thread's running time).
pub fn enter() -> (u64, u64) {
    (crate::time::rdtsc(), crate::sched::current_run_tsc())
}

/// At its end. May print the start-up report (the first picture, or when asked).
pub fn leave(key: u64, (t0, r0): (u64, u64)) {
    let now = crate::time::rdtsc();
    let run = crate::sched::current_run_tsc();
    let (wall, cpu) = (now.saturating_sub(t0), run.saturating_sub(r0));
    let pid = crate::user::current_pid();
    let tid = crate::sched::current_id();
    let first_picture = key == kuser::GUI_CALLS + 3;
    let report = interrupts::without_interrupts(|| {
        let mut all = PROFS.lock();
        let p = all.get_mut(&pid)?;
        p.calls.entry(key).or_default().add(wall, cpu);
        if tid == pid {
            p.main.entry(key).or_default().add(wall, cpu);
        }
        let t = p.threads.entry(tid).or_insert_with(|| ThreadStat { first_at: t0, first_run: r0, ..ThreadStat::default() });
        t.sys.add(wall, cpu);
        t.last_run = run;
        if first_picture && !p.reported {
            p.reported = true;
            return Some("first picture on screen");
        }
        if p.want_report {
            p.want_report = false;
            return Some("asked for (ntprof)");
        }
        None
    });
    if let Some(why) = report {
        report_for(pid, why);
        if why.starts_with("first") {
            let pml4 = interrupts::without_interrupts(|| PROFS.lock().get(&pid).map(|p| p.pml4)).unwrap_or(0);
            watch(pml4, false);
        }
    }
}

/// The program ended: report if it never showed a picture, then forget it.
pub fn ended(pid: u64) {
    let unreported = interrupts::without_interrupts(|| PROFS.lock().get(&pid).map(|p| (!p.reported, p.pml4)));
    let Some((unreported, pml4)) = unreported else { return };
    watch(pml4, false);
    if unreported {
        report_for(pid, "it ended");
    }
    interrupts::without_interrupts(|| PROFS.lock().remove(&pid));
}

// ---- Reporting -------------------------------------------------------------------------------

fn ms(tsc: u64) -> u64 {
    tsc / crate::time::tsc_per_ms().max(1)
}

fn secs(tsc: u64) -> String {
    let m = ms(tsc);
    alloc::format!("{}.{:02} s", m / 1000, m % 1000 / 10)
}

fn call_name(key: u64, images: &BTreeMap<u64, String>) -> String {
    if key >> 60 == 0xF {
        let handle = key & 0x0FFF_FFFF_FFFF_0000;
        let dll = images.get(&handle).map(|p| String::from(p.rsplit('\\').next().unwrap_or(p))).unwrap_or_else(|| String::from(match handle {
            0 => "ntdll",
            h if h == super::wow64::WOW_NTDLL_HANDLE & !0xFFFF => "32-bit ntdll",
            _ => "?",
        }));
        return alloc::format!("{dll} unix call {}", key & 0xFFFF);
    }
    if (kuser::GUI_CALLS..kuser::GUI_CALLS + 0x100).contains(&key) {
        return crate::user::gui::FUNCS.get((key - kuser::GUI_CALLS) as usize).map_or_else(|| String::from("gui call"), |f| String::from(f.0));
    }
    super::call_name(key)
}

/// The exported name nearest below `off` in the image mapped at `base` (the calling
/// program's address space), as "Name+0x12".
fn nearest_export(base: u64, off: u64) -> Option<String> {
    let r32 = |a: u64| read_u32(a);
    let pe = r32(base + 0x3C)? as u64;
    let magic = crate::user::read_user(base + pe + 24, 2)?;
    let dir = if magic == [0x0B, 0x02] { base + pe + 24 + 112 } else { base + pe + 24 + 96 };
    let exp = r32(dir)? as u64;
    if exp == 0 {
        return None;
    }
    let e = base + exp;
    let n_funcs = r32(e + 20)?.min(20_000) as u64;
    let n_names = r32(e + 24)?.min(20_000) as u64;
    let funcs = crate::user::read_user(base + r32(e + 28)? as u64, n_funcs * 4)?;
    let mut best: Option<(usize, u32)> = None;
    for (i, c) in funcs.chunks_exact(4).enumerate() {
        let rva = u32::from_le_bytes(c.try_into().unwrap());
        if rva != 0 && rva as u64 <= off && best.is_none_or(|(_, b)| rva > b) {
            best = Some((i, rva));
        }
    }
    let (idx, rva) = best?;
    let ords = crate::user::read_user(base + r32(e + 36)? as u64, n_names * 2)?;
    let k = ords.chunks_exact(2).position(|c| u16::from_le_bytes([c[0], c[1]]) as usize == idx)? as u64;
    let name_rva = r32(base + r32(e + 32)? as u64 + k * 4)? as u64;
    let raw = crate::user::read_user(base + name_rva, 64)?;
    let end = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
    Some(alloc::format!("{}+{:#x}", String::from_utf8_lossy(&raw[..end]), off - rva as u64))
}

fn top<'a, K: Clone + Ord>(m: &'a BTreeMap<K, Cost>, by: impl Fn(&Cost) -> u64, n: usize) -> Vec<(K, &'a Cost)> {
    let mut v: Vec<(K, &Cost)> = m.iter().map(|(k, c)| (k.clone(), c)).filter(|(_, c)| by(c) > 0).collect();
    v.sort_by_key(|(_, c)| core::cmp::Reverse(by(c)));
    v.truncate(n);
    v
}

/// Print program `pid`'s start-up report. Run on one of its own threads when possible
/// (code samples are named from the DLLs mapped in its address space).
fn report_for(pid: u64, why: &str) {
    let now = crate::time::rdtsc();
    let mine = crate::user::current_pid() == pid;
    let images: BTreeMap<u64, (u64, String)> = with_nt_of(pid, |p| {
        p.images
            .iter()
            .filter_map(|(b, path)| p.mem.area_of(*b).map(|a| (*b, (a.size, String::from(path.rsplit('\\').next().unwrap_or(path))))))
            .collect()
    })
    .unwrap_or_default();
    let image_paths: BTreeMap<u64, String> = images.iter().map(|(b, (_, n))| (*b, n.clone())).collect();
    let mut out = String::new();
    use core::fmt::Write;
    let c = counters();
    let main_run_now = if mine && crate::sched::current_id() == pid { Some(crate::sched::current_run_tsc()) } else { None };
    let done = interrupts::without_interrupts(|| {
        let all = PROFS.lock();
        let Some(p) = all.get(&pid) else { return None };
        let wall = now.saturating_sub(p.start);
        let _ = writeln!(out, "[startup] {} (pid {pid}): {why} after {}", p.name, secs(wall));
        // The main thread: where its time went.
        if let Some(t) = p.threads.get(&pid) {
            let run = main_run_now.unwrap_or(t.last_run).saturating_sub(t.first_run);
            let sys_work = t.sys.cpu;
            let sys_wait = t.sys.wall - t.sys.cpu;
            let before = t.first_at.saturating_sub(p.start);
            let since_first = now.saturating_sub(t.first_at);
            let queued = since_first.saturating_sub(run + sys_wait);
            let _ = writeln!(
                out,
                "  main thread: set-up before its first call {}, program+Wine code {}, system calls working {}, waiting in system calls {}, waiting for a processor {}",
                secs(before),
                secs(run.saturating_sub(sys_work)),
                secs(sys_work),
                secs(sys_wait),
                secs(queued)
            );
            let _ = write!(out, "  main thread's slowest calls:");
            for (k, c) in top(&p.main, |c| c.wall, 10) {
                let _ = write!(out, " {} {} ms ({}x, waiting {} ms);", call_name(k, &image_paths), ms(c.wall), c.count, ms(c.wall - c.cpu));
            }
            out.push('\n');
        }
        let cpu: u64 = p.threads.values().map(|t| t.last_run.saturating_sub(t.first_run)).sum();
        let sys_cpu: u64 = p.threads.values().map(|t| t.sys.cpu).sum();
        let n_calls: u64 = p.threads.values().map(|t| t.sys.count).sum();
        let _ = writeln!(out, "  all {} threads: processor time {} (system calls {}), {} system calls", p.threads.len(), secs(cpu), secs(sys_cpu), n_calls);
        let _ = write!(out, "  busiest calls (processor time, all threads):");
        for (k, c) in top(&p.calls, |c| c.cpu, 10) {
            let _ = write!(out, " {} {} ms ({}x);", call_name(k, &image_paths), ms(c.cpu), c.count);
        }
        out.push('\n');
        let _ = writeln!(
            out,
            "  NT table lock: {} uses, {} waited ({} ms); swap-ins {} ({} ms)",
            c[0] - p.base[0],
            c[1] - p.base[1],
            ms(c[2] - p.base[2]),
            c[3] - p.base[3],
            ms(c[4] - p.base[4])
        );
        if !p.opens.is_empty() {
            let n: u64 = p.opens.values().map(|c| c.count).sum();
            let t: u64 = p.opens.values().map(|c| c.wall).sum();
            let missing: u64 = p.opens.iter().filter(|(k, _)| k.ends_with("(missing)")).map(|(_, c)| c.count).sum();
            let _ = write!(out, "  file opens: {n} ({} different, {missing} not found) {} ms; slowest:", p.opens.len(), ms(t));
            for (k, c) in top(&p.opens, |c| c.wall, 8) {
                let _ = write!(out, " {k} {} ms ({}x);", ms(c.wall), c.count);
            }
            let _ = write!(out, "\n  most opened:");
            for (k, c) in top(&p.opens, |c| c.count, 8) {
                let _ = write!(out, " {k} {}x;", c.count);
            }
            out.push('\n');
        }
        if !p.marks.is_empty() {
            let _ = write!(out, "  steps:");
            for (t, m) in &p.marks {
                let _ = write!(out, " {} {m};", secs(t.saturating_sub(p.start)));
            }
            out.push('\n');
        }
        Some(p.pml4)
    });
    let Some(pml4) = done else { return };
    // Code samples: by DLL, then the busiest places.
    let mut by_mod: BTreeMap<String, u64> = BTreeMap::new();
    let mut by_place: BTreeMap<(u64, u64), u64> = BTreeMap::new();
    let (mut total, mut kernel, mut main_total) = (0u64, 0u64, 0u64);
    let mut by_mod_main: BTreeMap<String, u64> = BTreeMap::new();
    let filled = NEXT.load(Ordering::Relaxed).min(RING);
    for s in SAMPLES.iter().take(filled) {
        if s[0].load(Ordering::Relaxed) != pml4 {
            continue;
        }
        let v = s[1].load(Ordering::Relaxed);
        let (tid, rip) = (v >> 48, v & 0xFFFF_FFFF_FFFF);
        total += 1;
        if tid == pid & 0xFFFF {
            main_total += 1;
        }
        if rip == 0 {
            kernel += 1;
            continue;
        }
        let m = images.range(..=rip).next_back().filter(|(b, (sz, _))| rip < *b + *sz);
        let name = m.map_or_else(|| String::from("(other code)"), |(_, (_, n))| n.clone());
        if tid == pid & 0xFFFF {
            *by_mod_main.entry(name.clone()).or_default() += 1;
        }
        *by_mod.entry(name).or_default() += 1;
        if let Some((b, _)) = m {
            *by_place.entry((*b, (rip - b) & !0x3F)).or_default() += 1;
        }
    }
    if total > 0 {
        let tick = 1000 / crate::apic::TIMER_HZ;
        let _ = write!(out, "  code samples ({} = {} ms each; {} in the kernel):", total, tick, kernel);
        let mut v: Vec<_> = by_mod.into_iter().collect();
        v.sort_by_key(|(_, n)| core::cmp::Reverse(*n));
        for (m, n) in v.iter().take(10) {
            let _ = write!(out, " {m} {}%;", n * 100 / total);
        }
        out.push('\n');
        if main_total > 0 {
            let _ = write!(out, "  main thread samples ({main_total}):");
            let mut v: Vec<_> = by_mod_main.into_iter().collect();
            v.sort_by_key(|(_, n)| core::cmp::Reverse(*n));
            for (m, n) in v.iter().take(8) {
                let _ = write!(out, " {m} {}%;", n * 100 / main_total);
            }
            out.push('\n');
        }
        let mut places: Vec<_> = by_place.into_iter().collect();
        places.sort_by_key(|(_, n)| core::cmp::Reverse(*n));
        let _ = writeln!(out, "  busiest code:");
        for ((b, off), n) in places.iter().take(12) {
            let name = images.get(b).map_or("?", |(_, n)| n.as_str());
            let sym = if mine { nearest_export(*b, *off).map(|s| alloc::format!(" ({s})")).unwrap_or_default() } else { String::new() };
            let _ = writeln!(out, "    {:>3}% {name}+{off:#x}{sym}", n * 100 / total);
        }
    }
    crate::print!("{out}");
}

/// `ntprof`: a short line for every Windows program measured; `ntprof PID`: that
/// program prints its full report at its next system call.
pub fn command(arg: Option<&str>) {
    if arg == Some("lock") {
        return crate::println!("{}", holders(12));
    }
    if let Some(rest) = arg.and_then(|a| a.strip_prefix("sample ")) {
        let mut w = rest.split_whitespace();
        let name = w.next().unwrap_or("VizCompositor");
        let secs = w.next().and_then(|s| s.parse::<u64>().ok()).unwrap_or(10).clamp(1, 60);
        return sample_threads(name, secs);
    }
    if let Some(pid) = arg.and_then(|a| a.parse::<u64>().ok()) {
        let found = interrupts::without_interrupts(|| PROFS.lock().get_mut(&pid).map(|p| p.want_report = true).is_some());
        crate::println!("{}", if found { "ntprof: it reports at its next system call" } else { "ntprof: no such Windows program" });
        return;
    }
    let now = crate::time::rdtsc();
    let lines: Vec<String> = interrupts::without_interrupts(|| {
        PROFS
            .lock()
            .iter()
            .map(|(pid, p)| {
                let n: u64 = p.threads.values().map(|t| t.sys.count).sum();
                let cpu: u64 = p.threads.values().map(|t| t.last_run.saturating_sub(t.first_run)).sum();
                alloc::format!("  {pid:>5} {:<24} running {}, processor {}, {} threads, {n} system calls", p.name, secs(now - p.start), secs(cpu), p.threads.len())
            })
            .collect()
    });
    if lines.is_empty() {
        crate::println!("ntprof: no Windows programs running");
    }
    for l in lines {
        crate::println!("{l}");
    }
    crate::println!("  (`ntprof PID` for one program's full report)");
}

/// `ntprof sample NAME [SECONDS]`: where the Windows threads whose name contains NAME
/// (e.g. VizCompositor, CrRendererMain, Media) run their code for a while, sampled at
/// every timer tick. Places are DLL + offset in 256-byte steps; Chromium's offsets can be
/// named later from CEF's symbol files.
fn sample_threads(name: &str, secs: u64) {
    let (list, _, _) = crate::sched::threads();
    let picked: Vec<(u64, u64, &str)> = list.iter().filter(|t| t.cr3 != 0 && t.title.contains(name)).map(|t| (t.id & 0xFFFF, t.cr3, t.title)).collect();
    if picked.is_empty() {
        return crate::println!("ntprof sample: no Windows thread named like {name}");
    }
    let mut spaces: Vec<u64> = picked.iter().map(|p| p.1).collect();
    spaces.sort_unstable();
    spaces.dedup();
    // Watch those address spaces for now, unless they already are.
    let added: Vec<u64> = spaces.iter().copied().filter(|c| !WATCH.iter().any(|w| w.load(Ordering::Relaxed) == *c)).collect();
    for c in &added {
        watch(*c, true);
    }
    let first = NEXT.load(Ordering::Relaxed);
    crate::println!("ntprof sample: {} threads named like {name}, {secs} s...", picked.len());
    crate::sched::sleep_ms(secs * 1000);
    let last = NEXT.load(Ordering::Relaxed);
    for c in &added {
        watch(*c, false);
    }
    // DLLs of each address space, by the program that owns it.
    let pids: Vec<(u64, u64)> = interrupts::without_interrupts(|| PROFS.lock().iter().filter(|(_, p)| spaces.contains(&p.pml4)).map(|(pid, p)| (p.pml4, *pid)).collect());
    let mut images: BTreeMap<u64, (u64, String)> = BTreeMap::new();
    for (_, pid) in &pids {
        if let Some(m) = with_nt_of(*pid, |p| {
            p.images
                .iter()
                .filter_map(|(b, path)| p.mem.area_of(*b).map(|a| (*b, (a.size, String::from(path.rsplit('\\').next().unwrap_or(path))))))
                .collect::<Vec<_>>()
        }) {
            images.extend(m);
        }
    }
    let (mut total, mut kernel) = (0u64, 0u64);
    let mut by_thread: BTreeMap<u64, u64> = BTreeMap::new();
    let mut by_mod: BTreeMap<String, u64> = BTreeMap::new();
    let mut by_place: BTreeMap<(u64, u64), u64> = BTreeMap::new();
    let n = last.saturating_sub(first).min(RING);
    for i in last - n..last {
        let s = &SAMPLES[i % RING];
        let (cr3, v) = (s[0].load(Ordering::Relaxed), s[1].load(Ordering::Relaxed));
        let (tid, rip) = (v >> 48, v & 0xFFFF_FFFF_FFFF);
        if !picked.iter().any(|p| p.0 == tid && p.1 == cr3) {
            continue;
        }
        total += 1;
        *by_thread.entry(tid).or_default() += 1;
        if rip == 0 {
            kernel += 1;
            continue;
        }
        let m = images.range(..=rip).next_back().filter(|(b, (sz, _))| rip < *b + *sz);
        *by_mod.entry(m.map_or_else(|| String::from("(other code)"), |(_, (_, n))| n.clone())).or_default() += 1;
        if let Some((b, _)) = m {
            *by_place.entry((*b, (rip - b) & !0xFF)).or_default() += 1;
        }
    }
    use core::fmt::Write;
    let mut out = String::new();
    let tick = 1000 / crate::apic::TIMER_HZ;
    let _ = writeln!(out, "[sample] {name}: {total} samples in {secs} s ({tick} ms each, {} ms of processor a second); {}% in the kernel", total * tick / secs, if total > 0 { kernel * 100 / total } else { 0 });
    for (tid, c) in &by_thread {
        let t = picked.iter().find(|p| p.0 == *tid).map_or("?", |p| p.2);
        let _ = writeln!(out, "[sample]   thread {tid} {t}: {c}");
    }
    if total > 0 {
        let mut v: Vec<_> = by_mod.into_iter().collect();
        v.sort_by_key(|(_, n)| core::cmp::Reverse(*n));
        let _ = write!(out, "[sample]   by DLL:");
        for (m, n) in v.iter().take(10) {
            let _ = write!(out, " {m} {}%;", n * 100 / total);
        }
        out.push('\n');
        let mut places: Vec<_> = by_place.into_iter().collect();
        places.sort_by_key(|(_, n)| core::cmp::Reverse(*n));
        for ((b, off), c) in places.iter().take(25) {
            let name = images.get(b).map_or("?", |(_, n)| n.as_str());
            let _ = writeln!(out, "[sample]   {:>3}.{}% {name}+{off:#x}", c * 100 / total, c * 1000 / total % 10);
        }
    }
    crate::print!("{out}");
    crate::serial_log!("{}", out.trim_end());
}
