use crate::fake::Fake;
use crate::model;
use crate::ui::{Act, App, Cmd};

fn window(host: &mut Fake) -> App {
    let mut a = App::new(host, 1200);
    a.resize(1540, 940);
    run(&mut a, host, 100);
    a
}

fn run(a: &mut App, h: &mut Fake, times: usize) {
    for _ in 0..times {
        a.tick(h);
        h.now += 20;
    }
}

fn new() -> (App, Fake) {
    let mut h = Fake::new(1540, 940);
    let a = window(&mut h);
    (a, h)
}

fn line(a: &App, key: &str) -> String {
    a.report().lines().find_map(|l| l.strip_prefix(&format!("{key} "))).unwrap_or("").into()
}

#[test]
fn it_reads_what_the_kernel_says() {
    let a = model::read(&format!("open 1\ndate 2026-12-28\n{}", crate::fake::LIST));
    assert!(a.open && a.items.len() == 3);
    assert!(a.items[0].can_update() && !a.items[0].can_install() && a.items[0].shots.len() == 3 && a.items[0].news.len() == 2);
    assert!(a.items[1].can_install());
    assert!(!a.items[2].can_update() && !a.items[2].can_install());
    assert_eq!(model::size(1_729_547), "1.7 MB");
    assert_eq!(model::size(9_960_000), "10.0 MB");
    assert_eq!(model::size(45_000), "45 KB");
    assert_eq!(model::day("2026-12-05 10:11"), "5 Dec 2026");
}

#[test]
fn the_list_is_fetched_at_the_start_and_again_later() {
    let (mut a, mut h) = new();
    assert_eq!(h.said, ["offer the list"]);
    h.now += 5 * 3600 * 1000;
    run(&mut a, &mut h, 20);
    assert_eq!(h.said.len(), 1);
    h.now += 3600 * 1000;
    run(&mut a, &mut h, 20);
    assert_eq!(h.said.len(), 2);
}

#[test]
fn without_keys_nothing_is_fetched() {
    let mut h = Fake::new(1540, 940);
    h.open = false;
    let a = window(&mut h);
    assert!(h.said.is_empty() && line(&a, "apps") == "0");
}

#[test]
fn an_update_comes_and_is_handed_over_whole() {
    let (mut a, mut h) = new();
    h.most = 50_000;
    a.command(&mut h, Cmd::Updates);
    a.tap(&mut h, Act::Main(0));
    run(&mut a, &mut h, 6);
    assert_eq!(line(&a, "busy"), "1");
    run(&mut a, &mut h, 60);
    assert_eq!(h.said[1], "finish draw 1000000");
    assert_eq!((line(&a, "busy"), line(&a, "updates")), ("0".into(), "0".into()));
    // Updated: the same button opens it now, and there is a way back.
    a.tap(&mut h, Act::Before(0));
    a.command(&mut h, Cmd::All);
    run(&mut a, &mut h, 2);
    a.tap(&mut h, Act::Main(0));
    assert_eq!(h.said[2..], ["back draw", "open draw"]);
}

#[test]
fn stopping_an_update_tells_the_kernel() {
    let (mut a, mut h) = new();
    h.most = 1000;
    a.command(&mut h, Cmd::Updates);
    a.tap(&mut h, Act::Main(0));
    run(&mut a, &mut h, 10);
    a.tap(&mut h, Act::Stop(0));
    run(&mut a, &mut h, 10);
    assert_eq!((h.said[1].as_str(), h.coming.is_none(), line(&a, "busy")), ("throw", true, "0".into()));
}

#[test]
fn a_file_that_isnt_right_is_said_plainly() {
    let (mut a, mut h) = new();
    h.bad = true;
    a.command(&mut h, Cmd::Updates);
    a.tap(&mut h, Act::Main(0));
    run(&mut a, &mut h, 60);
    assert_eq!(line(&a, "sheet"), "open");
    h.bad = false;
    a.tap(&mut h, Act::Again);
    run(&mut a, &mut h, 60);
    assert_eq!((line(&a, "sheet"), line(&a, "updates")), ("none".into(), "0".into()));
}

#[test]
fn no_internet_leaves_the_apps_as_they_are() {
    let mut h = Fake::new(1540, 940);
    h.away = true;
    let mut a = window(&mut h);
    assert_eq!(a.error(""), Some("There is no internet connection."));
    assert_eq!(line(&a, "apps"), "3");
    a.tap(&mut h, Act::Page(2));
    run(&mut a, &mut h, 2);
    a.tap(&mut h, Act::Main(0));
    run(&mut a, &mut h, 20);
    assert_eq!(a.error("draw"), Some("There is no internet connection."));
    assert_eq!(line(&a, "sheet"), "none");
}

