//! Draw the windows of System Check, Breenix Log, and the animated demos to PNG at scales 1
//! and 2: `apps-render <directory> <display font> <fixed-width font>` writes
//! `<window>-x<scale>.png`, each as it opens and in the states that look different.
use gallery_render::bcheck::view::{self as check, Status};
use gallery_render::blog::screen::{self as log, Screen};
use gallery_render::scene::{Area, Scene, HEIGHT, WIDTH};
use gallery_render::surface::Surface;
use gallery_render::ttf_font::{CachedFont, Font};
use gallery_render::{bounce, confetti, demo, particles, png, rectangles, text, InputState, Key, KeyInput, Theme};

/// The configured sizes a new system has.
const DISPLAY: f32 = 14.0;
const MONO: f32 = 10.0;

fn font(path: &str) -> CachedFont {
    let bytes = std::fs::read(path).unwrap_or_else(|e| panic!("{path}: {e}"));
    CachedFont::with_default_cache(Font::parse(&bytes).expect("font"))
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [dir, display, mono] = args.as_slice() else {
        eprintln!("usage: apps-render <directory> <display font> <fixed-width font>");
        std::process::exit(2);
    };
    text::set_font(Some(font(display)), DISPLAY);
    std::fs::create_dir_all(dir).expect("output directory");
    let write = |name: &str, size: (i32, i32), scale: u32, draw: &mut dyn FnMut(&mut Surface)| {
        let mut fb = Surface::logical(size.0, size.1, scale);
        draw(&mut fb);
        let path = format!("{dir}/{name}-x{scale}.png");
        std::fs::write(&path, png(&fb)).expect("write PNG");
        println!("{path}");
    };

    for scale in [1, 2] {
        for (name, size, done, failed) in [
            ("check-start", (check::WIDTH, check::HEIGHT), 0, &[][..]),
            ("check-running", (check::WIDTH, check::HEIGHT), 9, &[5][..]),
            ("check-passed", (check::WIDTH, check::HEIGHT), 99, &[][..]),
            ("check-failed", (check::WIDTH, check::HEIGHT), 99, &[2, 7][..]),
            ("check-narrow", (260, 300), 7, &[1][..]),
        ] {
            let mut view = check::View::new(check::checks(include_str!("../../../../../userspace/programs/share/bcheck/catalog")));
            for (i, c) in view.checks.iter_mut().enumerate() {
                c.elapsed_ms = [20, 310, 1240, 60][i % 4];
                c.status = match i {
                    i if i > done => Status::Waiting,
                    i if i == done => Status::Running { pid: 1 },
                    i if failed.contains(&i) => Status::Failed,
                    _ => Status::Passed,
                };
                if c.status == Status::Failed {
                    c.verdict = ["exit 1", "exec failed: No such file or directory (os error 2)"][i % 2].into();
                }
            }
            view.layout(size);
            write(name, size, scale, &mut |fb| view.draw(fb, Theme::active()));
            if name == "check-failed" {
                view.key(&KeyInput::new(Key::End));
                write("check-end", size, scale, &mut |fb| view.draw(fb, Theme::active()));
            }
        }

        let kernel = include_str!("../../../../../tools/breenix-runs/Tests/Fixtures/05-runtime-anti-vacuity-strict-serial.txt");
        for (name, paths, keys) in [
            ("log", &["/var/log/kernel.log"][..], ""),
            ("log-tabs", &["/var/log/kernel.log", "/var/log/init.log", "/var/log/network.log"][..], "gjj"),
            ("log-search", &["/var/log/kernel.log"][..], "/thread"),
            ("log-found", &["/var/log/kernel.log"][..], "/thread\n"),
            ("log-waiting", &["/var/log/missing.log"][..], ""),
        ] {
            let mut screen = Screen::new(paths.iter().map(|p| p.to_string()).collect());
            screen.mono.font = Some(font(mono));
            screen.mono.size = MONO;
            if name != "log-waiting" {
                screen.tabs[0].open = true;
                screen.tabs[0].tail.feed(kernel.as_bytes());
            }
            screen.layout((log::WIDTH, log::HEIGHT), scale);
            for c in keys.chars() {
                let mut one = [0; 4];
                screen.key(&if c == '\n' { KeyInput::new(Key::Enter) } else { KeyInput::text(c.encode_utf8(&mut one)) });
            }
            write(name, (log::WIDTH, log::HEIGHT), scale, &mut |fb| screen.draw(fb, Theme::active()));
        }

        let area = Area { w: WIDTH, h: HEIGHT, scale: scale as i32 };
        let mut balls = bounce::balls::Bounce::new(0);
        for frame in 1..=80 {
            balls.frame_at(frame * 16);
            balls.count_frame();
        }
        let mut pour = confetti::Confetti::new();
        pour.resize(area);
        pour.pointer(&InputState::from_raw(250, 160, 0, 0, 0));
        write("bounce", (WIDTH, HEIGHT), scale, &mut play(balls, area));
        write("confetti", (WIDTH, HEIGHT), scale, &mut |fb| {
            pour.advance(2500);
            pour.draw(fb);
        });
        write("particles", (WIDTH, HEIGHT), scale, &mut play(particles::cloud::Particles::new(), area));
        write("demo", (WIDTH, HEIGHT), scale, &mut play(demo::Demo::new(), area));
        write("rectangles", (WIDTH, HEIGHT), scale, &mut play(rectangles::Rectangles::new(), area));
    }
}

/// `scene` some way in.
fn play(mut scene: impl Scene, area: Area) -> impl FnMut(&mut Surface) {
    scene.resize(area);
    scene.advance(700);
    move |fb| scene.draw(fb)
}
