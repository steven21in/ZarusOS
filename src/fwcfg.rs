//! Files the person who started an emulator (QEMU) hands to the system in it, with
//! `-fw_cfg name=opt/zarus/NAME,string=...`: settings for tests. There are none on a real
//! computer: the ports are only touched when the processor says that it is an emulated one.

use alloc::vec::Vec;
use x86_64::instructions::port::Port;

const SIGNATURE: u16 = 0;
const DIRECTORY: u16 = 0x19;
const LARGEST: usize = 64 << 10;

fn bytes(n: usize) -> Vec<u8> {
    let mut data = Port::<u8>::new(0x511);
    // SAFETY: QEMU's data port; reading it only moves on in the chosen file.
    (0..n).map(|_| unsafe { data.read() }).collect()
}

fn choose(what: u16) {
    // SAFETY: QEMU's port to choose a file with.
    unsafe { Port::<u16>::new(0x510).write(what) }
}

pub fn read(name: &str) -> Option<Vec<u8>> {
    static ONE: spin::Mutex<()> = spin::Mutex::new(());
    // (Bit 31: under a hypervisor. No real processor sets it.)
    if core::arch::x86_64::__cpuid(1).ecx >> 31 == 0 {
        return None;
    }
    let _one = ONE.lock();
    choose(SIGNATURE);
    if bytes(4) != b"QEMU" {
        return None;
    }
    choose(DIRECTORY);
    let n = u32::from_be_bytes(bytes(4).try_into().ok()?);
    for _ in 0..n.min(1000) {
        let e = bytes(64);
        let size = u32::from_be_bytes(e[..4].try_into().ok()?) as usize;
        if e[8..].split(|&b| b == 0).next() == Some(name.as_bytes()) {
            choose(u16::from_be_bytes([e[4], e[5]]));
            return (size <= LARGEST).then(|| bytes(size));
        }
    }
    None
}
