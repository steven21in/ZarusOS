//! What the malware rules' `pe` module asks about a Windows program (stage 3 of the
//! scanner): header fields, imports (and their "imphash"), exports, and who signed it
//! (the Authenticode certificates). Read straight from the file's bytes, following
//! YARA-X's rules for odd files (lib/src/modules/pe/parser.rs, rva2off.rs and
//! utils/authenticode.rs, BSD-3-Clause), so a converted rule matches what YARA-X
//! would match; tools/yarac.py turns the rules' `pe.` checks into ops for yara.rs.
//!
//! Only core + alloc (built on the PC too, where it was checked against YARA-X). Names
//! go into one byte arena per file rather than thousands of small Strings (the kernel
//! heap lesson of 12-14).

use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write;

const MAX_SECTIONS: usize = 96;
const MAX_IMPORTS: usize = 16384;
const MAX_THUNKS: usize = 65536;
const MAX_EXPORTS: usize = 16384;
const MAX_FUNC_NAME: usize = 1024;
const MAX_DLL_NAME: usize = 256;
const MAX_SIGNATURES: usize = 16;

fn u16_at(b: &[u8], o: usize) -> Option<u32> {
    Some(u16::from_le_bytes(b.get(o..o.checked_add(2)?)?.try_into().ok()?) as u32)
}
fn u32_at(b: &[u8], o: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(o..o.checked_add(4)?)?.try_into().ok()?))
}

#[derive(Clone, Copy)]
struct Section {
    va: u32,
    vsize: u32,
    raw_off: u32,
    raw_size: u32,
}

/// A name in `Pe::arena`.
#[derive(Clone, Copy)]
struct Name {
    at: u32,
    len: u32,
}

/// The signing certificate of one Authenticode signature (nested ones count too).
pub struct Signer {
    pub subject: String,
    pub issuer: String,
    pub serial: String,
    pub not_before: i64,
    pub not_after: i64,
}

#[derive(Default)]
pub struct Pe {
    pub is_pe: bool,
    pub machine: Option<i64>,
    pub timestamp: Option<i64>,
    pub characteristics: Option<i64>,
    pub number_of_sections: Option<i64>,
    pub subsystem: Option<i64>,
    pub opt_magic: Option<i64>,
    pub entry_point: Option<i64>,
    pub entry_point_raw: Option<i64>,
    pub number_of_exports: Option<i64>,
    pub number_of_imports: Option<i64>,
    pub number_of_imported_functions: Option<i64>,
    arena: Vec<u8>,
    /// (dll, first function, function count) into `funcs`.
    dlls: Vec<(Name, u32, u32)>,
    funcs: Vec<Name>,
    exports: Vec<Name>,
    pub imphash: Option<[u8; 16]>,
    /// None: no signature table; one entry per signature (None: signer not found).
    pub signers: Vec<Option<Signer>>,
}

struct Hdr<'a> {
    data: &'a [u8],
    sections: Vec<Section>,
    file_align: u32,
    sect_align: u32,
    dirs: &'a [u8],
    is32: bool,
}

impl Hdr<'_> {
    /// YARA-X's rva_to_offset (rva2off.rs).
    fn rva_to_offset(&self, rva: u32) -> Option<u32> {
        if let Some(lowest) = self.sections.iter().map(|s| s.va).min() {
            if rva < lowest {
                return Some(rva);
            }
        }
        let (mut s_rva, mut s_off, mut s_raw) = (0u32, 0u32, 0u32);
        for s in &self.sections {
            let raw = align_size(s.raw_size, self.file_align);
            let size = s.vsize.max(raw);
            let end = s.va.saturating_add(size);
            if s_rva <= s.va && (s.va..end).contains(&rva) {
                s_rva = s.va;
                s_off = align_offset(s.raw_off, self.file_align, self.sect_align);
                s_raw = raw;
            }
        }
        if rva.saturating_sub(s_rva) >= s_raw {
            return None;
        }
        let off = s_off.checked_add(rva - s_rva)?;
        if (off as usize) < self.data.len() { Some(off) } else { None }
    }

    fn at_rva(&self, rva: u32) -> Option<&[u8]> {
        self.data.get(self.rva_to_offset(rva)? as usize..)
    }

    fn dir(&self, i: usize) -> Option<(u32, u32)> {
        Some((u32_at(self.dirs, i * 8)?, u32_at(self.dirs, i * 8 + 4)?))
    }

    /// Bytes up to (not including) a 0, at most `max`.
    fn str_at_rva(&self, rva: u32, max: usize) -> Option<&[u8]> {
        let d = self.at_rva(rva)?;
        let n = d.iter().take(max).position(|&c| c == 0).unwrap_or(d.len().min(max));
        let s = &d[..n];
        core::str::from_utf8(s).ok()?;
        Some(s)
    }
}

fn align_offset(mut off: u32, file_align: u32, sect_align: u32) -> u32 {
    let fa = file_align.min(0x200);
    if let Some(rem) = off.checked_rem(fa) {
        off -= rem;
    }
    if sect_align >= 0x1000 {
        off = off.saturating_sub(off % 0x200);
    }
    off
}

fn align_size(raw: u32, file_align: u32) -> u32 {
    if raw == 0 || file_align == 0 {
        return raw;
    }
    let a = file_align.min(0x10000);
    match raw % a {
        0 => raw,
        rem => raw.saturating_add(a - rem),
    }
}

impl Pe {
    pub fn parse(data: &[u8]) -> Pe {
        let mut pe = Pe::default();
        let _ = pe.fill(data);
        pe
    }

