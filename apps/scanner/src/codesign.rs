//! Real publisher checks for Windows programs (Authenticode), as Windows makes them
//! before its "Verified publisher" prompt:
//!
//! 1. the file's own hash (everything but the checksum, the pointer to the signature
//!    and the signature itself) must be the one that was signed: nothing changed since;
//! 2. the signature must have been made with the signing certificate's key (RSA);
//! 3. that certificate must lead, through the certificates that came with the file, to
//!    a root this owner's Windows PC trusts for code signing (\ZARUS\CODEROOT.BIN,
//!    copied from Windows' own certificate store by `zarus.py roots`; never in git);
//! 4. every certificate on the way must have been valid when the file was signed: at
//!    the time a trusted timestamp vouches for, or else now. None may be one Windows
//!    lists as untrusted (its Disallowed store).
//!
//! The publisher's name then comes from the certificate (its common name), not from
//! what the file says about itself. Elliptic-curve and RSA-PSS signatures aren't read
//! yet: such files show as "can't be checked", never as verified.
//!
//! core + alloc only (like yarape.rs), so the PC-side test harness builds it too.

use alloc::{string::String, vec, vec::Vec};

use crate::crypto::{Sha1, Sha256, Sha512};
use crate::yarape::{items, time, tlv};

/// What the check found.
#[derive(Clone, Debug, PartialEq)]
pub enum Check {
    /// No signature at all.
    Unsigned,
    /// Signed by this publisher, and every check passed.
    Verified(String),
    /// Signed, but the signature can't be trusted, and why (shown to the person).
    Bad(&'static str),
}

/// Check the program or installer `data`. `roots` is CODEROOT.BIN, `now` the time in
/// seconds since 1970 (None: unknown).
pub fn check_with(data: &[u8], roots: Option<&[u8]>, now: Option<i64>) -> Check {
    let Some(pe) = Layout::parse(data) else { return Check::Unsigned };
    let Some(body) = pe.signature(data) else { return Check::Unsigned };
    let Some(roots) = roots.and_then(Store::parse) else { return Check::Bad("no list of trusted publishers on this device yet") };
    // The signature, then any nested ones (a file signed both with SHA-1 and SHA-256):
    // the first that passes counts; otherwise the first one's fault is the answer.
    let mut todo = vec![body];
    let mut first = None;
    let mut k = 0;
    while k < todo.len() && k < 8 {
        let ci = todo[k];
        k += 1;
        match verify_one(data, &pe, ci, &roots, now, &mut todo) {
            Ok(name) => return Check::Verified(name),
            Err(e) => {
                first.get_or_insert(e);
            }
        }
    }
    Check::Bad(first.unwrap_or("the signature can't be read"))
}

// ------------------------------------------------------------------------ OIDs

const OID_SIGNED_DATA: &[u8] = &[0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x07, 0x02];
const OID_SPC_INDIRECT: &[u8] = &[0x2B, 0x06, 0x01, 0x04, 0x01, 0x82, 0x37, 0x02, 0x01, 0x04];
const OID_NESTED_SIG: &[u8] = &[0x2B, 0x06, 0x01, 0x04, 0x01, 0x82, 0x37, 0x02, 0x04, 0x01];
const OID_RFC3161: &[u8] = &[0x2B, 0x06, 0x01, 0x04, 0x01, 0x82, 0x37, 0x03, 0x03, 0x01];
const OID_COUNTERSIGN: &[u8] = &[0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x09, 0x06];
const OID_MESSAGE_DIGEST: &[u8] = &[0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x09, 0x04];
const OID_CONTENT_TYPE: &[u8] = &[0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x09, 0x03];
const OID_SIGNING_TIME: &[u8] = &[0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x09, 0x05];
const OID_TST_INFO: &[u8] = &[0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x09, 0x10, 0x01, 0x04];
const OID_EKU: &[u8] = &[0x55, 0x1D, 0x25];
const OID_BASIC: &[u8] = &[0x55, 0x1D, 0x13];
const OID_ANY_EKU: &[u8] = &[0x55, 0x1D, 0x25, 0x00];
const OID_CODE_SIGNING: &[u8] = &[0x2B, 0x06, 0x01, 0x05, 0x05, 0x07, 0x03, 0x03];
const OID_TIME_STAMPING: &[u8] = &[0x2B, 0x06, 0x01, 0x05, 0x05, 0x07, 0x03, 0x08];
/// Microsoft's "lifetime signing": the signature dies with the certificate, timestamp
/// or not.
const OID_LIFETIME: &[u8] = &[0x2B, 0x06, 0x01, 0x04, 0x01, 0x82, 0x37, 0x0A, 0x03, 0x0D];
const OID_CN: &[u8] = &[0x55, 0x04, 0x03];
const OID_O: &[u8] = &[0x55, 0x04, 0x0A];

// ------------------------------------------------------------------------ hashes

#[derive(Clone, Copy, PartialEq, Debug)]
enum Alg {
    Sha1,
    Sha256,
    Sha384,
    Sha512,
}

impl Alg {
    /// From a digest algorithm's OID, or an RSA signature algorithm's that names one.
    fn from_oid(oid: &[u8]) -> Option<Alg> {
        const NIST: &[u8] = &[0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02];
        const PKCS1: &[u8] = &[0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x01];
        if oid == [0x2B, 0x0E, 0x03, 0x02, 0x1A] {
            return Some(Alg::Sha1);
        }
        if let Some(&[n]) = oid.strip_prefix(NIST) {
            return [None, Some(Alg::Sha256), Some(Alg::Sha384), Some(Alg::Sha512)].get(n as usize).copied().flatten();
        }
        match oid.strip_prefix(PKCS1)? {
            [0x05] => Some(Alg::Sha1),
            [0x0B] => Some(Alg::Sha256),
            [0x0C] => Some(Alg::Sha384),
            [0x0D] => Some(Alg::Sha512),
            _ => None,
        }
    }

