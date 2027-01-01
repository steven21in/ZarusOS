//! Splitting a command line the way a Linux shell does: words with quotes, `$NAME`,
//! `|`, `<`, `>`, `>>`, `;`, `&&`, `||` and `# comments`; and file name patterns.
//! No kernel calls in here, so it can be tested on any computer.

use alloc::string::String;
use alloc::vec::Vec;

/// A piece of a word: its text and how it was quoted (none, ' or ").
#[derive(Clone, Debug, PartialEq)]
pub struct Piece {
    pub text: String,
    pub quote: char,
}
pub type Word = Vec<Piece>;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Redirect {
    From,
    To,
    Append,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Command {
    pub words: Vec<Word>,
    pub redirects: Vec<(Redirect, Word)>,
}

/// When a pipeline runs, given how the one before it ended.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum When {
    Always,
    IfOk,
    IfFailed,
}

pub type Pipeline = Vec<Command>;

/// Unquoted `\x` keeps x out of patterns and expansion: marked as this quote.
const LITERAL: char = '\'';

pub fn parse(line: &str) -> Result<Vec<(When, Pipeline)>, String> {
    let mut out: Vec<(When, Pipeline)> = Vec::new();
    let mut when = When::Always;
    let mut pipe: Pipeline = Vec::new();
    let mut cmd = Command::default();
    let mut redirect: Option<Redirect> = None;
    let mut it = line.chars().peekable();
    loop {
        while it.peek().is_some_and(|c| c.is_whitespace()) {
            it.next();
        }
        let Some(&c) = it.peek() else { break };
        match c {
            '#' => break,
            '|' | '&' | ';' => {
                it.next();
                let double = c != ';' && it.peek() == Some(&c);
                if double {
                    it.next();
                }
                if redirect.is_some() {
                    return Err(String::from("a file name is missing after < or >"));
                }
                if cmd == Command::default() {
                    return Err(alloc::format!("a command is missing before {c}"));
                }
                pipe.push(core::mem::take(&mut cmd));
                match (c, double) {
                    ('|', false) => continue,
                    ('&', false) => return Err(String::from("running in the background with & isn't possible yet")),
                    _ => {}
                }
                out.push((when, core::mem::take(&mut pipe)));
                when = match c {
                    '&' => When::IfOk,
                    '|' => When::IfFailed,
                    _ => When::Always,
                };
            }
            '<' | '>' => {
                it.next();
                if redirect.is_some() {
                    return Err(String::from("a file name is missing after < or >"));
                }
                redirect = Some(match c {
                    '<' => Redirect::From,
                    _ if it.peek() == Some(&'>') => {
                        it.next();
                        Redirect::Append
                    }
                    _ => Redirect::To,
                });
            }
            _ => {
                let w = word(&mut it)?;
                match redirect.take() {
                    Some(r) => cmd.redirects.push((r, w)),
                    None => cmd.words.push(w),
                }
            }
        }
    }
    if redirect.is_some() {
        return Err(String::from("a file name is missing after < or >"));
    }
    if cmd != Command::default() {
        pipe.push(cmd);
    } else if !pipe.is_empty() || when != When::Always {
        return Err(String::from("a command is missing at the end"));
    }
    if !pipe.is_empty() {
        out.push((when, pipe));
    }
    Ok(out)
}

