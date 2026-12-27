use libcollab::coverage;
use libcollab::host::VERSION;
use libcollab::wire::{decode, encode, Area, Change, DecodeError, DrawOp, Id, Look, Looks, Message, Open, Paint, Point, Presence, Reader, Rest, Sight, BEFORE, FAR, MAX_POINTS, TEXTURES};

const RED: Paint = Paint { texture: 0, color: [200, 1, 2] };
const SLIME: Paint = Paint { texture: 10, color: [6, 7, 8] };
const LINE: Look = Look { width: 5, line: Some(RED), inside: None, edge: None };

fn ops() -> Vec<DrawOp> {
    let thing = Id { peer: BEFORE, local: 70_000 };
    let change = |change| DrawOp::Change { thing, change };
    vec![
        DrawOp::Stroke { gesture: 3, part: 2, tool: 1, look: LINE, points: [(1, 2), (-300, 4), (FAR, -FAR), (-FAR, FAR)].into() },
        DrawOp::Shape { gesture: 200, tool: 9, look: Look { width: 100, line: Some(RED), inside: Some(SLIME), edge: Some((3, RED)) }, points: [(1, 2), (30, 4), (5, 60)].into() },
        DrawOp::Shape { gesture: 4, tool: 3, look: Look { width: 1, line: None, inside: Some(SLIME), edge: None }, points: [(-1, -2), (3, 4)].into() },
        DrawOp::Fill { gesture: 5, at: (-7, 900), paint: SLIME },
        DrawOp::Letters { gesture: 3, part: 1, paint: SLIME, area: Area::new(-1, 2, 100, 3), coverage: coverage::pack(&[[0; 98], [15; 98], [7; 98]].concat().iter().copied().chain([1, 2, 2, 0, 0, 0]).collect::<Vec<u8>>()).into() },
        change(Change::Place { to: Area::new(-40, 5, 300, 1), shift: (-41, 0) }),
        change(Change::Points([(0, 0), (64, -64)].into())),
        change(Change::Look(LINE)), change(Change::Remove),
        DrawOp::Put { gesture: 9, part: 0, rest: Rest::More, bytes: [1, 2, 3].into() },
        DrawOp::Put { gesture: 9, part: 300, rest: Rest::Paper, bytes: [5].into() },
        DrawOp::Begin { gesture: 9 }, DrawOp::Undo,
    ]
}
fn messages() -> Vec<Message> {
    let presence = Presence { at: Some((-7, 8)), tool: 10, width: 2, style: 1, paint: SLIME, points: vec![(4, 5), (7, 8)], held: Some((Id { peer: 1, local: 4 }, Change::Place { to: Area::new(1, 2, 3, 4), shift: (5, 6) })) };
    let mut messages = vec![
        Message::Hello { version: 1, name: b"Alice".to_vec() },
        Message::Welcome { peer: 2, sight: Sight { at: (-64, 1 << 23), zoom: 4096 }, bytes: 1 << 24 },
        Message::JoinRefused { reason: b"full".to_vec() },
        Message::SyncChunk { offset: 42, data: vec![1, 2, 3] }, Message::SyncEnd,
        Message::Ack { local: 3, global: 4 }, Message::Refused { local: 3, reason: b"no".to_vec() },
        Message::PeerJoined { peer: 2, name: b"Bob".to_vec() },
        Message::PeerLeft { peer: 2, reason: b"bye".to_vec() }, Message::Bye,
        Message::Presence { peer: 2, presence: Presence { at: None, ..presence.clone() } }, Message::Presence { peer: 2, presence },
        Message::Presence { peer: 2, presence: Presence::default() }, Message::Seen { peer: 2 },
        Message::Ask { version: VERSION, key: u64::MAX - 1, name: b"Alex".to_vec() }, Message::Answer { version: VERSION, key: 0, looks: Looks::Nowhere, drawings: Vec::new() },
        Message::Answer { version: VERSION, key: 5, looks: Looks::Mine(300), drawings: vec![Open { id: 1, name: b"fish.png".to_vec() }, Open { id: 300, name: vec![b'x'; 64] }] },
        Message::Answer { version: VERSION, key: 5, looks: Looks::Yours(2), drawings: Vec::new() }, Message::Answer { version: VERSION, key: 5, looks: Looks::Of(b"Robin".to_vec(), 200), drawings: Vec::new() },
        Message::On { own: true, visit: 300, drawing: 1 }, Message::On { own: false, visit: 1, drawing: 300 },
    ];
    for op in ops() { messages.push(Message::Op { local: 3, op: op.clone() }); messages.push(Message::Apply { global: 4, peer: 2, local: 3, op }); }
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

fn after_the_wire(op: DrawOp) -> Result<(), DecodeError> { decode(&encode(&Message::Op { local: 1, op }).unwrap()).map(|_| ()) }

#[test]
fn malformed_frames_return_typed_errors() {
    assert_eq!(decode(&[0, 1, 0, 0]), Err(DecodeError::BadMagic));
    assert_eq!(decode(&[0xbc, 2, 0, 0]), Err(DecodeError::BadLength));
    assert_eq!(decode(&[0xbc, 255, 0, 0]), Err(DecodeError::UnknownType(255)));
    let mut presence = encode(&Message::Presence { peer: 1, presence: Presence { points: vec![(0, 0); 100], ..Presence::default() } }).unwrap();
    presence[4 + 1] = 4; // Neither on the image, nor with a thing in hand.
    assert_eq!(decode(&presence), Err(DecodeError::BadValue));
    presence[4 + 1] = 0;
    presence[4 + 5] = TEXTURES;
    assert_eq!(decode(&presence), Err(DecodeError::BadValue));
    presence[4 + 5] = 0;
    presence[4 + 9] = 99; // One point less than there are, and then one more.
    assert_eq!(decode(&presence), Err(DecodeError::BadLength));
    presence[4 + 9] = 101;
    assert_eq!(decode(&presence), Err(DecodeError::BadLength));

    let look = |look| after_the_wire(DrawOp::Stroke { gesture: 1, part: 0, tool: 1, look, points: [(0, 0)].into() });
    assert_eq!(look(LINE), Ok(()));
    for wrong in [Look { line: Some(Paint { texture: TEXTURES, color: [0; 3] }), ..LINE }, Look { width: 0, ..LINE }, Look { line: None, ..LINE }, Look { edge: Some((0, RED)), ..LINE }] {
        assert_eq!(look(wrong), Err(DecodeError::BadValue), "{wrong:?}");
    }
    let points = |points: Vec<Point>| after_the_wire(DrawOp::Shape { gesture: 1, tool: 9, look: LINE, points: points.into() });
    assert_eq!(points(vec![(0, 0); MAX_POINTS]), Ok(()));
    for wrong in [vec![(0, 0); MAX_POINTS + 1], vec![(0, FAR + 1)], vec![(0, 0), (-FAR - 1, 0)], vec![(i32::MIN, i32::MAX)]] {
        assert_eq!(points(wrong), Err(DecodeError::BadValue));
    }
    let place = |to| after_the_wire(DrawOp::Change { thing: Id { peer: 0, local: 1 }, change: Change::Place { to, shift: (0, 0) } });
    assert_eq!((place(Area::new(0, 0, 1, 1)), place(Area::new(0, 0, 0, 1)), place(Area::new(0, 0, 5, -5))), (Ok(()), Err(DecodeError::BadValue), Err(DecodeError::BadValue)));
    // Letters come with a value for each pixel, and for no more, in no more bytes than may be.
    let letters = |texture, w, h, coverage: &[u8]| after_the_wire(DrawOp::Letters { gesture: 1, part: 0, paint: Paint { texture, color: [0; 3] }, area: Area::new(0, 0, w, h), coverage: coverage.into() });
    assert_eq!(letters(9, 4, 5, &[0xff, 4]), Ok(()));
    let long = vec![0; coverage::MAX_BYTES + 1];
    for (texture, width, height, bytes) in [(TEXTURES, 4, 5, &[0xff, 4][..]), (9, 4, 5, &[0xff, 3]), (9, 4, 5, &[0xff, 4, 0]), (9, 4, 5, &[0x03, 0xff]), (9, 0, 5, &[]), (9, 1 << 17, 1, &[0]), (9, 1, long.len() as i32, &long)] {
        assert_eq!(letters(texture, width, height, bytes), Err(DecodeError::BadValue), "{width} by {height}");
    }
}

/// Numbers take as many bytes as they need, in one way only, whatever their sign; and the longest stroke fits in a
/// message wherever its points lie.
#[test]
fn an_answer_holds_no_more_than_it_says_and_another_version_s_is_only_its_number() {
    let none = |version| Message::Answer { version, key: 0, looks: Looks::Nowhere, drawings: Vec::new() };
    let answer = |version: u16, rest: &[u8]| {
        let mut frame = vec![0xbc, 16, (2 + 8 + rest.len()) as u8, 0];
        frame.extend_from_slice(&version.to_le_bytes());
        frame.extend_from_slice(&[0; 8]);
        frame.extend_from_slice(rest);
        decode(&frame).map(|m| m.unwrap().0)
    };
    for (wrong, error) in [(&[0, 65][..], DecodeError::BadValue), (&[0, 1, 1, 65], DecodeError::BadValue), (&[4, 0], DecodeError::BadValue),
        (&[0, 2, 1, 0], DecodeError::BadLength), (&[0, 1, 1, 3, b'a'], DecodeError::BadLength), (&[0, 0, 0], DecodeError::BadLength)] {
        assert_eq!(answer(VERSION, wrong), Err(error), "{wrong:?}");
        assert_eq!(answer(VERSION + 1, wrong), Ok(none(VERSION + 1)));
    }
}

#[test]
fn places_are_signed_and_as_long_as_they_need() {
    for n in [0, 1, -1, 63, -64, 64, 8191, -8192, FAR, -FAR, i32::MAX, i32::MIN] {
        let mut bytes = Vec::new();
        libcollab::wire::put_int(n, &mut bytes);
        assert_eq!(bytes.len(), match n { -64..=63 => 1, -8192..=8191 => 2, -1048576..=1048575 => 3, -134217728..=134217727 => 4, _ => 5 }, "{n}");
        let mut r = Reader::new(&bytes);
        assert!(r.int() == Ok(n) && r.is_done());
    }
    for long in [&[255, 255, 255, 255, 16][..], &[128, 128, 128, 128, 128, 0]] { assert_eq!(Reader::new(long).count(), Err(DecodeError::BadValue)); }
    let far: Vec<Point> = (0..MAX_POINTS as i32).map(|i| if i % 2 == 0 { (FAR, -FAR) } else { (-FAR, FAR) }).collect();
    assert_eq!(after_the_wire(DrawOp::Stroke { gesture: u32::MAX, part: u32::MAX, tool: 1, look: Look { inside: Some(RED), edge: Some((1, RED)), ..LINE }, points: far.into() }), Ok(()));
}
