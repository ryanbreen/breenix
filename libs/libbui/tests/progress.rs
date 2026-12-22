use libbui::widget::progress::{ProgressBar, ProgressEvent};
use libbui::widget::Widget;
use libbui::{InputState, Key, KeyInput, Rect, Theme};

fn at(x: i32, y: i32, down: bool, was: bool) -> InputState {
    InputState::from_raw(x, y, u32::from(down), u32::from(was), 0)
}

#[test]
fn cancel_reports_exactly_once_until_reset() {
    let theme = Theme::active();
    let mut bar = ProgressBar::new(Rect::new(0, 0, 400, 80)).title("Copying").cancellable(true);
    let nodes = bar.tree_nodes("copy", None, Rect::new(0, 0, 400, 80), theme);
    let [x, y, w, h] = nodes[1].bounds;
    let (cx, cy) = ((x + w / 2) as i32, (y + h / 2) as i32);
    let click = |bar: &mut ProgressBar| [bar.update(&at(cx, cy, true, false)), bar.update(&at(cx, cy, false, true))];

    // A press inside dragged off and released outside gives no event.
    assert_eq!(bar.update(&at(cx, cy, true, false)), ProgressEvent::None);
    assert_eq!(bar.update(&at(cx + 200, cy, false, true)), ProgressEvent::None);
    // A release inside after a press inside cancels, once.
    assert_eq!(click(&mut bar), [ProgressEvent::None, ProgressEvent::Cancel]);
    assert_eq!(click(&mut bar), [ProgressEvent::None, ProgressEvent::None]);
    bar.set_focused(true);
    assert_eq!(bar.key(&KeyInput::new(Key::Space)), ProgressEvent::None);
    let cancel = &bar.tree_nodes("copy", None, Rect::new(0, 0, 400, 80), theme)[1];
    assert!(!cancel.flags.contains(&libbui::tree::Flag::Enabled), "Cancel shows disabled after it reports");

    bar.reset();
    assert_eq!(bar.key(&KeyInput::new(Key::Enter)), ProgressEvent::Cancel);
    assert_eq!(bar.key(&KeyInput::new(Key::Enter)), ProgressEvent::None);
}
