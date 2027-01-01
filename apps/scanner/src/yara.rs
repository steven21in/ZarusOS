//! The malware scanner's pattern rules (stage 2; the owner chose a built-in engine,
//! 2026-12-23): YARA rules from open-licensed sets, made ready on the PC by
//! tools/yarac.py into \ZARUS\RULES.BIN and run here on every program and installer.
//!
//! The PC did the heavy part: each pattern has a short fixed "atom", and the atoms of
//! all rules are in one Aho-Corasick automaton (plus one for case-blind patterns), stored
//! ready to walk. Here: walk it over the file, check each candidate against its full
//! pattern (wildcards, jumps, alternatives), then run each rule's condition, a small
//! stack program. Everything is read in place from the file; a scan allocates only its
//! hit table (no huge numbers of small allocations: the kernel heap lesson of 12-14).
//!
//! Only core + alloc, so the same file also builds on the PC, where its results were
//! checked against real YARA-X on the same rules.

use alloc::collections::BTreeMap;
use alloc::vec;
use alloc::vec::Vec;

/// Offsets kept per pattern (for @a[i], !a[i], `at`, `in`); the count goes on.
const KEEP: usize = 16;
/// Work allowed for checking one candidate (nested jumps can explode otherwise).
const BUDGET: u32 = 200_000;

fn u16_at(b: &[u8], o: usize) -> usize {
    b.get(o..o + 2).map_or(0, |x| u16::from_le_bytes([x[0], x[1]]) as usize)
}
fn u32_at(b: &[u8], o: usize) -> usize {
    b.get(o..o + 4).map_or(0, |x| u32::from_le_bytes([x[0], x[1], x[2], x[3]]) as usize)
}

/// The rule file, borrowed in place.
pub struct Rules<'a> {
    pub count: usize,
    strings: usize,
    rule_tab: &'a [u8],
    str_tab: &'a [u8],
    var_tab: &'a [u8],
    code: &'a [u8],
    tokens: &'a [u8],
    names: &'a [u8],
    exact: Auto<'a>,
    nocase: Auto<'a>,
}

/// An Aho-Corasick automaton as tools/yarac.py packs it.
struct Auto<'a> {
    /// Full rows for the root and the depth-1 states (0..=d1).
    dense: &'a [u8],
    d1: usize,
    states: &'a [u8],
    keys: &'a [u8],
    targets: &'a [u8],
    outs: &'a [u8],
}

impl<'a> Auto<'a> {
    fn parse(b: &'a [u8]) -> Option<Self> {
        let (n, tc, oc, kl, d1) = (u32_at(b, 0), u32_at(b, 4), u32_at(b, 8), u32_at(b, 12), u32_at(b, 16));
        let mut o: usize = 24;
        let mut take = |len: usize| -> Option<&'a [u8]> {
            let s = b.get(o..o.checked_add(len)?)?;
            o += len;
            Some(s)
        };
        Some(Auto { dense: take((d1 + 1) * 1024)?, d1, states: take(n * 16)?, keys: take(kl)?, targets: take(tc * 4)?, outs: take(oc * 4)? })
    }

    #[inline]
    fn next(&self, mut s: usize, c: u8) -> usize {
        loop {
            if s <= self.d1 {
                return u32_at(self.dense, s * 1024 + c as usize * 4);
            }
            let r = s * 16;
            let (toff, tn) = (u32_at(self.states, r), u16_at(self.states, r + 12));
            if let Some(keys) = self.keys.get(toff..toff + tn) {
                if let Ok(k) = keys.binary_search(&c) {
                    return u32_at(self.targets, (toff + k) * 4);
                }
            }
            s = u32_at(self.states, r + 4);
        }
    }

    fn outputs(&self, s: usize) -> impl Iterator<Item = usize> + '_ {
        let r = s * 16;
        let (ooff, on) = (u32_at(self.states, r + 8), u16_at(self.states, r + 14));
        (ooff..ooff + on).map(move |k| u32_at(self.outs, k * 4))
    }
}

