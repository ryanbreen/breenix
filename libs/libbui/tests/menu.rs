//! The menu bar's clicks and its room for text (ruling DEV-645).
use libbui::{
    shortcut::Shortcut,
    text::ScaledText,
    tree::Node,
    widget::{menu_bar::{bar_height, line_height, Menu, MenuBar, MenuEvent, MenuItem, Metrics}, Widget},
    InputState, Rect, Theme,
};
use libgfx::ttf_font::{CachedFont, Font};

const WIDTH: i32 = 400;

fn bar(theme: &Theme) -> MenuBar {
    let mut bar = MenuBar::new(Rect::new(0, 0, WIDTH, 22), vec![
        Menu { label: b"File", items: vec![
            MenuItem::new(b"New", 1, Shortcut::cmd(b'N')),
            MenuItem::separator(),
            MenuItem::new(b"Quit", 2, Shortcut::cmd(b'Q')),
        ] },
        Menu { label: b"Session", items: vec![
            MenuItem::new(b"Host Session...", 3, Shortcut::NONE),
            MenuItem::new(b"Join Session...", 4, Shortcut::NONE),
        ] },
    ]);
    bar.layout(theme);
    bar
}

fn nodes(bar: &MenuBar, theme: &Theme) -> Vec<Node> {
    bar.tree_nodes("menu", None, Rect::new(0, 0, WIDTH, 600), theme)
}

fn bounds(bar: &MenuBar, theme: &Theme, key: &str) -> Rect {
    let b = nodes(bar, theme).into_iter().find(|n| n.key == key).unwrap_or_else(|| panic!("no {key}")).bounds;
    Rect::new(b[0] as i32, b[1] as i32, b[2] as i32, b[3] as i32)
}

fn centre(r: Rect) -> (i32, i32) { (r.x + r.w / 2, r.y + r.h / 2) }

fn send(bar: &mut MenuBar, theme: &Theme, (x, y): (i32, i32), now: u32, before: u32) -> MenuEvent {
    bar.update(&InputState::from_raw(x, y, now, before, 0), theme)
}
fn press(bar: &mut MenuBar, theme: &Theme, at: (i32, i32)) -> MenuEvent { send(bar, theme, at, 1, 0) }
fn release(bar: &mut MenuBar, theme: &Theme, at: (i32, i32)) -> MenuEvent { send(bar, theme, at, 0, 1) }
fn drag(bar: &mut MenuBar, theme: &Theme, at: (i32, i32)) -> MenuEvent { send(bar, theme, at, 1, 1) }
fn hover(bar: &mut MenuBar, theme: &Theme, at: (i32, i32)) -> MenuEvent { send(bar, theme, at, 0, 0) }

fn open_index(bar: &MenuBar, theme: &Theme) -> Option<usize> {
    nodes(bar, theme).iter().filter(|n| n.key.matches('/').count() == 1)
        .position(|n| n.flags.contains(&libbui::tree::Flag::Expanded))
}

#[test]
fn pressing_the_open_menus_heading_closes_it_and_its_release_does_not_reopen_it() {
    let theme = *Theme::active();
    let mut bar = bar(&theme);
    let file = centre(bounds(&bar, &theme, "menu/0"));
    press(&mut bar, &theme, file);
    release(&mut bar, &theme, file);
    assert_eq!(open_index(&bar, &theme), Some(0), "a click on File opens it");
    press(&mut bar, &theme, file);
    assert!(!bar.is_open(), "a press on the open menu's heading closes it");
    assert_eq!(release(&mut bar, &theme, file), MenuEvent::None);
    assert!(!bar.is_open(), "the release that follows leaves it closed");
    press(&mut bar, &theme, file);
    assert_eq!(open_index(&bar, &theme), Some(0), "the next press opens it again");
}

#[test]
fn pressing_another_heading_switches_to_its_menu() {
    let theme = *Theme::active();
    let mut bar = bar(&theme);
    let (file, session) = (centre(bounds(&bar, &theme, "menu/0")), centre(bounds(&bar, &theme, "menu/1")));
    press(&mut bar, &theme, file);
    release(&mut bar, &theme, file);
    press(&mut bar, &theme, session);
    assert_eq!(open_index(&bar, &theme), Some(1));
    release(&mut bar, &theme, session);
    assert_eq!(open_index(&bar, &theme), Some(1), "its release leaves Session open");
}

