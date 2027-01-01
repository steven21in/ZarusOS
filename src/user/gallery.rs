//! System calls for GALLERY.EXE (apps/gallery), the program behind the Gallery.
//! Only the program the desktop started for it may use them (src/galleryapp.rs).
//!
//!   LzGalEvent(*event (40 bytes), ms) -> 0/1     LzGalPresent(surface, x|y, w|h)
//!   LzGalHost(op, text, its length, data, its length): the photos' drive, the bin, sheets
//!     and questions, other apps. The text's parts are apart by zeros. !0: it failed, and
//!     op 1 says why.
//!
//! The program names files by their path on the drive with the photos ("Pictures/Sea.png");
//! `Place` decides what it may touch there. It gets no other drive and no sectors.

use lzapp::gallery::{FAILED, Op};
use super::applink::{self, PIECE, SAVE_MAX, piece, readable, user_text};
use super::win32::{Func, arg};
use super::{Frame, read_user, write_user};
use crate::desktop::galleryapp::{self as app, WIN};
use crate::fat::{DirEntry, Stream, Volume};
use crate::{camera, files, prefs, recycle, sched, time};
use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};
use spin::Mutex;

const PRIVATE: &str = "Zarus Private";
const DEMO_PRIVATE: &str = "Demo Private";
const FAVOURITES: &str = "FAVPICS.TXT";
const FOLDER_FILE: &str = "CAMERA.BIN";
/// Most small texts and lists taken from the program.
const TEXT_MAX: u64 = 1 << 20;

/// Per thread of the program: its last answer, and why something failed last.
static ANSWERS: Mutex<BTreeMap<u64, (Vec<u8>, String)>> = Mutex::new(BTreeMap::new());
/// Files being written piece by piece.
static STREAMS: Mutex<BTreeMap<u64, (Volume, Stream)>> = Mutex::new(BTreeMap::new());
/// The file read last, and when it was looked up (ms): a video is read in many pieces.
static LAST_READ: Mutex<Option<(String, u64, Volume, DirEntry)>> = Mutex::new(None);
/// How long that holds.
const LOOKED_UP_MS: u64 = 500;

/// The program ended: what it left half done goes.
pub fn ended() {
    ANSWERS.lock().clear();
    *LAST_READ.lock() = None;
    let open = core::mem::take(&mut *STREAMS.lock());
    if !open.is_empty() {
        sched::spawn(move || {
            for (v, s) in open.into_values() {
                let _ = v.stream_abort(s);
            }
        });
    }
}

fn event(f: &mut Frame) -> u64 {
    WIN.link.event(f)
}

fn present(f: &mut Frame) -> u64 {
    applink::present(&WIN, f)
}

fn volume() -> Result<Volume, String> {
    let (disk, start) = files::stick().ok_or("No USB stick.")?;
    Volume::open_at(disk, start)
}

/// What is to be done with a file or folder.
#[derive(Clone, Copy, PartialEq)]
enum To {
    Look,
    Change,
}

/// A file or folder the program named, looked up and allowed.
struct Place {
    v: Volume,
    /// The folder it is in, and its name there ("": the top folder itself).
    dir: u32,
    name: String,
    found: Option<DirEntry>,
}

fn is_media(name: &str) -> bool {
    let up = name.to_ascii_uppercase();
    [".PNG", ".JPG", ".JPEG", ".GIF", ".AVI", ".BMP"].iter().any(|e| up.ends_with(e))
}

/// May the program do `to` with `name` in the top folder? `e`: what is there. The system's
/// own files and hidden folders are none of its business.
fn allowed_on_top(name: &str, e: Option<&DirEntry>, to: To) -> bool {
    let is = |n: &str| name.eq_ignore_ascii_case(n);
    if is(PRIVATE) || is(DEMO_PRIVATE) || is(FAVOURITES) {
        return true;
    }
    if is(FOLDER_FILE) || is(recycle::BIN) {
        return to == To::Look;
    }
    if recycle::protected(&[], name) || e.is_some_and(|e| e.attr & 6 != 0) {
        return false;
    }
    // (A new folder, or one that is there; of files only pictures and films.)
    e.is_some_and(|e| e.is_dir) || is_media(name) || (e.is_none() && !name.contains('.'))
}