    fn fill(&mut self, data: &[u8]) -> Option<()> {
        // DOS header (64 bytes), 'MZ', e_lfanew.
        if data.len() < 64 || u16_at(data, 0)? != 0x5A4D {
            return None;
        }
        let lfanew = u32_at(data, 0x3C)? as usize;
        let nt = data.get(lfanew..)?;
        if nt.len() < 24 || &nt[..4] != b"PE\0\0" {
            return None;
        }
        self.is_pe = true;
        let nsec = u16_at(nt, 6)?;
        let opt_size = u16_at(nt, 20)? as usize;
        self.machine = Some(u16_at(nt, 4)? as i64);
        self.number_of_sections = Some(nsec as i64);
        self.timestamp = Some(u32_at(nt, 8)? as i64);
        self.characteristics = Some(u16_at(nt, 22)? as i64);
        let opt = &nt[24..];
        let magic = u16_at(opt, 0);
        let is32 = magic != Some(0x20B);
        // The optional header: fields before the data directories (96 or 112 bytes).
        let fixed = if is32 { 96 } else { 112 };
        let (entry, file_align, sect_align, dirs) = if opt.len() >= fixed {
            self.opt_magic = magic.map(|m| m as i64);
            self.subsystem = Some(u16_at(opt, 68)? as i64);
            let nrva = (u32_at(opt, fixed - 4)? as usize).min(16);
            let dirs = opt.get(fixed..).map_or(&[][..], |d| &d[..d.len().min(nrva * 8)]);
            (u32_at(opt, 16)?, u32_at(opt, 36)?, u32_at(opt, 32)?, dirs)
        } else {
            (0, 0, 0, &[][..])
        };
        let mut sections = Vec::new();
        if let Some(tab) = nt.get(24 + opt_size..) {
            for k in 0..(nsec as usize).min(MAX_SECTIONS) {
                let Some(s) = tab.get(k * 40..k * 40 + 40) else { break };
                sections.push(Section { vsize: u32_at(s, 8)?, va: u32_at(s, 12)?, raw_size: u32_at(s, 16)?, raw_off: u32_at(s, 20)? });
            }
        }
        let h = Hdr { data, sections, file_align, sect_align, dirs, is32 };
        if opt.len() >= fixed {
            self.entry_point_raw = Some(entry as i64);
            self.entry_point = h.rva_to_offset(entry).map(|o| o as i64);
        }
        self.number_of_exports = Some(0);
        self.imports(&h);
        self.exports_dir(&h);
        self.signatures(&h);
        Some(())
    }

    fn name(&mut self, s: &[u8]) -> Name {
        let n = Name { at: self.arena.len() as u32, len: s.len() as u32 };
        self.arena.extend_from_slice(s);
        n
    }

    fn get(&self, n: Name) -> &[u8] {
        &self.arena[n.at as usize..(n.at + n.len) as usize]
    }

    fn imports(&mut self, h: &Hdr) {
        let mut nfuncs = 0usize;
        self.number_of_imports = Some(0);
        self.number_of_imported_functions = Some(0);
        self.imphash = Some(Md5::new().finish());
        let Some((rva, _)) = h.dir(1) else { return };
        if rva == 0 {
            return;
        }
        let Some(dir) = h.rva_to_offset(rva).and_then(|o| h.data.get(o as usize..)) else { return };
        let mut remaining = MAX_THUNKS;
        let tsize = if h.is32 { 4 } else { 8 };
        for d in dir.chunks_exact(20).take(MAX_IMPORTS) {
            let (int, name_rva, iat) = (u32_at(d, 0).unwrap_or(0), u32_at(d, 12).unwrap_or(0), u32_at(d, 16).unwrap_or(0));
            if name_rva == 0 || (iat == 0 && int == 0) {
                break;
            }
            let Some(dll) = h.str_at_rva(name_rva, MAX_DLL_NAME) else { continue };
            if dll.iter().any(|&c| c.is_ascii_control() || b"\"*<>?|".contains(&c)) {
                continue;
            }
            let special = if dll.eq_ignore_ascii_case(b"ws2_32.dll") || dll.eq_ignore_ascii_case(b"wsock32.dll") {
                1
            } else if dll.eq_ignore_ascii_case(b"oleaut32.dll") {
                2
            } else {
                0
            };
            let thunks = if int > 0 { h.at_rva(int) } else { None }.or_else(|| h.at_rva(iat));
            let Some(thunks) = thunks else { continue };
            let max = MAX_IMPORTS.min(remaining);
            let first = self.funcs.len() as u32;
            let dll_name = self.name(dll);
            for t in thunks.chunks_exact(tsize).take(max) {
                let v = if h.is32 { u32::from_le_bytes(t.try_into().unwrap()) as u64 } else { u64::from_le_bytes(t.try_into().unwrap()) };
                if v == 0 {
                    break;
                }
                remaining -= 1;
                let by_ord = if h.is32 { v & 0x8000_0000 != 0 } else { v & (1 << 63) != 0 };
                if by_ord {
                    let ord = (v & 0xFFFF) as u16;
                    let table: &[(u16, &str)] = match special {
                        1 => WSOCK32,
                        2 => OLEAUT32,
                        _ => &[],
                    };
                    let n = match table.binary_search_by_key(&ord, |e| e.0) {
                        Ok(k) => self.name(table[k].1.as_bytes()),
                        Err(_) => {
                            let mut s = String::new();
                            let _ = write!(s, "ord{ord}");
                            self.name(s.as_bytes())
                        }
                    };
                    self.funcs.push(n);
                } else if let Ok(rva) = u32::try_from(v) {
                    // hint, then a name of printable characters.
                    let name = h.at_rva(rva).and_then(|d| {
                        let d = d.get(2..)?;
                        let n = d.iter().take(MAX_FUNC_NAME).position(|&c| c == 0).unwrap_or(d.len().min(MAX_FUNC_NAME));
                        let s = &d[..n];
                        (!s.is_empty() && s.iter().all(|c| c.is_ascii_graphic())).then_some(s)
                    });
                    if let Some(s) = name {
                        let n = self.name(s);
                        self.funcs.push(n);
                    }
                }
            }
            let count = self.funcs.len() as u32 - first;
            if count > 0 {
                nfuncs += count as usize;
                self.dlls.push((dll_name, first, count));
            } else {
                self.arena.truncate(dll_name.at as usize);
            }
            if nfuncs >= MAX_IMPORTS || remaining == 0 {
                break;
            }
        }
        self.number_of_imports = Some(self.dlls.len() as i64);
        self.number_of_imported_functions = Some(nfuncs as i64);
        // imphash: md5 of "dll.func,dll.func,..." in lower case, the dll without
        // .dll/.sys/.ocx.
        let mut m = Md5::new();
        let mut first = true;
        for &(dll, f0, n) in &self.dlls {
            let mut d = self.get(dll);
            for ext in [&b".dll"[..], b".sys", b".ocx"] {
                if d.len() >= ext.len() && d[d.len() - ext.len()..].eq_ignore_ascii_case(ext) {
                    d = &d[..d.len() - ext.len()];
                    break;
                }
            }
            for k in f0..f0 + n {
                if !first {
                    m.update(b",");
                }
                first = false;
                m.update_lower(d);
                m.update(b".");
                m.update_lower(self.get(self.funcs[k as usize]));
            }
        }
        self.imphash = Some(m.finish());
    }

