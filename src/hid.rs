//! A small HID report descriptor parser, enough to read touchscreens (and later the
//! Type Cover's keyboard and touchpad, which speak the same HID language over USB).

use alloc::vec::Vec;

pub const PAGE_DESKTOP: u16 = 0x01;
pub const PAGE_DIGITIZER: u16 = 0x0D;
pub const USAGE_X: u16 = 0x30;
pub const USAGE_Y: u16 = 0x31;
pub const USAGE_TOUCH_SCREEN: u16 = 0x04;
pub const USAGE_PEN: u16 = 0x02;
pub const USAGE_TIP_SWITCH: u16 = 0x42;
pub const USAGE_CONTACT_ID: u16 = 0x51;
pub const USAGE_CONTACT_COUNT: u16 = 0x54;

#[derive(Clone, Copy, Debug)]
pub struct Field {
    pub report_id: u8,
    /// Usage of the top-level (application) collection this field belongs to.
    pub app: (u16, u16),
    pub page: u16,
    pub usage: u16,
    pub bit_offset: usize,
    pub bit_size: usize,
    pub logical_min: i32,
    pub logical_max: i32,
    /// Input item flag: the value is a change (mouse movement), not a position.
    pub relative: bool,
}

/// What an array slot's values stand for.
#[derive(Clone, Debug)]
pub enum SlotUsages {
    /// (page, first usage, last usage), counted from the logical minimum.
    Range(u16, u16, u16),
    List(Vec<(u16, u16)>),
}

/// One array slot of an input report.
#[derive(Clone, Debug)]
pub struct Slot {
    pub report_id: u8,
    pub bit_offset: usize,
    pub bit_size: usize,
    pub logical_min: i32,
    pub usages: SlotUsages,
}

#[derive(Default, Debug)]
pub struct Descriptor {
    pub fields: Vec<Field>,
    /// Array slots: each holds the number of the key that is down (0 or out of range: none).
    pub slots: Vec<Slot>,
    /// Feature report fields (settings the host reads and writes, e.g. Input Mode);
    /// bit offsets count within their own feature report.
    pub features: Vec<Field>,
    /// Size in bits of each feature report (report id, bits).
    pub feature_bits: Vec<(u8, usize)>,
    pub uses_report_ids: bool,
}

impl Descriptor {
    pub fn has_app(&self, app: (u16, u16)) -> bool {
        self.fields.iter().any(|f| f.app == app)
    }
}

fn signed(data: u32, size: usize) -> i32 {
    match size {
        1 => data as u8 as i8 as i32,
        2 => data as u16 as i16 as i32,
        _ => data as i32,
    }
}

