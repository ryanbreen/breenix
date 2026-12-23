//! The launcher passes the pointer to its list's scroll bar: the thumb drags and the track pages.
#[path = "../../../userspace/programs/src/blauncher/pointer.rs"]
mod pointer;

use libbui::widget::scroll_bar::ScrollBar;
use libbui::Rect;

#[test]
fn the_launchers_thumb_drags() {
    for scale in [1, 2] {
        // Logical track 12 by 200 at (300, 60); the window's events are in device pixels.
        let mut bar = ScrollBar::new(Rect::new(300, 60, 12, 200), 800, 200);
        let mut pointer = pointer::Pointer::default();
        let dev = |n: i32| n * scale;
        bar.update(&pointer.moved(dev(305), dev(65), scale, 0));
        bar.update(&pointer.left(true, dev(305), dev(65), scale, 1));
        bar.update(&pointer.moved(dev(305), dev(115), scale, 2));
        let dragged = bar.offset();
        assert!(dragged > 0, "scale {scale}: the thumb follows the pointer");
        bar.update(&pointer.left(false, dev(305), dev(115), scale, 3));
        // After the release, moving does not drag.
        bar.update(&pointer.moved(dev(305), dev(250), scale, 4));
        assert_eq!(bar.offset(), dragged);
        // A press on the track below the thumb moves the view there.
        bar.update(&pointer.left(true, dev(305), dev(250), scale, 5));
        assert!(bar.offset() > dragged, "scale {scale}: the track takes clicks");
        // The compositor taking the pointer ends the drag.
        bar.update(&pointer.cancel(scale, 6));
        let offset = bar.offset();
        bar.update(&pointer.moved(dev(305), dev(60), scale, 7));
        assert_eq!(bar.offset(), offset);
    }
}
