//! What a speaker can look up about this Surface (SDP): that it sends sound, and that it
//! takes play and volume buttons. Many ask before they offer those.

use super::speaker::Session;
use alloc::vec::Vec;

/// Data elements: numbers, a service's name (UUID), and lists of them.
fn u16e(v: u16) -> Vec<u8> {
    [&[0x09][..], &v.to_be_bytes()].concat()
}
fn uuid(v: u16) -> Vec<u8> {
    [&[0x19][..], &v.to_be_bytes()].concat()
}
fn list(items: &[Vec<u8>]) -> Vec<u8> {
    let d = items.concat();
    [&[0x36][..], &(d.len() as u16).to_be_bytes(), &d].concat()
}

struct Record {
    handle: u32,
    /// The services it is found by.
    names: &'static [u16],
    /// Its L2CAP service, the protocol there and its version.
    channel: u16,
    protocol: (u16, u16),
    /// The profile and its version.
    profile: (u16, u16),
    features: u16,
}

const RECORDS: [Record; 3] = [
    // A sound source, of the kind "player".
    Record { handle: 0x10001, names: &[0x110A], channel: 0x19, protocol: (0x0019, 0x0103), profile: (0x110D, 0x0103), features: 1 },
    // It takes the buttons of a player...
    Record { handle: 0x10002, names: &[0x110C], channel: 0x17, protocol: (0x0017, 0x0104), profile: (0x110E, 0x0105), features: 1 },
    // ... and sets the volume of an amplifier.
    Record { handle: 0x10003, names: &[0x110E, 0x110F], channel: 0x17, protocol: (0x0017, 0x0104), profile: (0x110E, 0x0105), features: 2 },
];
/// The list everybody may browse.
const PUBLIC: u16 = 0x1002;
const L2CAP: u16 = 0x0100;

impl Record {
    fn has(&self, name: u16) -> bool {
        self.names.contains(&name) || [PUBLIC, L2CAP, self.protocol.0, self.profile.0].contains(&name)
    }

    /// The attributes asked for, as a list of numbers and values.
    fn attributes(&self, asked: &[(u16, u16)]) -> Vec<u8> {
        let all = [
            (0x0000, [&[0x0A][..], &self.handle.to_be_bytes()].concat()),
            (0x0001, list(&self.names.iter().map(|&n| uuid(n)).collect::<Vec<_>>())),
            (0x0004, list(&[list(&[uuid(L2CAP), u16e(self.channel)]), list(&[uuid(self.protocol.0), u16e(self.protocol.1)])])),
            (0x0005, list(&[uuid(PUBLIC)])),
            (0x0009, list(&[list(&[uuid(self.profile.0), u16e(self.profile.1)])])),
            (0x0311, u16e(self.features)),
        ];
        let mut out = Vec::new();
        for (id, value) in all {
            if asked.iter().any(|&(a, b)| (a..=b).contains(&id)) {
                out.push(u16e(id));
                out.push(value);
            }
        }
        list(&out)
    }
}

/// The inside of a list at the start of `d`, and what follows it.
fn open_list(d: &[u8]) -> Option<(&[u8], &[u8])> {
    let (n, d) = match *d.first()? {
        0x35 => (*d.get(1)? as usize, &d[2..]),
        0x36 => (u16::from_be_bytes([*d.get(1)?, *d.get(2)?]) as usize, &d[3..]),
        _ => return None,
    };
    d.split_at_checked(n)
}

/// The services in a search. One we can't have is 0.
fn names(mut d: &[u8]) -> Option<Vec<u16>> {
    // The last twelve bytes of every short name written long.
    const BASE: [u8; 12] = [0, 0, 0x10, 0, 0x80, 0, 0, 0x80, 0x5F, 0x9B, 0x34, 0xFB];
    let mut out = Vec::new();
    while let Some(&kind) = d.first() {
        let n = match kind {
            0x19 => 2,
            0x1A => 4,
            0x1C => 16,
            _ => return None,
        };
        let v = d.get(1..1 + n)?;
        out.push(match n {
            2 => u16::from_be_bytes([v[0], v[1]]),
            _ if v[..2] == [0, 0] && (n == 4 || v[4..] == BASE) => u16::from_be_bytes([v[2], v[3]]),
            _ => 0,
        });
        d = &d[1 + n..];
    }
    Some(out)
}

