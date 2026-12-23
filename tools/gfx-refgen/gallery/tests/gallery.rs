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
        // The sidebar has more rows than the window is high: the wheel brings each into it.
        let r = g.row(i);
        g.pointer(&InputState::from_raw(r.x + r.w / 2, HEIGHT / 2, 0, 0, 0));
        g.wheel(if r.y + r.h > HEIGHT { -100 } else if r.y < 0 { 100 } else { 0 });
        let r = g.row(i);
        click(&mut g, r.x + r.w / 2, r.y + r.h / 2);
        assert_eq!(g.current(), i, "row {i}");
        let tree = g.tree();
        assert_eq!(tree.root.value["page"], names[i]);
        let row = tree.children.iter().find(|n| n.role == Role::Listitem && n.name == names[i]).unwrap();
        assert!(row.flags.contains(&Flag::Selected), "{}: row not selected", names[i]);
        // The sidebar names each page whose row is in the window, whichever is open.
        let seen: Vec<_> = (0..names.len()).filter(|&i| { let r = g.row(i); r.y + r.h > 0 && r.y < HEIGHT }).map(|i| names[i]).collect();
        let rows = tree.children.iter().filter(|n| n.role == Role::Listitem && n.parent.as_deref() == Some("sidebar"));
        assert_eq!(rows.map(|n| n.name.as_str()).collect::<Vec<_>>(), seen);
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

/// A gallery opened on the page called `name`, with its live control given the keyboard.
fn focused_on(name: &str, w: i32, h: i32) -> Gallery {
    let mut g = Gallery::new(w, h);
    let page = g.page_names().iter().position(|n| *n == name).unwrap();
    g.open(page);
    g.key(&KeyInput::new(Key::Tab));
    assert_eq!(g.focus(), Focus::Stop(0));
    g
}

fn type_text(g: &mut Gallery, text: &str) {
    for c in text.chars() {
        let mut s = [0; 4];
        g.key(&KeyInput::text(c.encode_utf8(&mut s)));
    }
}

#[test]
fn tab_completes_in_the_browsers_go_to_field() {
    let mut g = focused_on("File browser", WIDTH, HEIGHT);
    g.key(&KeyInput::text("k").with_modifiers(false, false, false, true));
    type_text(&mut g, "~/Sample f");
    // Tab completes to "Sample folder " and leaves the keyboard with the field.
    g.key(&KeyInput::new(Key::Tab));
    assert_eq!(g.focus(), Focus::Stop(0));
    type_text(&mut g, "A");
    g.key(&KeyInput::new(Key::Enter));
    assert_eq!(g.tree().root.value["report"], "Showing /sample/home/Sample folder A");
}

#[test]
fn small_windows_keep_every_live_control_and_page_reachable() {
    for (w, h) in [(640, 400), (600, 400), (320, 400)] {
        let names = Gallery::new(w, h).page_names();
        for (i, name) in names.iter().enumerate() {
            let mut g = Gallery::new(w, h);
            // The page's row, scrolled to with the wheel over the sidebar, opens it.
            let r = g.row(0);
            g.pointer(&InputState::from_raw(r.x + 4, r.y + 4, 0, 0, 0));
            for _ in 0..names.len() {
                let r = g.row(i);
                if r.y >= 0 && r.y + r.h <= h {
                    break;
                }
                g.wheel(-1);
            }
            let r = g.row(i);
            assert!(r.y >= 0 && r.y + r.h <= h, "{w}x{h}: the {name} row cannot be scrolled into view");
            click(&mut g, r.x + r.w / 2, r.y + r.h / 2);
            assert_eq!(g.current(), i, "{w}x{h}: {name}");
            // Each live control fits across the page column (what it scrolls inside it is clipped).
            let c = g.content();
            g.pointer(&InputState::from_raw(c.x + c.w / 2, h / 2, 0, 0, 0));
            g.wheel(-1000);
            let tree = g.tree();
            check_tree(&tree, name, i64::from(w), i64::from(h));
            // Each live control, and each button inside one (the picker's Open and Cancel), is
            // at least a scroll bar's width each way and fits across the page column.
            let live = |n: &&gallery_render::tree::Node| {
                n.key.starts_with("page/try") && (n.parent.as_deref() == Some("page") || n.role == Role::Button)
            };
            for n in tree.children.iter().filter(live) {
                let [x, _, nw, nh] = n.bounds;
                assert!(nw >= 12 && nh >= 12, "{w}x{h}: {name}: {} at {:?} is too small to click", n.key, n.bounds);
                assert!(
                    // Left of the page's scroll bar.
                    x >= i64::from(c.x) && x + nw <= i64::from(c.x + c.w - 12),
                    "{w}x{h}: {name}: {} at {:?} is outside the page column",
                    n.key,
                    n.bounds
                );
            }
        }
    }
}

