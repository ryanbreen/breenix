//! IPv4 packets a send accepted while their next hop was unresolved. Each one either
//! reaches the device when the reply arrives, or is dropped and counted, or its sender hears
//! that nobody answers; and the hop is asked for once a second, whatever is sent to it.
//! Where there is no room to ask, its sender hears that at once.
use super::arp::{self, ARP_OP_REPLY};
use super::arp_checks::{receive, serial};
use super::arp_pending::{counted_drops, enqueue_arp_pending, flush_arp_pending_packets, Forwarded};
use super::ethernet::{BROADCAST_MAC, ETHERTYPE_ARP};
use super::interface::Link;
use super::neighbors::{ROOM, ROOM_FOR_OTHERS, WAITING_BYTES};
use super::{icmp, TxError, HOST_IP, LOOPBACK_QUEUE_BYTES, MTU, TRANSMITTED};
use core::sync::atomic::Ordering;

const LINK: Link = Link::Ethernet(0);
const HOP: [u8; 4] = [10, 0, 2, 30];
const HOP_MAC: [u8; 6] = [0x02, 0, 0, 0, 0, 30];
const UNREACHABLE: (u8, u8) = (3, 1);

fn sent() -> usize {
    TRANSMITTED.lock().0
}

/// What `f` sent: ARP requests to everybody, and other frames.
fn count(f: impl FnOnce()) -> (usize, usize) {
    let before = sent();
    TRANSMITTED.lock().1 = [0; 64];
    f();
    let (after, last) = *TRANSMITTED.lock();
    let asked = last[..6] == BROADCAST_MAC && last[12..14] == ETHERTYPE_ARP.to_be_bytes();
    assert!(after - before <= 1 || !asked, "more than one question at once");
    (usize::from(asked), after - before - usize::from(asked))
}

/// An IPv4 packet of `len` bytes from `src`.
fn packet(src: [u8; 4], len: usize) -> Vec<u8> {
    let mut packet = vec![0x45; len];
    packet[12..16].copy_from_slice(&src);
    packet
}

/// One of this host's sockets sends to `hop`.
fn queue(hop: [u8; 4]) {
    enqueue_arp_pending(LINK, hop, vec![packet(HOST_IP, 20)], false, None).unwrap();
}

/// A packet of the host 10.9.0.`last` is forwarded to `hop`.
fn forward(hop: [u8; 4], last: u8) -> bool {
    let quote = packet([10, 9, 0, last], 20);
    enqueue_arp_pending(LINK, hop, vec![quote.clone()], true, Some(Forwarded { quote, seen: None })).is_ok()
}

fn pass(ms: u64) {
    crate::time::NOW_MS.fetch_add(ms, Ordering::Relaxed);
}

fn told() -> Vec<([u8; 4], (u8, u8))> {
    core::mem::take(&mut *icmp::TOLD.lock())
}

/// Each check starts without neighbors, and leaves none.
struct Fresh;

impl Fresh {
    fn start() -> Self {
        arp::flush(LINK);
        told();
        Fresh
    }
}

impl Drop for Fresh {
    fn drop(&mut self) {
        arp::flush(LINK);
    }
}

#[test]
fn e1_16_replay_leaves_the_loopback_charge_alone() {
    let _serial = serial();
    let _fresh = Fresh::start();
    LOOPBACK_QUEUE_BYTES.store(4096, Ordering::Relaxed);
    queue(HOP);
    let before = sent();
    flush_arp_pending_packets(LINK, &HOP, &HOP_MAC);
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
    let ((), refused) = crate::fail_alloc::fail_nth(0, || flush_arp_pending_packets(LINK, &HOP, &HOP_MAC));
    assert!(refused, "the replay's frame was not refused");
    assert_eq!(sent(), before);
    assert_eq!(counted_drops(), drops + 1, "the refused packet was not counted");
    flush_arp_pending_packets(LINK, &HOP, &HOP_MAC);
    assert_eq!(sent(), before, "the refused packet stayed queued");
}

