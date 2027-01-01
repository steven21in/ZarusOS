//! Activity Monitor's tabs: Apps (the open apps, `draw_activity` in desktop.rs),
//! Processes (each Windows program plus Zarus OS itself, with CPU, CPU time and
//! memory) and Threads (every thread, live, with End for the threads of programs).

use super::*;
use alloc::collections::BTreeMap;

/// The tab on show: 0 Apps, 1 Processes, 2 Threads, 3 Power.
pub(super) static TAB: AtomicU8 = AtomicU8::new(0);

pub(super) fn tab() -> u8 {
    TAB.load(Ordering::Relaxed)
}

pub(super) fn set_tab(t: u8) {
    TAB.store(t.min(3), Ordering::Relaxed);
    scrolllist::reset(scrolllist::ACTIVITY);
}

/// How the Processes (0) and Threads (1) lists are sorted: 0 = the usual order
/// (busiest first), else column + 1, with ASCENDING set for A to Z / smallest first.
static SORT: [AtomicU8; 2] = [AtomicU8::new(0), AtomicU8::new(0)];
const ASCENDING: u8 = 0x80;

/// Columns sorted A to Z on the first tap (the rest: biggest first).
fn text_column(threads_tab: bool, k: u8) -> bool {
    if threads_tab { k <= 1 } else { k == 0 }
}

/// A tap on column `k`'s header: sort by it, or turn the order round if it already is.
pub(super) fn sort_by(k: u8) {
    let threads_tab = tab() == 2;
    let s = &SORT[threads_tab as usize];
    let now = s.load(Ordering::Relaxed);
    let next = if now != 0 && (now & !ASCENDING) == k + 1 {
        now ^ ASCENDING
    } else {
        (k + 1) | if text_column(threads_tab, k) { ASCENDING } else { 0 }
    };
    s.store(next, Ordering::Relaxed);
    crate::println!("[activity] sort tab {} by column {} {}", tab(), k, if next & ASCENDING != 0 { "ascending" } else { "descending" });
    scrolllist::reset(scrolllist::ACTIVITY);
}

/// CPU use between two looks, in tenths of a percent of all processors.
struct Sample {
    now: u64,
    idle: u64,
    run: BTreeMap<u64, u64>,
    pct: BTreeMap<u64, u32>,
    total: u32,
}
static PREV: Mutex<Option<Sample>> = Mutex::new(None);

struct Look {
    threads: Vec<crate::sched::ThreadInfo>,
    /// Tenths of a percent of the whole machine, by thread id.
    pct: BTreeMap<u64, u32>,
    /// Tenths of a percent busy, all processors.
    total: u32,
}

fn look() -> Look {
    let (threads, now, idle) = crate::sched::threads();
    let cpus = crate::smp::online().max(1) as u64;
    let mut prev = PREV.lock();
    if let Some(p) = prev.as_ref() {
        // A redraw right after a tap: too short a gap to measure, keep the last figures.
        if now.saturating_sub(p.now) < time::tsc_per_ms() * 300 {
            return Look { threads, pct: p.pct.clone(), total: p.total };
        }
    }
    let mut pct = BTreeMap::new();
    let mut total = 0;
    if let Some(p) = prev.as_ref() {
        let span = now.saturating_sub(p.now).max(1) * cpus;
        for t in &threads {
            let before = p.run.get(&t.id).copied().unwrap_or(0);
            pct.insert(t.id, (t.run_tsc.saturating_sub(before) * 1000 / span).min(1000) as u32);
        }
        let idle_d = idle.saturating_sub(p.idle);
        total = 1000u32.saturating_sub((idle_d * 1000 / span).min(1000) as u32);
    }
    *prev = Some(Sample { now, idle, run: threads.iter().map(|t| (t.id, t.run_tsc)).collect(), pct: pct.clone(), total });
    Look { threads, pct, total }
}