#[test]
fn the_live_browser_takes_right_clicks_and_times_its_keys() {
    let mut g = focused_on("File browser", WIDTH, HEIGHT);
    // A pause longer than type-to-jump's starts a new search: s, then s again, is the next row.
    let report = |g: &Gallery| g.tree().root.value["report"].as_str().unwrap().to_string();
    g.set_time(1_000);
    type_text(&mut g, "s");
    assert_eq!(report(&g), "Selected Sample folder A");
    g.set_time(2_500);
    type_text(&mut g, "s");
    assert_eq!(report(&g), "Selected Sample folder B");
    // A right-click on a row reports the browser's context menu for it.
    let tree = g.tree();
    let row = tree.children.iter().find(|n| n.name == "Sample notes.txt" && n.key.starts_with("page/try-it")).expect("row in view");
    let [x, y, w, h] = row.bounds;
    assert!(g.secondary((x + w / 2) as i32, (y + h / 2) as i32));
    assert_eq!(report(&g), "Right-click on Sample notes.txt");
}

#[test]
fn focused_buttons_and_tabs_act_from_the_keyboard() {
    let mut g = focused_on("Buttons", WIDTH, HEIGHT);
    g.key(&KeyInput::new(Key::Space));
    assert_eq!(g.tree().root.value["report"], "Space on \u{201c}Sample action\u{201d} (once)");
    g.key(&KeyInput::new(Key::Enter));
    assert_eq!(g.tree().root.value["report"], "Return on \u{201c}Sample action\u{201d} (2 times)");
    // In a narrow window the last tab is reached with the keyboard and scrolled into view.
    let mut g = focused_on("Tabs", 600, 400);
    g.key(&KeyInput::new(Key::Right));
    assert_eq!(g.tree().root.value["report"], "Selected \u{201c}Sample tab 2\u{201d} (keyboard)");
    g.key(&KeyInput::new(Key::End));
    let tree = g.tree();
    assert_eq!(tree.root.value["report"], "Selected \u{201c}Sample tab 4\u{201d} (keyboard)");
    let bar = tree.children.iter().find(|n| n.key == "page/try-it").expect("live tab bar");
    let tab = tree.children.iter().find(|n| n.parent.as_deref() == Some("page/try-it") && n.name == "Sample tab 4").expect("fourth tab");
    assert!(tab.bounds[0] >= bar.bounds[0] && tab.bounds[0] + tab.bounds[2] <= bar.bounds[0] + bar.bounds[2], "{:?} outside {:?}", tab.bounds, bar.bounds);
}