impl Place {
    fn at(path: &str, to: To) -> Result<Place, String> {
        let v = volume()?;
        let mut dir = v.folder(0);
        let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
        let Some((name, folders)) = parts.split_last() else {
            return if to == To::Look { Ok(Place { v, dir, name: String::new(), found: None }) } else { Err(String::from("That can't be changed.")) };
        };
        if let Some(bad) = parts.iter().find(|p| !crate::fat::dirs_valid_name(p)) {
            return Err(format!("\"{bad}\" can't be a name."));
        }
        let no = |n: &str| Err(format!("\"{n}\" isn't the Gallery's."));
        for (k, part) in folders.iter().enumerate() {
            let e = v.find_name(dir, part)?.filter(|e| e.is_dir).ok_or_else(|| format!("\"{part}\" isn't there any more"))?;
            // (By its long name, which a short one like LAZARU~1 also finds.)
            if k == 0 && !allowed_on_top(&e.name, Some(&e), to) {
                return no(part);
            }
            dir = v.folder(e.first);
        }
        let found = v.find_name(dir, name)?;
        if folders.is_empty() && !allowed_on_top(found.as_ref().map_or(name, |e| &e.name), found.as_ref(), to) {
            return no(name);
        }
        Ok(Place { v, dir, name: String::from(*name), found })
    }

    /// What is there.
    fn there(self) -> Result<(Volume, DirEntry), String> {
        match self.found {
            Some(e) => Ok((self.v, e)),
            None => Err(format!("\"{}\" isn't there any more", self.name)),
        }
    }

    /// The folder's number, for what goes into it.
    fn as_folder(self) -> Result<(Volume, u32), String> {
        if self.name.is_empty() {
            return Ok((self.v, self.dir));
        }
        let (v, e) = self.there()?;
        if !e.is_dir {
            return Err(format!("\"{}\" is a file, not a folder", e.name));
        }
        let n = v.folder(e.first);
        Ok((v, n))
    }
}

/// The file or folder at `path`, to be changed.
fn mine(path: &str) -> Result<(Volume, DirEntry), String> {
    *LAST_READ.lock() = None;
    Place::at(path, To::Change)?.there()
}

/// The same, a file.
fn my_file(path: &str) -> Result<(Volume, DirEntry), String> {
    mine(path).and_then(|(v, e)| if e.is_dir { Err(String::from("that's a folder")) } else { Ok((v, e)) })
}

/// Folders the system or the album needs stay where they are, whatever is in them.
fn may_go(path: &str) -> Result<(), String> {
    let mut parts = path.split('/').filter(|p| !p.is_empty());
    match (parts.next(), parts.next()) {
        (Some(top), None) if recycle::protected(&[], top) && !top.eq_ignore_ascii_case(FAVOURITES) => Err(format!("\"{top}\" is needed by Zarus OS.")),
        _ => Ok(()),
    }
}

fn list(path: &str, name: Option<&str>) -> Result<String, String> {
    let line = |e: &DirEntry| format!("{}\t{}\t{}\t{}\t{}\n", e.attr as u32 | (e.is_dir as u32) << 4, e.date, e.time, e.size, e.name);
    match name {
        Some(n) => {
            let whole = if path.is_empty() { String::from(n) } else { format!("{path}/{n}") };
            // (No answer for what isn't ours, as if it weren't there.)
            Ok(Place::at(&whole, To::Look).ok().and_then(|p| p.found).map_or(String::new(), |e| line(&e)))
        }
        None => {
            let (v, dir) = Place::at(path, To::Look)?.as_folder()?;
            let mut t = String::new();
            for e in v.list_dir(dir)?.iter().filter(|e| e.name != "." && e.name != "..") {
                t.push_str(&line(e));
            }
            Ok(t)
        }
    }
}

/// Up to `room` bytes of the file at `path` from `from` on, into the program at `to`.
fn read(path: &str, from: u64, to: u64, room: usize) -> Result<u64, String> {
    let now = time::uptime_ms();
    let known = LAST_READ.lock().take().filter(|l| l.0 == path && now - l.1 < LOOKED_UP_MS);
    let (at, v, e) = match known {
        Some((_, at, v, e)) => (at, v, e),
        None => {
            let (v, e) = Place::at(path, To::Look)?.there()?;
            (now, v, e)
        }
    };
    if e.is_dir {
        return Err(String::from("that's a folder"));
    }
    let mut b = alloc::vec![0u8; (e.size as u64).saturating_sub(from).min(room.min(PIECE) as u64) as usize];
    let n = if b.is_empty() { 0 } else { v.read_file_range(e.first, e.size as u64, from, &mut b)? };
    *LAST_READ.lock() = Some((String::from(path), at, v, e));
    if n > 0 && !write_user(to, &b[..n]) { Err(String::from("no room for it")) } else { Ok(n as u64) }
}