    fn exports_dir(&mut self, h: &Hdr) {
        let Some((rva, size)) = h.dir(0) else { return };
        if rva == 0 {
            return;
        }
        let Some(off) = h.rva_to_offset(rva) else { return };
        let end = h.data.len().min((off as usize).saturating_add(size as usize));
        let Some(e) = h.data.get(off as usize..end) else { return };
        if e.len() < 40 {
            return;
        }
        let (nfun, nnames, afun, anames, aords) = (u32_at(e, 20).unwrap(), u32_at(e, 24).unwrap(), u32_at(e, 28).unwrap(), u32_at(e, 32).unwrap(), u32_at(e, 36).unwrap());
        if afun == 0 {
            self.number_of_exports = Some(0);
            return;
        }
        let nexp = (nfun as usize).min(MAX_EXPORTS);
        let nnames = (nnames as usize).min(MAX_EXPORTS);
        let funs = h.at_rva(afun).unwrap_or(&[]);
        let count = nexp.min(funs.len() / 4);
        let names = h.at_rva(anames).unwrap_or(&[]);
        let ords = h.at_rva(aords).unwrap_or(&[]);
        // First name index for each ordinal index.
        let mut by_ord: Vec<(u16, u32)> = Vec::new();
        for k in 0..nnames.min(ords.len() / 2) {
            by_ord.push((u16_at(ords, 2 * k).unwrap() as u16, k as u32));
        }
        by_ord.sort_by_key(|e| e.0); // stable: the first index stays first
        for i in 0..count {
            let Ok(o) = u16::try_from(i) else { continue };
            let Ok(p) = by_ord.binary_search_by_key(&o, |e| e.0) else { continue };
            let mut p = p;
            while p > 0 && by_ord[p - 1].0 == o {
                p -= 1;
            }
            let idx = by_ord[p].1 as usize;
            if let Some(nrva) = u32_at(names, idx * 4) {
                if let Some(s) = h.str_at_rva(nrva, MAX_FUNC_NAME) {
                    let n = self.name(s);
                    self.exports.push(n);
                }
            }
        }
        self.number_of_exports = Some(count as i64);
    }

    /// pe.exports("name"): any exported name, compared case-blind.
    pub fn exports(&self, name: &[u8]) -> bool {
        self.exports.iter().any(|&n| self.get(n).eq_ignore_ascii_case(name))
    }

    /// pe.imports("dll") (func None: how many functions) or pe.imports("dll", "func").
    pub fn imports_count(&self, dll: &[u8], func: Option<&[u8]>) -> i64 {
        let mut c = 0;
        for &(d, f0, n) in &self.dlls {
            if !self.get(d).eq_ignore_ascii_case(dll) {
                continue;
            }
            for k in f0..f0 + n {
                if func.is_none_or(|f| self.get(self.funcs[k as usize]).eq_ignore_ascii_case(f)) {
                    c += 1;
                }
            }
        }
        c
    }

    /// Lists for the PC-side check against YARA-X (not used in the OS).
    #[allow(dead_code)]
    pub fn import_list(&self) -> Vec<(&[u8], &[u8])> {
        let mut v = Vec::new();
        for &(d, f0, n) in &self.dlls {
            for k in f0..f0 + n {
                v.push((self.get(d), self.get(self.funcs[k as usize])));
            }
        }
        v
    }
    #[allow(dead_code)]
    pub fn export_list(&self) -> Vec<&[u8]> {
        self.exports.iter().map(|&n| self.get(n)).collect()
    }

    fn signatures(&mut self, h: &Hdr) {
        let Some((off, size)) = h.dir(4) else { return };
        let end = h.data.len().min((off as usize).saturating_add(size as usize));
        let Some(mut t) = h.data.get(off as usize..end) else { return };
        let mut budget = MAX_SIGNATURES;
        // WIN_CERTIFICATE entries: length, revision, type, then the PKCS#7 data; each
        // padded to 8 bytes.
        while t.len() >= 8 {
            let len = u32_at(t, 0).unwrap() as usize;
            let Some(body_len) = len.checked_sub(8) else { break };
            let Some(body) = t.get(8..8 + body_len) else { break };
            let mut found = Vec::new();
            if content_info(body, 0, &mut budget, &mut found).is_none() {
                break;
            }
            self.signers.extend(found);
            let next = (len + 7) & !7;
            let Some(rest) = t.get(next..) else { break };
            t = rest;
        }
    }
}

// ---------------------------------------------------------------------------- DER

const OID_SIGNED_DATA: &[u8] = &[0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x07, 0x02];
const OID_SPC_INDIRECT: &[u8] = &[0x2B, 0x06, 0x01, 0x04, 0x01, 0x82, 0x37, 0x02, 0x01, 0x04];
const OID_NESTED_SIG: &[u8] = &[0x2B, 0x06, 0x01, 0x04, 0x01, 0x82, 0x37, 0x02, 0x04, 0x01];
const OID_MS_COUNTERSIGN: &[u8] = &[0x2B, 0x06, 0x01, 0x04, 0x01, 0x82, 0x37, 0x03, 0x03, 0x01];
const OID_MESSAGE_DIGEST: &[u8] = &[0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x09, 0x04];
const OID_CONTENT_TYPE: &[u8] = &[0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x09, 0x03];

/// One DER element: (tag, content, whole element, rest).
pub(crate) fn tlv(b: &[u8]) -> Option<(u8, &[u8], &[u8], &[u8])> {
    let tag = *b.first()?;
    if tag & 0x1F == 0x1F {
        return None; // multi-byte tags: not in what we read
    }
    let l0 = *b.get(1)? as usize;
    let (len, hl) = if l0 < 0x80 {
        (l0, 2)
    } else {
        let n = l0 & 0x7F;
        if n == 0 || n > 4 {
            return None; // indefinite or huge
        }
        let mut len = 0usize;
        for k in 0..n {
            len = (len << 8) | *b.get(2 + k)? as usize;
        }
        (len, 2 + n)
    };
    let end = hl.checked_add(len)?;
    Some((tag, b.get(hl..end)?, &b[..end], &b[end..]))
}

/// The elements inside a constructed element.
pub(crate) fn items(mut b: &[u8]) -> impl Iterator<Item = (u8, &[u8], &[u8])> {
    core::iter::from_fn(move || {
        let (t, c, whole, rest) = tlv(b)?;
        b = rest;
        Some((t, c, whole))
    })
}

