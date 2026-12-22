use libbui::drag::{Drag, DragEvent};
use libbui::{InputState, Rect};

const WINDOW: Rect = Rect::new(0, 0, 300, 200);

fn at(x: i32, y: i32, down: bool, was: bool) -> InputState {
    InputState::from_raw(x, y, u32::from(down), u32::from(was), 0)
}

#[test]
fn a_press_and_release_under_four_units_is_a_click() {
    let mut drag = Drag::default();
    drag.arm((100, 100), "a.txt");
    assert_eq!(drag.update(&at(102, 102, true, true), WINDOW), DragEvent::None);
    assert_eq!(drag.update(&at(102, 102, false, true), WINDOW), DragEvent::None);
    assert!(!drag.is_dragging() && !drag.is_armed());
}

#[test]
fn escape_and_a_release_outside_drop_nothing() {
    let mut drag = Drag::default();
    drag.arm((100, 100), "a.txt");
    assert_eq!(drag.update(&at(104, 100, true, true), WINDOW), DragEvent::Started);
    assert_eq!(drag.cancel(), DragEvent::Cancelled);
    // The release that follows Escape gives no event either.
    assert_eq!(drag.update(&at(150, 100, false, true), WINDOW), DragEvent::None);

    drag.arm((100, 100), "a.txt");
    assert_eq!(drag.update(&at(120, 100, true, true), WINDOW), DragEvent::Started);
    assert_eq!(drag.update(&at(320, 100, true, true), WINDOW), DragEvent::Moved((320, 100)));
    assert_eq!(drag.update(&at(320, 100, false, true), WINDOW), DragEvent::Cancelled);

    // Inside the window it drops, with the payload.
    drag.arm((100, 100), "a.txt");
    drag.update(&at(120, 100, true, true), WINDOW);
    assert_eq!(drag.update(&at(130, 90, false, true), WINDOW), DragEvent::Dropped { payload: "a.txt", at: (130, 90) });
}