fn word(it: &mut core::iter::Peekable<core::str::Chars>) -> Result<Word, String> {
    let mut w: Word = Vec::new();
    let add = |w: &mut Word, c: char, quote: char| match w.last_mut() {
        Some(p) if p.quote == quote => p.text.push(c),
        _ => w.push(Piece { text: String::from(c), quote }),
    };
    while let Some(&c) = it.peek() {
        match c {
            '\'' | '"' => {
                it.next();
                // An empty pair is still a word.
                if w.last().is_none_or(|p| p.quote != c) {
                    w.push(Piece { text: String::new(), quote: c });
                }
                loop {
                    match it.next() {
                        None => return Err(alloc::format!("a closing {c} is missing")),
                        Some(e) if e == c => break,
                        // Inside "": only \" \\ and \$ are special (C:\DIR stays as it is).
                        Some('\\') if c == '"' && matches!(it.peek(), Some('"' | '\\' | '$')) => {
                            let e = it.next().unwrap_or('\\');
                            add(&mut w, e, if e == '$' { LITERAL } else { '"' });
                        }
                        Some(e) => add(&mut w, e, c),
                    }
                }
            }
            '\\' => {
                it.next();
                match it.peek() {
                    // `\ ` and friends: that character itself. Before a letter it is a
                    // Windows path separator, which works like /.
                    Some(&e) if !e.is_alphanumeric() && e != '.' && e != '_' => {
                        it.next();
                        add(&mut w, e, LITERAL);
                    }
                    _ => add(&mut w, '/', ' '),
                }
            }
            c if c.is_whitespace() || "|&;<>".contains(c) => break,
            c => {
                it.next();
                add(&mut w, c, ' ');
            }
        }
    }
    Ok(w)
}

/// Replace `$NAME`, `${NAME}` and `$?` in the pieces where it applies.
pub fn expand(w: &Word, var: &dyn Fn(&str) -> String) -> Word {
    w.iter()
        .map(|p| {
            if p.quote == '\'' || !p.text.contains('$') {
                return p.clone();
            }
            let mut out = String::new();
            let mut rest = p.text.as_str();
            while let Some(i) = rest.find('$') {
                out.push_str(&rest[..i]);
                rest = &rest[i + 1..];
                let (name, after) = if let Some(r) = rest.strip_prefix('{') {
                    r.split_once('}').unwrap_or((r, ""))
                } else if let Some(r) = rest.strip_prefix('?') {
                    ("?", r)
                } else {
                    rest.split_at(rest.find(|c: char| !c.is_alphanumeric() && c != '_').unwrap_or(rest.len()))
                };
                if name.is_empty() {
                    out.push('$');
                } else {
                    out.push_str(&var(name));
                }
                rest = after;
            }
            out.push_str(rest);
            Piece { text: out, quote: p.quote }
        })
        .collect()
}

pub fn text(w: &Word) -> String {
    w.iter().map(|p| p.text.as_str()).collect()
}

/// `NAME=value` (the name unquoted): a variable is set.
pub fn assignment(w: &Word) -> Option<(String, Word)> {
    let first = w.first().filter(|p| p.quote == ' ')?;
    let (name, value) = first.text.split_once('=')?;
    if name.is_empty() || name.starts_with(|c: char| c.is_ascii_digit()) || !name.chars().all(|c| c.is_alphanumeric() || c == '_') {
        return None;
    }
    let mut v = alloc::vec![Piece { text: String::from(value), quote: ' ' }];
    v.extend_from_slice(&w[1..]);
    Some((String::from(name), v))
}

/// The word as a file name pattern: (character, may be a wildcard).
pub fn pattern(w: &Word) -> Vec<(char, bool)> {
    w.iter().flat_map(|p| p.text.chars().map(|c| (c, p.quote == ' '))).collect()
}

pub fn is_pattern(p: &[(char, bool)]) -> bool {
    p.iter().any(|&(c, live)| live && matches!(c, '*' | '?' | '['))
}

/// Does `name` match (upper and lower case alike, as the disk treats names)?
pub fn matches(p: &[(char, bool)], name: &[char]) -> bool {
    // Where to go back to when a character doesn't fit: after the last `*`.
    let (mut i, mut j) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while j < name.len() {
        if i < p.len() && p[i] == ('*', true) {
            star = Some((i, j));
            i += 1;
            continue;
        }
        if let Some(n) = one(&p[i.min(p.len())..], name[j]) {
            i += n;
            j += 1;
            continue;
        }
        let Some((si, sj)) = star else { return false };
        star = Some((si, sj + 1));
        (i, j) = (si + 1, sj + 1);
    }
    p[i..].iter().all(|&c| c == ('*', true))
}