    /// The DER DigestInfo before the hash itself, in a PKCS#1 v1.5 signature.
    fn digest_info(self) -> &'static [u8] {
        match self {
            Alg::Sha1 => &[0x30, 0x21, 0x30, 0x09, 0x06, 0x05, 0x2B, 0x0E, 0x03, 0x02, 0x1A, 0x05, 0x00, 0x04, 0x14],
            Alg::Sha256 => &[0x30, 0x31, 0x30, 0x0D, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x01, 0x05, 0x00, 0x04, 0x20],
            Alg::Sha384 => &[0x30, 0x41, 0x30, 0x0D, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x02, 0x05, 0x00, 0x04, 0x30],
            Alg::Sha512 => &[0x30, 0x51, 0x30, 0x0D, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x03, 0x05, 0x00, 0x04, 0x40],
        }
    }
}

enum Hasher {
    S1(Sha1),
    S256(Sha256),
    S512(Sha512),
}

impl Hasher {
    fn new(a: Alg) -> Hasher {
        match a {
            Alg::Sha1 => Hasher::S1(Sha1::new()),
            Alg::Sha256 => Hasher::S256(Sha256::new()),
            Alg::Sha384 => Hasher::S512(Sha512::new384()),
            Alg::Sha512 => Hasher::S512(Sha512::new()),
        }
    }

    fn update(&mut self, d: &[u8]) {
        match self {
            Hasher::S1(h) => h.update(d),
            Hasher::S256(h) => h.update(d),
            Hasher::S512(h) => h.update(d),
        }
    }

    fn finish(self) -> Vec<u8> {
        match self {
            Hasher::S1(h) => h.finish().to_vec(),
            Hasher::S256(h) => h.finish().to_vec(),
            Hasher::S512(h) => h.finish(),
        }
    }
}

fn hash(a: Alg, parts: &[&[u8]]) -> Vec<u8> {
    let mut h = Hasher::new(a);
    for p in parts {
        h.update(p);
    }
    h.finish()
}

// ------------------------------------------------------------------------ the PE file

struct Layout {
    checksum: usize,
    security_entry: usize,
    headers: usize,
    /// (file offset, size) of each section's data.
    sections: Vec<(usize, usize)>,
    cert_off: usize,
    cert_size: usize,
}