impl<'a> Rules<'a> {
    /// Read RULES.BIN ("# LZYR1" text header, then the tables). None: not a rule file.
    pub fn parse(b: &'a [u8]) -> Option<(Self, &'a str)> {
        if !b.starts_with(b"# LZYR1\n") {
            return None;
        }
        let end = b.windows(5).position(|w| w == b"#END\n")? + 5;
        let head = core::str::from_utf8(&b[..end]).ok()?;
        let body = b.get(end.next_multiple_of(8)..)?;
        let (count, strings, _vars, parts) = (u32_at(body, 0), u32_at(body, 4), u32_at(body, 8), u32_at(body, 12));
        if parts != 8 {
            return None;
        }
        let mut p: [&[u8]; 8] = [&[]; 8];
        let mut o = 16 + 4 * parts;
        for (k, slot) in p.iter_mut().enumerate() {
            let len = u32_at(body, 16 + 4 * k);
            *slot = body.get(o..o.checked_add(len)?)?;
            o += len.next_multiple_of(8);
        }
        let r = Rules {
            count,
            strings,
            rule_tab: p[0],
            str_tab: p[1],
            var_tab: p[2],
            code: p[3],
            tokens: p[4],
            names: p[5],
            exact: Auto::parse(p[6])?,
            nocase: Auto::parse(p[7])?,
        };
        (r.rule_tab.len() >= count * 16 && r.str_tab.len() >= strings * 4).then_some((r, head))
    }

    /// "name|source|author" of rule `k`.
    pub fn label(&self, k: usize) -> &'a str {
        let r = k * 16;
        let (off, len) = (u32_at(self.rule_tab, r + 8), u16_at(self.rule_tab, r + 12));
        self.names.get(off..off + len).and_then(|n| core::str::from_utf8(n).ok()).unwrap_or("?")
    }

    /// Every (non-private) rule that matches `data`, by number.
    pub fn scan(&self, data: &[u8]) -> Vec<usize> {
        let mut hits = Hits { count: vec![0u32; self.strings], at: BTreeMap::new() };
        for (auto, nocase) in [(&self.exact, false), (&self.nocase, true)] {
            let mut s = 0;
            for (i, &b) in data.iter().enumerate() {
                s = auto.next(s, if nocase { b.to_ascii_lowercase() } else { b });
                if s <= auto.d1 {
                    continue; // atoms are 2+ bytes: nothing ends at depth 0 or 1
                }
                for v in auto.outputs(s) {
                    self.candidate(v, i + 1, data, &mut hits);
                }
            }
        }
        let pe = crate::yarape::Pe::parse(data);
        let mut result = vec![false; self.count];
        let mut found = Vec::new();
        for k in 0..self.count {
            let r = k * 16;
            let (off, len, flags) = (u32_at(self.rule_tab, r), u32_at(self.rule_tab, r + 4), u16_at(self.rule_tab, r + 14));
            let Some(code) = self.code.get(off..off + len) else { continue };
            result[k] = run(code, data, &hits, &result, &pe);
            if result[k] && flags & 1 == 0 {
                found.push(k);
            }
        }
        found
    }

    /// Atom of pattern variant `v` ended at `end`: does the whole pattern match there?
    fn candidate(&self, v: usize, end: usize, data: &[u8], hits: &mut Hits) {
        let r = v * 16;
        let (sid, toff, tlen, aoff, flags) = (u32_at(self.var_tab, r), u32_at(self.var_tab, r + 4), u16_at(self.var_tab, r + 8), u16_at(self.var_tab, r + 10), u32_at(self.var_tab, r + 12));
        let alen = (flags >> 8) & 0xFF;
        let Some(start) = end.checked_sub(alen + aoff) else { return };
        let Some(toks) = self.tokens.get(toff..toff + tlen) else { return };
        let mut budget = BUDGET;
        let nocase = flags & 1 != 0;
        let Some(stop) = verify(toks, data, start, nocase, None, &mut budget) else { return };
        if flags & 2 != 0 {
            // fullword: no letter or digit right before or after (a wide one: its 2 bytes).
            let wide = flags & 4 != 0;
            let step = if wide { 2 } else { 1 };
            let word = |p: usize| data.get(p).is_some_and(|c| c.is_ascii_alphanumeric()) && (!wide || data.get(p + 1) == Some(&0));
            if (start >= step && word(start - step)) || word(stop) {
                return;
            }
        }
        hits.add(sid, start as u32, (stop - start) as u32);
    }
}

/// What follows the tokens being checked (the rest after an alternative).
struct Cont<'c> {
    t: &'c [u8],
    next: Option<&'c Cont<'c>>,
}

