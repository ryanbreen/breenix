//! The pending-ARP queue holds IPv4 packets a send accepted while their next
//! hop was unresolved. Each one either reaches the device when the reply
//! arrives, expires, or is dropped and counted; and replaying the queue
//! leaves the loopback queue's byte charge alone.
use super::arp_checks::serial;
use super::interface::Link;
use super::arp_pending::{counted_drops, enqueue_arp_pending, flush_arp_pending_packets, run_due, Forwarded};
use super::{icmp, DURING_SEND, LOOPBACK_QUEUE_BYTES, MTU, TRANSMITTED};
use core::sync::atomic::Ordering;

const HOP: [u8; 4] = [10, 0, 2, 30];
const HOP_MAC: [u8; 6] = [0x02, 0, 0, 0, 0, 30];
const OTHER_HOP: [u8; 4] = [10, 0, 2, 31];
const FILLER_HOP: [u8; 4] = [10, 0, 2, 32];
/// MAX_ARP_PENDING_QUEUE_SIZE in the kernel.
const QUEUE_SLOTS: usize = 16;

fn sent() -> usize {
    TRANSMITTED.lock().0
}

fn queue(hop: [u8; 4]) {
    enqueue_arp_pending(Link::Ethernet(0), hop, vec![vec![0x45; 20]], false, None).unwrap();
}

/// Start each check at its own time with an empty queue, and leave it empty:
/// a packet still queued expires at the next flush, a million ms on.
struct Fresh;

impl Fresh {
    fn start() -> Self {
        crate::time::NOW_MS.fetch_add(1_000_000, Ordering::Relaxed);
        flush_arp_pending_packets(Link::Ethernet(0), &[0; 4], &[0; 6]);
        Fresh
    }
}

impl Drop for Fresh {
    fn drop(&mut self) {
        crate::time::NOW_MS.fetch_add(1_000_000, Ordering::Relaxed);
        flush_arp_pending_packets(Link::Ethernet(0), &[0; 4], &[0; 6]);
    }
}

#[test]
fn e1_16_replay_leaves_the_loopback_charge_alone() {
    let _serial = serial();
    let _fresh = Fresh::start();
    LOOPBACK_QUEUE_BYTES.store(4096, Ordering::Relaxed);
    queue(HOP);
    let before = sent();
    flush_arp_pending_packets(Link::Ethernet(0), &HOP, &HOP_MAC);
    assert_eq!(sent(), before + 1, "the resolved packet was not sent");
    assert_eq!(
        LOOPBACK_QUEUE_BYTES.load(Ordering::Relaxed),
        4096,
        "an ARP reply cleared the loopback queue's byte charge"
    );
    LOOPBACK_QUEUE_BYTES.store(0, Ordering::Relaxed);
}

/// The ARP cache holds the hop's address once the reply is handled, so later
/// sends go straight out and no later reply is due to replay this packet.
#[test]
fn e1_16_refused_replay_frame_is_counted_not_left_queued() {
    let _serial = serial();
    let _fresh = Fresh::start();
    queue(HOP);
    let (before, drops) = (sent(), counted_drops());
    let ((), refused) =
        crate::fail_alloc::fail_nth(0, || flush_arp_pending_packets(Link::Ethernet(0), &HOP, &HOP_MAC));
    assert!(refused, "the replay's frame was not refused");
    assert_eq!(sent(), before);
    assert_eq!(counted_drops(), drops + 1, "the refused packet was not counted");
    flush_arp_pending_packets(Link::Ethernet(0), &HOP, &HOP_MAC);
    assert_eq!(sent(), before, "the refused packet stayed queued");
}

/// The MTU may fall while a packet waits: one too long for it now is dropped
/// and counted, and one that fits still goes.
#[test]
fn a_replay_keeps_to_an_mtu_lowered_meanwhile() {
    let _serial = serial();
    let _fresh = Fresh::start();
    for len in [1028, 576] {
        enqueue_arp_pending(Link::Ethernet(0), HOP, vec![vec![0x45; len]], false, None).unwrap();
    }
    let (before, drops) = (sent(), counted_drops());
    MTU.store(576, Ordering::Relaxed);
    flush_arp_pending_packets(Link::Ethernet(0), &HOP, &HOP_MAC);
    MTU.store(1500, Ordering::Relaxed);
    assert_eq!((sent(), counted_drops()), (before + 1, drops + 1));
}

