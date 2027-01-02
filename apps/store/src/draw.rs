//! Drawing zStore's window.

use super::*;

/// What a button says, and whether it is the coloured one.
struct Button {
    text: String,
    strong: bool,
    act: Act,
}

impl App {
    fn hit(&mut self, c: &Canvas, r: Rect, a: Act) {
        let r = r.and(c.clip);
        if r.w > 0 && r.h > 0 {
            self.hits.push((r, a));
        }
    }

    fn held(&self, a: Act) -> bool {
        self.press.as_ref().is_some_and(|p| p.act == a && p.drag == Drag::Tap)
    }

    pub fn draw(&mut self, host: &mut dyn Host) {
        self.dirty = false;
        self.hits.clear();
        self.spot.clear();
        self.wanted_icons(host);
        let (w, h) = (self.w, self.h);
        let kh = if self.keys { self.s(430).min(h * 45 / 100) } else { 0 };
        let side = if w >= self.s(1150) { self.s(310) } else { self.s(236) };
        let mut fonts = std::mem::take(&mut self.fonts);
        let all = rect(0, 0, w, h);
        let mut c = Canvas { px: host.px(), w, h, clip: all, fonts: &mut fonts };
        let mid = rect(side, 0, w - side, h - kh);
        c.fill(mid, BG);
        c.clip = mid;
        self.draw_middle(&mut c, mid);
        c.clip = all;
        self.draw_side(&mut c, rect(0, 0, side, h - kh));
        if self.sheet.is_some() {
            self.hits.clear();
            c.wash(rect(0, 0, w, h - kh), 0, 130);
            self.draw_sheet(&mut c, rect(0, 0, w, h - kh));
        }
        if self.keys {
            self.draw_keys(&mut c, rect(0, h - kh, w, kh));
        }
        self.fonts = fonts;
        host.present(all);
    }

    // ---- the menu at the left ----

    fn draw_side(&mut self, c: &mut Canvas, r: Rect) {
        c.fill(r, SIDE);
        c.fill(rect(r.right() - 1, r.y, 1, r.h), EDGE);
        let g = self.s(16);
        let b = rect(r.x + g, r.y + self.s(22), r.w - 2 * g, self.s(52));
        if self.typing {
            c.ring(b, self.s(12), self.s(2).max(1), ACCENT, FIELD);
        } else {
            c.round(b, self.s(12), FIELD);
        }
        c.icon(rect(b.x + self.s(4), b.y, self.s(52), b.h), Icon::Find, self.s(26), DIM);
        let t = rect(b.x + self.s(56), b.y, b.w - self.s(56) - if self.search.is_empty() { self.s(10) } else { self.s(48) }, b.h);
        self.box_text = t.x;
        self.draw_field(c, t);
        self.hit(c, b, Act::Search);
        if !self.search.is_empty() {
            let x = rect(b.right() - self.s(48), b.y, self.s(48), b.h);
            c.icon(x, Icon::Close, self.s(22), DIM);
            self.hit(c, x, Act::ClearSearch);
        }
        let mut y = b.bottom() + self.s(22);
        let n = self.updates().len();
        for (k, (name, icon)) in PAGES.iter().enumerate() {
            let a = Act::Page(k as u8);
            let b = rect(r.x + g, y, r.w - 2 * g, self.s(56));
            let on = self.page == k as u8 && self.search.is_empty();
            if on || self.held(a) {
                c.round(b, self.s(12), if on { ACCENT } else { FIELD });
            }
            let ink = if on { WHITE } else { TEXT };
            let pen = crate::look::pen(ink, c.under(b.x + b.w / 2, b.y + 2));
            c.strokes(rect(b.x + self.s(6), b.y, self.s(48), b.h), icon, None, self.s(26), pen);
            c.line(rect(b.x + self.s(60), b.y, b.w - self.s(110), b.h), name, self.s(23), on, ink);
            if k == 2 && n > 0 {
                let d = self.s(30);
                let e = rect(b.right() - self.s(16) - d, b.y + (b.h - d) / 2, d, d);
                c.round_a(e, d / 2, RED, 256);
                c.centred(e, &n.to_string(), self.s(18), true, WHITE);
            }
            self.hit(c, b, a);
            y += self.s(60);
        }
    }

