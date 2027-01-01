//! Settings (`View::Settings`): what the pages are set to, what a tap on them does, and the
//! sheets for people, PINs and passwords.
//!
//! The window itself is a program, SETTINGS.EXE (apps/settings): it draws every page from what
//! the kernel tells it (apps/settings/src/facts.rs) and says what was tapped (codes.rs there).
//! It decides nothing: whether somebody may change something, and what is asked first, is
//! looked at here and in the files of the pages (setpages.rs, fwpage.rs, apppage.rs,
//! netapps.rs...), as if a finger had come straight from the desktop. The sheets are drawn here
//! and lie over the window, so no PIN or password goes through the program.

use super::scrolllist as sl;
use super::*;
use crate::user::applink;
use progwin::ProgWin;
use crate::user::settingscalls::wire::Take;
use alloc::collections::VecDeque;
use codes::settings::{SIDE, SEARCH, P_WIFI, P_BT, P_KEYBOARD, P_FACE, P_ABOUT, P_STORAGE, P_PRIVACY, P_FIREWALL, P_APPS, P_SOUND, P_LOOK, P_ANTIVIRUS, PW_LOW, PW_REOPEN, PW_GRACE, PV_DOT, PV_CLEAR, ACC_NAME, ACC_PERSON, ACC_ADD, ACC_GUEST, ACC_SWITCH, SG_ON, SG_SEE, LK_SET, LK_REMOVE};
pub(super) use codes::settings::{P_ACCOUNT, P_DISPLAY, P_BATTERY, P_LOCK, P_NOTICES};


#[path = "../apps/settings/src/codes.rs"]
#[allow(dead_code)]
pub(crate) mod codes;
#[path = "fwpage.rs"]
pub(crate) mod fwpage;
#[path = "apppage.rs"]
pub(crate) mod apppage;
#[path = "setpages.rs"]
pub(crate) mod setpages;
#[path = "wifipw.rs"]
mod wifipw;

pub(super) fn ask_wifi_password(ssid: &str) {
    wifipw::start(ssid);
}

pub(super) use wifipw::Purpose as TextPurpose;

/// The text sheet over the Wi-Fi / Bluetooth window (wifipw.rs).
pub(super) fn text_sheet(purpose: TextPurpose, ctx: &str, text: &str) {
    wifipw::start_text(purpose, ctx, text);
}

pub(super) fn text_sheet_open() -> bool {
    wifipw::open()
}

/// Say in the open sheet what was wrong.
pub(super) fn text_sheet_error(why: String) {
    wifipw::set_error(why);
}

/// Put it away without an answer.
pub(super) fn text_sheet_cancel() {
    wifipw::close();
}

pub(super) fn text_sheet_draw(d: &mut Desk) {
    wifipw::draw(d);
}

pub(super) fn text_sheet_key(key: crate::xhci::Key) -> bool {
    wifipw::key(key)
}

/// Page names, for the shell (`settings display`) and Spotlight.
pub(super) const NAMES: [&str; 18] = ["account", "wifi", "bluetooth", "display", "keyboard", "battery", "face", "lock", "about", "storage", "privacy", "firewall", "apps", "sound", "themes", "antivirus", "notifications", "advanced"];

pub(crate) static PAGE: AtomicU8 = AtomicU8::new(P_DISPLAY);

/// For each list of scrolllist.rs, how often it went back to its top: the program follows.
pub(crate) static RESETS: [AtomicU32; 10] = [const { AtomicU32::new(0) }; 10];

pub(crate) use super::{AUTO_BRIGHT, AUTO_ROTATE, LOCK_ON, REOPEN, WINE_SCALE};

/// A list of the window starts at its top again.
fn reset_list(id: u8) {
    RESETS[id as usize].fetch_add(1, Ordering::Relaxed);
}

// ---- the window ----

const TILE: usize = 7;

pub(crate) static WIN: ProgWin = ProgWin::new(progwin::Def {
    index: 7,
    view: View::Settings,
    tile: TILE,
    exe: "SETTINGS.EXE",
    file: crate::sysfiles::SETTINGS,
    word: "settings",
    stopped: "Settings stopped working. Everything is set as it was.",
    quit: || TAPS.lock().clear(),
    ending: crate::user::settingscalls::ended,
    put_by: || true, // (all it shows is kept here)
});

/// The menu bar's height (`Desk::bar`).
static BAR: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);
/// A sheet lies over the window as it is on the screen.
static UNDER_SHEET: AtomicBool = AtomicBool::new(false);

/// The desktop's unit of sizes, and whether the screen is a tall one. (Not from the desktop,
/// which may be waiting for the program right now.)
pub(crate) fn sizes() -> (usize, bool) {
    (BAR.load(Ordering::Relaxed), framebuffer::with_console(|c| c.height()).unwrap_or(0) >= 1000)
}

/// One of the sheets lies over the page.
pub(super) fn sheet_over() -> bool {
    let page = PAGE.load(Ordering::Relaxed);
    SHEET.lock().is_some() || (ATTEMPTS_OPEN.load(Ordering::SeqCst) && page == P_ACCOUNT) || pin_open() || wifipw::open() || (page == P_FIREWALL && fwpage::sheet_open())
}

/// The window's inside, with the sheet over it if one is open.
pub(super) fn paint(d: &mut Desk) {
    BAR.store(d.bar, Ordering::Relaxed);
    let ours = |t: &Target| matches!(t, Target::WinClose | Target::WinMin | Target::WinZoom | Target::WinDrag | Target::WinResize(_));
    d.app_hits.retain(|(_, t)| ours(t));
    let sheet = sheet_over();
    if UNDER_SHEET.swap(sheet, Ordering::Relaxed) != sheet {
        // (Behind a sheet the page doesn't follow what changes by itself.)
        WIN.send(applink::EV_FRONT, !sheet as i32);
    }
    wait_for_page();
    if !sheet {
        return WIN.draw(d);
    }
    // The dimmed window and the sheet appear together.
    framebuffer::with_console(|c| c.freeze());
    WIN.draw(d);
    d.app_hits.retain(|(_, t)| ours(t));
    if SHEET.lock().is_some() {
        draw_sheet(d);
    } else if ATTEMPTS_OPEN.load(Ordering::SeqCst) && PAGE.load(Ordering::Relaxed) == P_ACCOUNT {
        draw_attempts(d);
    } else if pin_open() {
        draw_pin_sheet(d);
    } else if wifipw::open() {
        wifipw::draw(d);
    } else {
        fwpage::draw_sheet(d, true);
    }
    let a = d.win;
    framebuffer::with_console(|c| {
        c.thaw();
        c.show_rect(a.x, a.y, a.w, a.h);
    });
}

/// The program's picture may still be of the page before: give it a moment to draw this one,
/// so that the window doesn't open with the wrong page.
fn wait_for_page() {
    let page = format!("{}", PAGE.load(Ordering::Relaxed));
    let until = time::uptime_ms() + 150;
    while WIN.link.pid() != 0 && !matches!(WIN.line("page "), p if p.is_empty() || p == page) && time::uptime_ms() < until {
        crate::sched::sleep_ms(2);
    }
}

