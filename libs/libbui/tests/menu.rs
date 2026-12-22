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

/// In a client too short or too narrow for File at full size, its panel and shadow stay inside
/// the client, its rows still hold a line of text, Quit can still be chosen, and the bar's tree
/// node covers the shadow's foot.
#[test]
fn a_panel_stays_inside_a_short_or_narrow_client_and_quit_stays_choosable() {
    use libbui::widget::group::floating_reach;
    let theme = *Theme::active();
    let m = Metrics::of(&theme);
    let mut full = bar(&theme);
    let file = centre(bounds(&full, &theme, "menu/0"));
    press(&mut full, &theme, file);
    let natural = full.open_panel().unwrap();
    let natural_reach = floating_reach(&natural, &theme);
    // The least a panel of two items and a separator takes, with its shadow.
    let least = floating_reach(&Rect::new(0, 0, 0, 2 * m.pad_y + m.separator + 2 * m.line), &theme).h;
    for area in [
        // Rows tighten under the bar.
        Rect::new(0, 0, WIDTH, natural_reach.bottom() - m.row / 2),
        // Rows of a line each, and the panel moves up over the bar.
        Rect::new(0, 0, WIDTH, least),
        // The panel narrows to the client.
        Rect::new(0, 0, natural_reach.w * 2 / 3, 600),
    ] {
        let mut bar = bar(&theme);
        bar.set_area(area);
        let file = centre(bounds(&bar, &theme, "menu/0"));
        press(&mut bar, &theme, file);
        let panel = bar.open_panel().unwrap();
        let reach = floating_reach(&panel, &theme);
        assert!(reach.x >= area.x && reach.y >= area.y && reach.right() <= area.right() && reach.bottom() <= area.bottom(),
            "{area:?}: panel {panel:?} reaches {reach:?}");
        let tree = bounds(&bar, &theme, "menu");
        assert_eq!(tree.bottom(), reach.bottom(), "{area:?}: the tree covers the shadow's foot");
        let quit = bounds(&bar, &theme, "menu/0/2");
        for row in [bounds(&bar, &theme, "menu/0/0"), quit] {
            assert!(row.h >= m.line && row.h <= m.row && row.y >= panel.y && row.bottom() <= panel.bottom(), "{area:?}: {row:?} in {panel:?}");
        }
        drag(&mut bar, &theme, centre(quit));
        assert_eq!(release(&mut bar, &theme, centre(quit)), MenuEvent::Activated(2), "{area:?}");
    }
}
