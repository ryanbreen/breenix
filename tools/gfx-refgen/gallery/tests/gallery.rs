//! The Widget Gallery's pages, drawn and reported on the host as the app draws and reports
//! them on the desktop.
use gallery_render::app::{Focus, Gallery, HEIGHT, WIDTH};
use gallery_render::tree::{Flag, Role, Tree};
use gallery_render::{draw, InputState, Key, KeyInput, Theme};

/// breengel's tree page.
const TREE_PAGE: usize = 64 * 1024;

fn click(g: &mut Gallery, x: i32, y: i32) {
    g.pointer(&InputState::from_raw(x, y, 0, 0, 0));
    g.pointer(&InputState::from_raw(x, y, 1, 0, 10));
    g.pointer(&InputState::from_raw(x, y, 0, 1, 20));
}

/// Each reported node can be seen and lies inside the window, and the tree fits its page
/// whole.
fn check_tree(tree: &Tree, name: &str, w: i64, h: i64) {
    for n in &tree.children {
        let [x, y, cw, ch] = n.clip;
        assert!(cw > 0 && ch > 0, "{name}: {} is reported but cannot be seen", n.key);
        assert!(x >= 0 && y >= 0 && x + cw <= w && y + ch <= h, "{name}: {} clip {:?} leaves the window", n.key, n.clip);
    }
    let mut page = vec![0; TREE_PAGE];
    tree.write(&mut page).unwrap_or_else(|e| panic!("{name}: {e}"));
    let written = Tree::parse(&page).unwrap();
    assert!(!written.root.flags.contains(&Flag::Truncated), "{name}: tree does not fit {TREE_PAGE} bytes");
}

#[test]
fn every_page_draws_and_reports_inside_its_window_at_both_scales() {
    let names = Gallery::new(WIDTH, HEIGHT).page_names();
    assert!(names.len() >= 12);
    let back = Theme::active().panel_bg;
    for (i, name) in names.iter().enumerate() {
        let mut g = Gallery::new(WIDTH, HEIGHT);
        g.open(i);
        // At the top, and scrolled to the bottom, where the Try it card is.
        for bottom in [false, true] {
            if bottom {
                g.wheel(-1000);
            }
            let tree = g.tree();
            check_tree(&tree, name, i64::from(WIDTH), i64::from(HEIGHT));
            let parts = tree.children.iter().filter(|n| n.parent.as_deref() == Some("page") && n.role != Role::Status).count();
            assert!(parts > 0, "{name}: no part reported (bottom: {bottom})");
            for scale in [1, 2] {
                let fb = draw(&g, scale);
                assert_eq!((fb.width(), fb.height()), ((WIDTH * scale as i32) as usize, (HEIGHT * scale as i32) as usize));
                // Something besides the background in the page's area.
                let c = g.content();
                let s = scale as usize;
                let drawn = (c.y as usize * s..(c.y + c.h) as usize * s)
                    .step_by(3)
                    .any(|y| (c.x as usize * s..(c.x + c.w) as usize * s).step_by(3).any(|x| fb.get_pixel(x, y) != back));
                assert!(drawn, "{name} at scale {scale}: the page drew nothing");
            }
        }
        if g.page_height() > HEIGHT {
            assert!(g.scroll() > 0, "{name}: taller than the window but the wheel did not scroll it");
        }
    }
}

#[test]
fn a_click_on_each_sidebar_row_opens_its_page() {
    let mut g = Gallery::new(WIDTH, HEIGHT);
    let names = g.page_names();
    for i in (0..names.len()).rev() {
        let r = g.row(i);
        click(&mut g, r.x + r.w / 2, r.y + r.h / 2);
        assert_eq!(g.current(), i, "row {i}");
        let tree = g.tree();
        assert_eq!(tree.root.value["page"], names[i]);
        let row = tree.children.iter().find(|n| n.role == Role::Listitem && n.name == names[i]).unwrap();
        assert!(row.flags.contains(&Flag::Selected), "{}: row not selected", names[i]);
        // The sidebar names each page, whichever is open.
        assert_eq!(tree.children.iter().filter(|n| n.role == Role::Listitem && n.parent.as_deref() == Some("sidebar")).count(), names.len());
    }
}

#[test]
fn tab_gives_each_live_control_the_keyboard_and_brings_it_into_view() {
    let names = Gallery::new(WIDTH, HEIGHT).page_names();
    let lists = names.iter().position(|n| *n == "Lists").unwrap();
    let mut g = Gallery::new(WIDTH, HEIGHT);
    // Down from the sidebar walks the pages.
    for _ in 0..lists {
        g.key(&KeyInput::new(Key::Down));
    }
    assert_eq!(g.current(), lists);
    // The live list sits below the fold; Tab moves to it and scrolls it into view.
    g.key(&KeyInput::new(Key::Tab));
    assert_eq!(g.focus(), Focus::Stop(0));
    assert!(g.scroll() > 0);
    let tree = g.tree();
    let live = tree.children.iter().find(|n| n.key == "page/try-it").expect("live list reported once in view");
    assert!(live.flags.contains(&Flag::Focused));
    g.key(&KeyInput::new(Key::Down));
    assert_eq!(g.tree().root.value["report"], "Selected \u{201c}Sample row 1\u{201d} (keyboard)");
    // Shift Tab goes back to the sidebar, where Up changes the page again.
    let mut back = KeyInput::new(Key::Tab);
    back.shift = true;
    g.key(&back);
    assert_eq!(g.focus(), Focus::Sidebar);
    g.key(&KeyInput::new(Key::Up));
    assert_eq!(g.current(), lists - 1);
}