/// Something on the page changed: the program draws it again, and a sheet that opened or
/// closed is drawn here.
pub(super) fn draw(d: &mut Desk) {
    changed();
    if sheet_over() || UNDER_SHEET.load(Ordering::Relaxed) {
        paint(d);
    }
}

/// The program looks again at everything it shows.
fn changed() {
    WIN.send(applink::EV_CHANGED, 0);
}

/// What is known of a new version changed: About shows it, and the menu has a dot for it.
pub(super) fn update_changed() {
    if view() == View::Settings {
        changed();
    }
}

/// Once more in a moment, when a command that was started has done something.
pub(super) fn changed_soon() {
    let _ = crate::sched::spawn(|| {
        crate::sched::sleep_ms(250);
        changed();
    });
}

/// It came to the front.
pub(super) fn opened() {
    WIN.send(applink::EV_FRONT, !sheet_over() as i32);
}

/// Another app is in front now.
pub(super) fn left() {
    UNDER_SHEET.store(false, Ordering::Relaxed);
    WIN.send(applink::EV_FRONT, 0);
}

/// The camera draws its picture in the window now: where, in a window of size `win`. What the
/// program shows there is only the empty card.
pub(super) fn live_spot(win: (usize, usize)) -> Option<Rect> {
    use crate::face;
    if !matches!(face::task(), face::TASK_PREVIEW | face::TASK_SETUP | face::TASK_CHECK) {
        return None;
    }
    camera_spot((0, 0)).filter(|r| r.x + r.w <= win.0 && r.y + r.h <= win.1)
}

/// Where the window has the infrared camera's picture (Face ID page), on the screen, when the
/// window's inside is `win`.
pub(super) fn camera_spot(win: (usize, usize)) -> Option<Rect> {
    if PAGE.load(Ordering::Relaxed) != P_FACE || sheet_over() {
        return None;
    }
    let l = WIN.line("camera ");
    let mut n = l.split(' ').map(|n| n.parse::<usize>());
    let mut next = || n.next()?.ok();
    Some(Rect { x: win.0 + next()?, y: win.1 + next()?, w: next()?, h: next()? })
}

// ---- what the program says ----

/// Taps on their way: what was tapped (settingscalls.rs) and its code.
static TAPS: Mutex<VecDeque<(u8, u16)>> = Mutex::new(VecDeque::new());

/// Something in the window was tapped. It is done on a thread of the kernel, one after
/// another: the program must not wait for the desktop, which may be waiting for it.
pub(crate) fn tapped(kind: u8, code: u16) {
    static BUSY: AtomicBool = AtomicBool::new(false);
    TAPS.lock().push_back((kind, code));
    if BUSY.swap(true, Ordering::SeqCst) {
        return;
    }
    let _ = crate::sched::spawn(|| loop {
        let next = TAPS.lock().pop_front();
        match next {
            Some((kind, code)) => act(kind, code),
            None => {
                BUSY.store(false, Ordering::SeqCst);
                // (One that came just now, and saw a thread at work.)
                if TAPS.lock().is_empty() || BUSY.swap(true, Ordering::SeqCst) {
                    break;
                }
            }
        }
    });
}

/// Codes of the sheets' own keys, which the program has no business with.
fn of_a_sheet(code: u16) -> bool {
    (SH_KEY..LK_SET).contains(&code) || (SH_DIGIT..SH_DIGIT + 10).contains(&code) || (AT_DONE..=AT_BG).contains(&code) || fwpage::of_sheet(code) || (wifipw::FIRST..=wifipw::LAST).contains(&code)
}

fn act(kind: u8, code: u16) {
    let mut g = DESK.lock();
    let Some(d) = g.as_mut().filter(|_| view() == View::Settings && !sheet_over()) else { return };
    let on = code != 0;
    match kind {
        0 if !of_a_sheet(code) => return tap(d, code),
        1 => {
            return match PAGE.load(Ordering::Relaxed) {
                P_WIFI => netapps::tap(d, true, code),
                P_BT | P_KEYBOARD => netapps::tap(d, false, code),
                P_FACE => faceapp::tap(d, code),
                _ => {}
            };
        }
        2 | 3 => {
            (if kind == 2 { &AUTO_BRIGHT } else { &AUTO_ROTATE }).store(on, Ordering::Relaxed);
            if on && !crate::ish::running() {
                crate::sched::spawn(crate::ish::switch_on);
            }
            if kind == 2 {
                crate::sched::spawn(save_settings);
            }
        }
        4 if code < 3 => ui::set_osk_mode(code as u8),
        5 if (100..=250).contains(&code) => {
            WINE_SCALE.store(code as u8, Ordering::Relaxed);
            crate::println!("settings: Windows programs at {code}% (dpi {})", wine_dpi());
            save_settings();
        }
        6 if crate::accounts::is_admin() => {
            if !on || PIN.lock().is_some() {
                LOCK_ON.store(on, Ordering::Relaxed);
            }
        }
        7 => {
            drop(g);
            return lock_now();
        }
        _ => return,
    }
    draw(d);
}

/// A finger on a slider of the window that is `w` wide and `h` high, `x` from its left end;
/// `lift`: it has gone. `kind` 0: the brightness, 1: timer `k`, 2: slider `k` of levels.rs.
pub(crate) fn slid(kind: u8, k: u8, lift: bool, x: i32, w: u32, h: u32) {
    let r = Rect { x: 0, y: 0, w: w.min(10_000) as usize, h: h.min(1000) as usize };
    if view() != View::Settings || sheet_over() || r.w <= r.h {
        return;
    }
    let x = x.clamp(-10_000, 20_000);
    match kind {
        0 if !lift => {
            AUTO_BRIGHT.store(false, Ordering::Relaxed);
            power::set_brightness(levels::percent_at(r, x).max(2) as u32);
        }
        1 if (k as usize) < TIMERS.len() => time_slider(k as usize, r, x, lift),
        2 => levels::slid(k, r, x, lift),
        _ => {}
    }
}

/// What the rows of a list in the window are, for the taps that say "the third".
pub(crate) fn rows(which: u8, from: &mut &[u8]) -> Option<()> {
    match which {
        0..=2 => netapps::rows(which, from)?,
        3 => {
            let (sel, names) = <(u8, Vec<String>) as Take>::take(from)?;
            setpages::privacy_rows(sel as usize, names);
        }
        4 => setpages::avpage::folder_rows(Take::take(from)?),
        5 => apppage::set_rows(Take::take(from)?),
        6 => apppage::set_picked(Take::take(from)?),
        _ => return None,
    }
    Some(())
}

/// Leaving Settings: a half-made person sheet is dropped.
pub(super) fn close_sheet() {
    *SHEET.lock() = None;
    close_pin();
}

/// A new page starts at the top of its lists.
fn reset_lists() {
    for id in [sl::SIDE, sl::CARDS, sl::FIREWALL] {
        reset_list(id);
    }
}

