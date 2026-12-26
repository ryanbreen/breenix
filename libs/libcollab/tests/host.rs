use libcollab::host::{Event, HostCore, Output, VERSION};
use libcollab::sheets::REPLACED;
use libcollab::wire::{decode, encode, Area, Change, DrawOp, Id, Look, Message, Paint, Picture, Point, Presence, MAX_POINTS};

const PLAIN: Paint = Paint { texture: 0, color: [1, 2, 3] };
const LINE: Look = Look { width: 2, line: Some(PLAIN), inside: None, edge: None };
/// A host whose picture is 4 by 3 pixels.
fn small() -> HostCore { HostCore::new(Picture::new((0, 0), 4, 3)) }
fn fill(x: i32) -> DrawOp { DrawOp::Fill { gesture: 1 + x.unsigned_abs(), at: (x, 0), paint: PLAIN } }

fn send(h: &mut HostCore, conn: u32, msg: Message) -> Vec<Output> {
    h.bytes(conn, &encode(&msg).unwrap())
}
fn join(h: &mut HostCore, conn: u32) {
    h.connect(conn);
    send(h, conn, Message::Hello { version: VERSION, name: vec![conn as u8] });
}
fn frame(conn: u32, msg: Message) -> Output {
    Output::Frame { conn, data: encode(&msg).unwrap() }
}
fn op(local: u32, x: i32) -> Message { Message::Op { local, op: DrawOp::Fill { gesture: local, at: (x, 0), paint: PLAIN } } }

#[test]
fn version_mismatch_is_refused() {
    // Version 4 knew no things.
    for (version, reason) in [(1, "this session needs the newer Gus Kit"), (4, "this session needs the newer Gus Kit"), (VERSION + 1, "the host needs the newer Gus Kit")] {
        let mut h = small();
        h.connect(1);
        let out = send(&mut h, 1, Message::Hello { version, name: vec![] });
        assert!(out.contains(&frame(1, Message::JoinRefused { reason: reason.into() })));
        assert!(out.contains(&Output::Event(Event::Close { conn: 1, reason: reason.into() })));
    }
}

#[test]
fn a_presence_reaches_the_others_unlogged_and_a_wrong_one_nobody() {
    let mut h = small();
    for conn in 1..=3 { join(&mut h, conn); }
    let thing = Id { peer: 0, local: 1 };
    let presence = Presence { at: Some((3, 2)), tool: 1, width: 5, style: 0, paint: PLAIN, points: vec![(0, 0), (3, 2)], held: Some((thing, Change::Place { to: Area::new(-3, 1, 5, 5), shift: (0, 0) })) };
    let shown = |conn, peer, presence: &Presence| Output::Presence { conn, peer, data: encode(&Message::Presence { peer, presence: presence.clone() }).unwrap() };
    let seen = frame(1, Message::Seen { peer: 1 });
    // Whoever it says it is from, it is from its own connection.
    let out = send(&mut h, 1, Message::Presence { peer: 3, presence: presence.clone() });
    assert_eq!(out, vec![seen.clone(), shown(2, 1, &presence), shown(3, 1, &presence), Output::Event(Event::Presence { peer: 1, presence: presence.clone() })]);
    assert_eq!(h.presence(presence.clone()), (1..=3).map(|conn| shown(conn, 0, &presence)).collect::<Vec<_>>());
    for wrong in [
        Presence { at: Some((4, 0)), ..presence.clone() }, Presence { points: vec![(0, -1)], ..presence.clone() },
        Presence { tool: 11, ..presence.clone() }, Presence { width: 0, ..presence.clone() }, Presence { width: 101, ..presence.clone() }, Presence { style: 3, ..presence.clone() },
        Presence { held: Some((thing, Change::Points([(1, 1)].into()))), ..presence.clone() },
    ] {
        assert_eq!(send(&mut h, 1, Message::Presence { peer: 1, presence: wrong }), vec![seen.clone()]);
    }
    assert!(h.log().is_empty());
    // Before it joined, a connection says nothing but its name.
    h.connect(4);
    assert!(send(&mut h, 4, Message::Presence { peer: 4, presence }).contains(&Output::Event(Event::Close { conn: 4, reason: b"protocol".to_vec() })));
}

#[test]
fn sixteenth_client_is_refused() {
    let mut h = small();
    for conn in 1..=15 { join(&mut h, conn); }
    h.connect(16);
    let out = send(&mut h, 16, Message::Hello { version: VERSION, name: vec![] });
    assert!(out.contains(&frame(16, Message::JoinRefused { reason: b"full".to_vec() })));
}

