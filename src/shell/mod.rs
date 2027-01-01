//! The shell in the Terminal: a command line with Linux habits (folders, pipes, files,
//! variables, history, Tab) on Zarus OS's own commands.
//!
//! `parse.rs` splits the line, `cmds.rs` has the Linux-style commands, `fs.rs` the disk.
//! Names not found there are Zarus OS's system commands (ui.rs `run`: wifi, gpu,
//! touch...), then programs (.exe) in the folder. Commands from buttons and from the PC
//! don't come through here: they go straight to `ui::run` on their own thread, and what
//! they print is in the System Log.

mod cmds;
mod fs;
mod parse;
mod regex;

use crate::field::Field;
use crate::framebuffer::colors;
use crate::input::type_into;
use crate::term;
use crate::xhci::{Key, MOD_CTRL, MOD_SHIFT};
use alloc::collections::{BTreeMap, VecDeque};
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use parse::{Redirect, When, Word};
use spin::Mutex;

// ---- keys ----

/// Keys waiting for the command line. The drivers only queue them here, so a slow
/// command never holds up input.
static KEYS: Mutex<VecDeque<Key>> = Mutex::new(VecDeque::new());

pub fn key(k: Key) {
    let mut q = KEYS.lock();
    if q.len() < 4096 {
        q.push_back(k);
    }
}

/// A command is running (the prompt isn't shown).
static BUSY: AtomicBool = AtomicBool::new(false);
/// Counts the command lines, so a late look can tell whether the same one still runs.
static LINES_RUN: AtomicU64 = AtomicU64::new(0);
/// How long a command may take to stop before the Terminal says why nothing happens.
const STOP_MS: u64 = 1500;
/// Ctrl+C was pressed: the running command should stop.
static STOP: AtomicBool = AtomicBool::new(false);

pub fn stopped() -> bool {
    STOP.load(Ordering::Relaxed)
}

/// Keys the Terminal takes before the desktop's shortcuts. True: taken.
pub fn shortcut(mods: u8, code: u8) -> bool {
    match (mods, code) {
        // Ctrl+C: stop what runs; else copy what is selected, or drop the line being typed.
        (MOD_CTRL, 0x06) => {
            term::to_end();
            // What earlier commands left running in the background stops too.
            term::cancel_started();
            if BUSY.load(Ordering::SeqCst) {
                if !STOP.swap(true, Ordering::SeqCst) {
                    crate::sched::spawn(explain_wait);
                }
                if crate::user::terminal_foreground() {
                    // Ending a program waits for its threads: not on the keyboard's thread.
                    crate::sched::spawn(crate::user::stop_foreground);
                }
                without_queued_keys();
            } else {
                key(Key::Shortcut(mods, code));
            }
            true
        }
        // Page Up / Page Down, with or without Shift.
        (0 | MOD_SHIFT, 0x4B | 0x4E) => {
            let page = term::page().saturating_sub(1) as isize;
            term::scroll(if code == 0x4B { page } else { -page });
            true
        }
        // Ctrl+Insert and Shift+Insert: the desktop's Copy and Paste.
        (_, 0x49) => false,
        // The Terminal's own Ctrl+B, D, E, F, H, K, L, N, P, R, U, W.
        (MOD_CTRL, 0x05 | 0x07 | 0x08 | 0x09 | 0x0B | 0x0E | 0x0F | 0x11 | 0x13 | 0x15 | 0x18 | 0x1A) => {
            key(Key::Shortcut(mods, code));
            true
        }
        // What every text box has: Home, End, Ctrl+arrows, Shift to select, Ctrl+A, X, V, Z...
        _ if crate::field::edit(mods, code).is_some() => {
            key(Key::Shortcut(mods, code));
            true
        }
        // Shift with Up or Down.
        (MOD_SHIFT, 0x51 | 0x52) => {
            key(if code == 0x52 { Key::Up } else { Key::Down });
            true
        }
        _ => false,
    }
}

/// A few steps can't be cut short (a USB reset, writing a file). Say so if one is under way.
fn explain_wait() {
    let line = LINES_RUN.load(Ordering::SeqCst);
    crate::sched::sleep_ms(STOP_MS);
    if stopped() && BUSY.load(Ordering::SeqCst) && LINES_RUN.load(Ordering::SeqCst) == line {
        term::write(Some(colors::DIM), "Stopping as soon as this step is finished...\n");
    }
}

