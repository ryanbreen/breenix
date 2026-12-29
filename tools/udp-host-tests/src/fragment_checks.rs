//! IPv4 fragments put together again (RFC 791 section 3.2, RFC 1122 section
//! 3.3.2, and RFC 5722) through the kernel's own files. `fragment6_checks.rs`
//! has what both versions share.
use super::tests::serial;
use super::*;
use crate::errno::EAGAIN;
use crate::net::ip::Ip;
use crate::net::ipv4::{internet_checksum, Ipv4Packet, PROTOCOL_ICMP, PROTOCOL_UDP};
use crate::net::reassembly::{Key, Piece, Reassembly, Rules};
use crate::net::{nd_timer, NOW_MS, SENT};
use crate::socket::addr::SockAddr;
use crate::socket::object::Socket;
use std::sync::atomic::Ordering;

const HOST: [u8; 4] = [10, 0, 2, 15];
const PEER: [u8; 4] = [10, 0, 2, 2];
const MORE: u16 = 0x2000;

fn bytes(len: usize) -> Vec<u8> {
    (0..len).map(|at| (at * 7 + at / 251) as u8).collect()
}

/// Part of a packet from `PEER`: its flags, and where its data starts.
fn part(dst: [u8; 4], protocol: u8, id: u16, flags: u16, start: usize, data: &[u8]) -> Vec<u8> {
    Ipv4Packet::try_build_as(PEER, dst, protocol, 61, data, id, flags | (start / 8) as u16).unwrap()
}

fn arrive(packet: &[u8]) {
    let frame = net::ethernet::EthernetFrame {
        src_mac: [1; 6],
        dst_mac: [2; 6],
        ethertype: net::ethernet::ETHERTYPE_IPV4,
        payload: packet,
    };
    net::ipv4::handle_ipv4(&frame, &Ipv4Packet::parse(packet).unwrap());
}

/// `message` as a link of 1500 bytes cuts it.
fn cut(protocol: u8, id: u16, message: &[u8]) -> Vec<Vec<u8>> {
    let pieces = net::fragment::pieces(message.len(), 1500).unwrap();
    pieces
        .map(|piece| {
            let data = &message[piece.start..piece.start + piece.len];
            Ipv4Packet::try_build_as(PEER, HOST, protocol, 61, data, id, piece.flags_offset).unwrap()
        })
        .collect()
}

fn after(ms: u64) {
    NOW_MS.fetch_add(ms, Ordering::Relaxed);
    nd_timer::run();
}

/// What is sent to the wire while `f` runs.
fn sent(f: impl FnOnce()) -> Vec<Vec<u8>> {
    *SENT.lock().unwrap() = Some(Vec::new());
    f();
    SENT.lock().unwrap().take().unwrap()
}

fn receiver() -> (Arc<Socket>, u16) {
    let sk = endpoint();
    sk.ops().bind(&sk, &SockAddr::Inet { addr: HOST, port: 0 }).unwrap();
    let SockAddr::Inet { port, .. } = sk.ops().local_name(&sk) else { panic!() };
    (sk, port)
}

fn datagram(port: u16, data: &[u8]) -> Vec<u8> {
    net::udp::try_build_udp_packet(PEER, HOST, 53, port, data).unwrap()
}

fn got(sk: &Arc<Socket>) -> Result<Vec<u8>, i32> {
    let (n, msg) = recv(sk, 70_000, 0);
    n.map(|_| msg.data)
}

#[test]
fn a_datagram_in_fragments_reaches_its_socket() {
    let _serial = serial();
    let (sk, port) = receiver();
    // An answer of a name server, and the longest datagram, in any order.
    for (id, len) in [(1, 4000), (2, 65_507)] {
        let packets = cut(PROTOCOL_UDP, id, &datagram(port, &bytes(len)));
        for packet in packets.iter().rev() {
            assert_eq!(got(&sk), Err(EAGAIN));
            arrive(packet);
        }
        assert!(got(&sk) == Ok(bytes(len)), "{len}");
    }
    // Another packet's fragments do not mix with it, though it has its number.
    let packets = cut(PROTOCOL_UDP, 3, &datagram(port, &bytes(2000)));
    arrive(&packets[0]);
    arrive(&part(HOST, PROTOCOL_ICMP, 3, 0, 1480, &[0; 528]));
    assert_eq!(got(&sk), Err(EAGAIN));
    arrive(&packets[1]);
    assert!(got(&sk) == Ok(bytes(2000)));
}

#[test]
fn a_ping_longer_than_a_packet_is_answered() {
    let _serial = serial();
    let mut echo = vec![8, 0, 0, 0, 0, 1, 0, 1];
    echo.extend_from_slice(&bytes(2000));
    let checksum = internet_checksum(&echo);
    echo[2..4].copy_from_slice(&checksum.to_be_bytes());
    let replies = sent(|| cut(PROTOCOL_ICMP, 7, &echo).iter().for_each(|packet| arrive(packet)));
    let [reply] = &replies[..] else { panic!("{} replies", replies.len()) };
    assert_eq!((reply[20], reply.len()), (0, 2028));
    assert!(reply[28..] == bytes(2000));
}