/// The MTU may fall while a packet waits: one too long for it now is dropped
/// and counted, and one that fits still goes.
#[test]
fn a_replay_keeps_to_an_mtu_lowered_meanwhile() {
    let _serial = serial();
    let _fresh = Fresh::start();
    for len in [1028, 576] {
        enqueue_arp_pending(LINK, HOP, vec![packet(HOST_IP, len)], false, None).unwrap();
    }
    let (before, drops) = (sent(), counted_drops());
    MTU.store(576, Ordering::Relaxed);
    flush_arp_pending_packets(LINK, &HOP, &HOP_MAC);
    MTU.store(1500, Ordering::Relaxed);
    assert_eq!((sent(), counted_drops()), (before + 1, drops + 1));
}

/// Three datagrams wait for one address, each with all of its fragments. The newest takes
/// the place of the oldest, whose packets are counted.
#[test]
fn the_newest_datagram_takes_the_place_of_the_oldest() {
    let _serial = serial();
    let _fresh = Fresh::start();
    let drops = counted_drops();
    for fragments in [45, 1, 23, 2] {
        enqueue_arp_pending(LINK, HOP, vec![packet(HOST_IP, 1500); fragments], false, None).unwrap();
    }
    assert_eq!(counted_drops(), drops + 45);
    let before = sent();
    flush_arp_pending_packets(LINK, &HOP, &HOP_MAC);
    assert_eq!(sent(), before + 1 + 23 + 2);
}

/// Defect: each packet of 20 connections, and each one forwarded, to a neighbor that was gone
/// asked everybody for it at once, thousands of times in a second.
#[test]
fn a_neighbor_that_is_gone_is_asked_for_once_a_second() {
    let _serial = serial();
    let _fresh = Fresh::start();
    receive(ARP_OP_REPLY, (HOP_MAC, HOP), HOST_IP);
    // It was there, and TCP hears no more of it: three questions to itself, and it is gone.
    pass(5_000);
    for ask in 0..4 {
        for _ in 0..20 {
            arp::doubt(LINK, &HOP);
        }
        assert_eq!(count(|| _ = arp::run_due()), (0, usize::from(ask < 3)));
        pass(1_000);
    }
    assert_eq!(arp::entry(LINK, &HOP), None);

    let mut asked = Vec::new();
    let mut heard = [0; 2];
    for ms in 0..60_000 {
        let (broadcasts, others) = count(|| _ = arp::run_due());
        assert_eq!(others, 0);
        let mut now = broadcasts;
        // Twenty connections, each with a timer of 200 ms, a stream of UDP, and one of packets
        // that are forwarded.
        for flow in 0..20 {
            if ms % 200 == flow * 10 {
                now += count(|| arp::doubt(LINK, &HOP)).0;
                now += count(|| queue(HOP)).0;
            }
        }
        now += count(|| queue(HOP)).0;
        now += count(|| _ = forward(HOP, 1)).0;
        asked.extend((0..now).map(|_| ms));
        for (ip, kind) in told() {
            assert_eq!(kind, UNREACHABLE);
            heard[usize::from(ip == HOST_IP)] += 1;
        }
        pass(1);
    }
    assert_eq!(asked.len(), 60, "{asked:?}");
    assert!(asked.windows(2).all(|two| two[1] - two[0] >= 1_000), "{asked:?}");
    assert!(heard[0] > 0 && heard[1] > 0, "a sender heard nothing: {heard:?}");

    // It comes back, and what waited last goes to it.
    assert_eq!(count(|| receive(ARP_OP_REPLY, (HOP_MAC, HOP), HOST_IP)), (0, 3));
    assert_eq!(arp::lookup(LINK, &HOP, true), Some(HOP_MAC));
}

