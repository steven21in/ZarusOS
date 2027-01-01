//! The Linux-style commands of the Terminal. Each gets its words and returns how it
//! ended (0 = well). What they print goes through `print!`, so it lands in the Terminal,
//! or in the pipe or file the line asks for.

use super::fs::{self, Found};
use super::regex::Regex;
use super::{Ctx, HISTORY, HOST, VARS, run_args, run_line, stopped, system};
use crate::fat::{DirEntry, Volume};
use crate::framebuffer::{Color, colors};
use crate::{cprint, print, println, term};
use alloc::string::String;
use alloc::vec::Vec;
use alloc::{format, vec};
use core::fmt::Write;

type Run = fn(&[String], &mut Ctx) -> i32;

/// Name, group, what `help` says, code.
pub const LIST: &[(&str, &str, &str, Run)] = &[
    ("ls", "Files", "[-l details] [-a hidden too] [-h readable sizes] [-t newest first] [-r reversed] [FOLDER]: what is in a folder", ls),
    ("ll", "Files", "[FOLDER]: the same as ls -l", ll),
    ("cd", "Files", "FOLDER: go to a folder (.. up, - back, nothing: the top)", cd),
    ("pwd", "Files", "the folder you are in", pwd),
    ("tree", "Files", "[-L DEPTH] [FOLDER]: folders and files as a tree", tree),
    ("find", "Files", "[FOLDER] [-name PATTERN] [-type f|d] [-size +N[k|M]]: find files", find),
    ("mkdir", "Files", "[-p with the folders on the way] FOLDER...: make folders", mkdir),
    ("rmdir", "Files", "FOLDER...: remove empty folders", rmdir),
    ("touch", "Files", "FILE...: make empty files", touch),
    ("cp", "Files", "[-r folders too] FROM... TO: copy", cp),
    ("mv", "Files", "FROM... TO: move or rename", mv),
    ("rm", "Files", "[-r folders too] [-f no complaint if missing] FILE...: into the Recycle Bin (bin gets them back)", rm),
    ("df", "Files", "how full the disk is", df),
    ("du", "Files", "[-s only the sum] [FOLDER]: how much space folders use", du),
    ("open", "Files", "FOLDER or FILE: show it in the Files app", open),
    ("cat", "Text", "FILE...: print files", cat),
    ("less", "Text", "FILE: the same as cat (Page Up and Page Down scroll the Terminal)", cat),
    ("head", "Text", "[-n LINES] [FILE...]: the first lines", head),
    ("tail", "Text", "[-n LINES] [FILE...]: the last lines", tail),
    ("grep", "Text", "[-i any case] [-v lines without] [-n numbers] [-c count] [-l names only] [-r in folders] [-F plain text] PATTERN [FILE...]", grep),
    ("sed", "Text", "'s/PATTERN/NEW/[g][i]' [FILE...]: replace text", sed),
    ("wc", "Text", "[-l lines] [-w words] [-c bytes] [FILE...]: count", wc),
    ("sort", "Text", "[-n as numbers] [-r reversed] [-u once each] [FILE...]: sort lines", sort),
    ("uniq", "Text", "[-c with counts] [FILE]: drop repeated lines", uniq),
    ("cut", "Text", "-d SIGN -f 1,3-4 or -c 1-5 [FILE...]: parts of each line", cut),
    ("tr", "Text", "[-d delete] FROM [TO]: change characters", tr),
    ("tee", "Text", "[-a add] FILE: into a file and on", tee),
    ("diff", "Text", "FILE FILE: lines that differ", diff),
    ("xxd", "Text", "[-l BYTES] [FILE]: bytes in hexadecimal", xxd),
    ("sha256sum", "Text", "[FILE...]: SHA-256 checksum", sha256sum),
    ("ps", "System", "[-a system threads too]: running programs", ps),
    ("top", "System", "what uses the processor now", top),
    ("kill", "System", "NUMBER or NAME: end a program (ps lists them)", kill),
    ("free", "System", "memory use", free),
    ("uname", "System", "[-a]: which system this is", uname),
    ("uptime", "System", "how long the Surface has been on", uptime),
    ("date", "System", "date and time", date),
    ("dmesg", "System", "[-n LINES] [-w keep watching] [-c clear]: the System Log", dmesg),
    ("logger", "System", "TEXT: write a line to the System Log", logger),
    ("lspci", "System", "devices on the PCI bus", |_, _| system("pci")),
    ("lsusb", "System", "USB devices", |_, _| system("usb")),
    ("lscpu", "System", "the processor", |_, _| system("cpu")),
    ("whoami", "System", "who is signed in", |_, _| say(&super::user())),
    ("hostname", "System", "the name of this computer", |_, _| say(HOST)),
    ("touchscreen", "System", "[reset, log, trace...]: the touchscreen's own command (touch makes files)", |a, _| system(&format!("touch {}", a[1..].join(" ")))),
    ("suspend", "System", "put the Surface to sleep (sleep N waits N seconds)", |a, _| system(&format!("sleep {}", a[1..].join(" ")))),
    ("poweroff", "System", "switch the Surface off", |_, _| system("shutdown")),
    ("ping", "Network", "[-c TIMES] HOST: does it answer? (Ctrl+C stops)", ping),
    ("host", "Network", "NAME: look an address up", host),
    ("ip", "Network", "network adapters and addresses", |_, _| system("inet")),
    ("ifconfig", "Network", "the same as ip", |_, _| system("inet")),
    ("help", "Terminal", "[COMMAND]: this list, or what a command does", help),
    ("man", "Terminal", "COMMAND: the same as help COMMAND", help),
    ("echo", "Terminal", "[-n no line end] [-e with \\n \\t] TEXT: print text", echo),
    ("clear", "Terminal", "empty the screen (Ctrl+L)", clear),
    ("history", "Terminal", "[-c clear]: earlier command lines (!N runs one again, !! the last)", history),
    ("env", "Terminal", "variables ($NAME puts one into a line)", env),
    ("export", "Terminal", "NAME=VALUE: set a variable", export),
    ("unset", "Terminal", "NAME: forget a variable", unset),
    ("alias", "Terminal", "[NAME='COMMAND']: a short name for a command", alias),
    ("unalias", "Terminal", "NAME: forget a short name", unalias),
    ("which", "Terminal", "NAME: what a name runs", which),
    ("sh", "Terminal", "FILE: run the lines of a file (or -c 'COMMANDS')", sh),
    ("xargs", "Terminal", "COMMAND: run it with the words that come in", xargs),
    ("time", "Terminal", "COMMAND: run it and say how long it took", time),
    ("seq", "Terminal", "[FROM] TO: count", seq),
    ("sleep", "Terminal", "SECONDS: wait", sleep),
    ("basename", "Terminal", "PATH: only the name", |a, _| say(arg(a, 1).trim_end_matches('/').rsplit('/').next().unwrap_or(""))),
    ("dirname", "Terminal", "PATH: only the folder", |a, _| say(arg(a, 1).trim_end_matches('/').rsplit_once('/').map_or(".", |(d, _)| if d.is_empty() { "/" } else { d }))),
    ("sudo", "Terminal", "COMMAND: just runs it (only administrators can use the Terminal)", |a, c| run_args(&a[1..], c)),
    ("true", "Terminal", "ends well", |_, _| 0),
    ("false", "Terminal", "ends badly", |_, _| 1),
];

// ---- helpers ----

fn arg(a: &[String], k: usize) -> &str {
    a.get(k).map_or("", |s| s.as_str())
}

fn say(t: &str) -> i32 {
    println!("{t}");
    0
}

/// "ls: Photos: No such file or directory", in red, also when output goes to a pipe.
fn fail(cmd: &str, what: &str, why: &str) -> i32 {
    if what.is_empty() {
        term::error(&format!("{cmd}: {why}\n"));
    } else {
        term::error(&format!("{cmd}: {what}: {why}\n"));
    }
    1
}

/// How a command is used, from `LIST`.
fn usage(cmd: &str) -> i32 {
    let t = LIST.iter().find(|c| c.0 == cmd).map_or("", |c| c.2);
    term::error(&format!("usage: {cmd} {t}\n"));
    2
}

/// The options and other words of a command. Options in `with` take a value (`-n 5`
/// or `-n5`); `allowed` are the others. A wrong one is an error message.
struct Opts {
    flags: Vec<(char, String)>,
    rest: Vec<String>,
}

impl Opts {
    fn has(&self, c: char) -> bool {
        self.flags.iter().any(|f| f.0 == c)
    }
    fn get(&self, c: char) -> Option<&str> {
        self.flags.iter().rev().find(|f| f.0 == c).map(|f| f.1.as_str())
    }
}