#[test]
fn invalid_coordinates_are_refused_without_apply() {
    let mut h = small();
    join(&mut h, 1); join(&mut h, 2);
    let out = send(&mut h, 1, op(1, 4));
    assert_eq!(out, vec![frame(1, Message::Refused { local: 1, reason: b"invalid-coords".to_vec() })]);
    // Nor does a stroke, with a tool, a gesture, or a paint that is none, or far off the picture.
    let stroke = |gesture, tool, look, points: &[Point]| DrawOp::Stroke { gesture, part: 0, tool, look, points: points.into() };
    let filled = Look { line: None, inside: Some(PLAIN), ..LINE };
    // Nor does a shape, with a tool or corners that are none, or much larger than the picture.
    let shape = |tool, points: &[Point]| DrawOp::Shape { gesture: 1, tool, look: LINE, points: points.into() };
    let corners = [(0, 0), (3, 0), (3, 2)];
    // Nor do letters that lie beside the picture.
    let letters = |x, y| DrawOp::Letters { gesture: 1, part: 0, paint: PLAIN, area: Area::new(x, y, 2, 2), coverage: [0xf3].into() };
    // Nor does a thing that would be taken away from the picture, where nobody finds it again.
    let change = |change| DrawOp::Change { thing: Id { peer: 0, local: 1 }, change };
    let place = |x, w| change(Change::Place { to: Area::new(x, 0, w, 2), shift: (0, 0) });
    for (n, wrong) in [stroke(0, 1, LINE, &corners), stroke(1, 3, LINE, &corners), stroke(1, 1, filled, &corners), stroke(1, 1, LINE, &[]), stroke(1, 1, LINE, &[(7, 0), (9, 0)]),
        shape(1, &corners[..2]), shape(3, &corners), shape(9, &corners[..1]), shape(9, &[(-300, 0), (300, 0)]), shape(4, &[(0, 0), (200, 0)]), letters(4, 1), letters(2, 3), letters(-2, 0),
        place(300, 3), place(0, 300), change(Change::Points(corners[..1].into()))].into_iter().enumerate() {
        let mut h = small();
        join(&mut h, 1);
        send(&mut h, 1, op(1, 3));
        assert_eq!(send(&mut h, 1, Message::Op { local: 2, op: wrong }), vec![frame(1, Message::Refused { local: 2, reason: b"invalid-coords".to_vec() })], "{n}");
        assert_eq!(h.log().len(), 1);
    }
    // What lies partly beside it is right.
    for right in [stroke(1, 1, LINE, &[(-20, 0), (9, 0)]), shape(9, &vec![(3, -2); MAX_POINTS]), shape(4, &[(3, 2), (-60, 2)]), letters(-1, 2), place(-90, 9), change(Change::Remove)] {
        let mut h = small();
        join(&mut h, 1);
        assert!(send(&mut h, 1, Message::Op { local: 1, op: right.clone() }).contains(&frame(1, Message::Ack { local: 1, global: 1 })), "{right:?}");
    }
    let out = send(&mut h, 1, op(2, 3));
    assert!(out.contains(&frame(1, Message::Ack { local: 2, global: 1 })));
}

/// Two users each begin a new drawing with a picture on it. Once the second is there, the rest of the first one's
/// picture is refused, also when none of it had come before, and what that user draws next is taken.
#[test]
fn a_picture_whose_drawing_was_replaced_stops_there() {
    let part = |gesture, x| DrawOp::Letters { gesture, part: 0, paint: PLAIN, area: Area::new(x, 0, 1, 1), coverage: [0xf0].into() };
    for before in 0..3 {
        let mut h = small();
        join(&mut h, 1); join(&mut h, 2);
        let mut locals = [0; 3];
        let mut give = |h: &mut HostCore, peer: u8, op: DrawOp| {
            let local = &mut locals[usize::from(peer)];
            *local += 1;
            let out = send(h, peer.into(), Message::Op { local: *local, op });
            if out.contains(&frame(peer.into(), Message::Refused { local: *local, reason: REPLACED.to_vec() })) { return false; }
            assert!(matches!(h.log().last(), Some(Message::Apply { peer: by, .. }) if *by == peer));
            true
        };
        let picture = [DrawOp::Begin { gesture: 2 }, part(2, 0), part(2, 1)];
        assert!(give(&mut h, 1, DrawOp::Clear));
        for op in &picture[..before] { assert!(give(&mut h, 1, op.clone())); }
        assert!(give(&mut h, 2, DrawOp::Clear));
        for op in &picture[before..] { assert!(!give(&mut h, 1, op.clone()), "after {before} parts"); }
        for op in &picture { assert!(give(&mut h, 2, op.clone())); }
        assert!(give(&mut h, 1, part(5, 3)) && give(&mut h, 1, fill(0)));
    }
}