/// The fragments of a datagram wait together, more of them than the queue has
/// places, or none does.
#[test]
fn a_datagram_waits_whole_or_not_at_all() {
    let _serial = serial();
    let _fresh = Fresh::start();
    let fragments = |count: usize| vec![vec![0x45; 1500]; count];
    let before = sent();
    enqueue_arp_pending(Link::Ethernet(0), HOP, fragments(23), false, None).unwrap();
    flush_arp_pending_packets(Link::Ethernet(0), &HOP, &HOP_MAC);
    assert_eq!(sent(), before + 23);
    // Three of the longest datagrams have room. Nothing of a fourth is kept.
    for _ in 0..3 {
        enqueue_arp_pending(Link::Ethernet(0), HOP, fragments(45), false, None).unwrap();
    }
    assert!(enqueue_arp_pending(Link::Ethernet(0), HOP, fragments(45), false, None).is_err());
    flush_arp_pending_packets(Link::Ethernet(0), &HOP, &HOP_MAC);
    assert_eq!(sent(), before + 23 + 3 * 45);
}

/// The next hop of a packet that is forwarded is asked for three times, and then
/// its sender is told. Such packets leave half of the places to this host's own.
#[test]
fn a_forwarded_packet_s_sender_is_told_when_nobody_answers() {
    let _serial = serial();
    let _fresh = Fresh::start();
    let quote = |last: u8| {
        let mut quote = vec![0x45; 20];
        quote[12..16].copy_from_slice(&[10, 9, 0, last]);
        Some(Forwarded { quote, seen: None })
    };
    for last in 0..8 {
        enqueue_arp_pending(Link::Ethernet(0), HOP, vec![vec![0x45; 20]], true, quote(last)).unwrap();
    }
    assert!(enqueue_arp_pending(Link::Ethernet(0), HOP, vec![vec![0x45; 20]], true, quote(8)).is_err());
    queue(OTHER_HOP);
    let wait = |ms: u64| {
        crate::time::NOW_MS.fetch_add(ms, Ordering::Relaxed);
        let before = sent();
        let next = run_due();
        (sent() - before, next.map(|next| next - crate::time::NOW_MS.load(Ordering::Relaxed)))
    };
    icmp::TOLD.lock().clear();
    assert_eq!(wait(999), (0, Some(1)));
    assert_eq!(wait(1), (8, Some(1000)));
    assert_eq!(wait(1000), (8, Some(1000)));
    assert_eq!(wait(999), (0, Some(1)));
    assert_eq!(*icmp::TOLD.lock(), []);
    assert_eq!(wait(1), (0, None));
    let told: Vec<_> = (0..8).map(|last| ([10, 9, 0, last], (3, 1))).collect();
    assert_eq!(*icmp::TOLD.lock(), told);
    // This host's own still waits.
    let before = sent();
    flush_arp_pending_packets(Link::Ethernet(0), &OTHER_HOP, &HOP_MAC);
    assert_eq!(sent(), before + 1);
}

/// Another context fills the queue while a reply replays it; what cannot go
/// back is counted.
#[test]
fn e1_16_requeue_into_a_refilled_queue_counts_the_rest() {
    let _serial = serial();
    let _fresh = Fresh::start();
    queue(HOP);
    queue(OTHER_HOP);
    DURING_SEND.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(|| {
            for _ in 0..QUEUE_SLOTS {
                queue(FILLER_HOP);
            }
        }))
    });
    let (before, drops) = (sent(), counted_drops());
    flush_arp_pending_packets(Link::Ethernet(0), &HOP, &HOP_MAC);
    assert_eq!(sent(), before + 1);
    assert_eq!(counted_drops(), drops + 1, "the packet that could not go back was not counted");
}