fn without_queued_keys() {
    KEYS.lock().clear();
}

// ---- the command line ----

/// Earlier command lines, oldest first.
static HISTORY: Mutex<Vec<String>> = Mutex::new(Vec::new());
const HISTORY_FILE: &str = "ZARUS/history.txt";
const HISTORY_MAX: usize = 500;

/// The line being typed now, or the part of it that is selected, for Copy (nothing while
/// it is a password).
static LINE: Mutex<String> = Mutex::new(String::new());
/// `LINE` is only a part.
static SELECTED: AtomicBool = AtomicBool::new(false);

pub fn current_line() -> String {
    LINE.lock().clone()
}

pub fn line_selected() -> bool {
    SELECTED.load(Ordering::SeqCst)
}

/// A command waiting for a secret line (a password): the characters show as `*`, the
/// line goes to this function instead of the shell, and nothing of it is kept.
static SECRET: Mutex<Option<fn(String)>> = Mutex::new(None);

/// Ask for a secret: the next line typed goes to `then`.
pub fn ask_secret(question: &str, then: fn(String)) {
    term::write(None, &format!("{question}\n"));
    *SECRET.lock() = Some(then);
}

/// Drop a password question nobody answered (the Terminal was left).
pub fn cancel_secret() {
    if SECRET.lock().take().is_some() {
        term::write(None, "(password question cancelled)\n");
    }
}

/// Longest command line (letters).
const LINE_MAX: usize = 4000;

struct Editor {
    text: Field,
    /// Which history entry is shown (None: the line being typed), and that line.
    hist: Option<usize>,
    draft: String,
    /// The last key was Tab: a second one lists the choices.
    tabbed: bool,
}

enum Typed {
    Line(String),
    /// Ctrl+C (shown as ^C at the end of the line), or `until` said to stop waiting.
    Nothing,
    /// Ctrl+D on an empty line.
    End,
}

impl Editor {
    fn new(secret: bool) -> Editor {
        let text = Field::new(LINE_MAX);
        Editor { text: if secret { text.secret() } else { text }, hist: None, draft: String::new(), tabbed: false }
    }

    /// The text before the cursor.
    fn before(&self) -> &str {
        &self.text[..self.text.at()]
    }

    fn history(&mut self, up: bool) {
        let h = HISTORY.lock();
        let next = match (self.hist, up) {
            (_, true) if h.is_empty() => return,
            (None, false) => return,
            (None, true) => {
                self.draft = String::from(&*self.text);
                Some(h.len() - 1)
            }
            (Some(i), true) => Some(i.saturating_sub(1)),
            (Some(i), false) if i + 1 < h.len() => Some(i + 1),
            (Some(_), false) => None,
        };
        let t = next.and_then(|i| h.get(i)).cloned();
        drop(h);
        self.hist = next;
        self.text.set(&t.unwrap_or_else(|| core::mem::take(&mut self.draft)));
    }

    /// Ctrl+R: the newest earlier line with what is typed in it; again for older ones.
    fn search(&mut self) {
        let h = HISTORY.lock();
        if self.hist.is_none() {
            self.draft = String::from(&*self.text);
        }
        let from = self.hist.unwrap_or(h.len());
        if let Some(i) = h[..from.min(h.len())].iter().rposition(|l| l.contains(self.draft.as_str())) {
            self.text.set(&h[i]);
            drop(h);
            self.hist = Some(i);
        }
    }

