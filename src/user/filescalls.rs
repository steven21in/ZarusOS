//! System calls for FILES.EXE (apps/files), the window of Files.
//! Only the program the desktop started for it may use them (src/filesapp.rs).
//!
//!   LzFilesEvent(*event (40 bytes), ms) -> 0/1     LzFilesPresent(surface, x|y, w|h)
//!   LzFilesHost(op, text, its length, data, its length): the text's parts are apart by
//!     zeros. !0: it failed, and op 1 says why.
//!
//! The program never names a drive's sectors or a path: it names files of the folder that is
//! open (`folder`, the number in what it was told about it, and their names), and files.rs
//! looks them up again.

use super::applink::{self, PIECE, user_text};
use super::win32::{Func, arg};
use super::{Frame, write_user};
use crate::desktop::filesapp::{self as app, Row, WIN};
use crate::files::{self, SortBy};
use crate::{clipboard, prefs, recycle, time};
use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::Ordering;
use lzapp::files::{Binned, FAILED, Item, Op, TEXT, Told};
use spin::Mutex;

/// Most names taken from the program at a time (they are read a MiB at most).
const TEXT_MAX: u64 = 1 << 20;
/// Rows of a menu.
const ROWS_MAX: usize = 20;

/// Per thread of the program: its last answer, and why something failed last.
static ANSWERS: Mutex<BTreeMap<u64, (Vec<u8>, String)>> = Mutex::new(BTreeMap::new());

pub fn ended() {
    ANSWERS.lock().clear();
}

fn event(f: &mut Frame) -> u64 {
    WIN.link.event(f)
}

fn present(f: &mut Frame) -> u64 {
    applink::present(&WIN, f)
}

fn facts() -> String {
    let (y, mo, d, _) = time::date().unwrap_or((2026, 1, 1, 0));
    let (bar, height) = app::sizes();
    let of = |a: &core::sync::atomic::AtomicU8| a.load(Ordering::Relaxed);
    let day = crate::fat::now_fat().0;
    format!("year {y}\nmonth {mo}\nday {d}\nfat {day}\nclock12 {}\ndates {}\nbar {bar}\nheight {height}\n", of(&prefs::CLOCK12), of(&prefs::DATE))
}

/// The open folder and all around it.
fn view() -> Vec<u8> {
    let mut v = files::told();
    let texts = |items: &mut Vec<Item>| items.iter_mut().filter(|i| i.is == 0 && app::editor_opens(&i.name)).for_each(|i| i.is |= TEXT);
    texts(&mut v.items);
    (v.paste, v.undo, v.bin) = (clipboard::has_file(), recycle::can_undo(), app::bin_known_full());
    v.bytes()
}

fn bin() -> Vec<u8> {
    let (list, why) = match app::bin() {
        Ok(l) => (l, None),
        Err(e) => (Vec::new(), Some(e)),
    };
    let item = |b: recycle::BinItem| Binned { id: b.id, item: Item { name: b.name, is: b.dir as u8, size: b.size, date: b.date, time: b.time }, folder: b.folder };
    (list.into_iter().map(item).collect::<Vec<_>>(), why).bytes()
}

/// What an operation gives back: a number, or bytes to be fetched (`Op::Answer`).
enum Got {
    Number(u64),
    Bytes(Vec<u8>),
}