fn opts(a: &[String], allowed: &str, with: &str) -> Result<Opts, i32> {
    let mut o = Opts { flags: Vec::new(), rest: Vec::new() };
    let mut it = a[1..].iter();
    while let Some(w) = it.next() {
        if w == "--" {
            o.rest.extend(it.cloned());
            break;
        }
        if !w.starts_with('-') || w.len() < 2 || w.starts_with("--") {
            o.rest.push(w.clone());
            continue;
        }
        // head -5, tail -20
        if with.contains('n') && w[1..].bytes().all(|b| b.is_ascii_digit()) {
            o.flags.push(('n', w[1..].into()));
            continue;
        }
        let mut c = w[1..].chars();
        while let Some(f) = c.next() {
            if with.contains(f) {
                let v = c.as_str();
                let v = if v.is_empty() { it.next().cloned().unwrap_or_default() } else { v.into() };
                o.flags.push((f, v));
                break;
            }
            if !allowed.contains(f) {
                term::error(&format!("{}: unknown option -{f}\n", a[0]));
                return Err(usage(&a[0]));
            }
            o.flags.push((f, String::new()));
        }
    }
    Ok(o)
}

/// The output goes into a pipe or a file, not on the screen.
fn piped() -> bool {
    term::capture(format_args!(""))
}

/// What a text command works on: the named files, else what comes through the pipe.
fn inputs(cmd: &str, files: &[String], ctx: &mut Ctx) -> Result<Vec<(String, Vec<u8>)>, i32> {
    if files.is_empty() || files == ["-"] {
        return match ctx.input.take() {
            Some(b) => Ok(vec![(String::new(), b)]),
            None => Err(usage(cmd)),
        };
    }
    let mut out = Vec::new();
    for f in files {
        match fs::read(&fs::resolve(f)) {
            Ok(b) => out.push((f.clone(), b)),
            Err(e) => {
                fail(cmd, f, &e);
            }
        }
    }
    if out.is_empty() { Err(1) } else { Ok(out) }
}

/// All inputs as lines of one text.
fn lines_of(all: &[(String, Vec<u8>)]) -> Vec<String> {
    all.iter().flat_map(|(_, b)| String::from_utf8_lossy(b).lines().map(String::from).collect::<Vec<_>>()).collect()
}

/// Print lines until Ctrl+C.
fn put<'a>(lines: impl IntoIterator<Item = &'a String>) -> i32 {
    for l in lines {
        if stopped() {
            return 130;
        }
        println!("{l}");
    }
    0
}

/// Names side by side, as wide as the screen allows.
pub fn columns(names: &[(String, Color)]) {
    let wide = crate::framebuffer::with_console(|c| c.term_grid().0).unwrap_or(80);
    let w = names.iter().map(|n| n.0.chars().count()).max().unwrap_or(0) + 2;
    let across = (wide / w.max(1)).max(1);
    let rows = names.len().div_ceil(across);
    for r in 0..rows {
        for c in 0..across {
            let Some((n, color)) = names.get(c * rows + r) else { break };
            cprint!(*color, "{n}");
            if (c + 1) * rows + r < names.len() {
                print!("{:1$}", "", w - n.chars().count());
            }
        }
        println!();
    }
}

fn size(b: u64, readable: bool) -> String {
    if readable { crate::files::size_text(b) } else { format!("{b}") }
}

fn color_of(e: &DirEntry) -> Color {
    let n = e.name.to_ascii_lowercase();
    if e.is_dir {
        colors::ACCENT
    } else if n.ends_with(".exe") || n.ends_with(".sh") {
        colors::OK
    } else {
        colors::TEXT
    }
}

/// A new name FAT32 can hold?
fn name_ok(cmd: &str, shown: &str, name: &str) -> bool {
    let ok = crate::fat::dirs_valid_name(name);
    if !ok {
        fail(cmd, shown, "this name isn't possible (not allowed: \" * / : < > ? \\ | and a dot or space at the end)");
    }
    ok
}

fn same(a: &[String], b: &[String]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(a, b)| a.eq_ignore_ascii_case(b))
}

/// `inner` is `outer` or somewhere below it.
fn inside(inner: &[String], outer: &[String]) -> bool {
    inner.len() >= outer.len() && same(&inner[..outer.len()], outer)
}

fn disk(cmd: &str) -> Result<Volume, i32> {
    fs::volume().map_err(|e| fail(cmd, "", &e))
}

// ---- files ----

fn ll(a: &[String], ctx: &mut Ctx) -> i32 {
    let mut b = vec![String::from("ls"), String::from("-l")];
    b.extend_from_slice(&a[1..]);
    ls(&b, ctx)
}

fn ls(a: &[String], _: &mut Ctx) -> i32 {
    let o = match opts(a, "lahtr1A", "") {
        Ok(o) => o,
        Err(e) => return e,
    };
    let v = match disk("ls") {
        Ok(v) => v,
        Err(e) => return e,
    };
    let places = if o.rest.is_empty() { vec![String::from(".")] } else { o.rest.clone() };
    let mut status = 0;
    let mut files: Vec<DirEntry> = Vec::new();
    let mut folders: Vec<(String, u32)> = Vec::new();
    for p in &places {
        match fs::find(&v, &fs::resolve(p)) {
            Ok(Found::File(mut e)) => {
                e.name = p.clone();
                files.push(e);
            }
            Ok(Found::Folder(c, _)) => folders.push((p.clone(), c)),
            Err(e) => status = fail("ls", p, &e),
        }
    }
    let show = |mut l: Vec<DirEntry>| {
        if o.has('t') {
            l.sort_by_key(|e| core::cmp::Reverse((e.date, e.time)));
        }
        if o.has('r') {
            l.reverse();
        }
        if o.has('l') {
            let sizes: Vec<String> = l.iter().map(|e| if e.is_dir { String::from("-") } else { size(e.size as u64, o.has('h')) }).collect();
            let w = sizes.iter().map(|s| s.len()).max().unwrap_or(0);
            for (e, s) in l.iter().zip(&sizes) {
                if stopped() {
                    return;
                }
                let d = e.date;
                print!(
                    "{}r{}{}  {s:>w$}  {:04}-{:02}-{:02} {:02}:{:02}  ",
                    if e.is_dir { 'd' } else { '-' },
                    if e.attr & 1 != 0 { '-' } else { 'w' },
                    if e.is_dir || color_of(e) == colors::OK { 'x' } else { '-' },
                    1980 + (d >> 9), d >> 5 & 15, d & 31, e.time >> 11, e.time >> 5 & 63
                );
                cprint!(color_of(e), "{}{}\n", e.name, if e.is_dir { "/" } else { "" });
            }
        } else if o.has('1') || piped() {
            l.iter().for_each(|e| println!("{}", e.name));
        } else {
            columns(&l.iter().map(|e| (format!("{}{}", e.name, if e.is_dir { "/" } else { "" }), color_of(e))).collect::<Vec<_>>());
        }
    };
    if !files.is_empty() {
        show(files);
    }
    for (p, c) in folders {
        if places.len() > 1 {
            println!("\n{p}:");
        }
        match fs::list(&v, c) {
            Ok(l) => show(l.into_iter().filter(|e| o.has('a') || o.has('A') || !fs::hidden(e)).collect()),
            Err(e) => status = fail("ls", &p, &e),
        }
    }
    status
}

fn pwd(_: &[String], _: &mut Ctx) -> i32 {
    say(&fs::show(&fs::cwd()))
}

fn cd(a: &[String], _: &mut Ctx) -> i32 {
    let v = match disk("cd") {
        Ok(v) => v,
        Err(e) => return e,
    };
    let to = match arg(a, 1) {
        "" => Vec::new(),
        "-" => fs::resolve(&VARS.lock().vars.get("OLDPWD").cloned().unwrap_or_default()),
        p => fs::resolve(p),
    };
    match fs::find(&v, &to) {
        Ok(Found::Folder(..)) => {
            // The names as they are on the disk, whatever case was typed.
            let mut real: Vec<String> = Vec::new();
            for n in &to {
                real.push(n.clone());
                if let Ok(Found::Folder(_, Some(e))) = fs::find(&v, &real) {
                    *real.last_mut().unwrap() = e.name;
                }
            }
            VARS.lock().vars.insert("OLDPWD".into(), fs::show(&fs::cwd()));
            fs::set_cwd(real);
            0
        }
        Ok(Found::File(_)) => fail("cd", arg(a, 1), "Not a directory"),
        Err(e) => fail("cd", arg(a, 1), &e),
    }
}

/// Every file and folder under `c`: called with the path from the start and the entry.
/// `f` returns whether to look inside a folder. Stops at Ctrl+C.
fn walk(v: &Volume, c: u32, path: &str, depth: usize, f: &mut dyn FnMut(&str, &DirEntry, usize) -> bool) {
    if depth > 40 {
        return;
    }
    for e in fs::list(v, c).unwrap_or_default() {
        if stopped() {
            return;
        }
        let p = if path.is_empty() { e.name.clone() } else { format!("{}/{}", path.trim_end_matches('/'), e.name) };
        if f(&p, &e, depth) && e.is_dir {
            walk(v, v.folder(e.first), &p, depth + 1, f);
        }
    }
}