    /// Apply one key. Some: the line is done.
    fn key(&mut self, k: Key, commands: bool, secret: bool) -> Option<Typed> {
        let tabbed = core::mem::take(&mut self.tabbed);
        match k {
            Key::Enter => return Some(Typed::Line(String::from(&*self.text))),
            Key::Tab if commands => self.tabbed = self.complete(tabbed),
            Key::Tab => {}
            Key::Escape => self.text.clear(),
            Key::Up | Key::Shortcut(MOD_CTRL, 0x13) if commands => self.history(true),
            Key::Down | Key::Shortcut(MOD_CTRL, 0x11) if commands => self.history(false),
            Key::Shortcut(MOD_CTRL, 0x15) if commands => self.search(),
            // Copied: the next Ctrl+C is the usual one again.
            Key::Shortcut(MOD_CTRL, 0x06) if !secret && !self.text.selected().is_empty() => {
                type_into(&mut self.text, k);
                let at = self.text.at();
                self.text.put(at, at);
            }
            Key::Shortcut(MOD_CTRL, 0x06) => return Some(Typed::Nothing),
            Key::Shortcut(MOD_CTRL, 0x07) if self.text.is_empty() => return Some(Typed::End),
            Key::Shortcut(MOD_CTRL, 0x0F) => term::clear(),
            // The Linux ways for some of them: Ctrl+B, F, H, D, E.
            Key::Shortcut(MOD_CTRL, 0x05) => drop(type_into(&mut self.text, Key::Left)),
            Key::Shortcut(MOD_CTRL, 0x09) => drop(type_into(&mut self.text, Key::Right)),
            Key::Shortcut(MOD_CTRL, 0x0B) => self.text.back(),
            Key::Shortcut(MOD_CTRL, 0x07) => drop(type_into(&mut self.text, Key::Shortcut(0, 0x4C))),
            Key::Shortcut(MOD_CTRL, 0x08) => drop(type_into(&mut self.text, Key::Shortcut(0, 0x4D))),
            // Ctrl+K, U, W: off with what is after the cursor, before it, or the word before.
            Key::Shortcut(MOD_CTRL, 0x0E) => self.text.exchange(self.text.at()..self.text.len(), ""),
            Key::Shortcut(MOD_CTRL, 0x18) => self.text.exchange(0..self.text.at(), ""),
            Key::Shortcut(MOD_CTRL, 0x1A) => {
                let from = self.before().trim_end_matches(' ').rfind(' ').map_or(0, |i| i + 1);
                self.text.exchange(from..self.text.at(), "");
            }
            k => drop(type_into(&mut self.text, k)),
        }
        None
    }

    /// Tab: finish the command, file or folder name before the cursor. Several fit:
    /// as far as they agree, and `list` (a second Tab) shows them. Returns whether
    /// there was a choice.
    fn complete(&mut self, list: bool) -> bool {
        // The word before the cursor (`\ ` is a space in a name).
        let line: Vec<(usize, char)> = self.before().char_indices().collect();
        let mut n = line.len();
        while n > 0 && (!" |;&<>".contains(line[n - 1].1) || n > 1 && line[n - 2].1 == '\\') {
            n -= 1;
        }
        let start = line.get(n).map_or(self.text.at(), |c| c.0);
        let raw = String::from(&self.text[start..self.text.at()]);
        let typed = raw.replace("\\ ", " ").replace(['"', '\''], "");
        let before = String::from(&self.text[..start]);
        let first = before.trim_end().is_empty() || before.trim_end().ends_with(['|', ';', '&']);
        let (folder, name) = typed.rsplit_once('/').map_or(("", typed.as_str()), |(f, n)| (if f.is_empty() { "/" } else { f }, n));
        let mut names: Vec<(String, bool)> = Vec::new();
        if first && !typed.contains('/') {
            names.extend(command_names().into_iter().filter(|n| n.starts_with(name)).map(|n| (n, false)));
        }
        if let Ok(v) = fs::volume() {
            if let Ok(fs::Found::Folder(c, _)) = fs::find(&v, &fs::resolve(folder)) {
                for e in fs::list(&v, c).unwrap_or_default() {
                    let fits = e.name.to_lowercase().starts_with(&name.to_lowercase());
                    let runs = e.is_dir || e.name.to_lowercase().ends_with(".exe") || e.name.to_lowercase().ends_with(".sh");
                    if fits && (!fs::hidden(&e) || name.starts_with('.')) && (!first || runs) {
                        names.push((e.name.clone(), e.is_dir));
                    }
                }
            }
        }
        names.sort();
        names.dedup();
        let Some((one, _)) = names.first() else { return false };
        // How far they all agree.
        let mut common: Vec<char> = one.chars().collect();
        for (n, _) in &names[1..] {
            let same = common.iter().zip(n.chars()).take_while(|(a, b)| a.to_lowercase().eq(b.to_lowercase())).count();
            common.truncate(same);
        }
        let single = names.len() == 1;
        if single || common.len() > name.chars().count() {
            let mut new: String = typed[..typed.len() - name.len()].into();
            new.extend(common.iter());
            let mut new = new.replace(' ', "\\ ");
            if single {
                new.push(if names[0].1 { '/' } else { ' ' });
            }
            self.text.exchange(start..self.text.at(), &new);
            return false;
        }
        if list {
            term::end_input(true);
            let all: Vec<(String, _)> = names.into_iter().map(|(n, d)| (if d { n + "/" } else { n }, if d { colors::ACCENT } else { colors::TEXT })).collect();
            cmds::columns(&all);
        }
        true
    }
}

