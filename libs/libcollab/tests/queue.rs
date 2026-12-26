use libcollab::queue::{OutputQueues, SendError, Transport, QUEUE_LIMIT, SYNC_LOW_WATER};
use libcollab::wire::{decode, DrawOp, Message};
use std::collections::BTreeMap;

#[derive(Default)]
struct Fake {
    received: BTreeMap<u32, Vec<u8>>,
    chunk: usize,
    blocked: usize,
}
impl Transport for Fake {
    type Error = ();
    fn send(&mut self, conn: u32, bytes: &[u8]) -> Result<usize, SendError<Self::Error>> {
        if self.blocked > 0 {
            self.blocked -= 1;
            return Err(SendError::WouldBlock);
        }
        let n = bytes.len().min(self.chunk);
        self.received
            .entry(conn)
            .or_default()
            .extend_from_slice(&bytes[..n]);
        Ok(n)
    }
}

#[test]
fn partial_writes_and_backpressure_preserve_order() {
    let mut q = OutputQueues::new();
    q.connect(1);
    q.connect(2);
    q.enqueue(1, b"first").unwrap();
    q.enqueue(1, b"second").unwrap();
    q.enqueue(2, b"other").unwrap();
    let mut t = Fake {
        chunk: 2,
        blocked: 3,
        ..Fake::default()
    };
    for _ in 0..3 {
        q.flush(1, &mut t).unwrap();
        assert_eq!(q.queued(1), 11);
    }
    while q.queued(1) != 0 {
        q.flush(1, &mut t).unwrap();
    }
    while q.queued(2) != 0 {
        q.flush(2, &mut t).unwrap();
    }
    assert_eq!(t.received[&1], b"firstsecond");
    assert_eq!(t.received[&2], b"other");
    assert!(!q.wants_write(1));
}

#[test]
fn slow_reader_is_closed_without_affecting_other_connections() {
    let mut q = OutputQueues::new();
    q.connect(1);
    q.connect(2);
    q.enqueue(1, &vec![7; QUEUE_LIMIT]).unwrap();
    assert_eq!(q.enqueue(1, b"x"), Err(b"queue-full".as_slice()));
    assert_eq!(q.close_reason(1), Some(b"queue-full".as_slice()));
    q.enqueue(2, b"still alive").unwrap();
    let mut t = Fake {
        chunk: 100,
        ..Fake::default()
    };
    q.flush(2, &mut t).unwrap();
    assert_eq!(t.received[&2], b"still alive");
}

#[test]
fn a_drawing_goes_on_demand_below_low_water_and_its_end_comes_after_the_log() {
    let entry = |global: u64| Message::Apply { global, peer: 0, local: global as u32, op: DrawOp::Clear };
    let mut log: Vec<_> = (1..=40_000).map(entry).collect();
    let canvas: Vec<u8> = (0..800 * 600 * 4).map(|i| i as u8).collect();
    let mut q = OutputQueues::new();
    q.connect(1);
    q.start_sync(1, canvas.clone()).unwrap();
    let mut t = Fake {
        chunk: 4096,
        ..Fake::default()
    };
    while q.syncing(1) || q.wants_write(1) {
        // Somebody draws on while the first of it is on its way.
        if log.len() == 40_000 && !t.received.is_empty() { log.push(entry(40_001)); }
        q.fill_sync(1, &log).unwrap();
        assert!(q.queued(1) <= SYNC_LOW_WATER + 65540);
        assert!(q.queued(1) < QUEUE_LIMIT);
        q.flush(1, &mut t).unwrap();
    }
    let mut remaining = &t.received[&1][..];
    let mut rebuilt = Vec::new();
    let (mut ended, mut replayed) = (false, Vec::new());
    while !remaining.is_empty() {
        let (msg, used) = decode(remaining).unwrap().unwrap();
        remaining = &remaining[used..];
        assert!(!ended, "nothing of the drawing comes after its end");
        match msg {
            Message::SyncChunk { offset, data } => {
                assert!(replayed.is_empty());
                assert_eq!(offset as usize, rebuilt.len());
                rebuilt.extend(data);
            }
            Message::SyncEnd => ended = true,
            Message::Apply { .. } => replayed.push(msg),
            _ => panic!("unexpected frame"),
        }
    }
    assert!(ended);
    assert_eq!(rebuilt, canvas);
    assert!(replayed == log);
}

#[test]
fn only_the_newest_presence_waits_and_it_waits_behind_the_drawing() {
    let mut q = OutputQueues::new();
    q.connect(1);
    let mut t = Fake { chunk: 100, blocked: 1, ..Fake::default() };
    q.enqueue(1, b"stroke ").unwrap();
    q.presence(1, 2, b"a1 ".to_vec());
    q.presence(1, 3, b"b1 ".to_vec());
    q.flush(1, &mut t).unwrap();
    q.presence(1, 2, b"a2 ".to_vec());
    q.flush(1, &mut t).unwrap();
    assert_eq!(t.received[&1], b"stroke a2 b1 ");
    // Two unanswered ones of a person are on the way at most, and one more waits without asking
    // the socket to be writable.
    for frame in [b"a3 ", b"a4 ", b"a5 "] { q.presence(1, 2, frame.to_vec()); q.flush(1, &mut t).unwrap(); }
    assert_eq!(t.received[&1], b"stroke a2 b1 a3 ");
    assert!(!q.wants_write(1));
    q.seen(1, 2);
    assert!(q.wants_write(1));
    // The rest of a frame that began goes before a stroke, and a person who left is told of no more.
    t.chunk = 1;
    t.received.clear();
    q.flush(1, &mut t).unwrap();
    q.enqueue(1, b"stroke").unwrap();
    q.presence(1, 3, b"b2 ".to_vec());
    q.forget(3);
    while q.wants_write(1) { q.flush(1, &mut t).unwrap(); }
    assert_eq!(t.received[&1], b"a5 stroke");
}