fn write(path: &str, at: u64, len: usize) -> Result<u64, String> {
    if len > SAVE_MAX || !readable(at, len) {
        return Err(String::from("The file could not be read."));
    }
    *LAST_READ.lock() = None;
    let p = Place::at(path, To::Change)?;
    let e = match p.found {
        Some(e) if e.is_dir => return Err(String::from("that's a folder")),
        Some(e) => e,
        None => p.v.create_file_in(p.dir, &p.name)?,
    };
    p.v.replace_with(&e.entry(), len, piece(at), |_| {})?;
    Ok(0)
}

fn rename(path: &str, to: &str, name: &str) -> Result<u64, String> {
    may_go(path)?;
    let whole = if to.is_empty() { String::from(name) } else { format!("{to}/{name}") };
    let (v, e) = mine(path)?;
    let p = Place::at(&whole, To::Change)?;
    v.rename_entry(&e, p.dir, name)?;
    Ok(0)
}

/// Save (address, length) pairs of the program's memory, one after another, as the next
/// photo or video.
fn save_media(prefix: &str, ext: &str, at: u64, len: usize) -> Result<String, String> {
    if !matches!(prefix, "IMG_" | "VID_") || !matches!(ext, "PNG" | "JPG" | "GIF" | "AVI") {
        return Err(String::from("not a photo or video"));
    }
    let list = read_user(at, len.min(1 << 20) as u64).ok_or("The file could not be read.")?;
    let n = |b: &[u8]| u64::from_le_bytes(b.try_into().unwrap_or_default());
    let mut parts: Vec<(usize, u64)> = Vec::new(); // where each starts in the file, and in memory
    let mut total = 0usize;
    for p in list.as_chunks::<16>().0 {
        let (from, long) = (n(&p[..8]), n(&p[8..]) as usize);
        if long == 0 {
            continue;
        }
        parts.push((total, from));
        total = total.saturating_add(long);
        if total > SAVE_MAX || !readable(from, long) {
            return Err(String::from("The file could not be read."));
        }
    }
    let fill = |from: usize, out: &mut [u8]| {
        let mut done = 0;
        while done < out.len() {
            let k = parts.partition_point(|p| p.0 <= from + done) - 1;
            let end = parts.get(k + 1).map_or(total, |p| p.0);
            let n = (end - (from + done)).min(out.len() - done);
            piece(parts[k].1)(from + done - parts[k].0, &mut out[done..done + n]);
            done += n;
        }
    };
    camera::save_media_with(prefix, ext, total, fill)
}

fn stream(id: &str) -> Result<(u64, Volume, Stream), String> {
    let id = id.parse().unwrap_or(0);
    STREAMS.lock().remove(&id).map(|(v, s)| (id, v, s)).ok_or_else(|| String::from("no such file is being written"))
}

fn bin_list() -> Result<String, String> {
    let (disk, start) = files::stick().ok_or("No USB stick.")?;
    let mut t = String::new();
    for i in recycle::list(disk, start)? {
        t.push_str(&format!("{}\t{}\t{}\t{}\t{}\t{}/{}\n", i.id, i.dir as u8, i.size, i.date, i.time, i.folder.join("/"), i.name));
    }
    Ok(t)
}

/// Lines of paths go to the Recycle Bin.
fn to_bin(paths: &str) -> Result<u64, String> {
    let (disk, start) = files::stick().ok_or("No USB stick.")?;
    let mut all = Vec::new();
    for p in paths.lines().filter(|p| !p.is_empty()) {
        may_go(p)?;
        mine(p)?;
        let mut names: Vec<String> = p.split('/').filter(|n| !n.is_empty()).map(String::from).collect();
        let Some(name) = names.pop() else { continue };
        all.push((names, name));
    }
    recycle::delete_list(disk, start, &all)?;
    Ok(all.len() as u64)
}

