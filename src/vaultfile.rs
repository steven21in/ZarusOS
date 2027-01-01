//! What Daybreak's saved passwords look like on the drive. Nothing here reads or writes
//! it (vault.rs does).
//!
//! A random master key encrypts them; the file starts with that key, encrypted with one
//! made from the master password (gallerylock.rs, as for the private album). What stays
//! visible: that there are saved passwords, and roughly how many.
//!
//! File: a key file, "LGPASSW1", nonce (24), the list (padded to `STEP`, + 16).
//! List: turn (u32), logins (u32), each: when it was saved (u64), then the site, the name
//! and the password, a length (u16) before each.

use alloc::string::String;
use alloc::vec::Vec;

use crate::gallerylock::{self as lock, Key, Secret};

const MAGIC: &[u8; 8] = b"LGPASSW1";
const STEP: usize = 4096;
/// The longest site, name or password.
pub const LONG: usize = 1000;
pub const MOST: usize = 2000;

pub struct Login {
    /// Names it until the vault closes.
    pub id: u32,
    /// "https://host", with a port if it has one.
    pub site: String,
    pub user: String,
    pub password: Secret,
    /// Seconds, by the browser's clock.
    pub when: u64,
}

/// The saved passwords, open.
pub struct Book {
    key: Key,
    key_file: Vec<u8>,
    turn: u32,
    last: u32,
    pub list: Vec<Login>,
}

/// The same site, with or without "www."?
pub fn same_site(a: &str, b: &str) -> bool {
    fn parts(t: &str) -> Option<(&str, &str)> {
        let (scheme, host) = t.split_once("://")?;
        Some((scheme, host.strip_prefix("www.").unwrap_or(host)))
    }
    parts(a).is_some_and(|a| Some(a) == parts(b))
}

impl Book {
    /// An empty one, for a key and its key file.
    pub fn new(key: Key, key_file: Vec<u8>) -> Book {
        Book { key, key_file, turn: 0, last: 0, list: Vec::new() }
    }

    /// Open a file. None: that isn't the password.
    pub fn open(file: &[u8], password: &[u8]) -> Result<Option<Book>, String> {
        let bad = || String::from("The saved passwords are damaged.");
        let (head, rest) = file.split_at_checked(lock::KEY_FILE).ok_or_else(bad)?;
        let nonce: [u8; 24] = rest.get(8..32).and_then(|n| n.try_into().ok()).filter(|_| rest.starts_with(MAGIC)).ok_or_else(bad)?;
        let Some(key) = lock::open_key_file(head, password)? else { return Ok(None) };
        let mut plain = lock::open_text(&key, nonce, &rest[32..], MAGIC).ok_or_else(bad)?;
        let mut b = Book::new(key, head.to_vec());
        let read = b.read(&plain);
        lock::erase(&mut plain);
        read.map(|_| Some(b)).ok_or_else(bad)
    }

