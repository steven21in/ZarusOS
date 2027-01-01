//! Functions newer programs look up that Wine 9.0's DLLs don't have (ntdll, user32...).
//!
//! Wine's DLLs ship unchanged (LGPL); instead, when one is mapped into a program,
//! a few pages after it get a copy of its export table with these names added (still
//! sorted, as the loader's name search needs) and their small machine-code bodies.
//! The header's export directory then points at the copy. The file stays untouched.

use alloc::vec::Vec;

use crate::memory::paging;

/// RtlGetDeviceFamilyInfoEnum(*uap_version, *family, *form): Windows 10.0.19041
/// desktop, form unknown (Chromium's tablet checks treat that as a plain PC for now).
/// Each pointer may be null.
const DEVICE_FAMILY_INFO: &[u8] = &[
    0x48, 0x85, 0xC9, // test rcx, rcx
    0x74, 0x0D, // jz +13
    0x48, 0xB8, 0x00, 0x00, 0x61, 0x4A, 0x00, 0x00, 0x0A, 0x00, // mov rax, 10.0.19041.0
    0x48, 0x89, 0x01, // mov [rcx], rax
    0x48, 0x85, 0xD2, // test rdx, rdx
    0x74, 0x06, // jz +6
    0xC7, 0x02, 0x03, 0x00, 0x00, 0x00, // mov dword [rdx], 3 (Windows.Desktop)
    0x4D, 0x85, 0xC0, // test r8, r8
    0x74, 0x07, // jz +7
    0x41, 0xC7, 0x00, 0x00, 0x00, 0x00, 0x00, // mov dword [r8], 0 (form unknown)
    0xC3, // ret
];

/// `return FALSE` / `return S_OK` / `return;`
const RET_0: &[u8] = &[0x31, 0xC0, 0xC3];
/// `return E_NOTIMPL`
const RET_E_NOTIMPL: &[u8] = &[0xB8, 0x01, 0x40, 0x00, 0x80, 0xC3];
/// `return ERROR_FILE_NOT_FOUND`
const RET_2: &[u8] = &[0xB8, 0x02, 0x00, 0x00, 0x00, 0xC3];

/// (DLL, function, body). Chromium delay-loads these and stops when one is missing.
const EXTRAS: &[(&str, &str, &[u8])] = &[
    ("ntdll.dll", "RtlGetDeviceFamilyInfoEnum", DEVICE_FAMILY_INFO),
    ("user32.dll", "IsWindowArranged", RET_0),      // not snapped
    ("user32.dll", "GetPointerDevice", RET_0),      // no pen or touch device info
    ("user32.dll", "GetPointerPenInfo", RET_0),
    ("ole32.dll", "RoGetAgileReference", RET_E_NOTIMPL),
    ("advapi32.dll", "AddConditionalAce", RET_0),
    ("userenv.dll", "DeriveAppContainerSidFromAppContainerName", RET_E_NOTIMPL),
    ("netapi32.dll", "NetGetAadJoinInformation", RET_E_NOTIMPL),
    ("netapi32.dll", "NetFreeAadJoinInformation", RET_0),
    ("uiautomationcore.dll", "UiaDisconnectAllProviders", RET_0),
    ("powrprof.dll", "PowerReadACValue", RET_2),
];

/// Room to keep free after an image that gets extras.
pub const ROOM: u64 = 0x1_0000;

/// Does the DLL at NT path `nt_name` get extra exports?
pub fn wants(nt_name: &str) -> bool {
    let file = nt_name.rsplit('\\').next().unwrap_or("");
    EXTRAS.iter().any(|(d, _, _)| d.eq_ignore_ascii_case(file))
}

fn r32(b: &[u8], o: usize) -> u32 {
    b.get(o..o + 4).map_or(0, |s| u32::from_le_bytes(s.try_into().unwrap()))
}

/// Write into the program's memory whatever the page protection (header, code).
pub fn poke(pml4: u64, addr: u64, data: &[u8]) -> bool {
    for (i, &b) in data.iter().enumerate() {
        let Some(p) = paging::user_phys(pml4, addr + i as u64) else { return false };
        // SAFETY: a mapped page of this program; physical memory is identity mapped.
        unsafe { (p as *mut u8).write(b) };
    }
    true
}

fn read(addr: u64, len: u64) -> Option<Vec<u8>> {
    crate::user::read_user(addr, len)
}

/// Add the extra exports to ntdll mapped at `base` (`size` bytes, page multiple).
/// Returns how many bytes were added after the image (0 if nothing was done).
pub fn add_to_ntdll(pml4: u64, base: u64, size: u64) -> u64 {
    add(pml4, base, size, "ntdll.dll")
}