fn pct_text(tenths: u32) -> String {
    if tenths >= 100 { format!("{}%", tenths / 10) } else { format!("{}.{}%", tenths / 10, tenths % 10) }
}

fn time_text(tsc: u64) -> String {
    let ms = tsc / time::tsc_per_ms().max(1);
    if ms >= 60_000 {
        format!("{} min {} s", ms / 60_000, ms / 1000 % 60)
    } else {
        format!("{}.{} s", ms / 1000, ms / 100 % 10)
    }
}

fn mem_text(bytes: u64) -> String {
    if bytes >= 10 << 20 {
        format!("{} MiB", bytes >> 20)
    } else if bytes >= 1 << 20 {
        format!("{}.{} MiB", bytes >> 20, (bytes & 0xF_FFFF) * 10 >> 20)
    } else {
        format!("{} KiB", bytes >> 10)
    }
}

/// A friendly name for a system thread: its own name, or what the file that started
/// it does (short jobs carry the file name until they finish).
fn thread_name(name: &str) -> String {
    let file = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let Some(stem) = file.strip_suffix(".rs") else { return String::from(name) };
    let what = match stem {
        "desktop" => "Desktop",
        "ui" => "Input",
        "logapp" => "System Log",
        "wifi" => "Wi-Fi",
        "bluetooth" => "Bluetooth",
        "clipui" | "clipboard" => "Clipboard",
        "explorer" | "files" => "Files",
        "settings" => "Settings",
        "power" => "Power",
        "ish" => "Sensors",
        "accounts" => "Accounts",
        "bootanim" => "Start-up picture",
        "floating" => "Windows",
        "mod" | "threads" => "Program start",
        "fs" => "Terminal",
        "touch" => "Touch",
        "net" => "Network",
        "xhci" => "USB",
        other => other,
    };
    format!("{what} task")
}

/// Cut `t` so it fits in `w` pixels.
fn fit(t: &str, w: usize, size: RasterHeight) -> String {
    let mut s = String::from(t);
    while s.len() > 1 && framebuffer::text_width(&s, size, false) > w {
        s.pop();
    }
    s
}

/// The Apps | Processes | Threads switch at the top. Returns the y below it.
pub(super) fn draw_tabs(d: &mut Desk, y: usize, bgc: Color) -> usize {
    let a = d.win;
    let small = d.small;
    let names = ["Apps", "Processes", "Threads", "Power"];
    let sw = (d.bar * 4).max(names.iter().map(|n| framebuffer::text_width(n, small, true)).max().unwrap_or(0) + d.bar);
    // Four tabs must fit a narrow window too.
    let sw = sw.min(a.w.saturating_sub(d.bar + 8) / names.len());
    let h = small.val() + d.bar / 2;
    let w = sw * names.len() + 8;
    let x = a.x + a.w.saturating_sub(w) / 2;
    aa_round(x, y, w, h, h / 3, IOS_FILL, bgc);
    let on = tab() as usize;
    for (k, n) in names.iter().enumerate() {
        let sx = x + 4 + k * sw;
        if k == on {
            aa_round(sx, y + 3, sw, h - 6, (h - 6) / 3, Color(0x63, 0x66, 0x70), IOS_FILL);
        }
        let bg = if k == on { Color(0x63, 0x66, 0x70) } else { IOS_FILL };
        let tw = framebuffer::text_width(n, small, true);
        framebuffer::with_console(|c| c.draw_text_sized(sx + (sw - tw) / 2, y + (h - small.val()) / 2, n, colors::TEXT, bg, small, true));
        d.app_hits.push((Rect { x: sx, y, w: sw, h }, Target::ActTab(k as u8)));
    }
    y + h + d.bar / 2
}

/// One row of the list.
struct Row {
    cols: Vec<String>,
    /// Per column: the number to sort by, or None to sort by the text.
    nums: Vec<Option<u64>>,
    /// Tenths of a percent, for the bar under the CPU figure.
    pct: u32,
    end: Option<Target>,
    dim: bool,
}