/// Every command there is (for Tab and "did you mean").
fn command_names() -> Vec<String> {
    let mut v: Vec<String> = cmds::LIST.iter().map(|c| String::from(c.0)).collect();
    v.extend(crate::ui::COMMANDS.iter().map(|c| String::from(*c)));
    v.extend(VARS.lock().aliases.keys().cloned());
    v.sort();
    v.dedup();
    v
}

/// Read a line. `until`: checked while waiting; true ends the wait.
fn read_line(prompt: &[(crate::framebuffer::Color, &str)], secret: bool, commands: bool, until: &dyn Fn() -> bool) -> Typed {
    let mut e = Editor::new(secret);
    let mut shown = false;
    let r = loop {
        if until() {
            term::end_input(false);
            break Typed::Nothing;
        }
        let k = KEYS.lock().pop_front();
        match k {
            Some(k) => {
                term::to_end();
                if let Some(done) = e.key(k, commands, secret) {
                    // (Ctrl+C is shown at the end of the line it dropped.)
                    let mut t = String::from(&*e.text);
                    if k == Key::Shortcut(MOD_CTRL, 0x06) {
                        t.push_str("^C");
                    }
                    let end = t.chars().count();
                    term::show_input(prompt, &t, end, end..end, secret);
                    term::end_input(true);
                    break done;
                }
                shown = false;
                // More keys waiting (pasted text): draw once, after them.
                if !KEYS.lock().is_empty() {
                    continue;
                }
            }
            None if shown && crate::power::asleep() => crate::sched::sleep_ms(50),
            None if shown => crate::sched::sleep_lazy(5, 64), // (a key ends the quiet)
            None => {}
        }
        if !shown {
            let letter = |byte: usize| e.text[..byte].chars().count();
            let sel = e.text.selected();
            term::show_input(prompt, &e.text, letter(e.text.at()), letter(sel.start)..letter(sel.end), secret);
            SELECTED.store(!sel.is_empty() && !secret, Ordering::SeqCst);
            *LINE.lock() = String::from(if secret { "" } else if sel.is_empty() { &*e.text } else { &e.text[sel] });
            shown = true;
        }
    };
    LINE.lock().clear();
    SELECTED.store(false, Ordering::SeqCst);
    e.text.wipe();
    r
}

// ---- variables ----

struct Vars {
    vars: BTreeMap<String, String>,
    aliases: BTreeMap<String, String>,
}
static VARS: Mutex<Vars> = Mutex::new(Vars { vars: BTreeMap::new(), aliases: BTreeMap::new() });
/// How the last command ended (`$?`): 0 = well.
static STATUS: AtomicI32 = AtomicI32::new(0);

pub const HOST: &str = "zarusos";

/// The signed-in person's name as Linux would write it.
fn user() -> String {
    let n: String = crate::accounts::current_account().name.to_lowercase().chars().filter(|c| c.is_alphanumeric()).collect();
    if n.is_empty() { String::from("user") } else { n }
}

fn var(name: &str) -> String {
    match name {
        "?" => format!("{}", STATUS.load(Ordering::Relaxed)),
        "PWD" => fs::show(&fs::cwd()),
        "HOME" => String::from("/"),
        "USER" | "LOGNAME" => user(),
        "HOSTNAME" => String::from(HOST),
        "SHELL" => String::from("zarus"),
        n => VARS.lock().vars.get(n).cloned().unwrap_or_default(),
    }
}