    fn draw_field(&mut self, c: &mut Canvas, r: Rect) {
        let size = self.s(22);
        let t = self.search.to_string();
        if t.is_empty() {
            c.line(r, "Search", size, false, DIM);
        }
        let sel = self.search.selected();
        if self.typing && !sel.is_empty() {
            let (a, b) = (r.x + c.fonts.width(&t[..sel.start], size, false), r.x + c.fonts.width(&t[..sel.end], size, false));
            c.fill(rect(a, r.y + r.h / 5, b - a, r.h * 3 / 5).and(r), 0x24518C);
        }
        c.line(r, &t, size, false, TEXT);
        if self.typing && sel.is_empty() {
            let at = (r.x + c.fonts.width(&t[..self.search.at()], size, false)).min(r.right());
            c.fill(rect(at, r.y + r.h / 5, self.s(2).max(1), r.h * 3 / 5), ACCENT);
            self.spot = self.search.spot((at, r.y + r.h / 5, r.h * 3 / 5), true, false);
        }
    }

    // ---- the middle ----

    fn draw_middle(&mut self, c: &mut Canvas, mid: Rect) {
        let g = self.s(40);
        let top = mid.y + self.s(26) - self.scroll;
        let r = rect(mid.x + g, top, mid.w - 2 * g, 0);
        self.shots_max = 0;
        let bottom = if !self.apps.open {
            self.middle_text(c, mid, "zStore isn't open yet", "The apps that came with Zarus OS keep working and are updated with it.", false)
        } else if !self.search.is_empty() {
            self.draw_found(c, r)
        } else if self.apps.items.is_empty() {
            let (title, text) = match self.errors.get("").cloned() {
                Some(e) => ("The apps can't be shown", e),
                None => ("Looking for apps...", String::new()),
            };
            self.middle_text(c, mid, title, &text, !text.is_empty())
        } else if let Some(n) = self.open.as_ref().and_then(|id| self.apps.items.iter().position(|i| i.id == *id)) {
            self.draw_page(c, r, n)
        } else {
            match self.page {
                0 => self.draw_home(c, r),
                1 => {
                    let y = self.title(c, r, "All apps");
                    let all: Vec<usize> = (0..self.apps.items.len()).collect();
                    self.draw_cards(c, rect(r.x, y, r.w, 0), &all)
                }
                _ => self.draw_updates(c, r),
            }
        };
        self.scroll_max = (bottom + self.scroll + self.s(30) - mid.bottom()).max(0);
        if self.scroll > self.scroll_max {
            (self.scroll, self.dirty) = (self.scroll_max, true);
        }
        if self.scroll_max > 0 {
            let (full, high) = (mid.h + self.scroll_max, mid.h - self.s(12));
            let bar = rect(mid.right() - self.s(9), mid.y + self.s(6) + high * self.scroll / full, self.s(5), high * mid.h / full);
            c.round_a(bar, bar.w / 2, 0x808694, 150);
        }
    }

    fn middle_text(&mut self, c: &mut Canvas, mid: Rect, title: &str, text: &str, again: bool) -> i32 {
        let y = mid.y + mid.h / 2 - self.s(90);
        let w = mid.w - self.s(80);
        c.centred(rect(mid.x + self.s(40), y, w, self.s(40)), title, self.s(30), true, TEXT);
        let mut at = y + self.s(52);
        for l in c.fonts.wrap(text, self.s(22), false, w.min(self.s(760))) {
            c.centred(rect(mid.x + self.s(40), at, w, self.s(30)), &l, self.s(22), false, DIM);
            at += self.s(32);
        }
        if again {
            let b = rect(mid.x + (mid.w - self.s(170)) / 2, at + self.s(20), self.s(170), self.s(52));
            self.button(c, b, &Button { text: "Try again".into(), strong: true, act: Act::Check });
        }
        mid.y + self.s(100) // (nothing to scroll)
    }

    fn title(&mut self, c: &mut Canvas, r: Rect, t: &str) -> i32 {
        c.text(r.x, r.y, t, self.s(36), true, TEXT);
        r.y + self.s(63)
    }

    fn draw_home(&mut self, c: &mut Canvas, r: Rect) -> i32 {
        let mut y = self.title(c, r, "Apps for Zarus OS");
        y = self.draw_hero(c, rect(r.x, y, r.w, self.s(330)), 0) + self.s(28);
        let rest: Vec<usize> = (1..self.apps.items.len()).collect();
        if rest.is_empty() {
            return y;
        }
        c.text(r.x, y, "All apps", self.s(27), true, TEXT);
        self.draw_cards(c, rect(r.x, y + self.s(48), r.w, 0), &rest)
    }