pub fn parse(desc: &[u8]) -> Descriptor {
    let mut out = Descriptor::default();
    let (mut page, mut lmin, mut lmax, mut rsize, mut rcount, mut rid) = (0u16, 0i32, 0i32, 0usize, 0usize, 0u8);
    let mut usages: Vec<(u16, u16)> = Vec::new();
    let mut usage_range: Option<(u32, u32)> = None;
    let mut depth = 0usize;
    let mut app = (0u16, 0u16);
    let mut offsets: Vec<(u8, usize)> = Vec::new(); // bit offset per report id
    let mut feat_offsets: Vec<(u8, usize)> = Vec::new(); // the same for feature reports
    let mut stack: Vec<(u16, i32, i32, usize, usize)> = Vec::new();

    let mut i = 0;
    while i < desc.len() {
        let prefix = desc[i];
        if prefix == 0xFE {
            // Long item: skip.
            let len = *desc.get(i + 1).unwrap_or(&0) as usize;
            i += 3 + len;
            continue;
        }
        let size = [0, 1, 2, 4][(prefix & 3) as usize];
        let mut data = 0u32;
        for k in 0..size {
            data |= (*desc.get(i + 1 + k).unwrap_or(&0) as u32) << (8 * k);
        }
        let (kind, tag) = ((prefix >> 2) & 3, prefix >> 4);
        i += 1 + size;
        match (kind, tag) {
            // Main items
            (0, 0x8) => {
                // Input
                let idx = match offsets.iter().position(|(r, _)| *r == rid) {
                    Some(idx) => idx,
                    None => {
                        offsets.push((rid, 0));
                        offsets.len() - 1
                    }
                };
                let off = &mut offsets[idx].1;
                let constant = data & 1 != 0;
                for n in 0..rcount {
                    if data & 3 == 0 {
                        let list = || usages.iter().map(|&(p, u)| (if p == 0 { page } else { p }, u)).collect();
                        out.slots.push(Slot {
                            report_id: rid,
                            bit_offset: *off,
                            bit_size: rsize,
                            logical_min: lmin,
                            usages: match usage_range {
                                Some((lo, hi)) => SlotUsages::Range((lo >> 16) as u16, lo as u16, hi as u16),
                                None => SlotUsages::List(list()),
                            },
                        });
                    }
                    let usage = if let Some((lo, hi)) = usage_range {
                        let u = lo + n as u32;
                        Some(((u >> 16) as u16, (u.min(hi)) as u16))
                    } else {
                        usages.get(n).or(usages.last()).copied()
                    };
                    if let (false, Some((upage, u))) = (constant, usage) {
                        let upage = if upage == 0 { page } else { upage };
                        out.fields.push(Field {
                            report_id: rid,
                            app,
                            page: upage,
                            usage: u,
                            bit_offset: *off,
                            bit_size: rsize,
                            logical_min: lmin,
                            logical_max: lmax,
                            relative: data & 4 != 0,
                        });
                    }
                    *off += rsize;
                }
                usages.clear();
                usage_range = None;
            }
            (0, 0xB) => {
                // Feature: kept apart (they don't occupy input report space).
                let idx = match feat_offsets.iter().position(|(r, _)| *r == rid) {
                    Some(idx) => idx,
                    None => {
                        feat_offsets.push((rid, 0));
                        feat_offsets.len() - 1
                    }
                };
                let off = &mut feat_offsets[idx].1;
                let constant = data & 1 != 0;
                for n in 0..rcount {
                    let usage = if let Some((lo, hi)) = usage_range {
                        let u = lo + n as u32;
                        Some(((u >> 16) as u16, (u.min(hi)) as u16))
                    } else {
                        usages.get(n).or(usages.last()).copied()
                    };
                    if let (false, Some((upage, u))) = (constant, usage) {
                        let upage = if upage == 0 { page } else { upage };
                        out.features.push(Field {
                            report_id: rid,
                            app,
                            page: upage,
                            usage: u,
                            bit_offset: *off,
                            bit_size: rsize,
                            logical_min: lmin,
                            logical_max: lmax,
                            relative: false,
                        });
                    }
                    *off += rsize;
                }
                usages.clear();
                usage_range = None;
            }
            (0, 0x9) => {
                // Output: not used.
                usages.clear();
                usage_range = None;
            }
            (0, 0xA) => {
                // Collection
                if depth == 0 {
                    let (p, u) = usages.first().copied().unwrap_or((0, 0));
                    app = (if p == 0 { page } else { p }, u);
                }
                depth += 1;
                usages.clear();
                usage_range = None;
            }
            (0, 0xC) => depth = depth.saturating_sub(1),
            // Global items
            (1, 0x0) => page = data as u16,
            (1, 0x1) => lmin = signed(data, size),
            (1, 0x2) => {
                lmax = if lmin >= 0 { data as i32 } else { signed(data, size) };
            }
            (1, 0x7) => rsize = data as usize,
            (1, 0x8) => {
                rid = data as u8;
                out.uses_report_ids = true;
            }
            (1, 0x9) => rcount = data as usize,
            (1, 0xA) => stack.push((page, lmin, lmax, rsize, rcount)),
            (1, 0xB) => {
                if let Some(s) = stack.pop() {
                    (page, lmin, lmax, rsize, rcount) = s;
                }
            }
            // Local items
            (2, 0x0) => {
                let (p, u) = if size == 4 { ((data >> 16) as u16, data as u16) } else { (0, data as u16) };
                usages.push((p, u));
            }
            (2, 0x1) => {
                let lo = if size == 4 { data } else { (page as u32) << 16 | data };
                usage_range = Some((lo, usage_range.map_or(lo, |r| r.1)));
            }
            (2, 0x2) => {
                let hi = if size == 4 { data } else { (page as u32) << 16 | data };
                usage_range = Some((usage_range.map_or(hi, |r| r.0), hi));
            }
            _ => {}
        }
    }
    out.feature_bits = feat_offsets;
    out
}

/// Write `value` into a field of a report body (the inverse of `extract`).
pub fn insert(body: &mut [u8], f: &Field, value: i32) {
    let v = value as u32;
    for b in 0..f.bit_size.min(32) {
        let bit = f.bit_offset + b;
        let Some(byte) = body.get_mut(bit / 8) else { return };
        if v >> b & 1 != 0 {
            *byte |= 1 << (bit % 8);
        } else {
            *byte &= !(1 << (bit % 8));
        }
    }
}