/// The attributes asked for: single numbers and ranges.
fn ranges(mut d: &[u8]) -> Option<Vec<(u16, u16)>> {
    let mut out = Vec::new();
    while let Some(&kind) = d.first() {
        let at = |i: usize| Some(u16::from_be_bytes([*d.get(i)?, *d.get(i + 1)?]));
        let n = match kind {
            0x09 => {
                out.push((at(1)?, at(1)?));
                3
            }
            0x0A => {
                out.push((at(1)?, at(3)?));
                5
            }
            _ => return None,
        };
        d = &d[n..];
    }
    Some(out)
}

/// The answer to one request, for a channel that takes `room` bytes.
fn answer(p: &[u8], room: usize) -> Option<Vec<u8>> {
    let (kind, d) = (*p.first()?, p.get(5..)?);
    let be = |d: &[u8], i: usize| Some(u16::from_be_bytes([*d.get(i)?, *d.get(i + 1)?]));
    // How far an answer in pieces has come.
    let from = |d: &[u8]| match d.first()? {
        0 => Some(0),
        2 => be(d, 1).map(|v| v as usize),
        _ => None,
    };
    let find = |d: &[u8]| -> Option<Vec<&Record>> {
        let names = names(d)?;
        Some(RECORDS.iter().filter(|r| names.iter().all(|&n| r.has(n))).collect())
    };
    let mut out = p[..3].to_vec();
    out[0] = kind + 1;
    let body = match kind {
        // Which records there are.
        2 => {
            let (what, rest) = open_list(d)?;
            let found = find(what)?;
            let n = found.len().min(be(rest, 0)? as usize) as u16;
            let mut b = [n.to_be_bytes(), n.to_be_bytes()].concat();
            found.iter().take(n as usize).for_each(|r| b.extend_from_slice(&r.handle.to_be_bytes()));
            b.push(0);
            b
        }
        // What is in one, or both at once.
        4 | 6 => {
            let (found, d) = if kind == 4 {
                let handle = u32::from_be_bytes(d.get(..4)?.try_into().ok()?);
                (RECORDS.iter().filter(|r| r.handle == handle).collect(), &d[4..])
            } else {
                let (what, rest) = open_list(d)?;
                (find(what)?, rest)
            };
            let (asked, rest) = open_list(d.get(2..)?)?;
            let asked = ranges(asked)?;
            let all = if kind == 4 { found.first()?.attributes(&asked) } else { list(&found.iter().map(|r| r.attributes(&asked)).collect::<Vec<_>>()) };
            let from = from(rest)?;
            let left = all.get(from..)?;
            let n = left.len().min(be(d, 0)?.max(7) as usize).min(room.saturating_sub(10));
            let mut b = (n as u16).to_be_bytes().to_vec();
            b.extend_from_slice(&left[..n]);
            if n < left.len() {
                b.push(2);
                b.extend_from_slice(&((from + n) as u16).to_be_bytes());
            } else {
                b.push(0);
            }
            b
        }
        _ => return None,
    };
    out.extend_from_slice(&(body.len() as u16).to_be_bytes());
    out.extend_from_slice(&body);
    Some(out)
}

impl Session {
    /// It looks something up.
    pub(super) fn look_up(&mut self, chan: u16, p: &[u8]) {
        let room = self.chans.iter().find(|c| c.ours == chan).map_or(48, |c| c.mtu as usize);
        // (1: that request makes no sense, 3.)
        let r = answer(p, room).unwrap_or_else(|| alloc::vec![1, p.get(1).copied().unwrap_or(0), p.get(2).copied().unwrap_or(0), 0, 2, 0, 3]);
        if let Ok(t) = self.theirs(chan) {
            let _ = self.send(t, &r);
        }
    }
}
