//! 32-bit Windows programs on Wine's WoW64 layer (wow64.dll, wow64cpu.dll, wow64win.dll
//! and Wine's 32-bit DLLs in \ZARUS\WINE\I386). The kernel plays the part of Wine's
//! unix side (dlls/ntdll/unix: virtual.c init_teb, env.c wow_peb, loader.c
//! load_wow64_ntdll, thread.c init_thread_stack, signal_x86_64.c the first context):
//! a 32-bit TEB 0x2000 after each 64-bit one, a 32-bit PEB and process parameters, the
//! 32-bit ntdll mapped beside the 64-bit one, and for each thread a "CPU area" holding
//! the 32-bit registers that wow64cpu.dll switches to. Everything a 32-bit program uses
//! lives in its low blocks (memory::frames::WOW_BLOCKS), below 4 GiB.

use super::*;
use crate::memory::{frames, paging};
use alloc::collections::BTreeMap;

/// Where the 32-bit TEB sits after the 64-bit one (Wine's teb_offset).
pub const TEB32_OFFSET: u64 = 0x2000;

/// A 32-bit program's extra state.
/// The unix-call handle the 32-bit ntdll is given (see map_ntdll32).
pub const WOW_NTDLL_HANDLE: u64 = 0x5757_0001;

#[derive(Clone, Copy, Default)]
pub struct Wow {
    pub peb32: u64,
    /// The 32-bit ntdll's RtlUserThreadStart: where every 32-bit thread begins.
    pub thread_start32: u64,
    /// The 32-bit ntdll's KiUserExceptionDispatcher: processor faults in 32-bit code go there.
    pub exc_dispatcher32: u64,
}

// Offsets from Wine 9.0's winternl.h (TEB32, PEB32, RTL_USER_PROCESS_PARAMETERS32,
// I386_CONTEXT, SYSTEM_DLL_INIT_BLOCK).
const TEB64_TLS_SLOTS: u64 = 0x1480;
const TEB64_WOW_OFFSET: u64 = 0x180C;
const TEB64_DEALLOC: u64 = 0x1478;
const I386_CONTEXT_SIZE: u64 = 0x2CC;
const CONTEXT_I386_ALL: u32 = 0x1_003F;

/// Is this file a 32-bit (x86) Windows program or DLL?
pub fn is_pe32(file: &[u8]) -> bool {
    let Some(pe) = file.get(0x3C..0x40).map(|b| u32::from_le_bytes(b.try_into().unwrap()) as usize) else { return false };
    file.get(pe..pe + 6).is_some_and(|h| &h[0..4] == b"PE\0\0" && h[4..6] == [0x4C, 0x01])
}

fn w(addr: u64, data: &[u8]) {
    crate::user::write_user(addr, data);
}
fn w32(addr: u64, v: u32) {
    w(addr, &v.to_le_bytes());
}
fn w64(addr: u64, v: u64) {
    w(addr, &v.to_le_bytes());
}

/// Make the calling program's address space a 32-bit one: its own low blocks, and
/// every allocation from now on in them (with the blocks the kernel needs held back).
pub fn setup_memory(pml4: u64) -> Result<(), &'static str> {
    paging::make_wow_space(pml4)?;
    let blocks: alloc::vec::Vec<u64> = (0..512u64).filter(|b| frames::wow_block(b * frames::WOW_BLOCK)).collect();
    let (lo, hi) = (blocks[0] * frames::WOW_BLOCK, (blocks[blocks.len() - 1] + 1) * frames::WOW_BLOCK);
    with_nt(|p| {
        p.mem.lo = lo;
        p.mem.hi = hi;
        // Holes (memory the firmware or the kernel keeps): never handed out.
        let mut b = lo / frames::WOW_BLOCK;
        while b < hi / frames::WOW_BLOCK {
            if !frames::wow_block(b * frames::WOW_BLOCK) {
                let start = b;
                while b < hi / frames::WOW_BLOCK && !frames::wow_block(b * frames::WOW_BLOCK) {
                    b += 1;
                }
                p.mem.add(start * frames::WOW_BLOCK, (b - start) * frames::WOW_BLOCK, 1, vm::MEM_PRIVATE, 0);
            } else {
                b += 1;
            }
        }
        p.wow = Some(Wow::default());
    })
    .ok_or("not an NT program")
}

