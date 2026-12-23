//! Buttons, check boxes, radio buttons, switches, and sliders: when they act, and what they
//! report.
use libbui::tree::{Flag, Role};
use libbui::widget::button::Button;
use libbui::widget::checkbox::Checkbox;
use libbui::widget::radio::{RadioEvent, RadioGroup};
use libbui::widget::slider::Slider;
use libbui::widget::switch::Switch;
use libbui::widget::Widget;
use libbui::{InputState, Key, KeyInput, Rect, Theme, WidgetEvent};

const BOX: Rect = Rect { x: 10, y: 10, w: 120, h: 24 };
const INSIDE: (i32, i32) = (20, 20);
const OUTSIDE: (i32, i32) = (300, 300);

fn at((x, y): (i32, i32), down: u32, before: u32) -> InputState {
    InputState::from_raw(x, y, down, before, 0)
}

/// Rule 3 of the shared parts: a release acts only inside the control the press began in, and
/// what the pointer shows on the way agrees.
#[test]
fn controls_act_on_a_release_inside_after_a_press_inside() {
    fn check<W: Widget>(mut w: W, acts: impl Fn(&W::Event) -> bool) {
        let mut send = |p, down, before| {
            let acted = acts(&w.update(&at(p, down, before)));
            let nodes = w.tree_nodes("w", None, Rect::new(0, 0, 400, 400), Theme::active());
            (acted, nodes.iter().any(|n| n.flags.contains(&Flag::Pressed)), nodes.iter().any(|n| n.flags.contains(&Flag::Hovered)))
        };
        assert_eq!(send(INSIDE, 1, 0), (false, true, true), "a press shows and does not act");
        assert_eq!(send(OUTSIDE, 1, 1), (false, false, false), "dragged off");
        assert_eq!(send(OUTSIDE, 0, 1), (false, false, false), "released outside");
        assert_eq!(send(OUTSIDE, 1, 0), (false, false, false));
        assert_eq!(send(INSIDE, 1, 1), (false, false, false), "a press from elsewhere does not light it");
        assert_eq!(send(INSIDE, 0, 1), (false, false, true), "nor act when released on it");
        send(INSIDE, 1, 0);
        send(OUTSIDE, 1, 1);
        assert_eq!(send(INSIDE, 1, 1), (false, true, true), "dragged back on");
        assert_eq!(send(INSIDE, 0, 1), (true, false, true));
        // A missed release ends the press.
        send(INSIDE, 1, 0);
        send(INSIDE, 0, 0);
        assert!(!send(INSIDE, 0, 1).0);
    }
    check(Button::new(BOX, "OK"), |e| *e == WidgetEvent::Clicked);
    check(Checkbox::new(BOX, "Option"), |e| *e == WidgetEvent::Toggled(true));
    check(Switch::new(BOX, "Setting"), |e| *e == WidgetEvent::Toggled(true));
    check(RadioGroup::new(BOX, "Choices", ["One"]), |e| *e == RadioEvent::Selected(0));
}

#[test]
fn keys_act_only_with_the_focus_and_without_command() {
    let (space, enter) = (KeyInput::new(Key::Space), KeyInput::new(Key::Enter));
    let command = space.with_modifiers(false, false, false, true);
    let mut b = Button::new(BOX, String::from("Owned"));
    assert_eq!(b.key(&space), WidgetEvent::None);
    b.set_focused(true);
    assert_eq!([b.key(&space), b.key(&enter), b.key(&command)], [WidgetEvent::Clicked, WidgetEvent::Clicked, WidgetEvent::None]);
    b.set_enabled(false);
    assert_eq!(b.key(&space), WidgetEvent::None);

    let mut s = Switch::new(BOX, "Setting");
    s.set_focused(true);
    assert_eq!([s.key(&space), s.key(&command), s.key(&space)], [WidgetEvent::Toggled(true), WidgetEvent::None, WidgetEvent::Toggled(false)]);

    // A mixed box turns on, whatever it held.
    for held in [false, true] {
        let mut c = Checkbox::new(BOX, "Option");
        c.checked = held;
        c.set_mixed(true);
        c.set_focused(true);
        assert_eq!(c.tree_node("c", None, BOX).value, "mixed");
        assert_eq!(c.key(&space), WidgetEvent::Toggled(true));
        assert_eq!(c.tree_node("c", None, BOX).value, true);
    }
}

