use libcollab::{host::{HostCore, Output, VERSION}, live_ops, peer::{PeerCore, Response}, wire::{decode, encode, DrawOp, Message, Paint}};

const FILL: DrawOp = DrawOp::Fill { gesture: 7, at: (1, 1), paint: Paint { texture: 0, color: [3, 2, 1] } };

#[test]
fn join_replays_base_and_log_including_undo() {
    let mut host = HostCore::with_drawing(vec![1, 2, 3, 4]);
    host.submit(FILL);
    host.submit(DrawOp::Undo);
    host.submit(DrawOp::Fill { gesture: 1, at: (1, 1), paint: Paint { texture: 0, color: [3, 2, 1] } });
    host.connect(8);
    let frames = host.bytes(8, &encode(&Message::Hello { version: VERSION, name: vec![] }).unwrap());
    let mut peer = PeerCore::new();
    for output in frames {
        if let Output::Frame { conn: 8, data } = output { peer.receive(decode(&data).unwrap().unwrap().0).unwrap(); }
    }
    assert_eq!(peer.base(), &[1, 2, 3, 4]);
    assert_eq!(peer.log(), host.log());
    assert_eq!(live_ops(peer.log()).len(), 1);
}

#[test]
fn peer_tracks_answers_order_and_disconnect() {
    let mut peer = PeerCore::new();
    assert_eq!(peer.submit(FILL), 1);
    assert_eq!(peer.submit(DrawOp::Undo), 2);
    assert_eq!(peer.submit(FILL), 3);
    peer.receive(Message::Ack { local: 1, global: 1 }).unwrap();
    peer.receive(Message::Refused { local: 2, reason: b"nothing-to-undo".to_vec() }).unwrap();
    peer.receive(Message::Apply { global: 1, peer: 1, local: 1, op: FILL }).unwrap();
    assert!(peer.receive(Message::Apply { global: 3, peer: 2, local: 1, op: FILL }).is_err());
    assert_eq!(peer.log().len(), 1);
    peer.disconnect();
    assert_eq!(peer.response(1), Some(&Response::Ack { global: 1 }));
    assert_eq!(peer.response(2), Some(&Response::Refused(b"nothing-to-undo".to_vec())));
    assert_eq!(peer.response(3), Some(&Response::Refused(b"disconnected".to_vec())));
    assert_eq!(peer.disconnect_reason(), Some(&b"disconnected"[..]));
}