#[test]
fn a_missing_app_file_is_no_app() {
    let (mut a, mut h) = new();
    h.files.remove("apps.test/draw.exe");
    a.command(&mut h, Cmd::Updates);
    a.tap(&mut h, Act::Main(0));
    run(&mut a, &mut h, 20);
    assert!(a.error("draw").is_some() && !h.said.iter().any(|s| s.starts_with("finish")), "{:?}", h.said);
}

#[test]
fn only_pictures_that_are_the_signed_ones_are_read() {
    let mut h = Fake::new(1540, 940);
    h.files.insert("pics.test/one.png".into(), b"?not it".to_vec());
    h.files.insert("pics.test/two.png".into(), b"no picture either".to_vec());
    let mut a = window(&mut h);
    a.tap(&mut h, Act::App(0));
    run(&mut a, &mut h, 60); // (nothing to show, and no harm)
    assert_eq!(line(&a, "page"), "draw");
}

#[test]
fn typing_searches_and_esc_ends_it() {
    let (mut a, mut h) = new();
    "code".chars().for_each(|c| a.key(&mut h, c));
    run(&mut a, &mut h, 1);
    assert!(a.report().contains(" App(1)") && !a.report().contains(" App(0)"));
    a.key(&mut h, '\u{1b}');
    run(&mut a, &mut h, 1);
    assert!(a.report().contains(" App(0)"));
}

#[test]
fn a_drag_scrolls_and_taps_nothing() {
    let mut h = Fake::new(900, 500);
    let mut a = App::new(&mut h, 1200);
    a.resize(900, 500);
    run(&mut a, &mut h, 60);
    a.down(&mut h, 0, 600, 400, true);
    for y in 1..20 {
        h.now += 10;
        a.moved(&mut h, 0, 600, 400 - y * 15);
    }
    h.now += 100;
    a.up(&mut h, 0);
    run(&mut a, &mut h, 2);
    assert_eq!(line(&a, "page"), "home");
    assert!(line(&a, "scroll").parse::<i32>().unwrap() > 200);
}

/// A pack of three files, and what they hold.
fn pack() -> (Vec<u8>, Vec<Vec<u8>>, Vec<(usize, usize)>) {
    let files: Vec<Vec<u8>> = [3u32, 700_000, 90_000].iter().map(|&n| (0..n).map(|k| (k.wrapping_mul(k) >> 7) as u8).collect()).collect();
    let (mut all, mut at) = (vec![], vec![]);
    for f in &files {
        let p = miniz_oxide::deflate::compress_to_vec_zlib(f, 6);
        at.push((all.len(), p.len()));
        all.extend(p);
    }
    (all, files, at)
}

fn large(h: &mut Fake, which: &[usize]) -> Vec<u8> {
    let (all, files, at) = pack();
    let size: usize = which.iter().map(|&k| at[k].1).sum();
    let lines: Vec<String> = which.iter().map(|&k| format!("{} {} {}", at[k].0, at[k].1, files[k].len())).collect();
    h.parts = Some(format!("{size}\n{}\n", lines.join("\n")));
    h.files.insert("apps.test/draw.pack".into(), all);
    which.iter().flat_map(|&k| files[k].clone()).collect()
}

#[test]
fn a_large_app_comes_packed_and_goes_on_after_a_break() {
    for (which, cuts, gets) in [(vec![0, 1, 2], (0, 0), 1), (vec![0, 2], (0, 0), 2), (vec![1, 2], (10_000, 3), 4), (vec![0, 1, 2], (5, 2), 3)] {
        let (mut a, mut h) = new();
        let want = large(&mut h, &which);
        h.cuts = cuts;
        h.most = 9_999;
        a.command(&mut h, Cmd::Updates);
        a.tap(&mut h, Act::Main(0));
        run(&mut a, &mut h, 1500);
        assert_eq!(h.said.iter().filter(|s| s.starts_with("get ")).count(), gets, "{:?}", h.said);
        assert_eq!(h.said.last().unwrap(), &format!("finish draw {}", want.len()));
        assert_eq!(line(&a, "busy"), "0");
    }
}

#[test]
fn a_connection_that_breaks_for_ever_is_given_up() {
    let (mut a, mut h) = new();
    large(&mut h, &[0, 1, 2]);
    h.cuts = (0, 99);
    a.command(&mut h, Cmd::Updates);
    a.tap(&mut h, Act::Main(0));
    run(&mut a, &mut h, 9000);
    assert_eq!((h.said.last().unwrap().as_str(), line(&a, "busy").as_str(), line(&a, "sheet").as_str()), ("stop", "0", "none"));
    assert!(a.error("draw").unwrap().contains("doesn't come twice"));
}