    /// The first app, large.
    fn draw_hero(&mut self, c: &mut Canvas, r: Rect, n: usize) -> i32 {
        let i = self.apps.items[n].clone();
        // (The same in both looks: a dark card, like the picture on it.)
        c.wash(r, 0x1B1F36, 256);
        let pw = r.w * 13 / 20;
        if let Some(url) = i.shots.first().map(|s| s.url.clone())
            && let Some(p) = self.shot(&url, pw, r.h)
        {
            pics::draw(c, p, rect(r.right() - pw, r.y, pw, r.h), pw / 3);
        }
        c.trim(r, self.s(24), BG);
        self.hit(c, r, Act::App(n));
        let x = r.x + self.s(38);
        let side = self.s(104);
        self.draw_icon(c, &i, x, r.y + self.s(34), side);
        let tx = x + side + self.s(22);
        c.line(rect(tx, r.y + self.s(44), r.right() - tx - self.s(20), self.s(48)), &i.name, self.s(38), true, WHITE);
        c.line(rect(tx, r.y + self.s(90), r.w / 2 - side, self.s(34)), &i.line, self.s(23), false, 0xC4C8D4);
        let mut y = r.y + self.s(158);
        for l in c.fonts.wrap(i.about.first().map_or("", |t| t), self.s(23), false, r.w / 3).into_iter().take(2) {
            c.text(x, y, &l, self.s(23), false, 0xDDE0E8);
            y += self.s(32);
        }
        let mut bx = x;
        if let Some(w) = self.coming(&i.id) {
            let side = self.s(80);
            self.draw_gauge(c, rect(x, r.y + self.s(230), side, side), &w);
            bx += side + self.s(18);
        }
        self.draw_action(c, n, rect(bx, r.y + self.s(244), self.s(300), self.s(52)), false);
        r.bottom()
    }

    fn draw_cards(&mut self, c: &mut Canvas, r: Rect, which: &[usize]) -> i32 {
        let g = self.s(20);
        let cols = if r.w >= self.s(980) { 2 } else { 1 };
        let (w, h) = ((r.w - g * (cols - 1)) / cols, self.s(108));
        for (k, &n) in which.iter().enumerate() {
            let k = k as i32;
            let b = rect(r.x + k % cols * (w + g), r.y + k / cols * (h + self.s(14)), w, h);
            if b.and(c.clip).h <= 0 {
                continue;
            }
            let i = self.apps.items[n].clone();
            c.round(b, self.s(18), if self.held(Act::App(n)) { FIELD } else { CARD });
            self.hit(c, b, Act::App(n));
            let side = self.s(72);
            self.draw_icon(c, &i, b.x + g, b.y + (h - side) / 2, side);
            let x = b.x + g + side + self.s(18);
            let end = if let Some(w) = self.coming(&i.id) {
                // (Stop is on its page: no room here.)
                let side = self.s(80);
                let at = rect(b.right() - g - side, b.y + (h - side) / 2, side, side);
                self.draw_gauge(c, at, &w);
                at.x
            } else {
                self.draw_action(c, n, rect(b.right() - g - self.s(230), b.y + (h - self.s(52)) / 2, self.s(230), self.s(52)), true)
            };
            let room = end - x - self.s(16);
            c.line(rect(x, b.y + self.s(24), room, self.s(30)), &i.name, self.s(23), true, TEXT);
            let (line, ink) = self.under_name(&i);
            c.line(rect(x, b.y + self.s(56), room, self.s(28)), &line, self.s(21), false, ink);
        }
        r.y + (which.len() as i32 + cols - 1) / cols * (h + self.s(14))
    }

    /// What stands under an app's name: what it is, or what is the matter with it.
    fn under_name(&self, i: &Item) -> (String, u32) {
        if let Some(e) = self.errors.get(&i.id) {
            return (e.clone(), RED);
        }
        match self.coming(&i.id) {
            Some(w) => (short(&w), DIM),
            None if !i.obstacle.is_empty() && !i.here.is_empty() && i.newer => (i.obstacle.clone(), DIM),
            None => (i.line.clone(), DIM),
        }
    }

    fn action(&self, n: usize) -> Button {
        let i = &self.apps.items[n];
        let b = |t: &str, strong, act| Button { text: t.into(), strong, act };
        if self.fetch.app(&i.id).is_some() {
            b("Stop", false, Act::Stop(n))
        } else if i.can_update() {
            b("Update", true, Act::Main(n))
        } else if i.can_install() {
            b("Install", true, Act::Main(n))
        } else if i.here.is_empty() {
            b(&i.obstacle, false, Act::Nothing)
        } else if i.addon {
            b("Installed", false, Act::Nothing)
        } else {
            b("Open", false, Act::Main(n))
        }
    }

    /// The button of app `n` in `r`, at its right or left end. Returns where it starts.
    fn draw_action(&mut self, c: &mut Canvas, n: usize, r: Rect, right: bool) -> i32 {
        let b = self.action(n);
        if b.act == Act::Nothing {
            // (No button: why it can't be had.)
            let w = c.fonts.width(&b.text, self.s(21), false);
            c.line(rect(if right { r.right() - w } else { r.x }, r.y, w + 1, r.h), &b.text, self.s(21), false, DIM);
            return r.right() - w;
        }
        let w = (c.fonts.width(&b.text, self.s(22), true) + self.s(56)).max(self.s(128));
        let at = rect(if right { r.right() - w } else { r.x }, r.y, w, r.h);
        self.button(c, at, &b);
        at.x
    }

