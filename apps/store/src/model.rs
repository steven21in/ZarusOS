//! What there is, as the kernel says it (`report` in src/store.rs).

#[derive(Clone, Default, Debug, PartialEq)]
pub struct Shot {
    pub url: String,
    pub size: usize,
    pub sha256: String,
}

#[derive(Clone, Default, Debug, PartialEq)]
pub struct Item {
    pub id: String,
    pub name: String,
    pub by: String,
    pub line: String,
    pub about: Vec<String>,
    pub version: String,
    pub size: u64,
    /// The room it takes, if that is more (0: it isn't).
    pub room: u64,
    pub system: String,
    pub licence: String,
    pub code: String,
    pub uses: String,
    pub internet: String,
    pub news: Vec<String>,
    pub shots: Vec<Shot>,
    /// Why the listed version can't be installed here.
    pub obstacle: String,
    /// Not an app: there is nothing to open.
    pub addon: bool,
    /// The id of what has to be installed first ("": nothing).
    pub needs: String,
    /// The version there is ("": none), whether the listed one is newer, when it came from
    /// here, and which one "back" leads to.
    pub here: String,
    pub newer: bool,
    pub when: String,
    pub back: String,
    /// It doesn't come with the system, so it can be taken away.
    pub remove: bool,
    /// The version that is open now ("": it isn't).
    pub runs: String,
}

impl Item {
    pub fn can_update(&self) -> bool {
        self.newer && self.obstacle.is_empty() && !self.here.is_empty()
    }
    pub fn can_install(&self) -> bool {
        self.here.is_empty() && self.obstacle.is_empty()
    }
    /// It is open as an older version than the one there is.
    pub fn waits(&self) -> bool {
        !self.runs.is_empty() && self.runs != self.here
    }
    pub fn fits(&self, words: &str) -> bool {
        let all = format!("{} {} {}", self.name, self.line, self.about.join(" ")).to_lowercase();
        words.to_lowercase().split_whitespace().all(|w| all.contains(w))
    }
}

#[derive(Clone, Default, Debug, PartialEq)]
pub struct Apps {
    /// zStore has its keys.
    pub open: bool,
    pub date: String,
    pub items: Vec<Item>,
}

pub fn read(t: &str) -> Apps {
    let mut a = Apps::default();
    for l in t.lines() {
        let (k, v) = l.split_once(' ').unwrap_or((l, ""));
        let v = v.trim();
        if k == "app" {
            a.items.push(Item { id: v.into(), ..Item::default() });
            continue;
        }
        let Some(i) = a.items.last_mut() else {
            match k {
                "open" => a.open = v == "1",
                "date" => a.date = v.into(),
                _ => {}
            }
            continue;
        };
        match k {
            "name" => i.name = v.into(),
            "by" => i.by = v.into(),
            "line" => i.line = v.into(),
            "about" => i.about.push(v.into()),
            "version" => i.version = v.into(),
            "size" => i.size = v.parse().unwrap_or(0),
            "room" => i.room = v.parse().unwrap_or(0),
            "remove" => i.remove = v == "1",
            "system" => i.system = v.into(),
            "licence" => i.licence = v.into(),
            "code" => i.code = v.into(),
            "uses" => i.uses = v.into(),
            "internet" => i.internet = v.into(),
            "news" => i.news.push(v.into()),
            "obstacle" => i.obstacle = v.into(),
            "addon" => i.addon = v == "1",
            "needs" => i.needs = v.into(),
            "here" => i.here = v.into(),
            "newer" => i.newer = v == "1",
            "when" => i.when = v.into(),
            "back" => i.back = v.into(),
            "runs" => i.runs = v.into(),
            "shot" => {
                let p: Vec<&str> = v.split(' ').collect();
                if let [url, size, sha] = p[..] {
                    i.shots.push(Shot { url: url.into(), size: size.parse().unwrap_or(0), sha256: sha.into() });
                }
            }
            _ => {}
        }
    }
    a
}

/// "1.7 MB".
pub fn size(n: u64) -> String {
    match n {
        100_000_000.. => format!("{} MB", (n + 500_000) / 1_000_000),
        0..100_000 => format!("{} KB", n.div_ceil(1000)),
        _ => format!("{}.{} MB", (n + 50_000) / 1_000_000, (n + 50_000) / 100_000 % 10),
    }
}

/// "2026-12-30 ..." as "30 Dec 2026".
pub fn day(t: &str) -> String {
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let mut p = t.split([' ', '-']);
    let (y, m, d) = (p.next().unwrap_or(""), p.next().and_then(|m| m.parse::<usize>().ok()), p.next().and_then(|d| d.parse::<u32>().ok()));
    match (m.and_then(|m| MONTHS.get(m.wrapping_sub(1))), d) {
        (Some(m), Some(d)) => format!("{d} {m} {y}"),
        _ => t.into(),
    }
}