/// How things are, for the program's own drawing.
fn facts() -> String {
    let (y, mo, d, _) = time::date().unwrap_or((2026, 1, 1, 0));
    let (h, mi) = time::clock().unwrap_or((0, 0));
    let of = |a: &core::sync::atomic::AtomicU8| a.load(Ordering::Relaxed);
    let (bar, height) = app::sizes();
    format!(
        "year {y}\nmonth {mo}\nday {d}\nhour {h}\nminute {mi}\noldest {}\nsize {}\nclock12 {}\ndates {}\nbar {bar}\nheight {height}\n",
        of(&prefs::GALLERY_OLDEST),
        of(&prefs::GALLERY_SIZE),
        of(&prefs::CLOCK12),
        of(&prefs::DATE)
    )
}

/// What an operation gives back: a number, or a text to be fetched (`2`).
enum Got {
    Number(u64),
    Text(String),
}

fn host(f: &mut Frame) -> u64 {
    if !WIN.link.ours() {
        return FAILED;
    }
    let (data, len) = (arg(f, 3), arg(f, 4));
    let me = sched::current_id();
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
        // A typed text: only from here into the program, then it is gone.
        Op::Typed => {
            let Some(mut t) = app::take_typed() else { return FAILED };
            let n = t.len().min(len as usize);
            let ok = write_user(data, &t.as_bytes()[..n]);
            app::wipe(&mut t);
            return if ok { n as u64 } else { FAILED };
        }
        _ => {}
    }
    let r = (|| -> Result<Got, String> {
        use Got::{Number, Text};
                Ok(match op {
            Op::List => Text(list(text(0), t.split('\0').nth(1))?),
            Op::Read => Number(read(text(1), number(0), data, len as usize)?),
            Op::Write => Number(write(text(0), data, len as usize)?),
            Op::NewFile | Op::NewDir => {
                *LAST_READ.lock() = None;
                let p = Place::at(text(0), To::Change)?;
                if op == Op::NewFile { p.v.create_file_in(p.dir, &p.name)? } else { p.v.create_dir_in(p.dir, &p.name)? };
                Number(0)
            }
            Op::Rename => Number(rename(text(0), text(1), text(2))?),
            Op::Delete | Op::DeleteTree => {
                may_go(text(0))?;
                let (v, e) = mine(text(0))?;
                Number(if op == Op::Delete { v.delete_entry(&e).map(|_| 1)? } else { v.delete_tree(&e)? as u64 })
            }
            Op::Attr => {
                let (v, e) = mine(text(0))?;
                // (What makes it a folder stays as it is.)
                v.set_attr(&e, number(1) as u8 & 0x27 | if e.is_dir { 0x10 } else { 0 })?;
                Number(0)
            }
            Op::Date => {
                let (v, e) = mine(text(0))?;
                v.set_date(&e, number(1) as u16, number(2) as u16)?;
                Number(0)
            }
            Op::Wipe => {
                let (v, e) = my_file(text(0))?;
                v.wipe(&e.entry())?;
                Number(0)
            }
            Op::StreamStart => {
                static NEXT: AtomicU64 = AtomicU64::new(1);
                let n = number(0) as usize;
                if n > u32::MAX as usize || STREAMS.lock().len() >= 4 {
                    return Err(String::from("too much at once"));
                }
                let v = volume()?;
                let s = v.stream_start(n)?;
                let id = NEXT.fetch_add(1, Ordering::Relaxed);
                STREAMS.lock().insert(id, (v, s));
                Number(id)
            }
            Op::StreamPush => {
                let d = read_user(data, len.min(PIECE as u64)).ok_or("The file could not be read.")?;
                let (id, v, mut s) = stream(text(0))?;
                let r = v.stream_push(&mut s, &d);
                STREAMS.lock().insert(id, (v, s));
                r?;
                Number(0)
            }
            Op::StreamFinish => {
                let (_, v, s) = stream(text(0))?;
                match my_file(text(1)) {
                    Ok((_, e)) => v.stream_finish(s, &e.entry())?,
                    Err(e) => {
                        let _ = v.stream_abort(s);
                        return Err(e);
                    }
                }
                Number(0)
            }
            Op::StreamAbort => {
                let (_, v, s) = stream(text(0))?;
                v.stream_abort(s)?;
                Number(0)
            }
            Op::BinList => Text(bin_list()?),
            Op::Restore | Op::Purge => {
                let (disk, start) = files::stick().ok_or("No USB stick.")?;
                *LAST_READ.lock() = None;
                if text(0).is_empty() {
                    return Err(String::from("Not the whole bin."));
                }
                if op == Op::Restore {
                    recycle::restore(disk, start, text(0))?;
                } else {
                    recycle::purge(disk, start, Some(text(0)))?;
                }
                Number(0)
            }
            Op::ToBin => Number(to_bin(&user_text(data, len.min(TEXT_MAX)))?),
            Op::Undo => {
                *LAST_READ.lock() = None;
                Text(recycle::undo()?)
            }
            Op::CameraFolder => {
                app::use_folder(text(0));
                Number(0)
            }
            Op::SetFolder => {
                Place::at(text(0), To::Change)?.as_folder()?;
                app::keep_folder(text(0))?;
                Number(0)
            }
            Op::SaveMedia => Text(save_media(text(0), text(1), data, len as usize)?),
            Op::ForgetLast => {
                camera::forget_last_photo(text(0));
                app::newest_thumb_soon();
                Number(0)
            }
            Op::Unlearn => {
                crate::camsmart::load();
                crate::camsmart::deleted(text(0));
                Number(0)
            }
            Op::Notify => {
                app::say(text(0), text(1));
                Number(0)
            }
            Op::Ask => {
                app::ask(number(0) as i32, text(1), text(2));
                Number(0)
            }
            Op::Sheet => {
                app::sheet(number(0) as i32, text(1), text(2))?;
                Number(0)
            }
            Op::SheetError | Op::SheetCancel => {
                app::sheet_says((op == Op::SheetError).then(|| String::from(text(0))));
                Number(0)
            }
            Op::Menu => {
                app::open_menu(number(0) as usize, number(1) as usize);
                Number(0)
            }
            Op::Wallpaper => {
                let (v, e) = Place::at(text(0), To::Look)?.there()?;
                app::wallpaper(v, e);
                Number(0)
            }
            Op::Draw => {
                let p = Place::at(text(0), To::Look)?;
                let parent = p.dir;
                let (v, e) = p.there()?;
                app::edit(&v, &e, parent);
                Number(0)
            }
            Op::Camera => {
                app::open_camera();
                Number(0)
            }
            Op::Prefs => {
                prefs::GALLERY_OLDEST.store(number(0).min(1) as u8, Ordering::Relaxed);
                prefs::set(&prefs::GALLERY_SIZE, number(1).min(2) as u8);
                Number(0)
            }
            Op::Info if text(0) == "now" => Number(app::now()),
            Op::Info => Text(facts()),
            Op::FilesChanged => {
                *LAST_READ.lock() = None;
                files::refresh_here();
                crate::desktop::files_changed();
                Number(0)
            }
            Op::Activity => {
                crate::idle::activity();
                Number(0)
            }
            Op::Report => {
                WIN.report(t.clone());
                Number(0)
            }
            Op::Log => {
                crate::println!("[gallery] {}", text(0).chars().take(500).collect::<String>());
                Number(0)
            }
            Op::Full => Number(app::set_full(text(0) == "1") as u64),
            Op::Command => Text(app::next_command().ok_or("nothing was chosen")?),
            Op::Keep => {
                app::keep(text(0));
                Number(0)
            }
            Op::Kept => Text(app::kept()),
            Op::Asked => Text(app::asked().ok_or("nothing was asked")?),
            Op::Reply => {
                app::replied(text(0));
                Number(0)
            }
            // (Above.)
            Op::Error | Op::Answer | Op::Typed => Number(0),
        })
    })();
    let mut all = ANSWERS.lock();
    let a = all.entry(me).or_default();
    match r {
        Ok(Got::Number(n)) => n,
        Ok(Got::Text(t)) => {
            a.0 = t.into_bytes();
            a.0.len() as u64
        }
        Err(e) => {
            a.1 = e;
            FAILED
        }
    }
}

pub static FUNCS: &[(&str, Func)] = &[("LzGalEvent", event), ("LzGalPresent", present), ("LzGalHost", host)];