impl Layout {
    fn parse(d: &[u8]) -> Option<Layout> {
        let u16_at = |o: usize| d.get(o..o + 2).map(|b| u16::from_le_bytes([b[0], b[1]]) as usize);
        let u32_at = |o: usize| d.get(o..o + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize);
        if d.get(..2)? != b"MZ" {
            return None;
        }
        let pe = u32_at(0x3C)?;
        if d.get(pe..pe + 4)? != b"PE\0\0" {
            return None;
        }
        let coff = pe + 4;
        let nsec = u16_at(coff + 2)?;
        let opt_size = u16_at(coff + 16)?;
        let opt = coff + 20;
        let dirs = match u16_at(opt)? {
            0x10B => opt + 96,
            0x20B => opt + 112,
            _ => return None,
        };
        let ndirs = u32_at(dirs - 4)?;
        if ndirs <= 4 || dirs + 5 * 8 > opt + opt_size {
            return None;
        }
        let security_entry = dirs + 4 * 8;
        let headers = u32_at(opt + 60)?;
        let mut sections = Vec::new();
        let st = opt + opt_size;
        for k in 0..nsec.min(96) {
            let s = st + k * 40;
            let size = u32_at(s + 16)?;
            let off = u32_at(s + 20)?;
            if size > 0 {
                sections.push((off, size));
            }
        }
        sections.sort_unstable();
        Some(Layout { checksum: opt + 64, security_entry, headers, sections, cert_off: u32_at(security_entry)?, cert_size: u32_at(security_entry + 4)? })
    }

    /// The first WIN_CERTIFICATE's PKCS#7 data (revision 2.0, type PKCS_SIGNED_DATA).
    fn signature<'a>(&self, d: &'a [u8]) -> Option<&'a [u8]> {
        if self.cert_size < 8 {
            return None;
        }
        let t = d.get(self.cert_off..self.cert_off.checked_add(self.cert_size)?)?;
        let len = u32::from_le_bytes(t[0..4].try_into().ok()?) as usize;
        if t[4..6] != [0x00, 0x02] || t[6..8] != [0x02, 0x00] {
            return None;
        }
        t.get(8..len.min(t.len()))
    }

    /// The Authenticode hash (Microsoft's "Windows Authenticode Portable Executable
    /// Signature Format"; like YARA-X's, which also insists the signature ends the file
    /// so nothing can hide between it and the last section).
    fn hash(&self, d: &[u8], a: Alg) -> Option<Vec<u8>> {
        if self.cert_off.checked_add(self.cert_size)? != d.len() {
            return None;
        }
        let mut h = Hasher::new(a);
        h.update(d.get(..self.checksum)?);
        h.update(d.get(self.checksum + 4..self.security_entry)?);
        h.update(d.get(self.security_entry + 8..self.headers)?);
        let mut done = self.headers;
        let cap = done.saturating_add(d.len());
        for &(off, size) in &self.sections {
            h.update(d.get(off..off.checked_add(size)?)?);
            done = done.checked_add(size)?;
            if done > cap {
                return None;
            }
        }
        let extra = d.len().checked_sub(self.cert_size)?.checked_sub(done)?;
        h.update(d.get(done..done + extra)?);
        Some(h.finish())
    }
}

// ------------------------------------------------------------------------ certificates

#[derive(Clone)]
struct Cert<'a> {
    der: &'a [u8],
    tbs: &'a [u8],
    sig_alg: &'a [u8],
    sig: &'a [u8],
    serial: &'a [u8],
    issuer: &'a [u8],
    subject: &'a [u8],
    not_before: i64,
    not_after: i64,
    /// The RSA key (modulus, exponent); empty for other kinds of key.
    n: &'a [u8],
    e: &'a [u8],
    eku: Option<Vec<&'a [u8]>>,
    ca: Option<bool>,
}

fn oid_of(alg_id: &[u8]) -> Option<&[u8]> {
    let (t, oid, _) = items(alg_id).next()?;
    (t == 0x06).then_some(oid)
}