/// Reserve and commit `size` bytes in the program's low blocks (top-down).
fn private(pml4: u64, size: u64) -> Option<u64> {
    let base = with_nt(|p| p.mem.claim(size, true, 4, vm::MEM_PRIVATE, 4)).flatten()?;
    if paging::map_user(pml4, base, size, true, false).is_err() {
        with_nt(|p| p.mem.areas.remove(&base));
        return None;
    }
    Some(base)
}

/// Map the 32-bit ntdll (WINE\I386\ntdll.dll) and tell both ntdlls about it through
/// their LdrSystemDllInitBlock. `nt64` = the 64-bit ntdll's exports.
pub fn map_ntdll32(pml4: u64, nt64: &BTreeMap<String, u64>) -> Result<(), String> {
    let path = alloc::format!("{}\\I386\\ntdll.dll", files::wine_dir());
    let data = crate::user::files::read_file(&path).ok().flatten().ok_or_else(|| alloc::format!("{path} isn't on the stick (run `zarus.py wine` again)"))?;
    let size = {
        let pe = u32::from_le_bytes(data[0x3C..0x40].try_into().unwrap()) as usize;
        (u32::from_le_bytes(data[pe + 24 + 56..pe + 24 + 60].try_into().unwrap()) as u64).next_multiple_of(4096)
    };
    let base = with_nt(|p| p.mem.find(size, true)).flatten().ok_or("no room for the 32-bit ntdll")?;
    let nt = crate::user::pe::load_with(&data, pml4, base, true, &mut |_, _| u64::MAX)?;
    files::set_header_base(pml4, nt.base, &data);
    with_nt(|p| {
        p.mem.add_image(nt.base, nt.size, &data);
        p.images.insert(nt.base, String::from("\\??\\C:\\windows\\syswow64\\ntdll.dll"));
    });
    let e = |n: &str| nt.exports.get(n).copied().unwrap_or(0);
    let block = *nt64.get("LdrSystemDllInitBlock").ok_or("the 64-bit ntdll has no LdrSystemDllInitBlock")?;
    let block32 = e("LdrSystemDllInitBlock");
    let mut b = alloc::vec![0u8; 0x60];
    let put = |b: &mut alloc::vec::Vec<u8>, o: usize, v: u64| b[o..o + 8].copy_from_slice(&v.to_le_bytes());
    put(&mut b, 0, 0x8C); // version (win10 2004 layout, 0x60 bytes)
    put(&mut b, 24, e("LdrInitializeThunk"));
    put(&mut b, 32, e("KiUserExceptionDispatcher"));
    put(&mut b, 40, e("KiUserApcDispatcher"));
    put(&mut b, 48, e("KiUserCallbackDispatcher"));
    put(&mut b, 56, e("RtlUserThreadStart"));
    put(&mut b, 64, e("RtlpQueryProcessDebugInformationRemote"));
    put(&mut b, 72, nt.base);
    put(&mut b, 80, block32);
    // (The 64-bit block's version field is the 64-bit ntdll's own: keep it.)
    w(block + 8, &b[8..]);
    if block32 != 0 {
        w(block32, &b);
    }
    // The 32-bit ntdll's calls into its Linux half arrive (through wow64cpu) with this
    // handle: super::calls::unix_call reads their arguments in the 32-bit layout.
    let h = e("__wine_unixlib_handle");
    if h != 0 {
        w(h, &WOW_NTDLL_HANDLE.to_le_bytes());
    }
    let start = e("RtlUserThreadStart");
    if start == 0 {
        return Err(String::from("the 32-bit ntdll has no RtlUserThreadStart"));
    }
    with_nt(|p| {
        if let Some(wow) = p.wow.as_mut() {
            wow.thread_start32 = start;
            wow.exc_dispatcher32 = e("KiUserExceptionDispatcher");
        }
    });
    Ok(())
}

fn unicode32(at: u64, buf: u64, bytes: usize) {
    w(at, &(bytes as u16).to_le_bytes());
    w(at + 2, &((bytes + 2) as u16).to_le_bytes());
    w32(at + 4, buf as u32);
}