#[test]
fn the_live_pickers_typing_survives_a_resize() {
    let mut g = Gallery::new(WIDTH, HEIGHT);
    let page = g.page_names().iter().position(|n| *n == "File picker").unwrap();
    g.open(page);
    let c = g.content();
    g.pointer(&InputState::from_raw(c.x + c.w / 2, HEIGHT / 2, 0, 0, 0));
    g.wheel(-1000);
    let field = |g: &Gallery| g.tree().children.into_iter().find(|n| n.key == "page/try-it/name").expect("live name field");
    let [x, y, fw, fh] = field(&g).bounds;
    click(&mut g, (x + fw - 2) as i32, (y + fh / 2) as i32);
    g.key(&KeyInput::new(Key::End));
    type_text(&mut g, "z");
    assert_eq!(field(&g).value, "Sample drawing.pngz");
    g.resize(WIDTH - 1, HEIGHT);
    let f = field(&g);
    assert_eq!(f.value, "Sample drawing.pngz");
    assert!(f.flags.contains(&Flag::Focused));
    type_text(&mut g, "q");
    assert_eq!(field(&g).value, "Sample drawing.pngzq");
}

/// A gallery `w` by `h` on the page called `name`, scrolled to its Try it card.
fn at_try_it(name: &str, w: i32, h: i32) -> Gallery {
    let mut g = Gallery::new(w, h);
    let page = g.page_names().iter().position(|n| *n == name).unwrap();
    g.open(page);
    let c = g.content();
    g.pointer(&InputState::from_raw(c.x + c.w / 2, h / 2, 0, 0, 0));
    g.wheel(-1000);
    g
}

fn click_node(g: &mut Gallery, key: &str) {
    let tree = g.tree();
    let n = tree.children.iter().find(|n| n.key == key).unwrap_or_else(|| panic!("{key} not reported"));
    let [x, y, w, h] = n.bounds;
    click(g, (x + w / 2) as i32, (y + h / 2) as i32);
}

#[test]
fn a_narrow_windows_live_buttons_and_pickers_cancel_take_clicks() {
    let (w, h) = (320, 400);
    let mut g = at_try_it("Buttons", w, h);
    click_node(&mut g, "page/try-sample-action");
    assert_eq!(g.tree().root.value["report"], "Clicked \u{201c}Sample action\u{201d} (once)");
    click_node(&mut g, "page/try-another-action");
    assert_eq!(g.tree().root.value["report"], "Clicked \u{201c}Another action\u{201d} (once)");
    let mut g = at_try_it("File picker", w, h);
    click_node(&mut g, "page/try-it/cancel");
    assert_eq!(g.tree().root.value["report"], "Cancelled");
}

#[test]
fn a_tile_is_chosen_when_the_button_comes_up_over_it() {
    let mut g = at_try_it("Scroll views", WIDTH, HEIGHT);
    let [x, y, ..] = bounds(&g, "page/try-it").expect("the live view");
    let (on, off) = ((x + 20, y + 20), (x - 20, y + 20));
    let before = report(&g);
    for (up, chosen) in [(off, false), (on, true)] {
        g.pointer(&InputState::from_raw(on.0, on.1, 0, 0, 0));
        g.pointer(&InputState::from_raw(on.0, on.1, 1, 0, 10));
        assert_eq!(report(&g), before, "the press alone chooses nothing");
        g.pointer(&InputState::from_raw(up.0, up.1, 0, 1, 20));
        assert_eq!(report(&g).starts_with("Tile 1 in view"), chosen, "released at {up:?}");
    }
}

#[test]
fn the_live_labels_width_holds_across_a_relayout() {
    let label_w = |g: &Gallery| g.tree().children.into_iter().find(|n| n.key == "page/try-label").expect("live label").bounds[2];
    for (w, h) in [(WIDTH, HEIGHT), (600, 400), (320, 400)] {
        let mut g = focused_on("Labels", w, h);
        // Right to the slider's end, past what a narrow column holds.
        for _ in 0..20 {
            g.key(&KeyInput::new(Key::Right));
        }
        let before = label_w(&g);
        g.relayout();
        assert_eq!(label_w(&g), before, "{w}x{h}: the label's width moved on relayout");
        let said = g.tree().root.value["report"].as_str().unwrap().to_string();
        assert!(said.starts_with(&format!("Width {before} units")), "{w}x{h}: {said}");
    }
}

fn report(g: &Gallery) -> String {
    g.tree().root.value["report"].as_str().unwrap().to_string()
}