/// Do pattern tokens `t` (then `cont`) match at `pos`? Some(end).
fn verify(t: &[u8], data: &[u8], mut pos: usize, nocase: bool, cont: Option<&Cont>, budget: &mut u32) -> Option<usize> {
    let mut i = 0;
    loop {
        *budget = budget.checked_sub(1)?;
        if i >= t.len() {
            return match cont {
                None => Some(pos),
                Some(c) => verify(c.t, data, pos, nocase, c.next, budget),
            };
        }
        match t[i] {
            1 => {
                let (want, got) = (t[i + 1], *data.get(pos)?);
                if want != got && !(nocase && want.eq_ignore_ascii_case(&got)) {
                    return None;
                }
                pos += 1;
                i += 2;
            }
            2 | 3 => {
                let (v, m, got) = (t[i + 1], t[i + 2], *data.get(pos)?);
                if (got & m == v & m) != (t[i] == 2) {
                    return None;
                }
                pos += 1;
                i += 3;
            }
            4 => {
                let (lo, hi) = (u32_at(t, i + 1), u32_at(t, i + 5));
                let rest = &t[i + 9..];
                let last = hi.min(data.len().saturating_sub(pos));
                for k in lo..=last {
                    if let Some(e) = verify(rest, data, pos + k, nocase, cont, budget) {
                        return Some(e);
                    }
                    if *budget == 0 {
                        return None;
                    }
                }
                return None;
            }
            5 => {
                // Alternatives, then the rest of this sequence.
                let n = t[i + 1] as usize;
                let mut o = i + 2;
                let mut branches = [(0usize, 0usize); 32];
                for b in branches.iter_mut().take(n.min(32)) {
                    let len = u16_at(t, o);
                    *b = (o + 2, len);
                    o += 2 + len;
                }
                let after = Cont { t: &t[o..], next: cont };
                for &(bo, bl) in branches.iter().take(n.min(32)) {
                    if let Some(e) = verify(&t[bo..bo + bl], data, pos, nocase, Some(&after), budget) {
                        return Some(e);
                    }
                }
                return None;
            }
            _ => return None,
        }
    }
}

/// Matches found during one scan.
struct Hits {
    count: Vec<u32>,
    /// The first KEEP (offset, length) of patterns that matched, sorted by offset.
    at: BTreeMap<u32, Vec<(u32, u32)>>,
}

impl Hits {
    fn add(&mut self, sid: usize, off: u32, len: u32) {
        let v = self.at.entry(sid as u32).or_default();
        match v.binary_search_by_key(&off, |e| e.0) {
            Ok(_) => return, // the same place through another variant
            Err(k) if k < KEEP => {
                v.insert(k, (off, len));
                v.truncate(KEEP);
            }
            Err(_) => {}
        }
        if let Some(c) = self.count.get_mut(sid) {
            *c = c.saturating_add(1);
        }
    }
    fn count(&self, sid: usize) -> i64 {
        self.count.get(sid).copied().unwrap_or(0) as i64
    }
    fn nth(&self, sid: usize, i: i64) -> Option<(u32, u32)> {
        let v = self.at.get(&(sid as u32))?;
        v.get(usize::try_from(i - 1).ok()?).copied()
    }
}

