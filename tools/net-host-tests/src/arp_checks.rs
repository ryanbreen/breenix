//! ARP's request and reply frames are a fixed 60 bytes (RFC 826's 28-byte
//! Ethernet/IPv4 packet in a minimum-size Ethernet II frame), so ARP output
//! needs no heap and a refused allocation can neither drop a reply to a
//! received request nor the request an unresolved send relies on.
use super::arp::{self, ArpPacket, ARP_OP_REPLY, ARP_OP_REQUEST};
use super::interface::Link;
use super::ethernet::{EthernetFrame, BROADCAST_MAC, ETHERTYPE_ARP};
use super::neighbors::State;
use super::{ALIAS_IP, HOST_IP, HOST_MAC, TRANSMITTED};

const PEER_MAC: [u8; 6] = [0x02, 0, 0, 0, 0, 7];
const PEER_IP: [u8; 4] = [10, 0, 2, 7];

/// The ARP and pending-queue checks read the one transmit record.
pub(super) fn serial() -> std::sync::MutexGuard<'static, ()> {
    static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());
    SERIAL.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub(super) fn receive(operation: u16, sender: ([u8; 6], [u8; 4]), target: [u8; 4]) {
    let packet = ArpPacket::build(operation, &sender.0, &sender.1, &[0; 6], &target);
    let frame = EthernetFrame {
        dst_mac: BROADCAST_MAC,
        src_mac: sender.0,
        ethertype: ETHERTYPE_ARP,
        payload: &packet,
    };
    arp::handle_arp(Link::Ethernet(0), &frame, &ArpPacket::parse(&packet).unwrap());
}

#[test]
fn every_address_of_the_interface_is_answered_for_and_asked_from() {
    let _serial = serial();
    let (before, _) = transmitted();
    receive(ARP_OP_REQUEST, (PEER_MAC, PEER_IP), ALIAS_IP);
    let (count, sent) = transmitted();
    assert_eq!(count, before + 1, "the alias went unanswered");
    assert_eq!(sent[28..32], ALIAS_IP, "the reply is the alias's");
    receive(ARP_OP_REQUEST, (PEER_MAC, PEER_IP), [10, 0, 2, 99]);
    assert_eq!(transmitted().0, count, "answered for another host");
    // But for one that it is to answer for, with its own hardware address.
    *super::proxies::FOR.lock() = [10, 0, 2, 99];
    receive(ARP_OP_REQUEST, (PEER_MAC, PEER_IP), [10, 0, 2, 99]);
    let (count, sent) = transmitted();
    assert_eq!((count, &sent[22..28], &sent[28..32]), (before + 2, &HOST_MAC[..], &[10, 0, 2, 99][..]));
    // An answer about it is another host's.
    receive(ARP_OP_REPLY, (PEER_MAC, PEER_IP), [10, 0, 2, 99]);
    assert_eq!(transmitted().0, count);
    *super::proxies::FOR.lock() = [0; 4];

    arp::request(Link::Ethernet(0), &[198, 51, 100, 9]).unwrap();
    assert_eq!(transmitted().1[28..32], ALIAS_IP, "asked from the address on that network");
}

#[test]
fn a_permanent_entry_outlasts_learning_eviction_and_a_lost_lease() {
    let _serial = serial();
    let fixed = [10, 0, 2, 50];
    arp::flush(Link::Ethernet(0));
    arp::set(Link::Ethernet(0), &fixed, &[2, 0, 0, 0, 0, 50], true).unwrap();
    receive(ARP_OP_REPLY, ([2, 0, 0, 0, 0, 99], fixed), HOST_IP);
    for host in 100..140 {
        receive(ARP_OP_REPLY, ([2, 0, 0, 0, 0, host], [10, 0, 2, host]), HOST_IP);
    }
    assert_eq!(arp::lookup(Link::Ethernet(0), &fixed, true), Some([2, 0, 0, 0, 0, 50]));
    assert!(arp::lookup(Link::Ethernet(0), &[10, 0, 2, 139], true).is_some(), "the last neighbor was not learned");
    assert_eq!(arp::entry(Link::Ethernet(0), &fixed).unwrap().flags(), 6);
    arp::clear(Link::FIRST);
    assert_eq!(arp::entries(Link::FIRST).unwrap().len(), 1);

    // Only a quarter of the entries may be permanent, so the rest is left to learn in.
    let set = |host: u8| arp::set(Link::Ethernet(0), &[10, 0, 2, host], &PEER_MAC, true);
    assert_eq!((1..=8).map(set).filter(|result| result.is_err()).count(), 1);
    assert!(arp::remove(Link::Ethernet(0), &fixed) && !arp::remove(Link::Ethernet(0), &fixed));
    arp::flush(Link::Ethernet(0));
    assert_eq!(arp::lookup(Link::Ethernet(0), &[10, 0, 2, 1], true), None);
}

/// A question for one neighbor has it, and nobody's hardware address is 0.
#[test]
fn no_neighbor_has_the_hardware_address_0() {
    let _serial = serial();
    let link = Link::Ethernet(0);
    arp::flush(link);
    receive(ARP_OP_REPLY, ([0; 6], PEER_IP), HOST_IP);
    assert_eq!(arp::entry(link, &PEER_IP), None);
    receive(ARP_OP_REPLY, (PEER_MAC, PEER_IP), HOST_IP);
    receive(ARP_OP_REPLY, ([0; 6], PEER_IP), HOST_IP);
    for permanent in [false, true] {
        assert_eq!(arp::set(link, &PEER_IP, &[0; 6], permanent), Err(crate::syscall::errno::EINVAL));
    }
    let entry = arp::entry(link, &PEER_IP).unwrap();
    assert_eq!((entry.mac, arp::entries(link).unwrap()), (Some(PEER_MAC), vec![entry]));
    arp::flush(link);
}