/// The folder a command starts in: `path` or the one we are in.
fn start_folder(cmd: &str, path: &str) -> Result<(Volume, u32), i32> {
    let v = disk(cmd)?;
    match fs::find(&v, &fs::resolve(path)) {
        Ok(Found::Folder(c, _)) => Ok((v, c)),
        Ok(Found::File(_)) => Err(fail(cmd, path, "Not a directory")),
        Err(e) => Err(fail(cmd, path, &e)),
    }
}

fn tree(a: &[String], _: &mut Ctx) -> i32 {
    let o = match opts(a, "a", "L") {
        Ok(o) => o,
        Err(e) => return e,
    };
    let from = o.rest.first().map_or(".", |s| s.as_str());
    let (v, c) = match start_folder("tree", from) {
        Ok(x) => x,
        Err(e) => return e,
    };
    let deepest = o.get('L').and_then(|n| n.parse().ok()).unwrap_or(40);
    fn level(v: &Volume, c: u32, lead: &str, left: usize, all: bool, n: &mut (usize, usize)) {
        if left == 0 {
            return;
        }
        let l: Vec<DirEntry> = fs::list(v, c).unwrap_or_default().into_iter().filter(|e| all || !fs::hidden(e)).collect();
        for (k, e) in l.iter().enumerate() {
            if stopped() {
                return;
            }
            let last = k + 1 == l.len();
            cprint!(colors::DIM, "{lead}{}", if last { "`-- " } else { "|-- " });
            cprint!(color_of(e), "{}\n", e.name);
            if e.is_dir {
                n.0 += 1;
                level(v, v.folder(e.first), &format!("{lead}{}", if last { "    " } else { "|   " }), left - 1, all, n);
            } else {
                n.1 += 1;
            }
        }
    }
    println!("{from}");
    let mut n = (0, 0);
    level(&v, c, "", deepest, o.has('a'), &mut n);
    println!("\n{} folders, {} files", n.0, n.1);
    0
}

fn find(a: &[String], _: &mut Ctx) -> i32 {
    let (mut from, mut name, mut kind, mut sized) = (String::from("."), None::<(Vec<(char, bool)>, bool)>, None::<bool>, None::<(char, u64)>);
    let mut it = a[1..].iter();
    let mut k = 0;
    while let Some(w) = it.next() {
        match w.as_str() {
            "-name" | "-iname" => {
                let Some(p) = it.next() else { return usage("find") };
                name = Some((p.chars().map(|c| (c, "*?[".contains(c) || c == ']')).collect(), true));
            }
            "-type" => kind = it.next().map(|t| t == "d"),
            "-size" => {
                let Some(s) = it.next() else { return usage("find") };
                let sign = s.chars().next().filter(|c| "+-".contains(*c)).unwrap_or('+');
                let t = s.trim_start_matches(['+', '-']);
                let unit = match t.chars().last() {
                    Some('k' | 'K') => 1 << 10,
                    Some('M' | 'm') => 1 << 20,
                    Some('G' | 'g') => 1 << 30,
                    _ => 1,
                };
                let Ok(n) = t.trim_end_matches(|c: char| c.is_alphabetic()).parse::<u64>() else { return usage("find") };
                sized = Some((sign, n * unit));
            }
            w if w.starts_with('-') => return usage("find"),
            w if k == 0 => {
                from = w.into();
                k = 1;
            }
            _ => return usage("find"),
        }
    }
    let (v, c) = match start_folder("find", &from) {
        Ok(x) => x,
        Err(e) => return e,
    };
    let mut n = 0;
    walk(&v, c, &from, 0, &mut |p, e, _| {
        let named = name.as_ref().is_none_or(|(pat, _)| super::parse::matches(pat, &e.name.chars().collect::<Vec<_>>()));
        let big = sized.is_none_or(|(s, n)| !e.is_dir && if s == '+' { e.size as u64 > n } else { (e.size as u64) < n });
        if named && big && kind.is_none_or(|d| d == e.is_dir) {
            println!("{p}");
            n += 1;
        }
        true
    });
    0
}

fn mkdir(a: &[String], _: &mut Ctx) -> i32 {
    let o = match opts(a, "p", "") {
        Ok(o) if !o.rest.is_empty() => o,
        Ok(_) => return usage("mkdir"),
        Err(e) => return e,
    };
    let v = match disk("mkdir") {
        Ok(v) => v,
        Err(e) => return e,
    };
    let mut status = 0;
    for w in &o.rest {
        let p = fs::resolve(w);
        let from = if o.has('p') { 1 } else { p.len() };
        for k in from..=p.len() {
            let q = &p[..k];
            let r = match fs::find(&v, q) {
                Ok(Found::Folder(..)) if o.has('p') => Ok(()),
                Ok(_) => Err(String::from("File exists")),
                Err(_) => fs::may_change(q).and_then(|()| fs::parent(&v, q)).and_then(|(c, n)| {
                    if !name_ok("mkdir", w, n) {
                        return Err(String::from("not made"));
                    }
                    v.create_dir_in(c, n).map(|_| ())
                }),
            };
            if let Err(e) = r {
                status = fail("mkdir", w, &e);
                break;
            }
        }
    }
    fs::changed();
    status
}

fn rmdir(a: &[String], _: &mut Ctx) -> i32 {
    if a.len() < 2 {
        return usage("rmdir");
    }
    let mut status = 0;
    for w in &a[1..] {
        let p = fs::resolve(w);
        let r = fs::may_change(&p).and_then(|()| fs::volume()).and_then(|v| match fs::find(&v, &p)? {
            Found::Folder(c, Some(e)) => {
                if !v.list_dir(c)?.is_empty() {
                    return Err(String::from("Directory not empty"));
                }
                v.delete_entry(&e)
            }
            _ => Err(String::from("Not a directory")),
        });
        match r {
            Ok(()) => leave_gone_folder(),
            Err(e) => status = fail("rmdir", w, &e),
        }
    }
    fs::changed();
    status
}

/// The folder we are in was removed or moved: go up to one that is there.
fn leave_gone_folder() {
    let Ok(v) = fs::volume() else { return };
    let mut p = fs::cwd();
    while !p.is_empty() && !matches!(fs::find(&v, &p), Ok(Found::Folder(..))) {
        p.pop();
    }
    fs::set_cwd(p);
}

fn touch(a: &[String], _: &mut Ctx) -> i32 {
    if a.len() < 2 {
        return usage("touch");
    }
    let v = match disk("touch") {
        Ok(v) => v,
        Err(e) => return e,
    };
    let mut status = 0;
    for w in &a[1..] {
        let p = fs::resolve(w);
        let r = match fs::find(&v, &p) {
            Ok(_) => Ok(()),
            Err(_) => fs::may_change(&p).and_then(|()| fs::parent(&v, &p)).and_then(|(c, n)| {
                if name_ok("touch", w, n) { v.create_file_in(c, n).map(|_| ()) } else { Err(String::from("not made")) }
            }),
        };
        if let Err(e) = r {
            status = fail("touch", w, &e);
        }
    }
    fs::changed();
    status
}

/// Where each of `from` goes: into folder `to`, or (one item) to that name.
fn targets(cmd: &str, v: &Volume, rest: &[String]) -> Result<Vec<(String, Vec<String>, Vec<String>)>, i32> {
    let Some((to, from)) = rest.split_last().filter(|r| !r.1.is_empty()) else { return Err(usage(cmd)) };
    let dest = fs::resolve(to);
    let folder = matches!(fs::find(v, &dest), Ok(Found::Folder(..)));
    if !folder && (from.len() > 1 || to.ends_with('/')) {
        return Err(fail(cmd, to, "No such directory"));
    }
    Ok(from
        .iter()
        .map(|f| {
            let p = fs::resolve(f);
            let mut d = dest.clone();
            // `mv notes Notes` (only the case differs) is a rename, not "into itself".
            if folder && !(cmd == "mv" && same(&p, &dest) && p != dest) {
                d.extend(p.last().cloned());
            }
            (f.clone(), p, d)
        })
        .collect())
}