// ---- running ----

/// The Terminal's thread.
pub fn session() {
    term::speak_always(crate::sched::current_stack());
    crate::cprint!(colors::ACCENT, "Zarus OS {}\n", crate::version::VERSION);
    crate::println!("Type help for the commands. Tab finishes names, Up shows earlier lines.");
    crate::cprint!(colors::DIM, "System messages are in Control Panel > System Log (or type dmesg).\n\n");
    load_history();
    loop {
        BUSY.store(false, Ordering::SeqCst);
        if SECRET.lock().is_some() {
            let r = read_line(&[(colors::OK, "password: ")], true, false, &|| SECRET.lock().is_none());
            let then = SECRET.lock().take();
            BUSY.store(true, Ordering::SeqCst);
            if let (Some(then), Typed::Line(line)) = (then, r) {
                then(line);
            }
            continue;
        }
        let (who, path) = (format!("{}@{HOST}", user()), fs::show(&fs::cwd()));
        let failed = STATUS.load(Ordering::Relaxed) != 0;
        let prompt = [(colors::OK, who.as_str()), (colors::TEXT, ":"), (colors::ACCENT, path.as_str()), (if failed { colors::RED } else { colors::TEXT }, "$ ")];
        let Typed::Line(line) = read_line(&prompt, false, true, &|| SECRET.lock().is_some()) else { continue };
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let line = match recall(line) {
            Ok(l) => l,
            Err(e) => {
                term::error(&format!("{e}\n"));
                continue;
            }
        };
        remember(&line);
        crate::serial_log!("$ {line}");
        STOP.store(false, Ordering::SeqCst);
        LINES_RUN.fetch_add(1, Ordering::SeqCst);
        BUSY.store(true, Ordering::SeqCst);
        run_line(&line, 0);
        if stopped() {
            term::write(Some(colors::DIM), "^C\n");
            STATUS.store(130, Ordering::Relaxed);
        }
    }
}

/// `!!`, `!12`, `!wi`: an earlier line again.
fn recall(line: &str) -> Result<String, String> {
    let Some(what) = line.strip_prefix('!').filter(|w| !w.is_empty() && !w.starts_with(' ')) else { return Ok(String::from(line)) };
    let h = HISTORY.lock();
    let found = if what == "!" {
        h.last()
    } else if let Ok(n) = what.parse::<usize>() {
        h.get(n.wrapping_sub(1))
    } else {
        h.iter().rev().find(|l| l.starts_with(what))
    };
    let l = found.cloned().ok_or_else(|| format!("{line}: no such line in the history"))?;
    drop(h);
    term::write(Some(colors::DIM), &format!("{l}\n"));
    Ok(l)
}

fn load_history() {
    // The disk may still be starting up.
    for _ in 0..20 {
        if fs::volume().is_ok() {
            break;
        }
        crate::sched::sleep_ms(250);
    }
    if let Some(b) = fs::volume().and_then(|v| v.read_path(HISTORY_FILE)).ok().flatten() {
        *HISTORY.lock() = String::from_utf8_lossy(&b).lines().map(String::from).collect();
    }
}

fn remember(line: &str) {
    let mut h = HISTORY.lock();
    if h.last().is_some_and(|l| l == line) {
        return;
    }
    h.push(String::from(line));
    if h.len() > HISTORY_MAX {
        h.remove(0);
    }
    drop(h);
    save_history();
}

/// Save soon, on its own thread: several lines typed quickly are one write.
fn save_history() {
    static WAITING: AtomicBool = AtomicBool::new(false);
    if WAITING.swap(true, Ordering::SeqCst) {
        return;
    }
    crate::sched::spawn_named("Terminal history", || {
        term::hush();
        crate::sched::sleep_ms(3000);
        WAITING.store(false, Ordering::SeqCst);
        let text = HISTORY.lock().join("\n");
        if let Err(e) = fs::volume().and_then(|v| v.write_path(HISTORY_FILE, text.as_bytes())) {
            crate::println!("terminal: couldn't save the history: {e}");
        }
    });
}