impl<'a> Cert<'a> {
    fn parse(c: &'a [u8]) -> Option<Cert<'a>> {
        let (t, body, der, _) = tlv(c)?;
        if t != 0x30 {
            return None;
        }
        let mut it = items(body);
        let (t, tbs_c, tbs) = it.next()?;
        let (t2, alg, _) = it.next()?;
        let (t3, bits, _) = it.next()?;
        if t != 0x30 || t2 != 0x30 || t3 != 0x03 || bits.first() != Some(&0) {
            return None;
        }
        let mut f = items(tbs_c).peekable();
        if f.peek()?.0 == 0xA0 {
            f.next();
        }
        let (t, serial, _) = f.next()?;
        if t != 0x02 {
            return None;
        }
        f.next()?;
        let (_, _, issuer) = f.next()?;
        let (_, validity, _) = f.next()?;
        let (_, _, subject) = f.next()?;
        let (_, spki, _) = f.next()?;
        let mut v = items(validity);
        let not_before = v.next().and_then(|(t, s, _)| time(t, s))?;
        let not_after = v.next().and_then(|(t, s, _)| time(t, s))?;
        let (mut n, mut e): (&[u8], &[u8]) = (&[], &[]);
        let mut si = items(spki);
        let (_, kalg, _) = si.next()?;
        if oid_of(kalg) == Some(&[0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x01, 0x01]) {
            let (_, key, _) = si.next()?;
            let (t, rsa, _, _) = tlv(key.get(1..)?)?;
            if t == 0x30 {
                let mut r = items(rsa);
                n = r.next()?.1;
                e = r.next()?.1;
            }
        }
        let (mut eku, mut ca) = (None, None);
        for (t, x, _) in f {
            if t != 0xA3 {
                continue;
            }
            let Some((_, exts, _, _)) = tlv(x) else { continue };
            for (_, ext, _) in items(exts) {
                let mut ei = items(ext).peekable();
                let Some((_, oid, _)) = ei.next() else { continue };
                if ei.peek().is_some_and(|e| e.0 == 0x01) {
                    ei.next();
                }
                let Some((_, val, _)) = ei.next() else { continue };
                let Some((_, inner, _, _)) = tlv(val) else { continue };
                if oid == OID_EKU {
                    eku = Some(items(inner).filter(|i| i.0 == 0x06).map(|i| i.1).collect());
                } else if oid == OID_BASIC {
                    ca = Some(items(inner).next().is_some_and(|(t, b, _)| t == 0x01 && b.first().is_some_and(|&x| x != 0)));
                }
            }
        }
        Some(Cert { der, tbs, sig_alg: oid_of(alg)?, sig: &bits[1..], serial, issuer, subject, not_before, not_after, n, e, eku, ca })
    }

    /// Good for this purpose: no usage list, or one that names it (or "any").
    fn allows(&self, purpose: &[u8]) -> bool {
        self.eku.as_ref().is_none_or(|l| l.iter().any(|&o| o == purpose || o == OID_ANY_EKU))
    }

    fn valid_at(&self, t: i64) -> bool {
        self.not_before <= t && t <= self.not_after
    }

    /// `child`'s signature was made with this certificate's key.
    fn signed(&self, child: &Cert) -> bool {
        Alg::from_oid(child.sig_alg).is_some_and(|a| rsa_verify(self.n, self.e, a, &hash(a, &[child.tbs]), child.sig))
    }

    /// The name to show: the common name, else the organisation.
    fn publisher(&self) -> String {
        name_part(self.subject, OID_CN).or_else(|| name_part(self.subject, OID_O)).unwrap_or_else(|| String::from("Unknown"))
    }
}

/// One attribute's text from a Name (the last one, as Windows shows).
fn name_part(name: &[u8], want: &[u8]) -> Option<String> {
    let (_, rdns, _, _) = tlv(name)?;
    let mut found = None;
    for (_, rdn, _) in items(rdns) {
        for (_, atv, _) in items(rdn) {
            let mut a = items(atv);
            let Some((_, oid, _)) = a.next() else { continue };
            let Some((t, v, _)) = a.next() else { continue };
            if oid != want {
                continue;
            }
            let s: String = if t == 0x1E {
                char::decode_utf16(v.chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]]))).map(|c| c.unwrap_or('?')).collect()
            } else {
                String::from_utf8_lossy(v).into_owned()
            };
            found = Some(s.chars().filter(|c| !c.is_control()).collect());
        }
    }
    found
}

// ------------------------------------------------------------------------ trusted roots

/// CODEROOT.BIN: "LZCR1\n", then records: kind ('R' trusted root, 'I' intermediate from
/// Windows' CA store, 'D' Windows' Disallowed list), purposes (bit 0 code signing, bit 1
/// timestamping; roots only), length (u32 little endian), the certificate (DER).
struct Store<'a> {
    roots: Vec<(Cert<'a>, u8)>,
    extra: Vec<Cert<'a>>,
    banned: Vec<&'a [u8]>,
}

const CODE: u8 = 1;
const STAMP: u8 = 2;