    fn button(&mut self, c: &mut Canvas, r: Rect, b: &Button) {
        let fill = match (b.strong, self.held(b.act)) {
            (true, false) => ACCENT,
            (true, true) => 0x2A66A8,
            (false, false) => GREY,
            (false, true) => 0x454B58,
        };
        c.round(r, r.h / 2, fill);
        c.centred(r, &b.text, self.s(22), true, if b.strong { WHITE } else { TEXT });
        self.hit(c, r.inset(-self.s(4)), b.act);
    }

    // ---- the page of an app ----

    fn draw_page(&mut self, c: &mut Canvas, r: Rect, n: usize) -> i32 {
        let i = self.apps.items[n].clone();
        let from = PAGES[self.page as usize].0;
        let b = rect(r.x - self.s(8), r.y - self.s(8), c.fonts.width(from, self.s(23), false) + self.s(56), self.s(44));
        c.icon(rect(b.x, b.y, self.s(42), b.h), Icon::Back, self.s(24), DIM);
        c.line(rect(b.x + self.s(44), b.y, b.w, b.h), from, self.s(23), false, DIM);
        self.hit(c, b, Act::Leave);
        let y = r.y + self.s(44);
        let side = self.s(124);
        self.draw_icon(c, &i, r.x, y, side);
        let x = r.x + side + self.s(26);
        // The button and what goes with it.
        let mut start = self.draw_action(c, n, rect(r.right() - self.s(300), y + self.s(18), self.s(300), self.s(52)), true);
        if i.remove && self.fetch.app(&i.id).is_none() {
            let w = c.fonts.width("Remove", self.s(22), true) + self.s(56);
            start -= w + self.s(14);
            self.button(c, rect(start, y + self.s(18), w, self.s(52)), &Button { text: "Remove".into(), strong: false, act: Act::Remove(n) });
        }
        // (What it needs comes with it.)
        let also = self.apps.items.iter().find(|o| !i.needs.is_empty() && o.id == i.needs).map_or((0, 0), |o| (o.size, o.room));
        let note = match self.fetch.app(&i.id) {
            Some(_) => String::new(),
            None if i.can_update() => format!("{}, you have {}", model::size(i.size), i.here),
            None if i.can_install() && i.room > 0 => format!("{} to download, {} on the drive", model::size(i.size + also.0), model::size(i.room + also.1)),
            None if i.can_install() => model::size(i.size + also.0),
            None if !i.here.is_empty() && i.newer => i.obstacle.clone(),
            None if !i.here.is_empty() => format!("You have {}", i.here),
            None => String::new(),
        };
        // (Beside a long note there is no room for the signature's line: the size alone then.)
        let signed = self.s(36) + c.fonts.width("Signed for Zarus OS", self.s(21), false);
        let mut nw = c.fonts.width(&note, self.s(20), false);
        let note = if x + signed + nw + self.s(20) > r.right() { note.split(',').next().unwrap_or("") } else { &note };
        nw = nw.min(c.fonts.width(note, self.s(20), false));
        c.right_text(rect(r.x, y + self.s(78), r.w, self.s(28)), note, self.s(20), false, DIM);
        let room = start - x - self.s(20);
        c.line(rect(x, y + self.s(6), room, self.s(44)), &i.name, self.s(36), true, TEXT);
        c.line(rect(x, y + self.s(50), room, self.s(30)), &i.line, self.s(23), false, DIM);
        let mark = rect(x, y + self.s(88), self.s(28), self.s(30));
        c.icon(mark, Icon::Shield, self.s(26), GREEN);
        c.icon(mark, Icon::Check, self.s(13), GREEN);
        c.line(rect(x + self.s(36), mark.y, r.right() - nw - x - self.s(50), mark.h), "Signed for Zarus OS", self.s(21), false, GREEN);
        let mut y = y + side + self.s(22);
        if let Some(e) = self.errors.get(&i.id).cloned() {
            c.line(rect(r.x, y, r.w, self.s(30)), &e, self.s(22), false, RED);
            y += self.s(46);
        }
        if let Some(w) = self.coming(&i.id) {
            y = self.draw_coming(c, rect(r.x, y, r.w, self.s(124)), &i, &w) + self.s(24);
        }
        y = self.draw_shots(c, rect(r.x, y, r.w, self.s(290)), &i);
        for t in &i.about {
            for l in c.fonts.wrap(t, self.s(22), false, r.w) {
                c.text(r.x, y, &l, self.s(22), false, TEXT);
                y += self.s(32);
            }
            y += self.s(12);
        }
        y += self.s(8);
        // What is new, and the facts.
        let g = self.s(20);
        let two = r.w >= self.s(900);
        let w = if two { (r.w - g) / 2 } else { r.w };
        let pad = self.s(24);
        let mut news: Vec<String> = vec![];
        for t in &i.news {
            news.extend(c.fonts.wrap(t, self.s(21), false, w - 2 * pad));
        }
        let facts: Vec<(&str, String)> = [
            ("Version", i.version.clone()),
            ("Works with", if i.system.is_empty() { String::new() } else { format!("Zarus OS {} or newer", i.system) }),
            ("Made by", i.by.clone()),
            ("May use", i.uses.clone()),
            ("Internet", i.internet.clone()),
            ("Licence", i.licence.clone()),
            ("Code", i.code.trim_start_matches("https://").into()),
        ]
        .into_iter()
        .filter(|f| !f.1.is_empty())
        .collect();
        let (nh, fh) = (self.s(80) + news.len() as i32 * self.s(33), self.s(36) + facts.len() as i32 * self.s(38));
        let (nb, fb) = if two { (rect(r.x, y, w, nh.max(fh)), rect(r.x + w + g, y, w, nh.max(fh))) } else { (rect(r.x, y, w, nh), rect(r.x, y + nh + g, w, fh)) };
        c.round(nb, self.s(18), CARD);
        c.line(rect(nb.x + pad, nb.y + self.s(18), w - 2 * pad, self.s(32)), &format!("New in {}", i.version), self.s(23), true, TEXT);
        for (k, l) in news.iter().enumerate() {
            c.text(nb.x + pad, nb.y + self.s(58) + k as i32 * self.s(33), l, self.s(21), false, TEXT);
        }
        c.round(fb, self.s(18), CARD);
        for (k, (name, v)) in facts.iter().enumerate() {
            let l = rect(fb.x + pad, fb.y + self.s(18) + k as i32 * self.s(38), w - 2 * pad, self.s(38));
            c.line(l, name, self.s(21), false, DIM);
            let v = c.fonts.fit(v, self.s(21), false, l.w - self.s(150));
            c.right_text(l, &v, self.s(21), false, TEXT);
        }
        nb.bottom().max(fb.bottom())
    }

