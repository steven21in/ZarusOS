//! Loader for Windows .exe files (PE32+, x86-64).
//!
//! Copies the headers and sections into the app's address space, applies base
//! relocations when the program can't sit at the address it asks for (the low TiB
//! belongs to the kernel here), gives each section its access rights (code read-only,
//! data not executable) and collects the imports for `win32` to bind.

use crate::memory::paging::{self, USER_END, USER_START};
use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

#[allow(dead_code)] // imports and console are for the coming stages (DLLs, a window per GUI app)
pub struct Loaded {
    pub base: u64,
    pub size: u64,
    pub entry: u64,
    pub stack_reserve: u64,
    /// (dll name, function name or "#ordinal", address of its slot in the import table)
    pub imports: Vec<(String, String, u64)>,
    pub console: bool,
    pub is_dll: bool,
    /// Exported functions and data by name (DLLs).
    pub exports: BTreeMap<String, u64>,
    /// Exports by ordinal number.
    pub ordinals: BTreeMap<u32, u64>,
    /// Exports that live in another DLL: name (or "#ordinal") -> "OTHERDLL.Function".
    pub forwards: BTreeMap<String, String>,
    /// Address of the thread-local storage directory, if the program has one.
    pub tls_dir: Option<u64>,
}

fn u16_at(d: &[u8], o: usize) -> Result<u16, String> {
    d.get(o..o + 2).map(|b| u16::from_le_bytes([b[0], b[1]])).ok_or_else(|| String::from("file is cut short"))
}
fn u32_at(d: &[u8], o: usize) -> Result<u32, String> {
    d.get(o..o + 4).map(|b| u32::from_le_bytes(b.try_into().unwrap())).ok_or_else(|| String::from("file is cut short"))
}
fn u64_at(d: &[u8], o: usize) -> Result<u64, String> {
    d.get(o..o + 8).map(|b| u64::from_le_bytes(b.try_into().unwrap())).ok_or_else(|| String::from("file is cut short"))
}

/// Read `len` bytes of the loaded image at relative address `rva`.
fn image_slice(base: u64, size: u64, rva: u64, len: u64) -> Result<&'static mut [u8], String> {
    if rva.checked_add(len).is_none_or(|end| end > size) {
        return Err(format!("points outside the program ({rva:#x})"));
    }
    // SAFETY: inside the image we mapped (and the app's address space is loaded).
    Ok(unsafe { core::slice::from_raw_parts_mut((base + rva) as *mut u8, len as usize) })
}

fn image_cstr(base: u64, size: u64, rva: u64) -> Result<String, String> {
    let mut s = Vec::new();
    let mut at = rva;
    loop {
        let b = image_slice(base, size, at, 1)?[0];
        if b == 0 || s.len() > 512 {
            break;
        }
        s.push(b);
        at += 1;
    }
    Ok(String::from_utf8_lossy(&s).into_owned())
}

/// Load an .exe or .dll. It goes where it asks if that's in the app range, otherwise at
/// `fallback_base`. `bind(dll, function)` gives the address each import slot gets.
pub fn load(file: &[u8], pml4: u64, fallback_base: u64, bind: &mut dyn FnMut(&str, &str) -> u64) -> Result<Loaded, String> {
    load_with(file, pml4, fallback_base, false, bind)
}

/// As `load`; with `always_move` the image goes at `fallback_base` whenever it can be
/// moved (DLLs: their wished-for addresses would clash with each other).
pub fn load_with(file: &[u8], pml4: u64, fallback_base: u64, always_move: bool, bind: &mut dyn FnMut(&str, &str) -> u64) -> Result<Loaded, String> {
    let mut read_at = |off: u64, dst: &mut [u8]| -> Result<(), String> {
        let src = file.get(off as usize..off as usize + dst.len()).ok_or_else(|| String::from("a section is cut short"))?;
        dst.copy_from_slice(src);
        Ok(())
    };
    load_from(file, &mut read_at, pml4, fallback_base, always_move, bind)
}