pub(super) fn set_page(p: u8) {
    if (p as usize) < NAMES.len() {
        PAGE.store(p, Ordering::Relaxed);
        reset_lists();
        changed();
    }
}

/// `settings add`: the New Person sheet (for testing without touch).
pub(super) fn open_add() {
    set_page(P_ACCOUNT);
    open_sheet(None);
}

pub(super) fn on_sound_page() -> bool {
    PAGE.load(Ordering::Relaxed) == P_SOUND
}

pub(super) fn page_of(name: &str) -> Option<u8> {
    if name == "wallpaper" {
        setpages::lookpage::show_wallpapers();
        return Some(P_LOOK);
    }
    if name == "graphics" {
        setpages::show_graphics();
        return Some(P_DISPLAY);
    }
    if name == "install" {
        setpages::show_partitions();
        return Some(P_STORAGE);
    }
    NAMES.iter().position(|n| *n == name).map(|p| p as u8)
}

// ---- Battery & Sleep ----

/// What each timer slider sets: dim, sleep on battery, sleep plugged in.
const TIMERS: [crate::idle::Timer; 3] = [crate::idle::Timer::Dim, crate::idle::Timer::Battery, crate::idle::Timer::Plugged];

fn steps(k: usize) -> &'static [u32] {
    if k == 0 { &crate::idle::DIM_STEPS } else { &crate::idle::SLEEP_STEPS }
}

/// A finger on slider `k`, which is `r`, at `x`: snap to the nearest stop. `lift`: save.
fn time_slider(k: usize, r: Rect, x: i32, lift: bool) {
    if lift {
        crate::sched::spawn(save_settings);
        return;
    }
    let st = steps(k);
    let span = (r.w - r.h).max(1) as i32;
    let pos = (x - r.h as i32 / 2).clamp(0, span);
    let n = st.len() as i32 - 1;
    let i = ((pos * n + span / 2) / span) as usize;
    if crate::idle::get(TIMERS[k]) != st[i] {
        crate::idle::set(TIMERS[k], st[i]);
    }
}

// ---- touch ----

/// A tap on a sidebar row or the search field.
pub(super) fn tap(d: &mut Desk, code: u16) {
    match code {
        SEARCH => {
            QUERY.lock().clear();
            crate::files::index_start(spotlight_refresh);
            d.panel_armed = None;
            d.menu = MENU_SPOTLIGHT;
            draw_panel(d);
        }
        LK_SET | LK_REMOVE => {
            let me = crate::accounts::current_account();
            open_pin_job(match (code, me.pin.is_some()) {
                (LK_REMOVE, true) => PinJob::Remove,
                (_, true) => PinJob::Change,
                _ => PinJob::Set,
            });
            draw(d);
        }
        c if (PN_KEY..LK_SET).contains(&c) => pin_tap(d, c),
        PW_REOPEN => {
            REOPEN.store(!REOPEN.load(Ordering::Relaxed), Ordering::Relaxed);
            crate::sched::spawn(save_settings);
            draw(d);
        }
        PW_LOW => {
            crate::idle::set_low_power(!crate::idle::low_power());
            crate::sched::spawn(save_settings);
            draw(d);
        }
        c if (PW_GRACE..PW_GRACE + 4).contains(&c) => {
            crate::idle::set(crate::idle::Timer::Grace, crate::idle::GRACE_STEPS[(c - PW_GRACE) as usize]);
            crate::sched::spawn(save_settings);
            draw(d);
        }
        PV_DOT => {
            crate::privacy::set_dot(!crate::privacy::DOT.load(Ordering::Relaxed));
            draw(d);
        }
        PV_CLEAR => {
            crate::privacy::clear_history();
            draw(d);
        }
        c if (setpages::FIRST..=setpages::LAST).contains(&c) => setpages::tap(d, c),
        c if (setpages::lookpage::FIRST..=setpages::lookpage::LAST).contains(&c) => setpages::lookpage::tap(d, c),
        c if (setpages::avpage::FIRST..=setpages::avpage::LAST).contains(&c) => setpages::avpage::tap(d, c),
        c if (setpages::notepage::FIRST..=setpages::notepage::LAST).contains(&c) => setpages::notepage::tap(d, c),
        c if (setpages::advpage::FIRST..=setpages::advpage::LAST).contains(&c) => setpages::advpage::tap(d, c),
        c if (fwpage::FIRST..=fwpage::LAST).contains(&c) => fwpage::tap(d, c),
        c if (apppage::FIRST..=apppage::LAST).contains(&c) => apppage::tap(d, c),
        c if (wifipw::FIRST..=wifipw::LAST).contains(&c) => wifipw::tap(d, c),
        c if c >= ACC_NAME => account_tap(d, c),
        c if c < SEARCH => {
            let p = (c - SIDE) as u8;
            if p != PAGE.load(Ordering::Relaxed) {
                PAGE.store(p, Ordering::Relaxed);
                reset_lists();
                draw(d);
            }
        }
        _ => {}
    }
}

// ---- the Account page and the person sheet ----

const SH_KEY: u16 = 300; // + LETTERS index
const SH_SPACE: u16 = 330;
const SH_DEL: u16 = 331;
const SH_CANCEL: u16 = 332;
const SH_DONE: u16 = 333;
const SH_COLOR: u16 = 340; // + colour
const SH_ADMIN: u16 = 350;
const SH_REMOVE: u16 = 351;
const SH_BG: u16 = 352;
const SH_PHOTO: u16 = 353;
const SH_FILES: u16 = 354;
const SH_NOPHOTO: u16 = 355;
/// Digit keys in the name sheet: 382 + digit (names may hold numbers).
const SH_DIGIT: u16 = 382;
// Failed sign-in photos (Lock Screen page) and their viewer.
const SG_TRIES: u16 = 231;
const SG_KEEP: u16 = 232;
const SG_CAM: u16 = 233;
const AT_DONE: u16 = 240;
const AT_ALL: u16 = 241;
const AT_DEL: u16 = 242; // + shown index (up to 24)
const AT_BG: u16 = 299;

const LETTERS: &str = "qwertyuiopasdfghjklzxcvbnm";
const SHEET_BG: Color = Color(0x22, 0x24, 0x2E);
const FIELD: Color = Color(0x30, 0x33, 0x3E);
const KEY: Color = Color(0x50, 0x53, 0x5F);

/// The person being added (`who` None) or changed.
#[derive(Clone)]
struct Sheet {
    who: Option<usize>,
    name: Field,
    color: u8,
    admin: bool,
}

static SHEET: Mutex<Option<Sheet>> = Mutex::new(None);

fn open_sheet(who: Option<usize>) {
    let name = Field::new(crate::accounts::NAME_MAX).allow(name_letter);
    let s = match who.and_then(crate::accounts::get) {
        Some(a) => Sheet { who, name: name.with(&a.name), color: a.color, admin: a.admin },
        None => {
            let n = crate::accounts::list().len();
            Sheet { who: None, name, color: (n % crate::accounts::COLORS.len()) as u8, admin: false }
        }
    };
    *SHEET.lock() = Some(s);
}

