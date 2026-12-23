//! How long a status line's messages last.

use libbui::widget::status_line::{StatusKind, StatusLine, LIFE_MS};
use libbui::Rect;

#[test]
fn an_error_stays_until_replaced_and_a_success_ends_on_time() {
    let mut line = StatusLine::new(Rect::new(0, 0, 200, 16));
    line.set_rest("Ready");
    line.show(StatusKind::Error, "Disk full", 1000);
    assert_eq!(line.wake(), None);
    assert!(!line.tick(1000 + 100 * LIFE_MS));
    assert_eq!(line.message(), Some((StatusKind::Error, "Disk full")));

    line.show(StatusKind::Success, "Saved", 2000);
    assert_eq!((line.wake(), line.wake()), (Some(LIFE_MS), None), "each wait is given once");
    // A second message halfway starts its own time; the first one's timer does not end it.
    line.show(StatusKind::Success, "Saved again", 4000);
    assert_eq!(line.wake(), Some(LIFE_MS));
    assert!(!line.tick(2000 + LIFE_MS));
    assert_eq!(line.wake(), Some(2000));
    assert_eq!(line.text(), "Saved again");
    assert!(line.tick(4000 + LIFE_MS));
    assert_eq!(line.wake(), None);
    assert_eq!((line.message(), line.text()), (None, "Ready"));
}