fn cp(a: &[String], _: &mut Ctx) -> i32 {
    let o = match opts(a, "rRavf", "") {
        Ok(o) => o,
        Err(e) => return e,
    };
    let deep = o.has('r') || o.has('R') || o.has('a');
    let v = match disk("cp") {
        Ok(v) => v,
        Err(e) => return e,
    };
    let list = match targets("cp", &v, &o.rest) {
        Ok(l) => l,
        Err(e) => return e,
    };
    fn copy(v: &Volume, from: &Found, to: &[String], show: bool) -> Result<(), String> {
        if stopped() {
            return Err(String::from("stopped"));
        }
        if show {
            println!("{}", fs::show(to));
        }
        match from {
            Found::File(e) => {
                let from = fs::read_entry(v, e)?;
                fs::write(to, &from)
            }
            Found::Folder(c, _) => {
                if !matches!(fs::find(v, to), Ok(Found::Folder(..))) {
                    let (d, n) = fs::parent(v, to)?;
                    v.create_dir_in(d, n)?;
                }
                for e in fs::list(v, *c)? {
                    let mut t = to.to_vec();
                    t.push(e.name.clone());
                    let f = if e.is_dir { Found::Folder(v.folder(e.first), Some(e)) } else { Found::File(e) };
                    copy(v, &f, &t, show)?;
                }
                Ok(())
            }
        }
    }
    let mut status = 0;
    for (shown, p, d) in list {
        let r = fs::find(&v, &p).and_then(|f| {
            fs::may_change(&d)?;
            if matches!(f, Found::Folder(..)) && !deep {
                return Err(String::from("is a directory (cp -r copies folders)"));
            }
            if matches!(f, Found::Folder(..)) && inside(&d, &p) || same(&p, &d) {
                return Err(String::from("can't be copied into itself"));
            }
            if !d.last().is_some_and(|n| name_ok("cp", &shown, n)) {
                return Err(String::from("not copied"));
            }
            copy(&v, &f, &d, o.has('v'))
        });
        if let Err(e) = r {
            status = fail("cp", &shown, &e);
        }
        if stopped() {
            break;
        }
    }
    fs::changed();
    status
}

fn mv(a: &[String], _: &mut Ctx) -> i32 {
    let o = match opts(a, "fv", "") {
        Ok(o) => o,
        Err(e) => return e,
    };
    let v = match disk("mv") {
        Ok(v) => v,
        Err(e) => return e,
    };
    let list = match targets("mv", &v, &o.rest) {
        Ok(l) => l,
        Err(e) => return e,
    };
    let mut status = 0;
    for (shown, p, d) in list {
        let r = (|| {
            let e = match fs::find(&v, &p)? {
                Found::Folder(_, None) => return Err(String::from("The top folder can't be moved")),
                Found::Folder(_, Some(e)) | Found::File(e) => e,
            };
            fs::may_change(&p)?;
            fs::may_change(&d)?;
            let (dir, name) = fs::parent(&v, &d)?;
            if !name_ok("mv", &shown, name) {
                return Err(String::from("not moved"));
            }
            if p == d {
                return Err(String::from("is already there"));
            }
            if same(&p, &d) {
                // Only the case of the name changes: by way of another name, since
                // names that differ in case are the same to FAT32.
                let step = format!("{name}.renaming");
                v.rename_entry(&e, dir, &step)?;
                let e = v.find_name(dir, &step)?.ok_or("it disappeared")?;
                return v.rename_entry(&e, dir, name);
            }
            if e.is_dir && inside(&d, &p) {
                return Err(String::from("can't be moved into itself"));
            }
            match fs::find(&v, &d) {
                Ok(Found::Folder(..)) => return Err(format!("{} is a folder already there", fs::show(&d))),
                // The file it replaces goes to the Recycle Bin, not away for good.
                Ok(Found::File(_)) => crate::recycle::delete(v.disk(), v.start_block(), &d[..d.len() - 1], name)?,
                Err(_) => {}
            }
            v.rename_entry(&e, dir, name)
        })();
        match r {
            Ok(()) => {
                if o.has('v') {
                    println!("{} -> {}", fs::show(&p), fs::show(&d));
                }
                leave_gone_folder();
            }
            Err(e) => status = fail("mv", &shown, &e),
        }
    }
    fs::changed();
    status
}

fn rm(a: &[String], _: &mut Ctx) -> i32 {
    let o = match opts(a, "rRfv", "") {
        Ok(o) if !o.rest.is_empty() => o,
        Ok(_) => return usage("rm"),
        Err(e) => return e,
    };
    let v = match disk("rm") {
        Ok(v) => v,
        Err(e) => return e,
    };
    let mut status = 0;
    for w in &o.rest {
        if stopped() {
            break;
        }
        let p = fs::resolve(w);
        let found = match fs::find(&v, &p) {
            Ok(f) => f,
            Err(_) if o.has('f') => continue,
            Err(e) => {
                status = fail("rm", w, &e);
                continue;
            }
        };
        let r = fs::may_change(&p).and_then(|()| {
            if matches!(found, Found::Folder(..)) && !o.has('r') && !o.has('R') {
                return Err(String::from("Is a directory (rm -r removes folders)"));
            }
            crate::recycle::delete(v.disk(), v.start_block(), &p[..p.len() - 1], &p[p.len() - 1])
        });
        match r {
            Ok(()) => {
                if o.has('v') {
                    println!("{w} is in the Recycle Bin");
                }
                leave_gone_folder();
            }
            Err(e) => status = fail("rm", w, &e),
        }
    }
    fs::changed();
    status
}

fn df(_: &[String], _: &mut Ctx) -> i32 {
    let v = match disk("df") {
        Ok(v) => v,
        Err(e) => return e,
    };
    match v.space() {
        Ok((all, free)) => {
            let t = crate::files::size_text;
            println!("Disk          Size        Used        Free        Use  Folder");
            let name = if crate::disks::booted_from_ssd() { "SSD" } else { "USB stick" };
            println!("{name:<12}  {:<10}  {:<10}  {:<10}  {:>2}%  /", t(all), t(all - free), t(free), (all - free) * 100 / all.max(1));
            0
        }
        Err(e) => fail("df", "", &e),
    }
}

fn du(a: &[String], _: &mut Ctx) -> i32 {
    let o = match opts(a, "sh", "") {
        Ok(o) => o,
        Err(e) => return e,
    };
    let from = o.rest.first().map_or(".", |s| s.as_str());
    let (v, c) = match start_folder("du", from) {
        Ok(x) => x,
        Err(e) => return e,
    };
    fn sum(v: &Volume, c: u32, path: &str, depth: usize, show: bool) -> u64 {
        let mut n = 0;
        for e in fs::list(v, c).unwrap_or_default() {
            if stopped() || depth > 40 {
                break;
            }
            n += if e.is_dir { sum(v, v.folder(e.first), &format!("{}/{}", path.trim_end_matches('/'), e.name), depth + 1, show) } else { e.size as u64 };
        }
        if show || depth == 0 {
            println!("{:<10}  {path}", crate::files::size_text(n));
        }
        n
    }
    sum(&v, c, from, 0, !o.has('s'));
    0
}

fn open(a: &[String], _: &mut Ctx) -> i32 {
    let w = if a.len() < 2 { "." } else { arg(a, 1) };
    // `open 4`: app number 4, as before.
    if w.parse::<usize>().is_ok() && fs::volume().is_ok_and(|v| fs::find(&v, &fs::resolve(w)).is_err()) {
        return system(&format!("open {w}"));
    }
    let v = match disk("open") {
        Ok(v) => v,
        Err(e) => return e,
    };
    let mut p = fs::resolve(w);
    match fs::find(&v, &p) {
        Ok(Found::File(_)) => {
            p.pop();
        }
        Ok(_) => {}
        Err(e) => return fail("open", w, &e),
    }
    let Some(drive) = crate::files::drive_name(v.disk(), v.start_block()) else { return fail("open", w, "Files doesn't show this disk") };
    p.insert(0, drive);
    if !crate::files::open_path(&p) {
        return fail("open", w, "Files couldn't open it");
    }
    crate::desktop::show(crate::desktop::View::Files);
    0
}

// ---- text ----

fn cat(a: &[String], ctx: &mut Ctx) -> i32 {
    let o = match opts(a, "n", "") {
        Ok(o) => o,
        Err(e) => return e,
    };
    let all = match inputs(&a[0], &o.rest, ctx) {
        Ok(i) => i,
        Err(e) => return e,
    };
    if o.has('n') {
        for (k, l) in lines_of(&all).iter().enumerate() {
            if stopped() {
                return 130;
            }
            println!("{:>6}  {l}", k + 1);
        }
        return 0;
    }
    for (name, b) in all {
        if term::capture_bytes(&b) {
            continue;
        }
        if b.iter().take(4096).any(|&c| c == 0) {
            fail(&a[0], &name, "not text (xxd shows its bytes)");
            continue;
        }
        let t = String::from_utf8_lossy(&b);
        for l in t.split_inclusive('\n') {
            if stopped() {
                return 130;
            }
            print!("{l}");
        }
        if !t.is_empty() && !t.ends_with('\n') {
            println!();
        }
    }
    0
}