fn account_tap(d: &mut Desk, code: u16) {
    if code >= SH_KEY {
        return sheet_tap(d, code);
    }
    if (SG_ON..AT_DEL + 24).contains(&code) || code == AT_BG {
        if code == AT_BG {
            return;
        }
        return signin_tap(d, code);
    }
    let me = crate::accounts::current_account();
    match code {
        ACC_NAME if !me.guest => open_sheet(Some(crate::accounts::current())),
        c if (ACC_PERSON..ACC_PERSON + 8).contains(&c) && me.admin => open_sheet(Some((c - ACC_PERSON) as usize)),
        ACC_ADD if me.admin => {
            if crate::accounts::list().len() >= crate::accounts::MAX {
                return;
            }
            open_sheet(None)
        }
        ACC_GUEST if me.admin => {
            match crate::accounts::guest_index() {
                // Removing moves face files on the stick: not under the desktop lock.
                Some(i) => {
                    let _ = crate::sched::spawn(move || {
                        crate::accounts::remove(i);
                        open_settings("account");
                    });
                    return;
                }
                None => {
                    let _ = crate::accounts::add(crate::accounts::Account { name: String::from("Guest"), color: 5, admin: false, guest: true, pin: None });
                }
            }
        }
        ACC_SWITCH => {
            let _ = crate::sched::spawn(lock_now);
            return;
        }
        _ => return,
    }
    draw(d);
}

/// Where the sheet goes: a card in the middle of the Settings window.
fn sheet_rect(d: &Desk) -> Rect {
    let a = d.win;
    let w = (d.bar * 15).min(a.w - d.bar);
    let h = (d.bar * 14).min(a.h - d.bar / 2);
    Rect { x: a.x + (a.w - w) / 2, y: a.y + (a.h - h) / 2, w, h }
}

fn draw_sheet(d: &mut Desk) {
    let a = d.win;
    // Dim what is behind it, and nothing behind it answers taps.
    framebuffer::with_console(|c| {
        let mut px = c.grab(a.x, a.y, a.w, a.h);
        for p in px.iter_mut() {
            *p = (*p >> 1) & 0x7F7F7F;
        }
        c.put_part(&px, a.w, a.x, a.y, a.x, a.y, a.x + a.w, a.y + a.h);
    });
    d.app_hits.retain(|(_, t)| matches!(t, Target::WinClose | Target::WinMin | Target::WinZoom | Target::WinDrag | Target::WinResize(_)));
    d.app_hits.push((a, Target::Set(SH_BG)));
    let Some(s) = SHEET.lock().clone() else { return };
    let s = &s;
    let r = sheet_rect(d);
    let under = Color(0x08, 0x0A, 0x0E);
    aa_round(r.x, r.y, r.w, r.h, d.bar / 2, SHEET_BG, under);
    let (big, small) = (d.big, d.small);
    let m = d.bar / 2;
    let mut hits: Vec<(Rect, Target)> = Vec::new();
    // Top row: Cancel, title, Add / Done.
    let ty = r.y + m;
    let title = if s.who.is_none() { "New Person" } else { "Edit Person" };
    let done = if s.who.is_none() { "Add" } else { "Done" };
    let ok = !s.name.trim().is_empty();
    framebuffer::with_console(|c| {
        c.draw_text_sized(r.x + m, ty, "Cancel", accent(), SHEET_BG, big, false);
        let tw = framebuffer::text_width(title, big, true);
        c.draw_text_sized(r.x + (r.w - tw) / 2, ty, title, colors::TEXT, SHEET_BG, big, true);
        let dw = framebuffer::text_width(done, big, true);
        c.draw_text_sized(r.x + r.w - m - dw, ty, done, if ok { accent() } else { colors::DIM }, SHEET_BG, big, true);
    });
    let tw = framebuffer::text_width("Cancel", big, false);
    hits.push((Rect { x: r.x, y: r.y, w: tw + 2 * m, h: big.val() + 2 * m }, Target::Set(SH_CANCEL)));
    let dw = framebuffer::text_width(done, big, true);
    hits.push((Rect { x: r.x + r.w - dw - 2 * m, y: r.y, w: dw + 2 * m, h: big.val() + 2 * m }, Target::Set(SH_DONE)));
    // The picture: colour and initial.
    let pr = d.bar;
    let cx = r.x + r.w / 2;
    let py = ty + big.val() + m;
    let col = crate::accounts::COLORS[s.color as usize % crate::accounts::COLORS.len()];
    let has_photo = s.who.is_some_and(|i| crate::photos::draw_round(i, cx, py + pr, pr));
    if !has_photo {
        aa_round(cx - pr, py, 2 * pr, 2 * pr, pr, col, SHEET_BG);
        let ini = if s.name.is_empty() { String::from("?") } else { crate::accounts::initial(&s.name) };
        let iw = framebuffer::text_width(&ini, big, true) * 2;
        framebuffer::with_console(|c| c.draw_text_scaled(cx - iw / 2, py + pr - big.val(), &ini, colors::TEXT, col, big, true, 2));
    }
    // Photo buttons beside the picture (a person already added).
    if s.who.is_some() {
        let bh = d.bar * 3 / 4;
        let labels: [(&str, u16); 3] = [("Take Photo", SH_PHOTO), ("From Files", SH_FILES), (if has_photo { "Remove Photo" } else { "" }, SH_NOPHOTO)];
        let bw = framebuffer::text_width("Remove Photo", small, true) + m;
        let (lx, rx) = (cx - pr - m / 2 - bw, cx + pr + m / 2);
        let spots = [(lx, py + pr - bh - m / 8), (lx, py + pr + m / 8), (rx, py + pr - bh / 2)];
        for (k, (t, code)) in labels.iter().enumerate() {
            if t.is_empty() || spots[k].0 < r.x + m / 4 {
                continue;
            }
            let (bx, by) = spots[k];
            aa_round(bx, by, bw, bh, bh / 2, FIELD, SHEET_BG);
            let tw = framebuffer::text_width(t, small, true);
            let fg = if *code == SH_NOPHOTO { IOS_RED } else { accent() };
            framebuffer::with_console(|c| c.draw_text_sized(bx + (bw - tw) / 2, by + (bh - small.val()) / 2, t, fg, FIELD, small, true));
            hits.push((Rect { x: bx, y: by, w: bw, h: bh }, Target::Set(*code)));
        }
    }
    // Colour choices.
    let dr = d.bar / 3;
    let n = crate::accounts::COLORS.len();
    let step = dr * 3;
    let dy = py + 2 * pr + m / 2;
    let dx0 = cx - (n - 1) * step / 2;
    for (k, c) in crate::accounts::COLORS.iter().enumerate() {
        let x = dx0 + k * step;
        if k as u8 == s.color {
            aa_round(x - dr - 4, dy - 4, 2 * dr + 8, 2 * dr + 8, dr + 4, colors::TEXT, SHEET_BG);
            aa_round(x - dr - 2, dy - 2, 2 * dr + 4, 2 * dr + 4, dr + 2, SHEET_BG, colors::TEXT);
        }
        aa_round(x - dr, dy, 2 * dr, 2 * dr, dr, *c, SHEET_BG);
        hits.push((Rect { x: x - step / 2, y: dy - 4, w: step, h: 2 * dr + 8 }, Target::Set(SH_COLOR + k as u16)));
    }
    // Name field with a cursor.
    let fy = dy + 2 * dr + m;
    let fh = d.bar * 5 / 4;
    let (fx, fw) = (r.x + m, r.w - 2 * m);
    aa_round(fx, fy, fw, fh, fh / 4, FIELD, SHEET_BG);
    let nx = fx + m;
    let look = fieldui::Look { size: big, fg: colors::TEXT, bg: Some(FIELD), caret: Some((fy + fh / 5, fh * 3 / 5, 3, accent())) };
    framebuffer::with_console(|c| {
        let ty = fy + (fh - big.val()) / 2;
        if s.name.is_empty() {
            c.draw_text_sized(nx, ty, "Name", colors::DIM, FIELD, big, false);
        }
        fieldui::draw(c, (nx, ty), fw - 2 * m, &s.name, false, &look);
    });
    let mut y = fy + fh + m / 2;
    // May change settings (not for the owner, who always may).
    if s.who != Some(0) {
        aa_round(fx, y, fw, fh, fh / 4, FIELD, SHEET_BG);
        framebuffer::with_console(|c| c.draw_text_sized(nx, y + (fh - small.val()) / 2, "Allowed to change settings", colors::TEXT, FIELD, small, false));
        let th = fh * 3 / 5;
        let tx = fx + fw - m - th * 13 / 8;
        toggle(tx, y + (fh - th) / 2, th, s.admin, FIELD);
        hits.push((Rect { x: fx, y, w: fw, h: fh }, Target::Set(SH_ADMIN)));
        y += fh + m / 2;
    }
    // Keys: three rows of letters, then delete, space (and Remove for others).
    let gap = (d.bar / 8).max(4);
    let kw = (fw - 9 * gap) / 10;
    let kh = (d.bar * 9 / 8).min((r.y + r.h).saturating_sub(y + m) / 5 - gap);
    let rows = ["1234567890", "qwertyuiop", "asdfghjkl", "zxcvbnm"];
    for (ri, row) in rows.iter().enumerate() {
        let n = row.len();
        let x0 = cx - (n * kw + (n - 1) * gap) / 2;
        for (k, ch) in row.chars().enumerate() {
            let kx = x0 + k * (kw + gap);
            aa_round(kx, y, kw, kh, kh / 5, KEY, SHEET_BG);
            let t = String::from(ch);
            let tw = framebuffer::text_width(&t, big, false);
            framebuffer::with_console(|c| c.draw_text_sized(kx + (kw - tw) / 2, y + (kh - big.val()) / 2, &t, colors::TEXT, KEY, big, false));
            let code = match ch.to_digit(10) {
                Some(n) => SH_DIGIT + n as u16,
                None => SH_KEY + LETTERS.find(ch).unwrap_or(0) as u16,
            };
            hits.push((Rect { x: kx, y, w: kw, h: kh }, Target::Set(code)));
        }
        let _ = ri;
        y += kh + gap;
    }
    let row: [(&str, u16, usize); 2] = [("delete", SH_DEL, 2), ("space", SH_SPACE, 5)];
    let total: usize = row.iter().map(|r| r.2).sum::<usize>() * kw + gap;
    let mut kx = cx - total / 2;
    for (t, code, units) in row {
        let w = units * kw + (units - 1) * gap;
        aa_round(kx, y, w, kh, kh / 5, KEY, SHEET_BG);
        let tw = framebuffer::text_width(t, small, false);
        framebuffer::with_console(|c| c.draw_text_sized(kx + (w - tw) / 2, y + (kh - small.val()) / 2, t, colors::TEXT, KEY, small, false));
        hits.push((Rect { x: kx, y, w, h: kh }, Target::Set(code)));
        kx += w + gap;
    }
    if s.who.is_some_and(|w| w != 0) {
        let t = "Remove";
        let tw = framebuffer::text_width(t, small, true);
        let rx = r.x + r.w - m - tw;
        framebuffer::with_console(|c| c.draw_text_sized(rx, y + (kh - small.val()) / 2, t, IOS_RED, SHEET_BG, small, true));
        hits.push((Rect { x: rx - m / 2, y, w: tw + m, h: kh }, Target::Set(SH_REMOVE)));
    }
    // Card hits first (the dimmed area is last, so it only catches what misses them).
    d.app_hits.pop();
    d.app_hits.extend(hits);
    d.app_hits.push((a, Target::Set(SH_BG)));
}

