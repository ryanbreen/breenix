//! The windows of System Check, Font Picker, Log Viewer, Terminal, and the animated demos, drawn and reported on the
//! host as the apps draw and report them on the desktop.
use gallery_render::bcheck::{readback, view as check};
use gallery_render::bfontpicker::view as fonts;
use gallery_render::blog::screen::{self as log, Screen};
use gallery_render::bterm::{grid::TermEmu, paint::Paint, readback as terminal_readback, screen as terminal, shortcuts::Action};
use gallery_render::guskit_status_row::StatusRow;
use gallery_render::scene::{Area, Scene};
use gallery_render::surface::Surface;
use gallery_render::tree::{Role, Tree};
use gallery_render::widget::status_line::{StatusKind, StatusLine};
use gallery_render::widget::Widget;
use gallery_render::{bounce, confetti, demo, particles, rectangles, text, InputState, Key, KeyInput, Rect, Theme};

const SIZES: [(i32, i32); 3] = [(400, 300), (300, 200), (69, 50)];

/// The objects `scene` reports lie in its window, after each resize and some time after it.
fn stays_inside<S: Scene>(mut scene: S, sizes: &[(i32, i32)], objects: Option<usize>) {
    for &(w, h) in sizes {
        let area = Area { w, h, scale: 2 };
        scene.resize(area);
        for elapsed in [0, 160, 1600] {
            scene.advance(elapsed);
            let tree = scene.tree();
            let at = format!("{} in {area:?}", S::TITLE);
            assert_eq!(tree.root.value["inBounds"], true, "{at}");
            assert_eq!(tree.root.value["width"], area.w * area.scale, "{at}");
            assert!(objects.is_none_or(|n| tree.children.len() == n), "{at}: {} objects", tree.children.len());
            for n in &tree.children {
                let [x, y, w, h] = n.bounds;
                assert!(x >= 0 && y >= 0 && x + w <= area.w.into() && y + h <= area.h.into(), "{at}: {} {:?}", n.key, n.bounds);
                assert_eq!((n.parent.as_deref(), n.role), (Some("status"), Role::Button), "{at}: {}", n.key);
            }
        }
    }
}

#[test]
fn every_object_stays_in_a_resized_scene() {
    // Its largest sphere is wider than the smallest window.
    stays_inside(bounce::balls::Bounce::new(0), &SIZES[..2], None);
    stays_inside(particles::cloud::Particles::new(), &SIZES, None);
    stays_inside(rectangles::Rectangles::new(), &SIZES, None);
    // 12 lines, 5 squares, and 4 balls.
    stays_inside(demo::Demo::new(), &SIZES, Some(21));
    let mut pour = confetti::Confetti::new();
    pour.pointer(&InputState::from_raw(200, 100, 0, 0, 0));
    pour.advance(700);
    assert!(pour.tree().children.len() > 100);
    stays_inside(pour, &SIZES, None);
}

#[test]
fn the_pointer_moves_only_the_confetti() {
    fn still<S: Scene>(mut scene: S) {
        let before = scene.tree();
        assert!(!scene.pointer(&InputState::from_raw(132, 147, 0, 0, 0)), "{}", S::TITLE);
        let after = scene.tree();
        assert_eq!(before.root.value, after.root.value, "{}", S::TITLE);
        for (a, b) in before.children.iter().zip(&after.children) {
            assert_eq!(a.bounds, b.bounds, "{} {}", S::TITLE, a.key);
        }
    }
    still(bounce::balls::Bounce::new(0));
    still(particles::cloud::Particles::new());
    still(demo::Demo::new());
    still(rectangles::Rectangles::new());
}

/// System Check with `rows` checks waiting.
fn system_check(rows: usize) -> check::View {
    let catalog: String = (0..rows).map(|i| format!("c{i} core 1000 /bin/c{i}\n")).collect();
    let checks = check::checks(&catalog);
    assert!(checks.len() == rows && checks.iter().all(|c| c.status == check::Status::Waiting), "the catalog's form changed");
    check::View::new(checks)
}

/// What the compositor would hand back for `view`'s window.
fn capture(view: &check::View, scale: u32, pixels: &mut [u8]) -> Result<(), String> {
    let mut fb = Surface::logical(check::WIDTH, check::HEIGHT, scale);
    view.draw(&mut fb, Theme::active());
    for (i, out) in pixels.chunks_exact_mut(4).enumerate() {
        let c = fb.get_pixel(i % fb.width(), i / fb.width());
        out.copy_from_slice(&[c.b, c.g, c.r, 0]);
    }
    Ok(())
}

