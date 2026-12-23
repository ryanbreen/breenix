//! The context menu's placement, clicks, and keys, and the menu bar's heading hover and arrow
//! keys (the widget plan's context-menu part).
use libbui::{
    shortcut::Shortcut,
    tree::{Flag, Node},
    widget::{
        context_menu::ContextMenu,
        group::{floating_reach, floating_rim},
        menu_bar::{Menu, MenuBar},
        menu_panel::{MenuEvent, MenuItem},
        Widget,
    },
    InputState, Key, KeyInput, Rect, Theme,
};

const WINDOW: Rect = Rect::new(0, 0, 600, 400);

fn items() -> Vec<MenuItem> {
    vec![
        MenuItem::new(&b"Open"[..], 1, Shortcut::cmd(b'o')),
        MenuItem::separator(),
        MenuItem::disabled(&b"Paste"[..], 2, Shortcut::cmd(b'v')),
        MenuItem::new(format!("Copy {}", "sketch.png").into_bytes(), 3, Shortcut::cmd(b'c')),
        MenuItem::checkable(&b"Show Hidden Files"[..], 4, Shortcut::NONE, true),
    ]
}

fn nodes(menu: &ContextMenu, theme: &Theme) -> Vec<Node> {
    menu.tree_nodes("menu", None, WINDOW, theme)
}

fn item(menu: &ContextMenu, theme: &Theme, i: usize) -> Node {
    let key = format!("menu/{i}");
    nodes(menu, theme).into_iter().find(|n| n.key == key).unwrap_or_else(|| panic!("no {key}"))
}

fn centre(n: &Node) -> (i32, i32) {
    ((n.bounds[0] + n.bounds[2] / 2) as i32, (n.bounds[1] + n.bounds[3] / 2) as i32)
}

fn input((x, y): (i32, i32), now: u32, before: u32) -> InputState { InputState::from_raw(x, y, now, before, 0) }
fn press(at: (i32, i32)) -> InputState { input(at, 1, 0) }
fn drag(at: (i32, i32)) -> InputState { input(at, 1, 1) }
fn release(at: (i32, i32)) -> InputState { input(at, 0, 1) }

/// The panel and its shadow (`floating_reach`) inside `within`.
fn inside(panel: Rect, within: Rect, theme: &Theme) -> bool {
    let r = floating_reach(&panel, theme);
    r.x >= within.x && r.y >= within.y && r.right() <= within.right() && r.bottom() <= within.bottom()
}

#[test]
fn near_the_right_and_bottom_edges_it_opens_left_of_and_above_the_point_and_a_tall_menu_scrolls() {
    let theme = *Theme::active();
    let rim = floating_rim(&theme);
    let middle = ContextMenu::open(items(), (200, 100), WINDOW, &theme).rect();
    assert_eq!((middle.x, middle.y), (200, 100), "its corner is at the point");

    let right = ContextMenu::open(items(), (WINDOW.right() - 10, 100), WINDOW, &theme).rect();
    assert!(inside(right, WINDOW, &theme) && right.right() <= WINDOW.right() - 10, "right edge: {right:?}");
    assert_eq!((right.y, right.w), (100, middle.w));

    let bottom = ContextMenu::open(items(), (200, WINDOW.bottom() - 10), WINDOW, &theme).rect();
    assert!(inside(bottom, WINDOW, &theme) && bottom.bottom() <= WINDOW.bottom() - 10, "bottom edge: {bottom:?}");
    assert_eq!((bottom.x, bottom.h), (200, middle.h));

    // Taller than its room: as tall as the room, and End brings the last item into view.
    let short = Rect::new(0, 0, 600, 160);
    let many: Vec<MenuItem> = (1..=20).map(|i| MenuItem::new(format!("Folder {i}").into_bytes(), i, Shortcut::NONE)).collect();
    let mut menu = ContextMenu::open(many, (100, 50), short, &theme);
    assert!(inside(menu.rect(), short, &theme) && menu.rect().h == short.h - 2 * rim, "{:?}", menu.rect());
    let visible = |menu: &ContextMenu, i| item(menu, &theme, i).flags.contains(&Flag::Visible);
    assert!(visible(&menu, 0) && !visible(&menu, 19));
    // A press on the foot's arrow strip scrolls a row and only scrolls: released on the row it
    // scrolled under the pointer, it chooses no item (DEV-655).
    let r = menu.rect();
    let foot = (r.x + r.w / 2, r.bottom() - 1);
    menu.update(&input(foot, 0, 0));
    assert_eq!(menu.update(&press(foot)), MenuEvent::None);
    assert!(!visible(&menu, 0) && visible(&menu, 1), "the strip scrolls one row");
    let row = centre(&item(&menu, &theme, 2));
    menu.update(&drag(row));
    assert_eq!((menu.update(&release(row)), menu.is_open()), (MenuEvent::None, true));
    menu.key(&KeyInput::new(Key::End));
    assert!(visible(&menu, 19) && !visible(&menu, 0), "End scrolls to the last item");
}

#[test]
fn the_wheel_clears_the_highlight_so_return_chooses_no_row_it_moved() {
    let theme = *Theme::active();
    let short = Rect::new(0, 0, 600, 160);
    let many: Vec<MenuItem> = (1..=20).map(|i| MenuItem::new(format!("Folder {i}").into_bytes(), i, Shortcut::NONE)).collect();
    let mut menu = ContextMenu::open(many, (100, 50), short, &theme);
    menu.update(&release((100, 50)));
    let first = centre(&item(&menu, &theme, 0));
    menu.update(&input(first, 0, 0));
    assert_eq!(menu.highlighted(), Some(0));
    // The rows move under a still pointer: Folder 1 scrolls out and Folder 2 comes under it.
    menu.scroll_by(1);
    assert!(!item(&menu, &theme, 0).flags.contains(&Flag::Visible));
    assert_eq!(menu.highlighted(), None);
    assert_eq!(menu.key(&KeyInput::new(Key::Enter)), MenuEvent::None);
    assert!(menu.is_open());
}