/// ContentInfo { signedData, [0] SignedData }: the signer of it and of nested ones.
fn content_info(b: &[u8], depth: usize, budget: &mut usize, out: &mut Vec<Option<Signer>>) -> Option<()> {
    if depth > 2 || *budget == 0 {
        return Some(());
    }
    *budget -= 1;
    let (t, ci, _, _) = tlv(b)?;
    if t != 0x30 {
        return None;
    }
    let mut it = items(ci);
    let (t, oid, _) = it.next()?;
    if t != 0x06 || oid != OID_SIGNED_DATA {
        return None;
    }
    let (t, ex, _) = it.next()?;
    if t != 0xA0 {
        return None;
    }
    let (t, sd, _, _) = tlv(ex)?;
    if t != 0x30 {
        return None;
    }
    let mut it = items(sd);
    let (t, ver, _) = it.next()?;
    if t != 0x02 || ver != [1] {
        return None;
    }
    let (t, algs, _) = it.next()?;
    if t != 0x31 || items(algs).count() != 1 {
        return None;
    }
    let (t, encap, _) = it.next()?;
    if t != 0x30 {
        return None;
    }
    let (t, ct, _) = items(encap).next()?;
    if t != 0x06 || ct != OID_SPC_INDIRECT {
        return None;
    }
    let mut certs: Vec<&[u8]> = Vec::new();
    let mut signers = None;
    for (t, c, _) in it {
        match t {
            0xA0 => certs.extend(items(c).filter(|e| e.0 == 0x30).map(|e| e.2)),
            0x31 => signers = Some(c),
            _ => {}
        }
    }
    let mut sis = items(signers?);
    let (t, si, _) = sis.next()?;
    if t != 0x30 || sis.next().is_some() {
        return None;
    }
    // SignerInfo { version, IssuerAndSerial, digestAlg, [0] signed attrs, sigAlg, sig, [1] unsigned }
    let mut it = items(si);
    it.next()?;
    let (t, ias, _) = it.next()?;
    if t != 0x30 {
        return None;
    }
    let mut ii = items(ias);
    let (_, _, issuer) = ii.next()?;
    let (t, serial, _) = ii.next()?;
    if t != 0x02 {
        return None;
    }
    it.next()?; // digest algorithm
    let mut signed_ok = (false, false);
    let mut nested: Vec<&[u8]> = Vec::new();
    for (t, c, _) in it {
        let attrs = || items(c).filter_map(|(t, a, _)| (t == 0x30).then_some(a)).filter_map(|a| {
            let mut ai = items(a);
            let (t, oid, _) = ai.next()?;
            let (_, vals, _) = ai.next()?;
            (t == 0x06).then_some((oid, vals))
        });
        if t == 0xA0 {
            for (oid, _) in attrs() {
                if oid == OID_MESSAGE_DIGEST {
                    signed_ok.0 = true;
                }
                if oid == OID_CONTENT_TYPE {
                    signed_ok.1 = true;
                }
            }
        } else if t == 0xA1 {
            for (oid, vals) in attrs() {
                if oid == OID_NESTED_SIG {
                    nested.extend(items(vals).map(|e| e.2));
                } else if oid == OID_MS_COUNTERSIGN {
                    // A timestamp's SignedData: its certificates join the pool.
                    for (_, v, _) in items(vals) {
                        if let Some(c) = countersign_certs(v) {
                            certs.extend(c);
                        }
                    }
                }
            }
        }
    }
    if !(signed_ok.0 && signed_ok.1) {
        return None;
    }
    // The signer: the certificate with that serial and issuer, else the first with
    // that serial (YARA-X find_signing_cert).
    let parsed: Vec<Cert> = certs.iter().filter_map(|c| Cert::parse(c)).collect();
    let signer = parsed.iter().filter(|c| c.serial == serial).find(|c| c.issuer == issuer).or_else(|| parsed.iter().find(|c| c.serial == serial));
    out.push(signer.map(|c| c.signer()));
    for n in nested {
        let _ = content_info(n, depth + 1, budget, out);
    }
    Some(())
}

/// Certificates in a Microsoft countersignature (a ContentInfo with SignedData).
fn countersign_certs(v: &[u8]) -> Option<Vec<&[u8]>> {
    let mut it = items(v);
    let (_, oid, _) = it.next()?;
    if oid != OID_SIGNED_DATA {
        return None;
    }
    let (_, ex, _) = it.next()?;
    let (_, sd, _, _) = tlv(ex)?;
    for (t, c, _) in items(sd) {
        if t == 0xA0 {
            return Some(items(c).filter(|e| e.0 == 0x30).map(|e| e.2).collect());
        }
    }
    Some(Vec::new())
}

struct Cert<'a> {
    serial: &'a [u8],
    issuer: &'a [u8],
    subject: &'a [u8],
    not_before: i64,
    not_after: i64,
}