/// Run a rule's condition. Values are 64-bit numbers or undefined (None), as in YARA.
fn run(code: &[u8], data: &[u8], hits: &Hits, rules: &[bool], pe: &crate::yarape::Pe) -> bool {
    let mut st: [Option<i64>; 64] = [None; 64];
    let mut sp = 0usize;
    let mut pc = 0usize;
    macro_rules! pop {
        () => {{
            if sp == 0 {
                return false;
            }
            sp -= 1;
            st[sp]
        }};
    }
    macro_rules! push {
        ($v:expr) => {{
            if sp == st.len() {
                return false;
            }
            st[sp] = $v;
            sp += 1;
        }};
    }
    let b = |v: bool| Some(v as i64);
    while pc < code.len() {
        let op = code[pc];
        pc += 1;
        match op {
            0 => {
                let v = code.get(pc..pc + 8).map_or(0, |x| i64::from_le_bytes(x.try_into().unwrap()));
                pc += 8;
                push!(Some(v));
            }
            1 => push!(Some(data.len() as i64)),
            2..=7 => {
                let s = u32_at(code, pc);
                pc += 4;
                let v = match op {
                    2 => b(hits.count(s) > 0),
                    3 => Some(hits.count(s)),
                    4 => pop!().and_then(|i| hits.nth(s, i)).map(|(o, _)| o as i64),
                    5 => pop!().and_then(|i| hits.nth(s, i)).map(|(_, l)| l as i64),
                    6 => pop!().map(|at| hits.at.get(&(s as u32)).is_some_and(|v| v.iter().any(|e| e.0 as i64 == at)) as i64),
                    _ => {
                        let (hi, lo) = (pop!(), pop!());
                        match (lo, hi) {
                            (Some(lo), Some(hi)) => b(hits.at.get(&(s as u32)).is_some_and(|v| v.iter().any(|e| (lo..=hi).contains(&(e.0 as i64))))),
                            _ => None,
                        }
                    }
                };
                push!(v);
            }
            8 => {
                let (kind, n) = (code.get(pc).copied().unwrap_or(0), u16_at(code, pc + 1));
                pc += 3;
                let mut matched = 0i64;
                for k in 0..n {
                    if hits.count(u32_at(code, pc + 4 * k)) > 0 {
                        matched += 1;
                    }
                }
                pc += 4 * n;
                let total = n as i64;
                let v = match kind {
                    0 => b(matched > 0),
                    1 => b(matched == total),
                    2 => pop!().map(|want| (matched >= want) as i64),
                    3 => pop!().map(|pct| (matched * 100 >= pct * total) as i64),
                    _ => b(matched == 0),
                };
                push!(v);
            }
            9 => {
                let r = u32_at(code, pc);
                pc += 4;
                push!(b(rules.get(r).copied().unwrap_or(false)));
            }
            10 => {
                let (size, be, signed) = (code.get(pc).copied().unwrap_or(1) as usize, code.get(pc + 1) == Some(&1), code.get(pc + 2) == Some(&1));
                pc += 3;
                let v = pop!().and_then(|o| usize::try_from(o).ok()).and_then(|o| data.get(o..o.checked_add(size)?)).map(|x| {
                    let mut buf = [0u8; 8];
                    for (k, &c) in x.iter().enumerate() {
                        buf[if be { size - 1 - k } else { k }] = c;
                    }
                    let u = u64::from_le_bytes(buf);
                    if signed {
                        let sh = 64 - 8 * size as u32;
                        ((u << sh) as i64) >> sh
                    } else {
                        u as i64
                    }
                });
                push!(v);
            }
            38 => {
                let a = pop!();
                push!(a.map(|a| (a == 0) as i64));
            }
            50 => {
                let f = code.get(pc).copied().unwrap_or(0xFF);
                pc += 1;
                push!(pe_int(pe, f));
            }
            51 => {
                let (kind, n) = (code.get(pc).copied().unwrap_or(0xFF), u16_at(code, pc + 1));
                pc += 3;
                let arg = code.get(pc..pc + n).unwrap_or(&[]);
                pc += n;
                let v = if !pe.is_pe {
                    // Not a program: no imphash; exports false, imports 0 (as YARA-X).
                    match kind {
                        0 => None,
                        _ => Some(0),
                    }
                } else {
                    match kind {
                        0 => pe.imphash.map(|h| (h[..] == *arg) as i64),
                        1 => b(pe.exports(arg)),
                        2 => Some(pe.imports_count(arg, None)),
                        3 => {
                            let (dll, func) = arg.split_at(arg.iter().position(|&c| c == 0).unwrap_or(arg.len()));
                            b(pe.imports_count(dll, Some(func.get(1..).unwrap_or(&[]))) > 0)
                        }
                        _ => None,
                    }
                };
                push!(v);
            }
            52 => {
                let n = u16_at(code, pc);
                pc += 2;
                let body = code.get(pc..pc + n).unwrap_or(&[]);
                pc += n;
                let hit = pe.signers.iter().flatten().any(|s| sig_body(body, s));
                push!(b(hit));
            }
            39 => {
                let a = pop!();
                push!(a.map(|a| !a));
            }
            40 => {
                let a = pop!();
                push!(a.map(|a| a.wrapping_neg()));
            }
            20..=37 => {
                let (y, x) = (pop!(), pop!());
                let v = match op {
                    36 => b(x.unwrap_or(0) != 0 && y.unwrap_or(0) != 0),
                    37 => b(x.unwrap_or(0) != 0 || y.unwrap_or(0) != 0),
                    _ => match (x, y) {
                        (Some(x), Some(y)) => match op {
                            20 => Some(x.wrapping_add(y)),
                            21 => Some(x.wrapping_sub(y)),
                            22 => Some(x.wrapping_mul(y)),
                            23 => x.checked_div(y),
                            24 => x.checked_rem(y),
                            25 => Some(x & y),
                            26 => Some(x | y),
                            27 => Some(x ^ y),
                            28 => Some(if (0..64).contains(&y) { x << y } else { 0 }),
                            29 => Some(if (0..64).contains(&y) { ((x as u64) >> y) as i64 } else { 0 }),
                            30 => b(x == y),
                            31 => b(x != y),
                            32 => b(x < y),
                            33 => b(x <= y),
                            34 => b(x > y),
                            _ => b(x >= y),
                        },
                        _ => None,
                    },
                };
                push!(v);
            }
            _ => return false,
        }
    }
    sp == 1 && st[0].is_some_and(|v| v != 0)
}

