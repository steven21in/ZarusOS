//! Locks on the browser engine's helper programs. The engine (Chromium) opens each
//! site in a program of its own, its pages' scripts included: if a page takes such a
//! program over, this is what stands between it and everything else.
//!
//! The kernel picks the lock when the browser starts a helper, from the helper's
//! command line (`--type=...`, which the browser writes), and it stays for the helper's
//! life. Windows' Chromium builds its sandbox from restricted tokens and patched
//! system calls; here the kernel itself says no, so there is nothing in the program
//! to patch back.
//!
//! - every helper: only the calls in CALLS, and only on itself. No other programs (not
//!   to start, open, read or stop), no named pipes but its own, no windows, no registry changes,
//!   and never a question to the person.
//! - Page (drawing pages, running their scripts, decoding pictures): no files but the
//!   engine's own and Wine's DLLs, to read; no internet.
//! - Drawing (`--type=gpu-process`, which puts the pages together): like Page, and the 3D
//!   driver's device (\\.\ZarusGpu), which a page's own program never gets.
//! - Service (storage, sound): the browser's private folder too.
//! - Network: that and the internet.
//!
//! What a helper needs beyond that, the browser hands it: pipes, shared memory, open
//! files.

use super::*;

#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum Lock {
    #[default]
    None,
    Page,
    Drawing,
    Service,
    Network,
}

/// The folder of an engine that is tried out; the helpers of a program from there are locked,
/// as the browser's own are. (Other programs built on Chromium may
/// let their pages use files; they would break.)
const TRIED: &str = "apps\\engine";

/// The lock for a program that one with folder `app_dir` starts with `command`.
pub fn for_child(app_dir: &str, command: &str) -> Lock {
    if !app_dir.eq_ignore_ascii_case(TRIED) && !crate::user::web::is_engine_folder(app_dir) {
        return Lock::None;
    }
    let mut lock = Lock::None;
    for a in command.split([' ', '"']) {
        lock = match a.strip_prefix("--type=") {
            Some("utility") if lock == Lock::None => Lock::Service,
            Some("gpu-process") => return Lock::Drawing,
            Some(_) => return Lock::Page, // a page, anything new
            None if lock == Lock::Service && a == "--utility-sub-type=network.mojom.NetworkService" => Lock::Network,
            None => lock,
        };
    }
    lock
}

/// The calling program's lock.
pub fn mine() -> Lock {
    with_nt(|p| p.lock).unwrap_or_default()
}

/// What a locked program may ask of the kernel. Kept in order (binary search).
const CALLS: &[&str] = &[
    "NtAddAtom",
    "NtAlertThreadByThreadId",
    "NtAllocateLocallyUniqueId",
    "NtAllocateVirtualMemory",
    "NtAllocateVirtualMemoryEx",
    "NtAreMappedFilesTheSame",
    "NtCallbackReturn",
    "NtCancelIoFile",
    "NtCancelIoFileEx",
    "NtCancelSynchronousIoFile",
    "NtClearEvent",
    "NtClose",
    "NtContinue",
    "NtCreateEvent",
    "NtCreateFile",
    "NtCreateIoCompletion",
    "NtCreateKey",
    "NtCreateKeyedEvent",
    "NtCreateMutant",
    "NtCreateNamedPipeFile",
    "NtCreateSection",
    "NtCreateSemaphore",
    "NtCreateThreadEx",
    "NtDelayExecution",
    "NtDeviceIoControlFile",
    "NtDuplicateObject",
    "NtDuplicateToken",
    "NtEnumerateKey",
    "NtEnumerateValueKey",
    "NtFindAtom",
    "NtFlushBuffersFile",
    "NtFlushInstructionCache",
    "NtFlushProcessWriteBuffers",
    "NtFlushVirtualMemory",
    "NtFreeVirtualMemory",
    "NtFsControlFile",
    "NtGetCurrentProcessorNumber",
    "NtGetNlsSectionPtr",
    "NtInitializeNlsFiles",
    "NtIsProcessInJob",
    "NtLockFile",
    "NtMapViewOfSection",
    "NtMapViewOfSectionEx",
    "NtNotifyChangeKey",
    "NtOpenDirectoryObject",
    "NtOpenFile",
    "NtOpenKey",
    "NtOpenKeyEx",
    "NtOpenProcess",
    "NtOpenProcessToken",
    "NtOpenProcessTokenEx",
    "NtOpenSection",
    "NtOpenSymbolicLinkObject",
    "NtOpenThreadToken",
    "NtOpenThreadTokenEx",
    "NtPowerInformation",
    "NtProtectVirtualMemory",
    "NtQueryAttributesFile",
    "NtQueryDefaultLocale",
    "NtQueryDefaultUILanguage",
    "NtQueryDirectoryFile",
    "NtQueryFullAttributesFile",
    "NtQueryInformationAtom",
    "NtQueryInformationFile",
    "NtQueryInformationJobObject",
    "NtQueryInformationProcess",
    "NtQueryInformationThread",
    "NtQueryInformationToken",
    "NtQueryInstallUILanguage",
    "NtQueryKey",
    "NtQueryLicenseValue",
    "NtQueryObject",
    "NtQueryPerformanceCounter",
    "NtQuerySection",
    "NtQuerySystemInformation",
    "NtQuerySystemInformationEx",
    "NtQuerySystemTime",
    "NtQueryValueKey",
    "NtQueryVirtualMemory",
    "NtQueryVolumeInformationFile",
    "NtRaiseException",
    "NtReadFile",
    "NtReadVirtualMemory",
    "NtReleaseKeyedEvent",
    "NtReleaseMutant",
    "NtReleaseSemaphore",
    "NtRemoveIoCompletion",
    "NtRemoveIoCompletionEx",
    "NtResetEvent",
    "NtResumeThread",
    "NtSetEvent",
    "NtSetEventBoostPriority",
    "NtSetInformationFile",
    "NtSetInformationObject",
    "NtSetInformationProcess",
    "NtSetInformationThread",
    "NtSetInformationVirtualMemory",
    "NtSetIoCompletion",
    "NtSuspendThread",
    "NtTerminateProcess",
    "NtTerminateThread",
    "NtTestAlert",
    "NtTraceControl",
    "NtUnlockFile",
    "NtUnmapViewOfSection",
    "NtUnmapViewOfSectionEx",
    "NtWaitForAlertByThreadId",
    "NtWaitForKeyedEvent",
    "NtWaitForMultipleObjects",
    "NtWaitForSingleObject",
    "NtWriteFile",
    "NtWriteVirtualMemory",
    "NtYieldExecution",
];