fn ends(a: &[String], ctx: &mut Ctx, first: bool) -> i32 {
    let o = match opts(a, "", "n") {
        Ok(o) => o,
        Err(e) => return e,
    };
    let Ok(n) = o.get('n').unwrap_or("10").parse::<usize>() else { return usage(&a[0]) };
    let all = match inputs(&a[0], &o.rest, ctx) {
        Ok(i) => i,
        Err(e) => return e,
    };
    let many = all.len() > 1;
    for (name, b) in all {
        if many {
            println!("==> {name} <==");
        }
        let t = String::from_utf8_lossy(&b);
        let l: Vec<String> = if first {
            t.lines().take(n).map(String::from).collect()
        } else {
            let mut l: Vec<String> = t.lines().rev().take(n).map(String::from).collect();
            l.reverse();
            l
        };
        put(&l);
    }
    0
}

fn head(a: &[String], ctx: &mut Ctx) -> i32 {
    ends(a, ctx, true)
}

fn tail(a: &[String], ctx: &mut Ctx) -> i32 {
    ends(a, ctx, false)
}

fn grep(a: &[String], ctx: &mut Ctx) -> i32 {
    let o = match opts(a, "ivnclrRFEwH", "") {
        Ok(o) if !o.rest.is_empty() => o,
        Ok(_) => return usage("grep"),
        Err(e) => return e,
    };
    let re = match Regex::new(&o.rest[0], o.has('i'), o.has('E'), o.has('F')) {
        Ok(r) => r,
        Err(e) => return fail("grep", "", &e),
    };
    let deep = o.has('r') || o.has('R');
    let mut found = 0;
    let mut one = |name: &str, b: &[u8]| {
        if b.iter().take(1024).any(|&c| c == 0) {
            return; // not text
        }
        let mut n = 0;
        for (k, l) in String::from_utf8_lossy(b).lines().enumerate() {
            if stopped() {
                return;
            }
            let c: Vec<char> = l.chars().collect();
            let word = |x: Option<&char>| x.is_some_and(|c| c.is_alphanumeric() || *c == '_');
            let mut from = 0;
            let mut hit = None;
            while let Some((s, e)) = re.find(&c, from) {
                if !o.has('w') || !(s > 0 && word(c.get(s - 1)) || word(c.get(e))) {
                    hit = Some((s, e));
                    break;
                }
                from = s + 1;
            }
            if hit.is_some() == o.has('v') {
                continue;
            }
            n += 1;
            if o.has('c') || o.has('l') {
                continue;
            }
            if !name.is_empty() {
                cprint!(colors::DIM, "{name}:");
            }
            if o.has('n') {
                cprint!(colors::DIM, "{}:", k + 1);
            }
            // What matched, in colour.
            let mut from = 0;
            while !o.has('v') && let Some((s, e)) = re.find(&c, from).filter(|m| m.1 > m.0) {
                print!("{}", c[from..s].iter().collect::<String>());
                cprint!(colors::RED, "{}", c[s..e].iter().collect::<String>());
                from = e;
            }
            println!("{}", c[from..].iter().collect::<String>());
        }
        if o.has('l') && n > 0 {
            println!("{name}");
        } else if o.has('c') {
            println!("{name}{}{n}", if name.is_empty() { "" } else { ":" });
        }
        found += n;
    };
    let files = &o.rest[1..];
    if deep {
        let from = files.first().map_or(".", |s| s.as_str());
        let (v, c) = match start_folder("grep", from) {
            Ok(x) => x,
            Err(e) => return e,
        };
        walk(&v, c, from, 0, &mut |p, e, _| {
            // Big files are programs and pictures.
            if !e.is_dir && e.size < 4 << 20 {
                if let Ok(b) = v.read_file(&e.entry()) {
                    one(p, &b);
                }
            }
            true
        });
    } else {
        let all = match inputs("grep", files, ctx) {
            Ok(i) => i,
            Err(e) => return e,
        };
        let names = all.len() > 1 || o.has('H') || o.has('l');
        for (name, b) in &all {
            one(if names { name } else { "" }, b);
        }
    }
    i32::from(found == 0)
}

fn sed(a: &[String], ctx: &mut Ctx) -> i32 {
    let o = match opts(a, "Er", "e") {
        Ok(o) => o,
        Err(e) => return e,
    };
    let (what, files) = match o.get('e') {
        Some(e) => (String::from(e), &o.rest[..]),
        None if o.rest.is_empty() => return usage("sed"),
        None => (o.rest[0].clone(), &o.rest[1..]),
    };
    // s/PATTERN/NEW/flags, with any sign for the /.
    let c: Vec<char> = what.chars().collect();
    if c.len() < 4 || c[0] != 's' {
        return fail("sed", &what, "only s/PATTERN/NEW/ is known");
    }
    let mut parts = vec![String::new()];
    let mut i = 2;
    while i < c.len() {
        if c[i] == '\\' && c.get(i + 1) == Some(&c[1]) {
            parts.last_mut().unwrap().push(c[1]);
            i += 1;
        } else if c[i] == c[1] {
            parts.push(String::new());
        } else {
            parts.last_mut().unwrap().push(c[i]);
        }
        i += 1;
    }
    if parts.len() != 3 {
        return fail("sed", &what, "only s/PATTERN/NEW/ is known");
    }
    let re = match Regex::new(&parts[0], parts[2].contains(['i', 'I']), o.has('E') || o.has('r'), false) {
        Ok(r) => r,
        Err(e) => return fail("sed", "", &e),
    };
    let all = match inputs("sed", files, ctx) {
        Ok(i) => i,
        Err(e) => return e,
    };
    for l in lines_of(&all) {
        if stopped() {
            return 130;
        }
        let t: Vec<char> = l.chars().collect();
        let mut out = String::new();
        let mut at = 0;
        while let Some((s, e)) = re.find(&t, at) {
            out.extend(&t[at..s]);
            let mut esc = false;
            for x in parts[1].chars() {
                match x {
                    '\\' if !esc => {
                        esc = true;
                        continue;
                    }
                    '&' if !esc => out.extend(&t[s..e]),
                    'n' if esc => out.push('\n'),
                    't' if esc => out.push('\t'),
                    x => out.push(x),
                }
                esc = false;
            }
            at = e;
            if e == s {
                // Nothing matched (x*): one character on, or this never ends.
                out.extend(t.get(at));
                at += 1;
            }
            if !parts[2].contains('g') || at > t.len() {
                break;
            }
        }
        out.extend(t.get(at..).unwrap_or(&[]));
        println!("{out}");
    }
    0
}

fn wc(a: &[String], ctx: &mut Ctx) -> i32 {
    let o = match opts(a, "lwc", "") {
        Ok(o) => o,
        Err(e) => return e,
    };
    let all = match inputs("wc", &o.rest, ctx) {
        Ok(i) => i,
        Err(e) => return e,
    };
    // One number alone stands at the edge, as people (and scripts) expect.
    let columns = ['l', 'w', 'c'].iter().filter(|f| o.flags.is_empty() || o.has(**f)).count();
    let width = if columns == 1 && all.len() == 1 { 0 } else { 7 };
    let show = |n: [usize; 3], name: &str| {
        let mut t = String::new();
        for (f, n) in ['l', 'w', 'c'].iter().zip(n) {
            if o.flags.is_empty() || o.has(*f) {
                let _ = write!(t, "{n:>width$} ");
            }
        }
        t.push_str(name);
        println!("{}", t.trim_end());
    };
    let mut sum = [0; 3];
    for (name, b) in &all {
        let n = [
            b.iter().filter(|&&c| c == b'\n').count(),
            b.split(|c| c.is_ascii_whitespace()).filter(|w| !w.is_empty()).count(),
            b.len(),
        ];
        (0..3).for_each(|k| sum[k] += n[k]);
        show(n, name);
    }
    if all.len() > 1 {
        show(sum, "total");
    }
    0
}

/// The number a line starts with (`sort -n`), in thousandths.
fn number(l: &str) -> i64 {
    let t = l.trim_start();
    let (neg, t) = t.strip_prefix('-').map_or((false, t), |t| (true, t));
    let whole: String = t.chars().take_while(|c| c.is_ascii_digit()).take(15).collect();
    let part: String = t[whole.len()..].strip_prefix('.').unwrap_or("").chars().take_while(|c| c.is_ascii_digit()).chain("000".chars()).take(3).collect();
    let n = whole.parse::<i64>().unwrap_or(0) * 1000 + part.parse::<i64>().unwrap_or(0);
    if neg { -n } else { n }
}

fn sort(a: &[String], ctx: &mut Ctx) -> i32 {
    let o = match opts(a, "nruf", "") {
        Ok(o) => o,
        Err(e) => return e,
    };
    let mut l = match inputs("sort", &o.rest, ctx) {
        Ok(i) => lines_of(&i),
        Err(e) => return e,
    };
    if o.has('n') {
        l.sort_by(|a, b| number(a).cmp(&number(b)).then_with(|| a.cmp(b)));
    } else if o.has('f') {
        l.sort_by_cached_key(|s| s.to_lowercase());
    } else {
        l.sort();
    }
    if o.has('r') {
        l.reverse();
    }
    if o.has('u') {
        l.dedup();
    }
    put(&l)
}