impl<'a> Store<'a> {
    fn parse(b: &'a [u8]) -> Option<Store<'a>> {
        let mut r = b.strip_prefix(b"LZCR1\n")?;
        let mut s = Store { roots: Vec::new(), extra: Vec::new(), banned: Vec::new() };
        while r.len() >= 6 {
            let (kind, flags) = (r[0], r[1]);
            let len = u32::from_le_bytes(r[2..6].try_into().ok()?) as usize;
            let der = r.get(6..6 + len)?;
            r = &r[6 + len..];
            match kind {
                b'D' => s.banned.push(der),
                b'R' => {
                    if let Some(c) = Cert::parse(der) {
                        s.roots.push((c, flags));
                    }
                }
                b'I' => s.extra.extend(Cert::parse(der)),
                _ => {}
            }
        }
        Some(s)
    }

    fn banned(&self, c: &Cert) -> bool {
        self.banned.iter().any(|&d| d == c.der)
    }
}

/// Walk from `leaf` to a trusted root, every certificate valid at `at` and fit for
/// `purpose`.
fn chain(leaf: &Cert, pool: &[Cert], store: &Store, at: i64, purpose: &[u8], flag: u8) -> Result<(), &'static str> {
    if !leaf.allows(purpose) {
        return Err("the certificate isn't for signing programs");
    }
    if !leaf.valid_at(at) {
        return Err("the publisher's certificate had expired or wasn't valid yet");
    }
    let mut cur = leaf.clone();
    for _ in 0..8 {
        if store.banned(&cur) {
            return Err("the certificate is on Windows' untrusted list");
        }
        let trusted = |c: &Cert| store.roots.iter().any(|(r, f)| f & flag != 0 && r.der == c.der);
        if trusted(&cur) {
            return Ok(());
        }
        if let Some((r, _)) = store.roots.iter().find(|(r, f)| f & flag != 0 && r.subject == cur.issuer && r.signed(&cur)) {
            if store.banned(r) {
                return Err("the certificate is on Windows' untrusted list");
            }
            return Ok(());
        }
        let next = pool.iter().chain(store.extra.iter()).find(|p| p.der != cur.der && p.subject == cur.issuer && p.ca == Some(true) && p.signed(&cur));
        let Some(next) = next else { return Err("not signed by a publisher your PC trusts") };
        if !next.valid_at(at) {
            return Err("a certificate on the way had expired");
        }
        if !next.allows(purpose) {
            return Err("the certificate isn't for signing programs");
        }
        cur = next.clone();
    }
    Err("the certificate chain is too long")
}

// ------------------------------------------------------------------------ CMS

struct Signed<'a> {
    content_type: &'a [u8],
    /// What [0] EXPLICIT holds: the content element.
    content: &'a [u8],
    certs: Vec<&'a [u8]>,
    signer_infos: Vec<&'a [u8]>,
}

/// ContentInfo { signedData, [0] SignedData }.
fn signed_data(b: &[u8]) -> Option<Signed<'_>> {
    let (t, ci, _, _) = tlv(b)?;
    if t != 0x30 {
        return None;
    }
    let mut it = items(ci);
    let (_, oid, _) = it.next()?;
    if oid != OID_SIGNED_DATA {
        return None;
    }
    let (t, ex, _) = it.next()?;
    let (t2, sd, _, _) = tlv(ex)?;
    if t != 0xA0 || t2 != 0x30 {
        return None;
    }
    let mut it = items(sd);
    it.next()?; // version
    it.next()?; // digest algorithms
    let (t, encap, _) = it.next()?;
    if t != 0x30 {
        return None;
    }
    let mut e = items(encap);
    let (_, content_type, _) = e.next()?;
    let (t, wrapped, _) = e.next()?;
    if t != 0xA0 {
        return None;
    }
    let (_, _, content, _) = tlv(wrapped)?;
    let mut s = Signed { content_type, content, certs: Vec::new(), signer_infos: Vec::new() };
    for (t, c, _) in it {
        match t {
            0xA0 => s.certs.extend(items(c).filter(|e| e.0 == 0x30).map(|e| e.2)),
            0x31 => s.signer_infos.extend(items(c).filter(|e| e.0 == 0x30).map(|e| e.1)),
            _ => {}
        }
    }
    Some(s)
}

struct SignerInfo<'a> {
    issuer: &'a [u8],
    serial: &'a [u8],
    digest: Option<Alg>,
    signed_attrs: Option<&'a [u8]>,
    sig_alg: &'a [u8],
    sig: &'a [u8],
    unsigned_attrs: Option<&'a [u8]>,
}