/// After three questions without an answer the senders of what waited are told: those
/// of forwarded packets, and this host's own sockets.
#[test]
fn a_waiting_packet_s_sender_is_told_when_nobody_answers() {
    let _serial = serial();
    let _fresh = Fresh::start();
    assert_eq!(count(|| _ = forward(HOP, 7)), (1, 0));
    queue(HOP);
    // One in the name of a host that is not this one, as a raw socket sends it.
    enqueue_arp_pending(LINK, HOP, vec![packet([10, 9, 0, 9], 20)], true, None).unwrap();
    for _ in 0..2 {
        pass(999);
        assert_eq!(count(|| _ = arp::run_due()), (0, 0));
        pass(1);
        assert_eq!(count(|| _ = arp::run_due()), (1, 0));
    }
    pass(999);
    let next = arp::run_due().unwrap();
    assert_eq!((next - crate::time::NOW_MS.load(Ordering::Relaxed), told()), (1, vec![]));
    pass(1);
    assert_eq!(count(|| assert_eq!(arp::run_due(), None)), (0, 0));
    assert_eq!(told(), [([10, 9, 0, 7], UNREACHABLE), (HOST_IP, UNREACHABLE)]);
}

/// A packet of this host's of `protocol`, whose message begins with `kind`.
fn own(hop: [u8; 4], protocol: u8, kind: u8) -> Result<(), TxError> {
    let mut packet = packet(HOST_IP, 40);
    (packet[9], packet[20], packet[33]) = (protocol, kind, kind);
    enqueue_arp_pending(LINK, hop, vec![packet], false, None)
}

const ICMP: u8 = 1;
const TCP: u8 = 6;
const UDP: u8 = 17;
const RST: u8 = 4;
const SYN: u8 = 2;

/// Strangers whose packets are forwarded or answered to many addresses that nobody has leave
/// places for this host's sockets, and for the neighbors that are there. One more of them
/// takes the place of the one that is asked for longest, a second after that was.
#[test]
fn a_flood_of_unknown_addresses_leaves_room() {
    let _serial = serial();
    let _fresh = Fresh::start();
    receive(ARP_OP_REPLY, (HOP_MAC, HOP), HOST_IP);
    arp::lookup(LINK, &HOP, true);
    // Echo replies, resets, and errors are as much a stranger's doing.
    let others = |host: u8, nth: u8| match nth % 4 {
        0 => forward([10, 0, 3, host], host),
        1 => own([10, 0, 3, host], ICMP, 0).is_ok(),
        2 => own([10, 0, 3, host], TCP, RST).is_ok(),
        _ => own([10, 0, 3, host], ICMP, 3).is_ok(),
    };
    for host in 0..ROOM_FOR_OTHERS as u8 {
        assert_eq!((others(host, host), told()), (true, vec![]));
        pass(10);
    }
    let first = 360;
    assert_eq!((forward([10, 0, 3, 200], 200), told()), (false, vec![([10, 9, 0, 200], UNREACHABLE)]));
    // An answer that is lost has nobody to tell.
    assert_eq!((own([10, 0, 3, 201], ICMP, 0), told()), (Err(TxError::NoHost), vec![]));
    assert_eq!(arp::entry(LINK, &[10, 0, 3, 200]), None);
    pass(first - 1);
    arp::run_due();
    assert!(!forward([10, 0, 3, 200], 200));
    told();
    pass(1);
    assert_eq!((forward([10, 0, 3, 200], 200), told()), (true, vec![([10, 9, 0, 0], UNREACHABLE)]));
    assert_eq!(arp::entry(LINK, &[10, 0, 3, 0]), None);
    assert!(!forward([10, 0, 3, 202], 1), "two took one place");

    let free = ROOM - ROOM_FOR_OTHERS;
    for host in 0..free as u8 {
        assert_eq!(own([10, 0, 2, 40 + host], UDP, 0), Ok(()));
    }
    told();
    // A connection hears it as from any router, and goes on or gives up by that.
    assert_eq!((own([10, 0, 4, 1], UDP, 0), told()), (Err(TxError::NoHost), vec![]));
    assert_eq!((own([10, 0, 4, 1], TCP, SYN), told()), (Ok(()), vec![(HOST_IP, UNREACHABLE)]));
    assert_eq!(arp::entries(LINK).unwrap().len(), ROOM + 1);
    assert_eq!(arp::lookup(LINK, &HOP, true), Some(HOP_MAC));
    assert_eq!(count(|| receive(ARP_OP_REPLY, (HOP_MAC, [10, 0, 2, 200]), HOST_IP)), (0, 1));
}