/// A `pe.` number (PEINT field ids as tools/yarac.py numbers them).
fn pe_int(pe: &crate::yarape::Pe, f: u8) -> Option<i64> {
    if f == 0 {
        return Some(pe.is_pe as i64);
    }
    if !pe.is_pe {
        return None;
    }
    match f {
        1 => pe.machine,
        2 => pe.timestamp,
        3 => pe.characteristics,
        4 => pe.number_of_sections,
        5 => pe.subsystem,
        6 => pe.entry_point,
        7 => pe.entry_point_raw,
        8 => pe.number_of_exports,
        9 => pe.number_of_imports,
        10 => pe.number_of_imported_functions,
        11 => Some(pe.signers.len() as i64),
        12 => pe.characteristics.map(|c| (c & 0x2000 != 0) as i64),
        13 => pe.opt_magic.map(|m| (m == 0x10B) as i64),
        14 => pe.opt_magic.map(|m| (m == 0x20B) as i64),
        _ => None,
    }
}

/// Run a SIGANY body (postfix: checks, 0xF0 and, 0xF1 or, 0xF2 not) for one signer.
fn sig_body(mut p: &[u8], s: &crate::yarape::Signer) -> bool {
    let mut st = [false; 32];
    let mut sp = 0usize;
    while let Some(&f) = p.first() {
        let v = match f {
            0xF0 | 0xF1 => {
                if sp < 2 {
                    return false;
                }
                sp -= 2;
                if f == 0xF0 { st[sp] && st[sp + 1] } else { st[sp] || st[sp + 1] }
            }
            0xF2 => {
                if sp < 1 {
                    return false;
                }
                sp -= 1;
                !st[sp]
            }
            _ => {
                let len = if f >= 3 { 10 } else { 4 + u16_at(p, 2) };
                let Some(one) = p.get(..len) else { return false };
                sig_preds(one, 1, s)
            }
        };
        p = &p[if f >= 0xF0 { 1 } else if f >= 3 { 10 } else { 4 + u16_at(p, 2) }..];
        if sp == st.len() {
            return false;
        }
        st[sp] = v;
        sp += 1;
    }
    sp == 1 && st[0]
}

fn sig_preds(mut p: &[u8], n: usize, s: &crate::yarape::Signer) -> bool {
    for _ in 0..n {
        let (Some(&f), Some(&op)) = (p.first(), p.get(1)) else { return false };
        if f >= 3 {
            let Some(c) = p.get(2..10).map(|x| i64::from_le_bytes(x.try_into().unwrap())) else { return false };
            p = &p[10..];
            let v = if f == 3 { s.not_before } else { s.not_after };
            let ok = match op {
                10 => v == c,
                11 => v != c,
                12 => v < c,
                13 => v <= c,
                14 => v > c,
                15 => v >= c,
                _ => false,
            };
            if !ok {
                return false;
            }
        } else {
            let len = u16_at(p, 2);
            let Some(c) = p.get(4..4 + len) else { return false };
            p = &p[4 + len..];
            let v = match f {
                0 => s.subject.as_bytes(),
                1 => s.issuer.as_bytes(),
                _ => s.serial.as_bytes(),
            };
            let lc = |x: &[u8]| x.iter().map(|c| c.to_ascii_lowercase()).collect::<Vec<u8>>();
            let has = |h: &[u8], n: &[u8]| n.is_empty() || h.windows(n.len()).any(|w| w == n);
            let ok = match op {
                0 => v == c,
                1 => v != c,
                2 => has(v, c),
                3 => has(&lc(v), &lc(c)),
                4 => v.starts_with(c),
                5 => v.ends_with(c),
                6 => v.eq_ignore_ascii_case(c),
                7 => lc(v).starts_with(&lc(c)),
                8 => lc(v).ends_with(&lc(c)),
                _ => false,
            };
            if !ok {
                return false;
            }
        }
    }
    true
}
