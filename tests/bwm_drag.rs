//! A drag between windows, by bwm's own pointer routing and drag rule: the drop reaches the
//! window under the pointer and no other; Escape, a target that closes, a target that is not
//! interested, and one that is too slow to answer cancel it; and the requests survive the wire in pieces.
#[path = "../userspace/programs/src/bwm/drag.rs"]
mod drag;
#[allow(dead_code)]
#[path = "../userspace/programs/src/bwm/pointer_route.rs"]
mod pointer_route;
#[allow(dead_code)]
#[path = "../userspace/programs/src/bwm/stack.rs"]
mod stack;

use breengel::drag::{Answer, Malformed, Offer, Request, Requests};
use drag::{Drags, Heard, ANSWER_NS};
use libbui::widget::file_browser::Kind;
use pointer_route::{topmost, Action, Content, Router};
use stack::Stack;

const SOURCE: u64 = 10;
const TARGET: u64 = 20;
const LEFT: u16 = 0x110;

fn offer() -> Offer {
    Offer { kind: "files".into(), name: "notes.txt".into(), count: 1, icon: Some(Kind::Text), data: b"/home/wren/notes.txt\0".to_vec() }
}

/// The source at the left, and the target over its right half.
struct Desk {
    stack: Stack,
    windows: Vec<Content>,
    drags: Drags,
}

impl Desk {
    /// A press in the source has become a drag, and the source has handed it over.
    fn dragging() -> Self {
        let mut stack = Stack::new();
        stack.add(SOURCE, false);
        stack.add(TARGET, false);
        let at = |id, x| Content { id, x, y: 20, width: 100, height: 80 };
        let windows = vec![at(SOURCE, 0), at(TARGET, 50)];
        let mut router = Router::new();
        assert_eq!(router.hand_over(SOURCE), None, "nothing is pressed");
        router.route(&mut stack, &windows, 1, (10, 30), true, Action::Button { code: LEFT, value: 1 });
        assert_eq!(router.hand_over(TARGET), None, "the press is the source's");
        assert_eq!(router.hand_over(SOURCE), Some(1));
        // The source does not hear the release: the drop is what ends the drag.
        let up = router.route(&mut stack, &windows, 1, (120, 60), false, Action::Button { code: LEFT, value: 0 });
        assert!(up.notices.iter().all(|n| !matches!(n.kind, pointer_route::NoticeKind::Button { .. })));
        // Pressing the source brought it to the front.
        stack.raise(TARGET);
        let mut drags = Drags::default();
        assert!(drags.start(SOURCE, 1, offer()).is_empty());
        assert_eq!(drags.device(), Some(1));
        Desk { stack, windows, drags }
    }
    fn aim(&mut self, at: (i32, i32)) -> Vec<drag::Notice> {
        self.drags.aim(topmost(&self.stack, &self.windows, at), at, 0)
    }
}

#[test]
fn a_drop_reaches_the_window_under_the_pointer() {
    let mut desk = Desk::dragging();
    assert_eq!(desk.aim((10, 30)), [(SOURCE, Heard::Over { x: 10, y: 10, modifiers: 0 })]);
    // Where the two overlap, the front one is the target, in its own coordinates.
    assert_eq!(desk.aim((60, 30)), [(SOURCE, Heard::Leave), (TARGET, Heard::Over { x: 10, y: 10, modifiers: 0 })]);
    assert!(desk.aim((60, 30)).is_empty(), "a still pointer says nothing twice");
    assert!(desk.drags.read(SOURCE).is_none() && desk.drags.read(TARGET) == Some(&offer().data));
    // The source's late answer is not the target's.
    desk.drags.answer(SOURCE, Answer::Move, (10, 10));
    desk.drags.answer(TARGET, Answer::Copy, (10, 10));
    assert!(desk.drags.label().is_some_and(|(_, copying)| copying));
    assert_eq!(desk.drags.release(3, 40), [(TARGET, Heard::Drop { x: 10, y: 10, modifiers: 0, released: 3 })]);
    assert!(!desk.drags.active());
    // The target can still read the data, and the source hears once the work is done.
    assert!(desk.drags.read(TARGET).is_some());
    assert_eq!(desk.drags.finish(TARGET), [(SOURCE, Heard::Ended)]);
    assert!(desk.drags.read(TARGET).is_none() && desk.drags.finish(TARGET).is_empty());
}

