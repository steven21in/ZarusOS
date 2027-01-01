//! Settings > Antivirus, in four tabs like the Firewall page (the owner chose this look,
//! design A, 2026-12-25): Overview (protected or not, Scan Now, the malware lists and
//! their Update Now), Scan (quick, full or one folder, with progress), Protection (the
//! switches: checking programs, the ransomware guard, notices; protected folders and
//! trusted publishers) and History (blocked files, scans, list updates).
//! The scanning is avscan.rs; the checks malscan.rs, ransom.rs and, in a program of its own, apps/scanner.

use super::*;
use crate::{avscan, listsync, malscan, ransom};
use crate::codes::avpage::{QUICK, FULL, STOP, UPDATE, CLEAR, SW_CHECK, SW_RANSOM, SW_NOTIFY, SW_DAILY, SHOW_HISTORY, DELETE, PRIVACY, FOLDER};

const FOLDERS_MAX: usize = 30;

const T_SCAN: usize = 1;
const T_PROTECTION: usize = 2;
const T_HISTORY: usize = 3;

/// The page's figures last drawn (avscan's and firewall's generation): a change redraws.
static SHOWN: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(u64::MAX);

/// Something on the page changed by itself (a scan's progress, Update Now, a block).
pub(in super::super) fn wants_redraw() -> bool {
    generation() != SHOWN.load(Ordering::Relaxed)
}

fn generation() -> u64 {
    avscan::GENERATION.load(Ordering::Relaxed).wrapping_add((crate::firewall::GENERATION.load(Ordering::Relaxed) as u64) << 32)
}

/// One line of History: a blocked file or a scan or an update, newest first.
struct Line {
    at: u64,
    pic: Pic,
    name: String,
    sub: String,
    right: String,
    color: Color,
    /// A blocked file that may still be on the disk.
    file: Option<String>,
    detail: Vec<It>,
}