impl<'a> Cert<'a> {
    fn parse(c: &'a [u8]) -> Option<Cert<'a>> {
        let (_, body, _, _) = tlv(c)?;
        let (t, tbs, _) = items(body).next()?;
        if t != 0x30 {
            return None;
        }
        let mut it = items(tbs).peekable();
        if it.peek()?.0 == 0xA0 {
            it.next();
        }
        let (t, serial, _) = it.next()?;
        if t != 0x02 {
            return None;
        }
        it.next()?; // signature algorithm
        let (_, _, issuer) = it.next()?;
        let (_, validity, _) = it.next()?;
        let (_, _, subject) = it.next()?;
        let mut v = items(validity);
        let nb = v.next().and_then(|(t, s, _)| time(t, s))?;
        let na = v.next().and_then(|(t, s, _)| time(t, s))?;
        Some(Cert { serial, issuer, subject, not_before: nb, not_after: na })
    }

    fn signer(&self) -> Signer {
        let mut serial = String::new();
        for (k, b) in self.serial.iter().enumerate() {
            if k > 0 {
                serial.push(':');
            }
            let _ = write!(serial, "{b:02x}");
        }
        Signer { subject: format_name(self.subject), issuer: format_name(self.issuer), serial, not_before: self.not_before, not_after: self.not_after }
    }
}

/// UTCTime / GeneralizedTime -> Unix seconds.
pub(crate) fn time(tag: u8, s: &[u8]) -> Option<i64> {
    let d = |i: usize| -> Option<i64> {
        let (a, b) = (*s.get(i)?, *s.get(i + 1)?);
        if !a.is_ascii_digit() || !b.is_ascii_digit() {
            return None;
        }
        Some(((a - b'0') * 10 + (b - b'0')) as i64)
    };
    let (y, o) = match tag {
        0x17 => {
            let yy = d(0)?;
            (if yy >= 50 { 1900 + yy } else { 2000 + yy }, 2)
        }
        0x18 => (d(0)? * 100 + d(2)?, 4),
        _ => return None,
    };
    let (mo, da, h, mi) = (d(o)?, d(o + 2)?, d(o + 4)?, d(o + 6)?);
    let se = d(o + 8).unwrap_or(0);
    if !(1..=12).contains(&mo) || !(1..=31).contains(&da) {
        return None;
    }
    // Days from 1970-01-01 (civil calendar).
    let (y2, m2) = if mo <= 2 { (y - 1, mo + 9) } else { (y, mo - 3) };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let doy = (153 * m2 + 2) / 5 + da - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    Some(days * 86400 + h * 3600 + mi * 60 + se)
}

/// A name as OpenSSL's one-line form, the way YARA prints it: /C=US/O=.../CN=...
fn format_name(name: &[u8]) -> String {
    let mut out = String::new();
    let Some((_, rdns, _, _)) = tlv(name) else { return out };
    for (_, rdn, _) in items(rdns) {
        out.push('/');
        for (_, atv, _) in items(rdn) {
            let mut it = items(atv);
            let (Some((_, oid, _)), Some((vt, val, _))) = (it.next(), it.next()) else { continue };
            out.push_str(&oid_name(oid));
            out.push('=');
            let text = match vt {
                0x13 | 0x16 | 0x14 => Some(val.iter().map(|&c| c as char).collect::<String>()),
                0x0C => core::str::from_utf8(val).ok().map(String::from),
                _ => None,
            };
            match text {
                Some(t) => out.push_str(&t),
                None => {
                    out.push('#');
                    for b in val {
                        let _ = write!(out, "{b:02x}");
                    }
                }
            }
        }
    }
    out
}

fn oid_name(oid: &[u8]) -> String {
    // 2.5.4.x
    if oid.len() == 3 && oid[0] == 0x55 && oid[1] == 0x04 {
        let n = match oid[2] {
            3 => "CN",
            4 => "SN",
            5 => "serialNumber",
            6 => "C",
            7 => "L",
            8 => "ST",
            9 => "street",
            10 => "O",
            11 => "OU",
            12 => "title",
            13 => "description",
            15 => "businessCategory",
            17 => "postalCode",
            42 => "givenName",
            _ => "",
        };
        if !n.is_empty() {
            return String::from(n);
        }
    }
    match oid {
        [0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x09, 0x01] => return String::from("emailAddress"),
        [0x2B, 0x06, 0x01, 0x04, 0x01, 0x82, 0x37, 0x3C, 0x02, 0x01, 0x03] => return String::from("jurisdictionC"),
        [0x2B, 0x06, 0x01, 0x04, 0x01, 0x82, 0x37, 0x3C, 0x02, 0x01, 0x01] => return String::from("jurisdictionL"),
        [0x2B, 0x06, 0x01, 0x04, 0x01, 0x82, 0x37, 0x3C, 0x02, 0x01, 0x02] => return String::from("jurisdictionST"),
        _ => {}
    }
    // Dotted form.
    let mut s = String::new();
    let Some(&first) = oid.first() else { return s };
    let _ = write!(s, "{}.{}", first / 40, first % 40);
    let mut v: u64 = 0;
    for &b in &oid[1..] {
        v = (v << 7) | (b & 0x7F) as u64;
        if b & 0x80 == 0 {
            let _ = write!(s, ".{v}");
            v = 0;
        }
    }
    s
}

// ---------------------------------------------------------------------------- MD5

struct Md5 {
    h: [u32; 4],
    buf: [u8; 64],
    n: usize,
    len: u64,
}

impl Md5 {
    fn new() -> Self {
        Md5 { h: [0x67452301, 0xefcdab89, 0x98badcfe, 0x10325476], buf: [0; 64], n: 0, len: 0 }
    }
    fn update_lower(&mut self, d: &[u8]) {
        for &c in d {
            self.update(&[c.to_ascii_lowercase()]);
        }
    }
    fn update(&mut self, mut d: &[u8]) {
        self.len += d.len() as u64;
        while !d.is_empty() {
            let k = (64 - self.n).min(d.len());
            self.buf[self.n..self.n + k].copy_from_slice(&d[..k]);
            self.n += k;
            d = &d[k..];
            if self.n == 64 {
                let b = self.buf;
                self.block(&b);
                self.n = 0;
            }
        }
    }
    fn finish(mut self) -> [u8; 16] {
        let bits = self.len.wrapping_mul(8);
        self.update(&[0x80]);
        while self.n != 56 {
            self.update(&[0]);
        }
        self.update(&bits.to_le_bytes());
        let mut out = [0u8; 16];
        for (k, w) in self.h.iter().enumerate() {
            out[4 * k..4 * k + 4].copy_from_slice(&w.to_le_bytes());
        }
        out
    }
    fn block(&mut self, b: &[u8; 64]) {
        const S: [u32; 64] = [7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21];
        const K: [u32; 64] = [
            0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613, 0xfd469501, 0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193, 0xa679438e, 0x49b40821,
            0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d, 0x02441453, 0xd8a1e681, 0xe7d3fbc8, 0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed, 0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a,
            0xfffa3942, 0x8771f681, 0x6d9d6122, 0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70, 0x289b7ec6, 0xeaa127fa, 0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665,
            0xf4292244, 0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1, 0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb, 0xeb86d391,
        ];
        let m: [u32; 16] = core::array::from_fn(|i| u32::from_le_bytes(b[4 * i..4 * i + 4].try_into().unwrap()));
        let [mut a, mut bb, mut c, mut d] = self.h;
        for i in 0..64 {
            let (f, g) = match i / 16 {
                0 => ((bb & c) | (!bb & d), i),
                1 => ((d & bb) | (!d & c), (5 * i + 1) % 16),
                2 => (bb ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (bb | !d), (7 * i) % 16),
            };
            let t = d;
            d = c;
            c = bb;
            bb = bb.wrapping_add(a.wrapping_add(f).wrapping_add(K[i]).wrapping_add(m[g]).rotate_left(S[i]));
            a = t;
        }
        for (h, v) in self.h.iter_mut().zip([a, bb, c, d]) {
            *h = h.wrapping_add(v);
        }
    }
}

#[cfg(test)]
pub fn md5(d: &[u8]) -> [u8; 16] {
    let mut m = Md5::new();
    m.update(d);
    m.finish()
}

// Ordinal -> name for the DLLs whose imports by number YARA names (from YARA-X's
// parser.rs, BSD-3-Clause).
pub static OLEAUT32: &[(u16, &str)] = &[
    (2, "SysAllocString"), (3, "SysReAllocString"), (4, "SysAllocStringLen"),
    (5, "SysReAllocStringLen"), (6, "SysFreeString"), (7, "SysStringLen"), (8, "VariantInit"),
    (9, "VariantClear"), (10, "VariantCopy"), (11, "VariantCopyInd"), (12, "VariantChangeType"),
    (13, "VariantTimeToDosDateTime"), (14, "DosDateTimeToVariantTime"), (15, "SafeArrayCreate"),
    (16, "SafeArrayDestroy"), (17, "SafeArrayGetDim"), (18, "SafeArrayGetElemsize"),
    (19, "SafeArrayGetUBound"), (20, "SafeArrayGetLBound"), (21, "SafeArrayLock"),
    (22, "SafeArrayUnlock"), (23, "SafeArrayAccessData"), (24, "SafeArrayUnaccessData"),
    (25, "SafeArrayGetElement"), (26, "SafeArrayPutElement"), (27, "SafeArrayCopy"),
    (28, "DispGetParam"), (29, "DispGetIDsOfNames"), (30, "DispInvoke"), (31, "CreateDispTypeInfo"),
    (32, "CreateStdDispatch"), (33, "RegisterActiveObject"), (34, "RevokeActiveObject"),
    (35, "GetActiveObject"), (36, "SafeArrayAllocDescriptor"), (37, "SafeArrayAllocData"),
    (38, "SafeArrayDestroyDescriptor"), (39, "SafeArrayDestroyData"), (40, "SafeArrayRedim"),
    (41, "SafeArrayAllocDescriptorEx"), (42, "SafeArrayCreateEx"), (43, "SafeArrayCreateVectorEx"),
    (44, "SafeArraySetRecordInfo"), (45, "SafeArrayGetRecordInfo"), (46, "VarParseNumFromStr"),
    (47, "VarNumFromParseNum"), (48, "VarI2FromUI1"), (49, "VarI2FromI4"), (50, "VarI2FromR4"),
    (51, "VarI2FromR8"), (52, "VarI2FromCy"), (53, "VarI2FromDate"), (54, "VarI2FromStr"),
    (55, "VarI2FromDisp"), (56, "VarI2FromBool"), (57, "SafeArraySetIID"), (58, "VarI4FromUI1"),
    (59, "VarI4FromI2"), (60, "VarI4FromR4"), (61, "VarI4FromR8"), (62, "VarI4FromCy"),
    (63, "VarI4FromDate"), (64, "VarI4FromStr"), (65, "VarI4FromDisp"), (66, "VarI4FromBool"),
    (67, "SafeArrayGetIID"), (68, "VarR4FromUI1"), (69, "VarR4FromI2"), (70, "VarR4FromI4"),
    (71, "VarR4FromR8"), (72, "VarR4FromCy"), (73, "VarR4FromDate"), (74, "VarR4FromStr"),
    (75, "VarR4FromDisp"), (76, "VarR4FromBool"), (77, "SafeArrayGetVartype"), (78, "VarR8FromUI1"),
    (79, "VarR8FromI2"), (80, "VarR8FromI4"), (81, "VarR8FromR4"), (82, "VarR8FromCy"),
    (83, "VarR8FromDate"), (84, "VarR8FromStr"), (85, "VarR8FromDisp"), (86, "VarR8FromBool"),
    (87, "VarFormat"), (88, "VarDateFromUI1"), (89, "VarDateFromI2"), (90, "VarDateFromI4"),
    (91, "VarDateFromR4"), (92, "VarDateFromR8"), (93, "VarDateFromCy"), (94, "VarDateFromStr"),
    (95, "VarDateFromDisp"), (96, "VarDateFromBool"), (97, "VarFormatDateTime"),
    (98, "VarCyFromUI1"), (99, "VarCyFromI2"), (100, "VarCyFromI4"), (101, "VarCyFromR4"),
    (102, "VarCyFromR8"), (103, "VarCyFromDate"), (104, "VarCyFromStr"), (105, "VarCyFromDisp"),
    (106, "VarCyFromBool"), (107, "VarFormatNumber"), (108, "VarBstrFromUI1"),
    (109, "VarBstrFromI2"), (110, "VarBstrFromI4"), (111, "VarBstrFromR4"), (112, "VarBstrFromR8"),
    (113, "VarBstrFromCy"), (114, "VarBstrFromDate"), (115, "VarBstrFromDisp"),
    (116, "VarBstrFromBool"), (117, "VarFormatPercent"), (118, "VarBoolFromUI1"),
    (119, "VarBoolFromI2"), (120, "VarBoolFromI4"), (121, "VarBoolFromR4"), (122, "VarBoolFromR8"),
    (123, "VarBoolFromDate"), (124, "VarBoolFromCy"), (125, "VarBoolFromStr"),
    (126, "VarBoolFromDisp"), (127, "VarFormatCurrency"), (128, "VarWeekdayName"),
    (129, "VarMonthName"), (130, "VarUI1FromI2"), (131, "VarUI1FromI4"), (132, "VarUI1FromR4"),
    (133, "VarUI1FromR8"), (134, "VarUI1FromCy"), (135, "VarUI1FromDate"), (136, "VarUI1FromStr"),
    (137, "VarUI1FromDisp"), (138, "VarUI1FromBool"), (139, "VarFormatFromTokens"),
    (140, "VarTokenizeFormatString"), (141, "VarAdd"), (142, "VarAnd"), (143, "VarDiv"),
    (144, "DllCanUnloadNow"), (145, "DllGetClassObject"), (146, "DispCallFunc"),
    (147, "VariantChangeTypeEx"), (148, "SafeArrayPtrOfIndex"), (149, "SysStringByteLen"),
    (150, "SysAllocStringByteLen"), (151, "DllRegisterServer"), (152, "VarEqv"), (153, "VarIdiv"),
    (154, "VarImp"), (155, "VarMod"), (156, "VarMul"), (157, "VarOr"), (158, "VarPow"),
    (159, "VarSub"), (160, "CreateTypeLib"), (161, "LoadTypeLib"), (162, "LoadRegTypeLib"),
    (163, "RegisterTypeLib"), (164, "QueryPathOfRegTypeLib"), (165, "LHashValOfNameSys"),
    (166, "LHashValOfNameSysA"), (167, "VarXor"), (168, "VarAbs"), (169, "VarFix"),
    (170, "OaBuildVersion"), (171, "ClearCustData"), (172, "VarInt"), (173, "VarNeg"),
    (174, "VarNot"), (175, "VarRound"), (176, "VarCmp"), (177, "VarDecAdd"), (178, "VarDecDiv"),
    (179, "VarDecMul"), (180, "CreateTypeLib2"), (181, "VarDecSub"), (182, "VarDecAbs"),
    (183, "LoadTypeLibEx"), (184, "SystemTimeToVariantTime"), (185, "VariantTimeToSystemTime"),
    (186, "UnRegisterTypeLib"), (187, "VarDecFix"), (188, "VarDecInt"), (189, "VarDecNeg"),
    (190, "VarDecFromUI1"), (191, "VarDecFromI2"), (192, "VarDecFromI4"), (193, "VarDecFromR4"),
    (194, "VarDecFromR8"), (195, "VarDecFromDate"), (196, "VarDecFromCy"), (197, "VarDecFromStr"),
    (198, "VarDecFromDisp"), (199, "VarDecFromBool"), (200, "GetErrorInfo"), (201, "SetErrorInfo"),
    (202, "CreateErrorInfo"), (203, "VarDecRound"), (204, "VarDecCmp"), (205, "VarI2FromI1"),
    (206, "VarI2FromUI2"), (207, "VarI2FromUI4"), (208, "VarI2FromDec"), (209, "VarI4FromI1"),
    (210, "VarI4FromUI2"), (211, "VarI4FromUI4"), (212, "VarI4FromDec"), (213, "VarR4FromI1"),
    (214, "VarR4FromUI2"), (215, "VarR4FromUI4"), (216, "VarR4FromDec"), (217, "VarR8FromI1"),
    (218, "VarR8FromUI2"), (219, "VarR8FromUI4"), (220, "VarR8FromDec"), (221, "VarDateFromI1"),
    (222, "VarDateFromUI2"), (223, "VarDateFromUI4"), (224, "VarDateFromDec"), (225, "VarCyFromI1"),
    (226, "VarCyFromUI2"), (227, "VarCyFromUI4"), (228, "VarCyFromDec"), (229, "VarBstrFromI1"),
    (230, "VarBstrFromUI2"), (231, "VarBstrFromUI4"), (232, "VarBstrFromDec"),
    (233, "VarBoolFromI1"), (234, "VarBoolFromUI2"), (235, "VarBoolFromUI4"),
    (236, "VarBoolFromDec"), (237, "VarUI1FromI1"), (238, "VarUI1FromUI2"), (239, "VarUI1FromUI4"),
    (240, "VarUI1FromDec"), (241, "VarDecFromI1"), (242, "VarDecFromUI2"), (243, "VarDecFromUI4"),
    (244, "VarI1FromUI1"), (245, "VarI1FromI2"), (246, "VarI1FromI4"), (247, "VarI1FromR4"),
    (248, "VarI1FromR8"), (249, "VarI1FromDate"), (250, "VarI1FromCy"), (251, "VarI1FromStr"),
    (252, "VarI1FromDisp"), (253, "VarI1FromBool"), (254, "VarI1FromUI2"), (255, "VarI1FromUI4"),
    (256, "VarI1FromDec"), (257, "VarUI2FromUI1"), (258, "VarUI2FromI2"), (259, "VarUI2FromI4"),
    (260, "VarUI2FromR4"), (261, "VarUI2FromR8"), (262, "VarUI2FromDate"), (263, "VarUI2FromCy"),
    (264, "VarUI2FromStr"), (265, "VarUI2FromDisp"), (266, "VarUI2FromBool"), (267, "VarUI2FromI1"),
    (268, "VarUI2FromUI4"), (269, "VarUI2FromDec"), (270, "VarUI4FromUI1"), (271, "VarUI4FromI2"),
    (272, "VarUI4FromI4"), (273, "VarUI4FromR4"), (274, "VarUI4FromR8"), (275, "VarUI4FromDate"),
    (276, "VarUI4FromCy"), (277, "VarUI4FromStr"), (278, "VarUI4FromDisp"), (279, "VarUI4FromBool"),
    (280, "VarUI4FromI1"), (281, "VarUI4FromUI2"), (282, "VarUI4FromDec"), (283, "BSTR_UserSize"),
    (284, "BSTR_UserMarshal"), (285, "BSTR_UserUnmarshal"), (286, "BSTR_UserFree"),
    (287, "VARIANT_UserSize"), (288, "VARIANT_UserMarshal"), (289, "VARIANT_UserUnmarshal"),
    (290, "VARIANT_UserFree"), (291, "LPSAFEARRAY_UserSize"), (292, "LPSAFEARRAY_UserMarshal"),
    (293, "LPSAFEARRAY_UserUnmarshal"), (294, "LPSAFEARRAY_UserFree"), (295, "LPSAFEARRAY_Size"),
    (296, "LPSAFEARRAY_Marshal"), (297, "LPSAFEARRAY_Unmarshal"), (298, "VarDecCmpR8"),
    (299, "VarCyAdd"), (300, "DllUnregisterServer"), (301, "OACreateTypeLib2"), (303, "VarCyMul"),
    (304, "VarCyMulI4"), (305, "VarCySub"), (306, "VarCyAbs"), (307, "VarCyFix"), (308, "VarCyInt"),
    (309, "VarCyNeg"), (310, "VarCyRound"), (311, "VarCyCmp"), (312, "VarCyCmpR8"),
    (313, "VarBstrCat"), (314, "VarBstrCmp"), (315, "VarR8Pow"), (316, "VarR4CmpR8"),
    (317, "VarR8Round"), (318, "VarCat"), (319, "VarDateFromUdateEx"),
    (322, "GetRecordInfoFromGuids"), (323, "GetRecordInfoFromTypeInfo"),
    (325, "SetVarConversionLocaleSetting"), (326, "GetVarConversionLocaleSetting"),
    (327, "SetOaNoCache"), (329, "VarCyMulI8"), (330, "VarDateFromUdate"),
    (331, "VarUdateFromDate"), (332, "GetAltMonthNames"), (333, "VarI8FromUI1"),
    (334, "VarI8FromI2"), (335, "VarI8FromR4"), (336, "VarI8FromR8"), (337, "VarI8FromCy"),
    (338, "VarI8FromDate"), (339, "VarI8FromStr"), (340, "VarI8FromDisp"), (341, "VarI8FromBool"),
    (342, "VarI8FromI1"), (343, "VarI8FromUI2"), (344, "VarI8FromUI4"), (345, "VarI8FromDec"),
    (346, "VarI2FromI8"), (347, "VarI2FromUI8"), (348, "VarI4FromI8"), (349, "VarI4FromUI8"),
    (360, "VarR4FromI8"), (361, "VarR4FromUI8"), (362, "VarR8FromI8"), (363, "VarR8FromUI8"),
    (364, "VarDateFromI8"), (365, "VarDateFromUI8"), (366, "VarCyFromI8"), (367, "VarCyFromUI8"),
    (368, "VarBstrFromI8"), (369, "VarBstrFromUI8"), (370, "VarBoolFromI8"),
    (371, "VarBoolFromUI8"), (372, "VarUI1FromI8"), (373, "VarUI1FromUI8"), (374, "VarDecFromI8"),
    (375, "VarDecFromUI8"), (376, "VarI1FromI8"), (377, "VarI1FromUI8"), (378, "VarUI2FromI8"),
    (379, "VarUI2FromUI8"), (401, "OleLoadPictureEx"), (402, "OleLoadPictureFileEx"),
    (411, "SafeArrayCreateVector"), (412, "SafeArrayCopyData"), (413, "VectorFromBstr"),
    (414, "BstrFromVector"), (415, "OleIconToCursor"), (416, "OleCreatePropertyFrameIndirect"),
    (417, "OleCreatePropertyFrame"), (418, "OleLoadPicture"), (419, "OleCreatePictureIndirect"),
    (420, "OleCreateFontIndirect"), (421, "OleTranslateColor"), (422, "OleLoadPictureFile"),
    (423, "OleSavePictureFile"), (424, "OleLoadPicturePath"), (425, "VarUI4FromI8"),
    (426, "VarUI4FromUI8"), (427, "VarI8FromUI8"), (428, "VarUI8FromI8"), (429, "VarUI8FromUI1"),
    (430, "VarUI8FromI2"), (431, "VarUI8FromR4"), (432, "VarUI8FromR8"), (433, "VarUI8FromCy"),
    (434, "VarUI8FromDate"), (435, "VarUI8FromStr"), (436, "VarUI8FromDisp"),
    (437, "VarUI8FromBool"), (438, "VarUI8FromI1"), (439, "VarUI8FromUI2"), (440, "VarUI8FromUI4"),
    (441, "VarUI8FromDec"), (442, "RegisterTypeLibForUser"), (443, "UnRegisterTypeLibForUser"),
];
pub static WSOCK32: &[(u16, &str)] = &[
    (1, "accept"), (2, "bind"), (3, "closesocket"), (4, "connect"), (5, "getpeername"),
    (6, "getsockname"), (7, "getsockopt"), (8, "htonl"), (9, "htons"), (10, "ioctlsocket"),
    (11, "inet_addr"), (12, "inet_ntoa"), (13, "listen"), (14, "ntohl"), (15, "ntohs"),
    (16, "recv"), (17, "recvfrom"), (18, "select"), (19, "send"), (20, "sendto"),
    (21, "setsockopt"), (22, "shutdown"), (23, "socket"), (24, "GetAddrInfoW"),
    (25, "GetNameInfoW"), (26, "WSApSetPostRoutine"), (27, "FreeAddrInfoW"),
    (28, "WPUCompleteOverlappedRequest"), (29, "WSAAccept"), (30, "WSAAddressToStringA"),
    (31, "WSAAddressToStringW"), (32, "WSACloseEvent"), (33, "WSAConnect"), (34, "WSACreateEvent"),
    (35, "WSADuplicateSocketA"), (36, "WSADuplicateSocketW"), (37, "WSAEnumNameSpaceProvidersA"),
    (38, "WSAEnumNameSpaceProvidersW"), (39, "WSAEnumNetworkEvents"), (40, "WSAEnumProtocolsA"),
    (41, "WSAEnumProtocolsW"), (42, "WSAEventSelect"), (43, "WSAGetOverlappedResult"),
    (44, "WSAGetQOSByName"), (45, "WSAGetServiceClassInfoA"), (46, "WSAGetServiceClassInfoW"),
    (47, "WSAGetServiceClassNameByClassIdA"), (48, "WSAGetServiceClassNameByClassIdW"),
    (49, "WSAHtonl"), (50, "WSAHtons"), (51, "gethostbyaddr"), (52, "gethostbyname"),
    (53, "getprotobyname"), (54, "getprotobynumber"), (55, "getservbyname"), (56, "getservbyport"),
    (57, "gethostname"), (58, "WSAInstallServiceClassA"), (59, "WSAInstallServiceClassW"),
    (60, "WSAIoctl"), (61, "WSAJoinLeaf"), (62, "WSALookupServiceBeginA"),
    (63, "WSALookupServiceBeginW"), (64, "WSALookupServiceEnd"), (65, "WSALookupServiceNextA"),
    (66, "WSALookupServiceNextW"), (67, "WSANSPIoctl"), (68, "WSANtohl"), (69, "WSANtohs"),
    (70, "WSAProviderConfigChange"), (71, "WSARecv"), (72, "WSARecvDisconnect"),
    (73, "WSARecvFrom"), (74, "WSARemoveServiceClass"), (75, "WSAResetEvent"), (76, "WSASend"),
    (77, "WSASendDisconnect"), (78, "WSASendTo"), (79, "WSASetEvent"), (80, "WSASetServiceA"),
    (81, "WSASetServiceW"), (82, "WSASocketA"), (83, "WSASocketW"), (84, "WSAStringToAddressA"),
    (85, "WSAStringToAddressW"), (86, "WSAWaitForMultipleEvents"), (87, "WSCDeinstallProvider"),
    (88, "WSCEnableNSProvider"), (89, "WSCEnumProtocols"), (90, "WSCGetProviderPath"),
    (91, "WSCInstallNameSpace"), (92, "WSCInstallProvider"), (93, "WSCUnInstallNameSpace"),
    (94, "WSCUpdateProvider"), (95, "WSCWriteNameSpaceOrder"), (96, "WSCWriteProviderOrder"),
    (97, "freeaddrinfo"), (98, "getaddrinfo"), (99, "getnameinfo"), (101, "WSAAsyncSelect"),
    (102, "WSAAsyncGetHostByAddr"), (103, "WSAAsyncGetHostByName"),
    (104, "WSAAsyncGetProtoByNumber"), (105, "WSAAsyncGetProtoByName"),
    (106, "WSAAsyncGetServByPort"), (107, "WSAAsyncGetServByName"), (108, "WSACancelAsyncRequest"),
    (109, "WSASetBlockingHook"), (110, "WSAUnhookBlockingHook"), (111, "WSAGetLastError"),
    (112, "WSASetLastError"), (113, "WSACancelBlockingCall"), (114, "WSAIsBlocking"),
    (115, "WSAStartup"), (116, "WSACleanup"), (151, "__WSAFDIsSet"), (500, "WEP"),
];