fn host(f: &mut Frame) -> u64 {
    if !WIN.link.ours() {
        return FAILED;
    }
    let me = crate::sched::current_id();
    let (data, len) = (arg(f, 3), arg(f, 4));
    let Some(op) = Op::of(arg(f, 0) as u32) else {
        ANSWERS.lock().entry(me).or_default().1 = String::from("not known here");
        return FAILED;
    };
    let t = user_text(arg(f, 1), arg(f, 2).min(TEXT_MAX));
    let text = |k: usize| t.split('\0').nth(k).unwrap_or("");
    let number = |k: usize| text(k).parse::<u64>().unwrap_or(0);
    match op {
        // Why the last one failed; the last answer from a byte on.
        Op::Error => {
            let e = ANSWERS.lock().get(&me).map(|a| a.1.clone()).unwrap_or_default();
            return applink::answer(data, len, &e);
        }
        Op::Answer => {
            let mut all = ANSWERS.lock();
            let Some(a) = all.get_mut(&me) else { return 0 };
            let from = (number(0) as usize).min(a.0.len());
            let to = from + (len as usize).min(PIECE).min(a.0.len() - from);
            let ok = write_user(data, &a.0[from..to]);
            if to == a.0.len() {
                a.0 = Vec::new();
            }
            return if ok { (to - from) as u64 } else { 0 };
        }
        _ => {}
    }
    let r = (|| -> Result<Got, String> {
        use Got::{Bytes, Number};
        let names = || -> Vec<String> { if len == 0 { Vec::new() } else { user_text(data, len.min(TEXT_MAX)).split('\0').map(String::from).collect() } };
        // One file, named in the text; or several, in the data.
        let one = |cut: bool| files::picked(number(0), &[String::from(text(1))], cut);
        let many = |cut: bool| files::picked(number(0), &names(), cut);
        let yes = |b: bool| Ok(Number(b as u64));
        let done = |_: ()| Ok(Number(0));
        match op {
            Op::View => Ok(Bytes(view())),
            Op::Bin => Ok(Bytes(bin())),
            Op::Read => {
                let p = one(false)?;
                let r = &p.refs[0];
                let most = number(2).min(lzcommon::pictures::FILE_MAX);
                if r.dir {
                    return Err(String::from("that's a folder"));
                }
                if r.size == 0 {
                    return Ok(Bytes(Vec::new()));
                }
                Ok(Bytes(files::pieces(r)?.read(0, r.size.min(most) as usize)?))
            }
            Op::Children => Ok(Bytes(files::crumb_children(number(0) as usize).into_iter().map(|c| c.0).collect::<Vec<_>>().bytes())),
            Op::Home => done(files::go_home()),
            Op::Place => yes(files::go_location(number(0) as usize)),
            Op::Into => {
                let p = one(false)?;
                yes(files::go_into(p.ks[0]))
            }
            Op::Up => done(files::go_up()),
            Op::Crumb => done(files::go_crumb(number(0) as usize)),
            Op::Child => {
                // (By its name: only the kernel knows where on the drive it is.)
                let j = number(0) as usize;
                let (name, first) = files::crumb_children(j).into_iter().find(|c| c.0 == text(1)).ok_or("That folder isn't there any more")?;
                done(files::go_crumb_child(j, &name, first))
            }
            Op::Typed => done(files::go_typed(text(0))?),
            Op::Back => yes(files::go_back()),
            Op::Forward => yes(files::go_forward()),
            Op::Stick => yes(files::open_stick()),
            Op::Drives => done(files::refresh()),
            Op::FindDrives => done(files::ensure_locations()),
            Op::NewTab => yes(files::new_tab()),
            Op::Tab => done(files::switch_tab(number(0) as usize)),
            Op::NextTab => done(files::step_tab(number(0) != 0)),
            Op::CloseTab => yes(files::close_tab(if text(0).is_empty() { files::tabs().1 } else { number(0) as usize })),
            Op::Split => done(files::toggle_split()),
            Op::Sort => done(files::set_sort([SortBy::Name, SortBy::Date, SortBy::Type, SortBy::Size][number(0) as usize & 3])),
            Op::Copy => done(app::copy(many(number(1) != 0)?, number(1) != 0)),
            Op::Paste => done(app::paste()),
            Op::PasteInto => done(app::paste_into(one(false)?)),
            Op::ToOther => done(app::to_other(many(number(1) != 0)?, number(1) != 0)),
            Op::Rename => {
                // (The old names, then as many new ones.)
                let all = names();
                let (old, new) = all.split_at(all.len() / 2);
                Ok(Number(files::rename_many(number(0), old, new)? as u64))
            }
            Op::NewFolder => done(app::new_folder()),
            Op::Delete | Op::DeleteForGood => yes(app::delete(many(false)?, op == Op::DeleteForGood)?),
            Op::Restore => done(app::restore(names())?),
            Op::Purge => done(app::purge(&names())?),
            Op::EmptyBin => done(app::empty_bin()?),
            Op::Undo => done(app::undo()),
            Op::Open => yes(app::open(one(false)?)),
            Op::Edit => done(app::in_editor(one(false)?)),
            Op::Draw => done(app::in_draw(one(false)?)),
            Op::Wallpaper => done(app::as_wallpaper(one(false)?)),
            Op::ProfilePhoto => done(app::as_profile_photo(one(false)?)),
            Op::Install => done(app::install(&one(false)?)),
            Op::ToDesktop => done(app::to_desktop(&one(false)?)),
            Op::Notify => done(app::tell(text(0), text(1))),
            Op::Menu => {
                let parts: Vec<&str> = t.split('\0').skip(2).collect();
                let rows: Vec<Row> = parts
                    .chunks_exact(3)
                    .take(ROWS_MAX)
                    .map(|r| {
                        let is = r[2].parse::<u8>().unwrap_or(0);
                        Row { label: String::from(r[0]), key: String::from(r[1]), on: is & 1 != 0, line: is & 2 != 0 }
                    })
                    .collect();
                let at = |k: usize| text(k).parse::<i32>().unwrap_or(0);
                done(app::open_menu(at(0), at(1), &rows))
            }
            Op::Report => {
                // (The text box typed in last: for the UI tests.)
                if let Some(typed) = t.lines().find_map(|l| l.strip_prefix("typed ")).filter(|l| *l != WIN.line("typed ")) {
                    crate::input::note_typed(typed);
                }
                done(WIN.report(t.clone()))
            }
            Op::Log => {
                crate::println!("[files] {}", text(0).chars().take(500).collect::<String>());
                Ok(Number(0))
            }
            Op::Info => Ok(Bytes(facts().into_bytes())),
            Op::Command => Ok(Bytes(app::next_command().ok_or("nothing was chosen")?.into_bytes())),
            Op::Keep => done(app::keep(text(0))),
            Op::Kept => Ok(Bytes(app::kept().into_bytes())),
            Op::Asked => Ok(Bytes(app::asked().ok_or("nothing was asked")?.into_bytes())),
            Op::Reply => done(app::replied(text(0))),
            Op::Clip => Ok(Bytes(crate::field::Clip::get(&mut clipboard::Board).unwrap_or_default().into_bytes())),
            Op::SetClip => done(clipboard::set_text(&user_text(data, len.min(TEXT_MAX)))),
            // (Above.)
            Op::Error | Op::Answer => Ok(Number(0)),
        }
    })();
    let mut all = ANSWERS.lock();
    let a = all.entry(me).or_default();
    match r {
        Ok(Got::Number(n)) => n,
        Ok(Got::Bytes(b)) => {
            a.0 = b;
            a.0.len() as u64
        }
        Err(e) => {
            a.1 = e;
            FAILED
        }
    }
}

pub static FUNCS: &[(&str, Func)] = &[("LzFilesEvent", event), ("LzFilesPresent", present), ("LzFilesHost", host)];
