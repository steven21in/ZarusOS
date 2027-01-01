//! Patterns for `grep` and `sed`: `.`, `[a-z]`, `[^x]`, `*`, `^`, `$`, and `\+`, `\?`,
//! `a\|b` (without the backslash after `-E`). Elsewhere a backslash takes a sign as it
//! is. No kernel calls in here, so it can be tested on any computer.

use alloc::string::String;
use alloc::vec::Vec;

#[derive(Clone, Debug, PartialEq)]
enum One {
    Any,
    Is(char),
    Set(Vec<(char, char)>, bool),
}

#[derive(Clone, Debug)]
struct Item {
    one: One,
    min: usize,
    many: bool,
}

/// One side of a `|`.
struct Branch {
    items: Vec<Item>,
    start: bool,
    end: bool,
}

pub struct Regex {
    branches: Vec<Branch>,
    ignore_case: bool,
}

/// A basic pattern as an extended one: there `\+` means what `+` means here.
fn to_extended(pattern: &str) -> Vec<char> {
    let mut out = Vec::new();
    let mut it = pattern.chars().peekable();
    let mut set = false;
    while let Some(c) = it.next() {
        match c {
            '\\' if !set && it.peek().is_some_and(|n| "+?|()".contains(*n)) => out.extend(it.next()),
            '\\' if !set => {
                out.push(c);
                out.extend(it.next());
            }
            '+' | '?' | '|' | '(' | ')' if !set => out.extend(['\\', c]),
            _ => {
                set = c == '[' || set && c != ']';
                out.push(c);
            }
        }
    }
    out
}

fn low(c: char) -> char {
    c.to_lowercase().next().unwrap_or(c)
}

impl Regex {
    /// `extended`: `+ ? |` work without a backslash (`-E`). `plain`: every sign stands
    /// for itself (`grep -F`).
    pub fn new(pattern: &str, ignore_case: bool, extended: bool, plain: bool) -> Result<Regex, String> {
        if plain {
            let items = pattern.chars().map(|c| Item { one: One::Is(c), min: 1, many: false }).collect();
            return Ok(Regex { branches: alloc::vec![Branch { items, start: false, end: false }], ignore_case });
        }
        let mut branches = Vec::new();
        let mut b = Branch { items: Vec::new(), start: false, end: false };
        let c = if extended { pattern.chars().collect() } else { to_extended(pattern) };
        let mut i = 0;
        while i < c.len() {
            let one = match c[i] {
                '|' => {
                    branches.push(core::mem::replace(&mut b, Branch { items: Vec::new(), start: false, end: false }));
                    i += 1;
                    continue;
                }
                '^' if b.items.is_empty() => {
                    b.start = true;
                    i += 1;
                    continue;
                }
                '$' if i + 1 == c.len() || c[i + 1] == '|' => {
                    b.end = true;
                    i += 1;
                    continue;
                }
                '(' | ')' => return Err(String::from("( ) groups aren't supported; put \\ in front to find the sign itself")),
                '.' => One::Any,
                '\\' if i + 1 < c.len() => {
                    i += 1;
                    match c[i] {
                        'd' => One::Set(alloc::vec![('0', '9')], false),
                        's' => One::Set(alloc::vec![(' ', ' '), ('\t', '\t')], false),
                        'w' => One::Set(alloc::vec![('a', 'z'), ('A', 'Z'), ('0', '9'), ('_', '_')], false),
                        't' => One::Is('\t'),
                        x => One::Is(x),
                    }
                }
                '[' => {
                    let not = c.get(i + 1) == Some(&'^');
                    let mut j = i + 1 + usize::from(not);
                    let first = j;
                    let mut set = Vec::new();
                    while j < c.len() && (c[j] != ']' || j == first) {
                        if c.get(j + 1) == Some(&'-') && c.get(j + 2).is_some_and(|&e| e != ']') {
                            set.push((c[j], c[j + 2]));
                            j += 3;
                        } else {
                            set.push((c[j], c[j]));
                            j += 1;
                        }
                    }
                    if j >= c.len() {
                        return Err(String::from("[ without ]"));
                    }
                    i = j;
                    One::Set(set, not)
                }
                x => One::Is(x),
            };
            i += 1;
            let (min, many, sign) = match c.get(i) {
                Some('*') => (0, true, true),
                Some('+') => (1, true, true),
                Some('?') => (0, false, true),
                _ => (1, false, false),
            };
            i += usize::from(sign);
            b.items.push(Item { one, min, many });
        }
        branches.push(b);
        Ok(Regex { branches, ignore_case })
    }