#[test]
fn system_check_reads_back_only_a_scroll_bar_it_drew() {
    let size = (check::WIDTH, check::HEIGHT);
    for scale in [1, 2] {
        for rows in [1, 2, 5] {
            let line = readback::scroll_bar(&system_check(rows), size, scale as i32, |_| -> Result<(), String> {
                panic!("{rows} rows fit, and have no scroll bar to read back")
            });
            assert_eq!(line, None);
        }
        let long = system_check(100);
        let good = readback::scroll_bar(&long, size, scale as i32, |p| capture(&long, scale, p)).unwrap();
        assert!(good.ends_with("2 pixels exact"), "{good}");
        let (_, thumb, _) = long.scrolled().unwrap();
        let bad = readback::scroll_bar(&long, size, scale as i32, |p| {
            capture(&long, scale, p)?;
            let s = scale as i32;
            p[((thumb.center_y() * s * check::WIDTH * s + thumb.center_x() * s) * 4) as usize] ^= 0x40;
            Ok::<_, String>(())
        }).unwrap();
        assert!(bad.contains("scrollbar layout FAILED"), "{bad}");
    }
}

fn pixels(fb: &Surface) -> Vec<gallery_render::color::Color> {
    (0..fb.height()).flat_map(|y| (0..fb.width()).map(move |x| fb.get_pixel(x, y))).collect()
}

fn node<'a>(tree: &'a Tree, key: &str) -> &'a gallery_render::tree::Node {
    core::iter::once(&tree.root).chain(&tree.children).find(|n| n.key == key).unwrap_or_else(|| panic!("no {key}"))
}

#[test]
fn the_log_follows_searches_and_reports_the_font_it_draws_with() {
    let mut screen = Screen::new(vec!["/var/log/a.log".into(), "/var/log/b.log".into()]);
    screen.tabs[0].open = true;
    screen.tabs[0].tail.feed((1..=200).map(|i| format!("line {i}\n")).collect::<String>().as_bytes());
    screen.refresh(0);
    let rows = |s: &Screen| s.tree().root.value["rows"].as_array().unwrap().len();
    // It opens at the end, and a line that comes is seen.
    let small = rows(&screen);
    assert_eq!(screen.tree().root.value["rows"][small - 1]["n"], 200);
    screen.tabs[0].tail.feed(b"the last\n");
    screen.refresh(0);
    assert_eq!(screen.tree().root.value["rows"][small - 1]["text"], "the last");

    // "q" and "n" typed into a search are letters, and Tab has the other log.
    for key in [KeyInput::text("/"), KeyInput::text("q"), KeyInput::text("n"), KeyInput::new(Key::Backspace),
        KeyInput::new(Key::Backspace), KeyInput::text("line 7"), KeyInput::new(Key::Enter)] {
        screen.key(&key);
    }
    assert!(!screen.searching());
    assert_eq!(node(&screen.tree(), "status").value["search"]["matches"], 11);
    screen.key(&KeyInput::new(Key::Tab));
    assert_eq!(node(&screen.tree(), "status").value["state"], "waiting");
    screen.pointer(&InputState::from_raw(20, 10, 0, 0, 0));
    screen.pointer(&InputState::from_raw(20, 10, 1, 0, 10));
    screen.pointer(&InputState::from_raw(20, 10, 0, 1, 20));
    assert_eq!(node(&screen.tree(), "status").value["path"], "/var/log/a.log");

    // A larger font from the user: fewer lines fit, and the tree names it.
    (screen.mono.size, screen.mono.path) = (28.0, "/fonts/other.ttf".into());
    screen.mono.font = Some(font());
    screen.layout((log::WIDTH, log::HEIGHT), 1);
    assert!(rows(&screen) < small);
    let font = node(&screen.tree(), "status").value["font"].clone();
    assert_eq!((font["path"].as_str(), font["size"].as_f64()), (Some("/fonts/other.ttf"), Some(28.0)));
}