#[test]
fn admitted_operations_reach_all_peers_in_order() {
    let mut h = small();
    join(&mut h, 1); join(&mut h, 2);
    let draw = fill(0).of(1);
    let apply = Message::Apply { global: 1, peer: 1, local: 1, op: draw.clone() };
    let out = send(&mut h, 1, op(1, 0));
    assert!(out.contains(&frame(1, Message::Ack { local: 1, global: 1 })));
    assert!(out.contains(&frame(1, apply.clone())) && out.contains(&frame(2, apply.clone())));
    assert!(out.contains(&Output::Event(Event::Apply(apply))));
    let out = h.submit(draw.clone());
    let apply = Message::Apply { global: 2, peer: 0, local: 1, op: draw };
    assert!(out.contains(&frame(1, apply.clone())) && out.contains(&frame(2, apply.clone())));
    assert!(out.contains(&Output::Event(Event::Apply(apply))));
}

#[test]
fn sequence_gap_or_repeat_closes_only_offender() {
    for local in [1, 3] {
        let mut h = small();
        join(&mut h, 1); join(&mut h, 2);
        send(&mut h, 1, op(1, 0));
        let out = send(&mut h, 1, op(local, 0));
        assert!(out.contains(&Output::Event(Event::Close { conn: 1, reason: b"sequence".to_vec() })));
        assert!(out.contains(&frame(2, Message::PeerLeft { peer: 1, reason: b"sequence".to_vec() })));
        assert!(send(&mut h, 2, op(1, 0)).contains(&frame(2, Message::Ack { local: 1, global: 2 })));
    }
}

#[test]
fn malformed_bytes_close_and_notify_others() {
    let mut h = small();
    join(&mut h, 1); join(&mut h, 2);
    let out = h.bytes(1, &[0]);
    assert!(out.contains(&Output::Event(Event::Close { conn: 1, reason: b"decode".to_vec() })));
    assert!(out.contains(&frame(2, Message::PeerLeft { peer: 1, reason: b"decode".to_vec() })));
    assert!(out.contains(&Output::Event(Event::PeerLeft { peer: 1, reason: b"decode".to_vec() })));
}

#[test]
fn fragmented_frames_and_close_are_handled() {
    let mut h = small();
    join(&mut h, 1); join(&mut h, 2);
    let bytes = encode(&op(1, 0)).unwrap();
    assert!(h.bytes(1, &bytes[..3]).is_empty());
    let out = h.bytes(1, &bytes[3..]);
    assert!(out.iter().any(|o| matches!(o, Output::Frame { conn: 2, data } if matches!(decode(data), Ok(Some((Message::Apply { global: 1, .. }, _)))))));
    assert!(h.close(1).contains(&frame(2, Message::PeerLeft { peer: 1, reason: b"disconnected".to_vec() })));
}

#[test]
fn undo_only_removes_issuers_newest_live_operation() {
    use libcollab::live_ops;
    let mut h = small();
    join(&mut h, 1); join(&mut h, 2);
    send(&mut h, 1, op(1, 0));
    send(&mut h, 2, op(1, 1));
    send(&mut h, 1, op(2, 2));
    send(&mut h, 1, Message::Op { local: 3, op: DrawOp::Undo });
    let live = live_ops(h.log());
    assert_eq!(live.len(), 2);
    assert!(matches!(&live[0], Message::Apply { peer: 1, local: 1, .. }));
    assert!(matches!(&live[1], Message::Apply { peer: 2, local: 1, .. }));
    send(&mut h, 1, Message::Op { local: 4, op: DrawOp::Undo });
    assert_eq!(live_ops(h.log()).len(), 1);
    assert_eq!(send(&mut h, 1, Message::Op { local: 5, op: DrawOp::Undo }), vec![frame(1, Message::Refused { local: 5, reason: b"nothing-to-undo".to_vec() })]);
}

#[test]
fn host_undo_cannot_remove_a_peers_operation() {
    let mut h = small();
    join(&mut h, 1);
    send(&mut h, 1, op(1, 0));
    assert_eq!(h.submit(DrawOp::Undo), vec![Output::Event(Event::Refused { local: 1, reason: b"nothing-to-undo".to_vec() })]);
    h.submit(DrawOp::Clear);
    h.submit(DrawOp::Undo);
    assert_eq!(libcollab::live_ops(h.log()).len(), 1);
}
