use libcollab::coverage;
use libcollab::wire::{decode, encode, DecodeError, DrawOp, Message, Presence, MAX_CORNERS, MAX_POINTS, TEXTURES};

fn messages() -> Vec<Message> {
    let ops = vec![
        DrawOp::StrokeSegment { gesture:3, tool:1, x0:1,y0:2,x1:3,y1:4,width:5,color:[6,7,8] },
        DrawOp::Pencil { x0: 1, y0: 2, x1: 3, y1: 4, color: [5, 6, 7] },
        DrawOp::Brush { x0: 1, y0: 2, x1: 3, y1: 4, width: 5, color: [6, 7, 8] },
        DrawOp::Eraser { x0: 1, y0: 2, x1: 3, y1: 4, width: 5 },
        DrawOp::Line { x0: 1, y0: 2, x1: 3, y1: 4, color: [5, 6, 7] },
        DrawOp::Rectangle { x: 1, y: 2, width: 3, height: 4, color: [5, 6, 7] },
        DrawOp::Circle { x: 1, y: 2, radius: 3, color: [4, 5, 6] },
        DrawOp::Fill { x: 1, y: 2, color: [3, 4, 5] }, DrawOp::Clear, DrawOp::Undo,
        DrawOp::Textured { gesture: 3, tool: 4, width: 5, texture: 10, color: [6, 7, 8], x0: 1, y0: 2, x1: 3, y1: 4 },
        DrawOp::Shape { tool: 9, width: 100, style: 2, texture: 9, color: [6, 7, 8], points: vec![(1, 2), (30, 4), (5, 60)] },
        DrawOp::Letters { gesture: 3, texture: 9, color: [6, 7, 8], x: 1, y: 2, width: 100, height: 3, coverage: coverage::pack(&[[0; 98], [15; 98], [7; 98]].concat().iter().copied().chain([1, 2, 2, 0, 0, 0]).collect::<Vec<u8>>()).into() },
    ];
    let mut messages = vec![
        Message::Hello { version: 1, name: b"Alice".to_vec() },
        Message::Welcome { peer: 2, width: 640, height: 480 },
        Message::JoinRefused { reason: b"full".to_vec() },
        Message::SyncChunk { offset: 42, data: vec![1, 2, 3] }, Message::SyncEnd,
        Message::Ack { local: 3, global: 4 }, Message::Refused { local: 3, reason: b"no".to_vec() },
        Message::PeerJoined { peer: 2, name: b"Bob".to_vec() },
        Message::PeerLeft { peer: 2, reason: b"bye".to_vec() }, Message::Bye,
        Message::Presence { peer: 2, presence: Presence { at: Some((7, 8)), tool: 1, width: 2, style: 1, color: [1, 2, 3], texture: 9, points: vec![(4, 5), (7, 8)] } },
        Message::Presence { peer: 2, presence: Presence::default() }, Message::Seen { peer: 2 },
    ];
    for op in ops { messages.push(Message::Op { local: 3, op: op.clone() }); messages.push(Message::Apply { global: 4, peer: 2, local: 3, op }); }
    messages
}

#[test]
fn round_trip_and_stream_boundaries() {
    let messages = messages();
    let mut stream = Vec::new();
    for message in &messages {
        let frame = encode(message).unwrap();
        assert_eq!(frame[0], 0xbc);
        assert_eq!(u16::from_le_bytes([frame[2], frame[3]]) as usize, frame.len() - 4);
        for end in 0..frame.len() { assert_eq!(decode(&frame[..end]), Ok(None)); }
        assert_eq!(decode(&frame), Ok(Some((message.clone(), frame.len()))));
        stream.extend(frame);
    }
    let mut offset = 0;
    for expected in messages { let (actual, used) = decode(&stream[offset..]).unwrap().unwrap(); assert_eq!(actual, expected); offset += used; }
    assert_eq!(offset, stream.len());
}

#[test]
fn malformed_frames_return_typed_errors() {
    assert_eq!(decode(&[0, 1, 0, 0]), Err(DecodeError::BadMagic));
    assert_eq!(decode(&[0xbc, 2, 0, 0]), Err(DecodeError::BadLength));
    assert_eq!(decode(&[0xbc, 255, 0, 0]), Err(DecodeError::UnknownType(255)));
    let mut presence = encode(&Message::Presence { peer: 1, presence: Presence { points: vec![(0, 0); MAX_POINTS], ..Presence::default() } }).unwrap();
    presence[4 + 1] = 2; // Neither on the image nor off it.
    assert_eq!(decode(&presence), Err(DecodeError::BadValue));
    presence[4 + 1] = 0;
    presence[4 + 12] = TEXTURES;
    assert_eq!(decode(&presence), Err(DecodeError::BadValue));
    presence[4 + 12] = 0;
    let count = 4 + 13;
    presence[count..count + 2].copy_from_slice(&(MAX_POINTS as u16 + 1).to_le_bytes());
    assert_eq!(decode(&presence), Err(DecodeError::BadValue));
    presence[count..count + 2].copy_from_slice(&(MAX_POINTS as u16 - 1).to_le_bytes());
    assert_eq!(decode(&presence), Err(DecodeError::BadLength));
    let textured = DrawOp::Textured { gesture: 1, tool: 1, width: 2, texture: TEXTURES, color: [0; 3], x0: 0, y0: 0, x1: 0, y1: 0 };
    assert_eq!(decode(&encode(&Message::Op { local: 1, op: textured }).unwrap()), Err(DecodeError::BadValue));
    // A polygon has only so many corners.
    let corners = |n| decode(&encode(&Message::Op { local: 1, op: DrawOp::Shape { tool: 9, width: 1, style: 0, texture: 0, color: [0; 3], points: vec![(0, 0); n] } }).unwrap()).map(|_| ());
    assert_eq!((corners(MAX_CORNERS), corners(MAX_CORNERS + 1)), (Ok(()), Err(DecodeError::BadValue)));
    // Letters come with a value for each pixel, and for no more, in no more bytes than may be.
    let letters = |texture, width, height, coverage: &[u8]| {
        let op = DrawOp::Letters { gesture: 1, texture, color: [0; 3], x: 0, y: 0, width, height, coverage: coverage.into() };
        decode(&encode(&Message::Op { local: 1, op }).unwrap()).map(|_| ())
    };
    assert_eq!(letters(9, 4, 5, &[0xff, 4]), Ok(()));
    let long = vec![0; coverage::MAX_BYTES + 1];
    for (texture, width, height, bytes) in [(TEXTURES, 4, 5, &[0xff, 4][..]), (9, 4, 5, &[0xff, 3]), (9, 4, 5, &[0xff, 4, 0]), (9, 4, 5, &[0x03, 0xff]), (9, 0, 5, &[]), (9, 1, long.len() as u16, &long)] {
        assert_eq!(letters(texture, width, height, bytes), Err(DecodeError::BadValue), "{width} by {height}");
    }
}
