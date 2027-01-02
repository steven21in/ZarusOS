//! A desktop and an internet to test against. (The preview uses it too, so what it needs
//! comes by `super`.)
#![allow(dead_code)]

use super::canvas::Rect;
use super::{Host, Link};
use std::collections::{BTreeMap, VecDeque};

/// What the kernel would say of three apps: one here and older, one new, one that doesn't fit.
pub const LIST: &str = "\
app draw
name Draw
by Zarus OS
line Paint and photo editor
about Layers, brushes, masks and filters. Opens photos from your Gallery and saves PNG, JPEG and its own files with every layer kept.
version 1.1.0
size 1700000
system 1.0
licence Apache 2.0
code https://github.com/steven21in/zdraw
uses the files you open
internet no
news Pages of a PDF open as layers
news Undo goes back twice as far
shot http://pics.test/one.png 9000000 aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa
shot http://pics.test/two.png 9000000 aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa
shot http://pics.test/one.png 9000000 aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa
here 1.0.0
newer 1
app editor
name Text Editor
line Write and code, with find in files
about For notes and for code.
version 1.0.1
size 900000
licence Apache 2.0
app gallery
name Gallery
line Photos, albums and collages
about Your pictures.
version 2.0.0
size 1200000
obstacle 2.0.0 needs Zarus OS 1.4
here 1.2.0
newer 1
";

pub struct Fake {
    pub report: String,
    pub open: bool,
    pub list: bool,
    /// The internet: what is at "host/path". (None there: 404.)
    pub files: BTreeMap<String, Vec<u8>>,
    /// Bytes given per call of `receive`, and whether anything answers.
    pub most: usize,
    pub away: bool,
    calls: Vec<(String, VecDeque<u8>, bool)>,
    /// What came of app "id", and what `finish` answers.
    pub coming: Option<(String, Vec<u8>)>,
    pub bad: bool,
    pub said: Vec<String>,
    /// A large app: what `begin` says after the address, "size" and the lines of its files.
    /// (Nothing said: the size of the file there.)
    pub parts: Option<String>,
    /// A connection ends after so many bytes, this many times.
    pub cuts: (usize, u32),
    pub page: String,
    pub clip: String,
    pub now: u64,
    pub px: Vec<u32>,
}

impl Fake {
    pub fn new(w: i32, h: i32) -> Fake {
        let mut files = BTreeMap::new();
        files.insert("list.test/list.txt".into(), b"the list".to_vec());
        for id in ["draw", "editor", "gallery"] {
            files.insert(format!("apps.test/{id}.exe"), vec![7; 1_000_000]);
        }
        Fake { report: LIST.into(), open: true, list: true, files, most: 1 << 20, away: false, calls: vec![], coming: None, bad: false, said: vec![], parts: None, cuts: (0, 0), page: String::new(), clip: String::new(), now: 1000, px: vec![0; (w * h) as usize] }
    }

    /// The newest version of `id` is here now.
    pub fn arrive(&mut self, id: &str) {
        let mut out = String::new();
        let (mut at, mut new) = (String::new(), String::new());
        for l in self.report.lines() {
            if let Some(a) = l.strip_prefix("app ") {
                at = a.into();
            }
            if at == id {
                match l.split_once(' ') {
                    Some(("version", v)) => new = v.into(),
                    Some(("size", _)) => out += &format!("here {new}\nwhen 2026-12-28 10:00\nback 1.0.0\n"),
                    Some(("here" | "newer", _)) => continue,
                    _ => {}
                }
            }
            out += l;
            out += "\n";
        }
        self.report = out;
    }
}

