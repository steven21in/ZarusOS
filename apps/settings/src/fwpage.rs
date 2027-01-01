//! Settings > Firewall, the advanced page from the approved mockups (A, B, C):
//! the tables of its tabs (Rules, Connections, Activity) and the Add Rule sheet. Its
//! Overview and App tabs are cards (setpages.rs).
//!
//! The firewall itself lives in `crate::firewall`; this file only draws it and turns
//! taps into calls. `eng` below is the one place that talks to the engine.

use super::*;
use crate::at_firewall::{TAB_NOW};
use super::super::scrolllist as sl;
pub(super) use crate::codes::fwpage::{MODE, PROFILE, OPT, NOTIFY, ADD};
use crate::codes::fwpage::{DEL, UP, FEED_UPDATE, LOG_CLEAR, BLOCK_NEW, CUT};

// Touch codes, inside `Target::Set` (600..900 is this page's).

const MAX_RULES: usize = 10;
const MAX_ROWS: usize = 20;

const RED: Color = Color(0xFF, 0x5A, 0x50);
const GREEN: Color = Color(0x32, 0xC8, 0x5A);
const LINE_C: Color = Color(0x33, 0x37, 0x42);

static SHOWN: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(u32::MAX);
static LAST_LIVE: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// The engine, in one place: every call the page makes into `crate::firewall`.
mod eng {
    pub use crate::firewall::*;
}

fn app_name(a: &str) -> &str {
    if a == "*" { "Every app" } else { shown_app(a) }
}

// ---- drawing helpers ----

fn text(x: usize, y: usize, t: &str, fg: Color, bg: Color, size: RasterHeight, bold: bool) {
    framebuffer::with_console(|c| c.draw_text_sized(x, y, t, fg, bg, size, bold));
}

fn width(t: &str, size: RasterHeight, bold: bool) -> usize {
    framebuffer::text_width(t, size, bold)
}

/// `t` cut with "..." to fit `w` pixels.
fn fit(t: &str, size: RasterHeight, w: usize) -> String {
    if width(t, size, false) <= w {
        return String::from(t);
    }
    let mut s = String::from(t);
    while !s.is_empty() && width(&s, size, false) + width("...", size, false) > w {
        s.pop();
    }
    s.push_str("...");
    s
}

/// A grey heading above a group; `right` is a blue action at the right end.
fn heading(d: &mut Desk, x0: usize, cw: usize, y: &mut usize, t: &str, right: Option<(&str, u16)>, bgc: Color) {
    let small = d.small;
    let pad = d.bar / 2;
    text(x0 + pad, *y, t, colors::DIM, bgc, small, false);
    if let Some((r, code)) = right {
        let rw = width(r, small, true);
        let rx = x0 + cw - pad - rw;
        text(rx, *y, r, accent(), bgc, small, true);
        d.app_hits.push((Rect { x: rx - pad / 2, y: y.saturating_sub(pad), w: rw + pad, h: small.val() + 2 * pad }, Target::Set(code)));
    }
    *y += small.val() + d.bar / 4;
}

fn separator(x0: usize, cw: usize, y: usize, pad: usize) {
    framebuffer::with_console(|c| c.fill_rect(x0 + pad, y, cw - pad, 1, LINE_C));
}

pub(super) fn kb(n: u64) -> String {
    match n {
        n if n >= 10 << 20 => format!("{} MB", n >> 20),
        n if n >= 1 << 20 => format!("{}.{} MB", n >> 20, (n & 0xF_FFFF) * 10 >> 20),
        n if n >= 1024 => format!("{} KB", n >> 10),
        n => format!("{n} B"),
    }
}

fn mins(m: u16) -> String {
    format!("{:02}:{:02}", m / 60, m % 60)
}

// ---- the page ----

/// The page is being drawn: what it shows is up to date.
pub(super) fn begin() {
    SHOWN.store(eng::GENERATION.load(Ordering::Relaxed), Ordering::Relaxed);
    LAST_LIVE.store(crate::time::uptime_ms(), Ordering::Relaxed);
}