/// Read a field's value out of a report body (without the report id byte).
pub fn extract(body: &[u8], f: &Field) -> i32 {
    let mut v: u32 = 0;
    for b in 0..f.bit_size.min(32) {
        let bit = f.bit_offset + b;
        if bit / 8 < body.len() && body[bit / 8] >> (bit % 8) & 1 != 0 {
            v |= 1 << b;
        }
    }
    if f.logical_min < 0 && f.bit_size < 32 && v & (1 << (f.bit_size - 1)) != 0 {
        v |= !0u32 << f.bit_size;
    }
    v as i32
}

/// One finger (or pen) contact.
#[derive(Clone, Copy, Debug, Default)]
pub struct Contact {
    pub id: i32,
    pub tip: bool,
    /// Position scaled to 0..=65535.
    pub x: u32,
    pub y: u32,
    /// The first X/Y when a finger's group has two of each (this ELAN panel does):
    /// x and y hold the last one, as before.
    pub x_first: Option<u32>,
    pub y_first: Option<u32>,
    /// The finger group's third byte, raw (on this ELAN panel likely the contact's
    /// height): 0 or 1 = a contact too small for the panel to place in Y, which then
    /// reports one of a few fixed heights (~69 px apart).
    pub b2: Option<u8>,
    /// Contact width and height (digitizer 0x48/0x49; this panel: one byte each, the
    /// height is the same byte as b2). For palm rejection.
    pub w: Option<u32>,
    pub h: Option<u32>,
}

/// Decode a touch report for `app` into contacts. Fields come in groups, one per finger,
/// each starting with a Tip Switch.
/// Returns the report's contact count field, if it has one. All finger slots are
/// returned (lifting ones too): the caller keeps the valid ones (see touch.rs).
pub fn touch_contacts(d: &Descriptor, app: (u16, u16), report_id: u8, body: &[u8], out: &mut Vec<Contact>) -> Option<i32> {
    out.clear();
    let mut cur: Option<Contact> = None;
    let mut count: Option<i32> = None;
    let scale = |v: i32, f: &Field| -> u32 {
        let range = (f.logical_max - f.logical_min).max(1) as i64;
        (((v - f.logical_min).clamp(0, range as i32) as i64 * 65535) / range) as u32
    };
    for f in d.fields.iter().filter(|f| f.app == app && f.report_id == report_id) {
        let v = extract(body, f);
        match (f.page, f.usage) {
            (PAGE_DIGITIZER, USAGE_TIP_SWITCH) => {
                if let Some(c) = cur.take() {
                    out.push(c);
                }
                let b2 = (f.bit_offset % 8 == 0).then(|| body.get(f.bit_offset / 8 + 2).copied()).flatten();
                cur = Some(Contact { tip: v != 0, b2, ..Default::default() });
            }
            (PAGE_DIGITIZER, USAGE_CONTACT_COUNT) => count = Some(v),
            (PAGE_DIGITIZER, 0x48) => {
                if let Some(c) = cur.as_mut() {
                    c.w = Some(v.max(0) as u32);
                }
            }
            (PAGE_DIGITIZER, 0x49) => {
                if let Some(c) = cur.as_mut() {
                    c.h = Some(v.max(0) as u32);
                }
            }
            (PAGE_DIGITIZER, USAGE_CONTACT_ID) => {
                if let Some(c) = cur.as_mut() {
                    c.id = v;
                }
            }
            (PAGE_DESKTOP, USAGE_X) => {
                if let Some(c) = cur.as_mut() {
                    if c.x_first.is_none() {
                        c.x_first = Some(scale(v, f));
                    }
                    c.x = scale(v, f);
                }
            }
            (PAGE_DESKTOP, USAGE_Y) => {
                if let Some(c) = cur.as_mut() {
                    if c.y_first.is_none() {
                        c.y_first = Some(scale(v, f));
                    }
                    c.y = scale(v, f);
                }
            }
            _ => {}
        }
    }
    if let Some(c) = cur {
        out.push(c);
    }
    count
}

