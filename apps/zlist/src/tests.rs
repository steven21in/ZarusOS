use super::*;
use ed25519_compact::{KeyPair, Seed};
use std::format;
use std::string::ToString;

const BODY: &str = "number 7\ndate 2026-12-30\napp draw\nname Draw\nversion 1.2.0\nfile https://x/draw.exe 5 2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824\ninterface 1\nnews One\nnews Two\nlater-thing x\n";

fn pair(n: u8) -> KeyPair {
    KeyPair::from_seed(Seed::new([n; 32]))
}
fn trust(n: u8, key_number: u32, list: u64) -> Trust {
    Trust { key_number, key: *pair(n).pk, list }
}
fn made(by: u8, head: &str, body: &str) -> Vec<u8> {
    let sig = pair(by).sk.sign(list_message(body.as_bytes()), None);
    format!("{FIRST_LINE}\n{head}sig {}\n--\n{body}", hex(&*sig)).into_bytes()
}
fn new_key(by: u8, number: u32, n: u8) -> String {
    let key = *pair(n).pk;
    format!("key {number} {} {}\n", hex(&key), hex(&*pair(by).sk.sign(key_message(number, &key), None)))
}
fn open_it(d: &[u8], t: Trust) -> Result<(List, Trust), Refused> {
    open(d, &pair(9).pk, &t)
}

#[test]
fn a_good_list() {
    let (l, t) = open_it(&made(1, "", BODY), trust(1, 1, 5)).unwrap();
    assert_eq!((l.number, l.date.as_str(), l.apps.len(), t.list), (7, "2026-12-30", 1, 7));
    let a = &l.apps[0];
    assert_eq!((a.name.as_str(), a.version.as_str(), a.file.size, a.news.len()), ("Draw", "1.2.0", 5, 2));
    // The same one again is fine.
    assert!(open_it(&made(1, "", BODY), t).is_ok());
}

#[test]
fn every_changed_byte_is_noticed() {
    let good = made(1, "", BODY);
    for k in 0..good.len() {
        let mut d = good.clone();
        d[k] ^= 1;
        assert!(open_it(&d, trust(1, 1, 0)).is_err(), "byte {k}");
    }
    for k in 0..good.len() {
        assert!(open_it(&good[..k], trust(1, 1, 0)).is_err(), "cut at {k}");
    }
}

#[test]
fn old_lists_and_other_keys() {
    assert_eq!(open_it(&made(1, "", BODY), trust(1, 1, 8)), Err(Refused::Old));
    assert_eq!(open_it(&made(2, "", BODY), trust(1, 1, 0)), Err(Refused::Signature));
    // The reserve key names keys; it signs no lists.
    assert_eq!(open_it(&made(9, "", BODY), trust(1, 1, 0)), Err(Refused::Signature));
}

#[test]
fn another_everyday_key() {
    let d = made(2, &new_key(9, 2, 2), BODY);
    // Lists count from the start again, whatever the lost key had used up.
    let (_, t) = open_it(&d, trust(1, 1, u64::MAX)).unwrap();
    assert_eq!(t, trust(2, 2, 7));
    assert!(open_it(&d, t).is_ok());
    // The lost key is worth nothing now, nor is the line that once named it.
    assert_eq!(open_it(&made(1, "", BODY), t), Err(Refused::Signature));
    assert_eq!(open_it(&made(1, &new_key(9, 1, 1), BODY), t), Err(Refused::Old));
    // The everyday key can't name another one, nor can a number be used twice.
    assert_eq!(open_it(&made(3, &new_key(2, 3, 3), BODY), t), Err(Refused::Signature));
    assert_eq!(open_it(&made(3, &new_key(9, 2, 3), BODY), t), Err(Refused::Signature));
}

#[test]
fn a_signature_for_one_thing_is_none_for_another() {
    let key = *pair(3).pk;
    let sig = pair(1).sk.sign(key_message(2, &key), None);
    let d = format!("{FIRST_LINE}\nsig {}\n--\n2 {}\n", hex(&*sig), hex(&key));
    assert_eq!(open_it(d.as_bytes(), trust(1, 1, 0)), Err(Refused::Signature));
}