    /// On an app's page while it comes: how far it is, and what is being fetched.
    fn draw_coming(&mut self, c: &mut Canvas, r: Rect, i: &Item, w: &Coming) -> i32 {
        c.round(r, self.s(18), CARD);
        let pad = self.s(24);
        let what = match w {
            _ if w.size == 0 => "Waiting for the others...".into(),
            _ if w.checks => format!("Checking {}...", w.name),
            _ => format!("Downloading {}", w.name),
        };
        // (In a narrow window what matters most stays: which part, and how much.)
        let pw = self.s(90);
        let room = r.w - 2 * pad;
        let what = match w.step {
            1 | 2 if w.size > 0 => {
                let long = format!("{what} ({} of 2)", w.step);
                if c.fonts.width(&long, self.s(24), true) <= room - pw { long } else { format!("{} ({} of 2)", w.name, w.step) }
            }
            _ => what,
        };
        let left = self.time_left(w).filter(|_| !w.checks).map_or(String::new(), |t| format!(", {t}"));
        let much = if w.size > 0 { format!("{}{left}", amount(w.at, w.size)) } else { String::new() };
        let why = match w.step {
            1 => format!("{} needs it, and comes right after.", i.name),
            _ => String::new(),
        };
        let both = [&*much, &*why].into_iter().filter(|t| !t.is_empty()).collect::<Vec<_>>().join(". ");
        let under = if much.is_empty() || c.fonts.width(&both, self.s(21), false) <= room { both } else { much };
        c.line(rect(r.x + pad, r.y + self.s(16), room - pw, self.s(32)), &what, self.s(24), true, TEXT);
        c.right_text(rect(r.x, r.y + self.s(16), r.w - pad, self.s(32)), &format!("{}%", w.percent()), self.s(26), true, TEXT);
        let bar = rect(r.x + pad, r.y + self.s(58), room, self.s(14));
        c.round(bar, bar.h / 2, GREY);
        let bw = (bar.w as u64 * w.at.min(w.size) / w.size.max(1)) as i32;
        if bw > 0 {
            c.round(rect(bar.x, bar.y, bw.max(bar.h), bar.h), bar.h / 2, ACCENT);
        }
        c.line(rect(bar.x, bar.bottom() + self.s(9), bar.w, self.s(30)), &under, self.s(21), false, DIM);
        r.bottom()
    }