fn uniq(a: &[String], ctx: &mut Ctx) -> i32 {
    let o = match opts(a, "cd", "") {
        Ok(o) => o,
        Err(e) => return e,
    };
    let l = match inputs("uniq", &o.rest, ctx) {
        Ok(i) => lines_of(&i),
        Err(e) => return e,
    };
    for group in l.chunk_by(|a, b| a == b) {
        if stopped() {
            return 130;
        }
        if o.has('d') && group.len() < 2 {
            continue;
        }
        if o.has('c') {
            println!("{:>7} {}", group.len(), group[0]);
        } else {
            println!("{}", group[0]);
        }
    }
    0
}

fn cut(a: &[String], ctx: &mut Ctx) -> i32 {
    let o = match opts(a, "", "dfc") {
        Ok(o) => o,
        Err(e) => return e,
    };
    let Some(which) = o.get('f').or(o.get('c')) else { return usage("cut") };
    // 1,3-4,6-
    let mut ranges = Vec::new();
    for p in which.split(',') {
        let (from, to) = p.split_once('-').unwrap_or((p, p));
        let from = if from.is_empty() { Ok(1) } else { from.parse::<usize>() };
        let to = if to.is_empty() { Ok(usize::MAX) } else { to.parse::<usize>() };
        match (from, to) {
            (Ok(f), Ok(t)) if f > 0 => ranges.push((f, t)),
            _ => return usage("cut"),
        }
    }
    let wanted = |k: usize| ranges.iter().any(|&(f, t)| f <= k + 1 && k < t);
    let sign = o.get('d').and_then(|d| d.chars().next()).unwrap_or('\t');
    let l = match inputs("cut", &o.rest, ctx) {
        Ok(i) => lines_of(&i),
        Err(e) => return e,
    };
    for l in l {
        if stopped() {
            return 130;
        }
        if o.get('c').is_some() {
            println!("{}", l.chars().enumerate().filter(|c| wanted(c.0)).map(|c| c.1).collect::<String>());
        } else if l.contains(sign) {
            let parts: Vec<&str> = l.split(sign).enumerate().filter(|p| wanted(p.0)).map(|p| p.1).collect();
            println!("{}", parts.join(sign.encode_utf8(&mut [0; 4])));
        } else {
            println!("{l}");
        }
    }
    0
}

/// `a-z\n` as the characters it stands for.
fn char_set(t: &str) -> Vec<char> {
    let c: Vec<char> = t.replace("\\n", "\n").replace("\\t", "\t").replace("[:upper:]", "A-Z").replace("[:lower:]", "a-z").replace("[:digit:]", "0-9").replace("[:space:]", " \t\n").chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < c.len() {
        if c.get(i + 1) == Some(&'-') && i + 2 < c.len() && c[i] <= c[i + 2] {
            out.extend(c[i]..=c[i + 2]);
            i += 3;
        } else {
            out.push(c[i]);
            i += 1;
        }
    }
    out
}

fn tr(a: &[String], ctx: &mut Ctx) -> i32 {
    let o = match opts(a, "ds", "") {
        Ok(o) => o,
        Err(e) => return e,
    };
    let (from, to) = (char_set(o.rest.first().map_or("", |s| s)), char_set(o.rest.get(1).map_or("", |s| s)));
    if from.is_empty() || to.is_empty() && !o.has('d') && !o.has('s') {
        return usage("tr");
    }
    let text = match inputs("tr", &[], ctx) {
        Ok(i) => String::from_utf8_lossy(&i[0].1).into_owned(),
        Err(e) => return e,
    };
    let mut out = String::with_capacity(text.len());
    let mut last = None;
    for c in text.chars() {
        let at = from.iter().position(|&f| f == c);
        let new = match at {
            Some(_) if o.has('d') => continue,
            Some(k) if !to.is_empty() => to[k.min(to.len() - 1)],
            _ => c,
        };
        if o.has('s') && at.is_some() && last == Some(new) {
            continue;
        }
        last = Some(new);
        out.push(new);
    }
    print!("{out}");
    0
}

fn tee(a: &[String], ctx: &mut Ctx) -> i32 {
    let o = match opts(a, "a", "") {
        Ok(o) => o,
        Err(e) => return e,
    };
    let Some(input) = ctx.input.take() else { return usage("tee") };
    let mut status = 0;
    for f in &o.rest {
        let p = fs::resolve(f);
        let mut data = if o.has('a') { fs::read(&p).unwrap_or_default() } else { Vec::new() };
        data.extend_from_slice(&input);
        if let Err(e) = fs::write(&p, &data) {
            status = fail("tee", f, &e);
        }
    }
    fs::changed();
    if !term::capture_bytes(&input) {
        print!("{}", String::from_utf8_lossy(&input));
    }
    status
}

fn diff(a: &[String], ctx: &mut Ctx) -> i32 {
    if a.len() != 3 {
        return usage("diff");
    }
    let l = match inputs("diff", &a[1..], ctx) {
        Ok(i) if i.len() == 2 => i,
        Ok(_) => return 2,
        Err(_) => return 2,
    };
    let (x, y) = (lines_of(&l[..1]), lines_of(&l[1..]));
    // What is the same at both ends doesn't need the table.
    let start = x.iter().zip(&y).take_while(|(a, b)| a == b).count();
    let end = x[start..].iter().rev().zip(y[start..].iter().rev()).take_while(|(a, b)| a == b).count();
    let (p, q) = (&x[start..x.len() - end], &y[start..y.len() - end]);
    if p.is_empty() && q.is_empty() {
        return 0;
    }
    if p.len() * q.len() > 16_000_000 {
        println!("Files {} and {} differ (too much to list)", a[1], a[2]);
        return 1;
    }
    // Longest common lines from each place on.
    let w = q.len() + 1;
    let mut t = vec![0u32; (p.len() + 1) * w];
    for i in (0..p.len()).rev() {
        for j in (0..q.len()).rev() {
            t[i * w + j] = if p[i] == q[j] { t[(i + 1) * w + j + 1] + 1 } else { t[(i + 1) * w + j].max(t[i * w + j + 1]) };
        }
    }
    let (mut i, mut j) = (0, 0);
    while i < p.len() || j < q.len() {
        if stopped() {
            return 130;
        }
        if i < p.len() && j < q.len() && p[i] == q[j] {
            i += 1;
            j += 1;
        } else if j == q.len() || i < p.len() && t[(i + 1) * w + j] >= t[i * w + j + 1] {
            cprint!(colors::RED, "-{} {}\n", start + i + 1, p[i]);
            i += 1;
        } else {
            cprint!(colors::OK, "+{} {}\n", start + j + 1, q[j]);
            j += 1;
        }
    }
    1
}

fn xxd(a: &[String], ctx: &mut Ctx) -> i32 {
    let o = match opts(a, "", "l") {
        Ok(o) => o,
        Err(e) => return e,
    };
    let b = match inputs("xxd", &o.rest, ctx) {
        Ok(mut i) => i.remove(0).1,
        Err(e) => return e,
    };
    let n = o.get('l').and_then(|n| n.parse().ok()).unwrap_or(b.len()).min(b.len());
    for (k, row) in b[..n].chunks(16).enumerate() {
        if stopped() {
            return 130;
        }
        let mut hex = String::new();
        for (j, x) in row.iter().enumerate() {
            let _ = write!(hex, "{x:02x}{}", if j % 2 == 1 { " " } else { "" });
        }
        let text: String = row.iter().map(|&c| if (32..127).contains(&c) { c as char } else { '.' }).collect();
        println!("{:08x}: {hex:<40} {text}", k * 16);
    }
    0
}

fn sha256sum(a: &[String], ctx: &mut Ctx) -> i32 {
    match inputs("sha256sum", &a[1..], ctx) {
        Ok(all) => {
            for (name, b) in all {
                let hex: String = crate::crypto::sha256(&b).iter().map(|b| format!("{b:02x}")).collect();
                println!("{hex}  {}", if name.is_empty() { "-" } else { &name });
            }
            0
        }
        Err(e) => e,
    }
}

// ---- system ----

fn ps(a: &[String], _: &mut Ctx) -> i32 {
    let all = a.len() > 1;
    let (threads, _, _) = crate::sched::threads();
    let ms = |t: u64| t / crate::time::tsc_per_ms().max(1);
    let programs = crate::user::processes();
    println!("{:>6}  {:>9}  {:>9}  NAME", "PID", "CPU ms", "MEMORY");
    for p in &programs {
        let cpu: u64 = threads.iter().filter(|t| p.threads.contains(&t.id)).map(|t| t.run_tsc).sum();
        println!("{:>6}  {:>9}  {:>9}  {}", p.pid, ms(cpu), crate::files::size_text(p.mem), p.name);
    }
    if all {
        for t in threads.iter().filter(|t| !programs.iter().any(|p| p.threads.contains(&t.id))) {
            println!("{:>6}  {:>9}  {:>9}  [{}]", t.id, ms(t.run_tsc), "", t.name.rsplit('/').next().unwrap_or(t.name));
        }
    } else if programs.is_empty() {
        println!("no Windows programs are running (ps -a shows Zarus OS's own threads)");
    }
    0
}