fn sheet_tap(d: &mut Desk, code: u16) {
    let mut close = false;
    {
        let mut g = SHEET.lock();
        let Some(s) = g.as_mut() else { return };
        match code {
            c if (SH_KEY..SH_KEY + 26).contains(&c) => {
                let ch = LETTERS.as_bytes()[(c - SH_KEY) as usize] as char;
                s.name.insert(ch);
            }
            c if (SH_DIGIT..SH_DIGIT + 10).contains(&c) => s.name.insert((b'0' + (c - SH_DIGIT) as u8) as char),
            SH_SPACE => s.name.insert(' '),
            SH_DEL => s.name.back(),
            SH_CANCEL => close = true,
            c if (SH_COLOR..SH_COLOR + 6).contains(&c) => s.color = (c - SH_COLOR) as u8,
            SH_ADMIN => s.admin = !s.admin,
            SH_PHOTO | SH_FILES => {
                let Some(i) = s.who else { return };
                *REOPEN_SHEET.lock() = Some(i);
                *g = None;
                drop(g);
                if code == SH_PHOTO {
                    super::take_profile_photo(i);
                } else {
                    crate::photos::pick_from_files(i);
                    crate::sched::spawn(|| {
                        super::notify(Some(0), "Profile photo", "Hold a picture in Files, then pick Use as Profile Photo");
                        super::open_files_view();
                    });
                }
                return;
            }
            SH_NOPHOTO => {
                if let Some(i) = s.who {
                    crate::photos::clear_photo(i);
                }
            }
            SH_DONE => {
                let name = String::from(s.name.trim());
                if name.is_empty() {
                    return;
                }
                let (color, admin) = (s.color, s.admin);
                match s.who {
                    Some(i) => crate::accounts::update(i, |a| {
                        a.name = name;
                        a.color = color;
                        a.admin = admin || i == 0;
                    }),
                    None => {
                        let _ = crate::accounts::add(crate::accounts::Account { name, color, admin, guest: false, pin: None });
                    }
                }
                close = true;
            }
            SH_REMOVE => {
                if let Some(i) = s.who.filter(|&i| i != 0) {
                    *g = None;
                    drop(g);
                    let _ = crate::sched::spawn(move || {
                        crate::accounts::remove(i);
                        open_settings("account");
                    });
                    return;
                }
            }
            _ => return,
        }
        if close {
            *g = None;
        }
    }
    draw(d);
}

/// The person whose sheet opened the camera or Files for a photo (opened again after).
static REOPEN_SHEET: Mutex<Option<usize>> = Mutex::new(None);