/// The 32-bit PEB and process parameters (copies of the 64-bit ones' contents).
/// `strings` as for the 64-bit parameters: CurrentDirectory, DllPath, ImagePathName,
/// CommandLine, WindowTitle, Desktop, ShellInfo, RuntimeInfo; `env` = UTF-16 block.
#[allow(clippy::too_many_arguments)]
pub fn make_peb32(pml4: u64, peb32: u64, exe_base: u64, strings: &[String], env16: &[u8], std: [u64; 3], subsystem: u32, sub_ver: (u16, u16)) -> Result<u64, &'static str> {
    // (The page after it holds the debug channel list both ntdlls read.)
    let header = 0x2A4u64;
    let total = header + strings.iter().map(|s| s.len() as u64 * 2 + 2).sum::<u64>().next_multiple_of(8) + env16.len() as u64 + 16;
    let params = private(pml4, total.next_multiple_of(4096)).ok_or("out of memory")?;
    w32(params, total as u32); // MaximumLength
    w32(params + 4, total as u32); // Length
    w32(params + 8, 1); // normalized
    w32(params + 0x18, std[0] as u32);
    w32(params + 0x1C, std[1] as u32);
    w32(params + 0x20, std[2] as u32);
    let offsets = [0x24u64, 0x30, 0x38, 0x40, 0x70, 0x78, 0x80, 0x88];
    let mut at = params + header;
    for (s, off) in strings.iter().zip(offsets) {
        let text: alloc::vec::Vec<u8> = s.encode_utf16().flat_map(|c| c.to_le_bytes()).collect();
        if text.is_empty() {
            continue;
        }
        w(at, &text);
        w(at + text.len() as u64, &[0, 0]);
        unicode32(params + off, at, text.len());
        at += text.len() as u64 + 2;
    }
    at = at.next_multiple_of(8);
    w(at, env16);
    w32(params + 0x48, at as u32);
    w32(params + 0x290, env16.len() as u32);
    w32(params + 0x6C, 1); // wShowWindow
    // PEB32 (fields as Wine's env.c copies them).
    w32(peb32 + 8, exe_base as u32);
    w32(peb32 + 16, params as u32);
    w32(peb32 + 100, crate::smp::online() as u32);
    w64(peb32 + 112, 0xFFFF_E86D_079B_8000); // CriticalSectionTimeout: -30 days
    w32(peb32 + 120, 0x10_0000);
    w32(peb32 + 124, 0x1000);
    w32(peb32 + 128, 0x1_0000);
    w32(peb32 + 132, 0x1000);
    w32(peb32 + 164, 10);
    w32(peb32 + 168, 0);
    w(peb32 + 172, &19045u16.to_le_bytes());
    w32(peb32 + 176, 2);
    w32(peb32 + 180, subsystem);
    w32(peb32 + 184, sub_ver.0 as u32);
    w32(peb32 + 188, sub_ver.1 as u32);
    w32(peb32 + 192, ((1u64 << crate::smp::online()) - 1) as u32);
    w32(peb32 + 468, 1);
    with_nt(|p| {
        if let Some(wow) = p.wow.as_mut() {
            wow.peb32 = peb32;
        }
    });
    Ok(peb32)
}

/// Copy the 64-bit PEB's ApiSetMap into the 32-bit one (both point at the same map).
pub fn set_apiset(peb32: u64, map: u64) {
    if map >> 32 == 0 {
        w32(peb32 + 56, map as u32);
    }
}