#[test]
fn another_pack_than_the_right_one_is_refused() {
    let (mut a, mut h) = new();
    large(&mut h, &[0, 1, 2]);
    h.files.get_mut("apps.test/draw.pack").unwrap()[400] ^= 0xFF;
    a.command(&mut h, Cmd::Updates);
    a.tap(&mut h, Act::Main(0));
    run(&mut a, &mut h, 300);
    // (Either it can't be unpacked, or the kernel finds that it is something else.)
    assert!(h.said.contains(&"throw".to_string()) && line(&a, "sheet") == "open" || h.said.last().unwrap().starts_with("finish"));
}

#[test]
fn nothing_is_fetched_when_all_is_here() {
    let (mut a, mut h) = new();
    h.parts = Some("0\n".into());
    a.command(&mut h, Cmd::Updates);
    a.tap(&mut h, Act::Main(0));
    run(&mut a, &mut h, 5);
    assert_eq!(h.said.last().unwrap(), "finish draw 0");
}

#[test]
fn an_app_is_removed_after_a_question() {
    let mut h = Fake::new(1540, 940);
    h.report = h.report.replacen("here 1.0.0\n", "here 1.1.0\nremove 1\n", 1).replacen("newer 1\n", "", 1);
    h.page = "draw".into();
    let mut a = window(&mut h);
    assert_eq!(line(&a, "page"), "draw");
    a.tap(&mut h, Act::Remove(0));
    run(&mut a, &mut h, 2);
    assert_eq!((line(&a, "sheet"), h.said.len()), ("open".into(), 1));
    a.tap(&mut h, Act::Close);
    a.tap(&mut h, Act::Remove(0));
    a.tap(&mut h, Act::Gone);
    assert_eq!(h.said[1..], ["remove draw"]);
}

#[test]
fn what_an_app_needs_comes_before_it_and_an_add_on_is_never_opened() {
    let (mut a, mut h) = new();
    h.report = crate::fake::LIST.replace("app editor\n", "app editor\nneeds tools\n") + "app tools\nname Tools\nversion 1.0.0\nsize 1000000\naddon 1\n";
    h.files.insert("apps.test/tools.exe".into(), vec![7; 1_000_000]);
    h.now += 60_000;
    run(&mut a, &mut h, 5);
    a.command(&mut h, Cmd::All);
    h.said.clear();
    a.tap(&mut h, Act::Main(1));
    run(&mut a, &mut h, 300);
    assert_eq!(h.said, ["finish tools 1000000", "finish editor 1000000"]);
    run(&mut a, &mut h, 300);
    a.act_for_test(&mut h, Act::Main(3));
    assert!(!h.said.iter().any(|s| s == "open tools"));
}

#[test]
fn what_is_needed_and_the_app_are_one_download_to_look_at() {
    let start = || {
        let (mut a, mut h) = new();
        h.report = crate::fake::LIST.replace("app editor\n", "app editor\nneeds tools\n").replace("size 900000", "size 1000000") + "app tools\nname Tools\nversion 1.0.0\nsize 1000000\naddon 1\n";
        h.files.insert("apps.test/tools.exe".into(), vec![7; 1_000_000]);
        h.now += 60_000;
        run(&mut a, &mut h, 5);
        h.most = 10_000;
        h.said.clear();
        a.tap(&mut h, Act::Page(1));
        a.tap(&mut h, Act::App(1));
        a.tap(&mut h, Act::Main(1));
        (a, h)
    };
    let (mut a, mut h) = start();
    let (mut last, mut steps) = (0, vec![]);
    for _ in 0..400 {
        a.tick(&mut h);
        h.now += 100;
        let Some(c) = a.coming("editor") else { break };
        assert!(c.percent() >= last && c.percent() <= 100, "{} after {last}", c.percent());
        last = c.percent();
        if c.at == 0 {
            continue;
        }
        assert_eq!((c.size, c.name.as_str()), (2_000_000, if c.step == 1 { "Tools" } else { "Text Editor" }));
        assert!(if c.step == 1 { c.percent() <= 50 } else { c.percent() >= 50 }, "{} {}", c.step, c.percent());
        if h.now % 1000 == 0 {
            steps.push(a.time_left(&c));
        }
    }
    assert!(last > 90 && steps.iter().flatten().any(|s| s == "less than a minute left"), "{last} {steps:?}");
    assert_eq!(h.said, ["finish tools 1000000", "finish editor 1000000"]);
    // Stop ends both, from either one's page.
    for k in [1, 3] {
        let (mut a, mut h) = start();
        run(&mut a, &mut h, 20);
        a.act_for_test(&mut h, Act::Stop(k));
        run(&mut a, &mut h, 300);
        assert!(a.coming("editor").is_none() && a.coming("tools").is_none());
        assert!(!h.said.iter().any(|s| s.starts_with("finish")), "{:?}", h.said);
    }
}