pub(super) fn reopen_sheet() {
    if let Some(i) = REOPEN_SHEET.lock().take() {
        set_page(P_ACCOUNT);
        open_sheet(Some(i));
    }
}

// ---- failed sign-in photos ----

static ATTEMPTS_OPEN: AtomicBool = AtomicBool::new(false);

pub(super) fn open_attempts() {
    set_page(P_ACCOUNT);
    ATTEMPTS_OPEN.store(true, Ordering::SeqCst);
}

fn draw_attempts(d: &mut Desk) {
    let a = d.win;
    framebuffer::with_console(|c| {
        let mut px = c.grab(a.x, a.y, a.w, a.h);
        for p in px.iter_mut() {
            *p = (*p >> 1) & 0x7F7F7F;
        }
        c.put_part(&px, a.w, a.x, a.y, a.x, a.y, a.x + a.w, a.y + a.h);
    });
    d.app_hits.retain(|(_, t)| matches!(t, Target::WinClose | Target::WinMin | Target::WinZoom | Target::WinDrag | Target::WinResize(_)));
    let w = (d.bar * 18).min(a.w - d.bar / 2);
    let h = (d.bar * 15).min(a.h - d.bar / 2);
    let r = Rect { x: a.x + (a.w - w) / 2, y: a.y + (a.h - h) / 2, w, h };
    aa_round(r.x, r.y, r.w, r.h, d.bar / 2, SHEET_BG, Color(0x08, 0x0A, 0x0E));
    let (big, small) = (d.big, d.small);
    let m = d.bar / 2;
    let mut hits: Vec<(Rect, Target)> = Vec::new();
    let tries = crate::photos::attempts();
    let title = "Failed Sign-ins";
    framebuffer::with_console(|c| {
        let tw = framebuffer::text_width(title, big, true);
        c.draw_text_sized(r.x + (r.w - tw) / 2, r.y + m, title, colors::TEXT, SHEET_BG, big, true);
        let dw = framebuffer::text_width("Done", big, true);
        c.draw_text_sized(r.x + r.w - m - dw, r.y + m, "Done", accent(), SHEET_BG, big, true);
        if !tries.is_empty() {
            c.draw_text_sized(r.x + m, r.y + m, "Delete All", IOS_RED, SHEET_BG, big, false);
        }
    });
    let dw = framebuffer::text_width("Done", big, true);
    hits.push((Rect { x: r.x + r.w - dw - 2 * m, y: r.y, w: dw + 2 * m, h: big.val() + 2 * m }, Target::Set(AT_DONE)));
    if !tries.is_empty() {
        let aw = framebuffer::text_width("Delete All", big, false);
        hits.push((Rect { x: r.x, y: r.y, w: aw + 2 * m, h: big.val() + 2 * m }, Target::Set(AT_ALL)));
    }
    let mut top = r.y + m * 2 + big.val();
    // The options: pills that change on a tap.
    let o = crate::photos::sign_opts();
    let ph_ = d.bar * 3 / 4;
    let pills: [(String, u16); 4] = [
        (String::from(if o.on { "Photos: On" } else { "Photos: Off" }), SG_ON),
        (if o.tries == 1 { String::from("After 1 wrong try") } else { format!("After {} wrong tries", o.tries) }, SG_TRIES),
        (format!("Delete after {} day{}", o.keep_days, if o.keep_days == 1 { "" } else { "s" }), SG_KEEP),
        (String::from(if o.ir { "PIN camera: IR" } else { "PIN camera: Front" }), SG_CAM),
    ];
    let mut px_ = r.x + m;
    for (k, (t, code)) in pills.iter().enumerate() {
        let tw = framebuffer::text_width(t, small, true);
        let pw = tw + m;
        let on = k == 0 && o.on;
        let fill = if on { Color(0x1F, 0x6F, 0x3A) } else { FIELD };
        aa_round(px_, top, pw, ph_, ph_ / 2, fill, SHEET_BG);
        framebuffer::with_console(|c| c.draw_text_sized(px_ + m / 2, top + (ph_ - small.val()) / 2, t, colors::TEXT, fill, small, true));
        hits.push((Rect { x: px_, y: top, w: pw, h: ph_ }, Target::Set(*code)));
        px_ += pw + m / 3;
    }
    top += ph_ + m / 3;
    let note = "Kept only on this Surface: never logged or sent anywhere. Only administrators see them.";
    framebuffer::with_console(|c| c.draw_text_sized(r.x + m, top, note, colors::DIM, SHEET_BG, small, false));
    top += small.val() + m;
    if tries.is_empty() {
        let t = "No failed sign-ins.";
        let tw = framebuffer::text_width(t, small, false);
        framebuffer::with_console(|c| c.draw_text_sized(r.x + (r.w - tw) / 2, top + d.bar * 2, t, colors::DIM, SHEET_BG, small, false));
    }
    // A grid of photos, 3 across, each with what, when and Delete.
    let cols = 3;
    let gap = m / 2;
    let cwid = (r.w - 2 * m - (cols - 1) * gap) / cols;
    let ph = cwid * 3 / 4;
    let cell_h = ph + small.val() * 3 + gap * 2;
    let rows_fit = ((r.y + r.h).saturating_sub(top + m) / cell_h).max(1);
    for (k, t) in tries.iter().take(rows_fit * cols).enumerate() {
        let (cx, cy) = (r.x + m + (k % cols) * (cwid + gap), top + (k / cols) * cell_h);
        crate::photos::draw_rect_px(&t.px, t.w, t.h, cx, cy, cwid, ph);
        let what = t.what();
        let when = t.when();
        framebuffer::with_console(|c| {
            c.draw_text_sized(cx, cy + ph + gap / 2, &what, colors::TEXT, SHEET_BG, small, true);
            c.draw_text_sized(cx, cy + ph + gap / 2 + small.val() + 4, &when, colors::DIM, SHEET_BG, small, false);
            let dw = framebuffer::text_width("Delete", small, false);
            c.draw_text_sized(cx + cwid - dw, cy + ph + gap / 2 + small.val() + 4, "Delete", IOS_RED, SHEET_BG, small, false);
        });
        let dw = framebuffer::text_width("Delete", small, false);
        hits.push((Rect { x: cx + cwid - dw - gap, y: cy + ph, w: dw + 2 * gap, h: small.val() * 3 }, Target::Set(AT_DEL + k as u16)));
    }
    d.app_hits.extend(hits);
    d.app_hits.push((a, Target::Set(AT_BG)));
}

