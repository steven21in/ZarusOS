//! Keys for zStore's list, on the PC of whoever signs it. tools/zstore.py runs it.
//!
//!     zsign new FILE            make a key, kept in FILE under a password; its public half
//!     zsign public FILE         a key's public half
//!     zsign sign FILE BODY      the signature of the list in BODY
//!     zsign name FILE N PUBLIC  with the reserve key: everyday key number N is PUBLIC
//!     zsign system FILE BODY    with the reserve key: the signature of a Zarus OS version's list
//!     zsign checksystem LIST RESERVE   would a system with this key take it?
//!     zsign lists FILE BODY     the signature of the newest protection lists
//!     zsign checklists LIST RESERVE N PUBLIC   would a system with these keys take them?
//!     zsign check LIST RESERVE N PUBLIC   would a system with these keys take the whole list?
//!
//! A password is asked for on the screen; it is never an argument, and keys are never shown.

use argon2::{Algorithm, Argon2, Params, Version};
use chacha20poly1305::aead::{Aead, KeyInit};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use ed25519_compact::{KeyPair, Seed};
use std::io::Write;
use zlist::{hex, key_message, list_message, lists, system, unhex};

type Res<T> = Result<T, String>;
const FIRST: &str = "zstore-key 1";
/// Fewer letters are guessed too fast by whoever finds the file.
const SHORTEST: usize = 10;

fn lock(password: &str, salt: &[u8; 16]) -> Res<XChaCha20Poly1305> {
    let mut k = [0u8; 32];
    // 256 MiB, 4 rounds: about a second, so that guessing takes long.
    let how = Params::new(256 << 10, 4, 1, Some(32)).map_err(|e| e.to_string())?;
    Argon2::new(Algorithm::Argon2id, Version::V0x13, how).hash_password_into(password.as_bytes(), salt, &mut k).map_err(|e| e.to_string())?;
    XChaCha20Poly1305::new_from_slice(&k).map_err(|e| e.to_string())
}

fn ask(what: &str) -> Res<String> {
    // (For tests, where nobody can type.)
    if let Ok(p) = std::env::var("ZSIGN_TEST_PASSWORD") {
        return Ok(p);
    }
    rpassword::prompt_password(what).map_err(|e| e.to_string())
}

/// Numbers nobody can guess.
fn random() -> [u8; 32] {
    *Seed::generate()
}

fn new(file: &str) -> Res<String> {
    let password = ask("A password for this key: ")?;
    if password.chars().count() < SHORTEST {
        return Err(format!("Too short: use {SHORTEST} letters or more."));
    }
    if ask("The same again: ")? != password {
        return Err("The two are not the same.".into());
    }
    let (seed, r, n) = (random(), random(), random());
    let salt: [u8; 16] = r[..16].try_into().unwrap();
    let nonce: [u8; 24] = n[..24].try_into().unwrap();
    let kept = lock(&password, &salt)?.encrypt(&XNonce::from(nonce), &seed[..]).map_err(|_| "The key can't be locked.")?;
    let public = hex(&*KeyPair::from_seed(Seed::new(seed)).pk);
    // (Never over another key.)
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).open(file).map_err(|e| format!("{file}: {e}"))?;
    let t = format!("{FIRST}\npublic {public}\nsalt {}\nnonce {}\nkey {}\n", hex(&salt), hex(&nonce), hex(&kept));
    f.write_all(t.as_bytes()).and_then(|_| f.sync_all()).map_err(|e| format!("{file}: {e}"))?;
    Ok(public)
}

fn field(file: &str, name: &str) -> Res<String> {
    let t = std::fs::read_to_string(file).map_err(|e| format!("{file}: {e}"))?;
    if t.lines().next() != Some(FIRST) {
        return Err(format!("{file} is no zStore key."));
    }
    let found = t.lines().find_map(|l| l.strip_prefix(name)?.strip_prefix(' '));
    found.map(|v| v.trim().to_string()).ok_or_else(|| format!("{file} is damaged."))
}

fn key(file: &str) -> Res<KeyPair> {
    let bad = || format!("{file} is damaged.");
    let salt = unhex(&field(file, "salt")?).ok_or_else(bad)?;
    let nonce: [u8; 24] = unhex(&field(file, "nonce")?).ok_or_else(bad)?;
    let kept: [u8; 48] = unhex(&field(file, "key")?).ok_or_else(bad)?;
    let password = ask(&format!("The password of {file}: "))?;
    let seed = lock(&password, &salt)?.decrypt(&XNonce::from(nonce), &kept[..]).map_err(|_| "Wrong password.")?;
    let pair = KeyPair::from_seed(Seed::from_slice(&seed).map_err(|_| bad())?);
    if hex(&*pair.pk) != field(file, "public")? { Err(bad()) } else { Ok(pair) }
}