/// The tabs with tables: 2 Rules, 3 Connections, 4 Activity.
#[allow(clippy::too_many_arguments)]
pub(super) fn tab(d: &mut Desk, k: usize, x0: usize, cw: usize, y: usize, bottom: usize, bgc: Color) {
    match k {
        2 => rules_tab(d, x0, cw, y, bottom, bgc),
        3 => connections(d, x0, cw, y, bottom, bgc),
        _ => activity(d, x0, cw, y, bottom, bgc),
    }
}

fn rules_tab(d: &mut Desk, x0: usize, cw: usize, mut y: usize, bottom: usize, bgc: Color) {
    let small = d.small;
    let pad = d.bar / 2;
    let rules = eng::rules();
    heading(d, x0, cw, &mut y, "RULES  (top wins; tap ^ to move a rule up)", None, bgc);
    if rules.is_empty() {
        text(x0 + pad, y, "No rules yet. Incoming connections are always refused.", colors::DIM, bgc, small, false);
        return;
    }
    let rh = d.bar * 6 / 5; // the touch panel's steps are coarse
    let n = rules.len().min(MAX_RULES).min(bottom.saturating_sub(y) / rh);
    aa_round(x0, y, cw, rh * n, d.bar / 3, CELL_BG, bgc);
    for (k, r) in rules.iter().take(n).enumerate() {
        let ry = y + k * rh;
        if k > 0 {
            separator(x0, cw, ry, pad);
        }
        let ty = ry + (rh - small.val()) / 2;
        // Two lines: what and who, then where, when and how often.
        let what = if r.allow { "Allow" } else { "Block" };
        let l1 = ry + (rh - 2 * small.val() - 4) / 2;
        text(x0 + pad, l1, what, if r.allow { GREEN } else { RED }, CELL_BG, small, true);
        let room = cw.saturating_sub(5 * pad + width("Delete", small, false));
        text(x0 + pad + width(what, small, true) + pad / 2, l1, &fit(app_name(&r.app), small, room / 2), colors::TEXT, CELL_BG, small, true);
        let host = if r.host == "*" { "any address" } else { r.host.as_str() };
        let port = match r.ports {
            None => String::from("any port"),
            Some((a, b)) if a == b => format!("port {a}"),
            Some((a, b)) => format!("ports {a}-{b}"),
        };
        let when = match (r.hours, r.expires) {
            (Some((s, e)), _) => format!("{}-{}", mins(s), mins(e)),
            (None, eng::Expiry::Restart) => String::from("until restart"),
            (None, eng::Expiry::Hour(at)) => format!("{} min left", at.saturating_sub(crate::time::uptime_ms()) / 60_000 + 1),
            (None, eng::Expiry::Never) => String::from("always"),
        };
        let more = format!("{} {host}, {port}, {}, {when}, {} hit{}", r.dir.short(), r.proto.name(), r.hits, if r.hits == 1 { "" } else { "s" });
        text(x0 + pad, l1 + small.val() + 4, &fit(&more, small, room), colors::DIM, CELL_BG, small, false);
        // Move up (not the first) and Delete.
        let del = "Delete";
        let dw = width(del, small, false);
        let dx = x0 + cw - pad - dw;
        text(dx, ty, del, RED, CELL_BG, small, false);
        d.app_hits.push((Rect { x: dx - pad / 2, y: ry, w: dw + pad, h: rh }, Target::Set(DEL + k as u16)));
        if k > 0 {
            let ux = dx - pad - width("^", small, true) - pad / 2;
            text(ux, ty, "^", accent(), CELL_BG, small, true);
            d.app_hits.push((Rect { x: ux - pad / 2, y: ry, w: pad * 2, h: rh }, Target::Set(UP + k as u16)));
        }
    }
    y += n * rh;
    if rules.len() > n {
        text(x0 + pad, y + d.bar / 6, &format!("{} more: see `firewall` in Terminal", rules.len() - n), colors::DIM, bgc, small, false);
    }
}