/// Defect: with 32 places for all neighbors, half of them for those that are asked for, a
/// program that looked for each host of a network found those among its first 16 alone, and
/// no other program reached a new one.
#[test]
fn a_sweep_of_a_network_finds_each_host_that_is_there() {
    let _serial = serial();
    let _fresh = Fresh::start();
    let there = [7, 77, 130, 200, 254];
    let answer = |hop: [u8; 4]| count(|| receive(ARP_OP_REPLY, ([2, 0, 0, 0, 0, hop[3]], hop), HOST_IP)).1;
    let mut reached = 0;
    for host in 1..=254 {
        assert_eq!(count(|| assert_eq!(own([10, 0, 2, host], ICMP, 8), Ok(()))), (1, 0), "{host}");
        if host == 150 {
            // Another program goes to a new host.
            assert_eq!(own([10, 0, 5, 9], TCP, SYN), Ok(()));
            assert_eq!(answer([10, 0, 5, 9]), 1);
        }
    }
    pass(1);
    for host in there {
        reached += answer([10, 0, 2, host]);
    }
    assert_eq!(reached, there.len());
    // Each of the others is asked for three times, and then the program hears of each.
    let before = sent();
    for _ in 0..3 {
        assert_eq!(told(), []);
        pass(1_000);
        arp::run_due();
    }
    assert_eq!((sent() - before, told().len()), (2 * (254 - there.len()), 254 - there.len()));
    assert!(there.iter().all(|&host| arp::lookup(LINK, &[10, 0, 2, host], true).is_some()));
}

/// Defect: packets from outside to eight addresses that nobody has took each place that
/// was for others than sockets, and so for the router's own address too.
#[test]
fn dead_addresses_asked_for_from_outside_do_not_hide_the_router() {
    let _serial = serial();
    let _fresh = Fresh::start();
    for host in 1..=8 {
        assert!(forward([10, 0, 2, host], host));
    }
    // An echo reply, a packet that is forwarded, and a connection all go by the router.
    assert_eq!(own(HOP, ICMP, 0), Ok(()));
    assert!(forward(HOP, 9));
    assert_eq!(own(HOP, TCP, SYN), Ok(()));
    assert_eq!(count(|| receive(ARP_OP_REPLY, (HOP_MAC, HOP), HOST_IP)), (0, 3));
}

/// All that waits has one limit, of which what is for others may take a quarter. What it
/// held is free again once it went, was given up, or made room.
#[test]
fn what_waits_holds_no_more_memory_than_its_limit() {
    let _serial = serial();
    let _fresh = Fresh::start();
    let long = 60_000;
    let send = |host: u8, own: bool| {
        let quote = packet([10, 9, 0, host], 20);
        let forwarded = (!own).then_some(Forwarded { quote, seen: None });
        enqueue_arp_pending(LINK, [10, 0, 2, host], vec![packet(HOST_IP, long)], !own, forwarded)
    };
    for _ in 0..2 {
        let others = (1..=60).take_while(|&host| send(host, false).is_ok()).count();
        assert_eq!(others, WAITING_BYTES / 4 / (long + 100));
        assert_eq!(told(), [([10, 9, 0, others as u8 + 1], UNREACHABLE)]);
        let sockets = (100..=250).take_while(|&host| send(host, true).is_ok()).count();
        assert_eq!(others + sockets, WAITING_BYTES / (long + 100));
        // One that answers takes its packet, and there is room for another.
        receive(ARP_OP_REPLY, (HOP_MAC, [10, 0, 2, 100]), HOST_IP);
        assert_eq!((send(251, true), send(252, true)), (Ok(()), Err(TxError::NoHost)));
        for _ in 0..3 {
            pass(1_000);
            arp::run_due();
        }
        told();
        arp::flush(LINK);
    }
}