fn signer_info(si: &[u8]) -> Option<SignerInfo<'_>> {
    let mut it = items(si);
    it.next()?; // version
    let (t, ias, _) = it.next()?;
    if t != 0x30 {
        return None; // subjectKeyIdentifier: not used by Authenticode
    }
    let mut ii = items(ias);
    let (_, _, issuer) = ii.next()?;
    let (_, serial, _) = ii.next()?;
    let (_, dalg, _) = it.next()?;
    let mut s = SignerInfo { issuer, serial, digest: oid_of(dalg).and_then(Alg::from_oid), signed_attrs: None, sig_alg: &[], sig: &[], unsigned_attrs: None };
    let mut next = it.next()?;
    if next.0 == 0xA0 {
        s.signed_attrs = Some(next.2);
        next = it.next()?;
    }
    s.sig_alg = oid_of(next.1)?;
    let (t, sig, _) = it.next()?;
    if t != 0x04 {
        return None;
    }
    s.sig = sig;
    if let Some((0xA1, u, _)) = it.next() {
        s.unsigned_attrs = Some(u);
    }
    Some(s)
}

/// The values (SET contents) of attribute `oid` in an attribute list's contents.
fn attr<'a>(attrs: &'a [u8], oid: &[u8]) -> Option<&'a [u8]> {
    items(attrs).find_map(|(_, a, _)| {
        let mut ai = items(a);
        let (_, o, _) = ai.next()?;
        let (_, vals, _) = ai.next()?;
        (o == oid).then_some(vals)
    })
}

/// A SignerInfo vouches for `content` (with this content type, when asked): its
/// messageDigest matches and its key signed the attributes. Returns its certificate.
fn verify_si<'p, 'a>(si: &SignerInfo, pool: &'p [Cert<'a>], content: &[u8], content_type: Option<&[u8]>) -> Result<&'p Cert<'a>, &'static str> {
    let alg = si.digest.ok_or("the signature uses an unknown hash")?;
    let whole = si.signed_attrs.ok_or("the signature can't be read")?;
    let (_, attrs, _, _) = tlv(whole).ok_or("the signature can't be read")?;
    let md = attr(attrs, OID_MESSAGE_DIGEST).and_then(|v| items(v).next()).filter(|v| v.0 == 0x04).ok_or("the signature can't be read")?;
    if md.1 != hash(alg, &[content]).as_slice() {
        return Err("the signature doesn't match what was signed");
    }
    if let Some(ct) = content_type {
        if attr(attrs, OID_CONTENT_TYPE).and_then(|v| items(v).next()).map(|v| v.1) != Some(ct) {
            return Err("the signature can't be read");
        }
    }
    let cert = pool.iter().find(|c| c.serial == si.serial && c.issuer == si.issuer).ok_or("the signer's certificate is missing")?;
    if cert.n.is_empty() || !(Alg::from_oid(si.sig_alg).is_some() || si.sig_alg == [0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x01, 0x01]) {
        return Err("signed with a kind of key this check can't read yet");
    }
    // The attributes are signed as a SET (tag 0x31), not as the [0] they're sent in.
    let mut h = Hasher::new(alg);
    h.update(&[0x31]);
    h.update(&whole[1..]);
    if !rsa_verify(cert.n, cert.e, alg, &h.finish(), si.sig) {
        return Err("the signature wasn't made by the publisher's key");
    }
    Ok(cert)
}

