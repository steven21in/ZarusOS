//! Settings > Apps: the App Manager, laid out like Windows 11's "Installed apps"
//! (approved mockups A, B, C): every app, built in and installed, with search, sort,
//! filter, list or grid, a "..." menu on each (Open, Advanced options, Uninstall),
//! Select mode to uninstall several at once, and an Advanced options page per
//! program (permissions, firewall, storage with Reset, Terminate, Uninstall).
//!
//! The page is drawn by SETTINGS.EXE (apps/settings); here are the list it shows (`lists`)
//! and what a tap does. Installed programs come from `crate::install` (their install records); the list
//! and the folder sizes are read on their own thread, never while drawing.

use super::*;
use crate::install::{App, Rec, State};
use super::codes::apppage::{SEARCH, SORT, FILTER, VIEW_LIST, VIEW_GRID, SELECT, REMOVE, CLEAR, K_DEL, K_SPACE, K_KEY, ROW, MORE, M_OPEN, M_ADV, M_REMOVE, M_BG, A_RULES, A_RESET, A_TERM, A_REMOVE, A_OPEN};
pub(super) use super::codes::apppage::{INSTALL, SDRAG};

// The search box's on-screen keys (no physical keyboard in use).
const K_CHARS: &str = "1234567890qwertyuiopasdfghjklzxcvbnm-.";

// Touch codes, inside `Target::Set` (1000..1199 is this page's).
pub(super) const FIRST: u16 = 1000;
pub(super) const LAST: u16 = 1199;

/// The apps that come with Zarus OS (`TILES` indexes): never uninstalled.
const BUILT_IN: [usize; 16] = [10, 0, 1, 2, editapp::TILE, musicapp::TILE, videoapp::TILE, 9, 7, 3, 4, 6, 5, 8, 12, storeapp::TILE];
const SORTS: [&str; 3] = ["Name", "Size", "Date installed"];
const FILTERS: [&str; 3] = ["All apps", "Built in", "Installed programs"];

/// An installed program with its sizes: program files (bytes, files), saved data.
#[derive(Clone)]
struct Prog {
    app: App,
    bytes: u64,
    files: usize,
    data: u64,
}

/// The list as last read, and the generation it was read at.
static LIST: Mutex<(u32, Vec<Prog>)> = Mutex::new((u32::MAX, Vec::new()));
static READING: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Default)]
struct Ui {
    query: Field,
    typing: bool,
    sort: usize,
    filter: usize,
    grid: bool,
    select: bool,
    ticked: Vec<String>,
    /// The "..." menu open: entry key (see `Entry::key`).
    menu: Option<String>,
    /// The app picked in the page's list (its `Entry::key`): the A_ codes act on it.
    adv: Option<String>,
    /// Entry keys of what is on screen, in hit order.
    shown: Vec<String>,
}

/// Back to the top of the list (a new search, filter or view).
fn reset_scroll() {
    reset_list(sl::APPS);
}

static UI: Mutex<Option<Ui>> = Mutex::new(None);
fn with_ui<R>(f: impl FnOnce(&mut Ui) -> R) -> R {
    let mut g = UI.lock();
    f(g.get_or_insert_with(Ui::default))
}

fn generation() -> u32 {
    crate::install::GENERATION.load(Ordering::Relaxed)
}

/// Read the list (and sizes) again if it changed: own thread, then redraw.
fn refresh() {
    let now = generation();
    if LIST.lock().0 == now || READING.swap(true, Ordering::Relaxed) {
        return;
    }
    let _ = crate::sched::spawn(move || {
        let progs: Vec<Prog> = crate::install::installed()
            .into_iter()
            .map(|app| {
                let (bytes, files) = crate::install::folder_size(&app.dir);
                let data = app.record.iter().filter(|r| r.0 == Rec::Data).map(|r| crate::install::folder_size(&r.1).0).sum();
                Prog { app, bytes, files, data }
            })
            .collect();
        *LIST.lock() = (generation(), progs);
        READING.store(false, Ordering::Relaxed);
        redraw();
    });
}