/// One-line summary of where the touch fields sit, for debugging on screen.
pub fn layout_summary(d: &Descriptor, app: (u16, u16)) -> alloc::string::String {
    use core::fmt::Write;
    let mut s = alloc::string::String::new();
    let mut tips = 0;
    for f in d.fields.iter().filter(|f| f.app == app) {
        let name = match (f.page, f.usage) {
            (PAGE_DIGITIZER, USAGE_TIP_SWITCH) => {
                tips += 1;
                if tips > 1 {
                    continue;
                }
                "tip"
            }
            (PAGE_DIGITIZER, USAGE_CONTACT_ID) if tips <= 1 => "id",
            (PAGE_DESKTOP, USAGE_X) if tips <= 1 => "x",
            (PAGE_DESKTOP, USAGE_Y) if tips <= 1 => "y",
            (PAGE_DIGITIZER, USAGE_CONTACT_COUNT) => "count",
            // Everything else in the first finger (width/height/confidence/pressure:
            // what palm rejection could use), by page:usage.
            _ if tips == 1 => {
                let _ = write!(s, "{:x}:{:x}@{}:{} ", f.page, f.usage, f.bit_offset, f.bit_size);
                continue;
            }
            _ => continue,
        };
        let _ = write!(s, "{name}@{}:{} ", f.bit_offset, f.bit_size);
        if name == "x" || name == "y" {
            let _ = write!(s, "(max {}) ", f.logical_max);
        }
    }
    let _ = write!(s, "fingers per report: {tips}");
    s
}

pub const PAGE_CONSUMER: u16 = 0x0C;

/// Where an input report keeps its media keys (consumer page: volume, brightness...):
/// one bit each, or slots that hold the key's number. Keyboards use either.
#[derive(Clone, Default)]
pub struct MediaLayout {
    bits: Vec<(usize, u16)>,
    slots: Vec<Slot>,
    /// The keys down in the last report.
    down: Vec<u16>,
}

impl MediaLayout {
    pub fn from_map(d: &Descriptor, report_id: u8) -> Option<MediaLayout> {
        let slots: Vec<Slot> = d
            .slots
            .iter()
            .filter(|s| s.report_id == report_id)
            .filter(|s| match &s.usages {
                SlotUsages::Range(page, _, _) => *page == PAGE_CONSUMER,
                SlotUsages::List(l) => l.iter().any(|u| u.0 == PAGE_CONSUMER),
            })
            .cloned()
            .collect();
        let bits: Vec<(usize, u16)> = d
            .fields
            .iter()
            .filter(|f| f.report_id == report_id && f.page == PAGE_CONSUMER && f.bit_size == 1 && !f.relative)
            .filter(|f| !slots.iter().any(|s| s.bit_offset == f.bit_offset))
            .map(|f| (f.bit_offset, f.usage))
            .collect();
        (!bits.is_empty() || !slots.is_empty()).then(|| MediaLayout { bits, slots, down: Vec::new() })
    }

    /// Read one report body (without the report id): the keys that just went down, and
    /// whether any key is down now.
    pub fn decode(&mut self, body: &[u8]) -> (Vec<u16>, bool) {
        let read = |at: usize, size: usize| -> i64 {
            (0..size.min(32)).filter(|b| body.get((at + b) / 8).is_some_and(|x| x >> ((at + b) % 8) & 1 != 0)).map(|b| 1i64 << b).sum()
        };
        let mut now: Vec<u16> = self.bits.iter().filter(|b| read(b.0, 1) != 0).map(|b| b.1).collect();
        for s in &self.slots {
            let n = read(s.bit_offset, s.bit_size) - s.logical_min as i64;
            if n < 0 {
                continue;
            }
            let usage = match &s.usages {
                SlotUsages::Range(_, lo, hi) => (*lo as i64 + n <= *hi as i64).then_some((*lo as i64 + n) as u16),
                SlotUsages::List(l) => l.get(n as usize).filter(|u| u.0 == PAGE_CONSUMER).map(|u| u.1),
            };
            now.extend(usage.filter(|&u| u != 0));
        }
        let pressed = now.iter().copied().filter(|u| !self.down.contains(u)).collect();
        let any = !now.is_empty();
        self.down = now;
        (pressed, any)
    }
}

pub const PAGE_BUTTON: u16 = 0x09;
pub const USAGE_WHEEL: u16 = 0x38;
/// Scrolling sideways, on the consumer page ("AC Pan").
pub const USAGE_PAN: u16 = 0x238;

/// How to read a mouse or touchpad input report: either a mouse (relative movement,
/// what most keyboard touchpads send) or a touchpad that reports finger positions.
#[derive(Clone, Default)]
pub struct PointerLayout {
    buttons: Vec<(Field, u8)>,
    x: Option<Field>,
    y: Option<Field>,
    wheel: Option<Field>,
    pan: Option<Field>,
    tip: Option<Field>,
    /// Positions instead of movement: we turn them into movement ourselves.
    absolute: bool,
    /// For position touchpads: last finger position, when it went down, how far it moved.
    last: Option<(i32, i32)>,
    down_at: u64,
    travel: i32,
}