/// Wait, but not past Ctrl+C.
fn wait_ms(ms: u64) {
    let t0 = crate::time::uptime_ms();
    while !stopped() && crate::time::uptime_ms() - t0 < ms {
        crate::sched::sleep_ms((ms - (crate::time::uptime_ms() - t0).min(ms)).clamp(1, 50));
    }
}

fn top(_: &[String], _: &mut Ctx) -> i32 {
    let (before, t0, idle0) = crate::sched::threads();
    wait_ms(1000);
    let (after, t1, idle1) = crate::sched::threads();
    let all = (t1 - t0).max(1);
    let cpus = crate::smp::online().max(1) as u64;
    let busy = 1000 - (idle1.saturating_sub(idle0) * 1000 / (all * cpus)).min(1000);
    println!("processor {}.{}% busy ({cpus} threads of the chip), {} threads", busy / 10, busy % 10, after.len());
    let programs = crate::user::processes();
    let mut l: Vec<(u64, u64, &str)> = after
        .iter()
        .map(|t| (t.run_tsc.saturating_sub(before.iter().find(|b| b.id == t.id).map_or(0, |b| b.run_tsc)) * 1000 / all, t.id, programs.iter().find(|p| p.threads.contains(&t.id)).map_or(t.name, |p| &p.name)))
        .collect();
    l.sort_by(|a, b| b.cmp(a));
    println!("{:>6}  {:>6}  NAME", "ID", "CPU");
    for (part, id, name) in l.iter().take(12) {
        println!("{id:>6}  {:>3}.{}%  {}", part / 10, part % 10, name.rsplit('/').next().unwrap_or(name));
    }
    0
}

fn kill(a: &[String], _: &mut Ctx) -> i32 {
    // Signals (-9) mean nothing here: ending is ending.
    let names: Vec<&String> = a[1..].iter().filter(|w| !w.starts_with('-')).collect();
    if names.is_empty() {
        return usage("kill");
    }
    let mut status = 0;
    for w in names {
        let hit: Vec<(u64, String)> = crate::user::list()
            .into_iter()
            .filter(|(pid, n)| w.parse() == Ok(*pid) || n.eq_ignore_ascii_case(w) || n.to_ascii_lowercase().strip_suffix(".exe") == Some(&w.to_ascii_lowercase()))
            .collect();
        if hit.is_empty() {
            status = fail("kill", w, "no such program (ps lists them)");
        }
        for (pid, n) in hit {
            crate::user::kill(pid);
            println!("{n} ({pid}) ended");
        }
    }
    status
}

fn free(_: &[String], _: &mut Ctx) -> i32 {
    let (managed, used) = {
        let f = crate::memory::frames::FRAMES.lock();
        (f.managed, f.allocated)
    };
    let used = crate::memory::heap::in_use(used);
    let t = crate::files::size_text;
    println!("          total       used        free");
    println!("Memory    {:<10}  {:<10}  {}", t(managed), t(used), t(managed.saturating_sub(used)));
    println!("Kernel    {:<10}  {:<10}  {}", t(crate::memory::heap::HEAP_SIZE), t(crate::memory::heap::used()), t(crate::memory::heap::HEAP_SIZE - crate::memory::heap::used()));
    0
}

fn uname(a: &[String], _: &mut Ctx) -> i32 {
    let v = crate::version::KERNEL;
    match arg(a, 1) {
        "" | "-s" => say("ZarusOS"),
        "-r" => say(v),
        "-n" => say(HOST),
        "-m" => say("x86_64"),
        _ => say(&format!("ZarusOS {HOST} {v} x86_64")),
    }
}

fn uptime(_: &[String], _: &mut Ctx) -> i32 {
    let s = crate::time::uptime_ms() / 1000;
    let clock = crate::time::clock().map_or(String::new(), |(h, m)| format!("{h:02}:{m:02}  "));
    let up = if s >= 86_400 { format!("{} d {} h", s / 86_400, s / 3600 % 24) } else if s >= 3600 { format!("{} h {} min", s / 3600, s / 60 % 60) } else { format!("{} min {} s", s / 60, s % 60) };
    say(&format!("{clock}up {up}"))
}

fn date(_: &[String], _: &mut Ctx) -> i32 {
    let (Some((y, m, d, w)), Some(s)) = (crate::time::date(), crate::time::seconds_today()) else { return fail("date", "", "the clock isn't set") };
    const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    say(&format!("{} {d} {} {y} {:02}:{:02}:{:02}", DAYS[w as usize % 7], MONTHS[(m as usize - 1) % 12], s / 3600, s / 60 % 60, s % 60))
}

fn dmesg(a: &[String], _: &mut Ctx) -> i32 {
    let o = match opts(a, "wc", "n") {
        Ok(o) => o,
        Err(e) => return e,
    };
    if o.has('c') {
        crate::syslog::clear();
        return 0;
    }
    let show = |l: &[crate::syslog::Line]| {
        // One line at a time: warnings in their colour, and Ctrl+C works.
        for l in l {
            if stopped() {
                return;
            }
            let t = crate::syslog::text(core::slice::from_ref(l));
            if l.warning {
                cprint!(colors::WARN, "{t}");
            } else {
                print!("{t}");
            }
        }
    };
    let mut l = crate::syslog::lines(|_| true);
    if let Some(n) = o.get('n').and_then(|n| n.parse::<usize>().ok()) {
        l.drain(..l.len().saturating_sub(n));
    }
    let mut last = l.last().map_or(0, |l| l.id);
    show(&l);
    while o.has('w') && !stopped() {
        wait_ms(200);
        if crate::syslog::newest() > last {
            let l = crate::syslog::lines(|l| l.id > last);
            last = l.last().map_or(last, |l| l.id);
            show(&l);
        }
    }
    0
}

fn logger(a: &[String], _: &mut Ctx) -> i32 {
    if a.len() < 2 {
        return usage("logger");
    }
    crate::syslog::add(None, &format!("{}: {}\n", super::user(), a[1..].join(" ")));
    0
}

// ---- network ----

fn net_error(e: crate::inet::NetError) -> &'static str {
    use crate::inet::NetError::*;
    match e {
        NoNetwork => "No network (Wi-Fi off, or not connected?)",
        NotFound => "Name not known",
        TimedOut => "No answer",
        Refused => "Connection refused",
        InvalidArgument => "Not a valid name",
        _ => "Network error",
    }
}

fn address(cmd: &str, name: &str) -> Result<[u8; 4], i32> {
    match crate::inet::resolve(name, &|| {}) {
        Ok(l) if !l.is_empty() => Ok(l[0]),
        Ok(_) => Err(fail(cmd, name, "Name not known")),
        Err(_) if stopped() => Err(130),
        Err(e) => Err(fail(cmd, name, net_error(e))),
    }
}

fn dotted(ip: [u8; 4]) -> String {
    format!("{}.{}.{}.{}", ip[0], ip[1], ip[2], ip[3])
}

fn ping(a: &[String], _: &mut Ctx) -> i32 {
    let o = match opts(a, "", "c") {
        Ok(o) if o.rest.len() == 1 => o,
        Ok(_) => return usage("ping"),
        Err(e) => return e,
    };
    let times = o.get('c').and_then(|n| n.parse().ok()).unwrap_or(u16::MAX);
    let ip = match address("ping", &o.rest[0]) {
        Ok(ip) => ip,
        Err(e) => return e,
    };
    println!("PING {} ({}): 56 data bytes", o.rest[0], dotted(ip));
    let (mut sent, mut back, mut sum) = (0u32, 0u32, 0);
    for seq in 1..=times {
        if stopped() {
            break;
        }
        let t0 = crate::time::uptime_ms();
        sent += 1;
        match crate::inet::ping(ip, seq, 1000, &stopped) {
            Ok(Some(us)) => {
                back += 1;
                sum += us;
                println!("64 bytes from {}: seq={seq} time={}.{:02} ms", dotted(ip), us / 1000, us % 1000 / 10);
            }
            Ok(None) if stopped() => sent -= 1,
            Ok(None) => println!("no answer: seq={seq}"),
            Err(e) => return fail("ping", &o.rest[0], net_error(e)),
        }
        if seq < times {
            wait_ms(1000u64.saturating_sub(crate::time::uptime_ms() - t0));
        }
    }
    let avg = sum / back.max(1) as u64;
    println!("{sent} sent, {back} answered, {}% lost, average {}.{:02} ms", (sent - back) * 100 / sent.max(1), avg / 1000, avg % 1000 / 10);
    i32::from(back == 0)
}

