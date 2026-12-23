//! What the app that shows a popover, an icon button, or a tooltip relies on: the popover's
//! place and what closes it, a button that acts on a release inside it, and the tooltip's rest.

use libbui::widget::icon_button::IconButton;
use libbui::widget::popover::{Popover, PopoverEvent, Side};
use libbui::widget::tooltip::Tooltip;
use libbui::{shortcut::Shortcut, InputState, Key, KeyInput, Rect, Theme, WidgetEvent};

const WINDOW: Rect = Rect { x: 0, y: 0, w: 400, h: 300 };

fn pointer(x: i32, y: i32, buttons: u32, before: u32, ms: u64) -> InputState {
    InputState::from_raw(x, y, buttons, before, ms)
}

#[test]
fn a_popover_opens_beside_its_control_inside_the_window_and_an_outside_press_closes_it() {
    for theme in [Theme::active(), &Theme::fixture(), &Theme::alt()] {
        let open = |anchor, side| Popover::open("Colors", anchor, side, (120, 100), WINDOW, theme);
        let middle = Rect::new(180, 140, 40, 20);
        // Where there is room it is centred on the control, a gap off the side asked for.
        assert_eq!(open(middle, Side::Right).rect(), Rect::new(220 + Popover::GAP, 100, 120, 100));
        assert_eq!(open(middle, Side::Above).rect(), Rect::new(140, 140 - Popover::GAP - 100, 120, 100));
        // At an edge it turns to the other side, and moves along the control.
        let corner = Rect::new(350, 270, 40, 20);
        assert_eq!(open(corner, Side::Right).rect().right(), 350 - Popover::GAP);
        assert_eq!(open(corner, Side::Below).rect().bottom(), 270 - Popover::GAP);
        // Where neither that side nor its opposite has the room, it turns to one across from them.
        let (wide, tall) = (Rect::new(100, 40, 200, 20), Rect::new(180, 80, 40, 140));
        assert_eq!(open(wide, Side::Right).rect(), Rect::new(140, 60 + Popover::GAP, 120, 100));
        assert_eq!(open(Rect { y: 240, ..wide }, Side::Left).rect().bottom(), 240 - Popover::GAP);
        assert_eq!(open(tall, Side::Below).rect(), Rect::new(220 + Popover::GAP, 100, 120, 100));
        for side in [Side::Above, Side::Below, Side::Left, Side::Right] {
            for anchor in [middle, corner, Rect::new(2, 2, 40, 20), Rect::new(100, 40, 200, 220)] {
                let (popover, covers) = (open(anchor, side), open(anchor, side).covers(theme));
                assert!(covers.x >= 0 && covers.y >= 0 && covers.right() <= WINDOW.w && covers.bottom() <= WINDOW.h, "{side:?} of {anchor:?}: {:?}", popover.rect());
            }
        }
    }
    let mut popover = Popover::open("Colors", Rect::new(20, 140, 40, 20), Side::Right, (120, 100), WINDOW, Theme::active());
    let inside = (popover.rect().center_x(), popover.rect().center_y());
    // A drag that starts inside goes on outside; a press outside, its own control's too, closes it.
    for input in [pointer(inside.0, inside.1, 1, 0, 0), pointer(390, 290, 1, 1, 0), pointer(390, 290, 0, 1, 0), pointer(390, 290, 0, 0, 0)] {
        assert_eq!(popover.update(&input), PopoverEvent::None);
    }
    assert_eq!(popover.update(&pointer(30, 150, 1, 0, 0)), PopoverEvent::Closed);
    assert_eq!(popover.key(&KeyInput::new(Key::Down)), PopoverEvent::None);
    assert_eq!(popover.key(&KeyInput::new(Key::Escape)), PopoverEvent::Closed);
}

#[test]
fn an_icon_button_acts_on_a_release_inside_it() {
    let mut button = IconButton::new(Rect::new(10, 10, 28, 28), "Brush", |_, _, _| {});
    button.update(&pointer(20, 20, 1, 0, 0));
    assert_eq!(button.update(&pointer(20, 20, 0, 1, 0)), WidgetEvent::Clicked);
    button.update(&pointer(20, 20, 1, 0, 0));
    assert_eq!(button.update(&pointer(90, 20, 0, 1, 0)), WidgetEvent::None, "dragged off");
    button.update(&pointer(90, 20, 1, 0, 0));
    assert_eq!(button.update(&pointer(20, 20, 0, 1, 0)), WidgetEvent::None, "pressed elsewhere");
}

#[test]
fn a_tooltip_shows_after_half_a_second_of_rest_with_its_shortcut() {
    let theme = Theme::active();
    let button = |x, name| IconButton::new(Rect::new(x, 10, 28, 28), name, |_, _, _| {}).shortcut(Shortcut::cmd(b'S'));
    let buttons = [button(10, "Save"), button(40, "Share")];
    let mut tip = Tooltip::new(WINDOW);
    let at = |tip: &mut Tooltip, x, buttons_down, before, ms| tip.update(&pointer(x, 20, buttons_down, before, ms), buttons.iter().map(IconButton::hint));
    at(&mut tip, 20, 0, 0, 1000);
    assert_eq!((tip.wake(), tip.wake()), (Some(500), None), "one wait at a time");
    // The pointer moved in the meantime, so the rest starts again.
    at(&mut tip, 22, 0, 0, 1300);
    assert!(!tip.tick(1500));
    assert_eq!(tip.wake(), Some(300));
    assert!(tip.tick(1800));
    let node = |tip: &Tooltip| tip.tree_nodes("tip", None, WINDOW, theme).pop().map(|n| (n.name, n.value));
    assert_eq!(node(&tip), Some(("Save".into(), "Cmd+S".into())));
    let covers = tip.covers(theme).unwrap();
    assert!(covers.x >= 0 && covers.y >= 38 - 1, "inside the window, below the button: {covers:?}");
    // A press hides it until the pointer comes to another button.
    at(&mut tip, 22, 1, 0, 1900);
    at(&mut tip, 23, 0, 1, 2000);
    at(&mut tip, 24, 0, 0, 2100);
    assert_eq!((node(&tip), tip.wake()), (None, None));
    at(&mut tip, 50, 0, 0, 2200);
    assert_eq!(tip.wake(), Some(500));
    assert!(tip.tick(2700));
    assert_eq!(node(&tip).unwrap().0, "Share");
    at(&mut tip, 200, 0, 0, 2800);
    assert_eq!(node(&tip), None, "off the buttons it goes");
    // Laid out again, it asks for a new wait: the app may have dropped the last one, as the
    // gallery does when it turns to another page.
    at(&mut tip, 20, 0, 0, 2900);
    assert_eq!(tip.wake(), Some(500));
    at(&mut tip, 200, 0, 0, 3000);
    tip.set_rect(WINDOW);
    at(&mut tip, 20, 0, 0, 4000);
    assert_eq!(tip.wake(), Some(500));
}