#[test]
fn radio_arrows_skip_disabled_options_and_wrap() {
    let mut g = RadioGroup::new(Rect::new(0, 0, 200, 400), "Choices", ["A", "B", "C", "D"]);
    g.set_option_enabled(1, false);
    g.set_option_enabled(3, false);
    g.set_focused(true);
    let mut press = |key| g.key(&KeyInput::new(key));
    assert_eq!(press(Key::Down), RadioEvent::Selected(0), "nothing chosen: the first");
    assert_eq!(press(Key::Down), RadioEvent::Selected(2));
    assert_eq!(press(Key::Down), RadioEvent::Selected(0));
    assert_eq!(press(Key::Up), RadioEvent::Selected(2));
    assert_eq!(press(Key::Space), RadioEvent::None, "already chosen");
    let r = g.option_rect(1);
    let p = (r.x + 5, r.y + 5);
    g.update(&at(p, 1, 0));
    assert_eq!(g.update(&at(p, 0, 1)), RadioEvent::None, "a disabled option takes no click");
    let nodes = g.tree_nodes("g", None, Rect::new(0, 0, 200, 400), Theme::active());
    let radios: Vec<_> = nodes.iter().filter(|n| n.role == Role::Radio).map(|n| (n.name.as_str(), n.flags.contains(&Flag::Checked))).collect();
    assert_eq!(radios, [("A", false), ("B", false), ("C", true), ("D", false)]);
}

/// A slider 112 wide has 100 units of travel, from x = 6.
#[test]
fn a_slider_keeps_its_grab_and_stops_on_its_steps() {
    let y = 10;
    let mut s = Slider::new(Rect::new(0, 0, 112, 20), 0.0, 100.0).named("Volume");
    s.value = 0.5;
    // Taken hold of 4 right of its middle, the thumb does not move until the pointer does, and
    // then stays 4 left of it, past the end and back.
    assert_eq!(s.update(&at((60, y), 1, 0)), WidgetEvent::None);
    assert_eq!(s.update(&at((60, y), 1, 1)), WidgetEvent::None);
    for (x, want) in [(70, 60.0), (400, 100.0), (30, 20.0)] {
        let WidgetEvent::ValueChanged(v) = s.update(&at((x, y), 1, 1)) else { panic!("no change at {x}") };
        assert!((v - want).abs() < 0.01, "{x}: {v}");
    }
    s.update(&at((30, y), 0, 1));
    assert_eq!(s.update(&at((90, y), 0, 0)), WidgetEvent::None, "released");

    // Steps of 30 in 0 to 100: a drag stops at 0, 30, 60, 90, and the maximum.
    s.set_step(30.0);
    s.value = 0.0;
    let mut stops = Vec::new();
    s.update(&at((6, y), 1, 0));
    for x in 7..=106 {
        if let WidgetEvent::ValueChanged(v) = s.update(&at((x, y), 1, 1)) { stops.push(v.round() as i32); }
    }
    assert_eq!(stops, [30, 60, 90, 100]);
    s.update(&at((106, y), 0, 1));

    s.set_step(5.0);
    s.set_focused(true);
    let mut key = |key| { s.key(&KeyInput::new(key)); s.mapped_value().round() as i32 };
    let keys = [Key::Home, Key::PageUp, Key::Up, Key::Right, Key::Left, Key::Down, Key::PageDown, Key::End];
    assert_eq!(keys.map(&mut key), [0, 10, 15, 20, 15, 10, 0, 100]);
    let n = s.tree_node("s", None, Rect::new(0, 0, 200, 200));
    assert_eq!((n.name.as_str(), n.value), ("Volume", serde_json::json!({"value": 100.0, "min": 0.0, "max": 100.0})));
}