    /// A ring that fills, with the percentage in its centre.
    fn draw_gauge(&mut self, c: &mut Canvas, r: Rect, w: &Coming) {
        let thick = (r.w as f32 * 0.09).max(4.0);
        let part = if w.size == 0 { 0.0 } else { w.at.min(w.size) as f32 / w.size as f32 };
        arc(c, r, thick, 1.0, GREY);
        if part > 0.0 {
            arc(c, r, thick, part, ACCENT);
        }
        let t = if w.size == 0 { "...".into() } else { format!("{}%", w.percent()) };
        c.centred(r, &t, r.w * 27 / 100, true, TEXT);
    }

    fn draw_shots(&mut self, c: &mut Canvas, r: Rect, i: &Item) -> i32 {
        // (Those that didn't come leave no hole.)
        let all: Vec<String> = i.shots.iter().map(|s| s.url.clone()).filter(|u| !matches!(self.large.get(u), Some(None))).collect();
        if all.is_empty() {
            return r.y;
        }
        let (w, g) = (r.h * 8 / 5, self.s(16));
        self.shots_max = (all.len() as i32 * (w + g) - g - r.w).max(0);
        self.shots = self.shots.min(self.shots_max);
        let was = c.clip;
        c.clip = rect(r.x, r.y, was.right() - r.x, r.h).and(was);
        for (k, url) in all.iter().enumerate() {
            let b = rect(r.x + k as i32 * (w + g) - self.shots, r.y, w, r.h);
            if b.and(c.clip).w <= 0 {
                continue;
            }
            if let Some(p) = self.shot(url, w, r.h) {
                pics::draw(c, p, b, 0);
                c.trim(b, self.s(14), BG);
            } else {
                c.round(b, self.s(14), CARD);
            }
        }
        self.hit(c, rect(r.x, r.y, was.right() - r.x, r.h), Act::Shots);
        c.clip = was;
        r.bottom() + self.s(24)
    }

    // ---- updates ----

    fn draw_updates(&mut self, c: &mut Canvas, r: Rect) -> i32 {
        let ready: Vec<usize> = (0..self.apps.items.len()).filter(|&n| self.apps.items[n].can_update()).collect();
        let lately: Vec<usize> = (0..self.apps.items.len()).filter(|&n| !self.apps.items[n].back.is_empty() && !ready.contains(&n)).collect();
        if ready.iter().any(|&n| self.fetch.app(&self.apps.items[n].id).is_none()) {
            let w = c.fonts.width("Update all", self.s(22), true) + self.s(56);
            self.button(c, rect(r.right() - w, r.y, w, self.s(52)), &Button { text: "Update all".into(), strong: true, act: Act::UpdateAll });
        }
        c.text(r.x, r.y + self.s(6), "Updates", self.s(36), true, TEXT);
        let mut y = r.y + self.s(56);
        let (t, ink) = if self.fetch.list_coming() {
            ("Looking for updates...".into(), DIM)
        } else if let Some(e) = self.errors.get("") {
            (e.clone(), RED)
        } else {
            (format!("Checked today at {}. List of {}.", self.checked, model::day(&self.apps.date)), DIM)
        };
        let end = c.text(r.x, y, &t, self.s(23), false, ink);
        if !self.fetch.list_coming() {
            let b = rect(end + self.s(14), y - self.s(8), c.fonts.width("Check again", self.s(23), false) + self.s(20), self.s(44));
            c.line(rect(b.x + self.s(10), b.y, b.w, b.h), "Check again", self.s(23), false, 0x5AA9FF);
            self.hit(c, b, Act::Check);
        }
        y += self.s(60);
        for (name, rows, back) in [("Ready", &ready, false), ("Updated lately", &lately, true)] {
            if rows.is_empty() {
                continue;
            }
            c.text(r.x, y, name, self.s(27), true, TEXT);
            y = self.draw_rows(c, rect(r.x, y + self.s(46), r.w, self.s(116)), rows, back) + self.s(30);
        }
        if ready.is_empty() && !self.fetch.list_coming() && self.errors.get("").is_none() {
            c.text(r.x, y, "Everything is up to date.", self.s(23), false, TEXT);
            y += self.s(40);
        }
        y
    }

