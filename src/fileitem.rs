//! A file or folder as Files shows it: for the kernel (files.rs) and for FILES.EXE (apps/files).

use alloc::format;
use alloc::string::String;

#[derive(Clone)]
pub struct Item {
    pub name: String,
    pub dir: bool,
    pub size: u64,
    pub first: u32,
    /// Last change: FAT date (bits 15-9 year-1980, 8-5 month, 4-0 day) and time.
    pub date: u16,
    pub time: u16,
}

impl Item {
    /// "12 Mar 2026, 14:05", or "" if the entry has no date.
    pub fn when(&self) -> String {
        if self.date == 0 {
            return String::new();
        }
        let (h, min) = (self.time >> 11, (self.time >> 5) & 63);
        format!("{}, {}", self.day(), crate::prefs::time_text(h as u8, min as u8))
    }

    /// The day alone: "22 Dec 2026".
    pub fn day(&self) -> String {
        if self.date == 0 {
            return String::new();
        }
        let (y, m, d) = (1980 + (self.date >> 9) as u32, ((self.date >> 5) & 15) as u8, (self.date & 31) as u8);
        let day = crate::prefs::day_text(m, d);
        // "22 Dec 2026", but "22/12/2026".
        let sep = if day.contains('/') { '/' } else { ' ' };
        format!("{day}{sep}{y}")
    }

    /// Always "2026-12-22 14:05": later times sort after earlier ones.
    pub fn stamp(&self) -> String {
        if self.date == 0 {
            return String::new();
        }
        format!("{}-{:02}-{:02} {:02}:{:02}", 1980 + (self.date >> 9) as u32, (self.date >> 5) & 15, self.date & 31, self.time >> 11, (self.time >> 5) & 63)
    }

    /// The part after the last dot, lower case ("" for none and for folders).
    pub fn ext(&self) -> String {
        if self.dir {
            return String::new();
        }
        self.name.rsplit_once('.').map_or(String::new(), |(_, e)| e.to_lowercase())
    }

    /// What kind of file it is, in words.
    pub fn kind(&self) -> String {
        if self.dir {
            return String::from("Folder");
        }
        match self.ext().as_str() {
            "efi" => String::from("UEFI program"),
            "exe" => String::from("Windows program"),
            "dll" | "sys" => String::from("Windows system file"),
            "txt" | "log" | "md" => String::from("Text"),
            "ini" | "cfg" | "conf" | "inf" | "json" | "xml" | "nsh" => String::from("Settings text"),
            "bmp" => String::from("Bitmap picture"),
            "png" | "jpg" | "jpeg" | "gif" => String::from("Picture"),
            "ora" => String::from("Layered picture"),
            "msix" | "appx" => String::from("Windows program package"),
            "zip" | "cab" | "gz" | "7z" => String::from("Archive"),
            "bin" | "dat" => String::from("Data"),
            "" => String::from("File"),
            e => format!("{} file", e.to_uppercase()),
        }
    }
}

/// How folders are sorted: by name, date, type or size, and which way. Folders stay
/// first either way (as in Windows Explorer).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SortBy {
    Name,
    Date,
    Type,
    Size,
}

/// Can this file be installed (a .zip, .msix or .appx, or a setup program: an .exe
/// named like one, "HelloSetup.exe", "app-1.2-installer.exe")?
pub fn installable(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    n.ends_with(".zip") || n.ends_with(".msix") || n.ends_with(".appx") || (n.ends_with(".exe") && (n.contains("setup") || n.contains("install")))
}