fn redraw() {
    if view() == View::Settings {
        open_settings("");
    }
}

/// One app in the list, built in or installed.
#[derive(Clone)]
struct Entry {
    name: String,
    sub: String,
    size: u64,
    when: (u16, u16),
    icon: usize,
    color: Color,
    /// TILES index of a built-in app.
    tile: Option<usize>,
    prog: Option<Prog>,
}

impl Entry {
    fn key(&self) -> String {
        match self.tile {
            Some(t) => format!("b:{t}"),
            None => format!("p:{}", self.name),
        }
    }
}

fn entries(progs: &[Prog], ui: &Ui) -> Vec<Entry> {
    let busy = super::UNINSTALLING.lock().clone();
    let mut v: Vec<Entry> = Vec::new();
    if ui.filter != 2 {
        for &t in BUILT_IN.iter().filter(|&&t| app_there(t)) {
            v.push(Entry { name: String::from(TILES[t].title), sub: String::from("Zarus OS  -  Built in"), size: 0, when: (0, 0), icon: t, color: TILES[t].color, tile: Some(t), prog: None });
        }
    }
    if ui.filter != 1 {
        for p in progs {
            let a = &p.app;
            let mut parts: Vec<String> = Vec::new();
            if let Some(ver) = a.first(Rec::Version) {
                parts.push(String::from(ver));
            }
            if let Some(publ) = a.first(Rec::Publisher) {
                parts.push(String::from(publ));
            }
            parts.push(crate::privacy::when(a.when()));
            let sub = if busy.iter().any(|n| n.eq_ignore_ascii_case(&a.name)) {
                String::from("Uninstalling...")
            } else {
                match a.state {
                    State::Installing => String::from("Install didn't finish: uninstall it to clean up"),
                    State::Incomplete => String::from("Last uninstall left something: try again"),
                    State::Ok => parts.join("  -  "),
                }
            };
            v.push(Entry { name: a.name.clone(), sub, size: p.bytes + p.data, when: a.when(), icon: 11, color: deskicons::PROGRAM_COLOR, tile: None, prog: Some(p.clone()) });
        }
    }
    let q = ui.query.trim().to_ascii_lowercase();
    if !q.is_empty() {
        v.retain(|e| e.name.to_ascii_lowercase().contains(&q) || e.sub.to_ascii_lowercase().contains(&q));
    }
    match ui.sort {
        1 => v.sort_by(|a, b| b.size.cmp(&a.size).then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()))),
        2 => v.sort_by(|a, b| (b.when.0, b.when.1).cmp(&(a.when.0, a.when.1)).then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()))),
        _ => v.sort_by_key(|e| e.name.to_ascii_lowercase()),
    }
    v
}

/// The cards of the page are about this app (its `Entry::key`): their buttons act on it.
pub(super) fn set_picked(key: Option<String>) {
    with_ui(|u| u.adv = key);
}

/// The rows of the list on the Manage tab.
pub(super) fn set_rows(keys: Vec<String>) {
    with_ui(|u| u.shown = keys);
}

/// The picked app's name in the permission lists: its .exe, or a built-in's own name.
pub(super) fn picked_exe() -> Option<String> {
    let e = entry_by_key(&with_ui(|u| u.adv.clone())?)?;
    Some(e.prog.map_or(e.name, |p| p.app.exe_name()))
}

/// Where an app can have a shortcut: (in the dock, on the desktop), and how to change it.
fn places(e: &Entry) -> Option<(bool, bool)> {
    match (e.tile, &e.prog) {
        // Pages of Settings (Wi-Fi and so on) have no icon of their own.
        (Some(t), _) if SETTINGS_PAGE_TILES.contains(&t) => None,
        (Some(t), _) => Some((deskicons::in_dock(t), deskicons::has_app(t))),
        (_, Some(p)) => Some((deskicons::program_in_dock(&p.app.name), deskicons::has_program(&p.app.name))),
        _ => None,
    }
}

