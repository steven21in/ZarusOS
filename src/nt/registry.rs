//! The registry for NT programs: Nt*Key calls on the same tree as our advapi32
//! (user::registry, saved in REGISTRY.BIN). Key handles hold the key's NT name.

use super::*;
use crate::user::registry as reg;

const STATUS_BUFFER_OVERFLOW: Status = 0x8000_0005;
const STATUS_NO_MORE_ENTRIES: Status = 0x8000_001A;
const STATUS_BUFFER_TOO_SMALL: Status = 0xC000_0023;
const STATUS_KEY_DELETED: Status = 0xC000_017C;
const STATUS_CANNOT_DELETE: Status = 0xC000_0121;

/// OBJECT_ATTRIBUTES -> the key's full NT name.
fn key_name(attr: u64) -> Option<String> {
    let name = read_u64(attr + 0x10).and_then(read_unicode)?;
    let root = read_u64(attr + 8).unwrap_or(0);
    if root != 0 {
        let Some(Object::Key(base)) = object(root) else { return None };
        return Some(if name.is_empty() { base } else { alloc::format!("{}\\{}", base.trim_end_matches('\\'), name) });
    }
    Some(name)
}

fn key_of(h: u64) -> Option<(String, Vec<String>)> {
    match object(h)? {
        Object::Key(n) => {
            let p = reg::nt_path(&n)?;
            Some((n, p))
        }
        _ => None,
    }
}

fn trace_key(what: &str, name: &str, s: Status) {
    if with_nt(|p| p.trace).unwrap_or(false) {
        crate::cprint!(crate::framebuffer::colors::DIM, "  [nt] {what} {name}: {s:#x}\n");
    }
}

fn open_common(out: u64, attr: u64, create: Option<(u32, u64)>) -> Status {
    let Some(name) = key_name(attr) else { return STATUS_INVALID_HANDLE };
    let Some(path) = reg::nt_path(&name) else {
        trace_key("key", &name, STATUS_OBJECT_PATH_NOT_FOUND);
        return STATUS_OBJECT_PATH_NOT_FOUND;
    };
    let volatile = create.is_some_and(|(o, _)| o & 1 != 0);
    // A locked program makes no keys, and sees none of the person's settings.
    let locked = super::lock::mine() != super::lock::Lock::None;
    if locked && path.first().is_some_and(|p| p != "HKEY_LOCAL_MACHINE") {
        return if create.is_some() { STATUS_ACCESS_DENIED } else { STATUS_OBJECT_NAME_NOT_FOUND };
    }
    let s = match reg::nt_open(&path, create.is_some() && !locked, volatile) {
        Some(created) => {
            if let Some((_, disp)) = create {
                if disp != 0 {
                    write_u32(disp, if created { 1 } else { 2 }); // REG_CREATED_NEW_KEY / REG_OPENED_EXISTING_KEY
                }
            }
            let canonical = alloc::format!("\\{}", name.trim_start_matches('\\'));
            write_u64(out, new_handle(Object::Key(canonical)));
            0
        }
        None if create.is_some() && locked => STATUS_ACCESS_DENIED,
        None => STATUS_OBJECT_NAME_NOT_FOUND,
    };
    trace_key("key", &name, s);
    s
}

/// NtOpenKey(*h, access, attr) / NtOpenKeyEx(*h, access, attr, options)
pub fn open_key(f: &mut NtFrame) -> Status {
    open_common(arg(f, 0), arg(f, 2), None)
}

/// NtCreateKey(*h, access, attr, title, class, options, *disposition)
pub fn create_key(f: &mut NtFrame) -> Status {
    open_common(arg(f, 0), arg(f, 2), Some((arg(f, 5) as u32, arg(f, 6))))
}

