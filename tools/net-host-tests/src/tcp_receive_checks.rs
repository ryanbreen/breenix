use super::packet::{FramePool, FramePoolBuilder, Fragments};

// The owning TCP stream calls the remaining drain methods.
#[allow(dead_code)]
#[path = "../../../kernel/src/net/tcp/receive.rs"]
mod receive;

fn seq_lt(a: u32, b: u32) -> bool {
    (a.wrapping_sub(b) as i32) < 0
}

fn payload(pool: &FramePool, bytes: &[u8]) -> Fragments {
    let mut frame = pool.take().unwrap();
    frame.writable()[..bytes.len()].copy_from_slice(bytes);
    let mut fragments = Fragments::new();
    fragments.try_push(frame.into_fragment(0..bytes.len())).unwrap();
    fragments
}

#[test]
fn e1_16_receive_allocation_sweep() {
    let mut builder = FramePoolBuilder::<8>::new();
    assert_eq!(builder.provision(8), 8);
    let pool = builder.finish();
    let rows: [(u32, &[u8]); 3] = [(110, b"keep"), (120, b"a"), (130, b"b")];
    let insert = |pending: &mut receive::Pending, seq, fragments: &Fragments| {
        pending.insert(seq, fragments, 16, 16, receive::Others::default())
    };
    let around_keep = payload(&pool, b"new!xxxxnew?");
    let mut saw_refusal = false;
    for nth in 0..=3 {
        let mut pending = receive::Pending::default();
        for (seq, bytes) in rows {
            insert(&mut pending, seq, &payload(&pool, bytes)).unwrap();
        }
        let mut before = [0; 36];
        let before = pending.sack_option(&mut before);
        // A refused segment must preserve the prior SACK blocks and span count.
        // Three initial spans leave room for the first piece in the pinned build.
        let (result, refused) =
            crate::fail_alloc::fail_nth(nth, || insert(&mut pending, 106, &around_keep));
        if refused {
            saw_refusal = true;
            assert_eq!(result, Err(()));
            assert_eq!(pending.len(), rows.len());
            let mut after = [0; 36];
            assert_eq!(pending.sack_option(&mut after), before, "allocation left partial SACK state");
            insert(&mut pending, 106, &around_keep).unwrap();
        } else {
            result.unwrap();
        }
        for (seq, bytes) in [(106, &b"new!"[..]), rows[0], (114, b"new?"), rows[1], rows[2]] {
            let span = pending.take_front();
            assert_eq!((span.seq, span.bytes.bytes()), (seq, bytes));
        }
        assert!(pending.is_empty());
        if !refused {
            assert!(saw_refusal, "the fixture must exercise a span allocation");
            return;
        }
    }
    panic!("receive never completed");
}
