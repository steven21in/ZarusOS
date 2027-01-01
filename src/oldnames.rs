//! Moving disks over from names the system had once. None here: nobody has such a disk.

use alloc::string::String;
use uefi::proto::media::file::Directory;

use crate::fat::Volume;

pub fn system_folder(_: &mut Directory) -> &'static str {
    crate::sysfiles::DIR
}

pub fn started_from(_: &mut Directory) {}

pub fn pending() -> bool {
    false
}

pub fn is_label(_: &str) -> bool {
    false
}

pub fn entry() -> Option<&'static str> {
    None
}

pub fn new_name(_: &str, _: impl Fn(&str) -> bool) -> Option<&'static str> {
    None
}

pub fn addresses(text: String) -> String {
    text
}

pub fn shortcuts(text: &str) -> String {
    String::from(text)
}

pub fn move_over(_: Result<Volume, String>, _: impl Fn(&Volume) -> Result<(), String>) {}

pub fn folders(_: &Volume) -> Result<(), String> {
    Ok(())
}