/// Write `out` (an information block) to buf/len, with *retlen = its full size.
/// `fixed`: the header size, below which nothing fits.
fn give_info(out: &[u8], fixed: usize, buf: u64, len: u64, retlen: u64) -> Status {
    if retlen != 0 {
        write_u32(retlen, out.len() as u32);
    }
    if (len as usize) < fixed {
        return STATUS_BUFFER_TOO_SMALL;
    }
    let n = out.len().min(len as usize);
    if !crate::user::write_user(buf, &out[..n]) {
        return STATUS_ACCESS_VIOLATION;
    }
    if n < out.len() { STATUS_BUFFER_OVERFLOW } else { 0 }
}

fn u32s(v: &[u32]) -> Vec<u8> {
    v.iter().flat_map(|x| x.to_le_bytes()).collect()
}

/// KEY_VALUE_*_INFORMATION for classes 0 (basic), 1 (full), 2 (partial), 3 (full, aligned).
fn value_info(class: u32, name: &str, kind: u32, data: &[u8]) -> Option<(Vec<u8>, usize)> {
    let n = utf16(name);
    Some(match class {
        0 => {
            let mut b = u32s(&[0, kind, n.len() as u32]);
            b.extend_from_slice(&n);
            (b, 12)
        }
        1 | 3 => {
            let off = (20 + n.len()).next_multiple_of(8);
            let mut b = u32s(&[0, kind, off as u32, data.len() as u32, n.len() as u32]);
            b.extend_from_slice(&n);
            b.resize(off, 0);
            b.extend_from_slice(data);
            (b, 20)
        }
        2 | 4 => {
            let mut b = u32s(&[0, kind, data.len() as u32]);
            b.extend_from_slice(data);
            (b, 12)
        }
        _ => return None,
    })
}

/// NtQueryValueKey(key, *name, class, buf, len, *retlen)
pub fn query_value_key(f: &mut NtFrame) -> Status {
    let Some((_, path)) = key_of(arg(f, 0)) else { return STATUS_INVALID_HANDLE };
    let name = read_unicode(arg(f, 1)).unwrap_or_default();
    let Some((kind, data)) = reg::nt_value(&path, &name) else { return STATUS_OBJECT_NAME_NOT_FOUND };
    let Some((b, fixed)) = value_info(arg(f, 2) as u32, &name, kind, &data) else { return STATUS_INVALID_INFO_CLASS };
    give_info(&b, fixed, arg(f, 3), arg(f, 4) & 0xFFFF_FFFF, arg(f, 5))
}

/// NtEnumerateValueKey(key, index, class, buf, len, *retlen)
pub fn enumerate_value_key(f: &mut NtFrame) -> Status {
    let Some((_, path)) = key_of(arg(f, 0)) else { return STATUS_INVALID_HANDLE };
    let Some((name, kind, data)) = reg::nt_value_at(&path, arg(f, 1) as u32 as usize) else { return STATUS_NO_MORE_ENTRIES };
    let Some((b, fixed)) = value_info(arg(f, 2) as u32, &name, kind, &data) else { return STATUS_INVALID_INFO_CLASS };
    give_info(&b, fixed, arg(f, 3), arg(f, 4) & 0xFFFF_FFFF, arg(f, 5))
}

const WRITE_TIME: u64 = 134_118_144_000_000_000; // 2026-01-01: no times kept yet

/// KEY_*_INFORMATION: 0 basic, 1 node, 2 full, 3 name (full path), 4 cached.
fn key_info(class: u32, name: &str, full_nt: &str, path: &[String]) -> Option<(Vec<u8>, usize)> {
    let mut b = WRITE_TIME.to_le_bytes().to_vec();
    Some(match class {
        0 => {
            let n = utf16(name);
            b.extend(u32s(&[0, n.len() as u32]));
            b.extend_from_slice(&n);
            (b, 16)
        }
        1 => {
            let n = utf16(name);
            b.extend(u32s(&[0, 0xFFFF_FFFF, 0, n.len() as u32]));
            b.extend_from_slice(&n);
            (b, 24)
        }
        2 => {
            let (subs, max_sub, vals, max_vname, max_data) = reg::nt_counts(path)?;
            b.extend(u32s(&[0, 0x2C, 0, subs, max_sub, 0, vals, max_vname, max_data]));
            (b, 0x2C)
        }
        3 => {
            let n = utf16(full_nt);
            let mut b = u32s(&[n.len() as u32]);
            b.extend_from_slice(&n);
            (b, 4)
        }
        4 => {
            let (subs, max_sub, vals, max_vname, max_data) = reg::nt_counts(path)?;
            let n = utf16(name);
            b.extend(u32s(&[0, subs, max_sub, vals, max_vname, max_data, n.len() as u32]));
            (b, 0x24)
        }
        _ => return None,
    })
}

