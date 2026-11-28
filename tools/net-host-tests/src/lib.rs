//! Host checks for network code, compiled from the kernel's own files: the
//! virtio-net transmit queue's publication order (virtio 1.2 section 2.7.13),
//! and TCP's initial sequence numbers (RFC 6528) and ephemeral ports (RFC 6056),
//! with the key setup and port draw connection setup runs.
#![cfg(test)]

#[path = "../../../kernel/src/drivers/virtio/net_tx_queue.rs"]
pub mod net_tx_queue;
#[path = "../../../kernel/src/net/tcp_ident.rs"]
mod tcp_ident;
mod random;

mod tcp_ident_checks;
mod tcp_setup_checks;
mod virtio_tx_checks;

extern crate alloc;

#[path = "../../test-support/fail_alloc.rs"]
mod fail_alloc;

// The host drives the out-of-order queue; TCP owns the stream-drain methods.
#[allow(dead_code)]
#[path = "../../../kernel/src/net/tcp/receive.rs"]
mod receive;

fn seq_lt(a: u32, b: u32) -> bool {
    (a.wrapping_sub(b) as i32) < 0
}

#[test]
fn e1_16_receive_allocation_sweep() {
    // The new segment has two uncovered pieces around a retained span.
    // Neither new piece may be reported in SACK if either allocation fails.
    for nth in 0..=3 {
        let mut pending = receive::Pending::default();
        let _ = pending.insert(110, b"keep");
        let mut before = [0; 36];
        let before = pending.sack_option(&mut before);
        let (_, failed) = fail_alloc::fail_nth(nth, || pending.insert(106, b"new!xxxxnew?"));
        let mut after = [0; 36];
        let after = pending.sack_option(&mut after);
        if failed {
            assert_eq!(after, before, "allocation {nth} left partial SACK state");
            let _ = pending.insert(106, b"new!xxxxnew?");
        } else {
            assert!(nth >= 2);
        }
        for (seq, bytes) in [(106, &b"new!"[..]), (110, b"keep"), (114, b"new?")] {
            let span = pending.take_front();
            assert_eq!((span.seq, span.bytes.as_slice()), (seq, bytes));
        }
        assert!(pending.is_empty());
        if !failed {
            return;
        }
    }
    panic!("receive never completed");
}