fn run(a: &[&str]) -> Res<String> {
    match a {
        ["new", file] => new(file),
        ["public", file] => field(file, "public"),
        ["sign", file, body] => {
            let body = std::fs::read(body).map_err(|e| format!("{body}: {e}"))?;
            let text = std::str::from_utf8(&body).map_err(|e| e.to_string())?;
            zlist::read(text).ok_or("This is no list.")?;
            Ok(hex(&*key(file)?.sk.sign(list_message(&body), None)))
        }
        ["system", file, body] => {
            let body = std::fs::read(body).map_err(|e| format!("{body}: {e}"))?;
            let text = std::str::from_utf8(&body).map_err(|e| e.to_string())?;
            system::read(text).ok_or("This is no list of a Zarus OS version.")?;
            Ok(hex(&*key(file)?.sk.sign(system::message(&body), None)))
        }
        ["checksystem", list, reserve] => {
            let d = std::fs::read(list).map_err(|e| format!("{list}: {e}"))?;
            let r = system::open(&d, &unhex(reserve).ok_or("RESERVE is 64 letters and digits.")?, 0).map_err(|e| format!("Not good: {e:?}"))?;
            Ok(format!("list {} of {}: version {}, {} files", r.number, r.date, r.version, r.files.len()))
        }
        ["lists", file, body] => {
            let body = std::fs::read(body).map_err(|e| format!("{body}: {e}"))?;
            let text = std::str::from_utf8(&body).map_err(|e| e.to_string())?;
            lists::read(text).ok_or("This doesn't name protection lists.")?;
            Ok(hex(&*key(file)?.sk.sign(lists::message(&body), None)))
        }
        ["checklists", list, reserve, n, public] => {
            let d = std::fs::read(list).map_err(|e| format!("{list}: {e}"))?;
            let trust = zlist::Trust { key_number: n.parse().map_err(|_| "N is a number.")?, key: unhex(public).ok_or("PUBLIC is 64 letters and digits.")?, list: 0 };
            let (l, _) = lists::open(&d, &unhex(reserve).ok_or("RESERVE is 64 letters and digits.")?, &trust).map_err(|e| format!("Not good: {e:?}"))?;
            Ok(format!("lists {} of {}: {}", l.number, l.date, l.files.iter().map(|f| f.name).collect::<Vec<_>>().join(", ")))
        }
        ["name", file, n, public] => {
            let (n, public) = (n.parse().map_err(|_| "N is a number.")?, unhex(public).ok_or("PUBLIC is 64 letters and digits.")?);
            Ok(hex(&*key(file)?.sk.sign(key_message(n, &public), None)))
        }
        ["check", list, reserve, n, public] => {
            let d = std::fs::read(list).map_err(|e| format!("{list}: {e}"))?;
            let trust = zlist::Trust { key_number: n.parse().map_err(|_| "N is a number.")?, key: unhex(public).ok_or("PUBLIC is 64 letters and digits.")?, list: 0 };
            let (l, _) = zlist::open(&d, &unhex(reserve).ok_or("RESERVE is 64 letters and digits.")?, &trust).map_err(|e| format!("Not good: {e:?}"))?;
            // (An app that can't be read is left out without a word: here that is a mistake.)
            let said = String::from_utf8_lossy(&d).lines().filter(|l| l.starts_with("app ")).count();
            if l.apps.len() != said {
                return Err(format!("{said} apps are on it, but only {} can be read.", l.apps.len()));
            }
            Ok(format!("list {} of {}: {}", l.number, l.date, l.apps.iter().map(|a| format!("{} {}", a.name, a.version)).collect::<Vec<_>>().join(", ")))
        }
        _ => Err("zsign new FILE | public FILE | sign FILE BODY | system FILE BODY | checksystem LIST RESERVE | lists FILE BODY | checklists LIST RESERVE N PUBLIC | name FILE N PUBLIC | check LIST RESERVE N PUBLIC".into()),
    }
}

fn main() {
    let all: Vec<String> = std::env::args().skip(1).collect();
    match run(&all.iter().map(String::as_str).collect::<Vec<_>>()) {
        Ok(t) => println!("{t}"),
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    }
}
