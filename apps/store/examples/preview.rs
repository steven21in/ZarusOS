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
    shot("narrow-home", (860, 1000), &|_, _| {});
    look::set(0x0A84FF | 1 << 24);
    shot("light", big, &|_, _| {});
    shot("light-page", big, &|a, h| a.tap(h, Act::App(0)));
}