#[test]
fn moving_over_another_heading_while_a_menu_is_open_switches_to_it() {
    let theme = *Theme::active();
    let mut bar = bar(&theme);
    let (file, session) = (centre(bounds(&bar, &theme, "menu/0")), centre(bounds(&bar, &theme, "menu/1")));
    press(&mut bar, &theme, file);
    release(&mut bar, &theme, file);
    hover(&mut bar, &theme, session);
    assert_eq!(open_index(&bar, &theme), Some(1), "with the button up");
    drag(&mut bar, &theme, file);
    assert_eq!(open_index(&bar, &theme), Some(0), "and with it held");
}

#[test]
fn pressing_a_heading_and_releasing_on_an_item_chooses_it() {
    let theme = *Theme::active();
    let mut bar = bar(&theme);
    let session = centre(bounds(&bar, &theme, "menu/1"));
    press(&mut bar, &theme, session);
    let join = centre(bounds(&bar, &theme, "menu/1/1"));
    drag(&mut bar, &theme, join);
    assert_eq!(bar.highlighted(), Some(1));
    assert_eq!(release(&mut bar, &theme, join), MenuEvent::Activated(4));
    assert!(!bar.is_open(), "choosing an item closes the menu");
}

/// Rows about 1.9 lines tall, with the text inside them, at the look's body size and a much
/// larger one; the bar grows with them, and a menu at the bar's right end stays inside it.
#[test]
fn rows_fit_their_text_at_two_sizes_and_the_panel_stays_inside_the_window() {
    let font = CachedFont::with_default_cache(Font::parse(include_bytes!("../../../fonts/DejaVuSans.ttf")).unwrap());
    let base = *Theme::active();
    let mut heights = Vec::new();
    for body in [base.text.body, base.text.body * 2.0] {
        let mut theme = base;
        theme.text.body = body;
        let m = Metrics::of(&theme);
        let line = ScaledText::new((!theme.use_bitmap_font).then_some(&font), body, 1).line_h;
        assert_eq!(m.line, line, "body {body}: the font's line height");
        assert_eq!(line_height(&theme), line);
        assert!(m.row * 10 >= line * 18 && m.row * 10 <= line * 20, "body {body}: row {} for line {line}", m.row);
        assert!(m.bar >= m.row && bar_height(&theme) == m.bar);

        let mut bar = bar(&theme);
        assert_eq!(bar.height(), m.bar, "the bar takes its own height, not the one it was given");
        let file = centre(bounds(&bar, &theme, "menu/0"));
        press(&mut bar, &theme, file);
        let panel = bar.open_panel().unwrap();
        assert!(panel.y > bar.height(), "body {body}: the panel stands below the bar");
        let quit = bounds(&bar, &theme, "menu/0/2");
        assert!(quit.y + quit.h + m.pad_y <= panel.y + panel.h);
        for row in [bounds(&bar, &theme, "menu/0/0"), quit] {
            assert_eq!(row.h, m.row);
            // The line, where the item draws it, with a third of a line clear above and below.
            // The item centres its em, so the taller line box sits a little low in the row.
            let top = row.y + (row.h - libbui::text::text_height(&theme)) / 2;
            let room = line / 3;
            assert!(top - room >= row.y && top + line + room <= row.y + row.h, "body {body}: line {line} in {row:?}");
        }
        heights.push((line, m.bar));

        // Session at the right end of a bar that ends just past it: its panel moves left to
        // end with the bar.
        let menus = || [b"File" as &'static [u8], b"Edit", b"View", b"Window", b"Session"].map(|label| Menu {
            label, items: vec![MenuItem::new(b"Host Session...", 3, Shortcut::NONE)] }).into();
        let mut wide = MenuBar::new(Rect::new(0, 0, 10 * WIDTH, 22), menus());
        wide.layout(&theme);
        let mut narrow = MenuBar::new(Rect::new(0, 0, bounds(&wide, &theme, "menu/4").right() + 4, 22), menus());
        narrow.layout(&theme);
        let heading = bounds(&narrow, &theme, "menu/4");
        press(&mut narrow, &theme, centre(heading));
        let panel = narrow.open_panel().unwrap();
        let rim = libbui::widget::group::floating_rim(&theme);
        assert!(panel.x - rim >= 0 && panel.x < heading.x && panel.right() + rim == narrow.rect().right(), "body {body}: {panel:?}");
    }
    // A TTF look's text grows with its size, and the bar with it; the bitmap font has one size.
    let ((line0, bar0), (line1, bar1)) = (heights[0], heights[1]);
    assert_eq!(bar1 > bar0, line1 > line0, "the bar grows with its text: {heights:?}");
    assert_eq!(line1 > line0, !base.use_bitmap_font, "the text grows unless the font is the bitmap font");
}