#[test]
fn the_first_fragment_s_header_and_congestion_marks_survive() {
    let header = |tos: u8, flags: u16, options: &[u8], data: &[u8]| {
        let mut packet = part(HOST, PROTOCOL_UDP, 9, flags, if flags == MORE { 0 } else { 16 }, data);
        packet[0] += (options.len() / 4) as u8;
        packet[1] = tos;
        packet.splice(20..20, options.iter().copied());
        let total = packet.len() as u16;
        packet[2..4].copy_from_slice(&total.to_be_bytes());
        packet[10..12].fill(0);
        let checksum = internet_checksum(&packet[..20 + options.len()]);
        packet[10..12].copy_from_slice(&checksum.to_be_bytes());
        packet
    };
    let take = |packet: &[u8]| net::parts::take4(&Ipv4Packet::parse(packet).unwrap());
    let _serial = serial();
    assert_eq!(take(&header(0xb9, MORE, &[1, 1, 1, 0], &[1; 16])), None);
    let whole = take(&header(3, 0, &[], &[2; 5])).unwrap();
    let ip = Ipv4Packet::parse(&whole).unwrap();
    assert_eq!((ip.ihl, ip.tos, ip.flags_fragment, whole.len()), (6, 0xbb, 0, 45));
    assert_eq!(internet_checksum(ip.header), 0);
    assert_eq!(ip.payload, [&[1; 16][..], &[2; 5]].concat());
}

#[test]
fn a_packet_that_stays_incomplete_is_told_of_once() {
    let _serial = serial();
    // An error that is sent uses up the time to the next.
    let kinds = |ms: u64| -> Vec<(u8, u8)> {
        sent(|| after(ms)).iter().map(|packet| (packet[20], packet[21])).collect()
    };
    let error = {
        let mut error = vec![3, 1, 0, 0, 0, 0, 0, 0];
        error.extend_from_slice(&[0; 24]);
        error
    };
    arrive(&part(HOST, PROTOCOL_UDP, 20, MORE, 0, &[1; 16]));
    // None for one whose first fragment did not come, one to all hosts, or one
    // of an error (RFC 1122 section 3.2.2).
    arrive(&part(HOST, PROTOCOL_UDP, 21, MORE, 16, &[1; 16]));
    arrive(&part([10, 0, 2, 255], PROTOCOL_UDP, 22, MORE, 0, &[1; 16]));
    arrive(&part(HOST, PROTOCOL_ICMP, 23, MORE, 0, &error));
    assert_eq!(kinds(29_000), []);
    assert_eq!(kinds(1_000), [(11, 1)]);
    assert_eq!(kinds(60_000), []);
}

#[test]
fn fragments_no_packet_has_are_dropped() {
    let _serial = serial();
    let (sk, port) = receiver();
    let whole = datagram(port, &bytes(40));
    // Not a multiple of 8 with more to come, and past the longest packet.
    arrive(&part(HOST, PROTOCOL_UDP, 30, MORE, 0, &whole[..15]));
    arrive(&part(HOST, PROTOCOL_UDP, 30, 0, 65_528, &[0; 8]));
    // Neither held the packet up.
    arrive(&part(HOST, PROTOCOL_UDP, 30, MORE, 0, &whole[..16]));
    arrive(&part(HOST, PROTOCOL_UDP, 30, 0, 16, &whole[16..]));
    assert_eq!(got(&sk), Ok(bytes(40)));
    // One that overlaps ends the packet (RFC 5722).
    arrive(&part(HOST, PROTOCOL_UDP, 31, MORE, 0, &whole[..24]));
    arrive(&part(HOST, PROTOCOL_UDP, 31, MORE, 16, &whole[16..32]));
    arrive(&part(HOST, PROTOCOL_UDP, 31, 0, 24, &whole[24..]));
    assert_eq!(got(&sk), Err(EAGAIN));
    // One for another host is not held at all.
    let counted = |f: &dyn Fn()| {
        let requested = || net::counters::Mib::IpReasmReqds;
        let before = net::counters::value(requested());
        f();
        net::counters::value(requested()) - before
    };
    assert_eq!(counted(&|| arrive(&part([10, 0, 2, 77], PROTOCOL_UDP, 32, MORE, 0, &whole[..16]))), 0);
    after(60_000);
}