    fn one(&self, o: &One, c: char) -> bool {
        match o {
            One::Any => true,
            One::Is(x) => *x == c || self.ignore_case && low(*x) == low(c),
            One::Set(s, not) => {
                let has = |c: char| s.iter().any(|&(a, b)| a <= c && c <= b);
                let up = c.to_uppercase().next().unwrap_or(c);
                (has(c) || self.ignore_case && (has(low(c)) || has(up))) != *not
            }
        }
    }

    /// Where a match that begins at `at` ends: the longest first for each repeat.
    fn from(&self, items: &[Item], t: &[char], at: usize, end: bool) -> Option<usize> {
        let Some((it, rest)) = items.split_first() else { return (!end || at == t.len()).then_some(at) };
        let most = if it.many { usize::MAX } else { 1 };
        let n = t[at..].iter().take(most).take_while(|&&c| self.one(&it.one, c)).count();
        (it.min..=n).rev().find_map(|k| self.from(rest, t, at + k, end))
    }

    /// The first match at or after `from`: start and end.
    pub fn find(&self, t: &[char], from: usize) -> Option<(usize, usize)> {
        (from..=t.len()).find_map(|s| self.branches.iter().filter(|b| !b.start || s == 0).filter_map(|b| self.from(&b.items, t, s, b.end)).max().map(|e| (s, e)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(p: &str, t: &str) -> Option<(usize, usize)> {
        Regex::new(p, false, true, false).unwrap().find(&t.chars().collect::<Vec<_>>(), 0)
    }

    #[test]
    fn basic() {
        let at = |p: &str, t: &str| Regex::new(p, false, false, false).unwrap().find(&t.chars().collect::<Vec<_>>(), 0);
        assert_eq!(at(r"l\+", "hello"), Some((2, 4)));
        assert_eq!(at("a+b", "aab a+b"), Some((4, 7)));
        assert_eq!(at(r"cat\|dog", "a dog"), Some((2, 5)));
        assert_eq!(at("f(x)", "f(x)"), Some((0, 4)));
        assert_eq!(at("[+]", "1+1"), Some((1, 2)));
        assert_eq!(at(r"a\.b", "axb a.b"), Some((4, 7)));
    }

    #[test]
    fn finds() {
        assert_eq!(at("b", "abc"), Some((1, 2)));
        assert_eq!(at("a.c", "xabc"), Some((1, 4)));
        assert_eq!(at("ab*c", "ac abbbc"), Some((0, 2)));
        assert_eq!(at("ab+c", "ac abbbc"), Some((3, 8)));
        assert_eq!(at("colou?r", "my color"), Some((3, 8)));
        assert_eq!(at("^b", "ab"), None);
        assert_eq!(at("b$", "bab"), Some((2, 3)));
        assert_eq!(at("[0-9]+", "a12b"), Some((1, 3)));
        assert_eq!(at("[^a]", "aab"), Some((2, 3)));
        assert_eq!(at("cat|dog", "a dog"), Some((2, 5)));
        assert_eq!(at(r"a\.b", "axb a.b"), Some((4, 7)));
        assert_eq!(at(".*x", "aaxbbxc"), Some((0, 6)));
        assert_eq!(at("", "abc"), Some((0, 0)));
        assert!(Regex::new("[ab", false, true, false).is_err());
        assert!(Regex::new("AB", true, true, false).unwrap().find(&['x', 'a', 'b'], 0).is_some());
        assert!(Regex::new("a.b", false, false, true).unwrap().find(&['a', 'x', 'b'], 0).is_none());
    }
}
