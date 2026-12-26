use libcollab::host::{Event, HostCore, Output, VERSION};
use libcollab::sheets::{opening, REPLACED};
use libcollab::wire::{decode, encode, DrawOp, Message, Presence};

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
fn op(local: u32, x: i16) -> Message {
    Message::Op { local, op: DrawOp::Fill { x, y: 0, color: [1, 2, 3] } }
}

#[test]
fn version_mismatch_is_refused() {
    // Version 2 knew no letters.
    for (version, reason) in [(1, "this session needs the newer Gus Kit"), (2, "this session needs the newer Gus Kit"), (VERSION + 1, "the host needs the newer Gus Kit")] {
        let mut h = HostCore::new(4, 3);
        h.connect(1);
        let out = send(&mut h, 1, Message::Hello { version, name: vec![] });
        assert!(out.contains(&frame(1, Message::JoinRefused { reason: reason.into() })));
        assert!(out.contains(&Output::Event(Event::Close { conn: 1, reason: reason.into() })));
    }
}

#[test]
fn a_presence_reaches_the_others_unlogged_and_a_wrong_one_nobody() {
    let mut h = HostCore::new(4, 3);
    for conn in 1..=3 { join(&mut h, conn); }
    let presence = Presence { at: Some((3, 2)), tool: 1, width: 5, style: 0, color: [1, 2, 3], texture: 0, points: vec![(0, 0), (3, 2)] };
    let shown = |conn, peer, presence: &Presence| Output::Presence { conn, peer, data: encode(&Message::Presence { peer, presence: presence.clone() }).unwrap() };
    let seen = frame(1, Message::Seen { peer: 1 });
    // Whoever it says it is from, it is from its own connection.
    let out = send(&mut h, 1, Message::Presence { peer: 3, presence: presence.clone() });
    assert_eq!(out, vec![seen.clone(), shown(2, 1, &presence), shown(3, 1, &presence), Output::Event(Event::Presence { peer: 1, presence: presence.clone() })]);
    assert_eq!(h.presence(presence.clone()), (1..=3).map(|conn| shown(conn, 0, &presence)).collect::<Vec<_>>());
    for wrong in [
        Presence { at: Some((4, 0)), ..presence.clone() }, Presence { points: vec![(0, -1)], ..presence.clone() },
        Presence { tool: 10, ..presence.clone() }, Presence { width: 0, ..presence.clone() }, Presence { width: 101, ..presence.clone() }, Presence { style: 3, ..presence.clone() },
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
    let mut h = HostCore::new(4, 3);
    for conn in 1..=15 { join(&mut h, conn); }
    h.connect(16);
    let out = send(&mut h, 16, Message::Hello { version: VERSION, name: vec![] });
    assert!(out.contains(&frame(16, Message::JoinRefused { reason: b"full".to_vec() })));
}

#[test]
fn invalid_coordinates_are_refused_without_apply() {
    let mut h = HostCore::new(4, 3);
    join(&mut h, 1); join(&mut h, 2);
    let out = send(&mut h, 1, op(1, 4));
    assert_eq!(out, vec![frame(1, Message::Refused { local: 1, reason: b"invalid-coords".to_vec() })]);
    // Nor does a texture, with a tool, a width, or a gesture that is none.
    let textured = |gesture, tool, width, x1| Message::Op { local: 2, op: DrawOp::Textured { gesture, tool, width, texture: 9, color: [1; 3], x0: 0, y0: 0, x1, y1: 2 } };
    // Nor does a shape, with a tool, a width, a style, or corners that are none.
    let shape = |tool, width, style, points: &[(i16, i16)]| Message::Op { local: 2, op: DrawOp::Shape { tool, width, style, texture: 0, color: [1; 3], points: points.to_vec() } };
    let corners = [(0, 0), (3, 0), (3, 2)];
    // Nor do letters that reach past the canvas.
    let letters = |x, y| Message::Op { local: 2, op: DrawOp::Letters { gesture: 1, texture: 0, color: [1; 3], x, y, width: 2, height: 2, coverage: [0xf3].into() } };
    for (n, wrong) in [textured(1, 6, 2, 3), textured(1, 1, 0, 3), textured(1, 1, 101, 3), textured(0, 1, 2, 3), textured(1, 1, 2, 4), textured(1, 3, 2, 3),
        shape(1, 1, 0, &corners[..2]), shape(9, 0, 0, &corners), shape(9, 101, 0, &corners), shape(9, 1, 3, &corners), shape(3, 1, 0, &corners), shape(9, 1, 0, &corners[..1]), shape(9, 1, 0, &[(0, 0), (3, 3)]), letters(3, 1), letters(2, 2), letters(-1, 0)].into_iter().enumerate() {
        let mut h = HostCore::new(4, 3);
        join(&mut h, 1);
        send(&mut h, 1, op(1, 3));
        assert_eq!(send(&mut h, 1, wrong), vec![frame(1, Message::Refused { local: 2, reason: b"invalid-coords".to_vec() })], "{n}");
        assert_eq!(h.log().len(), 1);
    }
    let out = send(&mut h, 1, op(2, 3));
    assert!(out.contains(&frame(1, Message::Ack { local: 2, global: 1 })));
}

/// Two users each begin a new drawing with a picture on it. Once the second is there, the rest of the first one's
/// picture is refused, also when none of it had come before, and what that user draws next is taken.
#[test]
fn a_picture_whose_drawing_was_replaced_stops_there() {
    let part = |gesture, x| DrawOp::Letters { gesture, texture: 0, color: [1; 3], x, y: 0, width: 1, height: 1, coverage: [0xf0].into() };
    for before in 0..3 {
        let mut h = HostCore::new(4, 3);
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
        let picture = [opening(2), part(2, 0), part(2, 1)];
        assert!(give(&mut h, 1, DrawOp::Clear));
        for op in &picture[..before] { assert!(give(&mut h, 1, op.clone())); }
        assert!(give(&mut h, 2, DrawOp::Clear));
        for op in &picture[before..] { assert!(!give(&mut h, 1, op.clone()), "after {before} parts"); }
        for op in &picture { assert!(give(&mut h, 2, op.clone())); }
        assert!(give(&mut h, 1, part(5, 3)) && give(&mut h, 1, DrawOp::Fill { x: 0, y: 0, color: [1; 3] }));
    }
}

#[test]
fn admitted_operations_reach_all_peers_in_order() {
    let mut h = HostCore::new(4, 3);
    join(&mut h, 1); join(&mut h, 2);
    let draw = DrawOp::Fill { x: 1, y: 0, color: [1, 2, 3] };
    let apply = Message::Apply { global: 1, peer: 1, local: 1, op: draw.clone() };
    let out = send(&mut h, 1, op(1, 1));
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
        let mut h = HostCore::new(4, 3);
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
    let mut h = HostCore::new(4, 3);
    join(&mut h, 1); join(&mut h, 2);
    let out = h.bytes(1, &[0]);
    assert!(out.contains(&Output::Event(Event::Close { conn: 1, reason: b"decode".to_vec() })));
    assert!(out.contains(&frame(2, Message::PeerLeft { peer: 1, reason: b"decode".to_vec() })));
    assert!(out.contains(&Output::Event(Event::PeerLeft { peer: 1, reason: b"decode".to_vec() })));
}

#[test]
fn fragmented_frames_and_close_are_handled() {
    let mut h = HostCore::new(4, 3);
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
    let mut h = HostCore::new(4, 3);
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
    let mut h = HostCore::new(4, 3);
    join(&mut h, 1);
    send(&mut h, 1, op(1, 0));
    assert_eq!(h.submit(DrawOp::Undo), vec![Output::Event(Event::Refused { local: 1, reason: b"nothing-to-undo".to_vec() })]);
    h.submit(DrawOp::Clear);
    h.submit(DrawOp::Undo);
    assert_eq!(libcollab::live_ops(h.log()).len(), 1);
}