fn connections(d: &mut Desk, x0: usize, cw: usize, mut y: usize, bottom: usize, bgc: Color) {
    let small = d.small;
    let pad = d.bar / 2;
    let blocking = eng::blocking_new();
    heading(d, x0, cw, &mut y, if blocking { "LIVE CONNECTIONS  (new connections BLOCKED)" } else { "LIVE CONNECTIONS  (updates every second)" }, Some((if blocking { "Allow New Again" } else { "Block All New" }, BLOCK_NEW)), bgc);
    let conns = eng::connections();
    if conns.is_empty() {
        text(x0 + pad, y, "No connections open", colors::DIM, bgc, small, false);
        y += small.val() + d.bar / 2;
    } else {
        let rh = d.bar * 6 / 5;
        let n = conns.len().min(MAX_ROWS).min((bottom.saturating_sub(y) / rh).saturating_sub(2).max(1));
        aa_round(x0, y, cw, rh * n, d.bar / 3, CELL_BG, bgc);
        for (k, c) in conns.iter().take(n).enumerate() {
            let ry = y + k * rh;
            if k > 0 {
                separator(x0, cw, ry, pad);
            }
            let ty = ry + (rh - small.val()) / 2;
            let ip = c.ip;
            let remote = if c.host.is_empty() { format!("{}.{}.{}.{}", ip[0], ip[1], ip[2], ip[3]) } else { c.host.clone() };
            let l1 = ry + (rh - 2 * small.val() - 4) / 2;
            let room = cw.saturating_sub(4 * pad);
            text(x0 + pad, l1, &fit(&c.app, small, room / 2), colors::TEXT, CELL_BG, small, true);
            text(x0 + pad + width(&fit(&c.app, small, room / 2), small, true) + pad / 2, l1, c.state, if c.state == "Open" { GREEN } else { colors::DIM }, CELL_BG, small, false);
            let more = format!("{remote}:{} {}, sent {}, received {}, {}:{:02}", c.port, c.proto.name(), kb(c.tx), kb(c.rx), c.secs / 60, c.secs % 60);
            text(x0 + pad, l1 + small.val() + 4, &fit(&more, small, room), colors::DIM, CELL_BG, small, false);
            if c.id != 0 {
                let cut = "Cut";
                let w = width(cut, small, true);
                let cx = x0 + cw - pad - w;
                text(cx, ty, cut, RED, CELL_BG, small, true);
                d.app_hits.push((Rect { x: cx - pad / 2, y: ry, w: w + pad, h: rh }, Target::Set(CUT + k as u16)));
            }
        }
        y += n * rh + d.bar / 2;
    }
    // Threat feeds: where the block lists come from, and how fresh they are.
    if y + small.val() * 3 > bottom {
        return;
    }
    let (going, status, failed) = crate::net::lists_status();
    heading(d, x0, cw, &mut y, "THREAT LISTS", Some((if going { "Updating..." } else { "Update Now" }, FEED_UPDATE)), bgc);
    // What the last Update Now did (or is doing), wrapped to the page.
    if !status.is_empty() {
        let mut line = String::new();
        let mut lines = Vec::new();
        for w in status.split(' ') {
            let next = if line.is_empty() { String::from(w) } else { format!("{line} {w}") };
            if width(&next, small, false) > cw - 2 * pad && !line.is_empty() {
                lines.push(core::mem::replace(&mut line, String::from(w)));
            } else {
                line = next;
            }
        }
        lines.push(line);
        for l in lines.iter().take(4) {
            if y + small.val() * 2 > bottom {
                return;
            }
            text(x0 + pad, y, l, if failed { RED } else if going { accent() } else { colors::DIM }, bgc, small, false);
            y += small.val() + d.bar / 8;
        }
        y += d.bar / 4;
    }
    let feeds = eng::feeds();
    if feeds.is_empty() {
        text(x0 + pad, y, "No threat lists downloaded yet: tap Update Now", colors::DIM, bgc, small, false);
        return;
    }
    let rh = small.val() * 2;
    let n = feeds.len().min(bottom.saturating_sub(y) / rh);
    aa_round(x0, y, cw, rh * n, d.bar / 3, CELL_BG, bgc);
    for (k, f) in feeds.iter().take(n).enumerate() {
        let ry = y + k * rh;
        if k > 0 {
            separator(x0, cw, ry, pad);
        }
        let ty = ry + (rh - small.val()) / 2;
        let name = if f.ok && !f.source.is_empty() { format!("{}  ({})", f.name, f.source) } else { String::from(f.name) };
        text(x0 + pad, ty, &fit(&name, small, cw / 2), colors::TEXT, CELL_BG, small, false);
        let v = match (f.ok, f.updated.as_str()) {
            (false, _) => String::from("not downloaded yet: tap Update Now"),
            (true, "") => format!("{} entries", f.entries),
            (true, u) if u.contains(':') => format!("{} entries, {u} UTC", f.entries),
            (true, u) => format!("{} entries, {u}", f.entries),
        };
        let vw = width(&v, small, false);
        text(x0 + cw - pad - vw, ty, &v, if f.ok { colors::DIM } else { RED }, CELL_BG, small, false);
    }
}

