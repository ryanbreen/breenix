//! The rows a list shares with the file browser: long lists, and the launcher, its first user.
use libbui::tree::{Role, Tree};
use libbui::widget::list::{List, ListEvent, ListItem};
use libbui::widget::Widget;
use libbui::{InputState, Key, KeyInput, Rect, Theme};
use libgfx::ttf_font::{CachedFont, Font};

#[allow(dead_code)]
#[path = "."]
mod blauncher {
    #[path = "../../../userspace/programs/src/blauncher/catalog.rs"]
    pub mod catalog;
    #[path = "../../../userspace/programs/src/blauncher/layout.rs"]
    pub mod layout;
    #[path = "../../../userspace/programs/src/blauncher/view.rs"]
    pub mod view;
}
use blauncher::{catalog, layout::Layout, view::State};

fn inside(row: Rect, view: Rect) -> bool {
    row.y >= view.y && row.bottom() <= view.bottom()
}

#[test]
fn five_thousand_rows_report_only_those_in_view() {
    let items = (0..5000).map(|i| ListItem::new(&format!("row-{i}"), &format!("Row {i}"))).collect();
    let mut list = List::new(Rect::new(0, 0, 200, 300), 24, items);
    list.set_offset(60_000);
    let theme = Theme::active();
    let mut nodes = list.tree_nodes("list", None, list.rect(), theme);
    let rows: Vec<_> = nodes.iter().filter(|n| n.role == Role::Listitem).collect();
    let visible = list.visible();
    assert!(visible.contains(&2500) && visible.len() <= 14, "{visible:?}");
    assert_eq!(rows.len(), visible.len());
    assert_eq!(rows[0].key, format!("list/row-{}", visible.start));
    assert_eq!(nodes[0].value, serde_json::json!({"count": 5000, "first": visible.start, "selected": null}));
    // The window's tree page holds it whole.
    let tree = Tree { root: nodes.remove(0), children: nodes };
    let mut page = vec![0; 16 * 1024];
    tree.write(&mut page).unwrap();
    assert_eq!(Tree::parse(&page).unwrap(), tree);
}

/// The launcher over the shipped catalog, laid out as its window does.
fn launcher() -> State {
    let shipped = include_str!("../../../userspace/programs/share/applications/catalog");
    let (entries, errors) = catalog::parse(shipped);
    assert!(errors.is_empty() && entries.len() > 12, "the shipped catalog is longer than the panel");
    let mut state = State::new(&entries);
    state.place(&Layout::opening(None, 14.0, 1, 532, 800, 0));
    state
}

#[test]
fn the_last_program_is_reachable_by_arrows_and_by_wheel() {
    let mut state = launcher();
    let list = &mut state.list;
    let last = list.items().len() - 1;
    assert_eq!((list.selected(), list.offset()), (Some(0), 0), "opens at the top");
    assert!(!list.visible().contains(&last));
    for to in 1..=last {
        assert_eq!(list.key(&KeyInput::new(Key::Down)), ListEvent::Selected(to));
        assert!(inside(list.rect_of(to), list.rect()), "row {to} selected out of view");
    }
    assert_eq!(list.key(&KeyInput::new(Key::Enter)), ListEvent::Activated(last));

    let mut state = launcher();
    let list = &mut state.list;
    for _ in 0..last {
        list.scroll(-1);
    }
    let r = list.rect_of(last);
    assert!(inside(r, list.rect()), "the wheel stopped short of the last program");
    // A double-click opens it on the second release, unless the pointer has left the row.
    let at = |y: i32, now: u32, before: u32, ms: u64| InputState::from_raw(r.x + 40, y, now, before, ms);
    let (on, off) = (r.y + r.h / 2, r.y - r.h);
    assert_eq!(list.update(&at(on, 1, 0, 1000)), ListEvent::Selected(last));
    assert_eq!(list.update(&at(on, 0, 1, 1050)), ListEvent::None);
    assert_eq!(list.update(&at(on, 1, 0, 1200)), ListEvent::None);
    assert_eq!(list.update(&at(off, 0, 1, 1250)), ListEvent::None);
    for (ms, second) in [(2000, ListEvent::None), (2200, ListEvent::Activated(last))] {
        assert_eq!(list.update(&at(on, 1, 0, ms)), ListEvent::None);
        assert_eq!(list.update(&at(on, 0, 1, ms + 50)), second);
    }
}

#[test]
fn the_launcher_fits_the_display_at_the_largest_font() {
    let sans = Font::parse(include_bytes!("../../../fonts/DejaVuSans.ttf")).unwrap();
    let font = CachedFont::with_default_cache(sans);
    // The font's size, the display's height and scale, and how many catalog lines are bad.
    for (size, screen_h, scale, errors, rows) in
        [(14.0, 800, 1, 0, 12), (28.0, 1600, 2, 0, 6), (28.0, 1600, 2, 1, 5), (28.0, 800, 1, 0, 6)] {
        let full = Layout::opening(Some(&font), size, scale, 532 * scale as i32, screen_h, errors);
        // The window is as tall as the panel; bwm puts it a fifth of the way down the display,
        // or higher to fit, and its bottom bar takes the clicks on the last 42 units.
        let top = (screen_h / 5).min(screen_h - full.h).max(0);
        let bar = screen_h - 42 * scale as i32;
        for wheel in [false, true] {
            let mut state = launcher();
            let last = state.list.items().len() - 1;
            let layout = Layout::new(Some(&font), size, scale, 532 * scale as i32, full.h).panel(last + 1, errors);
            assert_eq!(layout.h, full.h, "the open window's panel is the one it was sized for");
            state.place(&layout);
            for _ in 0..last {
                if wheel { state.list.scroll(-1) } else { state.list.key(&KeyInput::new(Key::Down)); }
            }
            let r = state.list.rect_of(last);
            assert!(inside(r, state.list.rect()));
            let bottom = top + r.bottom() * scale as i32;
            assert!(top + r.y * scale as i32 >= 0 && bottom <= bar, "size {size}: the last program ends at {bottom}, the bar starts at {bar}");
            assert!(top + full.h <= bar, "size {size}: the foot is under the bar");
            assert_eq!(state.list.rect().h / r.h, rows, "size {size}, {errors} errors");
        }
    }
}

#[test]
fn a_first_click_that_was_canceled_is_not_half_of_a_double_click() {
    let items = (0..5).map(|i| ListItem::new(&format!("row-{i}"), "Row")).collect();
    let mut list = List::new(Rect::new(0, 0, 200, 300), 24, items);
    let r = list.rect_of(1);
    let at = |y: i32, now: u32, before: u32, ms: u64| InputState::from_raw(r.x + 40, y, now, before, ms);
    let (on, off) = (r.y + r.h / 2, r.y + 2 * r.h);
    // The first press is released on another row, or taken away with no release at all.
    for (ms, (y, before)) in [(1000, (off, 1)), (5000, (on, 0))] {
        list.update(&at(on, 1, 0, ms));
        assert_eq!(list.update(&at(y, 0, before, ms + 50)), ListEvent::None);
        list.update(&at(on, 1, 0, ms + 150));
        assert_eq!(list.update(&at(on, 0, 1, ms + 200)), ListEvent::None, "one whole click opened the row");
        // That click was whole, so the next one makes two.
        list.update(&at(on, 1, 0, ms + 300));
        assert_eq!(list.update(&at(on, 0, 1, ms + 350)), ListEvent::Activated(1));
    }
}