#[test]
fn a_log_that_cannot_be_read_says_why() {
    let mut screen = Screen::new(vec!["/var/log/a.log".into()]);
    let paint = |screen: &mut Screen| {
        let mut fb = Surface::logical(log::WIDTH, log::HEIGHT, 1);
        screen.draw(&mut fb, Theme::active());
        (node(&screen.tree(), "status").value["state"].clone(), pixels(&fb))
    };
    let waiting = paint(&mut screen);
    screen.tabs[0].error = Some("You do not have permission to read it.".into());
    let unreadable = paint(&mut screen);
    assert_eq!((&waiting.0, &unreadable.0), (&"waiting".into(), &"unreadable".into()));
    assert!(waiting.1 != unreadable.1, "the window still says that it waits");
}

#[test]
fn a_long_log_line_ends_inside_the_window() {
    for scale in [1, 2] {
        let mut screen = Screen::new(vec!["/var/log/a.log".into()]);
        screen.mono.font = Some(font());
        screen.tabs[0].open = true;
        screen.tabs[0].tail.feed("M".repeat(500).as_bytes());
        screen.layout((log::WIDTH, log::HEIGHT), scale);
        let mut fb = Surface::logical(log::WIDTH, log::HEIGHT, scale);
        screen.draw(&mut fb, Theme::active());
        let (edge, row) = (fb.width() - 4 * scale as usize, 4 * scale as usize..40 * scale as usize);
        for y in row {
            for x in edge..fb.width() {
                assert_eq!(fb.get_pixel(x, y), Theme::active().log.back, "scale {scale} at {x},{y}");
            }
        }
    }
}

fn font() -> gallery_render::ttf_font::CachedFont {
    let bytes = include_bytes!("../../../../fonts/DejaVuSansMono.ttf");
    gallery_render::ttf_font::CachedFont::with_default_cache(gallery_render::ttf_font::Font::parse(bytes).unwrap())
}

/// Terminal draws only the cells that changed over the frame before, and a menu covers some.
#[test]
fn the_terminal_repaints_what_its_menu_covered() {
    let size = (terminal::WIDTH, terminal::HEIGHT);
    for scale in [1, 2] {
        let mut screen = terminal::Screen::new("psh");
        screen.mono.font = Some(font());
        screen.mono.size = 10.0;
        screen.layout(size, scale);
        let fit = screen.fit();
        assert!(fit.cols >= 80 && fit.rows >= 24, "{}x{} at scale {scale}", fit.cols, fit.rows);
        let mut emu = TermEmu::new(fit.cols, fit.rows);
        for row in 0..fit.rows {
            emu.feed(format!("{row} {}\r\n", "filler ".repeat(12)).as_bytes());
        }
        let mut fb = Surface::logical(size.0, size.1, scale);
        let mut frame = |screen: &mut terminal::Screen, emu: &mut TermEmu| {
            screen.draw_tabs(&mut fb, Theme::active());
            screen.draw_grid(&mut fb, emu);
            screen.draw_menu(&mut fb, Theme::active());
            pixels(&fb)
        };
        let before = frame(&mut screen, &mut emu);
        let line = terminal_readback::tab_strip(size, scale as i32, |out| -> Result<(), String> {
            for (to, c) in out.chunks_mut(4).zip(&before) {
                to.copy_from_slice(&[c.b, c.g, c.r, 255]);
            }
            Ok(())
        });
        assert!(line.ends_with("highlight exact"), "{line}");

        screen.open_menu((200, 100), false);
        let open = frame(&mut screen, &mut emu);
        assert!(open != before);
        // Its shadow does not grow darker with each frame.
        assert!(frame(&mut screen, &mut emu) == open, "the open menu changed at scale {scale}");
        // Without a selection Copy is off, so Return on the first choice pastes.
        screen.menu_input(|menu| menu.key(&KeyInput::new(Key::Down)));
        let chosen = screen.menu_input(|menu| menu.key(&KeyInput::new(Key::Enter)));
        assert_eq!(chosen, Some((true, Some(Action::Paste))));
        assert!(frame(&mut screen, &mut emu) == before, "the menu left a mark at scale {scale}");
    }
}