/// May the calling program, which has lock `lock`, make call `name`?
pub fn allows(lock: Lock, name: &str, f: &NtFrame) -> bool {
    if lock == Lock::None {
        return true;
    }
    if CALLS.binary_search(&name).is_err() {
        return refused(name);
    }
    // Calls that name a program (or a thread) must name the caller or one of its own.
    let process = match name {
        "NtAllocateVirtualMemory" | "NtAllocateVirtualMemoryEx" | "NtFreeVirtualMemory" | "NtProtectVirtualMemory" | "NtQueryVirtualMemory" | "NtFlushVirtualMemory" | "NtReadVirtualMemory"
        | "NtWriteVirtualMemory" | "NtUnmapViewOfSection" | "NtUnmapViewOfSectionEx" | "NtFlushInstructionCache" | "NtSetInformationVirtualMemory" | "NtSetInformationProcess" => 0,
        "NtMapViewOfSection" | "NtMapViewOfSectionEx" => 1,
        "NtCreateThreadEx" => 3,
        "NtTerminateProcess" if arg(f, 0) != 0 => 0,
        "NtDuplicateObject" => {
            // Both ends. (Handing something to the browser goes through the pipe to it.)
            if arg(f, 2) != 0 && !own_process(arg(f, 2)) {
                return refused(name);
            }
            0
        }
        "NtOpenProcess" => {
            return read_u64(arg(f, 3)) == Some(crate::user::current_pid()) || refused(name);
        }
        "NtSuspendThread" | "NtResumeThread" | "NtTerminateThread" | "NtSetInformationThread" => {
            return !matches!(object(arg(f, 0)), Some(Object::ChildThread(_))) || refused(name);
        }
        _ => return true,
    };
    own_process(arg(f, process)) || refused(name)
}

fn own_process(h: u64) -> bool {
    is_current_process(h) || matches!(object(h), Some(Object::Process))
}

/// Say (the first few times) what a locked program was refused.
pub fn refused(what: &str) -> bool {
    let show = with_nt(|p| {
        p.refusals += 1;
        p.refusals <= 12
    });
    if show == Some(true) {
        crate::cprint!(crate::framebuffer::colors::DIM, "  [lock] {}: {what} refused\n", crate::user::current_pid());
    }
    false
}

/// Of the window calls (user::gui::FUNCS), a locked program gets the ones that only
/// tell it about the screen and the font: user32 asks as it loads.
pub fn allows_gui(lock: Lock, name: &str) -> bool {
    lock == Lock::None || matches!(name, "LzGuiScreen" | "LzGuiDpi" | "LzGuiFont") || refused(name)
}

/// Where a locked program finds file `inside` (without "C:\"), not one of Wine's:
/// only the engine's own folder, to read, and for a service the browser's private one.
pub fn file(lock: Lock, inside: &str, writing: bool) -> Option<String> {
    if inside.split('\\').any(|p| p == ".." || p == ".") {
        return None;
    }
    let own = crate::user::with_process(|p| p.app_dir.clone()).unwrap_or_default();
    let in_own = inside.len() >= own.len() && inside.is_char_boundary(own.len()) && inside[..own.len()].eq_ignore_ascii_case(&own) && matches!(inside.as_bytes().get(own.len()), None | Some(b'\\'));
    if in_own {
        return (!writing).then(|| String::from(inside));
    }
    if matches!(lock, Lock::Page | Lock::Drawing) {
        return None;
    }
    let jail = crate::user::sandbox::private_folder()?;
    Some(if inside.is_empty() { jail } else { alloc::format!("{jail}\\{inside}") })
}