#[test]
fn a_right_click_leaves_it_open_then_a_click_chooses_and_escape_or_an_outside_press_closes() {
    let theme = *Theme::active();
    let at = (200, 100);

    // A plain right-click: the release where it was pressed leaves the menu open.
    let mut menu = ContextMenu::open(items(), at, WINDOW, &theme);
    assert_eq!(menu.update(&release(at)), MenuEvent::None);
    assert!(menu.is_open());
    let copy = centre(&item(&menu, &theme, 3));
    assert_eq!(menu.update(&press(copy)), MenuEvent::None);
    assert_eq!(menu.update(&release(copy)), MenuEvent::Activated(3));
    assert!(!menu.is_open());

    // Press, drag onto an item, release: chosen. A disabled item cannot be.
    let mut menu = ContextMenu::open(items(), at, WINDOW, &theme);
    let open = centre(&item(&menu, &theme, 0));
    menu.update(&drag(open));
    assert_eq!(menu.update(&release(open)), MenuEvent::Activated(1));
    let mut menu = ContextMenu::open(items(), at, WINDOW, &theme);
    let paste = centre(&item(&menu, &theme, 2));
    menu.update(&drag(paste));
    assert_eq!(menu.update(&release(paste)), MenuEvent::None, "Paste is disabled");
    assert!(menu.is_open());

    let mut menu = ContextMenu::open(items(), at, WINDOW, &theme);
    menu.update(&release(at));
    assert_eq!(menu.key(&KeyInput::new(Key::Escape)), MenuEvent::Closed);
    assert!(!menu.is_open());

    // A press outside closes it and is reported, so the app does not pass it on.
    let mut menu = ContextMenu::open(items(), at, WINDOW, &theme);
    menu.update(&release(at));
    assert_eq!(menu.update(&press((50, 50))), MenuEvent::Closed);
    assert!(!menu.is_open());
}

#[test]
fn keys_skip_separators_and_disabled_items_wrap_and_jump_by_letter() {
    let theme = *Theme::active();
    let mut menu = ContextMenu::open(items(), (200, 100), WINDOW, &theme);
    let mut key = |k: KeyInput| { let e = menu.key(&k); (e, menu.highlighted()) };
    assert_eq!(key(KeyInput::new(Key::Down)), (MenuEvent::None, Some(0)));
    assert_eq!(key(KeyInput::new(Key::Down)), (MenuEvent::None, Some(3)), "past the separator and Paste");
    assert_eq!(key(KeyInput::new(Key::Down)), (MenuEvent::None, Some(4)));
    assert_eq!(key(KeyInput::new(Key::Down)), (MenuEvent::None, Some(0)), "wraps");
    assert_eq!(key(KeyInput::new(Key::Up)), (MenuEvent::None, Some(4)), "wraps back");
    assert_eq!(key(KeyInput::new(Key::Home)), (MenuEvent::None, Some(0)));
    assert_eq!(key(KeyInput::new(Key::End)), (MenuEvent::None, Some(4)));
    assert_eq!(key(KeyInput::text("p")), (MenuEvent::None, Some(4)), "no enabled item starts with p");
    assert_eq!(key(KeyInput::text("C")), (MenuEvent::None, Some(3)));
    let tree = nodes(&menu, &theme);
    let hovered: Vec<&str> = tree.iter().filter(|n| n.flags.contains(&Flag::Hovered)).map(|n| n.key.as_str()).collect();
    assert_eq!(hovered, ["menu/3"]);
    assert_eq!(tree.iter().find(|n| n.key == "menu/3").unwrap().value, serde_json::json!("Cmd+C"));
    assert_eq!(menu.key(&KeyInput::new(Key::Enter)), MenuEvent::Activated(3));
}

#[test]
fn hovering_a_heading_lights_only_it_and_arrows_move_between_open_menus() {
    let theme = *Theme::active();
    let menus = ["File", "Edit", "View"].map(|label| Menu {
        label: label.as_bytes(),
        items: vec![MenuItem::new(label.as_bytes().to_vec(), 1, Shortcut::NONE)],
    });
    let mut bar = MenuBar::new(Rect::new(0, 0, 600, 0), menus.into());
    bar.layout(&theme);
    let tree = |bar: &MenuBar| bar.tree_nodes("bar", None, WINDOW, &theme);
    let heading = |bar: &MenuBar, i: usize| tree(bar).into_iter().find(|n| n.key == format!("bar/{i}")).unwrap();
    let edit = centre(&heading(&bar, 1));
    bar.update(&input(edit, 0, 0), &theme);
    let lit: Vec<String> = tree(&bar).into_iter().filter(|n| n.flags.contains(&Flag::Hovered)).map(|n| n.key).collect();
    assert_eq!(lit, ["bar/1"], "only the heading under the pointer");

    bar.update(&press(edit), &theme);
    bar.update(&release(edit), &theme);
    let open = |bar: &MenuBar| (0..3).find(|&i| heading(bar, i).flags.contains(&Flag::Expanded));
    assert_eq!(open(&bar), Some(1));
    bar.key(&KeyInput::new(Key::Right));
    assert_eq!(open(&bar), Some(2));
    bar.key(&KeyInput::new(Key::Right));
    assert_eq!(open(&bar), Some(0), "wraps to the first menu");
    bar.key(&KeyInput::new(Key::Left));
    assert_eq!(open(&bar), Some(2));
}
