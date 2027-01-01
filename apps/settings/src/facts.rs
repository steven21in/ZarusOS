// What the pages of Settings ask the kernel, part by part of it (src/...). `mod wifi
// (crate::wifi)` holds the names the program uses and where the kernel has them. The macro
// makes two things of it: in the program (kernel.rs) calls and copies under the same names,
// in the kernel (src/user/settingscalls.rs) the answers.
//
// These only look, or start a look at something slow; what changes anything goes the way of
// a tap, and the kernel decides (src/settings.rs).

parts! {
    mod accounts (crate::accounts) also {
        fixed { COLORS: crate::framebuffer::Color }
    }
    mod advanced (crate::advanced) also {
        fn get(k: usize) -> u8;
        fn is_usual(k: usize) -> bool;
    }
    mod avscan (crate::avscan) also {
        dials { GENERATION: AtomicU64, NOTIFY: AtomicU8 }
        struct Event { ev: crate::avscan::Ev, at: u64 }
        struct Progress { kind: crate::avscan::Kind, counting: bool, files: u64, bytes: u64, done_files: u64, done_bytes: u64, found: u64, now: String }
        fn events() -> Vec<crate::avscan::Event>;
        fn last_scan() -> Option<crate::avscan::Event>;
        fn progress() -> Option<crate::avscan::Progress>;
        fn top_folders() -> Vec<String>;
    }
    mod battery (crate::battery) also {
        struct State { percent: u8, ac: bool, current: i16, remaining: u16, full: u16, full_flag: bool }
        fn design() -> Option<u16>;
        fn state() -> Option<crate::battery::State>;
        fn voltage() -> Option<u16>;
    }
    mod bluetooth (crate::bluetooth) {
        struct BtOptions { auto: bool, alias: String, delay_ms: u64, every_ms: u64, speed: i32, tap: bool, natural: bool }
        struct Nearby { addr: [u8; 6], le: bool, name: String, kind: &'static str, rssi: i32 }
        struct PairedDevice {
            name: String, own_name: String, addr: String, addr_kind: &'static str, key_bits: u8, connected: bool, connected_ms: u64,
            interval_us: u32, latency: u16, timeout_ms: u32, key_reports: u64, pointer_reports: u64, touchpad: bool,
            last_key_ago_ms: Option<u64>, rssi: Option<i32>, rssi_hist: Vec<i8>, battery: Option<u8>, maker: String, model: String,
            firmware: String, auto: bool
        }
        fn bt_options() -> crate::bluetooth::BtOptions;
        fn busy_now() -> bool;
        fn chip_lines() -> Vec<String>;
        fn device() -> Option<crate::bluetooth::PairedDevice>;
        fn held() -> bool;
        fn keyboard_connected() -> bool;
        fn nearby() -> (Vec<crate::bluetooth::Nearby>, Option<u64>);
        fn refresh() -> ();
        fn running() -> bool;
    }
    mod speaker (crate::bluetooth::speaker) {
        struct Speaker { addr: [u8; 6], name: String, connected: bool, connecting: bool, playing: bool, takes: String }
        fn speakers() -> Vec<Speaker>;
    }
    mod bootdev (crate::bootdev) {
        fn booted() -> (bool, Option<[u8; 16]>);
    }
    mod camera (crate::camera) {
        fn live_running() -> bool;
    }
    mod cleanup (crate::cleanup) also {
        fixed { JUNK: &'static str, KINDS: &'static str }
        struct Report { kinds: [u64; 5], biggest: Vec<(String, u64)>, junk: [(u64, usize); 4] }
        fn busy() -> bool;
        fn report() -> Option<crate::cleanup::Report>;
        fn start() -> ();
        fn ticked(k: usize) -> bool;
    }
    mod disks (crate::disks) {
        fn booted_from_ssd() -> bool;
    }
    mod face (crate::face) also {
        dials { DEBUG: AtomicBool }
        fixed { SETUP_STEPS: &'static str }
        struct Opts { strict: u8, limit: u32, depth: bool, facing: bool, lock_screen: bool, welcome: bool, learn_good: bool, learn_pin: bool, mirror: bool }
        struct Attempt { at: u64, who: Option<u8>, score: f32, looks: u8, ms: u32, check: bool, why: &'static str }
        struct Fit { near: f32, facing: f32, off: f32, dx: i8, ok: bool, hint: &'static str }
        fn attempts() -> Vec<crate::face::Attempt>;
        fn enrolled() -> Option<usize>;
        fn enrolled_in(slot: u8) -> Option<usize>;
        fn looks() -> Option<(usize, usize)>;
        fn looks_in(slot: u8) -> Option<(usize, usize)>;
        fn max_looks() -> usize;
        fn models_ready() -> bool;
        fn opts() -> crate::face::Opts;
        fn outcome() -> Option<(String, bool, u64)>;
        fn progress() -> (usize, usize, usize);
        fn signed_in_slot() -> u8;
        fn task() -> u8;
        fn times() -> (u32, u32);
    }
    mod files (crate::files) {
        fn ensure_locations() -> ();
        fn size_text(n: u64) -> String;
    }
    mod firewall (crate::firewall) also {
        dials { BLOCKED_IN: AtomicU64, BLOCKED_OUT: AtomicU64, TRACKERS_BLOCKED: AtomicU64, GENERATION: AtomicU32 }
        struct AppNet { app: String, mode: crate::firewall::AppMode, hosts: Vec<String>, bytes: u64, attempts: u32, blocked: u32 }
        struct Conn { id: u64, app: String, host: String, ip: [u8; 4], port: u16, proto: crate::firewall::Proto, state: &'static str, tx: u64, rx: u64, secs: u32 }
        struct Event { at: (u16, u16), app: String, what: String, blocked: bool }
        struct Feed { name: &'static str, source: String, updated: String, entries: usize, ok: bool }
        struct Rule {
            allow: bool, app: String, dir: crate::firewall::Dir, host: String, ports: Option<(u16, u16)>, proto: crate::firewall::Proto,
            hours: Option<(u16, u16)>, expires: crate::firewall::Expiry, hits: u64
        }
        enum Dir { Out, In, Both }
        enum Mode { Allow, Ask, Lockdown }
        enum Opt { Trackers, Malware, Stealth, BlockLan, BlockBareIp }
        enum Profile { Trusted, Public }
        enum Proto { Any, Tcp, Udp }
        fn apps() -> Vec<crate::firewall::AppNet>;
        fn blocking_new() -> bool;
        fn connections() -> Vec<crate::firewall::Conn>;
        fn events() -> Vec<crate::firewall::Event>;
        fn feeds() -> Vec<crate::firewall::Feed>;
        fn hourly() -> [u32; 24];
        fn mode() -> crate::firewall::Mode;
        fn notify_on() -> bool;
        fn option(o: crate::firewall::Opt) -> bool;
        fn profile() -> (String, crate::firewall::Profile);
        fn rules() -> Vec<crate::firewall::Rule>;
        fn threat_summary() -> String;
        fn tracker_count() -> usize;
    }
    mod gpu (crate::gpu) {
        fn can_tint() -> bool;
    }
    mod uses (crate::gpu::uses) also {
        fixed { USES: (&'static str, &'static str) }
        fn active(k: usize) -> bool;
        fn state(k: usize) -> &'static str;
        fn wanted(k: usize) -> bool;
    }
    mod idle (crate::idle) {
        fixed { DIM_STEPS: u32, GRACE_STEPS: u32, SLEEP_STEPS: u32 }
        enum Timer { Dim, Battery, Plugged, Grace }
        fn describe(secs: u32) -> String;
        fn get(t: crate::idle::Timer) -> u32;
        fn low_power() -> bool;
    }
    mod inet (crate::inet) {
        enum Iface { Usb, Wifi }
        fn address(iface: crate::inet::Iface) -> Option<[u8; 4]>;
    }
    mod install (crate::install) {
        dials { GENERATION: AtomicU32 }
        enum State { Ok, Installing, Incomplete }
    }
    mod ish (crate::ish) {
        fn values(usage: u16) -> Option<Vec<i64>>;
    }
    mod malscan (crate::malscan) also {
        dials { ON: AtomicU8 }
        struct Threat { name: &'static str, sha256: [u8; 32], rule: Option<String> }
        struct Blocked { path: String, threat: crate::malscan::Threat, at: u64, scan: bool }
        fn checked() -> u64;
        fn history() -> Vec<crate::malscan::Blocked>;
        fn describe(label: &str) -> String;
        fn feed() -> crate::firewall::Feed;
        fn feeds() -> [crate::firewall::Feed; 2];
        fn root_count() -> Option<usize>;
    }
    mod listsync (crate::listsync) {
        dials { DAILY: AtomicU8 }
    }
    mod net (crate::net) {
        fn lists_status() -> (bool, String, bool);
    }
    mod nettime (crate::nettime) {
        dials { AUTO: AtomicU8 }
        fn status() -> String;
    }
    mod notices (crate::notices) also {
        fixed { SHOWS: &'static str, SOURCES: crate::notices::Source }
        struct Source { key: &'static str, name: &'static str, about: &'static str, icon: usize, color: (u8, u8, u8), warning: bool }
        fn sent(k: usize) -> u32;
        fn sent_all() -> u32;
        fn shows(k: usize) -> u8;
        fn sound(k: usize) -> bool;
        fn text(k: usize) -> String;
        fn tune(k: usize) -> usize;
    }
    mod nvme (crate::nvme) also {
        struct Fence { first: u64, last: u64, guid: [u8; 16] }
        struct Partition { number: u32, name: String, kind: &'static str, first: u64, last: u64, format: &'static str, guid: [u8; 16], label: String }
        fn block_size() -> usize;
        fn our_partition() -> Option<crate::nvme::Fence>;
        fn partitions() -> Result<Vec<crate::nvme::Partition>, String>;
    }
    mod photos (crate::photos) {
        fixed { KEEP_CHOICES: u16 }
        struct SignOpts { on: bool, tries: u8, keep_days: u16, ir: bool }
        fn sign_opts() -> crate::photos::SignOpts;
        fn today() -> Option<u32>;
        fn when(day: u32, minute: u16) -> String;
    }
    mod power (crate::power) {
        dials { STOP_USB_IN_SLEEP: AtomicBool }
        fn aspm() -> Option<bool>;
        fn brightness() -> Option<u32>;
        fn deep_idle() -> Option<bool>;
        fn meter_present() -> bool;
    }
    mod prefs (crate::prefs) {
        dials {
            CLOCK12: AtomicU8, DATE: AtomicU8, LOCK_BATTERY: AtomicU8, LOCK_STYLE: AtomicU8, LOCK_WIFI: AtomicU8, NIGHT: AtomicU8,
            NIGHT_FROM: AtomicU8, NIGHT_HOURS: AtomicU8, NIGHT_UNTIL: AtomicU8, NIGHT_WARMTH: AtomicU8
        }
        fixed { FROM: u8, UNTIL: u8 }
        fn day_text(month: u8, day: u8) -> String;
        fn message() -> String;
        fn time_text(h: u8, m: u8) -> String;
        fn warm_now() -> bool;
    }
    mod privacy (crate::privacy) also {
        dials { DOT: AtomicBool, GENERATION: AtomicU32 }
        fixed { DEVICES: &'static str, MODES: &'static str }
        struct App { app: String, dev: u8, mode: u8, count: u32, last: (u16, u16) }
        struct Event { app: String, dev: u8, at: (u16, u16), secs: u32, outcome: u8 }
        fn apps(dev: u8) -> Vec<crate::privacy::App>;
        fn duration(secs: u32) -> String;
        fn history() -> Vec<crate::privacy::Event>;
        fn mode(app: &str, dev: u8) -> u8;
        fn when(at: (u16, u16)) -> String;
    }
    mod ransom (crate::ransom) {
        dials { STOPPED: AtomicU32 }
        fn folder_list() -> String;
        fn on() -> bool;
    }
    mod signins (crate::signins) also {
        struct Entry { day: u32, minute: u16, how: crate::signins::How, who: String }
        enum How { Face, Pin, Button, WrongPin, WrongFace }
        fn list() -> Vec<crate::signins::Entry>;
    }
    mod sound (crate::sound) {
        dials { CHIME: AtomicU8, MUTED: AtomicU8, MIC_LEVEL: AtomicU8 }
        struct Chip { name: String, headphones: bool, microphone: bool }
        fn chip() -> Option<crate::sound::Chip>;
        fn health() -> &'static str;
        fn loudest() -> u8;
        fn problem() -> Option<String>;
        fn volume() -> u8;
    }
    mod ssdinstall (crate::ssdinstall) also {
        fn stage() -> crate::ssdinstall::Stage;
        fn working() -> bool;
    }
    mod swap (crate::swap) {
        fn usage() -> Option<(u64, u64)>;
    }
    mod sysupdate (crate::sysupdate) also {
        dials { LOOK: AtomicU8, NIGHT: AtomicU8 }
        struct Now {
            stage: crate::sysupdate::Stage, new: Option<alloc::sync::Arc<crate::sysupdate::Release>>, size: Option<u64>, failed: Option<String>,
            looked: String, error: Option<String>
        }
        fn now() -> crate::sysupdate::Now;
        fn open() -> bool;
        fn waits() -> bool;
    }
    mod theme (crate::theme) also {
        dials { ACCENT: AtomicU8, FONT: AtomicU8, ICONS: AtomicU8, LOOK: AtomicU8 }
        fixed { ACCENTS: (&'static str, crate::framebuffer::Color), FONTS: (&'static str, &'static str), LOOKS: &'static str, STYLES: &'static str, THEMES: crate::theme::Theme }
        struct Theme { name: &'static str, wallpaper: u8, accent: u8, font: u8, icons: u8, look: u8 }
        fn now() -> Option<usize>;
    }
    mod touch (crate::touch) also {
        fn health() -> &'static str;
    }
    mod tunes (crate::tunes) {
        fixed { TUNES: crate::tunes::Tune }
        struct Tune { key: &'static str, name: &'static str }
    }
    mod typing (crate::typing) {
        dials { CORRECT: AtomicU8, LEARN: AtomicU8, SUGGEST: AtomicU8 }
        fn learned() -> usize;
    }
    mod version (crate::version) {
        struct Release { version: &'static str, date: &'static str, changes: Vec<(crate::version::Kind, &'static str)> }
        enum Kind { New, Better, Fixed }
        fn releases() -> Vec<crate::version::Release>;
    }
    mod wallpaper (crate::wallpaper) also {
        dials { CHOICE: AtomicU8, DAILY: AtomicU8, FIT: AtomicU8, LOCK: AtomicU8 }
        fixed { COLORS: (&'static str, crate::framebuffer::Color), NAMES: &'static str }
        fn name() -> &'static str;
        fn small(which: u8, w: usize, h: usize) -> Option<alloc::sync::Arc<Vec<u32>>>;
    }
    mod wifi (crate::wifi) {
        struct LinkInfo {
            ssid: String, bssid: [u8; 6], channel: u32, mhz: u32, security: &'static str, ip: [u8; 4], mask: [u8; 4], router: [u8; 4],
            dns: [u8; 4], up_ms: u64, lease_left_s: Option<u64>, manual: bool
        }
        struct Network { ssid: String, rssi: i32, security: &'static str, channel: u32, mhz: u32, aps: Vec<([u8; 6], i32, u32)> }
        struct Options { auto: bool, static_ip: Option<[[u8; 4]; 4]>, dns: Option<[u8; 4]> }
        fn current_ssid() -> Option<String>;
        fn is_off() -> bool;
        fn join_step() -> String;
        fn link_info() -> Option<crate::wifi::LinkInfo>;
        fn mac() -> Option<[u8; 6]>;
        fn networks_full() -> Vec<crate::wifi::Network>;
        fn options(ssid: &str) -> crate::wifi::Options;
        fn saved_networks() -> Vec<(String, crate::wifi::Options)>;
        fn scan_age_ms() -> Option<u64>;
        fn scanning() -> bool;
        fn signal() -> (Option<i32>, Vec<i8>);
        fn started() -> bool;
        fn test_result() -> (bool, Vec<(bool, String)>);
        fn traffic() -> (u64, u64, u64, u64, u64);
    }
    mod zones (crate::zones) {
        fixed { OFFSETS: i16, ZONES: crate::zones::Zone }
        struct Zone { name: &'static str, also: &'static str }
        fn ahead_now(id: u16) -> i32;
        fn chosen() -> u16;
        fn gmt_text(minutes: i32) -> String;
        fn name(id: u16) -> String;
        fn offset(minutes: i16) -> u16;
        fn place(k: usize) -> u16;
    }
    // What the pages of Settings are set to (the kernel's halves of them).
    mod at_settings (crate::desktop::settings) {
        // (RESETS: for each list of scrolllist.rs, how often it went back to its top.)
        dials { PAGE: AtomicU8, AUTO_BRIGHT: AtomicBool, AUTO_ROTATE: AtomicBool, LOCK_ON: AtomicBool, REOPEN: AtomicBool, WINE_SCALE: AtomicU8, RESETS: [AtomicU32; 10] }
    }
    mod at_pages (crate::desktop::settings::setpages) {
        dials {
            TABS: [AtomicU8; 18], PICKS: [AtomicU8; 18], PV_PICKED: Mutex<String>, NEWS: AtomicU8, ALL_NEWS: AtomicBool, BY_OFFSET: AtomicBool,
            CAL_MONTH: AtomicU32, CAL_DAY: AtomicU8
        }
        fn look_for_room() -> Option<crate::ssdinstall::Place>;
    }
    mod at_firewall (crate::desktop::settings::fwpage) {
        dials { TAB_NOW: AtomicU8 }
    }
    mod at_net (crate::desktop::netapps) {
        dials { TABS: [AtomicU8; 2], FILTERS: [AtomicU8; 2], SORT_BY_NAME: AtomicBool, QUERY: Mutex<String>, WIFI_PICK: Mutex<Option<String>>, BT_PICK: Mutex<Option<[u8; 6]>> }
    }
    mod at_levels (crate::desktop::levels) {
        dials { LISTENING: AtomicBool, NOW: AtomicU8, WHY_NOT: Mutex<String> }
    }
    mod at_face (crate::desktop::faceapp) {
        dials { TAB_NOW: AtomicU8 }
    }
    // The lists of the Apps page. (`entries`: whether the programs have been read, and every
    // app, or what the Manage tab shows. `ticked`: how many, and their size.)
    mod app_lists (crate::desktop::settings::apppage::lists) {
        struct Page { query: (String, usize, usize), typing: bool, sort: usize, filter: usize, grid: bool, select: bool, ticked: Vec<String>, menu: Option<String> }
        struct Prog {
            dir: String, exe: String, state: crate::install::State, version: Option<String>, publisher: Option<String>, data_folder: Option<String>,
            keys: usize, left: Vec<String>, bytes: u64, files: usize, data: u64
        }
        struct Entry {
            key: String, name: String, sub: String, size: u64, when: (u16, u16), icon: usize, color: crate::framebuffer::Color,
            prog: Option<Prog>, places: Option<(bool, bool)>
        }
        fn ui() -> Page;
        fn entries(manage: bool) -> (bool, Vec<Entry>);
        fn ticked() -> (usize, u64);
        fn running(name: &str) -> bool;
    }
    mod more (crate::user::settingsfacts) {
        // Constants of the system.
        struct System { version: &'static str, build: &'static str, build_date: &'static str, kernel: &'static str, ready_ms: u64, cpu: String, swapped: bool }
        // A drive with files, or why it can't be opened.
        struct Drive { name: String, detail: String, start: Result<(), &'static str>, total: u64, free: Option<u64> }
        fn system() -> System;
        // (Who is signed in, and everyone: name, colour, administrator, guest, has a PIN.)
        fn people() -> (usize, Vec<(String, u8, bool, bool, bool)>);
        fn admin() -> bool;
        // The clock.
        fn local_seconds() -> Option<i64>;
        fn date() -> Option<(u16, u8, u8, u8)>;
        // Profile pictures: their number changes with them.
        fn photo_generation() -> u32;
        fn photo(i: usize) -> Option<alloc::sync::Arc<Vec<u32>>>;
        // Photos of failed sign-ins: how many, and of the newest how it was tried, what, when.
        fn tries(most: usize) -> (usize, Vec<(u8, String, String)>);
        // What the desktop shows as its wallpaper, `w` x `h`, as 0xRRGGBB.
        fn wallpaper_now(w: usize, h: usize) -> Option<Vec<u32>>;
        // The desktop's unit of sizes, and whether the screen is a tall one.
        fn sizes() -> (usize, bool);
        // Processors: online, and their time and idle time so far; memory: whole, managed, used.
        fn processors() -> (usize, u64, u64);
        fn memory() -> (u64, u64, u64);
        fn paging_free() -> u64;
        fn programs_memory() -> u64;
        fn graphics_id() -> u32;
        // Is app `tile` on this computer? (By its number in desktop.rs' TILES.)
        fn app_there(tile: usize) -> bool;
        // Power so far (mW), the most and what ran then, what used how much of it all (mJ).
        fn power_history() -> (Vec<u32>, u32, String, Vec<(String, u64)>, u64);
        fn osk_mode() -> u8;
        fn physical_keyboard() -> bool;
        fn face_fit() -> Option<crate::face::Fit>;
        // The dots of the guide for a face, for a picture `k` times as large as the camera's (0: 3/4).
        fn face_guide(k: usize) -> (usize, Vec<(usize, usize)>);
        fn drives() -> Vec<Drive>;
        // Letters in one of the fonts to choose from: how wide, and how dark each point is. All
        // fonts are there now?
        fn letters(font: usize, text: &str, height: usize, bold: bool) -> (usize, Vec<u8>);
        fn fetch_fonts() -> bool;
        fn latest_notes(source: usize, most: usize) -> Vec<(String, String, String)>;
    }
}