/// The Processes or Threads tab, from `y` down.
pub(super) fn draw_list(d: &mut Desk, mut y: usize, bgc: Color) {
    let (big, small) = (d.big, d.small);
    let a = d.win;
    let cw = a.w.saturating_sub(2 * d.bar).min(d.bar * 30);
    let x0 = a.x + (a.w - cw) / 2;
    let pad = d.bar / 2;
    let bottom = a.y + a.h;
    let l = look();
    let procs = crate::user::processes();
    let owner: BTreeMap<u64, usize> = procs.iter().enumerate().flat_map(|(k, p)| p.threads.iter().map(move |t| (*t, k))).collect();

    // Summary line.
    let (managed, used) = x86_64::instructions::interrupts::without_interrupts(|| {
        let f = crate::memory::frames::FRAMES.lock();
        (f.managed, f.allocated)
    });
    let used = crate::memory::heap::in_use(used);
    let summary = format!(
        "{} CPUs    CPU {}    Memory {} of {} MiB    {} threads    Updates every second",
        crate::smp::online(),
        pct_text(l.total),
        used >> 20,
        managed >> 20,
        l.threads.len()
    );
    let summary = fit(&summary, cw - pad, small);
    framebuffer::with_console(|c| c.draw_text_sized(x0 + pad, y, &summary, colors::DIM, bgc, small, false));
    y += small.val() + d.bar / 2;

    // Columns: (header, left edge as a share of the width in 1/100).
    let threads_tab = tab() == 2;
    let heads: &[(&str, usize)] = if threads_tab {
        &[("Thread", 0), ("Process", 30), ("CPU", 52), ("CPU time", 64), ("State", 77)]
    } else {
        &[("Program", 0), ("PID", 30), ("Threads", 40), ("CPU", 52), ("CPU time", 64), ("Memory", 77)]
    };
    let col_x = |k: usize| x0 + pad + (cw - pad) * heads[k].1 / 100;
    let sort = SORT[threads_tab as usize].load(Ordering::Relaxed);
    let head_h = small.val() + d.bar / 3;
    for k in 0..heads.len() {
        let on = sort != 0 && (sort & !ASCENDING) as usize == k + 1;
        let fg = if on { colors::TEXT } else { colors::DIM };
        framebuffer::with_console(|c| c.draw_text_sized(col_x(k), y, heads[k].0, fg, bgc, small, true));
        if on {
            // A small triangle after the name: up for A to Z / smallest first.
            let tw = framebuffer::text_width(heads[k].0, small, true);
            let s = (small.val() / 3).max(4);
            let (tx, ty) = (col_x(k) + tw + s, y + (small.val() - s) / 2);
            framebuffer::with_console(|c| {
                for r in 0..s {
                    let half = if sort & ASCENDING != 0 { r } else { s - 1 - r };
                    c.fill_rect(tx + s - half - 1, ty + r, 2 * half + 2, 1, colors::TEXT);
                }
            });
        }
        let right = if k + 1 < heads.len() { col_x(k + 1) } else { x0 + cw - pad };
        let left = if k == 0 { x0 } else { col_x(k) };
        d.app_hits.push((Rect { x: left, y: y.saturating_sub(d.bar / 4), w: right - left, h: head_h + d.bar / 4 }, Target::ActSort(k as u8)));
    }
    // The End pills' column (as drawn for each row below).
    {
        let bw = framebuffer::text_width("End", small, true) + d.bar;
        let hw = framebuffer::text_width("Action", small, true);
        let hx = (x0 + cw - pad).saturating_sub(bw.max(hw)) + bw.saturating_sub(hw) / 2;
        framebuffer::with_console(|c| c.draw_text_sized(hx, y, "Action", colors::DIM, bgc, small, true));
    }
    y += small.val() + d.bar / 3;

    // The rows.
    let mut rows: Vec<(u32, Row)> = Vec::new();
    if threads_tab {
        for t in &l.threads {
            let p = l.pct.get(&t.id).copied().unwrap_or(0);
            let (name, process, end) = match owner.get(&t.id) {
                Some(&k) => {
                    let pr = &procs[k];
                    let n = if pr.threads.first() == Some(&t.id) {
                        format!("{} main", pr.name)
                    } else {
                        let i = pr.threads.iter().position(|x| *x == t.id).unwrap_or(0);
                        format!("{} thread {}", pr.name, i + 1)
                    };
                    (n, format!("{} (pid {})", pr.name, pr.pid), Some(Target::EndTid(t.id)))
                }
                None => (thread_name(t.name), String::from("System"), None),
            };
            let state = match t.state {
                1 => "Running",
                0 => "Ready",
                _ => "Sleeping",
            };
            // Program threads first (they can be ended), then the busiest; running
            // ones before the rest when equal.
            let dim = end.is_none();
            let key = if dim { 0 } else { 1 << 30 } + p * 4 + if t.state == 1 { 2 } else if t.state == 0 { 1 } else { 0 };
            let nums = alloc::vec![None, None, Some(p as u64), Some(t.run_tsc), Some(match t.state { 1 => 2, 0 => 1, _ => 0 })];
            rows.push((key, Row { cols: alloc::vec![name, process, pct_text(p), time_text(t.run_tsc), String::from(state)], nums, pct: p, end, dim }));
        }
    } else {
        // Zarus OS itself: every thread that isn't a program's, and the memory that
        // programs don't use.
        let prog_mem: u64 = procs.iter().map(|p| p.mem).sum();
        let sys: Vec<&crate::sched::ThreadInfo> = l.threads.iter().filter(|t| !owner.contains_key(&t.id)).collect();
        let sys_pct: u32 = sys.iter().map(|t| l.pct.get(&t.id).copied().unwrap_or(0)).sum();
        let sys_time: u64 = sys.iter().map(|t| t.run_tsc).sum();
        let sys_row = Row {
            cols: alloc::vec![
                String::from("Zarus OS (system)"),
                String::from("-"),
                format!("{}", sys.len()),
                pct_text(sys_pct),
                time_text(sys_time),
                mem_text(used.saturating_sub(prog_mem)),
            ],
            nums: alloc::vec![None, Some(0), Some(sys.len() as u64), Some(sys_pct as u64), Some(sys_time), Some(used.saturating_sub(prog_mem) as u64)],
            pct: sys_pct,
            end: None,
            dim: true,
        };
        rows.push((u32::MAX, sys_row));
        for p in &procs {
            let ts: Vec<&crate::sched::ThreadInfo> = l.threads.iter().filter(|t| p.threads.contains(&t.id)).collect();
            let pc: u32 = ts.iter().map(|t| l.pct.get(&t.id).copied().unwrap_or(0)).sum();
            let tm: u64 = ts.iter().map(|t| t.run_tsc).sum();
            rows.push((
                pc,
                Row {
                    cols: alloc::vec![
                        p.name.clone(),
                        format!("{}", p.pid),
                        format!("{}", p.threads.len()),
                        pct_text(pc),
                        time_text(tm),
                        mem_text(p.mem)
                    ],
                    nums: alloc::vec![None, Some(p.pid as u64), Some(p.threads.len() as u64), Some(pc as u64), Some(tm), Some(p.mem as u64)],
                    pct: pc,
                    end: Some(Target::EndPid(p.pid)),
                    dim: false,
                },
            ));
        }
    }
    rows.sort_by(|a, b| b.0.cmp(&a.0));
    // A column chosen by a tap on its header (ties keep the usual order, so rows
    // don't shuffle as the figures update).
    if sort != 0 {
        let k = ((sort & !ASCENDING) - 1) as usize;
        let up = sort & ASCENDING != 0;
        rows.sort_by(|a, b| {
            let (ra, rb) = (&a.1, &b.1);
            let o = match (ra.nums.get(k).copied().flatten(), rb.nums.get(k).copied().flatten()) {
                (Some(x), Some(y)) => x.cmp(&y),
                _ => {
                    let ta = ra.cols.get(k).map(|t| t.to_ascii_lowercase()).unwrap_or_default();
                    let tb = rb.cols.get(k).map(|t| t.to_ascii_lowercase()).unwrap_or_default();
                    ta.cmp(&tb)
                }
            };
            if up { o } else { o.reverse() }
        });
    }

    // As many rows as fit; the list scrolls like every list (drag, flick, the thin
    // bar just right of it, the wheel).
    let rh = d.bar.max(big.val() + 12);
    let foot = small.val() + d.bar;
    let room = bottom.saturating_sub(y + foot + pad);
    let extra = scrolllist::bar_w(d) + d.bar / 2;
    let sh = scrolllist::layout(d, scrolllist::ACTIVITY, x0, y, cw + extra, room, rows.len(), rh, 1, bgc);
    let shown = &rows[sh.first.min(rows.len())..rows.len().min(sh.first + sh.count)];
    // Rows move by pixels: the first one starts a little above the list's top.
    let list_top = y;
    let list_h = sh.h;
    let y = y - sh.frac;
    if !shown.is_empty() {
        aa_round(x0, y, cw, rh * shown.len(), d.bar / 3, CELL_BG, bgc);
    }
    let cpu_col = heads.iter().position(|h| h.0 == "CPU").unwrap_or(0);
    for (k, (_, r)) in shown.iter().enumerate() {
        let ry = y + k * rh;
        if k > 0 {
            framebuffer::with_console(|c| c.fill_rect(x0 + pad, ry, cw - pad, 1, Color(0x33, 0x37, 0x42)));
        }
        // The End pill (or "System") on the right.
        let tw = framebuffer::text_width("End", small, true);
        let (bw, bh) = (tw + d.bar, rh * 3 / 5);
        let (bx, by) = (x0 + cw - pad - bw, ry + (rh - bh) / 2);
        match r.end {
            Some(t) => {
                aa_round(bx, by, bw, bh, bh / 2, IOS_RED, CELL_BG);
                framebuffer::with_console(|c| c.draw_text_sized(bx + (bw - tw) / 2, by + (bh - small.val()) / 2, "End", colors::TEXT, IOS_RED, small, true));
                d.app_hits.push((Rect { x: bx - pad, y: ry, w: bw + 2 * pad, h: rh }, t));
            }
            None => {
                let sw = framebuffer::text_width("System", small, false);
                framebuffer::with_console(|c| c.draw_text_sized(bx + bw.saturating_sub(sw) / 2, ry + (rh - small.val()) / 2, "System", colors::DIM, CELL_BG, small, false));
            }
        }
        for (c, text) in r.cols.iter().enumerate() {
            let x = col_x(c);
            let right = if c + 1 < heads.len() { col_x(c + 1) } else { bx };
            let size = if c == 0 { big } else { small };
            let t = fit(text, right.saturating_sub(x + pad / 2), size);
            let fg = if c == 0 && !r.dim { colors::TEXT } else if c == 0 { Color(0xD8, 0xDA, 0xE0) } else { colors::DIM };
            if c == cpu_col {
                // The figure with a small bar under it.
                let ty = ry + rh / 2 - small.val() + 2;
                framebuffer::with_console(|con| con.draw_text_sized(x, ty, &t, colors::TEXT, CELL_BG, small, false));
                let bw = (right - x).saturating_sub(pad) * 3 / 4;
                let bh = (rh / 12).max(3);
                let by = ry + rh / 2 + rh / 8;
                aa_round(x, by, bw, bh, bh / 2, IOS_FILL, CELL_BG);
                let fw = (bw * (r.pct as usize).min(1000) / 1000).max(bh);
                aa_round(x, by, fw, bh, bh / 2, if r.pct > 800 { IOS_RED } else { IOS_GREEN }, IOS_FILL);
            } else {
                framebuffer::with_console(|con| con.draw_text_sized(x, ry + (rh - size.val()) / 2, &t, fg, CELL_BG, size, false));
            }
        }
    }

    scrolllist::end(d);
    // Footer: what End does, under the list.
    let fy = list_top + list_h.min(shown.len() * rh) + pad;
    let note = if threads_tab {
        "End stops one thread of a Windows program. System parts of Zarus OS can't be ended."
    } else {
        "End stops the whole program. System parts of Zarus OS can't be ended."
    };
    let nx = x0 + pad;
    {
        let note = fit(note, cw - pad, small);
        framebuffer::with_console(|c| c.draw_text_sized(nx, fy, &note, colors::DIM, bgc, small, false));
    }
}

