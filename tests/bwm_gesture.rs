#[path = "../userspace/programs/src/bwm/gesture.rs"]
mod gesture;
#[allow(dead_code)] // Only the sizes are read here.
#[path = "../userspace/programs/src/bwm/look.rs"]
mod look;
use gesture::{Drag, Edge, Moved, Press, Resize, ResizeQueue};

/// What the frame adds to its content, and the two bars, in logical units.
fn chrome() -> (u32, u32, u32, u32) {
    let look = look::active();
    let border = 2 * look.border_width as u32;
    (border, look.title_bar_height as u32 + border, look.taskbar_height as u32, look.appbar_height as u32)
}

#[test]
fn drag_tracks_id_after_reorder_and_ends_on_removal() {
    let mut drag = Drag::new(10, (20, 30), (10, 10));
    let mut windows = [(10, (10, 10)), (20, (40, 40))];
    windows.swap(0, 1);
    let (index, position) = drag.motion(&[windows[0].0, windows[1].0], (30, 40)).unwrap();
    windows[index].1 = position;
    assert_eq!(windows, [(20, (40, 40)), (10, (20, 20))]);
    assert!(drag.motion(&[20], (40, 50)).is_none());
    assert!(drag.motion(&[10, 20], (40, 50)).is_none());
}

/// Motions arrive faster than a large window repaints. A repaint for each one falls further behind
/// the pointer frame by frame, so bwm repaints once per frame, over the union of the places the window was.
#[test]
fn the_motions_between_two_frames_share_one_repaint() {
    let mut moved = Moved::default();
    for (from, to) in [((10, 50), (30, 40)), ((30, 40), (5, 60)), ((5, 60), (12, 55))] {
        let bounds = |(x, y): (i32, i32)| (x, y, x + 100, y + 80);
        moved.step(bounds(from), bounds(to));
    }
    assert_eq!(moved.take(), Some((5, 40, 130, 140)));
    assert_eq!(moved.take(), None);

    let bwm = include_str!("../userspace/programs/src/bwm.rs");
    let motion = &bwm[bwm.find("dragging.as_mut()").unwrap()..bwm.find("resizing.as_ref().filter(|_| chrome_active)").unwrap()];
    assert!(motion.contains("moved.step("));
    assert!(!motion.contains("redraw(") && !motion.contains("update_kernel_z_order("), "a motion draws nothing itself");
}

/// A double-click's second press rides out the hand's tremor, and a real move turns it into a drag.
#[test]
fn a_double_click_ends_as_one_unless_the_title_bar_was_dragged() {
    let mut drag = Drag::second(10, (20, 30), (10, 10), 4);
    assert!(drag.motion(&[10], (24, 27)).is_none() && drag.double_click());
    assert_eq!(drag.motion(&[10], (25, 30)), Some((0, (15, 10))));
    assert!(!drag.double_click());
    assert!(!Drag::new(10, (20, 30), (10, 10)).double_click());
}

#[test]
fn a_press_that_leaves_its_control_stays_dropped_when_the_pointer_returns() {
    let close = Some((10, 'x'));
    for off in [None, Some((10, 'm')), Some((20, 'x'))] {
        let mut press = Press::new(10, 'x');
        press.motion(close);
        assert!(press.over(close), "a move within the control keeps the press");
        press.motion(off);
        press.motion(close);
        assert!(!press.over(close), "left for {off:?}");
    }
}

#[test]
fn resize_coalesces_until_list_changes_and_ignores_duplicates() {
    let mut queue = ResizeQueue::default();
    let current = (200, 100);
    assert_eq!(queue.motion(current, (210, 100)), Some((210, 100)));
    for width in 211..=220 { assert_eq!(queue.motion(current, (width, 100)), None); }
    assert_eq!(queue.observed(current, current), None);
    assert_eq!(queue.observed(current, (210, 100)), Some((220, 100)));
    assert_eq!(queue.motion((210, 100), (220, 100)), None);
    assert_eq!(queue.observed((210, 100), (220, 100)), None);
    assert_eq!(queue.motion((220, 100), (220, 100)), None);
}