/// What a command gets besides its words.
pub struct Ctx {
    /// What `|` or `<` feeds it.
    pub input: Option<Vec<u8>>,
    /// Scripts inside scripts.
    pub depth: usize,
}

/// Run a whole line. Returns how it ended (0 = well), also kept for `$?`.
pub fn run_line(line: &str, depth: usize) -> i32 {
    let list = match parse::parse(line) {
        Ok(l) => l,
        Err(e) => {
            term::error(&format!("{e}\n"));
            STATUS.store(2, Ordering::Relaxed);
            return 2;
        }
    };
    let mut status = STATUS.load(Ordering::Relaxed);
    for (when, pipe) in list {
        if stopped() {
            break;
        }
        let go = match when {
            When::Always => true,
            When::IfOk => status == 0,
            When::IfFailed => status != 0,
        };
        if go {
            status = run_pipe(&pipe, depth);
            STATUS.store(status, Ordering::Relaxed);
        }
    }
    status
}

fn run_pipe(pipe: &[parse::Command], depth: usize) -> i32 {
    let mut input: Option<Vec<u8>> = None;
    let mut status = 0;
    for (k, cmd) in pipe.iter().enumerate() {
        if stopped() {
            return 130;
        }
        let mut ctx = Ctx { input: input.take(), depth };
        let mut to: Option<(Vec<String>, bool)> = None;
        for (r, w) in &cmd.redirects {
            let name = parse::text(&parse::expand(w, &var));
            let path = fs::resolve(&name);
            let result = match r {
                Redirect::From => fs::read(&path).map(|b| ctx.input = Some(b)),
                // Checked before the command runs, not after.
                _ => fs::may_change(&path).map(|()| to = Some((path, *r == Redirect::Append))),
            };
            if let Err(e) = result {
                term::error(&format!("{name}: {e}\n"));
                return 1;
            }
        }
        let piped = k + 1 < pipe.len();
        // A script's own commands are inside its pipe already.
        let collect = piped || to.is_some();
        if collect {
            term::capture_start();
        }
        status = run_command(&cmd.words, &mut ctx);
        let out = if collect { term::capture_end() } else { Vec::new() };
        if let Some((path, append)) = to {
            let mut data = if append { fs::read(&path).unwrap_or_default() } else { Vec::new() };
            data.extend_from_slice(&out);
            if let Err(e) = fs::write(&path, &data) {
                term::error(&format!("{}: {e}\n", fs::show(&path)));
                return 1;
            }
            fs::changed();
            input = piped.then(Vec::new);
        } else if piped {
            input = Some(out);
        }
    }
    status
}

fn run_command(words: &[Word], ctx: &mut Ctx) -> i32 {
    // An alias replaces the first word (once: `alias ls="ls -l"` is fine).
    let alias = words.first().and_then(|w| VARS.lock().aliases.get(&parse::text(w)).cloned());
    let mut all: Vec<Word> = Vec::new();
    if let Some(a) = alias {
        match parse::parse(&a) {
            Ok(p) if p.len() == 1 && p[0].1.len() == 1 => all.extend(p[0].1[0].words.iter().cloned()),
            _ => {
                term::error("this alias isn't a single command\n");
                return 2;
            }
        }
        all.extend_from_slice(&words[1..]);
    } else {
        all.extend_from_slice(words);
    }
    // NAME=value in front.
    let mut set = Vec::new();
    while let Some((n, v)) = all.first().and_then(parse::assignment) {
        set.push((n, parse::text(&parse::expand(&v, &var))));
        all.remove(0);
    }
    let set_any = !set.is_empty();
    for (n, v) in set {
        VARS.lock().vars.insert(n, v);
    }
    let mut args: Vec<String> = Vec::new();
    for w in &all {
        let w = parse::expand(w, &var);
        let p = parse::pattern(&w);
        let text = parse::text(&w);
        // A word that was only an unset variable disappears.
        if text.is_empty() && w.iter().all(|x| x.quote == ' ') {
            continue;
        }
        match parse::is_pattern(&p).then(|| fs::glob(&p)).flatten() {
            Some(names) => args.extend(names),
            None => args.push(text),
        }
    }
    if args.is_empty() {
        return if set_any { 0 } else { STATUS.load(Ordering::Relaxed) };
    }
    run_args(&args, ctx)
}

