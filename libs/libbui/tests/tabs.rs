use libbui::tree::{Flag, Node, Role};
use libbui::widget::tab_bar::{TabBar, TabEvent};
use libbui::widget::Widget;
use libbui::{InputState, Key, KeyInput, Rect, Theme};

/// The first node reported as `name` in a window as big as the bar.
fn node(bar: &TabBar, name: &str) -> Option<Node> {
    bar.tree_nodes("tabs", None, bar.rect(), Theme::active()).into_iter().find(|n| n.name == name)
}
/// Press and release at `down`, or drag to `up` in between.
fn drag(bar: &mut TabBar, down: (i32, i32), up: (i32, i32)) -> TabEvent {
    assert_eq!(bar.update(&InputState::from_raw(down.0, down.1, 1, 0, 0)), TabEvent::None);
    assert_eq!(bar.update(&InputState::from_raw(up.0, up.1, 1, 1, 0)), TabEvent::None);
    bar.update(&InputState::from_raw(up.0, up.1, 0, 1, 0))
}
fn middle(node: &Node) -> (i32, i32) {
    let [x, y, w, h] = node.bounds;
    ((x + w / 2) as i32, (y + h / 2) as i32)
}
fn bar(width: i32, labels: Vec<&[u8]>) -> TabBar {
    TabBar::new(Rect::new(0, 0, width, 28), labels, Theme::active()).closable().with_add()
}

#[test]
fn closing_an_earlier_tab_keeps_the_selection() {
    let mut bar = bar(700, vec![b"one", b"two", b"three", b"four"]);
    let left = |bar: &TabBar| (bar.label(bar.selected()).unwrap_or_default().to_string(), bar.count());
    bar.set_selected(2);
    // The tab before it, one after it, and then the selected tab itself, twice.
    for (close, want) in [(0, ("three", 3)), (2, ("three", 2)), (1, ("two", 1)), (0, ("", 0))] {
        bar.remove_tab(close);
        assert_eq!(left(&bar), (want.0.to_string(), want.1));
    }
    // In the middle, the tab after a closed one takes its place.
    for name in ["a", "b", "c"] {
        bar.add_tab(name);
    }
    bar.set_selected(1);
    bar.remove_tab(1);
    assert_eq!(left(&bar), ("c".into(), 2));
}

#[test]
fn a_tab_or_button_acts_on_a_release_where_it_was_pressed() {
    let mut bar = bar(700, vec![b"one", b"two"]);
    let two = middle(&node(&bar, "two").unwrap());
    let add = middle(&node(&bar, "New Tab").unwrap());
    let close = middle(&node(&bar, "Close one").unwrap());
    // The tab that is not selected shows its button only under the pointer.
    assert!(node(&bar, "Close two").is_none());
    for (from, to) in [(two, add), (add, two), (close, two), (two, (350, 200))] {
        assert_eq!(drag(&mut bar, from, to), TabEvent::None);
    }
    assert_eq!(bar.selected(), 0);
    assert_eq!(drag(&mut bar, close, close), TabEvent::Close(0));
    assert_eq!(drag(&mut bar, add, add), TabEvent::Add);
    assert_eq!(drag(&mut bar, two, two), TabEvent::Selected(1));
    // The app closes and adds tabs, not the bar.
    assert_eq!((bar.selected(), bar.count()), (1, 2));
}

#[test]
fn a_button_cut_off_with_its_tab_is_not_reported() {
    let mut bar = bar(290, vec![b"one", b"two", b"three", b"four"]);
    let cut = node(&bar, "three").unwrap();
    assert!(cut.clip[2] > 0 && cut.clip[2] < cut.bounds[2]);
    bar.update(&InputState::from_raw(cut.clip[0] as i32 + 10, 14, 0, 0, 0));
    assert!(node(&bar, "three").unwrap().flags.contains(&Flag::Hovered));
    assert!(node(&bar, "Close three").is_none());
    assert!(node(&bar, "Close one").is_some());
}

#[test]
fn control_tab_brings_each_tab_into_view() {
    let names = ["alpha", "beta", "gamma", "delta", "epsilon", "zeta"];
    let mut bar = bar(300, names.iter().map(|n| n.as_bytes()).collect());
    let whole = |bar: &TabBar, name| node(bar, name).is_some_and(|n| n.clip == n.bounds && n.role == Role::Tab);
    assert!(whole(&bar, "alpha") && node(&bar, "zeta").is_none());
    let next = KeyInput::new(Key::Tab).with_modifiers(false, true, false, false);
    let back = KeyInput::new(Key::Tab).with_modifiers(true, true, false, false);
    // Once around, and back past the first tab to the last.
    for (key, i) in [(next, 1), (next, 2), (next, 3), (next, 4), (next, 5), (next, 0), (back, 5)] {
        assert_eq!(bar.key(&key), TabEvent::Selected(i));
        assert!(whole(&bar, names[i]), "{} is not in view", names[i]);
    }
    // The other keys are its own only while it has the keyboard.
    assert_eq!(bar.key(&KeyInput::new(Key::Home)), TabEvent::None);
    bar.set_focused(true);
    assert_eq!(bar.key(&KeyInput::new(Key::Home)), TabEvent::Selected(0));
}