fn n(v: u64) -> String {
    let s = format!("{v}");
    let mut out = String::new();
    for (k, c) in s.chars().enumerate() {
        if k > 0 && (s.len() - k) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// When something `at` seconds after start-up happened: "18:30", "yesterday 18:30",
/// "23 Dec 18:30", or "3 min after start-up" when the clock is unknown.
fn when(at: u64) -> String {
    let up = crate::time::uptime_ms() / 1000;
    let Some(now) = crate::time::local_seconds() else { return format!("{} min after start-up", at / 60) };
    let t = now - up.saturating_sub(at) as i64;
    let (day, today) = (t.div_euclid(86_400), now.div_euclid(86_400));
    let s = t.rem_euclid(86_400);
    let hm = prefs::time_text((s / 3600) as u8, (s / 60 % 60) as u8);
    match today - day {
        0 => hm,
        1 => format!("yesterday {hm}"),
        _ => {
            let (_, m, d) = crate::time::civil_from_days(day);
            format!("{d} {} {hm}", &crate::time::MONTHS[m as usize - 1][..3])
        }
    }
}

fn files_n(v: u64) -> String {
    format!("{} file{}", n(v), if v == 1 { "" } else { "s" })
}

fn duration(ms: u64) -> String {
    match ms / 1000 {
        0 => format!("{ms} ms"),
        s if s < 120 => format!("{s} s"),
        s => format!("{} min", s / 60),
    }
}

fn lines() -> Vec<Line> {
    let mut v: Vec<Line> = Vec::new();
    for b in malscan::history() {
        if b.threat.sha256 == [0; 32] {
            v.push(Line {
                at: b.at,
                pic: Pic::Symbol(23, ORANGE),
                name: String::from("Stopped by the ransomware guard"),
                sub: b.path.clone(),
                right: when(b.at),
                color: ORANGE,
                file: None,
                detail: vec![kv("Program", b.path.split(" (").next().unwrap_or(&b.path)), note(&b.path), note("It was changing many files in the protected folders, like ransomware does. It was closed and may no longer change them. Check those files in Files; a copy on your PC may be needed.")],
            });
            continue;
        }
        let file = String::from(b.path.rsplit('\\').next().unwrap_or(&b.path));
        let mut detail = vec![kv("File", file.clone()), note(&format!("\\{}", b.path)), kvc("Found", b.threat.name, RED)];
        match &b.threat.rule {
            Some(r) => detail.push(note(&format!("Matches the rule {}.", malscan::describe(r)))),
            None if b.threat.name == "EICAR test file" => detail.push(note("The harmless file made to test antivirus.")),
            None if b.threat.name == malscan::UNCHECKED => detail.push(note("The scanner stopped working twice while it checked this file. That can be a fault of the scanner, or the file was made to do it.")),
            None => detail.push(note("Its fingerprint is on the MalwareBazaar list of known malware.")),
        }
        detail.push(note(&format!("SHA-256 {}", malscan::hex(&b.threat.sha256))));
        v.push(Line { at: b.at, pic: Pic::Symbol(72, RED), name: format!("{} {file}", if b.scan { "Found" } else { "Blocked" }), sub: String::from(b.threat.name), right: when(b.at), color: RED, file: Some(b.path.clone()), detail });
    }
    for e in avscan::events() {
        let l = match &e.ev {
            avscan::Ev::Scan(kind, files, found, ms, stopped) => {
                let what = if *found > 0 { format!("{} found", plural(*found as usize, "file")) } else { String::from("nothing found") };
                let color = if *found > 0 { RED } else { GREEN };
                Line {
                    at: e.at,
                    pic: Pic::Symbol(57, color),
                    name: format!("{}{}", kind.name(), if *stopped { " (stopped)" } else { "" }),
                    sub: format!("{}, {what}", files_n(*files)),
                    right: when(e.at),
                    color,
                    file: None,
                    detail: vec![kv("Files looked at", n(*files)), kvc("Found", n(*found), color), kv("Took", duration(*ms)), note(if *stopped { "You stopped it before the end." } else { "It ran to the end." })],
                }
            }
            avscan::Ev::Lists(ok, text) => Line {
                at: e.at,
                pic: Pic::Symbol(48, if *ok { TEAL } else { ORANGE }),
                name: String::from(if *ok { "Malware lists updated" } else { "Malware list update failed" }),
                sub: text.clone(),
                right: when(e.at),
                color: if *ok { TEAL } else { ORANGE },
                file: None,
                detail: vec![note(text)],
            },
        };
        v.push(l);
    }
    v.sort_by(|a, b| b.at.cmp(&a.at));
    v
}

/// "2026-12-23 09:14" (UTC) as "23 Dec".
fn short_date(t: &str) -> String {
    let mut p = t.get(..10).unwrap_or("").split('-').skip(1);
    match (p.next().and_then(|m| m.parse::<usize>().ok()), p.next().and_then(|d| d.parse::<u32>().ok())) {
        (Some(m @ 1..=12), Some(d)) => format!("{d} {}", &crate::time::MONTHS[m - 1][..3]),
        _ => String::from(t),
    }
}

fn list_lines(f: &crate::firewall::Feed, what: &str) -> Vec<It> {
    if !f.ok {
        return vec![kvc(f.name, "not here yet", ORANGE)];
    }
    vec![kv(f.name, format!("{} {what}", n(f.entries as u64))), note(&format!("{}, {}", f.source, short_date(&f.updated)))]
}

pub(super) fn describe() -> Pg {
    SHOWN.store(generation(), Ordering::Relaxed);
    let t = tab(P_ANTIVIRUS);
    let on = malscan::ON.load(Ordering::Relaxed) != 0;
    let [files, rules] = malscan::feeds();
    let have_lists = files.ok || rules.ok;
    let scan = avscan::progress();
    let last = avscan::last_scan();
    let last_text = match &last {
        Some(avscan::Event { ev: avscan::Ev::Scan(kind, files, found, _, stopped), at }) => format!(
            "{} {}: {}, {}{}",
            kind.name(),
            when(*at),
            files_n(*files),
            if *found > 0 { format!("{} found", plural(*found as usize, "file")) } else { String::from("nothing found") },
            if *stopped { " (stopped)" } else { "" }
        ),
        _ => String::from("No scan since start-up"),
    };
    let (status, dot) = match &scan {
        Some(p) if p.counting => (format!("{}: counting files...", p.kind.name()), accent()),
        Some(p) => (format!("{}: {}%, {} of {} files", p.kind.name(), p.permille() / 10, n(p.done_files), n(p.files)), accent()),
        None if !on => (String::from("Off: programs aren't checked before they run"), RED),
        None if !have_lists => (String::from("On, but the malware lists aren't here yet: tap Update Now"), ORANGE),
        None => (format!("Protected. {last_text}"), GREEN),
    };

    let lines = lines();
    let sel = pick(P_ANTIVIRUS, lines.len());
    let rows = lines.iter().enumerate().map(|(k, l)| Row { pic: match l.pic { Pic::Symbol(s, c) => Pic::Symbol(s, c), Pic::Person(p) => Pic::Person(p) }, name: l.name.clone(), sub: l.sub.clone(), right: l.right.clone(), color: l.color, on: t == T_HISTORY && k == sel, tap: Some(Target::Set(PICK + k.min(199) as u16)) }).collect();

    let (going, update_text, failed) = crate::net::lists_status();
    let update_note = if update_text.is_empty() { String::from("They come over the internet, signed.") } else { update_text };
    let blocked = malscan::history().iter().filter(|b| b.threat.sha256 != [0; 32]).count();
    let stopped = ransom::STOPPED.load(Ordering::Relaxed) as usize;

    let progress_card = |p: &avscan::Progress| {
        let pm = p.permille();
        wide(
            "SCANNING",
            accent(),
            vec![
                kv(&p.kind.name(), if p.counting { String::from("counting files...") } else { format!("{}%", pm / 10) }),
                It::Bar(vec![(pm, accent())]),
                kv("Files", format!("{} of {}", n(p.done_files), n(p.files))),
                kvc("Found", n(p.found), if p.found > 0 { RED } else { GREEN }),
                note(&if p.now.is_empty() { String::from("Looking through the folders...") } else { format!("\\{}", p.now) }),
                It::Buttons(vec![button("Stop", Look::Red, STOP)]),
            ],
        )
    };

    let cards = match t {
        T_SCAN => {
            let mut v = Vec::new();
            if let Some(p) = &scan {
                v.push(progress_card(p));
            }
            let busy = scan.is_some();
            let go = |label: &str, code: u16| It::Buttons(if busy { Vec::new() } else { vec![button(label, Look::Blue, code)] });
            v.push(card("QUICK SCAN", GREEN, vec![note("Programs, installers, zips and scripts in Downloads, Desktop and Apps: where malware usually lands."), go("Quick scan", QUICK)]));
            v.push(card("FULL SCAN", IOS_BLUE, vec![note("Every file on the disk but Zarus OS's own. Can take a long time on a USB stick."), go("Full scan", FULL)]));
            let folders = avscan::top_folders();
            let mut f = vec![note("Every file in one folder and the folders inside it.")];
            if folders.is_empty() {
                f.push(note("No folders on the disk yet."));
            } else if !busy {
                f.push(It::Buttons(folders.iter().take(FOLDERS_MAX).enumerate().map(|(k, name)| button(name, Look::Plain, FOLDER + k as u16)).collect()));
            }
            tell_rows(Rows::ScanFolders, &folders);
            v.push(wide("SCAN A FOLDER", TEAL, f));
            v.push(wide("LAST SCAN", PURPLE, vec![note(&last_text)]));
            v
        }
        T_PROTECTION => {
            let allowed = crate::privacy::apps(crate::privacy::PROTECTED);
            let count = |m: u8| allowed.iter().filter(|a| a.mode == m).count();
            let roots = match malscan::root_count() {
                Some(r) => vec![kv("Trusted roots from your PC", n(r as u64)), note("Installers signed by a publisher these roots vouch for show \"Verified publisher\". Copied from your Windows PC with every update (`python tools/zarus.py roots` does it by hand).")],
                None => vec![kvc("Trusted roots", "none", colors::DIM), note("Without them, every installer's publisher shows as not verified. Its contents are checked all the same.")],
            };
            vec![
                card(
                    "CHECKS",
                    GREEN,
                    vec![
                        switch("Check programs", on, Target::Set(SW_CHECK)),
                        note("Every program, DLL, installer and zip before it runs, against the malware lists and pattern rules."),
                        switch("Ransomware guard", ransom::on(), Target::Set(SW_RANSOM)),
                        note("Only apps you allow may change your protected folders, and an app scrambling files is stopped."),
                        switch("Tell me when blocked", avscan::NOTIFY.load(Ordering::Relaxed) != 0, Target::Set(SW_NOTIFY)),
                    ],
                ),
                card(
                    "PROTECTED FOLDERS",
                    ORANGE,
                    vec![note(&ransom::folder_list()), kv("Apps allowed to change them", n(count(crate::privacy::ALWAYS) as u64)), kv("Apps refused", n(count(crate::privacy::DENIED) as u64)), It::Buttons(vec![button("Choose apps in Privacy", Look::Plain, PRIVACY)])],
                ),
                card("TRUSTED PUBLISHERS", IOS_BLUE, roots),
            ]
        }
        T_HISTORY => match lines.get(sel) {
            Some(l) => {
                let mut items = l.detail.clone_items();
                items.insert(0, kv("When", l.right.clone()));
                if l.file.is_some() {
                    items.push(It::Buttons(vec![button("Delete the file", Look::Red, DELETE)]));
                }
                vec![wide(&l.name.to_uppercase(), l.color, items), wide("HISTORY", PURPLE, vec![note("Since start-up: files blocked or found, scans and list updates."), It::Buttons(vec![button("Clear history", Look::Plain, CLEAR)])])]
            }
            None => vec![wide("HISTORY", PURPLE, vec![note("Nothing yet since start-up. Blocked files, scans and list updates appear on the left.")])],
        },
        _ => {
            let mut v = Vec::new();
            let (title, color) = match () {
                _ if !on => ("NOT PROTECTED", RED),
                _ if !have_lists => ("PROTECTED, WITHOUT LISTS", ORANGE),
                _ => ("PROTECTED", GREEN),
            };
            match &scan {
                Some(p) => v.push(progress_card(p)),
                None => v.push(wide(
                    title,
                    color,
                    vec![
                        kv("Last scan", last_text.clone()),
                        It::Buttons(vec![button("Scan Now", Look::Blue, QUICK), button("Full scan", Look::Plain, FULL)]),
                    ],
                )),
            }
            let mut lists = list_lines(&files, "malware files");
            lists.extend(list_lines(&rules, "rules"));
            lists.push(if failed { It::Note(format!("Last try: {update_note}")) } else { note(&update_note) });
            lists.push(switch("Update once a day", listsync::DAILY.load(Ordering::Relaxed) != 0, Target::Set(SW_DAILY)));
            lists.push(It::Buttons(vec![button(if going { "Updating..." } else { "Update Now" }, Look::Plain, UPDATE)]));
            v.push(card("MALWARE LISTS", TEAL, lists));
            v.push(card(
                "SINCE START-UP",
                PURPLE,
                vec![
                    kv("Files checked", n(malscan::checked())),
                    kvc("Blocked or found", plural(blocked, "file"), if blocked > 0 { RED } else { colors::TEXT }),
                    kv("Ransomware guard", if ransom::on() { "On" } else { "Off" }),
                    kv("Programs it stopped", n(stopped as u64)),
                    It::Buttons(vec![button("History", Look::Plain, SHOW_HISTORY)]),
                ],
            ));
            v
        }
    };
    Pg {
        status,
        dot: Some(dot),
        list: "History",
        note: String::from("Since start-up"),
        empty: "Nothing blocked or scanned yet.",
        rows,
        tabs: &["Overview", "Scan", "Protection", "History"],
        cards,
        ..Pg::default()
    }
}

trait CloneItems {
    fn clone_items(&self) -> Vec<It>;
}

impl CloneItems for Vec<It> {
    /// Detail lines are only text: Kv and Note.
    fn clone_items(&self) -> Vec<It> {
        self.iter()
            .filter_map(|i| match i {
                It::Kv(k, v, c) => Some(It::Kv(k.clone(), v.clone(), *c)),
                It::Note(t) => Some(It::Note(t.clone())),
                _ => None,
            })
            .collect()
    }
}