/// NtQueryKey(key, class, buf, len, *retlen)
pub fn query_key(f: &mut NtFrame) -> Status {
    let Some((nt, path)) = key_of(arg(f, 0)) else { return STATUS_INVALID_HANDLE };
    if reg::nt_open(&path, false, false).is_none() {
        return STATUS_KEY_DELETED;
    }
    let last = String::from(nt.rsplit('\\').next().unwrap_or(""));
    let Some((b, fixed)) = key_info(arg(f, 1) as u32, &last, &nt, &path) else { return STATUS_INVALID_INFO_CLASS };
    give_info(&b, fixed, arg(f, 2), arg(f, 3) & 0xFFFF_FFFF, arg(f, 4))
}

/// NtEnumerateKey(key, index, class, buf, len, *retlen)
pub fn enumerate_key(f: &mut NtFrame) -> Status {
    let Some((nt, path)) = key_of(arg(f, 0)) else { return STATUS_INVALID_HANDLE };
    let Some(name) = reg::nt_subkey_at(&path, arg(f, 1) as u32 as usize) else { return STATUS_NO_MORE_ENTRIES };
    let mut sub = path.clone();
    sub.push(name.clone());
    let full = alloc::format!("{nt}\\{name}");
    let Some((b, fixed)) = key_info(arg(f, 2) as u32, &name, &full, &sub) else { return STATUS_INVALID_INFO_CLASS };
    give_info(&b, fixed, arg(f, 3), arg(f, 4) & 0xFFFF_FFFF, arg(f, 5))
}

/// NtSetValueKey(key, *name, title, type, data, size)
pub fn set_value_key(f: &mut NtFrame) -> Status {
    let Some((_, path)) = key_of(arg(f, 0)) else { return STATUS_INVALID_HANDLE };
    let name = read_unicode(arg(f, 1)).unwrap_or_default();
    let (kind, data, size) = (arg(f, 3) as u32, arg(f, 4), arg(f, 5) & 0xFFFF_FFFF);
    if size > 1 << 20 {
        return STATUS_INVALID_PARAMETER;
    }
    let Some(bytes) = (if size == 0 { Some(Vec::new()) } else { crate::user::read_user(data, size) }) else { return STATUS_ACCESS_VIOLATION };
    if reg::nt_set_value(&path, &name, kind, bytes) { 0 } else { STATUS_KEY_DELETED }
}

/// NtDeleteValueKey(key, *name)
pub fn delete_value_key(f: &mut NtFrame) -> Status {
    let Some((_, path)) = key_of(arg(f, 0)) else { return STATUS_INVALID_HANDLE };
    let name = read_unicode(arg(f, 1)).unwrap_or_default();
    if reg::nt_delete_value(&path, &name) { 0 } else { STATUS_OBJECT_NAME_NOT_FOUND }
}

/// NtDeleteKey(key)
pub fn delete_key(f: &mut NtFrame) -> Status {
    let Some((_, path)) = key_of(arg(f, 0)) else { return STATUS_INVALID_HANDLE };
    match reg::nt_delete_key(&path) {
        Ok(()) => 0,
        Err(true) => STATUS_CANNOT_DELETE,
        Err(false) => STATUS_ACCESS_DENIED,
    }
}

/// NtFlushKey(key)
pub fn flush_key(_: &mut NtFrame) -> Status {
    reg::nt_flush();
    0
}
