//! The launcher, over the shipped catalog.
use libbui::widget::Widget;
use libbui::{InputState, Key, KeyInput, Rect};

#[allow(dead_code)]
#[path = "."]
mod blauncher {
    #[path = "../../../userspace/programs/src/blauncher/catalog.rs"]
    pub mod catalog;
    #[path = "../../../userspace/programs/src/blauncher/layout.rs"]
    pub mod layout;
    #[path = "../../../userspace/programs/src/blauncher/node.rs"]
    pub mod node;
    #[path = "../../../userspace/programs/src/blauncher/view.rs"]
    pub mod view;
}
use blauncher::{catalog, layout, view::{Act, View}};

fn inside(row: Rect, view: Rect) -> bool {
    row.y >= view.y && row.bottom() <= view.bottom()
}

/// The launcher over the shipped catalog on a display `screen_h` tall, laid out as its window
/// does, and that window's height.
fn launcher(screen_h: i32, bad_lines: usize) -> (View, i32) {
    let shipped = include_str!("../../../userspace/programs/share/applications/catalog");
    let (entries, errors) = catalog::parse(&format!("{shipped}{}", "bad\n".repeat(bad_lines)));
    assert!(errors.len() == bad_lines && entries.len() > 12, "the shipped catalog is longer than the panel");
    let size = layout::window(screen_h, bad_lines);
    let mut view = View::new((entries, errors));
    view.layout(size);
    (view, size.1)
}

#[test]
fn the_last_program_is_reachable_by_arrows_and_by_wheel() {
    // The display's height, how many catalog lines are bad, and the rows there is room for.
    for (screen_h, bad_lines, rows) in [(800, 0, 12), (600, 0, 8), (600, 3, 6)] {
        let (mut view, h) = launcher(screen_h, bad_lines);
        // bwm puts the window a fifth of the way down the display, or higher to fit, and its
        // bottom bar takes the clicks on the last 42 units.
        assert!(screen_h / 5 + h <= screen_h - 42, "{h} is too tall for {screen_h}");
        assert_eq!(view.list.rect().h / view.list.rect_of(0).h, rows, "{screen_h}, {bad_lines} bad lines");
        let last = view.list.items().len() - 1;
        assert_eq!((view.list.selected(), view.list.offset()), (Some(0), 0), "opens at the top");
        assert!(!view.list.visible().contains(&last));
        for to in 1..=last {
            assert_eq!(view.key(&KeyInput::new(Key::Down)), Act::Redraw);
            assert_eq!(view.list.selected(), Some(to));
            assert!(inside(view.list.rect_of(to), view.list.rect()), "row {to} selected out of view");
        }
        assert_eq!(view.key(&KeyInput::new(Key::Enter)), Act::Launch);

        let (mut view, _) = launcher(screen_h, bad_lines);
        for _ in 0..last {
            view.wheel(-1);
        }
        let r = view.list.rect_of(last);
        assert!(inside(r, view.list.rect()), "the wheel stopped short of the last program");
        // A double-click opens it on the second release, unless the pointer has left the row.
        let at = |y: i32, now: u32, before: u32, ms: u64| InputState::from_raw(r.x + 40, y, now, before, ms);
        let (on, off) = (r.y + r.h / 2, r.y - r.h);
        let mut click = |up_at: i32, ms: u64| {
            view.pointer(&at(on, 1, 0, ms));
            view.pointer(&at(up_at, 0, 1, ms + 50)) == Act::Launch
        };
        assert_eq!([click(on, 1000), click(off, 1200), click(on, 2000), click(on, 2200)], [false, false, false, true]);
        assert_eq!(view.chosen().map(|app| app.name.as_str()), Some(view.list.items()[last].name.as_str()));
    }
}

#[test]
fn the_launcher_searches_as_the_field_changes_and_keeps_a_failed_choice() {
    let (mut view, _) = launcher(800, 0);
    let all = view.list.items().len();
    view.key(&KeyInput::new(Key::Down));
    view.failed("Missing program: /x".into());
    // Return's own text, and a move of the caret, are no new search.
    for key in [KeyInput::text("\r"), KeyInput::new(Key::Left), KeyInput::new(Key::Enter)] {
        view.key(&key);
        assert_eq!((view.list.selected(), &view.tree().root.value["error"]), (Some(1), &"Missing program: /x".into()));
    }
    view.key(&KeyInput::text("lOg"));
    let tree = view.tree();
    assert_eq!((&tree.root.value["query"], &tree.root.value["selected"]), (&"lOg".into(), &0.into()));
    assert!(tree.root.value["error"].is_null() && view.list.items().len() < all);
    // A press in the list leaves the search field the keyboard; one off the panel dismisses.
    let press = |x, y| InputState::from_raw(x, y, 1, 0, 9000);
    view.pointer(&press(100, 100));
    view.key(&KeyInput::new(Key::Backspace));
    assert_eq!(view.search.text(), "lO");
    assert_eq!(view.pointer(&press(0, 0)), Act::Close);
    assert_eq!(view.key(&KeyInput::new(Key::Escape)), Act::Close);
}