#[test]
fn what_an_app_must_have() {
    let sha = "0".repeat(64);
    let all = ["name N".to_string(), "version 1.0".into(), format!("file https://x 5 {sha}"), "interface 1".into()];
    let list = |app: &str, l: &[String]| read(&format!("number 1\napp {app}\n{}\n", l.join("\n"))).unwrap().apps.len();
    assert_eq!(list("a-1", &all), 1);
    for k in 0..all.len() {
        let mut l = all.to_vec();
        l.remove(k);
        assert_eq!(list("a", &l), 0);
    }
    for id in ["", "../x", "A", "a b", "a\\b"] {
        assert_eq!(list(id, &all), 0);
    }
    assert!(read("date x\n").is_none());
}

#[test]
fn an_app_of_many_files() {
    let sha = "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824";
    let body = |parts: &str, size: u64| format!("number 1\napp big\nname Big\nversion 1\npack https://x/big.pack {size} {sha}\n{parts}interface 1\napp draw\nname Draw\nversion 1\nfile https://x/d.exe 5 {sha}\ninterface 1\n");
    let good = format!("part BIG.EXE 10 {sha} 7\npart locales/en-US.pak 1000 {sha} 300\n");
    let l = read(&body(&good, 307)).unwrap();
    assert_eq!(l.apps.len(), 2);
    let a = &l.apps[0];
    assert_eq!((a.size(), a.program().0, a.parts[1].at, a.parts[1].packed), (1010, 10, 7, 300));
    assert_eq!((l.apps[1].size(), l.apps[1].parts.len()), (5, 0));
    // One line that isn't right, and the app isn't there; the others are.
    let big = |n: u64| format!("part A.EXE 10 {sha} 7\npart B {n} {sha} 300\n");
    let odd = [
        String::new(),
        format!("part BIG.EXE 10 {sha} 7\n"),
        good.replace("locales/", "../"),
        good.replace("locales/", "/"),
        good.replace("locales/", "a\\"),
        good.replace("locales/en-US.pak", "big.exe"),
        good.replace(" 300", ""),
        good.replace("1000 ", "0 "),
        good.replace("BIG.EXE 10", "BIG.EXE x"),
        good.replace("BIG.EXE 10 ", &format!("BIG.EXE {} ", APP_MAX + 1)),
        big(PACK_MAX),
        big(u64::MAX),
    ];
    for (k, o) in odd.iter().enumerate() {
        let l = read(&body(o, 307)).unwrap();
        assert!(l.apps.len() == 1 && l.apps[0].id == "draw", "{k}: {o}");
    }
    // Parts belong to a pack, not to a file.
    assert_eq!(read(&body(&good, 307).replace("pack ", "file ")).unwrap().apps.len(), 1);
}

#[test]
fn versions() {
    assert!(newer("1.10", "1.9.9") && newer("1.0.1", "1.0") && !newer("1.0", "1.0.0") && !newer("0.9", "1"));
    for bad in ["", "1.", "1.a", "v1", "1.2.3.4.5", "-1", "+1", "1.9999999999"] {
        assert_eq!(number(bad), None, "{bad}");
    }
}

// ---- the system's list ----

const SYSTEM: &str = "number 3\nversion 0.8\ndate 2027-01-12\nnew One\nfixed Two\nlater-thing x\npack https://x/p.pack 12\nfile KERNEL 5 2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824\nfile WINE/NLS/a.nls 7 2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824\n";

fn system_made(by: u8, body: &str) -> Vec<u8> {
    let sig = pair(by).sk.sign(system::message(body.as_bytes()), None);
    format!("{}\nsig {}\n--\n{body}", system::FIRST_LINE, hex(&*sig)).into_bytes()
}