/// Does the pattern's next item take `c`? Returns its length in the pattern.
fn one(p: &[(char, bool)], c: char) -> Option<usize> {
    let same = |a: char, b: char| a == b || a.to_lowercase().eq(b.to_lowercase());
    match *p.first()? {
        ('?', true) => Some(1),
        ('[', true) => {
            let Some(end) = p.iter().skip(2).position(|x| x.0 == ']').map(|k| k + 2) else {
                return same('[', c).then_some(1);
            };
            let not = matches!(p[1].0, '!' | '^');
            let set = &p[if not { 2 } else { 1 }..end];
            let mut hit = false;
            let mut k = 0;
            while k < set.len() {
                if k + 2 < set.len() && set[k + 1].0 == '-' {
                    let l = c.to_ascii_lowercase();
                    hit |= (set[k].0..=set[k + 2].0).contains(&c) || (set[k].0..=set[k + 2].0).contains(&l);
                    k += 3;
                } else {
                    hit |= same(set[k].0, c);
                    k += 1;
                }
            }
            (hit != not).then_some(end + 1)
        }
        (x, _) => same(x, c).then_some(1),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(line: &str) -> Vec<String> {
        parse(line).unwrap()[0].1[0].words.iter().map(text).collect()
    }
    fn glob(p: &str, n: &str) -> bool {
        let w = parse(p).unwrap()[0].1[0].words[0].clone();
        matches(&pattern(&w), &n.chars().collect::<Vec<_>>())
    }

    #[test]
    fn quotes_and_paths() {
        assert_eq!(words("echo a  'b  c' \"d e\"f \"\""), ["echo", "a", "b  c", "d ef", ""]);
        assert_eq!(words("cd Program\\ Files"), ["cd", "Program Files"]);
        assert_eq!(words("cat \\Apps\\Test\\a.txt"), ["cat", "/Apps/Test/a.txt"]);
        assert_eq!(words("cat \"C:\\Apps\\x\" # note"), ["cat", "C:\\Apps\\x"]);
        assert!(parse("echo 'open").is_err());
    }

    #[test]
    fn lists_and_pipes() {
        let p = parse("a | b x > out 2 && c || d; e >> f < g").unwrap();
        let when: Vec<When> = p.iter().map(|x| x.0).collect();
        assert_eq!(when, [When::Always, When::IfOk, When::IfFailed, When::Always]);
        assert_eq!(p[0].1.len(), 2);
        assert_eq!(p[0].1[1].redirects[0].0, Redirect::To);
        assert_eq!(p[3].1[0].redirects.len(), 2);
        assert_eq!(parse("a;").unwrap().len(), 1);
        assert_eq!(parse("  # only a comment").unwrap().len(), 0);
        for bad in ["| a", "a |", "a &&", "a >", "a > | b", "a &", ";;"] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn variables() {
        let var = |n: &str| String::from(match n { "A" => "1", "?" => "0", _ => "" });
        let e = |l: &str| text(&expand(&parse(l).unwrap()[0].1[0].words[0], &var));
        assert_eq!(e("x$A/${A}y$?"), "x1/1y0");
        assert_eq!(e("'$A'\"$A\"\\$A\"\\$A\""), "$A1$A$A");
        assert_eq!(e("a$"), "a$");
        assert_eq!(assignment(&parse("X=a' b'").unwrap()[0].1[0].words[0]).map(|(n, v)| (n, text(&v))), Some(("X".into(), "a b".into())));
        assert!(assignment(&parse("'X=a'").unwrap()[0].1[0].words[0]).is_none());
    }

    #[test]
    fn patterns() {
        assert!(glob("*.TXT", "notes.txt"));
        assert!(glob("a*b*c", "aXbXbc"));
        assert!(!glob("a*b*c", "aXbXb"));
        assert!(glob("?at", "cat") && !glob("?at", "at"));
        assert!(glob("[a-c]x", "Bx") && !glob("[!a-c]x", "bx") && glob("[]", "[]"));
        assert!(!glob("'*'", "abc") && glob("'*'", "*"));
    }
}
