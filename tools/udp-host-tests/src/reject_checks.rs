//! What the sender of a rejected segment gets: a reset from the host that it was to,
//! whether rules know connections (`ct`, or a translation) or not.
use super::inet6_checks::{frames, fresh, resolve_peer, OWN, PEER};
use super::tests::serial;
use crate::net::answers::{expr::Reject, reject, track};
use crate::net::firewall::Seen;
use crate::net::interface::Link;
use crate::net::ipv4::{self, Ipv4Packet, PROTOCOL_TCP};
use crate::net::ipv6::{self, Addr, Ipv6Packet};
use crate::net::tcp::{tcp_checksum, SEGMENTS};
use crate::net::{ip::Ip, SENT};

const HERE: [u8; 4] = [10, 0, 2, 15];
const CLIENT: [u8; 4] = [10, 0, 2, 77];
const SERVER: [u8; 4] = [192, 0, 2, 9];
const SERVER6: Addr = [0x20, 1, 0x0d, 0xb8, 0, 9, 0, 0, 0, 0, 0, 0, 0, 0, 0, 7];

/// A connection as rules see its first packet, and none, as without `ct`.
const KNOWN: [Option<Seen>; 2] = [None, Some(Seen { state: track::NEW, entry: Some((false, 0)) })];

/// A SYN from port 40000 to port 25.
fn syn(from: Ip, to: Ip) -> Vec<u8> {
    let mut segment = vec![0; 20];
    segment[..4].copy_from_slice(&[0x9c, 0x40, 0, 25]);
    segment[4..8].copy_from_slice(&7u32.to_be_bytes());
    (segment[12], segment[13]) = (5 << 4, 2);
    let sum = tcp_checksum(from, to, &segment);
    segment[16..18].copy_from_slice(&sum.to_be_bytes());
    segment
}

/// Whether `segment` resets the connection that `syn` asks for.
fn resets(segment: &[u8], from: Ip, to: Ip) -> bool {
    segment[..4] == [0, 25, 0x9c, 0x40]
        && segment[8..12] == 8u32.to_be_bytes()
        && segment[13] == 4 | 16
        && tcp_checksum(from, to, segment) == 0
}

#[test]
fn a_reset_of_ipv4_is_from_the_host_that_the_segment_was_to() {
    let _serial = serial();
    let reject = |from: [u8; 4], seen| {
        let segment = syn(from.into(), SERVER.into());
        let packet = Ipv4Packet::try_build(from, SERVER, PROTOCOL_TCP, ipv4::DEFAULT_TTL, &segment).unwrap();
        reject::answer4(&Ipv4Packet::parse(&packet).unwrap(), Reject::Reset, seen);
    };
    for seen in KNOWN {
        // This host's own, rejected at the output.
        SEGMENTS.lock().unwrap().clear();
        reject(HERE, seen);
        let got = core::mem::take(&mut *SEGMENTS.lock().unwrap());
        assert!(got.len() == 1 && resets(&got[0], SERVER.into(), HERE.into()), "{seen:?} {got:?}");
        // One that this host was to forward.
        *SENT.lock().unwrap() = Some(Vec::new());
        reject(CLIENT, seen);
        let sent = SENT.lock().unwrap().take().unwrap();
        assert_eq!(sent.len(), 1, "{seen:?}");
        let ip = Ipv4Packet::parse(&sent[0]).unwrap();
        assert_eq!((ip.src_ip, ip.dst_ip), (SERVER, CLIENT));
        assert!(resets(ip.payload, SERVER.into(), CLIENT.into()));
    }
}

#[test]
fn a_reset_of_ipv6_is_from_the_host_that_the_segment_was_to() {
    let _serial = serial();
    fresh();
    let reject = |from: Addr, seen| {
        let segment = syn(from.into(), SERVER6.into());
        let packet = ipv6::build(&from, &SERVER6, ipv6::TCP, 64, &segment).unwrap();
        reject::answer6(&Ipv6Packet::parse(&packet, Link::FIRST).unwrap(), Reject::Reset, seen);
    };
    // The first one waits for the address of its neighbor.
    reject(PEER, None);
    frames();
    resolve_peer();
    assert_eq!(frames().len(), 1);
    for seen in KNOWN {
        SEGMENTS.lock().unwrap().clear();
        reject(OWN, seen);
        let got = core::mem::take(&mut *SEGMENTS.lock().unwrap());
        assert!(got.len() == 1 && resets(&got[0], SERVER6.into(), OWN.into()), "{seen:?} {got:?}");
        reject(PEER, seen);
        let sent = frames();
        assert_eq!(sent.len(), 1, "{seen:?}");
        let ip = Ipv6Packet::parse(&sent[0].1, Link::FIRST).unwrap();
        assert_eq!((ip.src, ip.dst), (SERVER6, PEER));
        assert!(resets(&ip.bytes[ipv6::HEADER_SIZE..], SERVER6.into(), PEER.into()));
    }
}