#[test]
fn escape_a_closed_target_and_no_taker_drop_nothing() {
    let cancelled = [(TARGET, Heard::Leave), (SOURCE, Heard::Ended)];
    let over = || {
        let mut desk = Desk::dragging();
        desk.aim((120, 60));
        desk
    };
    // Escape.
    let mut desk = over();
    desk.drags.answer(TARGET, Answer::Move, (70, 40));
    assert_eq!(desk.drags.cancel(), cancelled);
    assert!(desk.drags.release(0, 0).is_empty(), "the release after Escape");
    // The target closes: the drag does not fall to the window behind it.
    let mut desk = over();
    desk.drags.answer(TARGET, Answer::Move, (70, 40));
    assert_eq!(desk.drags.settle(|id| id == SOURCE, |id| id == SOURCE, 0), cancelled);
    assert!(desk.drags.release(0, 0).is_empty());
    // The target closes with a drop still unfinished: the source hears that it is over.
    let mut desk = over();
    desk.drags.answer(TARGET, Answer::Move, (70, 40));
    desk.drags.release(0, 0);
    assert_eq!(desk.drags.settle(|id| id == SOURCE, |id| id == SOURCE, 0), [(SOURCE, Heard::Ended)]);
    // The target does not take it, and then no window is under the pointer.
    let mut desk = over();
    desk.drags.answer(TARGET, Answer::No, (70, 40));
    assert_eq!(desk.drags.release(0, 0), cancelled);
    let mut desk = over();
    assert_eq!(desk.aim((300, 300)), [(TARGET, Heard::Leave)]);
    assert_eq!(desk.drags.release(0, 0), [(SOURCE, Heard::Ended)]);
    // A release waits for a slow answer, though not for ever, and the drop still says when the
    // button came up. The wait counts from when bwm got to it, which can be much later.
    let mut desk = over();
    assert!(desk.drags.release(5, 40).is_empty() && !desk.drags.active());
    assert_eq!(desk.drags.answer(TARGET, Answer::Move, (70, 40)), [(TARGET, Heard::Drop { x: 70, y: 40, modifiers: 0, released: 5 })]);
    let mut desk = over();
    desk.drags.release(5, 40);
    assert_eq!(desk.drags.deadline(), Some(40 + ANSWER_NS));
    assert!(desk.drags.settle(|_| true, |_| true, 40 + ANSWER_NS - 1).is_empty());
    assert_eq!(desk.drags.settle(|_| true, |_| true, 40 + ANSWER_NS), cancelled);
}

#[test]
fn a_no_for_a_point_the_pointer_has_left_does_not_cancel_the_drop() {
    // The window refused the drag beside a folder; the pointer moves onto it and lets go at once.
    let released = || {
        let mut desk = Desk::dragging();
        desk.aim((120, 60));
        desk.drags.answer(TARGET, Answer::No, (70, 40));
        desk.aim((130, 60));
        assert!(desk.drags.release(5, 40).is_empty(), "it waits for the answer for the folder");
        // An answer that was already on its way is still not the folder's.
        assert!(desk.drags.answer(TARGET, Answer::No, (70, 40)).is_empty());
        desk
    };
    assert_eq!(released().drags.answer(TARGET, Answer::Move, (80, 40)), [(TARGET, Heard::Drop { x: 80, y: 40, modifiers: 0, released: 5 })]);
    assert_eq!(released().drags.answer(TARGET, Answer::No, (80, 40)), [(TARGET, Heard::Leave), (SOURCE, Heard::Ended)]);
}

#[test]
fn requests_arrive_whole_from_any_split_and_bad_ones_are_refused() {
    let sent = [Request::Start(offer()), Request::Answer { answer: Answer::Copy, at: (-3, 70) }, Request::Read, Request::Pointer(6), Request::Finish];
    let bytes: Vec<u8> = sent.iter().flat_map(|r| r.encode(7)).collect();
    let mut requests = Requests::default();
    let mut got = Vec::new();
    for byte in &bytes {
        requests.push(&[*byte]);
        while let Some((window, request)) = requests.next().unwrap() {
            assert_eq!(window, 7);
            got.push(request);
        }
    }
    assert_eq!(got, sent);
    // An offer whose name is said to be longer than what came.
    let mut long = Request::Start(offer()).encode(7);
    long[24 + 12..24 + 16].copy_from_slice(&900u32.to_le_bytes());
    let mut requests = Requests::default();
    requests.push(&long);
    assert_eq!(requests.next(), Err(Malformed));
}