fn watts(mw: u32) -> String {
    format!("{}.{} W", mw / 1000, mw % 1000 / 100)
}

/// Energy as a person reads it: J below 1 kJ, else Wh.
fn energy_text(mj: u64) -> String {
    if mj < 1_000_000 {
        format!("{} J", mj / 1000)
    } else {
        format!("{}.{} Wh", mj / 3_600_000, mj % 3_600_000 / 360_000)
    }
}

fn mix(a: Color, b: Color, k: u32) -> Color {
    let m = |x: u8, y: u8| ((x as u32 * k + y as u32 * (256 - k)) >> 8) as u8;
    Color(m(a.0, b.0), m(a.1, b.1), m(a.2, b.2))
}

/// The Power tab: watts over the last two minutes (like Task Manager's
/// Performance graphs), now/average/peak, battery, deep idle, and what used the
/// most energy since start-up.
pub(super) fn draw_power(d: &mut Desk, mut y: usize, bgc: Color) {
    let (big, small) = (d.big, d.small);
    let a = d.win;
    let cw = a.w.saturating_sub(2 * d.bar).min(d.bar * 30);
    let x0 = a.x + (a.w - cw) / 2;
    let pad = d.bar / 2;
    let bottom = a.y + a.h;
    let txt = |x: usize, y: usize, t: &str, fg: Color, bg: Color, size: RasterHeight, bold: bool| {
        framebuffer::with_console(|c| c.draw_text_sized(x, y, t, fg, bg, size, bold));
    };
    if !crate::power::meter_present() {
        txt(x0 + pad, y, "This processor has no power meter.", colors::DIM, bgc, small, false);
        return;
    }
    let h = crate::power::HISTORY.lock();
    let r: Vec<crate::power::Reading> = h.readings.iter().copied().collect();
    let now = r.last().map_or(0, |x| x.mw);
    let avg = if r.is_empty() { 0 } else { (r.iter().map(|x| x.mw as u64).sum::<u64>() / r.len() as u64) as u32 };
    let (peak, peak_who) = (h.peak_mw, h.peak_who.clone());
    let (total_mj, total_ms) = (h.total_mj, h.total_ms);
    // Group Zarus OS's threads by what they do.
    let mut by: BTreeMap<String, u64> = BTreeMap::new();
    for (who, mj) in &h.by_who {
        let name = if who.is_empty() {
            String::from("Idle (nothing running)")
        } else if who.ends_with(".rs") || who.contains(".rs:") {
            thread_name(who)
        } else {
            who.clone()
        };
        *by.entry(name).or_default() += mj;
    }
    drop(h);

    // Figures across the top.
    let batt = crate::battery::state();
    let figs: [(&str, String, Color); 4] = [
        ("NOW", watts(now), IOS_GREEN),
        ("AVERAGE", watts(avg), colors::TEXT),
        ("PEAK", watts(peak), colors::TEXT),
        ("BATTERY", batt.as_ref().map_or(String::from("-"), |b| format!("{}%", b.percent)), colors::TEXT),
    ];
    let fw = (cw - pad) / 4;
    for (k, (label, v, fg)) in figs.iter().enumerate() {
        let x = x0 + pad + k * fw;
        txt(x, y, label, colors::DIM, bgc, small, false);
        txt(x, y + small.val() + 2, v, *fg, bgc, big, true);
    }
    y += small.val() + big.val() + d.bar / 2;

    // The graph.
    let gh = (bottom.saturating_sub(y) / 4).clamp(d.bar * 3, d.bar * 5);
    aa_round(x0, y, cw, gh, d.bar / 3, CELL_BG, bgc);
    let lw = framebuffer::text_width("10 W", small, false) + pad;
    let (gx, gy, gw, gh2) = (x0 + lw, y + pad / 2, cw - lw - pad, gh - pad - small.val());
    let top_mw = ((r.iter().map(|x| x.mw).max().unwrap_or(0).max(peak.min(30_000)).max(2000) + 1999) / 2000 * 2000) as usize;
    for k in 0..=4usize {
        let ly = gy + gh2 - gh2 * k / 4;
        framebuffer::with_console(|c| c.fill_rect(gx, ly, gw, 1, Color(0x33, 0x37, 0x42)));
        let roomy = gh2 >= small.val() * 6;
        if k > 0 && (roomy || k % 2 == 0) {
            let l = format!("{} W", top_mw * k / 4 / 1000);
            txt(x0 + pad / 2, ly.saturating_sub(small.val() / 2), &l, colors::DIM, CELL_BG, small, false);
        }
    }
    let n = crate::power::HISTORY_SECS;
    let fill = mix(IOS_GREEN, CELL_BG, 70);
    let lt = (d.bar / 16).max(2);
    let val_at = |px: usize| -> Option<usize> {
        // Newest on the right; older readings scroll left.
        let pos = px as f32 * (n - 1) as f32 / (gw - 1).max(1) as f32;
        let i0 = pos as usize;
        let back = n - 1 - i0;
        if back >= r.len() {
            return None;
        }
        let at = |back: usize| r[r.len() - 1 - back].mw as f32;
        let v0 = at(back);
        let v1 = if back > 0 { at(back - 1) } else { v0 };
        let v = v0 + (v1 - v0) * (pos - i0 as f32);
        Some(gh2 - ((v as usize).min(top_mw) * gh2 / top_mw))
    };
    let mut prev: Option<usize> = None;
    for px in 0..gw {
        let Some(yy) = val_at(px) else { prev = None; continue };
        let x = gx + px;
        framebuffer::with_console(|c| c.fill_rect(x, gy + yy, 1, gh2 - yy, fill));
        let (lo, hi) = match prev { Some(p) => (p.min(yy), p.max(yy)), None => (yy, yy) };
        let top = (gy + lo).saturating_sub(lt / 2);
        framebuffer::with_console(|c| c.fill_rect(x, top, 1, hi - lo + lt, IOS_GREEN));
        prev = Some(yy);
    }
    if avg > 0 {
        let ay = gy + gh2 - (avg as usize).min(top_mw) * gh2 / top_mw;
        let mut x = gx;
        while x < gx + gw {
            framebuffer::with_console(|c| c.fill_rect(x, ay, (gw + gx - x).min(8), 1, colors::DIM));
            x += 14;
        }
    }
    let ly = gy + gh2 + 2;
    txt(gx, ly, "2 min ago", colors::DIM, CELL_BG, small, false);
    let nw = framebuffer::text_width("now", small, false);
    txt(gx + gw - nw, ly, "now", colors::DIM, CELL_BG, small, false);
    y += gh + d.bar / 2;

    // Deep idle bar.
    let last = r.last().copied().unwrap_or_default();
    let bh = (d.bar / 4).max(6);
    aa_round(x0, y, cw, bh, bh / 2, IOS_FILL, bgc);
    let dw = cw * last.deep as usize / 100;
    let lw2 = cw * last.light as usize / 100;
    if dw + lw2 > 0 {
        aa_round(x0, y, (dw + lw2).max(bh), bh, bh / 2, mix(accent(), IOS_FILL, 110), IOS_FILL);
    }
    if dw > 0 {
        aa_round(x0, y, dw.max(bh), bh, bh / 2, accent(), IOS_FILL);
    }
    y += bh + 4;
    let idle = format!("Deep idle {}%    light idle {}%    awake {}%", last.deep, last.light, 100 - last.deep.min(100) as u32 - last.light.min(100 - last.deep) as u32);
    let idle = match crate::thermal::now() {
        Some(t) => format!("{idle}    processor {t} C"),
        None => idle,
    };
    txt(x0 + pad / 2, y, &fit(&idle, cw, small), colors::DIM, bgc, small, false);
    y += small.val() + d.bar / 2;

    // Since start-up.
    let mins = total_ms / 60_000;
    let head = format!("SINCE START-UP    {} used in {} h {} min, average {}", energy_text(total_mj), mins / 60, mins % 60,
        watts((total_mj * 1000 / total_ms.max(1)) as u32));
    txt(x0 + pad, y, &fit(&head, cw - pad, small), colors::DIM, bgc, small, false);
    y += small.val() + d.bar / 4;
    let mut list: Vec<(String, u64)> = by.into_iter().collect();
    list.sort_by(|a, b| b.1.cmp(&a.1));
    let rh = (d.bar * 4 / 5).max(big.val() + 8);
    let foot = if peak_who.is_empty() { 0 } else { small.val() + pad };
    let rows = (bottom.saturating_sub(y + foot + pad) / rh).min(list.len()).min(8);
    if rows > 0 {
        aa_round(x0, y, cw, rh * rows, d.bar / 3, CELL_BG, bgc);
    }
    let tot = total_mj.max(1);
    for (k, (name, mj)) in list.iter().take(rows).enumerate() {
        let ry = y + k * rh;
        if k > 0 {
            framebuffer::with_console(|c| c.fill_rect(x0 + pad, ry, cw - pad, 1, Color(0x33, 0x37, 0x42)));
        }
        let pct = (*mj * 1000 / tot) as u32;
        let nx = x0 + pad;
        let col2 = x0 + cw * 52 / 100;
        let col3 = x0 + cw * 72 / 100;
        txt(nx, ry + (rh - big.val()) / 2, &fit(name, col2 - nx - pad, big), colors::TEXT, CELL_BG, big, false);
        txt(col2, ry + (rh - small.val()) / 2, &energy_text(*mj), colors::DIM, CELL_BG, small, false);
        let bw = cw - (col3 - x0) - pad;
        let pt = pct_text(pct);
        txt(col3, ry + rh / 2 - small.val() + 2, &pt, colors::TEXT, CELL_BG, small, false);
        let bh = (rh / 12).max(3);
        let by = ry + rh / 2 + rh / 8;
        aa_round(col3, by, bw, bh, bh / 2, IOS_FILL, CELL_BG);
        aa_round(col3, by, (bw * pct.min(1000) as usize / 1000).max(bh), bh, bh / 2, if name.starts_with("Idle") { accent() } else { IOS_GREEN }, IOS_FILL);
    }
    y += rh * rows + pad;
    if !peak_who.is_empty() {
        let who = if peak_who.ends_with(".rs") || peak_who.contains(".rs:") { thread_name(&peak_who) } else { peak_who };
        let t = format!("Peak {} while {} was busiest. Shares are by processor time.", watts(peak), who);
        txt(x0 + pad, y, &fit(&t, cw - pad, small), colors::DIM, bgc, small, false);
    }
}