impl Host for Fake {
    fn apps(&mut self) -> String {
        let top = format!("open {}\nnumber 5\ndate 2026-12-28\n", self.open as u8);
        if self.list && self.open { top + &self.report } else { top }
    }
    fn list_url(&mut self) -> String {
        "http://list.test/list.txt".into()
    }
    fn offer(&mut self, list: &[u8]) -> Result<(), String> {
        self.said.push(format!("offer {}", String::from_utf8_lossy(list)));
        self.list = true;
        Ok(())
    }
    fn begin(&mut self, id: &str) -> Result<String, String> {
        self.coming = Some((id.into(), vec![]));
        if let Some(p) = &self.parts {
            if p.is_empty() {
                let n = self.files[&format!("apps.test/{id}.pack")].len();
                return Ok(format!("http://apps.test/{id}.pack {n}"));
            }
            return Ok(format!("http://apps.test/{id}.pack {p}"));
        }
        Ok(format!("http://apps.test/{id}.exe 1000000"))
    }
    fn piece(&mut self, d: &[u8]) -> bool {
        self.coming.as_mut().unwrap().1.extend_from_slice(d);
        true
    }
    fn finish(&mut self) -> Result<(), String> {
        let (id, d) = self.coming.take().unwrap();
        self.said.push(format!("finish {id} {}", d.len()));
        if self.bad {
            return Err("The downloaded file is not the one that was signed for Zarus OS.".into());
        }
        self.arrive(&id);
        Ok(())
    }
    fn stop(&mut self, throw: bool) {
        self.coming = None;
        self.said.push(if throw { "throw" } else { "stop" }.into());
    }
    fn remove(&mut self, id: &str) -> Result<(), String> {
        self.said.push(format!("remove {id}"));
        Ok(())
    }
    fn page(&mut self) -> String {
        std::mem::take(&mut self.page)
    }
    fn back(&mut self, id: &str) -> Result<(), String> {
        self.said.push(format!("back {id}"));
        Ok(())
    }
    fn open(&mut self, id: &str) {
        self.said.push(format!("open {id}"));
    }
    fn icon(&mut self, id: &str, side: i32) -> Option<Vec<u32>> {
        (id != "gallery").then(|| vec![0xFF00_0000 | if id == "draw" { 0xF08A24 } else { 0x4C8DF6 }; (side * side) as usize])
    }
    /// (The preview's and the tests' pictures are all "A".)
    fn sha256(&mut self, d: &[u8]) -> [u8; 32] {
        [if d.first() == Some(&b'?') { 0xBB } else { 0xAA }; 32]
    }
    fn connect(&mut self, name: &str, port: u16) -> Result<u64, String> {
        assert_eq!(port, 80);
        self.calls.push((name.into(), VecDeque::new(), false));
        Ok(self.calls.len() as u64)
    }
    fn link(&mut self, k: u64) -> Link {
        if self.away {
            return Link::Failed("There is no internet connection.".into());
        }
        let c = &self.calls[k as usize - 1];
        if c.2 && c.1.is_empty() { Link::Ended } else { Link::Open }
    }
    fn send(&mut self, k: u64, d: &[u8]) -> usize {
        let c = &mut self.calls[k as usize - 1];
        let ask = String::from_utf8_lossy(d);
        assert!(ask.contains("User-Agent: zStore/1.0\r\n"), "{ask}");
        let path = ask.split(' ').nth(1).unwrap();
        let range = ask.split("Range: bytes=").nth(1).and_then(|r| r.split("\r\n").next()).and_then(|r| r.split_once('-'));
        c.1 = match self.files.get(&format!("{}{path}", c.0)) {
            Some(f) if range.is_some() => {
                let (a, b) = range.map(|(a, b)| (a.parse::<usize>().unwrap(), b.parse::<usize>().unwrap() + 1)).unwrap();
                self.said.push(format!("get {a}-{b}"));
                let mut d = [format!("HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {a}-{}/{}\r\nContent-Length: {}\r\n\r\n", b - 1, f.len(), b - a).into_bytes(), f[a..b].to_vec()].concat();
                if self.cuts.1 > 0 {
                    self.cuts.1 -= 1;
                    d.truncate(self.cuts.0);
                }
                d
            }
            Some(f) => [format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", f.len()).into_bytes(), f.clone()].concat(),
            None => b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n".to_vec(),
        }
        .into();
        c.2 = true;
        d.len()
    }
    fn receive(&mut self, k: u64, d: &mut [u8]) -> usize {
        let c = &mut self.calls[k as usize - 1].1;
        let n = c.len().min(d.len()).min(self.most);
        c.drain(..n).zip(d).for_each(|(b, d)| *d = b);
        n
    }
    fn hang_up(&mut self, _k: u64) {}
    fn clock(&mut self) -> u64 {
        1_798_156_800
    }
    fn time_of_day(&mut self) -> String {
        "6:10 PM".into()
    }
    fn copy(&mut self, t: &str) {
        self.clip = t.into();
    }
    fn paste(&mut self) -> Option<String> {
        Some(self.clip.clone())
    }
    fn now(&mut self) -> u64 {
        self.now
    }
    fn px(&mut self) -> &mut [u32] {
        &mut self.px
    }
    fn present(&mut self, _r: Rect) {}
}