/// Turn the picked app's shortcut in the dock (0) or on the desktop (1) on or off.
pub(super) fn toggle_shortcut(which: u16) {
    let Some(e) = with_ui(|u| u.adv.clone()).and_then(|k| entry_by_key(&k)) else { return };
    let Some((dock, desk)) = places(&e) else { return };
    match (e.tile, &e.prog, which) {
        (Some(t), _, 0) => deskicons::set_in_dock(t, !dock),
        (Some(t), ..) => deskicons::set_on_desktop(deskicons::Item::App(t as u8), !desk),
        (_, Some(p), 0) => deskicons::set_program_in_dock(&p.app.name, !dock),
        (_, Some(p), _) => deskicons::set_on_desktop(deskicons::Item::Program(p.app.name.clone()), !desk),
        _ => return,
    }
    dock_changed();
}

/// What the window shows of the page (`mod app_lists` in apps/settings/src/facts.rs).
pub(crate) mod lists {
    use super::*;

    pub struct Page {
        /// The search: text, caret, and where its selection starts.
        pub query: (String, usize, usize),
        pub typing: bool,
        pub sort: usize,
        pub filter: usize,
        pub grid: bool,
        pub select: bool,
        pub ticked: Vec<String>,
        pub menu: Option<String>,
    }

    pub struct Prog {
        pub dir: String,
        pub exe: String,
        pub state: State,
        pub version: Option<String>,
        pub publisher: Option<String>,
        pub data_folder: Option<String>,
        pub keys: usize,
        /// What the last uninstall couldn't remove.
        pub left: Vec<String>,
        pub bytes: u64,
        pub files: usize,
        pub data: u64,
    }

    pub struct Entry {
        pub key: String,
        pub name: String,
        pub sub: String,
        pub size: u64,
        pub when: (u16, u16),
        pub icon: usize,
        pub color: Color,
        pub prog: Option<Prog>,
        /// Has it a shortcut in the dock, and on the desktop?
        pub places: Option<(bool, bool)>,
    }

    pub fn ui() -> Page {
        let u = with_ui(|u| u.clone());
        Page { query: (String::from(&*u.query), u.query.at(), u.query.from()), typing: u.typing, sort: u.sort, filter: u.filter, grid: u.grid, select: u.select, ticked: u.ticked, menu: u.menu }
    }

    /// Whether the programs have been read, and every app (`manage`: what the Manage tab's
    /// search, sort and filter leave).
    pub fn entries(manage: bool) -> (bool, Vec<Entry>) {
        refresh();
        let (read_at, progs) = LIST.lock().clone();
        let read = read_at != u32::MAX;
        let ui = with_ui(|u| {
            // The tick boxes only hold programs that are still there.
            if read {
                u.ticked.retain(|n| progs.iter().any(|p| p.app.name.eq_ignore_ascii_case(n)));
            }
            if manage { u.clone() } else { Ui::default() }
        });
        let known = |a: &App, r: Rec| a.first(r).map(String::from);
        let shown = |e: super::Entry| Entry {
            key: e.key(),
            places: places(&e),
            prog: e.prog.map(|p| Prog {
                exe: p.app.exe_name(),
                state: p.app.state,
                version: known(&p.app, Rec::Version),
                publisher: known(&p.app, Rec::Publisher),
                data_folder: known(&p.app, Rec::Data),
                keys: p.app.count(Rec::Key),
                left: p.app.record.iter().filter(|r| r.0 == Rec::Left).take(6).map(|r| r.1.clone()).collect(),
                bytes: p.bytes,
                files: p.files,
                data: p.data,
                dir: p.app.dir,
            }),
            name: e.name,
            sub: e.sub,
            size: e.size,
            when: e.when,
            icon: e.icon,
            color: e.color,
        };
        (read, super::entries(&progs, &ui).into_iter().map(shown).collect())
    }

