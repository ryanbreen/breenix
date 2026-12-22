use libbui::widget::split_pane::{SplitEvent, SplitPane};
use libbui::{InputState, Rect};

fn at(x: i32, down: bool, was: bool, ms: u64) -> InputState {
    InputState::from_raw(x, 40, u32::from(down), u32::from(was), ms)
}

#[test]
fn divider_stops_at_both_minimums_and_survives_a_narrow_window() {
    let mut split = SplitPane::new(Rect::new(10, 0, 500, 300), 180, 120, 200);
    let grab = split.grab();
    let x = grab.x + grab.w / 2;

    // Dragged far right, the second pane keeps its minimum; far left, the first keeps its own.
    split.update(&at(x, true, false, 0));
    split.update(&at(x + 1000, true, true, 10));
    assert_eq!(split.second().w, 200);
    split.update(&at(x - 1000, true, true, 20));
    assert_eq!(split.first().w, 120);
    // Dropped at a width in between: that is the chosen width.
    assert_eq!(split.update(&at(x + 40, false, true, 30)), SplitEvent::Resized(220));

    // A window too narrow for both minimums gives no pane a negative width ...
    split.set_rect(Rect::new(10, 0, 150, 300));
    let (a, b) = (split.first(), split.second());
    assert!(a.w >= 0 && b.w >= 0 && a.w + b.w < 150, "{a:?} {b:?}");
    // ... and the chosen width comes back when the window is wide again.
    split.set_rect(Rect::new(10, 0, 500, 300));
    assert_eq!(split.first().w, 220);
}