fn host(a: &[String], _: &mut Ctx) -> i32 {
    let name = arg(a, 1);
    if name.is_empty() {
        return usage("host");
    }
    match crate::inet::resolve(name, &|| {}) {
        Ok(l) => {
            l.iter().for_each(|ip| println!("{name} has address {}", dotted(*ip)));
            0
        }
        Err(_) if stopped() => 130,
        Err(e) => fail("host", name, net_error(e)),
    }
}

// ---- the Terminal itself ----

fn help(a: &[String], _: &mut Ctx) -> i32 {
    let what = arg(a, 1);
    if !what.is_empty() {
        if let Some(c) = LIST.iter().find(|c| c.0 == what) {
            cprint!(colors::ACCENT, "{}", c.0);
            println!(" {}", c.2);
            return 0;
        }
        let l: Vec<_> = crate::ui::HELP.iter().filter(|h| h.0.split(' ').next() == Some(what)).collect();
        if l.is_empty() {
            return fail("help", what, "no such command, or it has no description");
        }
        for (n, t) in l {
            cprint!(colors::ACCENT, "{n}");
            println!("  {t}");
        }
        return 0;
    }
    let names = |title: &str, l: Vec<&str>| {
        cprint!(colors::ACCENT, "{title}\n");
        columns(&l.into_iter().map(|n| (format!("  {n}"), colors::TEXT)).collect::<Vec<_>>());
    };
    for g in ["Files", "Text", "System", "Network", "Terminal"] {
        names(g, LIST.iter().filter(|c| c.1 == g).map(|c| c.0).collect());
    }
    let mut own: Vec<&str> = crate::ui::HELP.iter().map(|h| h.0).filter(|n| !n.contains(' ') && !LIST.iter().any(|c| c.0 == *n)).collect();
    own.sort_unstable();
    names("Zarus OS", own);
    println!();
    println!("help NAME says what a command does. NAME.EXE runs a program.");
    println!("a | b   a > file   a >> file   a < file   a ; b   a && b   a || b   *.txt   $NAME");
    println!("Tab finishes names, Up/Down earlier lines, Ctrl+R searches them, Ctrl+C stops,");
    println!("Ctrl+L clears, Page Up/Down or a finger scrolls. Shift with an arrow, Home or End");
    println!("selects (Ctrl too: by word); then Ctrl+C copies and Ctrl+X cuts. Ctrl+V pastes.");
    0
}

fn echo(a: &[String], _: &mut Ctx) -> i32 {
    let mut from = 1;
    let (mut end, mut signs) = (true, false);
    while let Some(w) = a.get(from).filter(|w| w.len() > 1 && w.starts_with('-') && w[1..].chars().all(|c| "neE".contains(c))) {
        end &= !w.contains('n');
        signs |= w.contains('e');
        from += 1;
    }
    let mut t = a[from..].join(" ");
    if signs {
        t = t.replace("\\n", "\n").replace("\\t", "\t").replace("\\e", "\x1b").replace("\\033", "\x1b");
    }
    print!("{t}{}", if end { "\n" } else { "" });
    0
}

fn clear(_: &[String], _: &mut Ctx) -> i32 {
    term::clear();
    0
}

fn history(a: &[String], _: &mut Ctx) -> i32 {
    if arg(a, 1) == "-c" {
        HISTORY.lock().clear();
        super::save_history();
        return 0;
    }
    let l = HISTORY.lock().clone();
    let from = arg(a, 1).parse::<usize>().map_or(0, |n| l.len().saturating_sub(n));
    for (k, t) in l.iter().enumerate().skip(from) {
        if stopped() {
            return 130;
        }
        println!("{:>5}  {t}", k + 1);
    }
    0
}

fn env(_: &[String], _: &mut Ctx) -> i32 {
    for n in ["USER", "HOME", "PWD", "HOSTNAME", "SHELL"] {
        println!("{n}={}", super::var(n));
    }
    let l: Vec<String> = VARS.lock().vars.iter().map(|(n, v)| format!("{n}={v}")).collect();
    put(&l)
}

fn export(a: &[String], ctx: &mut Ctx) -> i32 {
    if a.len() < 2 {
        return env(a, ctx);
    }
    for w in &a[1..] {
        if let Some((n, v)) = w.split_once('=') {
            if n.is_empty() || !n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                return fail("export", n, "not a variable name");
            }
            VARS.lock().vars.insert(n.into(), v.into());
        }
    }
    0
}

fn unset(a: &[String], _: &mut Ctx) -> i32 {
    a[1..].iter().for_each(|n| {
        VARS.lock().vars.remove(n);
    });
    0
}

fn alias(a: &[String], _: &mut Ctx) -> i32 {
    if a.len() < 2 {
        let l: Vec<String> = VARS.lock().aliases.iter().map(|(n, v)| format!("alias {n}='{v}'")).collect();
        return put(&l);
    }
    for w in &a[1..] {
        match w.split_once('=') {
            Some((n, v)) if !n.is_empty() => {
                VARS.lock().aliases.insert(n.into(), v.into());
            }
            _ => match VARS.lock().aliases.get(w).cloned() {
                Some(v) => println!("alias {w}='{v}'"),
                None => return fail("alias", w, "not found"),
            },
        }
    }
    0
}

fn unalias(a: &[String], _: &mut Ctx) -> i32 {
    a[1..].iter().for_each(|n| {
        VARS.lock().aliases.remove(n);
    });
    0
}

fn which(a: &[String], _: &mut Ctx) -> i32 {
    let mut status = 0;
    for w in &a[1..] {
        let alias = VARS.lock().aliases.get(w).cloned();
        if let Some(v) = alias {
            println!("{w}: short for {v}");
        } else if LIST.iter().any(|c| c.0 == w) {
            println!("{w}: built into the Terminal");
        } else if crate::ui::COMMANDS.contains(&w.as_str()) {
            println!("{w}: Zarus OS system command");
        } else {
            let hit = fs::volume().ok().and_then(|v| [w.clone(), format!("{w}.exe"), format!("{w}.sh")].into_iter().map(|n| fs::resolve(&n)).find(|p| matches!(fs::find(&v, p), Ok(Found::File(_)))));
            match hit {
                Some(p) => println!("{}", fs::show(&p)),
                None => status = fail("which", w, "not found"),
            }
        }
    }
    status
}

/// Run the lines of a file.
pub fn script(path: &[String], ctx: &mut Ctx) -> i32 {
    if ctx.depth >= 8 {
        return fail("sh", &fs::show(path), "scripts call each other too deep");
    }
    let b = match fs::read(path) {
        Ok(b) => b,
        Err(e) => return fail("sh", &fs::show(path), &e),
    };
    let mut status = 0;
    for l in String::from_utf8_lossy(&b).lines() {
        if stopped() {
            return 130;
        }
        status = run_line(l, ctx.depth + 1);
    }
    status
}

fn sh(a: &[String], ctx: &mut Ctx) -> i32 {
    match arg(a, 1) {
        "" => usage("sh"),
        "-c" if ctx.depth < 8 => run_line(arg(a, 2), ctx.depth + 1),
        f => script(&fs::resolve(f), ctx),
    }
}

fn xargs(a: &[String], ctx: &mut Ctx) -> i32 {
    let Some(input) = ctx.input.take() else { return usage("xargs") };
    let mut args: Vec<String> = if a.len() > 1 { a[1..].to_vec() } else { vec![String::from("echo")] };
    // One name per line, so names with spaces stay whole.
    args.extend(String::from_utf8_lossy(&input).lines().map(|l| String::from(l.trim())).filter(|l| !l.is_empty()));
    run_args(&args, ctx)
}

fn time(a: &[String], ctx: &mut Ctx) -> i32 {
    let t0 = crate::time::uptime_us();
    let r = run_args(&a[1..], ctx);
    let t = crate::time::uptime_us() - t0;
    term::write(Some(colors::DIM), &format!("took {}.{:03} s\n", t / 1_000_000, t / 1000 % 1000));
    r
}

fn seq(a: &[String], _: &mut Ctx) -> i32 {
    let n: Vec<i64> = a[1..].iter().filter_map(|w| w.parse().ok()).collect();
    let (from, step, to) = match n[..] {
        [t] => (1, 1, t),
        [f, t] => (f, 1, t),
        [f, s, t] if s != 0 => (f, s, t),
        _ => return usage("seq"),
    };
    let mut k = from;
    while (step > 0 && k <= to || step < 0 && k >= to) && !stopped() {
        println!("{k}");
        k = match k.checked_add(step) {
            Some(k) => k,
            None => break,
        };
    }
    0
}

fn sleep(a: &[String], _: &mut Ctx) -> i32 {
    // 1.5 works too.
    let ms = number(arg(a, 1));
    if a.len() != 2 || ms < 0 || !arg(a, 1).starts_with(|c: char| c.is_ascii_digit() || c == '.') {
        return usage("sleep");
    }
    wait_ms(ms as u64);
    0
}