/// The number of a packet that stayed incomplete comes again on another (RFC 791
/// section 3.2 gives it 16 bits). A datagram without a checksum could not tell.
#[test]
fn a_number_used_again_does_not_mix_two_packets() {
    let _serial = serial();
    let (sk, port) = receiver();
    let unsummed = |id: u16, fill: u8| {
        let mut datagram = datagram(port, &[fill; 2000]);
        datagram[6..8].fill(0);
        cut(PROTOCOL_UDP, id, &datagram)
    };
    let all = |packets: &[Vec<u8>]| packets.iter().for_each(|packet| arrive(packet));
    let is = |fill: u8| got(&sk) == Ok(vec![fill; 2000]);
    // Both go, and leave nothing for a third.
    let (old, new) = (unsummed(40, 1), unsummed(40, 2));
    arrive(&old[0]);
    (0..2).for_each(|_| all(&new));
    all(&old);
    assert!(got(&sk) == Err(EAGAIN));
    // One that the network repeats changes nothing.
    let repeated = unsummed(41, 1);
    arrive(&repeated[0]);
    all(&repeated);
    assert!(is(1));
    // The old one's time is over, and the timer is late.
    let (old, late) = (unsummed(42, 1), unsummed(42, 2));
    arrive(&old[0]);
    NOW_MS.fetch_add(30_000, Ordering::Relaxed);
    all(&new);
    assert!(is(2), "a number is free again after its time");
    arrive(&late[1]);
    assert!(got(&sk) == Err(EAGAIN));
    arrive(&late[0]);
    assert!(is(2));
    let told = sent(|| after(0));
    assert_eq!((told.len(), told[0][20], told[0][21]), (1, 11, 1), "the old one's sender is told");
    // The next error may go out.
    crate::time::TICKS.fetch_add(100, Ordering::Relaxed);
}

/// One address that sends more than its share loses its own packets, and many
/// that do lose the oldest.
#[test]
fn a_flood_of_fragments_stays_within_its_share() {
    const RULES: Rules = Rules { timeout_ms: 1_000_000, pieces: 128 };
    let key = |src: [u8; 4], id: u32| Key { src: Ip::from(src), dst: HOST.into(), protocol: 17, id };
    let piece = |start: usize, more: bool, len: usize| Piece::of(&bytes(len), 0, start, more).unwrap();
    let mut parts = Reassembly::new();
    let mut now = 0;
    let mut take = |parts: &mut Reassembly, key: Key, piece: Piece| {
        now += 1;
        parts.take(key, piece, &RULES, now).is_some()
    };
    // The flood does not reach the packet of another.
    take(&mut parts, key(PEER, 0), piece(0, true, 8));
    for id in 0..10_000 {
        take(&mut parts, key([10, 0, 2, 9], id), piece(0, true, 60_000));
    }
    assert!(take(&mut parts, key(PEER, 0), piece(8, false, 8)));
    // Sixteen addresses' long packets are more than all may have.
    for host in 0..16 {
        for id in 0..16 {
            take(&mut parts, key([10, 0, 3, host], id), piece(0, true, 60_000));
        }
    }
    let mut left = 0;
    while parts.expire(u64::MAX).is_some() {
        left += 1;
    }
    assert_eq!(left, 4 * 1024 * 1024 / 60_000, "4 MiB in all");
}

/// A datagram that was refused stays refused until its time is over, whatever
/// else comes, so that its late fragments are not joined to another's.
#[test]
fn a_flood_does_not_bring_a_refused_datagram_back() {
    const RULES: Rules = Rules { timeout_ms: 30_000, pieces: 128 };
    let key = |src: [u8; 4], id: u32| Key { src: Ip::from(src), dst: HOST.into(), protocol: 17, id };
    let piece = |start: usize, more: bool, len: usize| Piece::of(&bytes(len), 0, start, more).unwrap();
    let refuse = |parts: &mut Reassembly, id: u32| {
        assert!(parts.take(key(PEER, id), piece(0, true, 16), &RULES, 0).is_none());
        assert!(parts.take(key(PEER, id), piece(8, true, 16), &RULES, 0).is_none());
    };
    let mut parts = Reassembly::new();
    refuse(&mut parts, 7);
    // More than one address may have, and more than all may.
    for id in 100..200 {
        parts.take(key(PEER, id), piece(0, true, 8), &RULES, 1);
    }
    for host in 0..200 {
        parts.take(key([10, 0, 3, host], 1), piece(0, true, 8), &RULES, 1);
    }
    // The end of the old one, and the start of the next with its number.
    assert!(parts.take(key(PEER, 7), piece(8, false, 8), &RULES, 29_999).is_none());
    assert!(parts.take(key(PEER, 7), piece(0, true, 8), &RULES, 29_999).is_none(), "of two datagrams");
    assert!(parts.take(key(PEER, 7), piece(0, true, 8), &RULES, 30_000).is_none());
    assert!(parts.take(key(PEER, 7), piece(8, false, 8), &RULES, 30_000).is_some(), "its time is over");

    // They are bounded too. One address over its share begins no other until the
    // time of one is over, and what it began before goes on, as others do.
    let mut parts = Reassembly::new();
    parts.take(key(PEER, 0), piece(0, true, 8), &RULES, 0);
    (1..=128).for_each(|id| refuse(&mut parts, id));
    let whole = |parts: &mut Reassembly, key: Key, now: u64| {
        parts.take(key, piece(0, true, 8), &RULES, now);
        parts.take(key, piece(8, false, 8), &RULES, now).is_some()
    };
    assert!(!whole(&mut parts, key(PEER, 129), 1));
    assert!(!whole(&mut parts, key(PEER, 1), 1), "the oldest is known still");
    assert!(whole(&mut parts, key(PEER, 0), 1));
    assert!(whole(&mut parts, key([10, 0, 3, 1], 129), 1));
    assert!(whole(&mut parts, key(PEER, 129), 30_000));
}