/// A 32-bit program's thread: the 64-bit TEB at `teb` is set up (process::init_teb)
/// with the 64-bit stack `stack64 .. stack64 + size64`. Adds the 32-bit TEB, a 32-bit
/// stack of `reserve32` bytes, and the CPU area at the top of the 64-bit stack with
/// the first 32-bit registers: RtlUserThreadStart32(entry, arg) via EAX/EBX.
/// Returns the new top of the 64-bit stack (just below the CPU area).
pub fn init_thread(pml4: u64, teb: u64, stack64: u64, size64: u64, pid: u64, tid: u64, entry: u64, arg: u64, reserve32: u64) -> Result<u64, &'static str> {
    let wow = with_nt(|p| p.wow).flatten().ok_or("not a 32-bit program")?;
    // At least 1 MiB, like Wine: the 32-bit ntdll clears 960 KiB below its first frame.
    let reserve32 = reserve32.clamp(1 << 20, 64 << 20).next_multiple_of(65536);
    let stack32 = private(pml4, reserve32).ok_or("out of memory")?;
    let top32 = stack32 + reserve32;
    // CPU area: WOW64_CPURESERVED {Flags, Machine}, then the I386_CONTEXT.
    let cpusize = 4 + ((I386_CONTEXT_SIZE + 7) & !7) + 8;
    let cpu = (stack64 + size64 - cpusize) & !15;
    w(cpu, &0u16.to_le_bytes());
    w(cpu + 2, &0x14Cu16.to_le_bytes());
    let mut c = alloc::vec![0u8; I386_CONTEXT_SIZE as usize];
    let put = |c: &mut alloc::vec::Vec<u8>, o: usize, v: u32| c[o..o + 4].copy_from_slice(&v.to_le_bytes());
    put(&mut c, 0, CONTEXT_I386_ALL);
    put(&mut c, 28, 0x27F); // FloatSave.ControlWord
    put(&mut c, 140, crate::gdt::USER_DATA as u32); // SegGs
    put(&mut c, 144, crate::gdt::USER_FS32 as u32); // SegFs
    put(&mut c, 148, crate::gdt::USER_DATA as u32); // SegEs
    put(&mut c, 152, crate::gdt::USER_DATA as u32); // SegDs
    put(&mut c, 164, arg as u32); // Ebx
    put(&mut c, 176, entry as u32); // Eax
    put(&mut c, 184, wow.thread_start32 as u32); // Eip
    put(&mut c, 188, crate::gdt::USER_CODE32 as u32); // SegCs
    put(&mut c, 192, 0x202); // EFlags
    put(&mut c, 196, (top32 - 16) as u32); // Esp
    put(&mut c, 200, crate::gdt::USER_DATA as u32); // SegSs
    put(&mut c, 204, 0x27F); // ExtendedRegisters (XSAVE_FORMAT): ControlWord
    put(&mut c, 204 + 24, 0x1F80); // MxCsr
    put(&mut c, 204 + 28, 0xFFFF); // MxCsr_Mask
    w(cpu + 4, &c);
    // 64-bit TEB: its stack ends at the CPU area, which TlsSlots[1] points at.
    w64(teb + 0x08, cpu);
    w64(teb + 0x10, stack64);
    w64(teb + TEB64_DEALLOC, stack64);
    w64(teb + TEB64_TLS_SLOTS + 8, cpu);
    w32(teb + TEB64_WOW_OFFSET, TEB32_OFFSET as u32);
    // 32-bit TEB (Wine's init_teb).
    let t = teb + TEB32_OFFSET;
    w32(t, u32::MAX); // ExceptionList
    w32(t + 4, top32 as u32); // StackBase
    w32(t + 8, stack32 as u32); // StackLimit
    w32(t + 0x18, t as u32); // Self
    w32(t + 0x20, pid as u32);
    w32(t + 0x24, tid as u32);
    w32(t + 0x30, wow.peb32 as u32);
    w32(t + 0x1A8, (t + 0x184) as u32); // ActivationContextStackPointer
    w32(t + 0x188, (t + 0x188) as u32); // its FrameListCache: empty list
    w32(t + 0x18C, (t + 0x188) as u32);
    w(t + 0xBF8, &0u16.to_le_bytes());
    w(t + 0xBFA, &0x20Au16.to_le_bytes());
    w32(t + 0xBFC, (t + 0xC00) as u32);
    w32(t + 0xE0C, stack32 as u32); // DeallocationStack
    w32(t + 0xF70, teb as u32); // GdiBatchCount: the 64-bit TEB
    w32(t + 0xFDC, (TEB32_OFFSET as i32).wrapping_neg() as u32); // WowTebOffset
    Ok(cpu)
}

/// The CPU area of thread `tid` (TEB64.TlsSlots[1]): 0 when it has none.
fn cpu_area(tid: u64) -> u64 {
    let teb = super::thread::teb_of(tid);
    if teb == 0 {
        return 0;
    }
    crate::user::read_u64(teb + TEB64_TLS_SLOTS + 8).unwrap_or(0)
}