fn signin_tap(d: &mut Desk, code: u16) {
    let mut o = crate::photos::sign_opts();
    match code {
        SG_ON => o.on = !o.on,
        SG_TRIES => o.tries = o.tries % 3 + 1,
        SG_KEEP => {
            let k = crate::photos::KEEP_CHOICES.iter().position(|&v| v == o.keep_days).unwrap_or(1);
            o.keep_days = crate::photos::KEEP_CHOICES[(k + 1) % crate::photos::KEEP_CHOICES.len()];
        }
        SG_CAM => o.ir = !o.ir,
        SG_SEE => {
            ATTEMPTS_OPEN.store(true, Ordering::SeqCst);
            return draw(d);
        }
        AT_DONE => {
            ATTEMPTS_OPEN.store(false, Ordering::SeqCst);
            return draw(d);
        }
        AT_ALL => {
            crate::photos::delete_attempts(None);
            return draw(d);
        }
        c if (AT_DEL..AT_DEL + 24).contains(&c) => {
            if let Some(t) = crate::photos::attempts().get((c - AT_DEL) as usize) {
                crate::photos::delete_attempts(Some(t.n));
            }
            return draw(d);
        }
        _ => return,
    }
    if o != crate::photos::sign_opts() {
        crate::photos::set_sign_opts(o);
    }
    draw(d);
}

/// The name in the person sheet, if it is open (for Copy).
pub(super) fn sheet_name() -> Option<String> {
    SHEET.lock().as_ref().map(|s| String::from(&*s.name))
}

/// Typed letters start a word with a capital.
/// A person's name: letters, digits, gaps, - and '. Each word starts with a capital.
fn name_letter(before: &str, c: char) -> Option<char> {
    let first = before.is_empty() || before.ends_with(' ');
    match c {
        ' ' if first => None,
        c if first && c.is_lowercase() => c.to_uppercase().next(),
        c => Some(c).filter(|c| c.is_alphanumeric() || " -'".contains(*c)),
    }
}

/// A key from a physical keyboard while the sheet is open: it types the name.
pub(super) fn sheet_key(key: crate::xhci::Key) -> bool {
    use crate::xhci::Key;
    if PAGE.load(Ordering::Relaxed) == P_FIREWALL && fwpage::key(key) {
        return true;
    }
    if PAGE.load(Ordering::Relaxed) == P_APPS && apppage::key(key) {
        redraw_soon();
        return true;
    }
    if wifipw::key(key) {
        return true;
    }
    if pin_open() {
        if pin_key(key).is_some_and(pin_apply) {
            redraw_soon();
        }
        return true;
    }
    let code = {
        let mut g = SHEET.lock();
        let Some(s) = g.as_mut() else { return false };
        match key {
            Key::Enter => Some(SH_DONE),
            Key::Escape => Some(SH_CANCEL),
            _ => {
                fieldui::press(&mut s.name, key);
                None
            }
        }
    };
    // Drawing takes the desktop: not on the keyboard's thread.
    let _ = crate::sched::spawn(move || {
        let mut g = DESK.lock();
        if let Some(d) = g.as_mut().filter(|_| view() == View::Settings) {
            match code {
                Some(c) => sheet_tap(d, c),
                None => draw(d),
            }
        }
    });
    true
}

// ---- the PIN sheet: set, change or remove the signed-in person's PIN ----

const PN_KEY: u16 = 360; // + digit
const PN_DEL: u16 = 370;
const PN_CANCEL: u16 = 371;
const PN_NEXT: u16 = 372;
const PN_BG: u16 = 373;

#[derive(Clone, Copy, PartialEq)]
enum PinJob {
    Set,
    Change,
    Remove,
}

#[derive(Clone, Copy, PartialEq)]
enum PinStep {
    Old,
    New,
    Again,
}

#[derive(Clone)]
struct PinSheet {
    job: PinJob,
    step: PinStep,
    entry: String,
    first: String,
    msg: &'static str,
}

static PINSHEET: Mutex<Option<PinSheet>> = Mutex::new(None);
/// Wrong current PINs in a row (across openings of the sheet).
static PIN_WRONG: AtomicU8 = AtomicU8::new(0);
/// No current-PIN checks until this uptime (ms).
static PIN_BLOCKED: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// `settings pin`, and Lock with no PIN yet: open the sheet that sets one.
pub(super) fn open_pin() {
    set_page(P_LOCK);
    *SHEET.lock() = None;
    let has = crate::accounts::current_account().pin.is_some();
    open_pin_job(if has { PinJob::Change } else { PinJob::Set });
}

fn open_pin_job(job: PinJob) {
    if crate::accounts::current_account().guest {
        return;
    }
    let step = if job == PinJob::Set { PinStep::New } else { PinStep::Old };
    *PINSHEET.lock() = Some(PinSheet { job, step, entry: String::new(), first: String::new(), msg: "" });
}

pub(super) fn close_pin() {
    *PINSHEET.lock() = None;
}

fn pin_open() -> bool {
    PINSHEET.lock().is_some()
}

fn pin_sheet_rect(d: &Desk) -> Rect {
    let a = d.win;
    let w = (d.bar * 9).min(a.w - d.bar);
    let h = (d.bar * 14).min(a.h - d.bar / 2);
    Rect { x: a.x + (a.w - w) / 2, y: a.y + (a.h - h) / 2, w, h }
}

