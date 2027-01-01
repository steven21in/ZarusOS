//! Global atoms (NtAddAtom & co): names shared by all Windows programs, numbered
//! from 0xC000, plus integer atoms ("#123" or a number below 0xC000). Also
//! NtAllocateLocallyUniqueId.

use super::*;

const STATUS_INVALID_HANDLE_ATOM: Status = 0xC000_0008; // STATUS_INVALID_HANDLE
const STATUS_OBJECT_NAME_NOT_FOUND_ATOM: Status = 0xC000_0034;
const MAX_ATOM_LEN: usize = 255;

struct Atom {
    name: String,
    refs: u16,
}

/// Index i = atom 0xC000 + i; None = a free slot.
static ATOMS: Mutex<Vec<Option<Atom>>> = Mutex::new(Vec::new());
static NEXT_LUID: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0x1000);

fn read_name(ptr: u64, bytes: u64) -> Option<String> {
    if ptr == 0 || bytes == 0 || bytes as usize > MAX_ATOM_LEN * 2 {
        return None;
    }
    let b = crate::user::read_user(ptr, bytes & !1)?;
    let units: Vec<u16> = b.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
    Some(char::decode_utf16(units).map(|c| c.unwrap_or('\u{FFFD}')).collect())
}

/// "#123" -> integer atom 123 (1..0xBFFF).
fn integer_atom(name: &str) -> Option<u16> {
    let n: u32 = name.strip_prefix('#')?.parse().ok()?;
    (1..0xC000).contains(&n).then_some(n as u16)
}

fn find(atoms: &[Option<Atom>], name: &str) -> Option<usize> {
    let up = name.to_uppercase();
    atoms.iter().position(|a| a.as_ref().is_some_and(|a| a.name.to_uppercase() == up))
}

/// NtAddAtom(name, length in bytes, *atom)
pub fn add_atom(f: &mut NtFrame) -> Status {
    let (ptr, len, out) = (arg(f, 0), arg(f, 1) as u32 as u64, arg(f, 2));
    let Some(name) = read_name(ptr, len) else { return STATUS_INVALID_PARAMETER };
    let atom = if let Some(n) = integer_atom(&name) {
        n
    } else {
        interrupts::without_interrupts(|| {
            let mut t = ATOMS.lock();
            let i = match find(&t, &name) {
                Some(i) => {
                    if let Some(a) = t[i].as_mut() {
                        a.refs = a.refs.saturating_add(1);
                    }
                    i
                }
                None => {
                    let i = t.iter().position(|a| a.is_none()).unwrap_or(t.len());
                    if i >= 0x3FFF {
                        return 0;
                    }
                    if i == t.len() {
                        t.push(None);
                    }
                    t[i] = Some(Atom { name, refs: 1 });
                    i
                }
            };
            0xC000 + i as u16
        })
    };
    if atom == 0 {
        return 0xC000_0017; // STATUS_NO_MEMORY
    }
    if out != 0 {
        crate::user::write_user(out, &atom.to_le_bytes());
    }
    0
}

/// NtFindAtom(name, length in bytes, *atom)
pub fn find_atom(f: &mut NtFrame) -> Status {
    let (ptr, len, out) = (arg(f, 0), arg(f, 1) as u32 as u64, arg(f, 2));
    let Some(name) = read_name(ptr, len) else { return STATUS_INVALID_PARAMETER };
    let atom = match integer_atom(&name) {
        Some(n) => n,
        None => match interrupts::without_interrupts(|| find(&ATOMS.lock(), &name)) {
            Some(i) => 0xC000 + i as u16,
            None => return STATUS_OBJECT_NAME_NOT_FOUND_ATOM,
        },
    };
    if out != 0 {
        crate::user::write_user(out, &atom.to_le_bytes());
    }
    0
}

/// NtDeleteAtom(atom)
pub fn delete_atom(f: &mut NtFrame) -> Status {
    let atom = arg(f, 0) as u16;
    if atom < 0xC000 {
        return 0;
    }
    interrupts::without_interrupts(|| {
        let mut t = ATOMS.lock();
        match t.get_mut((atom - 0xC000) as usize) {
            Some(slot @ Some(_)) => {
                let a = slot.as_mut().unwrap();
                a.refs = a.refs.saturating_sub(1);
                if a.refs == 0 {
                    *slot = None;
                }
                0
            }
            _ => STATUS_INVALID_HANDLE_ATOM,
        }
    })
}

/// NtQueryInformationAtom(atom, class 0 = AtomBasicInformation, buf, len, *retlen)
pub fn query_information_atom(f: &mut NtFrame) -> Status {
    let (atom, class, buf, len, ret) = (arg(f, 0) as u16, arg(f, 1) as u32, arg(f, 2), arg(f, 3) as u32 as u64, arg(f, 4));
    if class != 0 {
        return STATUS_INVALID_INFO_CLASS;
    }
    let (name, refs, pinned) = if atom < 0xC000 {
        if atom == 0 {
            return STATUS_INVALID_PARAMETER;
        }
        (alloc::format!("#{atom}"), 1u16, 1u16)
    } else {
        match interrupts::without_interrupts(|| ATOMS.lock().get((atom - 0xC000) as usize).and_then(|a| a.as_ref().map(|a| (a.name.clone(), a.refs)))) {
            Some((n, r)) => (n, r, 0),
            None => return STATUS_INVALID_HANDLE_ATOM,
        }
    };
    // ATOM_BASIC_INFORMATION { USHORT ReferenceCount, Pinned, NameLength; WCHAR Name[] }
    let wide = utf16(&name);
    if len < 6 {
        return STATUS_INFO_LENGTH_MISMATCH;
    }
    let room = ((len - 6) as usize).saturating_sub(2) & !1;
    let n = wide.len().min(room);
    let mut b = Vec::with_capacity(8 + n);
    b.extend_from_slice(&refs.to_le_bytes());
    b.extend_from_slice(&pinned.to_le_bytes());
    b.extend_from_slice(&(n as u16).to_le_bytes());
    b.extend_from_slice(&wide[..n]);
    if room >= 2 || n < wide.len() {
        b.extend_from_slice(&[0, 0]);
    }
    let b = &b[..b.len().min(len as usize)];
    if !crate::user::write_user(buf, b) {
        return STATUS_ACCESS_VIOLATION;
    }
    if ret != 0 {
        write_u32(ret, (6 + n) as u32);
    }
    if n < wide.len() { STATUS_BUFFER_TOO_SMALL } else { 0 }
}

/// NtAllocateLocallyUniqueId(*LUID)
pub fn allocate_luid(f: &mut NtFrame) -> Status {
    let v = NEXT_LUID.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
    if write_u64(arg(f, 0), v) { 0 } else { STATUS_ACCESS_VIOLATION }
}