/// The time a trusted timestamp vouches for `si`'s signature, if there is one.
fn timestamp(si: &SignerInfo, pool: &[Cert], store: &Store) -> Option<i64> {
    let ua = si.unsigned_attrs?;
    // RFC 3161: a whole SignedData over a TSTInfo that names our signature's hash.
    if let Some(vals) = attr(ua, OID_RFC3161) {
        let (_, _, ci) = items(vals).next()?;
        let sd = signed_data(ci)?;
        if sd.content_type != OID_TST_INFO {
            return None;
        }
        let (t, tst, _, _) = tlv(sd.content)?;
        if t != 0x04 {
            return None;
        }
        let (_, f, _, _) = tlv(tst)?;
        let mut fi = items(f);
        fi.next()?; // version
        fi.next()?; // policy
        let (_, imprint, _) = fi.next()?;
        fi.next()?; // serial
        let (gt, gtime, _) = fi.next()?;
        let mut ii = items(imprint);
        let (_, ialg, _) = ii.next()?;
        let (_, ihash, _) = ii.next()?;
        if ihash != hash(Alg::from_oid(oid_of(ialg)?)?, &[si.sig]).as_slice() {
            return None;
        }
        let at = time(gt, gtime)?;
        let mut tpool: Vec<Cert> = sd.certs.iter().filter_map(|c| Cert::parse(c)).collect();
        tpool.extend(pool.iter().cloned());
        let tsi = signer_info(sd.signer_infos.first()?)?;
        let cert = verify_si(&tsi, &tpool, tst, Some(OID_TST_INFO)).ok()?;
        chain(cert, &tpool, store, at, OID_TIME_STAMPING, STAMP).ok()?;
        return Some(at);
    }
    // PKCS#9 countersignature: a SignerInfo over our signature, with a signing time.
    if let Some(vals) = attr(ua, OID_COUNTERSIGN) {
        let (_, csi, _) = items(vals).next()?;
        let csi = signer_info(csi)?;
        let (_, attrs, _, _) = tlv(csi.signed_attrs?)?;
        let (tt, ts, _) = items(attr(attrs, OID_SIGNING_TIME)?).next()?;
        let at = time(tt, ts)?;
        let cert = verify_si(&csi, pool, si.sig, None).ok()?;
        chain(cert, pool, store, at, OID_TIME_STAMPING, STAMP).ok()?;
        return Some(at);
    }
    None
}

fn verify_one<'a>(data: &[u8], pe: &Layout, ci: &'a [u8], store: &Store, now: Option<i64>, more: &mut Vec<&'a [u8]>) -> Result<String, &'static str> {
    let sd = signed_data(ci).ok_or("the signature can't be read")?;
    if sd.content_type != OID_SPC_INDIRECT || sd.signer_infos.len() != 1 {
        return Err("the signature can't be read");
    }
    let si = signer_info(sd.signer_infos[0]).ok_or("the signature can't be read")?;
    if let Some(ua) = si.unsigned_attrs {
        if let Some(vals) = attr(ua, OID_NESTED_SIG) {
            more.extend(items(vals).map(|e| e.2));
        }
    }
    // SpcIndirectDataContent { data, DigestInfo { algorithm, digest } }.
    let (_, spc, _, _) = tlv(sd.content).ok_or("the signature can't be read")?;
    let (_, di, _) = items(spc).nth(1).ok_or("the signature can't be read")?;
    let mut d = items(di);
    let alg = d.next().and_then(|a| oid_of(a.1)).and_then(Alg::from_oid).ok_or("the signature uses an unknown hash")?;
    let signed_hash = d.next().filter(|e| e.0 == 0x04).ok_or("the signature can't be read")?.1;
    if pe.hash(data, alg).as_deref() != Some(signed_hash) {
        return Err("the file was changed after it was signed");
    }
    let pool: Vec<Cert> = sd.certs.iter().filter_map(|c| Cert::parse(c)).collect();
    // The messageDigest covers SpcIndirectDataContent's contents (not its tag+length).
    let leaf = verify_si(&si, &pool, spc, Some(OID_SPC_INDIRECT))?;
    let lifetime = leaf.eku.as_ref().is_some_and(|l| l.contains(&OID_LIFETIME));
    let at = match (timestamp(&si, &pool, store), lifetime) {
        (Some(t), false) => t,
        _ => now.ok_or("the clock isn't set, so dates can't be checked")?,
    };
    chain(leaf, &pool, store, at, OID_CODE_SIGNING, CODE)?;
    Ok(leaf.publisher())
}

// ------------------------------------------------------------------------ RSA

/// PKCS#1 v1.5: sig^e mod n must be 00 01 FF..FF 00 DigestInfo(digest).
fn rsa_verify(n: &[u8], e: &[u8], alg: Alg, digest: &[u8], sig: &[u8]) -> bool {
    let n = strip(n);
    let k = n.len();
    if k < 128 || k > 1024 || strip(e).is_empty() || sig.len() > k {
        return false; // under 1024-bit keys don't count
    }
    let Some(m) = modexp(sig, e, n) else { return false };
    let di = alg.digest_info();
    let t = di.len() + digest.len();
    if k < t + 11 || m[0] != 0 || m[1] != 1 || m[k - t - 1] != 0 || m[2..k - t - 1].iter().any(|&b| b != 0xFF) {
        return false;
    }
    m[k - t..k - digest.len()] == *di && m[k - digest.len()..] == *digest
}

