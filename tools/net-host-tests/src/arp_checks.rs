//! ARP's request and reply frames are a fixed 60 bytes (RFC 826's 28-byte
//! Ethernet/IPv4 packet in a minimum-size Ethernet II frame), so ARP output
//! needs no heap and a refused allocation can neither drop a reply to a
//! received request nor the request an unresolved send relies on.
use super::arp::{self, ArpPacket, ARP_OP_REPLY, ARP_OP_REQUEST};
use super::ethernet::{EthernetFrame, BROADCAST_MAC, ETHERTYPE_ARP};
use super::{HOST_IP, HOST_MAC, TRANSMITTED};

const PEER_MAC: [u8; 6] = [0x02, 0, 0, 0, 0, 7];
const PEER_IP: [u8; 4] = [10, 0, 2, 7];

/// The ARP and pending-queue checks read the one transmit record.
pub(super) fn serial() -> std::sync::MutexGuard<'static, ()> {
    static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());
    SERIAL.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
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
    let ((), refused) = crate::fail_alloc::fail_nth(0, || arp::handle_arp(&frame, &parsed));
    assert!(!refused, "answering a request allocated");
    let (count, sent) = transmitted();
    assert_eq!(count, before + 1, "the request went unanswered");
    assert_eq!(sent, expected_frame(PEER_MAC, ARP_OP_REPLY, PEER_MAC));
}

#[test]
fn e1_16_request_for_an_unresolved_send_needs_no_heap() {
    let _serial = serial();
    let (before, _) = transmitted();
    let (result, refused) = crate::fail_alloc::fail_nth(0, || arp::request(&PEER_IP));
    assert!(!refused, "building the request allocated");
    assert_eq!(result, Ok(()));
    let (count, sent) = transmitted();
    assert_eq!(count, before + 1);
    assert_eq!(sent, expected_frame(BROADCAST_MAC, ARP_OP_REQUEST, [0; 6]));
}