/// Gus Kit's File menu: New, Open, Save, Save As, and Quit.
fn gus_kit_file(theme: &Theme, area: Rect) -> MenuBar {
    let mut bar = MenuBar::new(Rect::new(0, 0, area.w, 0), vec![Menu { label: b"File", items: vec![
        MenuItem::new(b"New", 1, Shortcut::cmd(b'N')),
        MenuItem::new(b"Open", 2, Shortcut::cmd(b'O')),
        MenuItem::new(b"Save", 3, Shortcut::cmd(b'S')),
        MenuItem::new(b"Save As", 4, Shortcut::cmd_shift(b'S')),
        MenuItem::new(b"Quit", 5, Shortcut::cmd(b'Q')),
    ] }]);
    bar.layout(theme);
    bar.set_area(area);
    bar
}

fn shown(bar: &MenuBar, theme: &Theme, key: &str) -> bool {
    nodes(bar, theme).into_iter().find(|n| n.key == key).unwrap().flags.contains(&libbui::tree::Flag::Visible)
}

/// In four clients too short or too narrow for File at full size, a click on File that does not
/// move opens it and returns no action, since the panel stays below the bar. The panel and its
/// shadow stay inside the client, the rows it shows hold a line of text, and the bar's tree node
/// covers the shadow's foot. New can be chosen by dragging from the heading, and Quit by pressing
/// the foot's arrow strip until it shows, or from the keyboard.
#[test]
fn a_panel_stays_inside_a_short_or_narrow_client_and_a_still_click_chooses_nothing() {
    use libbui::{widget::group::floating_reach, Key, KeyInput};
    let theme = *Theme::active();
    let m = Metrics::of(&theme);
    let mut full = gus_kit_file(&theme, Rect::new(0, 0, 800, 4096));
    let file = centre(bounds(&full, &theme, "menu/0"));
    press(&mut full, &theme, file);
    let natural_reach = floating_reach(&full.open_panel().unwrap(), &theme);
    for area in [
        // Rows tighten under the bar.
        Rect::new(0, 0, 800, natural_reach.bottom() - m.row / 2),
        // Gus Kit's client at 100 units, and at the window manager's least frame height.
        Rect::new(0, 0, 800, 100),
        Rect::new(0, 0, 800, 86),
        // The panel narrows to the client.
        Rect::new(0, 0, natural_reach.w * 2 / 3, 600),
    ] {
        let mut bar = gus_kit_file(&theme, area);
        let file = centre(bounds(&bar, &theme, "menu/0"));
        assert_eq!(press(&mut bar, &theme, file), MenuEvent::None);
        assert_eq!(release(&mut bar, &theme, file), MenuEvent::None, "{area:?}: a still click on File chooses nothing");
        assert!(bar.is_open(), "{area:?}: and leaves File open");
        let panel = bar.open_panel().unwrap();
        let reach = floating_reach(&panel, &theme);
        assert!(panel.y >= bar.height(), "{area:?}: panel {panel:?} covers the bar");
        assert!(reach.x >= area.x && reach.y >= area.y && reach.right() <= area.right() && reach.bottom() <= area.bottom(),
            "{area:?}: panel {panel:?} reaches {reach:?}");
        assert_eq!(bounds(&bar, &theme, "menu").bottom(), reach.bottom(), "{area:?}: the tree covers the shadow's foot");
        for i in 0..5 {
            let key = format!("menu/0/{i}");
            if shown(&bar, &theme, &key) {
                let row = bounds(&bar, &theme, &key);
                assert!(row.h >= m.line && row.h <= m.row && row.y >= panel.y && row.bottom() <= panel.bottom(), "{area:?}: {row:?} in {panel:?}");
            }
        }

        // The foot's arrow strip brings Quit into view, and a click chooses it.
        let mut presses = 0;
        while !shown(&bar, &theme, "menu/0/4") {
            assert!(presses < 5, "{area:?}: Quit never shows");
            let foot = (panel.x + panel.w / 2, panel.bottom() - 1);
            press(&mut bar, &theme, foot);
            assert_eq!(release(&mut bar, &theme, foot), MenuEvent::None, "{area:?}: the strip chooses nothing");
            presses += 1;
        }
        assert_eq!(presses > 0, area.h <= 100, "{area:?}: only the shortest clients scroll");
        let quit = centre(bounds(&bar, &theme, "menu/0/4"));
        press(&mut bar, &theme, quit);
        assert_eq!(release(&mut bar, &theme, quit), MenuEvent::Activated(5), "{area:?}");

        // Pressing File and dragging to the first row still chooses New.
        let mut bar = gus_kit_file(&theme, area);
        press(&mut bar, &theme, file);
        let new = centre(bounds(&bar, &theme, "menu/0/0"));
        drag(&mut bar, &theme, new);
        assert_eq!(release(&mut bar, &theme, new), MenuEvent::Activated(1), "{area:?}");

        // Down five times reaches Quit, scrolled into view, and Enter chooses it.
        let mut bar = gus_kit_file(&theme, area);
        press(&mut bar, &theme, file);
        release(&mut bar, &theme, file);
        for _ in 0..5 { bar.key(&KeyInput::new(Key::Down)); }
        assert_eq!(bar.highlighted(), Some(4));
        assert!(shown(&bar, &theme, "menu/0/4"), "{area:?}: Quit shows once highlighted");
        assert_eq!(bar.key(&KeyInput::new(Key::Enter)), MenuEvent::Activated(5));
    }
}