    /// Rows of one card, each `r.h` high.
    fn draw_rows(&mut self, c: &mut Canvas, r: Rect, which: &[usize], back: bool) -> i32 {
        c.round(rect(r.x, r.y, r.w, r.h * which.len() as i32), self.s(18), CARD);
        for (k, &n) in which.iter().enumerate() {
            let b = rect(r.x, r.y + k as i32 * r.h, r.w, r.h);
            let i = self.apps.items[n].clone();
            if k > 0 {
                c.fill(rect(b.x, b.y, b.w, 1), EDGE);
            }
            self.hit(c, b, Act::App(n));
            let (g, side) = (self.s(22), self.s(76));
            self.draw_icon(c, &i, b.x + g, b.y + (b.h - side) / 2, side);
            let bh = self.s(52);
            let place = rect(b.right() - g - self.s(300), b.y + (b.h - bh) / 2, self.s(300), bh);
            let end = if back {
                let t = format!("Back to {}", i.back);
                let w = c.fonts.width(&t, self.s(22), true) + self.s(56);
                self.button(c, rect(place.right() - w, place.y, w, bh), &Button { text: t, strong: false, act: Act::Before(n) });
                place.right() - w
            } else {
                let at = self.draw_action(c, n, place, true);
                match self.coming(&i.id) {
                    Some(w) => {
                        let side = self.s(84);
                        let r = rect(at - side - self.s(20), b.y + (b.h - side) / 2, side, side);
                        self.draw_gauge(c, r, &w);
                        r.x
                    }
                    None => at,
                }
            };
            let x = b.x + g + side + self.s(18);
            let room = end - x - self.s(18);
            let coming = self.coming(&i.id);
            let news = i.news.first().map(|t| format!("{}. ", t.trim_end_matches('.'))).unwrap_or_default();
            let (t, ink) = match self.errors.get(&i.id) {
                Some(e) => (e.clone(), RED),
                None if coming.is_some() => (coming.as_ref().map_or(String::new(), short), DIM),
                None if back && i.waits() => (format!("{} is still open as {}. Close it and open it again for {}.", i.name, i.runs, i.here), DIM),
                None if !back && !i.runs.is_empty() => (format!("{news}{} is open, so it updates when you close it.", i.name), DIM),
                None => (news, DIM),
            };
            let ty = b.y + if t.is_empty() { self.s(44) } else { self.s(27) };
            let at = c.text(x, ty, &i.name, self.s(23), true, TEXT) + self.s(8);
            let v = if back { format!("{}, {}", i.here, model::day(&i.when)) } else { format!("{} to {}", i.here, i.version) };
            c.line(rect(at, ty, x + room - at, self.s(28)), &v, self.s(20), false, DIM);
            c.line(rect(x, b.y + self.s(60), room, self.s(28)), &t, self.s(20), false, ink);
        }
        r.y + r.h * which.len() as i32
    }

    fn draw_found(&mut self, c: &mut Canvas, r: Rect) -> i32 {
        let words = self.search.to_string();
        let found: Vec<usize> = (0..self.apps.items.len()).filter(|&n| self.apps.items[n].fits(&words)).collect();
        let y = self.title(c, r, if found.is_empty() { "Nothing found" } else { "Found" });
        if found.is_empty() {
            c.line(rect(r.x, y, r.w, self.s(30)), &format!("There is no app for \"{}\" in zStore yet.", words.trim()), self.s(23), false, DIM);
            return y + self.s(40);
        }
        self.draw_cards(c, rect(r.x, y, r.w, 0), &found)
    }

    // ---- over the window ----

    fn draw_sheet(&mut self, c: &mut Canvas, all: Rect) {
        let Some(d) = &self.sheet else { return };
        let (title, text, remove) = (d.title.clone(), d.text.clone(), d.remove);
        let w = self.s(640).min(all.w - self.s(40));
        let pad = self.s(34);
        let lines: Vec<Vec<String>> = text.iter().map(|t| c.fonts.wrap(t, self.s(22), false, w - 2 * pad)).collect();
        let h = self.s(200) + lines.iter().map(|l| l.len() as i32 * self.s(31) + self.s(12)).sum::<i32>();
        let b = rect(all.x + (all.w - w) / 2, all.y + (all.h - h) / 2, w, h);
        self.hits.push((all, Act::Nothing));
        c.round(b, self.s(24), 0x262A34);
        let m = rect(b.x + pad, b.y + self.s(32), self.s(44), self.s(44));
        c.round_a(m, m.h / 2, 0xFF9F0A, 256);
        c.centred(m, if remove { "?" } else { "!" }, self.s(28), true, WHITE);
        c.line(rect(m.right() + self.s(16), m.y, w - 2 * pad - self.s(60), m.h), &title, self.s(27), true, TEXT);
        let mut y = m.bottom() + self.s(20);
        for l in lines {
            for t in l {
                c.text(b.x + pad, y, &t, self.s(22), false, TEXT);
                y += self.s(31);
            }
            y += self.s(12);
        }
        let bw = (w - 2 * pad - self.s(16)) / 2;
        let by = b.bottom() - self.s(32) - self.s(52);
        self.button(c, rect(b.x + pad, by, bw, self.s(52)), &Button { text: if remove { "Keep it" } else { "Close" }.into(), strong: false, act: Act::Close });
        let go = if remove { ("Remove", Act::Gone) } else { ("Download again", Act::Again) };
        self.button(c, rect(b.right() - pad - bw, by, bw, self.s(52)), &Button { text: go.0.into(), strong: true, act: go.1 });
    }