/// Defect: an entry was good for ever, so what was sent to a neighbor whose hardware address
/// changed was lost until a packet of its own came with the new one.
#[test]
fn a_neighbor_that_does_not_answer_is_asked_for_anew() {
    let _serial = serial();
    let link = Link::Ethernet(0);
    let pass = |ms| {
        crate::time::NOW_MS.fetch_add(ms, core::sync::atomic::Ordering::Relaxed);
        let before = transmitted().0;
        arp::run_due();
        let (count, sent) = transmitted();
        assert!(count <= before + 1);
        (count > before).then_some(sent)
    };
    arp::flush(link);
    receive(ARP_OP_REPLY, (PEER_MAC, PEER_IP), HOST_IP);
    let state = || arp::entry(link, &PEER_IP).map(|entry| entry.state);
    let reachable = |state| matches!(state, Some(State::Reachable { .. }));

    // One that is used is asked by itself 5 s after its 30 s are over, and answers.
    assert!(pass(29_000).is_none() && reachable(state()));
    assert!(pass(1_000).is_none() && state() == Some(State::Stale));
    assert!(pass(100_000).is_none(), "asked for an entry that nobody uses");
    assert_eq!(arp::lookup(link, &PEER_IP, true), Some(PEER_MAC));
    assert!(pass(4_999).is_none());
    assert_eq!(pass(1), Some(expected_frame(PEER_MAC, ARP_OP_REQUEST, [0; 6])));
    receive(ARP_OP_REPLY, (PEER_MAC, PEER_IP), HOST_IP);
    assert!(reachable(state()) && pass(5_000).is_none());

    // It is asked at once when TCP gets no answer, and goes after three times. An answer of
    // the last seconds is believed.
    receive(ARP_OP_REPLY, (PEER_MAC, PEER_IP), HOST_IP);
    assert!(pass(4_999).is_none());
    arp::doubt(link, &PEER_IP);
    assert!(pass(1).is_none());
    for ask in 0..3 {
        arp::doubt(link, &PEER_IP);
        assert!(pass(if ask == 0 { 0 } else { 1_000 }).is_some(), "ask {ask}");
        assert_eq!(arp::lookup(link, &PEER_IP, true), Some(PEER_MAC));
    }
    assert!(pass(1_000).is_none());
    assert_eq!(state(), None);

    // Its new address counts from any packet of its own, but shows no way there and back.
    let new = [2, 0, 0, 0, 0, 8];
    receive(ARP_OP_REPLY, (PEER_MAC, PEER_IP), HOST_IP);
    receive(ARP_OP_REQUEST, (new, PEER_IP), [10, 0, 2, 99]);
    assert_eq!(state(), Some(State::Stale));
    assert_eq!(arp::lookup(link, &PEER_IP, true), Some(new));

    // One that was set to stay is not asked for.
    arp::set(link, &PEER_IP, &PEER_MAC, true).unwrap();
    arp::doubt(link, &PEER_IP);
    assert!(pass(100_000).is_none());
    assert_eq!(state(), Some(State::Permanent));
    arp::flush(link);
}

fn transmitted() -> (usize, [u8; 64]) {
    *TRANSMITTED.lock()
}

fn expected_frame(dst: [u8; 6], operation: u16, target_mac: [u8; 6]) -> [u8; 64] {
    let mut frame = [0; 64];
    frame[..6].copy_from_slice(&dst);
    frame[6..12].copy_from_slice(&HOST_MAC);
    frame[12..14].copy_from_slice(&ETHERTYPE_ARP.to_be_bytes());
    frame[14..42].copy_from_slice(&ArpPacket::build(
        operation, &HOST_MAC, &HOST_IP, &target_mac, &PEER_IP,
    ));
    frame
}

#[test]
fn e1_16_received_request_is_answered_without_the_heap() {
    let _serial = serial();
    let request = ArpPacket::build(ARP_OP_REQUEST, &PEER_MAC, &PEER_IP, &[0; 6], &HOST_IP);
    let frame = EthernetFrame {
        dst_mac: BROADCAST_MAC,
        src_mac: PEER_MAC,
        ethertype: ETHERTYPE_ARP,
        payload: &request,
    };
    let parsed = ArpPacket::parse(&request).unwrap();
    let (before, _) = transmitted();
    let ((), refused) = crate::fail_alloc::fail_nth(0, || arp::handle_arp(Link::Ethernet(0), &frame, &parsed));
    assert!(!refused, "answering a request allocated");
    let (count, sent) = transmitted();
    assert_eq!(count, before + 1, "the request went unanswered");
    assert_eq!(sent, expected_frame(PEER_MAC, ARP_OP_REPLY, PEER_MAC));
}

#[test]
fn e1_16_request_for_an_unresolved_send_needs_no_heap() {
    let _serial = serial();
    let (before, _) = transmitted();
    let (result, refused) = crate::fail_alloc::fail_nth(0, || arp::request(Link::Ethernet(0), &PEER_IP));
    assert!(!refused, "building the request allocated");
    assert_eq!(result, Ok(()));
    let (count, sent) = transmitted();
    assert_eq!(count, before + 1);
    assert_eq!(sent, expected_frame(BROADCAST_MAC, ARP_OP_REQUEST, [0; 6]));
}