fn bounds(g: &Gallery, key: &str) -> Option<[i32; 4]> {
    g.tree().children.into_iter().find(|n| n.key == key).map(|n| n.bounds.map(|v| v as i32))
}

/// The Drag and drop page's live area, scrolled up from its bottom until the first file can
/// be pressed and part of the second folder (beside the files, 60 units below the first
/// file's top and 52 tall) lies below the window.
fn drag_with_folder_below(h: i32) -> (Gallery, [i32; 4]) {
    let mut g = at_try_it("Drag and drop", WIDTH, h);
    for _ in 0..40 {
        if let Some(f) = bounds(&g, "page/try-it/file-1") {
            if f[1] + 4 < h && f[1] + 112 > h {
                return (g, f);
            }
        }
        g.wheel(1);
    }
    panic!("no scroll leaves the first file in view with the second folder below the window");
}

#[test]
fn a_drag_released_below_the_window_cancels_even_over_a_folder_scrolled_out_of_view() {
    let h = 400;
    let (mut g, file) = drag_with_folder_below(h);
    let (x, y) = (file[0] + 10, file[1] + 4);
    g.pointer(&InputState::from_raw(x, y, 1, 0, 10));
    // Right to the folders' column, then down past the window's bottom edge, onto the second
    // folder's place (bwm keeps sending moves to the window the press began in).
    let folder = (file[0] + 180 + 16 + 20, (file[1] + 100).max(h + 2));
    g.pointer(&InputState::from_raw(folder.0, folder.1, 1, 1, 20));
    g.pointer(&InputState::from_raw(folder.0, folder.1, 0, 1, 30));
    assert_eq!(report(&g), "Cancelled: released outside the area");
}

#[test]
fn the_wheel_during_a_drag_scrolls_without_dropping() {
    let mut g = at_try_it("Drag and drop", WIDTH, 400);
    let file = bounds(&g, "page/try-it/file-1").expect("first file in view");
    let (x, y) = (file[0] + 10, file[1] + 10);
    g.pointer(&InputState::from_raw(x, y, 1, 0, 10));
    g.pointer(&InputState::from_raw(x + 10, y, 1, 1, 20));
    assert!(report(&g).starts_with("Dragging"), "{}", report(&g));
    let scroll = g.scroll();
    assert!(g.wheel(1));
    assert!(g.scroll() < scroll);
    assert!(report(&g).starts_with("Dragging"), "the wheel ended the drag: {}", report(&g));
    // The drag goes on, and drops where the button is released.
    let folder = bounds(&g, "page/try-it/folder-1").expect("first folder in view");
    let (fx, fy) = (folder[0] + folder[2] / 2, folder[1] + folder[3] / 2);
    g.pointer(&InputState::from_raw(fx, fy, 1, 1, 30));
    g.pointer(&InputState::from_raw(fx, fy, 0, 1, 40));
    assert_eq!(report(&g), "Moved Sample notes.txt to Sample folder A");
}

#[test]
fn a_click_on_cancel_cancels_where_the_bar_runs_past_the_windows_bottom() {
    // Window heights, and scrolls down from the page's top, until one leaves Cancel whole in
    // view with the bar's detail line in the band a focus change would scroll into view.
    for h in 380..440 {
        let mut g = Gallery::new(WIDTH, h);
        g.open(g.page_names().iter().position(|n| *n == "Progress bars").unwrap());
        let c = g.content();
        g.pointer(&InputState::from_raw(c.x + c.w / 2, h / 2, 0, 0, 0));
        for _ in 0..20 {
            let (Some(bar), Some(cancel)) = (bounds(&g, "page/try-it"), bounds(&g, "page/try-it/cancel")) else {
                g.wheel(-1);
                continue;
            };
            if cancel[1] >= 16 && cancel[1] + cancel[3] <= h - 16 && bar[1] + bar[3] > h - 16 {
                let scroll = g.scroll();
                click(&mut g, cancel[0] + cancel[2] / 2, cancel[1] + cancel[3] / 2);
                assert_eq!(report(&g), "Cancelled after 0 of 12", "{h}: the click did not cancel");
                assert_eq!(g.scroll(), scroll, "{h}: the click scrolled the page");
                return;
            }
            g.wheel(-1);
        }
    }
    panic!("no window height leaves Cancel in view with the bar's detail line near the bottom");
}