fn strip(b: &[u8]) -> &[u8] {
    let z = b.iter().take_while(|&&x| x == 0).count();
    &b[z..]
}

/// Big-endian bytes -> little-endian 64-bit limbs, `l` of them.
fn limbs(b: &[u8], l: usize) -> Vec<u64> {
    let mut v = vec![0u64; l];
    for (i, &x) in b.iter().rev().enumerate() {
        if i / 8 < l {
            v[i / 8] |= (x as u64) << (8 * (i % 8));
        }
    }
    v
}

fn geq(a: &[u64], b: &[u64]) -> bool {
    for i in (0..a.len()).rev() {
        if a[i] != b[i] {
            return a[i] > b[i];
        }
    }
    true
}

fn sub_in(a: &mut [u64], b: &[u64]) {
    let mut borrow = 0u64;
    for i in 0..a.len() {
        let (x, o1) = a[i].overflowing_sub(b[i]);
        let (y, o2) = x.overflowing_sub(borrow);
        a[i] = y;
        borrow = (o1 | o2) as u64;
    }
}

/// Montgomery product a*b/R mod n (CIOS).
fn mont_mul(a: &[u64], b: &[u64], n: &[u64], ninv: u64) -> Vec<u64> {
    let l = n.len();
    let mut t = vec![0u64; l + 2];
    for i in 0..l {
        let mut c: u128 = 0;
        for j in 0..l {
            let s = t[j] as u128 + a[j] as u128 * b[i] as u128 + c;
            t[j] = s as u64;
            c = s >> 64;
        }
        let s = t[l] as u128 + c;
        t[l] = s as u64;
        t[l + 1] = (s >> 64) as u64;
        let m = t[0].wrapping_mul(ninv);
        let s = t[0] as u128 + m as u128 * n[0] as u128;
        let mut c = s >> 64;
        for j in 1..l {
            let s = t[j] as u128 + m as u128 * n[j] as u128 + c;
            t[j - 1] = s as u64;
            c = s >> 64;
        }
        let s = t[l] as u128 + c;
        t[l - 1] = s as u64;
        t[l] = t[l + 1] + (s >> 64) as u64;
        t[l + 1] = 0;
    }
    let top = t[l];
    t.truncate(l);
    if top != 0 || geq(&t, n) {
        sub_in(&mut t, n);
    }
    t
}

/// base^e mod n, as k big-endian bytes (k = n's length). None if base >= n or n even.
fn modexp(base: &[u8], e: &[u8], n: &[u8]) -> Option<Vec<u8>> {
    let k = n.len();
    let l = k.div_ceil(8);
    let nl = limbs(n, l);
    if nl[0] & 1 == 0 {
        return None;
    }
    let x = limbs(strip(base), l);
    if strip(base).len() > k || geq(&x, &nl) {
        return None;
    }
    // -n^-1 mod 2^64 (Newton's method doubles the good bits each round).
    let mut inv: u64 = 1;
    for _ in 0..6 {
        inv = inv.wrapping_mul(2u64.wrapping_sub(nl[0].wrapping_mul(inv)));
    }
    let ninv = inv.wrapping_neg();
    // R^2 mod n by doubling 1, 128*l times.
    let mut r2 = vec![0u64; l];
    r2[0] = 1;
    for _ in 0..128 * l {
        let carry = r2[l - 1] >> 63;
        for i in (1..l).rev() {
            r2[i] = (r2[i] << 1) | (r2[i - 1] >> 63);
        }
        r2[0] <<= 1;
        if carry != 0 || geq(&r2, &nl) {
            sub_in(&mut r2, &nl);
        }
    }
    let mut one = vec![0u64; l];
    one[0] = 1;
    let xm = mont_mul(&x, &r2, &nl, ninv);
    let mut acc = mont_mul(&one, &r2, &nl, ninv);
    for &byte in strip(e) {
        for bit in (0..8).rev() {
            acc = mont_mul(&acc, &acc, &nl, ninv);
            if byte >> bit & 1 == 1 {
                acc = mont_mul(&acc, &xm, &nl, ninv);
            }
        }
    }
    let r = mont_mul(&acc, &one, &nl, ninv);
    let mut out = vec![0u8; k];
    for i in 0..k {
        out[k - 1 - i] = (r[i / 8] >> (8 * (i % 8))) as u8;
    }
    Some(out)
}
