use libcollab::host::{HostCore, Output, VERSION};
use libcollab::line::{Heard, Line, Visit, ROOM, TURN};
use libcollab::queue::{SendError, Transport};
use libcollab::wire::{decode, encode, Looks, Message, Open};

/// Everything that waits on `from` goes to `to`, `at_once` bytes at a time.
fn carry(from: &mut Line, to: &mut Line, at_once: usize) {
    while !from.unsent().is_empty() {
        let n = from.unsent().len().min(at_once);
        to.take(&from.unsent()[..n]);
        from.sent(n);
    }
}

/// Two visits, one each way, and what each side says of itself, all on one line: each frame arrives whole, and with the
/// visit that it belongs to as the reader sees it.
#[test]
fn two_sessions_and_the_lists_share_a_line() {
    let (mut a, mut b) = (Line::default(), Line::default());
    let (to_theirs, to_mine) = (Visit { mine: false, visit: 1, drawing: 7 }, Visit { mine: true, visit: 1, drawing: 3 });
    let hello = encode(&Message::Hello { version: VERSION, name: b"Alex".to_vec() }).unwrap();
    let bye = encode(&Message::Bye).unwrap();
    a.say(&Message::Ask { version: VERSION, key: 5, name: b"Alex".to_vec() });
    for (visit, frame) in [(to_theirs, &hello), (to_mine, &bye), (to_theirs, &bye)] { assert_eq!(a.channel(visit, false).send(0, frame), Ok(frame.len())); }
    let answer = Message::Answer { version: VERSION, key: 5, looks: Looks::Yours(7), drawings: vec![Open { id: 3, name: b"fish.png".to_vec() }] };
    a.say(&answer);
    a.channel(to_theirs, false).send(0, &hello).unwrap();
    carry(&mut a, &mut b, 3);
    let seen = |v: Visit| Visit { mine: !v.mine, ..v };
    let mut heard = Vec::new();
    while let Some(h) = b.heard().unwrap() { heard.push(h); }
    assert_eq!(heard, [
        Heard::Ask { version: VERSION, key: 5, name: b"Alex".to_vec() },
        Heard::Frame(seen(to_theirs), hello.clone()), Heard::Frame(seen(to_mine), bye.clone()), Heard::Frame(seen(to_theirs), bye),
        Heard::Answer { version: VERSION, key: 5, looks: Looks::Yours(7), drawings: vec![Open { id: 3, name: b"fish.png".to_vec() }] },
        Heard::Frame(seen(to_theirs), hello),
    ]);
}

/// A session takes its turn and no more, all of them together leave the network behind by so much at most, and the last
/// frames of one that ends go all the same.
#[test]
fn a_large_drawing_leaves_room_for_the_others() {
    let mut line = Line::default();
    let frame = encode(&Message::SyncChunk { offset: 0, data: vec![0; 10_000] }).unwrap();
    let visit = |visit| Visit { mine: true, visit, drawing: 1 };
    let turn = |line: &mut Line, n| { let mut c = line.channel(visit(n), false); (0..100).take_while(|_| c.send(0, &frame).is_ok()).count() };
    assert_eq!(turn(&mut line, 1), TURN.div_ceil(frame.len()));
    assert!(turn(&mut line, 2) > 0);
    while turn(&mut line, 1) > 0 {}
    assert!(line.unsent().len() < ROOM + frame.len() + 20);
    assert_eq!(line.channel(visit(3), false).send(0, &frame), Err(SendError::WouldBlock));
    assert_eq!(line.channel(visit(3), true).send(0, &frame), Ok(frame.len()));
}

/// A frame before anybody said whose it is, and what no line has, end it.
#[test]
fn a_line_that_makes_no_sense_is_refused() {
    for wrong in [encode(&Message::Bye).unwrap(), vec![1, 2, 3, 4]] {
        let mut line = Line::default();
        line.take(&wrong);
        assert!(line.heard().is_err());
    }
}

/// A computer of an older version says how old, whatever else it sends, and hears the same of this one.
#[test]
fn an_older_side_is_understood_as_far_as_its_number() {
    let mut line = Line::default();
    line.take(&[0xbc, 15, 2, 0, 7, 0]);
    assert_eq!(line.heard(), Ok(Some(Heard::Ask { version: 7, key: 0, name: Vec::new() })));
    line.take(&[0xbc, 16, 6, 0, 7, 0, 1, 1, 0, 0]);
    assert_eq!(line.heard(), Ok(Some(Heard::Answer { version: 7, key: 0, looks: Looks::Nowhere, drawings: Vec::new() })));
}

/// A session over a line is the same as over a connection of its own.
#[test]
fn a_visitor_joins_over_a_line() {
    let visit = Visit { mine: false, visit: 1, drawing: 1 };
    let (mut a, mut b, mut host) = (Line::default(), Line::default(), HostCore::default());
    a.channel(visit, false).send(0, &encode(&Message::Hello { version: VERSION, name: b"Alex".to_vec() }).unwrap()).unwrap();
    carry(&mut a, &mut b, 1000);
    let Some(Heard::Frame(at, frame)) = b.heard().unwrap() else { panic!() };
    host.connect(9);
    let welcome = host.bytes(9, &frame).into_iter().find_map(|o| match o { Output::Frame { data, .. } => decode(&data).unwrap().map(|m| m.0), _ => None });
    assert!(at.mine && matches!(welcome, Some(Message::Welcome { peer: 1, .. })));
}
