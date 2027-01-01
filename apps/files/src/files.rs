//! What the kernel said about the open folder and all around it (its src/files.rs keeps it),
//! and what it can be asked to do there.

use crate::host::{self, Op};
use alloc::format;
use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec::Vec;
use lzapp::files::{Binned, DIR, TEXT, Told, View};
use lzcommon::pictures;
use spin::Mutex;

#[path = "../../../src/fileitem.rs"]
#[allow(dead_code)]
mod fileitem;
pub use fileitem::{Item, SortBy, installable};
pub use lzapp::files::Place;
pub use lzcommon::pictures::size_text;

/// Most tabs (src/files.rs says so too).
pub const MAX_TABS: usize = 8;

/// The folder, as last heard of.
#[derive(Default)]
pub struct Seen {
    /// (`items` and the other side's are taken out, into those below.)
    pub v: View,
    pub items: Vec<Item>,
    texts: Vec<bool>,
    other: Vec<Item>,
}

fn item(i: lzapp::files::Item) -> Item {
    Item { name: i.name, dir: i.is & DIR != 0, size: i.size, first: 0, date: i.date, time: i.time }
}

static SEEN: Mutex<Option<Arc<Seen>>> = Mutex::new(None);

pub fn view() -> Arc<Seen> {
    SEEN.lock().get_or_insert_default().clone()
}

/// Ask how the folder is now. (It reads no drive.)
pub fn look() {
    // One at a time: an older answer must not come last.
    static ASKING: Mutex<()> = Mutex::new(());
    let _one = ASKING.lock();
    let Some(mut v) = host::bytes(Op::View, &[]).ok().and_then(|b| View::read(&b)) else { return };
    let texts = v.items.iter().map(|i| i.is & TEXT != 0).collect();
    let items = core::mem::take(&mut v.items).into_iter().map(item).collect();
    let other = v.other.as_mut().map(|o| core::mem::take(&mut o.items)).unwrap_or_default().into_iter().map(item).collect();
    *SEEN.lock() = Some(Arc::new(Seen { v, items, texts, other }));
}

impl Seen {
    /// The drives, which of them is open, the folder's items, and what is wrong with it.
    pub fn parts(&self) -> (&[Place], Option<usize>, &[Item], Option<&str>) {
        (&self.v.places, self.v.at.map(|a| a as usize), &self.items, self.v.error.as_deref())
    }

    /// Split view: the side that isn't in front.
    pub fn other(&self) -> Option<(&str, &[Item])> {
        self.v.other.as_ref().map(|o| (o.title.as_str(), &self.other[..]))
    }

    /// Can the Text Editor open item `k`?
    pub fn is_text(&self, k: usize) -> bool {
        self.texts.get(k) == Some(&true)
    }

    /// Do something with item `k`.
    pub fn one(&self, op: Op, k: usize) -> Result<u64, String> {
        let i = self.items.get(k).ok_or("That isn't there any more")?;
        host::ask(op, &[&self.v.folder.to_string(), &i.name])
    }

    /// Do something with items `ks`.
    pub fn with(&self, op: Op, cut: bool, ks: &[usize]) -> Result<u64, String> {
        let names: Vec<&str> = ks.iter().filter_map(|&k| self.items.get(k)).map(|i| i.name.as_str()).collect();
        send(op, &[&self.v.folder.to_string(), if cut { "1" } else { "0" }], &names)
    }
}

/// `op` for `names`.
pub fn send(op: Op, parts: &[&str], names: &[&str]) -> Result<u64, String> {
    host::send(op, parts, names.join("\0").as_bytes())
}

/// What is in the Recycle Bin (newest first), or why it can't be read.
pub fn bin() -> (Vec<crate::kernel::recycle::BinItem>, Option<String>) {
    match host::bytes(Op::Bin, &[]) {
        Ok(b) => {
            let (list, why) = <(Vec<Binned>, Option<String>)>::read(&b).unwrap_or_default();
            let it = |b: Binned| crate::kernel::recycle::BinItem { id: b.id, name: b.item.name, folder: b.folder, dir: b.item.is & DIR != 0, size: b.item.size, date: b.item.date, time: b.item.time };
            (list.into_iter().map(it).collect(), why)
        }
        Err(e) => (Vec::new(), Some(e)),
    }
}

// ---- where to go (these may read a drive: not where fingers wait) ----

fn go(op: Op, n: usize) -> bool {
    host::ask(op, &[&n.to_string()]) == Ok(1)
}