#[test]
fn the_live_context_menu_opens_on_a_right_click_chooses_and_closes_with_escape() {
    let mut g = at_try_it("Context menus", WIDTH, HEIGHT);
    let area = bounds(&g, "page/try-it").expect("live area");
    let (x, y) = (area[0] + area[2] / 2, area[1] + area[3] / 2);
    assert!(g.secondary(x, y));
    assert_eq!(g.focus(), Focus::Stop(0));
    // Paste is dimmed until something is copied.
    let item = |g: &Gallery, j: usize| g.tree().children.into_iter().find(|n| n.key == format!("page/try-it/menu/{j}"));
    assert!(!item(&g, 5).expect("Paste").flags.contains(&Flag::Enabled));
    click_node(&mut g, "page/try-it/menu/4");
    assert_eq!(report(&g), "Chose Copy (pointer)");
    assert!(item(&g, 4).is_none(), "the menu closes once an item is chosen");
    assert!(g.secondary(x, y));
    assert!(item(&g, 5).expect("Paste").flags.contains(&Flag::Enabled));
    g.key(&KeyInput::new(Key::Escape));
    assert_eq!(report(&g), "Closed with Escape");
    assert!(item(&g, 5).is_none());
}

/// The Context menus page scrolled so its Try it area runs past the window's bottom, with the
/// live menu opened by a right-click 52 units above that bottom.
fn menu_near_the_windows_bottom() -> Gallery {
    let mut g = Gallery::new(WIDTH, HEIGHT);
    g.open(g.page_names().iter().position(|n| *n == "Context menus").unwrap());
    let c = g.content();
    g.pointer(&InputState::from_raw(c.x + c.w / 2, HEIGHT / 2, 0, 0, 0));
    g.wheel(-14);
    assert_eq!(g.scroll(), 560);
    let area = bounds(&g, "page/try-it").expect("live area");
    assert!(area[1] + area[3] > HEIGHT, "the area ends in view: {area:?}");
    let (x, y) = (area[0] + 40, HEIGHT - 52);
    assert!(g.secondary(x, y));
    g.pointer(&InputState::from_raw(x, y, 0, 0, 0));
    g
}

#[test]
fn the_live_menu_opens_inside_the_part_of_its_area_the_window_shows() {
    let g = menu_near_the_windows_bottom();
    let tree = g.tree();
    let menu = tree.children.iter().find(|n| n.key == "page/try-it/menu").expect("the menu");
    assert!(menu.bounds[1] + menu.bounds[3] <= i64::from(HEIGHT), "the menu runs below the window: {:?}", menu.bounds);
    for j in [0, 1, 3, 4, 5, 7, 8] {
        let n = tree.children.iter().find(|n| n.key == format!("page/try-it/menu/{j}"));
        assert!(n.is_some_and(|n| n.flags.contains(&Flag::Visible)), "item {j} cannot be seen");
    }
}

#[test]
fn a_press_on_the_sidebar_only_closes_the_live_menu() {
    let mut g = menu_near_the_windows_bottom();
    let page = g.current();
    let buttons = g.page_names().iter().position(|n| *n == "Buttons").unwrap();
    let row = g.row(buttons);
    click(&mut g, row.x + row.w / 2, row.y + row.h / 2);
    assert_eq!(g.current(), page, "the press that closed the menu also opened another page");
    assert!(bounds(&g, "page/try-it/menu/0").is_none(), "the menu stayed open");
    assert_eq!(report(&g), "Closed by a press outside it; that press went no further");
}
