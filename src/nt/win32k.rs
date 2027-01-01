//! Windows and drawing for NT programs: the system calls of Wine's win32u.dll
//! (NtUser* / NtGdi*, numbers from 0x1000). In Wine these live in win32u.so on
//! the Unix side; here the kernel serves them, on the same window surfaces as
//! our own user32 (src/user/gui.rs).

use super::*;

type Handler = fn(&mut NtFrame) -> Status;

pub static HANDLERS: &[(&str, Handler)] = &[];