pub fn ensure_locations() {
    host::tell(Op::FindDrives, &[]);
}

pub fn refresh() {
    host::tell(Op::Drives, &[]);
}

pub fn go_home() {
    host::tell(Op::Home, &[]);
}

pub fn go_location(k: usize) -> bool {
    go(Op::Place, k)
}

pub fn go_into(k: usize) -> bool {
    view().one(Op::Into, k) == Ok(1)
}

pub fn go_up() {
    host::tell(Op::Up, &[]);
}

pub fn go_crumb(j: usize) {
    go(Op::Crumb, j);
}

/// Into folder `name` after segment `j` of the path.
pub fn go_child(j: usize, name: &str) {
    host::tell(Op::Child, &[&j.to_string(), name]);
}

pub fn go_typed(t: &str) -> Result<(), String> {
    host::ask(Op::Typed, &[t]).map(|_| ())
}

pub fn go_back() -> bool {
    go(Op::Back, 0)
}

pub fn go_forward() -> bool {
    go(Op::Forward, 0)
}

pub fn open_stick() -> bool {
    go(Op::Stick, 0)
}

/// The folders after segment `j` of the path.
pub fn crumb_children(j: usize) -> Vec<String> {
    host::bytes(Op::Children, &[&j.to_string()]).ok().and_then(|b| Told::read(&b)).unwrap_or_default()
}

pub fn new_tab() -> bool {
    go(Op::NewTab, 0)
}

pub fn switch_tab(k: usize) {
    go(Op::Tab, k);
}

pub fn step_tab(back: bool) {
    go(Op::NextTab, back as usize);
}

/// None: the one in front.
pub fn close_tab(k: Option<usize>) {
    host::tell(Op::CloseTab, &[&k.map_or(String::new(), |k| k.to_string())]);
}

pub fn toggle_split() {
    host::tell(Op::Split, &[]);
}

pub fn set_sort(by: SortBy) {
    go(Op::Sort, by as usize);
}

// ---- what is known ----

pub fn crumbs() -> Vec<String> {
    view().v.crumbs.clone()
}

/// The order, and whether it is backwards.
pub fn sort() -> (SortBy, bool) {
    let v = view();
    ([SortBy::Name, SortBy::Date, SortBy::Type, SortBy::Size][v.v.sort as usize & 3], v.v.backwards)
}

pub fn tabs() -> (Vec<String>, usize) {
    let v = view();
    (v.v.tabs.clone(), v.v.tab as usize)
}

pub fn split() -> Option<(u32, u32)> {
    view().v.split
}

// ---- a look into a file ----

pub enum Preview {
    Text(Vec<String>),
    Picture(usize, usize, Vec<u32>),
    Note(&'static str),
    Nothing,
}

const TEXTS: [&str; 14] = ["txt", "log", "md", "ini", "cfg", "conf", "inf", "json", "xml", "nsh", "csv", "rs", "py", "sh"];
/// So much of a text is read, and so many of its lines and letters are shown.
const TEXT_MAX: u64 = 16 << 10;
const LINES: usize = 60;
const LETTERS: usize = 90;

/// Item `k` of `v`. (Reads the drive.)
pub fn preview(v: &Seen, k: usize) -> Preview {
    let Some(i) = v.items.get(k).filter(|i| !i.dir) else { return Preview::Nothing };
    let ext = i.ext();
    let read = |most: u64| host::bytes(Op::Read, &[&v.v.folder.to_string(), &i.name, &format!("{most}")]);
    if TEXTS.contains(&ext.as_str()) {
        let Ok(b) = read(TEXT_MAX) else { return Preview::Note("Can't read this file") };
        let line = |l: &str| l.replace('\t', "    ").chars().filter(|c| (' '..='~').contains(c)).take(LETTERS).collect();
        return Preview::Text(String::from_utf8_lossy(&b).lines().take(LINES).map(line).collect());
    }
    if !matches!(ext.as_str(), "bmp" | "png" | "jpg" | "jpeg" | "gif") {
        return Preview::Nothing;
    }
    if i.size > pictures::FILE_MAX {
        return Preview::Note("Too big to preview");
    }
    let Ok(b) = read(pictures::FILE_MAX) else { return Preview::Note("Can't read this file") };
    match pictures::read(&ext, b) {
        Some(Ok((w, h, px))) => Preview::Picture(w, h, px),
        Some(Err(why)) => Preview::Note(why),
        None => Preview::Nothing,
    }
}