    /// How many are ticked, and their size.
    pub fn ticked() -> (usize, u64) {
        let ticked = with_ui(|u| u.ticked.clone());
        let l = LIST.lock();
        let on = l.1.iter().filter(|p| ticked.iter().any(|n| n.eq_ignore_ascii_case(&p.app.name)));
        on.fold((0, 0), |(n, size), p| (n + 1, size + p.bytes + p.data))
    }

    /// Does installed program `name` run now?
    pub fn running(name: &str) -> bool {
        let app = LIST.lock().1.iter().find(|p| p.app.name == name).map(|p| p.app.clone());
        app.is_some_and(|a| crate::install::running(&a))
    }
}

fn entry_by_key(key: &str) -> Option<Entry> {
    let progs = LIST.lock().1.clone();
    entries(&progs, &Ui::default()).into_iter().find(|e| e.key() == key)
}

fn open_entry(e: &Entry) {
    match e.tile {
        Some(t) => {
            let _ = crate::sched::spawn(move || demo_open(t));
        }
        None => run_program(&e.name),
    }
}

pub(super) fn tap(d: &mut Desk, code: u16) {
    let progs = LIST.lock().1.clone();
    let adv_app = with_ui(|u| u.adv.clone()).and_then(|k| progs.iter().find(|p| k.strip_prefix("p:").is_some_and(|n| p.app.name.eq_ignore_ascii_case(n))).map(|p| p.app.clone()));
    // The search box's on-screen keys.
    let typed = match code {
        K_DEL => Some(None),
        K_SPACE => Some(Some(' ')),
        c if (K_KEY..K_KEY + K_CHARS.len() as u16).contains(&c) => Some(K_CHARS.chars().nth((c - K_KEY) as usize)),
        _ => None,
    };
    if let Some(ch) = typed {
        with_ui(|u| {
            match ch {
                Some(c) => u.query.insert(c),
                None => u.query.back(),
            }
            reset_scroll();
        });
        super::draw(d);
        return;
    }
    if code == SDRAG {
        // A tap between the keys: typing goes on.
        return;
    }
    // Any tap but on the search box stops typing there (Done too).
    if code != SEARCH {
        with_ui(|u| u.typing = false);
    }
    match code {
        SEARCH => with_ui(|u| u.typing = true),
        CLEAR => with_ui(|u| {
            u.query.clear();
            reset_scroll();
        }),
        SORT => with_ui(|u| u.sort = (u.sort + 1) % SORTS.len()),
        FILTER => with_ui(|u| {
            u.filter = (u.filter + 1) % FILTERS.len();
            reset_scroll();
        }),
        VIEW_LIST | VIEW_GRID => with_ui(|u| {
            u.grid = code == VIEW_GRID;
            reset_scroll();
        }),
        SELECT => with_ui(|u| {
            u.select = !u.select;
            u.menu = None;
            if !u.select {
                u.ticked.clear();
            }
        }),
        SDRAG => return,
        REMOVE => {
            let names = with_ui(|u| u.ticked.clone());
            if names.is_empty() {
                notify(Some(winapp::TILE), "App Manager", "Tick the programs to uninstall first.");
                return;
            }
            with_ui(|u| {
                u.ticked.clear();
                u.select = false;
            });
            let _ = crate::sched::spawn(move || ask_uninstall(names));
        }
        INSTALL => {
            let _ = crate::sched::spawn(|| {
                crate::files::open_stick();
                show(View::Files);
                notify(Some(10), "Install a program", "Pick a .zip, .msix, .appx or setup .exe file, then tap Install (or long-press it).");
            });
            return;
        }
        c if (ROW..ROW + 60).contains(&c) || (MORE..MORE + 60).contains(&c) => {
            let k = (if c >= MORE { c - MORE } else { c - ROW }) as usize;
            let Some(key) = with_ui(|u| u.shown.get(k).cloned()) else { return };
            if with_ui(|u| u.select) {
                if let Some(name) = key.strip_prefix("p:") {
                    with_ui(|u| match u.ticked.iter().position(|n| n.eq_ignore_ascii_case(name)) {
                        Some(i) => {
                            u.ticked.remove(i);
                        }
                        None => u.ticked.push(String::from(name)),
                    });
                }
            } else if c >= MORE {
                // Its "...": its menu (again: closed). A tap on the row itself only
                // closes an open menu, as in Windows 11 (a scroll that ends there
                // mustn't open one).
                with_ui(|u| u.menu = if u.menu.as_deref() == Some(key.as_str()) { None } else { Some(key) });
            } else {
                with_ui(|u| u.menu = None);
            }
        }
        M_BG => with_ui(|u| u.menu = None),
        M_OPEN | M_ADV | M_REMOVE => {
            let key = with_ui(|u| u.menu.take());
            if let Some(e) = key.as_deref().and_then(entry_by_key) {
                match code {
                    M_OPEN => open_entry(&e),
                    M_ADV => {
                        let k = entries(&progs, &Ui::default()).iter().position(|x| x.key() == e.key());
                        super::setpages::show_app(k.unwrap_or(0));
                    }
                    M_REMOVE if e.prog.is_some() => {
                        let n = e.name.clone();
                        let _ = crate::sched::spawn(move || ask_uninstall(alloc::vec![n]));
                    }
                    _ => {}
                }
            }
        }
        A_OPEN => {
            if let Some(e) = with_ui(|u| u.adv.clone()).as_deref().and_then(entry_by_key) {
                open_entry(&e);
            }
            return;
        }
        A_RULES => {
            if let Some(p) = super::page_of("firewall") {
                super::set_page(p);
            }
        }
        A_RESET => {
            if let Some(a) = adv_app {
                let name = a.name.clone();
                let _ = crate::sched::spawn(move || {
                    let n2 = name.clone();
                    ask(&format!("Reset {name}?"), "Its saved data and its registry settings are deleted, as if it had just been installed. The program stays.", "Reset", move || {
                        match crate::install::reset(&n2) {
                            Ok((f, k)) => notify(Some(winapp::TILE), "Reset", &format!("{n2}: {f} saved files and {k} registry keys removed.")),
                            Err(e) => notify(Some(winapp::TILE), "Reset", &e),
                        }
                        crate::install::GENERATION.fetch_add(1, Ordering::Relaxed);
                    });
                });
            }
            return;
        }
        A_TERM => {
            if let Some(a) = adv_app {
                let n = crate::install::terminate(&a);
                notify(Some(winapp::TILE), "Terminate", &format!("{}: {n} process{} ended.", a.name, if n == 1 { "" } else { "es" }));
            }
        }
        A_REMOVE => {
            if let Some(a) = adv_app {
                let n = a.name.clone();
                let _ = crate::sched::spawn(move || ask_uninstall(alloc::vec![n]));
            }
        }
        _ => return,
    }
    super::draw(d);
}

/// A key from a physical keyboard: it types into the search box while that is on.
pub(super) fn key(key: crate::xhci::Key) -> bool {
    use crate::xhci::Key;
    if !with_ui(|u| u.typing) {
        return false;
    }
    with_ui(|u| {
        match key {
            Key::Escape => {
                u.query.clear();
                u.typing = false;
            }
            Key::Enter => u.typing = false,
            _ => drop(fieldui::press(&mut u.query, key)),
        }
        reset_scroll();
    });
    true
}

/// `settings apps search TEXT|grid|list|select|adv NAME` for tests without touch.
pub(super) fn command(args: &str) {
    let (w, rest) = args.trim().split_once(' ').unwrap_or((args.trim(), ""));
    with_ui(|u| match w {
        "search" => u.query.set(rest),
        "grid" => u.grid = true,
        "list" => u.grid = false,
        "select" => {
            u.select = true;
            if !rest.is_empty() {
                u.ticked = rest.split(',').map(|s| String::from(s.trim())).collect();
            }
        }
        "adv" => u.adv = Some(format!("p:{rest}")),
        "menu" => u.menu = Some(String::from(rest)),
        _ => {
            *u = Ui::default();
        }
    });
}