fn activity(d: &mut Desk, x0: usize, cw: usize, mut y: usize, bottom: usize, bgc: Color) {
    let small = d.small;
    let pad = d.bar / 2;
    let log = eng::events();
    let n_in = eng::BLOCKED_IN.load(Ordering::Relaxed);
    let n_out = eng::BLOCKED_OUT.load(Ordering::Relaxed);
    let t = eng::TRACKERS_BLOCKED.load(Ordering::Relaxed);
    let counts = format!("{t} tracker{} blocked, {n_out} outgoing blocked, {n_in} incoming refused", if t == 1 { "" } else { "s" });
    text(x0 + pad, y, &counts, colors::DIM, bgc, small, false);
    y += small.val() + d.bar / 3;
    heading(d, x0, cw, &mut y, "RECENT ACTIVITY  (newest first)", if log.is_empty() { None } else { Some(("Clear", LOG_CLEAR)) }, bgc);
    let rh = small.val() * 2 + small.val() / 3;
    let sh = sl::layout(d, sl::FIREWALL, x0, y, cw + d.bar / 4, bottom.saturating_sub(y), log.len(), rh, 1, bgc);
    let log = &log[sh.first.min(log.len())..];
    let n = log.len().min(sh.count);
    let y = y - sh.frac;
    if n == 0 {
        text(x0 + pad, y, "Nothing yet", colors::DIM, bgc, small, false);
        return;
    }
    aa_round(x0, y, cw, rh * n, d.bar / 3, CELL_BG, bgc);
    for (k, e) in log.iter().take(n).enumerate() {
        let ry = y + k * rh;
        if k > 0 {
            separator(x0, cw, ry, pad);
        }
        let dot = small.val() / 2;
        aa_round(x0 + pad, ry + (rh - dot) / 2, dot, dot, dot / 2, if e.blocked { RED } else { GREEN }, CELL_BG);
        let what = if e.blocked { "blocked" } else { "allowed" };
        let when = crate::privacy::when(e.at);
        let ww = width(what, small, true);
        let tw = width(&when, small, false);
        let rx = x0 + cw - pad - ww;
        let ty = ry + (rh - small.val()) / 2;
        let label = if e.app.is_empty() { e.what.clone() } else { format!("{}  -  {}", e.app, e.what) };
        let room = rx.saturating_sub(tw + 2 * pad + x0 + pad + dot * 2);
        text(x0 + pad + dot * 2, ty, &fit(&label, small, room), colors::TEXT, CELL_BG, small, false);
        text(rx, ty, what, if e.blocked { RED } else { GREEN }, CELL_BG, small, true);
        text(rx.saturating_sub(tw + pad), ty, &when, colors::DIM, CELL_BG, small, false);
    }
    sl::end(d);
}

/// Every quarter second while the page shows: redraw on news (live tab: each second).
pub(super) fn wants_redraw() -> bool {
    if eng::GENERATION.load(Ordering::Relaxed) != SHOWN.load(Ordering::Relaxed) {
        return true;
    }
    TAB_NOW.load(Ordering::Relaxed) == 3 && crate::time::uptime_ms().saturating_sub(LAST_LIVE.load(Ordering::Relaxed)) >= 1000
}

/// What the icon `code` does (tips.rs).
pub(super) fn tip(code: u16) -> Option<&'static str> {
    (UP..UP + 10).contains(&code).then_some("Move up")
}
