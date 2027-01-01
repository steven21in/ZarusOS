//! What is on its way: one thing at a time, an app before the list, the list before pictures.

use crate::Host;
use crate::http::{Get, Tls};
use crate::model::Shot;
use crate::pack::{Pack, Part};
use std::collections::VecDeque;

/// Bytes taken from the network at a time.
const STEP: usize = 64 << 10;
/// A download that breaks off goes on where it was, unless it does so this often in a row.
const BREAKS: u32 = 6;
/// (`LIST_MAX` in apps/zlist.)
const LIST_MAX: usize = 1 << 20;

#[derive(Clone, PartialEq, Debug)]
pub enum What {
    List,
    App(String),
    Shot(Shot),
}

/// What came of it.
pub enum Done {
    List(Result<(), String>),
    /// `refused`: it came, and isn't what it should be.
    App { id: String, refused: bool, r: Result<(), String> },
    Shot(Shot, Option<Vec<u8>>),
}

struct Now {
    what: What,
    get: Get,
    got: Vec<u8>,
    /// An app's bytes so far, and all there will be.
    at: u64,
    size: u64,
    /// The files of a large app.
    pack: Option<Pack>,
    url: String,
    /// Broken off this often without anything new, and when to try again (0: it goes on).
    broken: u32,
    again: u64,
    /// All of it came: checked with the next step (the window says so meanwhile).
    whole: bool,
}

pub struct Fetcher {
    tls: Option<Tls>,
    now: Option<Now>,
    /// Apps to fetch, then whether the list is wanted, then pictures.
    apps: VecDeque<String>,
    list: bool,
    shots: Vec<Shot>,
}

impl Default for Fetcher {
    fn default() -> Fetcher {
        Fetcher { tls: None, now: None, apps: VecDeque::new(), list: false, shots: vec![] }
    }
}

impl Fetcher {
    pub fn want_list(&mut self) {
        self.list = true;
    }

    pub fn want_app(&mut self, id: &str) {
        if self.app(id).is_none() {
            self.apps.push_back(id.into());
        }
    }

    pub fn want_shots(&mut self, s: Vec<Shot>) {
        self.shots = s;
        self.shots.reverse();
    }

    /// How far app `id` is: bytes and all of them (0 of 0: it waits). None: it isn't coming.
    pub fn app(&self, id: &str) -> Option<(u64, u64)> {
        match &self.now {
            Some(n) if n.what == What::App(id.into()) => Some((n.at, n.size)),
            _ => self.apps.iter().any(|a| a == id).then_some((0, 0)),
        }
    }

    pub fn list_coming(&self) -> bool {
        self.list || self.now.as_ref().is_some_and(|n| n.what == What::List)
    }

    /// An app is coming.
    pub fn busy(&self) -> bool {
        !self.apps.is_empty() || matches!(&self.now, Some(Now { what: What::App(_), .. }))
    }

    pub fn idle(&self) -> bool {
        self.now.is_none() && self.apps.is_empty() && !self.list && self.shots.is_empty()
    }

    pub fn stop(&mut self, host: &mut dyn Host, id: &str) {
        self.apps.retain(|a| a != id);
        if self.now.as_ref().is_some_and(|n| n.what == What::App(id.into())) {
            self.end(host);
            host.stop(true);
        }
    }

    fn end(&mut self, host: &mut dyn Host) {
        if let Some(mut n) = self.now.take() {
            n.get.close(host);
        }
    }

    pub fn step(&mut self, host: &mut dyn Host) -> Option<Done> {
        if self.now.is_none() {
            return self.start(host);
        }
        let n = self.now.as_mut()?;
        if n.pack.is_some() && !n.whole {
            let r = self.step_pack(host)?;
            self.end(host);
            host.stop(r.1);
            return Some(Done::App { id: r.0, refused: r.1, r: Err(r.2) });
        }
        let r = if n.whole { Ok(true) } else { n.get.step(host, &mut n.got, STEP).and_then(|_| match &n.what {
            What::App(_) => {
                n.at += n.got.len() as u64;
                // (Longer than it should be: no need to wait for the rest.)
                let ok = n.got.is_empty() || host.piece(&n.got);
                n.got.clear();
                Ok(n.get.done || !ok)
            }
            What::List if n.got.len() > LIST_MAX => Err("The list of apps is too long.".into()),
            What::Shot(s) if n.got.len() > s.size => Err(String::new()),
            _ => Ok(n.get.done),
        }) };
        if r == Ok(true) && !n.whole && matches!(n.what, What::App(_)) {
            (n.whole, n.at) = (true, n.size);
            return None;
        }
        let got = match r {
            Ok(false) => return None,
            Ok(true) => Ok(()),
            Err(e) => Err(e),
        };
        let (what, body) = (n.what.clone(), std::mem::take(&mut n.got));
        self.end(host);
        Some(match what {
            What::List => Done::List(got.and_then(|_| host.offer(&body))),
            What::App(id) => match got {
                Ok(()) => {
                    let r = host.finish();
                    Done::App { id, refused: r.is_err(), r }
                }
                Err(e) => {
                    host.stop(false);
                    Done::App { id, refused: false, r: Err(e) }
                }
            },
            What::Shot(s) => {
                let sha: String = host.sha256(&body).iter().map(|b| format!("{b:02x}")).collect();
                let good = got.is_ok() && sha == s.sha256;
                Done::Shot(s, good.then_some(body))
            }
        })
    }