/// A 32-bit thread's registers (I386_CONTEXT), as wow64 keeps them.
pub fn get_context(tid: u64) -> Option<alloc::vec::Vec<u8>> {
    let cpu = cpu_area(tid);
    if cpu == 0 {
        return None;
    }
    let mut c = crate::user::read_user(cpu + 4, I386_CONTEXT_SIZE)?;
    c[0..4].copy_from_slice(&CONTEXT_I386_ALL.to_le_bytes());
    Some(c)
}

/// Set a 32-bit thread's registers (the groups `ContextFlags` names), as Wine's
/// set_thread_wow64_context does; changed control registers make wow64cpu reload them
/// all (WOW64_CPURESERVED_FLAG_RESET_STATE).
pub fn set_context(tid: u64, new: &[u8]) -> bool {
    let cpu = cpu_area(tid);
    if cpu == 0 || new.len() < 4 {
        return false;
    }
    let Some(mut c) = crate::user::read_user(cpu + 4, I386_CONTEXT_SIZE) else { return false };
    let flags = u32::from_le_bytes(new[0..4].try_into().unwrap());
    let copy = |c: &mut alloc::vec::Vec<u8>, from: usize, to: usize| {
        let to = to.min(new.len());
        if from < to {
            c[from..to].copy_from_slice(&new[from..to]);
        }
    };
    let put = |c: &mut alloc::vec::Vec<u8>, o: usize, v: u32| c[o..o + 4].copy_from_slice(&v.to_le_bytes());
    if flags & 0x1_0002 == 0x1_0002 {
        copy(&mut c, 0x9C, 0xB4); // Edi Esi Ebx Edx Ecx Eax
    }
    if flags & 0x1_0001 == 0x1_0001 {
        copy(&mut c, 0xB4, 0xBC); // Ebp Eip
        copy(&mut c, 0xC0, 0xC8); // EFlags Esp
        put(&mut c, 0xBC, crate::gdt::USER_CODE32 as u32);
        put(&mut c, 0xC8, crate::gdt::USER_DATA as u32);
        let f = crate::user::read_user(cpu, 2).map_or(0, |b| u16::from_le_bytes([b[0], b[1]]));
        w(cpu, &(f | 1).to_le_bytes());
    }
    if flags & 0x1_0004 == 0x1_0004 {
        put(&mut c, 0x8C, crate::gdt::USER_DATA as u32);
        put(&mut c, 0x90, crate::gdt::USER_FS32 as u32);
        put(&mut c, 0x94, crate::gdt::USER_DATA as u32);
        put(&mut c, 0x98, crate::gdt::USER_DATA as u32);
    }
    if flags & 0x1_0008 == 0x1_0008 {
        copy(&mut c, 0x1C, 0x8C); // FloatSave
    }
    if flags & 0x1_0010 == 0x1_0010 {
        copy(&mut c, 0x04, 0x1C); // debug registers (kept, not used)
    }
    if flags & 0x1_0020 == 0x1_0020 {
        copy(&mut c, 0xCC, 0x2CC); // ExtendedRegisters
    }
    put(&mut c, 0, CONTEXT_I386_ALL);
    w(cpu + 4, &c);
    true
}

/// Does a new thread of a 32-bit program start in 32-bit code? Threads that our
/// 64-bit win32u.dll starts (its window server's timer thread: in Wine a Unix
/// thread) start in a 64-bit DLL and stay 64-bit. Anything not in a 64-bit image
/// (32-bit DLLs, code the program made itself) counts as 32-bit.
pub fn starts_32bit(start: u64) -> bool {
    let Some(base) = with_nt(|p| p.mem.area_of(start).filter(|a| a.kind == vm::MEM_IMAGE).map(|a| a.base)).flatten() else {
        return true;
    };
    let Some(nt) = read_u32(base + 0x3C) else { return true };
    // Optional header magic: 0x20B = PE32+ (64-bit).
    read_u32(base + nt as u64 + 0x18).map(|m| m as u16 != 0x20B).unwrap_or(true)
}