    fn draw_keys(&mut self, c: &mut Canvas, r: Rect) {
        c.fill(r, 0x171A22);
        self.hits.push((r, Act::Nothing));
        let g = self.s(8);
        for (b, k, cap) in keys::keys(r, self.keys_page, self.shift, g) {
            let act = Act::Key(k);
            let on = self.press.as_ref().is_some_and(|p| p.act == act) || k == Key::Shift && self.shift || k == Key::Enter;
            c.round(b, self.s(10), if on { ACCENT } else if matches!(k, Key::Char(_)) { 0x3A404F } else { 0x272C38 });
            match cap {
                Cap::Letter(ch) => c.centred(b, ch.encode_utf8(&mut [0; 4]), self.s(25), false, WHITE),
                Cap::Word(t) => c.centred(b, t, self.s(21), false, 0xB9BECA),
                Cap::Icon(i) => c.icon(b, i, self.s(26), WHITE),
            }
            // No gaps between keys for a finger to fall in.
            self.hits.push((rect(b.x - g / 2, b.y - g / 2, b.w + g, b.h + g), act));
        }
    }

    // ---- icons and pictures ----

    fn wanted_icons(&mut self, host: &mut dyn Host) {
        for i in &self.apps.items {
            for v in [72, 76, 104, 124] {
                let side = v * self.short / 1200;
                self.icons.entry((i.id.clone(), side)).or_insert_with(|| host.icon(&i.id, side));
            }
        }
    }

    fn draw_icon(&mut self, c: &mut Canvas, i: &Item, x: i32, y: i32, side: i32) {
        if let Some(Some(px)) = self.icons.get(&(i.id.clone(), side)) {
            return pics::icon(c, px, side, x, y);
        }
        // An app this system has no icon for: its first letter.
        let r = rect(x, y, side, side);
        c.round_a(r, side * 22 / 100, 0x5B6B8C, 256);
        c.centred(r, &i.name.chars().take(1).collect::<String>(), side / 2, true, WHITE);
    }

    /// The picture at `url`, `w` x `h`, if it is here.
    fn shot(&mut self, url: &str, w: i32, h: i32) -> Option<&Pic> {
        let large = self.large.get(url)?.as_ref()?;
        if self.small.len() > 40 {
            self.small.clear();
        }
        Some(self.small.entry((url.into(), w, h)).or_insert_with(|| pics::fit(large, w as usize, h as usize)))
    }
}

/// Under an app's name while it comes: "Downloading, 1.1 of 1.7 MB".
fn short(w: &Coming) -> String {
    match w {
        _ if w.size == 0 => "Waiting for the others...".into(),
        _ if w.checks => "Checking...".into(),
        _ if w.step == 1 => format!("{} first (1 of 2)", w.name),
        _ => format!("Downloading, {}", amount(w.at, w.size)),
    }
}

/// "1.1 of 1.7 MB".
fn amount(at: u64, size: u64) -> String {
    let (a, b) = (model::size(at), model::size(size));
    let a = if a.ends_with(&b[b.len() - 2..]) { a[..a.len() - 3].to_string() } else { a };
    format!("{a} of {b}")
}

/// A ring just inside `r`, `thick` wide, drawn clockwise from the top for `part` of its round,
/// with round ends.
fn arc(c: &mut Canvas, r: Rect, thick: f32, part: f32, ink: u32) {
    let ink = crate::look::paper(ink);
    let (cx, cy) = (r.w as f32 / 2.0, r.h as f32 / 2.0);
    let mid = cx - thick / 2.0;
    let turn = part * core::f32::consts::TAU;
    let (ex, ey) = (cx + mid * turn.sin(), cy - mid * turn.cos());
    for j in 0..r.h {
        for i in 0..r.w {
            let (x, y) = (i as f32 + 0.5, j as f32 + 0.5);
            let (dx, dy) = (x - cx, y - cy);
            let far = (dx * dx + dy * dy).sqrt();
            // How far outside the ring: of its round, or of an end.
            let mut out = (far - mid).abs();
            if out > thick / 2.0 + 1.0 {
                continue;
            }
            let mut at = dx.atan2(-dy);
            if at < 0.0 {
                at += core::f32::consts::TAU;
            }
            if part < 1.0 && at > turn {
                let end = |ax: f32, ay: f32| ((x - ax) * (x - ax) + (y - ay) * (y - ay)).sqrt();
                out = end(cx, cy - mid).min(end(ex, ey));
            }
            let cover = (thick / 2.0 - out + 0.5).clamp(0.0, 1.0);
            c.wash(rect(r.x + i, r.y + j, 1, 1), ink, (cover * 256.0) as u32);
        }
    }
}
