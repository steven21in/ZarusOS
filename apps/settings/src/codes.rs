//! What a tap in Settings is about: the numbers in `Target::Set` and `Target::Net`, for the
//! program that draws the pages (this folder) and the kernel that does it (src/settings.rs
//! and the files beside it).

pub mod settings {
    // Touch codes inside `Target::Set`.
    pub const SIDE: u16 = 0; // + page
    pub const SEARCH: u16 = 100;
    pub const P_ACCOUNT: u8 = 0;
    pub const P_WIFI: u8 = 1;
    pub const P_BT: u8 = 2;
    pub const P_DISPLAY: u8 = 3;
    pub const P_KEYBOARD: u8 = 4;
    pub const P_BATTERY: u8 = 5;
    pub const P_FACE: u8 = 6;
    pub const P_LOCK: u8 = 7;
    pub const P_ABOUT: u8 = 8;
    pub const P_STORAGE: u8 = 9;
    pub const P_PRIVACY: u8 = 10;
    pub const P_FIREWALL: u8 = 11;
    pub const P_APPS: u8 = 12;
    pub const P_SOUND: u8 = 13;
    pub const P_LOOK: u8 = 14;
    pub const P_ANTIVIRUS: u8 = 15;
    pub const P_NOTICES: u8 = 16;
    pub const P_ADVANCED: u8 = 17;
    pub const PW_LOW: u16 = 400;
    pub const PW_REOPEN: u16 = 401;
    pub const PW_GRACE: u16 = 410; // + GRACE_STEPS index
    pub const PV_DOT: u16 = 420;
    pub const PV_CLEAR: u16 = 421;
    pub const ACC_NAME: u16 = 200;
    pub const ACC_PERSON: u16 = 210; // + accounts index
    pub const ACC_ADD: u16 = 220;
    pub const ACC_GUEST: u16 = 221;
    pub const ACC_SWITCH: u16 = 222;
    // Failed sign-in photos (Lock Screen page) and their viewer.
    pub const SG_ON: u16 = 230;
    pub const SG_SEE: u16 = 234;
    pub const LK_SET: u16 = 380;
    pub const LK_REMOVE: u16 = 381;
}

pub mod setpages {
    pub const TAB: u16 = 20000; // + tab
    pub const PICK: u16 = 20100; // + row of the list on the left (up to 200)
    pub const CMD: u16 = 20300; // + CMDS index
    pub const LEVEL: u16 = 20320; // + LEVELS index
    pub const TRIES: u16 = 20340; // + wrong tries before a photo, less one
    pub const KEEP: u16 = 20350; // + KEEP_CHOICES index
    pub const CAM: u16 = 20360; // + 0 front, 1 infrared
    pub const FWMODE: u16 = 20370; // + 0 allow, 1 ask, 2 block: the picked app
    pub const SLEEP: u16 = 20380;
    pub const LOOK: u16 = 20382; // look for drives again
    pub const TRIED: u16 = 20383; // Account > Failed sign-ins
    pub const MODE: u16 = 20400; // + 10 * device + mode: the picked app's permission
    // Choices kept in prefs.rs: PREF + 10 * its line in PREFS + the new value.
    pub const PREF: u16 = 20500;
    pub const MESSAGE: u16 = 20600; // write the lock screen's message; + 1 remove it
    pub const RELEASE: u16 = 20640; // + version::releases() index: What's new
    pub const ZONES_BY: u16 = 20645; // + 0 places, 1 GMT offsets
    pub const MONTH: u16 = 20650; // + 0 the month before, 1 this month, 2 the next
    pub const SET_DATE: u16 = 20653; // to the day picked
    pub const TYPING: u16 = 20603; // + 0 suggest, 1 correct, 2 learn words; 3 forget those learned
    pub const AUTO_TIME: u16 = 20654; // the time from the internet, on or off
    pub const CLOCK: u16 = 20655; // + CLOCK_STEPS index
    pub const DAY: u16 = 20660; // + day of the month shown
    pub const FORGET: u16 = 20602;
    pub const TICK: u16 = 20610; // + cleanup::JUNK index
    pub const CLEAN: u16 = 20620;
    pub const SHORTCUT: u16 = 20630; // + 0 dock, 1 desktop: the picked app
    pub const SOUND: u16 = 20694; // + 0 mute, 1 start-up tune on or off, 2 play it, 3 try the microphone, 4 the volume booster
    pub const GPU_USE: u16 = 20700; // + 2 * gpu::uses index + 1 to switch it on
    pub const INSTALL: u16 = 20720; // on the SSD, after asking
    pub const RESTART: u16 = 20721;
    pub const REMOVE: u16 = 20722; // from the SSD, after asking
    pub const TO_WINDOWS: u16 = 20723;
    pub const UPDATE: u16 = 20730; // + 0 look, 1 download, 2 stop, 3 restart into it, 4 all changes or the first few, 5 and 6 the switches
}

pub mod lookpage {
    // Touch codes inside `Target::Set`.
    pub const FIRST: u16 = 20800; // + the wallpaper's number
    pub const ADD: u16 = 20850;
    pub const FIT: u16 = 20851; // + 0 fill, 1 fit, 2 centre
    pub const LOCK: u16 = 20854;
    pub const DAILY: u16 = 20855;
    pub const TABS: u16 = 20860; // + tab
    pub const THEME: u16 = 20870; // + theme::THEMES index
    pub const ACCENT: u16 = 20880; // + theme::ACCENTS index
    pub const FONT: u16 = 20890; // + theme::FONTS index
    pub const ICONS: u16 = 20900; // + theme::STYLES index
    pub const LOOK: u16 = 20910; // + theme::LOOKS index
}

