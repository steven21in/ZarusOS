//! Draws zStore's window on a PC into PPM pictures, to look at a change without Zarus OS:
//! `cargo run --example preview --target x86_64-unknown-linux-gnu -- OUT_DIR PICTURE.png PICTURE.png`

use std::io::Write;
use storecore::ui::{Act, App, Cmd};
use storecore::{Host, Link, canvas, look};

#[path = "../src/fake.rs"]
mod fake;
use fake::Fake;

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let shot = |name: &str, (w, h): (i32, i32), f: &dyn Fn(&mut App, &mut Fake)| {
        let mut host = Fake::new(w, h);
        for (k, n) in ["one", "two"].iter().enumerate() {
            host.files.insert(format!("pics.test/{n}.png"), std::fs::read(&a[2 + k]).unwrap());
        }
        host.arrive("editor");
        host.report = host.report.replace("back 1.0.0", "back 1.0.0\nruns 1.0.1");
        let mut app = App::new(&mut host, 1200);
        app.resize(w, h);
        let settle = |a: &mut App, host: &mut Fake| {
            for _ in 0..300 {
                a.tick(host);
                host.now += 20;
            }
        };
        settle(&mut app, &mut host);
        f(&mut app, &mut host);
        settle(&mut app, &mut host);
        let mut b = format!("P6 {w} {h} 255\n").into_bytes();
        host.px.iter().for_each(|p| b.extend_from_slice(&p.to_be_bytes()[1..]));
        std::fs::File::create(format!("{}/{name}.ppm", a[1])).unwrap().write_all(&b).unwrap();
    };
    let big = (1540, 940);
    shot("home", big, &|_, _| {});
    shot("page", big, &|a, h| a.tap(h, Act::App(0)));
    shot("updates", big, &|a, h| {
        h.report = h.report.replace("here 1.0.0", "here 1.0.0\nruns 1.0.0");
        a.command(h, Cmd::Updates);
    });
    shot("coming", big, &|a, h| {
        h.most = 300;
        a.command(h, Cmd::Updates);
        a.tap(h, Act::Main(0));
    });
    // Daybreak and what it needs, on the way.
    let two = |a: &mut App, h: &mut Fake, ticks: usize| {
        h.parts = Some(String::new());
        h.report = h.report.replacen("app editor\nname Text Editor\nline Write and code, with find in files\n", "app daybreak\nname Daybreak\nneeds wine\nline A private web browser that blocks ads and trackers\n", 1).replacen("here 1.0.1\n", "", 1).replacen("back 1.0.0\n", "", 1).replacen("size 900000", "size 167400000\nroom 352000000", 1)
            + "app wine\nname Windows programs\nline An add-on to run programs made for Windows\nversion 9.0\nsize 37700000\naddon 1\n";
        h.report = h.report.replacen("about For notes and for code.", "about Blocks ads, trackers and cookie banners, and keeps your passwords on this device.", 1);
        for (n, size) in [("daybreak", 167_400_000), ("wine", 37_700_000)] {
            h.files.insert(format!("apps.test/{n}.pack"), vec![7; size]);
        }
        h.now += 2000;
        a.tick(h);
        a.command(h, Cmd::All);
        a.tap(h, Act::Main(1));
        for _ in 0..ticks {
            a.tick(h);
            h.now += 20;
        }
    };
    for (name, ticks) in [("needed-page", 100), ("coming-page", 1700)] {
        shot(name, big, &|a, h| {
            two(a, h, ticks);
            a.tap(h, Act::App(1));
        });
    }
    shot("coming-list", big, &|a, h| two(a, h, 100));
    shot("refused", big, &|a, h| {
        h.bad = true;
        a.command(h, Cmd::Updates);
        a.tap(h, Act::Main(0));
    });
    shot("large", big, &|a, h| {
        h.report = h.report.replacen("size 900000", "size 195300000\nroom 352000000", 1).replacen("here 1.0.1\n", "", 1).replacen("back 1.0.0\n", "", 1);
        h.now += 2000;
        a.tick(h);
        a.tap(h, Act::Page(1));
        a.tap(h, Act::App(1));
    });
    let removable = |a: &mut App, h: &mut Fake| {
        h.report = h.report.replacen("here 1.0.0\n", "here 1.1.0\nremove 1\n", 1).replacen("newer 1\n", "", 1);
        h.now += 2000;
        a.tick(h);
        a.tap(h, Act::App(0));
    };
    shot("removable", big, &removable);
    shot("remove", big, &|a, h| {
        removable(a, h);
        a.tap(h, Act::Remove(0));
    });
    shot("search", big, &|a, h| {
        a.tap(h, Act::Search);
        "gal".chars().for_each(|c| a.key(h, c));
    });
    shot("nothing", big, &|a, h| "x".chars().for_each(|c| a.key(h, c)));
    shot("closed", big, &|_, h| h.open = false);
    shot("narrow", (860, 1000), &|a, h| a.tap(h, Act::App(0)));
    shot("narrow-coming", (860, 1000), &|a, h| {
        two(a, h, 100);
        a.tap(h, Act::App(1));
    });
    shot("narrow-home", (860, 1000), &|_, _| {});
    look::set(0x0A84FF | 1 << 24);
    shot("light", big, &|_, _| {});
    shot("light-coming", big, &|a, h| {
        two(a, h, 1700);
        a.tap(h, Act::App(1));
    });
    shot("light-page", big, &|a, h| a.tap(h, Act::App(0)));
}