/// A selection is one colour across text of any colours, and text on a coloured background,
/// selected or not, can be read.
#[test]
fn coloured_and_selected_terminal_text_can_be_read() {
    let mut emu = TermEmu::new(256, 256);
    for bg in 0..256 {
        for fg in 0..256 {
            emu.feed(format!("\x1b[38;5;{fg};48;5;{bg}mA").as_bytes());
        }
    }
    let channel = |v: u8| { let v = f64::from(v) / 255.0; if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) } };
    let light = |c: libvt::Color| 0.2126 * channel(c.r) + 0.7152 * channel(c.g) + 0.0722 * channel(c.b) + 0.05;
    let ratio = |(a, b)| { let (a, b) = (light(a), light(b)); a.max(b) / a.min(b) };
    let mut behind = Vec::new();
    for cell in (0..256 * 256).map(|i| emu.vt.cell(i % 256, i / 256)).filter(|cell| cell.fg != cell.bg) {
        let selected = Paint::colors(cell, true);
        behind.push(selected.1);
        assert!(ratio(selected) >= 4.5, "selected {:?} on {:?}: {:.2}", cell.fg, cell.bg, ratio(selected));
        let plain = Paint::colors(cell, false);
        assert!(plain.1 == libvt::BG_COLOR || ratio(plain) >= 4.5, "{:?} on {:?}: {:.2}", cell.fg, cell.bg, ratio(plain));
    }
    assert!(behind.len() > 60_000 && behind.iter().all(|c| *c == behind[0]));
}

#[test]
fn the_terminals_scroll_bar_moves_through_the_history() {
    let mut screen = terminal::Screen::new("psh");
    screen.layout((terminal::WIDTH, terminal::HEIGHT), 1);
    let fit = screen.fit();
    let mut emu = TermEmu::new(fit.cols, fit.rows);
    let (x, top, bottom) = (terminal::WIDTH - 5, screen.bar.rect().bottom() + 3, terminal::HEIGHT - 6);
    let mut drag = |emu: &mut TermEmu, from: i32, to: i32| {
        [(from, 0, 0), (from, 1, 0), (to, 1, 1), (to, 0, 1)].map(|(y, now, before)| screen.scroll_input(&InputState::from_raw(x, y, now, before, 0), emu).0)
    };
    // Without a history there is no bar, and a press there is the grid's.
    assert_eq!(drag(&mut emu, bottom, top), [false; 4]);
    emu.feed("line\r\n".repeat(300).as_bytes());
    let history = emu.vt.scrollback.lines.len();
    assert!(history > 200 && drag(&mut emu, bottom, top)[1]);
    assert_eq!(emu.vt.view_offset(), history, "dragged to the first line");
    drag(&mut emu, top, bottom);
    assert_eq!(emu.vt.view_offset(), 0, "and back to the last");
}

/// A program can exit while the button is down on its tab's Close Tab.
#[test]
fn a_menu_does_not_outlive_the_tab_it_was_opened_on() {
    // The tab with the menu ends, and then another one does.
    for (ended, chosen) in [(0, None), (1, Some((true, Some(Action::CloseTab))))] {
        let mut screen = terminal::Screen::new("one");
        screen.bar.add_tab("two");
        screen.layout((terminal::WIDTH, terminal::HEIGHT), 1);
        screen.open_menu((200, 100), false);
        let tree = screen.tree(&TermEmu::new(80, 24));
        let close = tree.children.iter().find(|n| n.role == Role::Menuitem && n.name == "Close Tab").unwrap();
        let [x, y, w, h] = close.bounds;
        let (x, y) = ((x + w / 2) as i32, (y + h / 2) as i32);
        for (down, before) in [(0, 0), (1, 0)] {
            screen.menu_input(|menu| menu.update(&InputState::from_raw(x, y, down, before, 0)));
        }
        screen.remove_tab(ended);
        let release = screen.menu_input(|menu| menu.update(&InputState::from_raw(x, y, 0, 1, 0)));
        assert_eq!(release, chosen, "tab {ended} ended");
        assert_eq!(screen.bar.count(), 1);
    }
}