    fn read(&mut self, mut b: &[u8]) -> Option<()> {
        fn take<'a>(b: &mut &'a [u8], n: usize) -> Option<&'a [u8]> {
            let (a, rest) = b.split_at_checked(n)?;
            *b = rest;
            Some(a)
        }
        fn text(b: &mut &[u8]) -> Option<String> {
            let n = u16::from_le_bytes(take(b, 2)?.try_into().ok()?);
            core::str::from_utf8(take(b, n as usize)?).ok().map(String::from)
        }
        self.turn = u32::from_le_bytes(take(&mut b, 4)?.try_into().ok()?);
        let n = u32::from_le_bytes(take(&mut b, 4)?.try_into().ok()?);
        for _ in 0..n {
            let when = u64::from_le_bytes(take(&mut b, 8)?.try_into().ok()?);
            let (site, user, password) = (text(&mut b)?, text(&mut b)?, Secret(text(&mut b)?));
            self.last += 1;
            self.list.push(Login { id: self.last, site, user, password, when });
        }
        Some(())
    }

    /// The file, one turn later. `nonce` is fresh random bytes.
    pub fn seal(&mut self, nonce: [u8; 24]) -> Result<Vec<u8>, String> {
        self.turn += 1;
        // (All its room at once: nothing is left behind in memory by growing.)
        let size: usize = 8 + self.list.iter().map(|l| 14 + l.site.len() + l.user.len() + l.password.0.len()).sum::<usize>();
        let mut plain = Vec::with_capacity(size.next_multiple_of(STEP));
        plain.extend_from_slice(&self.turn.to_le_bytes());
        plain.extend_from_slice(&(self.list.len() as u32).to_le_bytes());
        for l in &self.list {
            plain.extend_from_slice(&l.when.to_le_bytes());
            for t in [&l.site, &l.user, &l.password.0] {
                plain.extend_from_slice(&(t.len() as u16).to_le_bytes());
                plain.extend_from_slice(t.as_bytes());
            }
        }
        plain.resize(size.next_multiple_of(STEP), 0);
        let sealed = lock::seal_text(&self.key, nonce, &plain, MAGIC);
        lock::erase(&mut plain);
        let mut out = self.key_file.clone();
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&nonce);
        out.extend_from_slice(&sealed?);
        Ok(out)
    }

    pub fn turn(&self) -> u32 {
        self.turn
    }

    /// The key and its file: trying a password, or making a file for a new one, is slow.
    pub fn keys(&self) -> (Key, Vec<u8>) {
        (self.key.clone(), self.key_file.clone())
    }

    /// Another master password from now on (`file`: made from the same key).
    pub fn change(&mut self, file: Vec<u8>) {
        self.key_file = file;
    }

    /// Those for `site`, the newest first.
    pub fn at(&self, site: &str) -> Vec<&Login> {
        let mut v: Vec<&Login> = self.list.iter().filter(|l| same_site(&l.site, site)).collect();
        v.sort_by_key(|l| core::cmp::Reverse(l.when));
        v
    }

    /// Keep a password: a new one for that name, or in place of its old one.
    pub fn put(&mut self, site: &str, user: &str, password: &str, when: u64) -> Result<(), String> {
        if site.is_empty() || password.is_empty() || [site, user, password].iter().any(|t| t.len() > LONG) {
            return Err(String::from("This password can't be saved."));
        }
        if let Some(l) = self.list.iter_mut().find(|l| same_site(&l.site, site) && l.user == user) {
            (l.password, l.when) = (Secret(String::from(password)), when);
            return Ok(());
        }
        if self.list.len() >= MOST {
            return Err(String::from("There are too many saved passwords."));
        }
        self.last += 1;
        self.list.push(Login { id: self.last, site: String::from(site), user: String::from(user), password: Secret(String::from(password)), when });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    const QUICK: lock::Cost = lock::Cost { mem_kib: 64, passes: 1 };

    fn book() -> Book {
        let key = Key::new([7; 32]);
        let file = lock::key_file(&key, b"open sesame", QUICK, [1; 16], [2; 24]).unwrap();
        let mut b = Book::new(key, file);
        b.put("https://a.org", "sam", "pa\tss\u{1F511}", 5).unwrap();
        b.put("https://www.b.org:8443", "", "x", 6).unwrap();
        b
    }

    #[test]
    fn it_opens_with_its_password_only() {
        let mut b = book();
        let file = b.seal([3; 24]).unwrap();
        assert!(!file.windows(5).any(|w| w == b"a.org") && !file.windows(3).any(|w| w == b"sam"));
        assert!(Book::open(&file, b"open sesam").unwrap().is_none());
        let c = Book::open(&file, b"open sesame").unwrap().unwrap();
        assert_eq!((c.turn(), c.list.len()), (1, 2));
        assert_eq!((c.list[0].user.as_str(), c.list[0].password.0.as_str(), c.list[0].when), ("sam", "pa\tss\u{1F511}", 5));
        // Any byte changed or cut off is noticed.
        for at in [0, 20, 100, 113, 130, 160, file.len() - 1] {
            let mut f = file.clone();
            f[at] ^= 1;
            assert!(!matches!(Book::open(&f, b"open sesame"), Ok(Some(_))), "{at}");
        }
        for n in [0, 50, 112, 130, 144, 150, file.len() - 1] {
            assert!(Book::open(&file[..n], b"open sesame").is_err(), "{n}");
        }
    }

    #[test]
    fn a_new_master_password_replaces_the_old_one() {
        let mut b = book();
        let (key, _) = b.keys();
        b.change(lock::key_file(&key, b"new", QUICK, [4; 16], [5; 24]).unwrap());
        let file = b.seal([6; 24]).unwrap();
        assert!(Book::open(&file, b"open sesame").unwrap().is_none());
        assert_eq!(Book::open(&file, b"new").unwrap().unwrap().list.len(), 2);
    }

    #[test]
    fn a_site_is_its_scheme_host_and_port() {
        let mut b = book();
        for (site, n) in [("https://a.org", 1), ("https://www.a.org", 1), ("http://a.org", 0), ("https://x.a.org", 0), ("https://a.org.evil.com", 0), ("https://a.org:81", 0), ("https://b.org:8443", 1), ("", 0), ("a.org", 0)] {
            assert_eq!(b.at(site).len(), n, "{site}");
        }
        b.put("https://a.org", "sam", "new", 9).unwrap();
        b.put("https://a.org", "kim", "y", 8).unwrap();
        assert_eq!(b.at("https://a.org").iter().map(|l| l.user.as_str()).collect::<Vec<_>>(), vec!["sam", "kim"]);
        assert_eq!(b.at("https://a.org")[0].password.0, "new");
        assert!(b.put("https://a.org", "z", "", 1).is_err() && b.put("https://a.org", "z", &"p".repeat(LONG + 1), 1).is_err());
    }
}