    /// The next bytes of a large app. Some: it can't go on (the app, whether what came is
    /// wrong, why).
    fn step_pack(&mut self, host: &mut dyn Host) -> Option<(String, bool, String)> {
        let n = self.now.as_mut()?;
        let (Some(pack), What::App(id)) = (n.pack.as_mut(), &n.what) else { return None };
        let now = host.now();
        if n.again != 0 {
            if now < n.again {
                return None;
            }
            n.again = 0;
            let tls = self.tls.get_or_insert_with(Tls::new).clone();
            match Get::part(host, &tls, &n.url, pack.wants()) {
                Ok(get) => n.get = get,
                Err(e) => return Self::broke(n, now, e),
            }
        }
        let r = n.get.step(host, &mut n.got, STEP);
        let had = n.got.len() as u64;
        // (Each file as it is unpacked goes to the drive at once.)
        let fits = pack.take(&n.got, &mut |d| host.piece(d));
        n.got.clear();
        n.at += had;
        if had > 0 {
            n.broken = 0;
        }
        match fits {
            Err(e) => return Some((id.clone(), true, e)),
            // The kernel won't have it: it says why when asked to finish.
            Ok(false) => n.whole = true,
            Ok(true) if pack.wants().is_none() => (n.whole, n.at) = (true, n.size),
            Ok(true) => match r {
                Err(e) => return Self::broke(n, now, e),
                // The end of a row of files; the next ones are further on.
                Ok(_) if n.get.done && pack.between() => n.again = now.max(1),
                Ok(_) if n.get.done => return Self::broke(n, now, "The download ended too soon.".into()),
                Ok(_) => {}
            },
        }
        None
    }

    fn broke(n: &mut Now, now: u64, why: String) -> Option<(String, bool, String)> {
        let What::App(id) = &n.what else { return None };
        n.broken += 1;
        n.again = now + 500 * u64::from(n.broken).pow(2);
        (n.broken > BREAKS).then(|| (id.clone(), false, why + " What is here already doesn't come twice."))
    }

    fn start(&mut self, host: &mut dyn Host) -> Option<Done> {
        let mut pack = None;
        let (what, url, size) = if let Some(id) = self.apps.pop_front() {
            match host.begin(&id) {
                Ok(t) => {
                    let mut lines = t.lines();
                    let (url, size) = lines.next().and_then(|l| l.rsplit_once(' ')).unwrap_or(("", "0"));
                    let parts: VecDeque<Part> = lines.filter_map(Part::read).collect();
                    let size = size.parse().unwrap_or(0);
                    if size == 0 {
                        // (All of it is here from before.)
                        let r = host.finish();
                        return Some(Done::App { id, refused: r.is_err(), r });
                    }
                    pack = (!parts.is_empty()).then(|| Pack::new(parts));
                    (What::App(id), url.to_string(), size)
                }
                Err(e) => return Some(Done::App { id, refused: false, r: Err(e) }),
            }
        } else if std::mem::take(&mut self.list) {
            (What::List, host.list_url(), 0)
        } else {
            let s = self.shots.pop()?;
            let url = s.url.clone();
            (What::Shot(s), url, 0)
        };
        let tls = self.tls.get_or_insert_with(Tls::new).clone();
        match Get::part(host, &tls, &url, pack.as_ref().and_then(Pack::wants)) {
            Ok(get) => {
                self.now = Some(Now { what, get, got: vec![], at: 0, size, pack, url, broken: 0, again: 0, whole: false });
                None
            }
            Err(e) => Some(match what {
                What::List => Done::List(Err(e)),
                What::App(id) => {
                    host.stop(false);
                    Done::App { id, refused: false, r: Err(e) }
                }
                What::Shot(s) => Done::Shot(s, None),
            }),
        }
    }
}