/// A press on an arrow strip only scrolls, wherever the pointer is when the button comes up: on the
/// row the press just scrolled under it, or outside the panel. A strip with nothing left to scroll
/// takes its press too. The next click chooses as usual.
#[test]
fn a_press_on_an_arrow_strip_only_scrolls_wherever_it_is_released() {
    let theme = *Theme::active();
    let mut bar = gus_kit_file(&theme, Rect::new(0, 0, 800, 95));
    let file = centre(bounds(&bar, &theme, "menu/0"));
    press(&mut bar, &theme, file);
    release(&mut bar, &theme, file);
    let panel = bar.open_panel().unwrap();
    let foot = (panel.x + panel.w / 2, panel.bottom() - 1);
    let first_shown = |bar: &MenuBar| (0..5).find(|i| shown(bar, &theme, &format!("menu/0/{i}"))).unwrap();
    // One press past the last that scrolls, so the strip is also pressed at the menu's end.
    let mut at_end = false;
    for presses in 1.. {
        assert!(presses <= 6, "Quit never shows");
        let before = first_shown(&bar);
        press(&mut bar, &theme, foot);
        let after = first_shown(&bar);
        assert_eq!(after, if at_end { before } else { before + 1 }, "press {presses}");
        let row = centre(bounds(&bar, &theme, &format!("menu/0/{after}")));
        // Gus Kit reports a move without its buttons.
        hover(&mut bar, &theme, row);
        let highlighted = bar.highlighted();
        assert_eq!(release(&mut bar, &theme, row), MenuEvent::None, "press {presses}: released on row {after}");
        assert_eq!(highlighted, None, "press {presses}: the strip holds the pointer");
        assert!(bar.is_open(), "press {presses}: and the menu stays open");
        if at_end { break; }
        at_end = shown(&bar, &theme, "menu/0/4");
    }

    press(&mut bar, &theme, foot);
    assert_eq!(release(&mut bar, &theme, (panel.right() + 50, foot.1)), MenuEvent::None);
    assert!(bar.is_open(), "a release outside the panel leaves the menu open");

    let quit = centre(bounds(&bar, &theme, "menu/0/4"));
    press(&mut bar, &theme, quit);
    assert_eq!(release(&mut bar, &theme, quit), MenuEvent::Activated(5), "the next click chooses Quit");
}