pub mod avpage {
    pub const QUICK: u16 = 20920;
    pub const FULL: u16 = 20921;
    pub const STOP: u16 = 20922;
    pub const UPDATE: u16 = 20923;
    pub const CLEAR: u16 = 20924;
    pub const SW_CHECK: u16 = 20925;
    pub const SW_RANSOM: u16 = 20926;
    pub const SW_NOTIFY: u16 = 20927;
    pub const SHOW_HISTORY: u16 = 20928;
    pub const DELETE: u16 = 20929;
    pub const PRIVACY: u16 = 20930;
    pub const SW_DAILY: u16 = 20931;
    pub const FOLDER: u16 = 20940; // + avscan::top_folders() index
}

pub mod notepage {
    pub const SHOW: u16 = 20980; // + notices::OFF, SILENT or POPUP
    pub const SOUND: u16 = 20983;
    pub const TRY: u16 = 20984;
    pub const TUNE: u16 = 20985; // + its place in TUNES
}

pub mod advpage {
    pub const OPT: u16 = 21000; // + 10 * advanced::OPTS index + the new value
    pub const DEEP: u16 = 21200;
    pub const LINKS: u16 = 21201;
    pub const USB: u16 = 21202;
    pub const FACE: u16 = 21203; // + 0 looser, 1 stricter
    pub const CLOSE: u16 = 21205;
    pub const GRAPHICS: u16 = 21206;
    pub const TOUCH: u16 = 21207; // + 0 reset, 1 power off and on
    pub const USUAL: u16 = 21210;
    pub const TERMINAL: u16 = 21211;
    pub const REPORT: u16 = 21220; // + REPORTS index
}

pub mod fwpage {
    pub const MODE: u16 = 610; // + mode
    pub const PROFILE: u16 = 615; // + profile
    pub const OPT: u16 = 620; // + option
    pub const NOTIFY: u16 = 628;
    pub const ADD: u16 = 630;
    pub const DEL: u16 = 640; // + rule (up to 10)
    pub const UP: u16 = 655; // + rule: move it up one
    pub const FEED_UPDATE: u16 = 670;
    pub const LOG_CLEAR: u16 = 671;
    pub const BLOCK_NEW: u16 = 690;
    pub const CUT: u16 = 700; // + connection (up to 20)
}

pub mod apppage {
    // Touch codes, inside `Target::Set` (1000..1199 is this page's).
    pub const SEARCH: u16 = 1000;
    pub const SORT: u16 = 1001;
    pub const FILTER: u16 = 1002;
    pub const VIEW_LIST: u16 = 1003;
    pub const VIEW_GRID: u16 = 1004;
    pub const SELECT: u16 = 1005;
    pub const REMOVE: u16 = 1006;
    pub const INSTALL: u16 = 1007;
    pub const CLEAR: u16 = 1010;
    pub const SDRAG: u16 = 1013; // the on-screen keys' panel (a tap there does nothing)
    // The search box's on-screen keys (no physical keyboard in use).
    pub const K_DEL: u16 = 1014;
    pub const K_SPACE: u16 = 1015;
    pub const K_DONE: u16 = 1016;
    pub const K_KEY: u16 = 1160; // + index into K_CHARS
    pub const ROW: u16 = 1020; // + entry shown (up to 60)
    pub const MORE: u16 = 1080; // + entry shown: its "..." menu
    pub const M_OPEN: u16 = 1140;
    pub const M_ADV: u16 = 1141;
    pub const M_REMOVE: u16 = 1142;
    pub const M_BG: u16 = 1143;
    pub const A_RULES: u16 = 1153;
    pub const A_RESET: u16 = 1154;
    pub const A_TERM: u16 = 1155;
    pub const A_REMOVE: u16 = 1156;
    pub const A_OPEN: u16 = 1157;
}

pub mod netapps {
    // Tap codes.
    pub const HDR_TOGGLE: u16 = 1;
    pub const HDR_A: u16 = 2;
    pub const HDR_B: u16 = 3;
    pub const TAB: u16 = 10; // + tab
    pub const FILTER: u16 = 20; // + filter
    pub const SORT: u16 = 28;
    pub const SEARCH: u16 = 29;
    pub const ROW: u16 = 100; // + list index
    pub const SAVED_AUTO: u16 = 200; // + saved index
    pub const SAVED_FORGET: u16 = 300; // + saved index
    pub const ACT_AUTO: u16 = 401;
    pub const ACT_IP: u16 = 402;
    pub const ACT_DNS: u16 = 403;
    pub const ACT_COPY: u16 = 404;
    pub const ACT_FORGET: u16 = 405;
    pub const ACT_CONNECT: u16 = 406;
    pub const ACT_HIDDEN: u16 = 407;
    pub const ACT_TEST: u16 = 408;
    pub const ACT_RENAME: u16 = 409;
    pub const ACT_PAIR: u16 = 410;
    pub const ACT_BACK: u16 = 411;
    pub const OPT: u16 = 500; // + setting choice (Bluetooth Keyboard / Touchpad tabs)
}

pub mod faceapp {
    // Tap codes.
    pub const HDR_TOGGLE: u16 = 1;
    pub const HDR_MAIN: u16 = 2;
    pub const TAB: u16 = 10; // + tab
    pub const PREVIEW: u16 = 30;
    pub const CHECK: u16 = 31;
    pub const MIRROR: u16 = 32;
    pub const STOP: u16 = 33;
    pub const STRICT: u16 = 40; // + 0..3
    pub const OPT: u16 = 50; // + option (see `toggle_opt`)
    pub const SET_UP: u16 = 60;
    pub const IMPROVE: u16 = 61;
    pub const REMOVE: u16 = 62;
    pub const UNLEARN: u16 = 63;
    pub const SHOT: u16 = 64;
    pub const DEBUG_LOG: u16 = 65;
}