/// The list has headings between the fonts and an order of its own. The font chosen in it, and the
/// kind of text a new size is for, are the ones it shows.
#[test]
fn font_picker_uses_the_font_chosen_in_its_list() {
    let entry = |name: &str, mono| fonts::Entry { path: format!("/f/{name}.ttf"), name: name.into(), mono, font: Err("not read".into()) };
    let setting = |name: &str, size| fonts::Setting { path: format!("/f/{name}.ttf"), size };
    let mut view = fonts::View::new(setting("Hack", 14.0), setting("Sans", 17.0));
    assert!(view.reading(1, 3));
    view.set_fonts(vec![entry("Serif", false), entry("Hack", true), entry("Sans", false)], String::new());
    let press = |view: &mut fonts::View, key, text| {
        view.key(&KeyInput { text, ..KeyInput::new(key) }, 0);
        view.take_action()
    };
    let chosen = |view: &fonts::View| view.tree(None, None).root.value["selected"].as_u64().map(|i| view.fonts[i as usize].name.clone());
    assert_eq!(chosen(&view).as_deref(), Some("Hack"), "the font in use");
    assert_eq!(press(&mut view, Key::Char, "+"), Some(fonts::Action::Resize { mono: true, size: 15.0 }));
    press(&mut view, Key::Down, "");
    press(&mut view, Key::Down, "");
    assert_eq!(chosen(&view).as_deref(), Some("Serif"), "past the heading between the kinds");
    let Some(fonts::Action::Use(i)) = press(&mut view, Key::Enter, "") else { panic!("Return uses the font") };
    assert_eq!(view.fonts[i].name, "Serif");
    assert_eq!(press(&mut view, Key::Char, "-"), Some(fonts::Action::Resize { mono: false, size: 16.0 }));
}

/// The button takes most of a narrow window's foot, and a failed save must still say so.
#[test]
fn font_picker_shows_a_failed_save_in_a_narrow_window() {
    let setting = |name: &str| fonts::Setting { path: format!("/f/{name}.ttf"), size: 14.0 };
    for size in [(260, 300), (320, 260), (fonts::WIDTH, fonts::HEIGHT)] {
        let mut view = fonts::View::new(setting("Other"), setting("Sans"));
        let hack = fonts::Entry { path: "/f/Hack.ttf".into(), name: "Hack".into(), mono: true, font: Ok(font().font().clone()) };
        view.set_fonts(vec![hack], String::new());
        view.layout(size);
        view.key(&KeyInput::new(Key::Enter), 0);
        assert_eq!(view.take_action(), Some(fonts::Action::Use(0)));
        let mut drawn = |error: &str| {
            view.status.show(StatusKind::Error, error, 0);
            let mut fb = Surface::logical(size.0, size.1, 1);
            view.draw(&mut fb, Theme::active());
            pixels(&fb)
        };
        assert!(drawn("Couldn\u{2019}t save") != drawn("Read-only"), "{size:?} does not show the error's words");
    }
}

/// A long file name makes room for the status, which is drawn whole while the row can hold it.
#[test]
fn a_long_file_name_leaves_room_for_gus_kits_status() {
    let theme = Theme::active();
    let measure = |s: &str| text::text_width_at(s.as_bytes(), theme.text.body, theme);
    let long = "holiday-".repeat(12);
    // What a window 480 wide leaves beside the palette.
    let (row, gap) = (Rect::new(136, 0, 332, 24), 16);
    assert!(measure(&long) > 300);
    let draw = |paint: &dyn Fn(&mut Surface)| {
        let mut fb = Surface::logical(480, 24, 2);
        paint(&mut fb);
        pixels(&fb)
    };
    let blank = draw(&|_| {});
    // With an error the row can hold beside a name, and with one that needs the whole row.
    for (error, named) in [("Save failed: Read-only share", true), ("Save /mnt/share/holiday.png failed: ".repeat(3).as_str(), false)] {
        let status = StatusRow::new(row, gap, StatusKind::Error, error);
        let name = status.name(&long, "\u{2026}", theme, measure);
        assert_eq!(name.is_empty(), !named, "{name}");
        assert!(!named || name.starts_with("holi") && name.ends_with('\u{2026}'), "{name}");
        let x = if named { row.x + measure(&name) + gap } else { row.x };
        let shown = draw(&|fb| status.draw(fb, measure(&name), theme));
        let mut whole = StatusLine::new(Rect::new(x, row.y, if named { 1000 } else { row.w }, row.h));
        whole.show(StatusKind::Error, error, 0);
        assert!(shown != blank && shown == draw(&|fb| whole.draw(fb, theme)), "{error}");
    }
    // A name with room stays whole, beside a status or alone.
    assert_eq!(StatusRow::new(row, gap, StatusKind::Success, "Saved").name("a.png", "\u{2026}", theme, measure), "a.png");
    assert_eq!(StatusRow::new(row, gap, StatusKind::Error, "").name(&long[..32], "\u{2026}", theme, measure), &long[..32]);
}