#[test]
fn ignored_request_does_not_change_size_or_release_pending() {
    let mut queue = ResizeQueue::default();
    let current = (200, 100);
    assert_eq!(queue.motion(current, (250, 100)), Some((250, 100)));
    assert_eq!(queue.motion(current, (260, 100)), None);
    assert_eq!(queue.observed(current, current), None);
    assert_eq!(queue.motion(current, (270, 100)), None);
}

#[test]
fn new_gesture_recovers_after_an_owner_refuses_the_previous_request() {
    let mut queue = ResizeQueue::default();
    let current = (200, 100);
    assert_eq!(queue.motion(current, (250, 100)), Some((250, 100)));
    assert_eq!(queue.motion(current, (260, 100)), None);
    assert_eq!(queue.observed(current, current), None);
    queue.begin();
    // No size was fabricated, and neither the refused nor coalesced request
    // from the old gesture blocks or gets replayed into the new gesture.
    assert_eq!(queue.motion(current, (270, 100)), Some((270, 100)));
    assert_eq!(queue.observed(current, (270, 100)), None);
}

#[test]
fn crossing_opposite_edge_clamps_minimum_content_width() {
    let (dw, _, _, _) = chrome();
    for scale in [1, 2] {
        let resize = Resize::new(10, Edge::Right, (300, 100), (100, 50, 200, 150));
        assert_eq!(resize.size((0, 100), scale, 1000, 1000).0, (120 - dw) * scale);
        let left = Resize::new(10, Edge::Left, (100, 100), (100, 50, 200, 150));
        assert_eq!(left.size((500, 100), scale, 1000, 1000).0, (120 - dw) * scale);
    }
}

#[test]
fn other_edges_preserve_the_untouched_dimension() {
    let (dw, dh, _, _) = chrome();
    let base = (100, 50, 200, 150);
    for edge in [Edge::Top, Edge::Bottom, Edge::TopLeft, Edge::TopRight, Edge::BottomLeft, Edge::BottomRight] {
        let resize = Resize::new(42, edge, (100, 100), base);
        assert_eq!(resize.id, 42);
        let (w, h) = resize.size((100, 100), 1, 1000, 1000);
        assert_eq!((w, h), (200 - dw, 150 - dh));
    }
    assert_eq!(Drag::new(42, (1, 1), (0, 0)).id(), Some(42));
}

#[test]
fn offscreen_and_near_boundary_resizes_use_the_fixed_opposite_edge() {
    let (dw, dh, top, bottom) = chrome();
    for scale in [1, 2] {
        let s = scale as i32;
        let size = |edge, origin: (i32, i32, usize, usize), motion: (i32, i32)| {
            Resize::new(10, edge, (0, 0),
                (origin.0 * s, origin.1 * s, origin.2 * scale, origin.3 * scale))
                .size((motion.0 * s, motion.1 * s), scale as u32, 1920 * scale, 1080 * scale)
        };
        let content = |w: u32, h: u32| ((w - dw) * scale as u32, (h - dh) * scale as u32);
        // A vertical edge must leave the horizontally offscreen window's width alone.
        assert_eq!(size(Edge::Top, (1800, 600, 600, 300), (0, -100)), content(600, 400));
        assert_eq!(size(Edge::Bottom, (1800, 600, 600, 300), (0, 100)), content(600, 400));
        assert_eq!(size(Edge::Left, (1500, 600, 400, 300), (-900, 0)), content(1300, 300));
        assert_eq!(size(Edge::Top, (100, 600, 400, 300), (0, -500)), content(400, 800));
        assert_eq!(size(Edge::TopLeft, (1500, 600, 400, 300), (-900, -500)), content(1300, 800));
        // Moving edges still stop at the desktop bounds: the frame's top at the top bar, its
        // bottom at the app bar.
        assert_eq!(size(Edge::TopLeft, (1500, 600, 400, 300), (-2000, -1000)),
            content(1900, 900 - top));
        assert_eq!(size(Edge::BottomRight, (1500, 600, 400, 300), (1000, 1000)),
            content(420, 1080 - bottom - 600));
    }
}
