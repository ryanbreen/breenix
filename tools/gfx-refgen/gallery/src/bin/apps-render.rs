//! Draw the windows of System Check, Log Viewer, Terminal, and the animated demos to PNG at
//! scales 1 and 2: `apps-render <directory> <display font> <fixed-width font>` writes
//! `<window>-x<scale>.png`, each as it opens and in the states that look different.
use gallery_render::bcheck::view::{self as check, Status};
use gallery_render::blog::screen::{self as log, Screen};
use gallery_render::bterm::{grid::TermEmu, screen as terminal};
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
            ("log-unreadable", &["/var/log/kernel.log"][..], ""),
        ] {
            let mut screen = Screen::new(paths.iter().map(|p| p.to_string()).collect());
            screen.mono.font = Some(font(mono));
            screen.mono.size = MONO;
            if name == "log-unreadable" {
                screen.tabs[0].error = Some("You do not have permission to read it.".into());
            } else if name != "log-waiting" {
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

        // A session with colours, then the states of the strip and the menu.
        let session = "\x1b[1;32muser@breenix\x1b[0m:\x1b[1;34m~/src\x1b[0m$ ls -l\r\n\
            total 24\r\n\
            -rwsr-xr-x 1 root root 41200 Dec 22 09:02 \x1b[37;41mpasswd\x1b[0m\r\n\
            drwxrwxrwt 2 root root  4096 Dec 22 09:03 \x1b[30;42mshared\x1b[0m\r\n\
            -rw-r--r-- 1 user user  1204 Dec 22 09:14 Makefile\r\n\
            drwxr-xr-x 2 user user  4096 Dec 22 09:20 \x1b[1;34minclude\x1b[0m\r\n\
            -rw-r--r-- 1 user user  8810 Dec 22 09:31 main.c\r\n\
            -rwxr-xr-x 1 user user 20480 Dec 22 09:32 \x1b[1;32mterm\x1b[0m\r\n\
            \x1b[1;32muser@breenix\x1b[0m:\x1b[1;34m~/src\x1b[0m$ grep -n TODO main.c\r\n\
            \x1b[32m118\x1b[0m:    /* \x1b[1;31mTODO\x1b[0m: resize */\r\n\
            \x1b[1;32muser@breenix\x1b[0m:\x1b[1;34m~/src\x1b[0m$ ";
        let (w, h) = (terminal::WIDTH, terminal::HEIGHT);
        for (name, tabs, size, at) in [
            ("term", &["psh"][..], (w, h), (-1, -1)),
            ("term-tabs", &["vi main.c", "top", "psh"][..], (w, h), (240, 14)),
            ("term-many", &["psh", "make", "vi main.c", "less README.md", "a build with a long title", "top", "ssh build", "psh"][..], (w, h), (500, 14)),
            ("term-menu", &["psh", "top"][..], (w, h), (-1, -1)),
            ("term-selected", &["psh"][..], (w, h), (-1, -1)),
            ("term-history", &["psh"][..], (w, h), (-1, -1)),
            ("term-small", &["psh", "top", "make"][..], (320, 200), (-1, -1)),
        ] {
            let mut screen = terminal::Screen::new(tabs[0]);
            for tab in &tabs[1..] {
                screen.bar.add_tab(tab);
            }
            screen.mono.font = Some(font(mono));
            screen.mono.size = MONO;
            screen.layout(size, scale);
            screen.bar.set_selected(tabs.len() / 2);
            screen.bar.update(&InputState::from_raw(at.0, at.1, 0, 0, 0));
            let fit = screen.fit();
            let mut emu = TermEmu::new(fit.cols, fit.rows);
            emu.feed(session.as_bytes());
            if name == "term-history" {
                emu.feed((1..=90).map(|i| format!("\r\nline {i}")).collect::<String>().as_bytes());
                emu.scroll(40);
            }
            if name == "term-selected" {
                let (cells, s) = (screen.cells(), emu.vt.size());
                emu.selection.press(cells.x + 15 * cells.w as i32, cells.y, cells, s);
                emu.selection.release(cells.x + 30 * cells.w as i32, cells.y + 8 * cells.h as i32, cells, s);
            }
            if name == "term-menu" {
                let (cells, s) = (screen.cells(), emu.vt.size());
                let place = |col: usize, row: usize| (cells.x + (col * cells.w) as i32, cells.y + (row * cells.h) as i32);
                let (from, to) = (place(42, 4), place(47, 4));
                emu.selection.press(from.0, from.1, cells, s);
                emu.selection.release(to.0, to.1, cells, s);
                screen.open_menu((300, 110), true);
                screen.menu_input(|menu| menu.key(&KeyInput::new(Key::Down)));
            }
            write(name, size, scale, &mut |fb| {
                screen.draw_tabs(fb, Theme::active());
                screen.draw_grid(fb, &mut emu);
                screen.draw_menu(fb, Theme::active());
            });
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