/// One decoded pointer report.
#[derive(Clone, Copy, Default, Debug)]
pub struct PointerReport {
    pub dx: i32,
    pub dy: i32,
    pub wheel: i32,
    /// Sideways: positive = to the right.
    pub pan: i32,
    pub buttons: u8,
    /// A quick tap on a position touchpad: click once.
    pub tap: bool,
    /// A position touchpad: the finger is (or the tap was) on the right half of the
    /// pad, so a click there is a right click.
    pub right_side: bool,
}

impl PointerLayout {
    /// The pointer fields of input report `report_id`, if it is a mouse or touchpad.
    pub fn from_map(d: &Descriptor, report_id: u8) -> Option<PointerLayout> {
        let mut l = PointerLayout::default();
        for f in d.fields.iter().filter(|f| f.report_id == report_id) {
            match (f.page, f.usage) {
                (PAGE_BUTTON, b @ 1..=3) if !l.buttons.iter().any(|x| x.1 == b as u8) => l.buttons.push((*f, b as u8)),
                (PAGE_DESKTOP, USAGE_X) if l.x.is_none() => l.x = Some(*f),
                (PAGE_DESKTOP, USAGE_Y) if l.y.is_none() => l.y = Some(*f),
                (PAGE_DESKTOP, USAGE_WHEEL) if l.wheel.is_none() => l.wheel = Some(*f),
                (PAGE_CONSUMER, USAGE_PAN) if l.pan.is_none() && f.relative => l.pan = Some(*f),
                (PAGE_DIGITIZER, USAGE_TIP_SWITCH) if l.tip.is_none() => l.tip = Some(*f),
                _ => {}
            }
        }
        let (x, y) = (l.x?, l.y?);
        l.absolute = !x.relative && x.logical_min >= 0 && y.logical_min >= 0;
        Some(l)
    }

    /// For the log: what kind of pointer this is (a right click on the right half of
    /// the pad needs a pad that reports finger positions).
    pub fn describe(&self) -> alloc::string::String {
        alloc::format!(
            "{} with {} button(s){}",
            if self.absolute { "touchpad with finger positions (right half = right click)" } else { "mouse-style movement (right half can't be told apart)" },
            self.buttons.len(),
            if self.tip.is_some() { ", tip switch" } else { "" }
        ) + if self.wheel.is_some() { ", wheel" } else { ", no wheel (two-finger scroll not reported)" }
            + if self.pan.is_some() { ", sideways too" } else { "" }
    }

    /// Decode one report body (without the report id). `now_ms` is for tap detection.
    pub fn decode(&mut self, body: &[u8], now_ms: u64) -> PointerReport {
        let mut r = PointerReport::default();
        for (f, b) in &self.buttons {
            if extract(body, f) != 0 {
                r.buttons |= 1 << (b - 1);
            }
        }
        r.wheel = self.wheel.map_or(0, |f| extract(body, &f));
        r.pan = self.pan.map_or(0, |f| extract(body, &f));
        let (xf, yf) = (self.x.unwrap(), self.y.unwrap());
        let (x, y) = (extract(body, &xf), extract(body, &yf));
        if !self.absolute {
            r.dx = x;
            r.dy = y;
            return r;
        }
        let touching = self.tip.map_or(true, |f| extract(body, &f) != 0);
        if !touching {
            // Finger lifted: a short touch that barely moved is a tap.
            if let Some((lx, _)) = self.last.take() {
                r.right_side = lx >= 1000;
                if now_ms - self.down_at < 250 && self.travel < 60 {
                    r.tap = true;
                }
            }
            return r;
        }
        // Scale so the pad's width is about 2000 pixels of movement.
        let scale = |v: i32, f: &Field| (v - f.logical_min) * 2000 / (f.logical_max - f.logical_min).max(1);
        let (sx, sy) = (scale(x, &xf), scale(y, &yf));
        match self.last {
            Some((lx, ly)) => {
                r.dx = sx - lx;
                r.dy = sy - ly;
                self.travel += r.dx.abs() + r.dy.abs();
            }
            None => {
                self.down_at = now_ms;
                self.travel = 0;
            }
        }
        self.last = Some((sx, sy));
        r.right_side = sx >= 1000;
        r
    }
}