fn draw_pin_sheet(d: &mut Desk) {
    let a = d.win;
    framebuffer::with_console(|c| {
        let mut px = c.grab(a.x, a.y, a.w, a.h);
        for p in px.iter_mut() {
            *p = (*p >> 1) & 0x7F7F7F;
        }
        c.put_part(&px, a.w, a.x, a.y, a.x, a.y, a.x + a.w, a.y + a.h);
    });
    d.app_hits.retain(|(_, t)| matches!(t, Target::WinClose | Target::WinMin | Target::WinZoom | Target::WinDrag | Target::WinResize(_)));
    let Some(s) = PINSHEET.lock().clone() else { return };
    let r = pin_sheet_rect(d);
    let under = Color(0x08, 0x0A, 0x0E);
    aa_round(r.x, r.y, r.w, r.h, d.bar / 2, SHEET_BG, under);
    let (big, small) = (d.big, d.small);
    let m = d.bar / 2;
    let mut hits: Vec<(Rect, Target)> = Vec::new();
    let ty = r.y + m;
    let title = match s.job {
        PinJob::Set => "Set a PIN",
        PinJob::Change => "Change PIN",
        PinJob::Remove => "Remove PIN",
    };
    let next = if s.step == PinStep::Old || s.step == PinStep::New { "Next" } else { "Done" };
    let ok = (4..=8).contains(&s.entry.len());
    framebuffer::with_console(|c| {
        c.draw_text_sized(r.x + m, ty, "Cancel", accent(), SHEET_BG, big, false);
        let tw = framebuffer::text_width(title, big, true);
        c.draw_text_sized(r.x + (r.w - tw) / 2, ty + big.val() + m / 2, title, colors::TEXT, SHEET_BG, big, true);
        let nw = framebuffer::text_width(next, big, true);
        c.draw_text_sized(r.x + r.w - m - nw, ty, next, if ok { accent() } else { colors::DIM }, SHEET_BG, big, true);
    });
    let tw = framebuffer::text_width("Cancel", big, false);
    hits.push((Rect { x: r.x, y: r.y, w: tw + 2 * m, h: big.val() + 2 * m }, Target::Set(PN_CANCEL)));
    let nw = framebuffer::text_width(next, big, true);
    hits.push((Rect { x: r.x + r.w - nw - 2 * m, y: r.y, w: nw + 2 * m, h: big.val() + 2 * m }, Target::Set(PN_NEXT)));
    // What to type, and a note (or what went wrong).
    let cx = r.x + r.w / 2;
    let mut y = ty + 2 * big.val() + 3 * m / 2;
    let ask = match s.step {
        PinStep::Old => "Enter your current PIN",
        PinStep::New => "Enter a new PIN",
        PinStep::Again => "Enter the new PIN again",
    };
    let (note, ncol) = if s.msg.is_empty() { ("4 to 8 digits", colors::DIM) } else { (s.msg, IOS_RED) };
    framebuffer::with_console(|c| {
        let w = framebuffer::text_width(ask, small, false);
        c.draw_text_sized(cx - w / 2, y, ask, colors::TEXT, SHEET_BG, small, false);
        let w = framebuffer::text_width(note, small, false);
        c.draw_text_sized(cx - w / 2, y + small.val() + m / 3, note, ncol, SHEET_BG, small, false);
    });
    y += 2 * small.val() + m;
    // Dots: one per digit typed (at least four outlines).
    let dr = d.bar / 7;
    let n = s.entry.len().max(4);
    let step = dr * 4;
    let dx0 = cx - (n - 1) * step / 2;
    for k in 0..n {
        let x = dx0 + k * step;
        aa_round(x - dr, y, 2 * dr, 2 * dr, dr, colors::TEXT, SHEET_BG);
        if k >= s.entry.len() {
            aa_round(x - dr + 2, y + 2, 2 * dr - 4, 2 * dr - 4, dr - 2, SHEET_BG, colors::TEXT);
        }
    }
    y += 2 * dr + m;
    // Keypad: 1-9, (blank) 0 Del, round keys.
    let gap = m / 2;
    let rows_h = (r.y + r.h).saturating_sub(y + m / 2);
    let key = ((rows_h - 3 * gap) / 4).min((r.w - 2 * m - 2 * gap) / 3);
    let x0 = cx - (3 * key + 2 * gap) / 2;
    let labels = ["1", "2", "3", "4", "5", "6", "7", "8", "9", "", "0", "Del"];
    for (i, t) in labels.iter().enumerate() {
        if t.is_empty() {
            continue;
        }
        let kx = x0 + (i % 3) * (key + gap);
        let ky = y + (i / 3) * (key + gap);
        let code = if *t == "Del" { PN_DEL } else { PN_KEY + t.parse::<u16>().unwrap_or(0) };
        let (fill, size) = if *t == "Del" { (SHEET_BG, small) } else { (KEY, big) };
        aa_round(kx, ky, key, key, key / 2, fill, SHEET_BG);
        let w = framebuffer::text_width(t, size, false);
        framebuffer::with_console(|c| c.draw_text_sized(kx + (key - w) / 2, ky + (key - size.val()) / 2, t, colors::TEXT, fill, size, false));
        hits.push((Rect { x: kx, y: ky, w: key, h: key }, Target::Set(code)));
    }
    d.app_hits.extend(hits);
    d.app_hits.push((a, Target::Set(PN_BG)));
}

fn pin_tap(d: &mut Desk, code: u16) {
    if pin_apply(code) {
        draw(d);
    }
}

/// Change the PIN sheet for a key or tap; true when it needs drawing again.
/// Needs no desktop lock, so physical keys apply in the order they were typed.
fn pin_apply(code: u16) -> bool {
    {
        let mut g = PINSHEET.lock();
        let Some(s) = g.as_mut() else { return false };
        match code {
            c if (PN_KEY..PN_KEY + 10).contains(&c) => {
                if s.entry.len() < 8 {
                    s.entry.push((b'0' + (c - PN_KEY) as u8) as char);
                    s.msg = "";
                }
            }
            PN_DEL => {
                s.entry.pop();
            }
            PN_CANCEL => *g = None,
            PN_NEXT => {
                if !(4..=8).contains(&s.entry.len()) {
                    s.msg = "Use 4 to 8 digits";
                } else {
                    match s.step {
                        PinStep::Old => {
                            let now = crate::time::uptime_ms();
                            if now < PIN_BLOCKED.load(Ordering::Relaxed) {
                                s.msg = "Too many wrong PINs. Wait 30 s.";
                            } else if is_my_pin(&s.entry) {
                                PIN_WRONG.store(0, Ordering::Relaxed);
                                if s.job == PinJob::Remove {
                                    set_my_pin(None);
                                    *g = None;
                                } else {
                                    s.step = PinStep::New;
                                }
                            } else {
                                let wrong = PIN_WRONG.fetch_add(1, Ordering::Relaxed) + 1;
                                s.msg = "Wrong PIN";
                                // Like the lock screen: five wrong, then a 30 s wait (kept
                                // when the sheet is closed and opened again).
                                if wrong >= 5 {
                                    PIN_WRONG.store(0, Ordering::Relaxed);
                                    PIN_BLOCKED.store(now + 30_000, Ordering::Relaxed);
                                    s.msg = "Too many wrong PINs. Wait 30 s.";
                                }
                            }
                        }
                        PinStep::New => {
                            s.first = core::mem::take(&mut s.entry);
                            s.step = PinStep::Again;
                        }
                        PinStep::Again => {
                            if s.entry == s.first {
                                // Like iOS: a new PIN turns the lock on.
                                if s.job == PinJob::Set && crate::accounts::is_admin() {
                                    LOCK_ON.store(true, Ordering::Relaxed);
                                }
                                set_my_pin(Some(&s.entry));
                                *g = None;
                            } else {
                                s.msg = "PINs did not match. Try again.";
                                s.first.clear();
                                s.step = PinStep::New;
                            }
                        }
                    }
                    if let Some(s) = g.as_mut() {
                        s.entry.clear();
                    }
                }
            }
            _ => return false,
        }
    }
    true
}

/// A physical key while the PIN sheet is open: digits, Backspace, Enter, Esc.
fn pin_key(key: crate::xhci::Key) -> Option<u16> {
    use crate::xhci::Key;
    match key {
        Key::Char(c) if c.is_ascii_digit() => Some(PN_KEY + (c as u8 - b'0') as u16),
        Key::Backspace => Some(PN_DEL),
        Key::Enter => Some(PN_NEXT),
        Key::Escape => Some(PN_CANCEL),
        _ => None,
    }
}

static REDRAW: AtomicBool = AtomicBool::new(false);

/// Draw Settings again from another thread; quick keys share one redraw.
pub(super) fn redraw_soon() {
    if REDRAW.swap(true, Ordering::AcqRel) {
        return;
    }
    let _ = crate::sched::spawn(|| {
        let mut g = DESK.lock();
        REDRAW.store(false, Ordering::Release);
        if let Some(d) = g.as_mut().filter(|_| view() == View::Settings) {
            draw(d);
        }
    });
}

/// Test aid: `settings apps ARGS` (search/grid/list/select/adv/menu/reset).
pub fn apps_command(args: &str) {
    apppage::command(args);
    redraw_soon();
}