#[test]
fn a_good_system() {
    let d = system_made(9, SYSTEM);
    let r = system::open(&d, &pair(9).pk, 3).unwrap();
    assert_eq!((r.version.as_str(), r.news.len(), r.files[1].at, r.files[1].size), ("0.8", 2, 5, 7));
    assert_eq!(system::open(&d, &pair(9).pk, 4), Err(Refused::Old));
    for k in 0..d.len() {
        let mut bad = d.clone();
        bad[k] ^= 1;
        assert!(system::open(&bad, &pair(9).pk, 0).is_err(), "byte {k}");
        assert!(system::open(&d[..k], &pair(9).pk, 0).is_err(), "cut at {k}");
    }
}

#[test]
fn the_everyday_key_and_the_store_s_words_are_no_good_for_it() {
    assert_eq!(system::open(&system_made(1, SYSTEM), &pair(9).pk, 0), Err(Refused::Signature));
    // Signed by the right key, but as a list of apps.
    let sig = pair(9).sk.sign(list_message(SYSTEM.as_bytes()), None);
    let d = format!("{}\nsig {}\n--\n{SYSTEM}", system::FIRST_LINE, hex(&*sig));
    assert_eq!(system::open(d.as_bytes(), &pair(9).pk, 0), Err(Refused::Signature));
}

#[test]
fn files_only_where_they_belong() {
    let with = |name: &str| system::read(&SYSTEM.replace("WINE/NLS/a.nls", name));
    assert!(with("DRAW.EXE").is_some());
    for bad in ["../PREFS.TXT", "/a", "a/", "a//b", "C:a", "a\\b", "OLD/X", "next/x", "STORE.TXT", "kernela.efi", "Kernel", "KERNEL", "", "."] {
        assert!(with(bad).is_none(), "{bad}");
    }
    assert!(system::read(&SYSTEM.replace("pack 12", "pack 13")).is_none());
}

// ---- the protection lists ----

const LISTS: &str = "number 3\ndate 2027-01-12\nlater-thing x\nfile RULES.BIN 5 2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824 https://x/r\nfile LATER.BIN 5 2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824 https://x/l\n";

fn lists_made(by: u8, head: &str, body: &str) -> Vec<u8> {
    let sig = pair(by).sk.sign(lists::message(body.as_bytes()), None);
    format!("{}\n{head}sig {}\n--\n{body}", lists::FIRST_LINE, hex(&*sig)).into_bytes()
}

#[test]
fn good_lists() {
    let d = lists_made(1, "", LISTS);
    let open = |d: &[u8], t: Trust| lists::open(d, &pair(9).pk, &t);
    let (l, t) = open(&d, trust(1, 1, 3)).unwrap();
    // (A file it doesn't know is never written anywhere.)
    assert_eq!((l.number, t.list, l.files.len(), l.files[0].name, l.files[0].size), (3, 3, 1, "RULES.BIN", 5));
    assert_eq!(open(&d, trust(1, 1, 4)), Err(Refused::Old));
    for k in 0..d.len() {
        let mut bad = d.clone();
        bad[k] ^= 1;
        assert!(open(&bad, trust(1, 1, 0)).is_err(), "byte {k}");
        assert!(open(&d[..k], trust(1, 1, 0)).is_err(), "cut at {k}");
    }
    // The reserve key names another everyday key, and numbers begin anew.
    let (_, t) = open(&lists_made(2, &new_key(9, 2, 2), LISTS), trust(1, 1, 100)).unwrap();
    assert_eq!((t.key_number, t.list), (2, 3));
}

#[test]
fn only_what_was_signed_as_protection_lists() {
    let sig = pair(1).sk.sign(list_message(LISTS.as_bytes()), None);
    let d = format!("{}\nsig {}\n--\n{LISTS}", lists::FIRST_LINE, hex(&*sig));
    assert_eq!(lists::open(d.as_bytes(), &pair(9).pk, &trust(1, 1, 0)), Err(Refused::Signature));
    assert!(open_it(&lists_made(1, "", LISTS), trust(1, 1, 0)).is_err());
    for bad in [LISTS.replace("BIN 5", "BIN 0"), LISTS.replace("BIN 5", "BIN 999999999"), LISTS.replace("LATER", "RULES"), String::from("number 3\n")] {
        assert!(lists::read(&bad).is_none(), "{bad}");
    }
}