/// Add the extra exports for DLL `nt_name` (an NT path or a file name), mapped at
/// `base`; the ROOM bytes after it must be free. Returns the bytes added.
pub fn add(pml4: u64, base: u64, size: u64, nt_name: &str) -> u64 {
    let file = nt_name.rsplit('\\').next().unwrap_or("");
    let extras: Vec<(&str, &[u8])> = EXTRAS.iter().filter(|(d, _, _)| d.eq_ignore_ascii_case(file)).map(|&(_, n, c)| (n, c)).collect();
    if extras.is_empty() {
        return 0;
    }
    let Some(head) = read(base, 4096) else { return 0 };
    let pe = r32(&head, 0x3C) as usize;
    if head.get(pe..pe + 4) != Some(b"PE\0\0") || r32(&head, pe + 24) & 0xFFFF != 0x20B {
        return 0;
    }
    let opt = pe + 24;
    let (dir_rva, dir_size) = (r32(&head, opt + 112), r32(&head, opt + 116));
    let Some(dir) = read(base + dir_rva as u64, 40) else { return 0 };
    let (ord_base, nf, nn) = (r32(&dir, 0x10), r32(&dir, 0x14) as usize, r32(&dir, 0x18) as usize);
    let (Some(funcs), Some(names), Some(ords)) = (
        read(base + r32(&dir, 0x1C) as u64, nf as u64 * 4),
        read(base + r32(&dir, 0x20) as u64, nn as u64 * 4),
        read(base + r32(&dir, 0x24) as u64, nn as u64 * 2),
    ) else {
        return 0;
    };
    let mut funcs: Vec<u32> = funcs.chunks(4).map(|c| u32::from_le_bytes(c.try_into().unwrap())).collect();
    // Forwarders ("DLL.Name" strings inside the export directory): copied into the new
    // directory below, since the loader tells them apart by where they point.
    let mut forwards: Vec<(usize, Vec<u8>)> = Vec::new();
    for (i, &f) in funcs.iter().enumerate() {
        if f >= dir_rva && f < dir_rva + dir_size {
            let Some(n) = crate::user::read_cstr(base + f as u64, 256) else { return 0 };
            forwards.push((i, n));
        }
    }
    let mut table: Vec<(Vec<u8>, u32, u16)> = Vec::new(); // (name, name rva, ordinal index)
    for i in 0..nn {
        let rva = r32(&names, i * 4);
        let Some(n) = crate::user::read_cstr(base + rva as u64, 256) else { return 0 };
        table.push((n, rva, u16::from_le_bytes([ords[i * 2], ords[i * 2 + 1]])));
    }

    // Lay out the new area: code, then names, then the directory and its arrays.
    let at = size; // rva of the area
    let mut area: Vec<u8> = Vec::new();
    for &(name, code) in &extras {
        if table.iter().any(|(n, _, _)| n == name.as_bytes()) {
            continue;
        }
        while area.len() % 16 != 0 {
            area.push(0xCC);
        }
        let code_rva = at as u32 + area.len() as u32;
        area.extend_from_slice(code);
        let name_rva = at as u32 + area.len() as u32;
        area.extend_from_slice(name.as_bytes());
        area.push(0);
        funcs.push(code_rva);
        table.push((name.as_bytes().to_vec(), name_rva, (funcs.len() - 1) as u16));
    }
    if table.len() == nn {
        return 0;
    }
    table.sort_by(|a, b| a.0.cmp(&b.0));
    while area.len() % 8 != 0 {
        area.push(0);
    }
    let new_dir = at as u32 + area.len() as u32;
    let f_rva = new_dir + 40;
    let n_rva = f_rva + funcs.len() as u32 * 4;
    let o_rva = n_rva + table.len() as u32 * 4;
    let mut s_rva = o_rva + table.len() as u32 * 2;
    let mut strings: Vec<u8> = Vec::new();
    for (i, n) in &forwards {
        funcs[*i] = s_rva;
        strings.extend_from_slice(n);
        strings.push(0);
        s_rva += n.len() as u32 + 1;
    }
    let mut d = dir.clone();
    d[0x14..0x18].copy_from_slice(&(funcs.len() as u32).to_le_bytes());
    d[0x18..0x1C].copy_from_slice(&(table.len() as u32).to_le_bytes());
    d[0x1C..0x20].copy_from_slice(&f_rva.to_le_bytes());
    d[0x20..0x24].copy_from_slice(&n_rva.to_le_bytes());
    d[0x24..0x28].copy_from_slice(&o_rva.to_le_bytes());
    let _ = ord_base;
    area.extend_from_slice(&d);
    for f in &funcs {
        area.extend_from_slice(&f.to_le_bytes());
    }
    for (_, rva, _) in &table {
        area.extend_from_slice(&rva.to_le_bytes());
    }
    for (_, _, o) in &table {
        area.extend_from_slice(&o.to_le_bytes());
    }
    area.extend_from_slice(&strings);
    let dir_len = (area.len() as u32) - new_dir + at as u32;
    let added = (area.len() as u64).next_multiple_of(4096);
    if added > ROOM {
        return 0;
    }

    if paging::map_user(pml4, base + at, added, true, true).is_err() || !poke(pml4, base + at, &area) {
        return 0;
    }
    paging::protect_user(pml4, base + at, added, false, true);
    // Point the header at the new table, and let the image cover it.
    let mut hdr = Vec::new();
    hdr.extend_from_slice(&new_dir.to_le_bytes());
    hdr.extend_from_slice(&dir_len.to_le_bytes());
    poke(pml4, base + opt as u64 + 112, &hdr);
    poke(pml4, base + opt as u64 + 56, &((size + added) as u32).to_le_bytes());
    added
}