/// As load_with, for a file too big to hold in kernel memory: `head` is its start
/// (every header), and `read_at(offset, into)` reads the rest straight into the
/// program's memory.
pub fn load_from(
    file: &[u8],
    read_at: &mut dyn FnMut(u64, &mut [u8]) -> Result<(), String>,
    pml4: u64,
    fallback_base: u64,
    always_move: bool,
    bind: &mut dyn FnMut(&str, &str) -> u64,
) -> Result<Loaded, String> {
    if file.get(0..2) != Some(b"MZ") {
        return Err(String::from("not a Windows program (no MZ header)"));
    }
    let pe = u32_at(file, 0x3C)? as usize;
    if file.get(pe..pe + 4) != Some(b"PE\0\0") {
        return Err(String::from("not a Windows program (no PE header)"));
    }
    let machine = u16_at(file, pe + 4)?;
    // 32-bit images (PE32) only for 32-bit programs on Wine's WoW64 (mapped in their
    // low blocks; Wine's ntdll binds their imports itself).
    let pe32 = machine == 0x14C;
    if pe32 && !paging::user_va(pml4, fallback_base) {
        return Err(String::from("32-bit programs run through Wine only (wine NAME.EXE)"));
    }
    if machine != 0x8664 && !pe32 {
        return Err(format!("made for another processor (machine {machine:#x})"));
    }
    let sections = u16_at(file, pe + 6)? as usize;
    let opt_size = u16_at(file, pe + 20)? as usize;
    let characteristics = u16_at(file, pe + 22)?;
    let is_dll = characteristics & 0x2000 != 0;
    let opt = pe + 24;
    if u16_at(file, opt)? != if pe32 { 0x10B } else { 0x20B } {
        return Err(String::from(if pe32 { "not a 32-bit program" } else { "not a 64-bit program" }));
    }
    // PE32 has 4-byte image base and stack sizes, and its directories 16 bytes earlier.
    let wide = if pe32 { 0 } else { 16 };
    let entry_rva = u32_at(file, opt + 16)? as u64;
    let preferred = if pe32 { u32_at(file, opt + 28)? as u64 } else { u64_at(file, opt + 24)? };
    let section_align = u32_at(file, opt + 32)? as u64;
    let image_size = (u32_at(file, opt + 56)? as u64).next_multiple_of(4096);
    let headers_size = u32_at(file, opt + 60)? as u64;
    let subsystem = u16_at(file, opt + 68)?;
    let stack_reserve = if pe32 { u32_at(file, opt + 72)? as u64 } else { u64_at(file, opt + 72)? };
    let dirs = u32_at(file, opt + 92 + wide)? as usize;
    let dir = |i: usize| -> Result<(u64, u64), String> {
        if i >= dirs {
            return Ok((0, 0));
        }
        Ok((u32_at(file, opt + 96 + wide + i * 8)? as u64, u32_at(file, opt + 100 + wide + i * 8)? as u64))
    };
    if section_align < 4096 {
        return Err(String::from("sections smaller than a page aren't supported yet"));
    }
    if image_size == 0 || image_size > 1 << 32 {
        return Err(String::from("odd image size"));
    }

    // Where to put it: where it asks, if that's in the app range; otherwise move it.
    let fits = if pe32 {
        (preferred..preferred + image_size).step_by(4096).all(|p| paging::user_va(pml4, p)) && paging::leaf(pml4, preferred).is_none_or(|e| unsafe { *e } == 0)
    } else {
        preferred >= USER_START && preferred.checked_add(image_size).is_some_and(|e| e <= USER_END)
    };
    let (reloc_rva, reloc_size) = dir(5)?;
    let movable = characteristics & 0x0001 == 0;
    let base = if fits && !(always_move && movable) { preferred } else { fallback_base };
    if base != preferred && characteristics & 0x0001 != 0 {
        return Err(format!(
            "it can only run at {preferred:#x} (no relocation info), which this OS keeps for itself"
        ));
    }
    paging::map_user(pml4, base, image_size, true, false)?;

    // Headers, then each section.
    let h = headers_size.min(file.len() as u64).min(image_size);
    image_slice(base, image_size, 0, h)?.copy_from_slice(&file[..h as usize]);
    let table = opt + opt_size;
    let mut protections = Vec::new();
    for i in 0..sections {
        let s = table + i * 40;
        let vsize = u32_at(file, s + 8)? as u64;
        let rva = u32_at(file, s + 12)? as u64;
        let raw_size = u32_at(file, s + 16)? as u64;
        let raw_ptr = u32_at(file, s + 20)? as u64;
        let flags = u32_at(file, s + 36)?;
        let copy = raw_size.min(if vsize == 0 { raw_size } else { vsize });
        if copy > 0 {
            read_at(raw_ptr, image_slice(base, image_size, rva, copy)?).map_err(|e| format!("section {i}: {e}"))?;
        }
        let span = vsize.max(raw_size);
        protections.push((rva, span, flags & 0x8000_0000 != 0, flags & 0x2000_0000 != 0));
    }

    // Relocations: add the move distance to every absolute address in the program.
    let delta = base.wrapping_sub(preferred);
    if delta != 0 && reloc_size != 0 {
        let mut at = 0;
        while at + 8 <= reloc_size {
            let block = image_slice(base, image_size, reloc_rva + at, 8)?;
            let page = u32::from_le_bytes(block[0..4].try_into().unwrap()) as u64;
            let len = u32::from_le_bytes(block[4..8].try_into().unwrap()) as u64;
            if len < 8 {
                break;
            }
            for k in 0..(len - 8) / 2 {
                let e = image_slice(base, image_size, reloc_rva + at + 8 + k * 2, 2)?;
                let e = u16::from_le_bytes([e[0], e[1]]);
                let off = page + (e & 0xFFF) as u64;
                match e >> 12 {
                    0 => {}
                    10 => {
                        let p = image_slice(base, image_size, off, 8)?;
                        let v = u64::from_le_bytes(p[..].try_into().unwrap()).wrapping_add(delta);
                        p.copy_from_slice(&v.to_le_bytes());
                    }
                    3 => {
                        let p = image_slice(base, image_size, off, 4)?;
                        let v = u32::from_le_bytes(p[..].try_into().unwrap()).wrapping_add(delta as u32);
                        p.copy_from_slice(&v.to_le_bytes());
                    }
                    t => return Err(format!("unknown relocation type {t}")),
                }
            }
            at += len;
        }
    }

    // Imports: one descriptor per DLL, each with a list of names and a table of slots.
    let mut imports = Vec::new();
    let (imp_rva, _) = dir(1)?;
    if imp_rva != 0 {
        let mut d = imp_rva;
        loop {
            let desc = image_slice(base, image_size, d, 20)?;
            let names = u32::from_le_bytes(desc[0..4].try_into().unwrap()) as u64;
            let dll_rva = u32::from_le_bytes(desc[12..16].try_into().unwrap()) as u64;
            let slots = u32::from_le_bytes(desc[16..20].try_into().unwrap()) as u64;
            if dll_rva == 0 && slots == 0 {
                break;
            }
            let dll = image_cstr(base, image_size, dll_rva)?.to_ascii_lowercase();
            let names = if names != 0 { names } else { slots };
            let mut k = 0;
            let ts = if pe32 { 4 } else { 8 };
            loop {
                let n = image_slice(base, image_size, names + k * ts, ts)?;
                let n = if pe32 { u32::from_le_bytes(n[..].try_into().unwrap()) as u64 | (n[3] as u64 >> 7) << 63 } else { u64::from_le_bytes(n[..].try_into().unwrap()) };
                if n == 0 {
                    break;
                }
                let func = if n & (1 << 63) != 0 {
                    format!("#{}", n & 0xFFFF)
                } else {
                    image_cstr(base, image_size, (n & 0x7FFF_FFFF) + 2)?
                };
                let slot = base + slots + k * ts;
                let target = bind(&dll, &func);
                // u64::MAX: leave the slot alone (Wine's ntdll binds imports itself).
                if target != u64::MAX && !pe32 {
                    image_slice(base, image_size, slots + k * 8, 8)?.copy_from_slice(&target.to_le_bytes());
                }
                imports.push((dll.clone(), func, slot));
                k += 1;
            }
            d += 20;
        }
    }

    // Exports: name -> address (forwarders to other DLLs aren't followed yet).
    let mut exports = BTreeMap::new();
    let mut by_ordinal = BTreeMap::new();
    let mut forwards = BTreeMap::new();
    let (exp_rva, exp_size) = dir(0)?;
    if exp_rva != 0 {
        let d = image_slice(base, image_size, exp_rva, 40)?;
        let r = |o: usize| u32::from_le_bytes(d[o..o + 4].try_into().unwrap()) as u64;
        let (ord_base, nfuncs, funcs, names, ordinals, count) = (r(16), r(20), r(28), r(32), r(36), r(24));
        let target = |k: u64| -> Result<u64, String> { Ok(u32::from_le_bytes(image_slice(base, image_size, funcs + k * 4, 4)?[..].try_into().unwrap()) as u64) };
        let forwarder = |func: u64| func >= exp_rva && func < exp_rva + exp_size;
        for k in 0..nfuncs.min(65536) {
            let func = target(k)?;
            if func == 0 {
                continue;
            }
            let ord = (ord_base + k) as u32;
            if forwarder(func) {
                forwards.insert(format!("#{ord}"), image_cstr(base, image_size, func)?);
            } else {
                by_ordinal.insert(ord, base + func);
            }
        }
        for i in 0..count {
            let name_rva = u32::from_le_bytes(image_slice(base, image_size, names + i * 4, 4)?[..].try_into().unwrap()) as u64;
            let ord = u16::from_le_bytes(image_slice(base, image_size, ordinals + i * 2, 2)?[..].try_into().unwrap()) as u64;
            let func = target(ord)?;
            let name = image_cstr(base, image_size, name_rva)?;
            if forwarder(func) {
                forwards.insert(name, image_cstr(base, image_size, func)?);
            } else {
                exports.insert(name, base + func);
            }
        }
    }
    let tls_dir = match dir(9)? {
        (0, _) => None,
        (rva, _) => Some(base + rva),
    };
    if let Some(t) = tls_dir.filter(|_| !pe32) {
        // The program's TLS slot number: we give each program one block, slot 0.
        let at = u64::from_le_bytes(image_slice(base, image_size, t - base + 16, 8)?[..].try_into().unwrap());
        if at >= base && at + 4 <= base + image_size {
            image_slice(base, image_size, at - base, 4)?.copy_from_slice(&0u32.to_le_bytes());
        }
    }

    // Access rights: headers read-only, each section as it asks (always readable).
    paging::protect_user(pml4, base, headers_size.max(1), false, false);
    for (rva, span, write, exec) in protections {
        if span > 0 {
            paging::protect_user(pml4, base + rva, span, write, exec);
        }
    }

    Ok(Loaded {
        base,
        size: image_size,
        entry: base + entry_rva,
        stack_reserve: stack_reserve.clamp(64 * 1024, 64 * 1024 * 1024),
        imports,
        console: subsystem == 3,
        is_dll,
        exports,
        ordinals: by_ordinal,
        forwards,
        tls_dir,
    })
}