/// Run a command whose words are ready.
fn run_args(args: &[String], ctx: &mut Ctx) -> i32 {
    let Some(name) = args.first().cloned() else { return 0 };
    if let Some(c) = cmds::LIST.iter().find(|c| c.0 == name) {
        return (c.3)(args, ctx);
    }
    // Zarus OS's own commands take the rest of the line as it is.
    if crate::ui::COMMANDS.contains(&name.as_str()) {
        return system(&args.join(" "));
    }
    run_program(args, ctx)
}

/// One of Zarus OS's system commands, and the program it may have started.
pub fn system(line: &str) -> i32 {
    crate::user::clear_code();
    crate::ui::run(line);
    wait_program()
}

/// While a Windows program started here runs, the lines typed are its input.
fn wait_program() -> i32 {
    if !crate::user::terminal_foreground() {
        return crate::user::last_code() as i32; // none started, or it ended at once
    }
    while crate::user::terminal_foreground() {
        match read_line(&[], false, false, &|| !crate::user::terminal_foreground()) {
            Typed::Line(l) => crate::user::console_line(&l),
            Typed::End => crate::user::console_line("^Z"),
            Typed::Nothing => {}
        }
    }
    let code = crate::user::last_code();
    if code != 0 && !stopped() {
        term::write(Some(colors::DIM), &format!("[ended with code {code:#x}]\n"));
    }
    code as i32
}

/// A program or script by its path or name in this folder.
fn run_program(args: &[String], ctx: &mut Ctx) -> i32 {
    let name = &args[0];
    let has_type = name.rsplit('/').next().is_some_and(|n| n.contains('.'));
    let tries = if has_type { alloc::vec![name.clone()] } else { alloc::vec![name.clone(), format!("{name}.exe"), format!("{name}.sh")] };
    if let Ok(v) = fs::volume() {
        for t in tries {
            let path = fs::resolve(&t);
            match fs::find(&v, &path) {
                Ok(fs::Found::File(e)) if e.name.to_lowercase().ends_with(".exe") => {
                    let mut p = path.join("\\");
                    if p.contains(' ') {
                        p = format!("\"{p}\"");
                    }
                    let rest: Vec<String> = args[1..].iter().map(|a| if a.contains(' ') { format!("\"{a}\"") } else { a.clone() }).collect();
                    crate::user::clear_code();
                    crate::user::shell_command(&format!("{p} {}", rest.join(" ")));
                    return wait_program();
                }
                Ok(fs::Found::File(e)) if e.name.to_lowercase().ends_with(".sh") => return cmds::script(&path, ctx),
                Ok(fs::Found::Folder(..)) if name.contains('/') => {
                    term::error(&format!("{name}: Is a directory (cd {name})\n"));
                    return 126;
                }
                Ok(fs::Found::File(_)) => {
                    term::error(&format!("{name}: not a program (open {name} shows it in Files)\n"));
                    return 126;
                }
                _ => {}
            }
        }
    }
    let near = command_names().into_iter().map(|n| (distance(&n, name), n)).filter(|d| d.0 <= 1 + name.len() / 5).min();
    match near {
        Some((_, n)) => term::error(&format!("{name}: command not found. Did you mean {n}?\n")),
        None => term::error(&format!("{name}: command not found (help lists them)\n")),
    }
    127
}

/// How many letters differ (added, missing or changed).
fn distance(a: &str, b: &str) -> usize {
    // Two letters swapped (grpe) count as one slip.
    let sorted = |t: &str| {
        let mut c: Vec<char> = t.chars().collect();
        c.sort_unstable();
        c
    };
    if a != b && sorted(a) == sorted(b) {
        return 1;
    }
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut corner = row[0];
        row[0] = i + 1;
        for (j, &cb) in b.iter().enumerate() {
            let v = (corner + usize::from(ca != cb)).min(row[j] + 1).min(row[j + 1] + 1);
            corner = core::mem::replace(&mut row[j + 1], v);
        }
    }
    row[b.len()]
}
