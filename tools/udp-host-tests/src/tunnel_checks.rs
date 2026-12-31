//! Packets that a program writes to a tunnel device, through the stack's own input:
//! IPv6 on a link without neighbors, and packets that are cut, damaged, or longer
//! than they say, which must do no more than be lost. Each is an allocation of its
//! own length, so a read past its end stops the check.
use super::damage::{damage, Random};
use super::inet6_checks::sealed;
use super::tests::serial;
use crate::net::interface::{Link, IFF_NO_PI, IFF_TAP, IFF_TUN};
use crate::net::ipv4::{internet_checksum, PROTOCOL_ICMP, PROTOCOL_TCP, PROTOCOL_UDP};
use crate::net::ipv6::{self, Addr};
use crate::net::{from_tunnel, inet6, ndisc, GIVEN, SENT, TUNNEL};
use std::sync::atomic::Ordering;

// 3 is kept for the bond of a machine with one port.
const LINK: Link = Link::Tunnel(4);
const PEER: Addr = [0xfe, 0x80, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 9];
const HERE4: [u8; 4] = [10, 9, 0, 1];
const PEER4: [u8; 4] = [10, 9, 0, 2];

/// The tunnel device, for as long as this lives.
struct Device;

impl Device {
    fn new(flags: u16) -> Self {
        TUNNEL.store(flags | IFF_NO_PI, Ordering::Relaxed);
        GIVEN.lock().unwrap().clear();
        *SENT.lock().unwrap() = Some(Vec::new());
        inet6::refresh();
        Device
    }

    fn own(&self) -> Option<(Addr, ndisc::Status)> {
        inet6::own(LINK)[0].map(|own| (own.addr, own.status))
    }
}

impl Drop for Device {
    fn drop(&mut self) {
        TUNNEL.store(0, Ordering::Relaxed);
        inet6::refresh();
        *SENT.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
    }
}

fn packet4(protocol: u8, fragment: u16, options: &[u8], payload: &[u8]) -> Vec<u8> {
    let header = 20 + options.len();
    let mut packet = vec![0x40 | (header / 4) as u8, 0, 0, 0, 0, 7, 0, 0, 64, protocol, 0, 0];
    packet[2..4].copy_from_slice(&((header + payload.len()) as u16).to_be_bytes());
    packet[6..8].copy_from_slice(&fragment.to_be_bytes());
    packet.extend_from_slice(&PEER4);
    packet.extend_from_slice(&HERE4);
    packet.extend_from_slice(options);
    let sum = internet_checksum(&packet);
    packet[10..12].copy_from_slice(&sum.to_be_bytes());
    packet.extend_from_slice(payload);
    packet
}

fn echo4(len: usize) -> Vec<u8> {
    let mut message = vec![0; 8 + len];
    message[0] = 8;
    let sum = internet_checksum(&message);
    message[2..4].copy_from_slice(&sum.to_be_bytes());
    message
}

fn echo6(to: Addr, len: usize) -> Vec<u8> {
    let mut message = vec![0; 8 + len];
    message[0] = 128;
    sealed(PEER, to, message)
}

#[test]
fn a_tunnel_without_neighbors_has_ipv6_at_once() {
    let _serial = serial();
    let device = Device::new(IFF_TUN);
    let (own, status) = device.own().unwrap();
    assert_eq!((status, &own[..2]), (ndisc::Status::Valid, &[0xfe, 0x80][..]));
    assert!(GIVEN.lock().unwrap().is_empty(), "nobody is there to ask");

    // The answer goes to the program without asking who has the address.
    for len in [0, 56, 1232] {
        from_tunnel(LINK, false, &ipv6::build(&PEER, &own, ipv6::ICMPV6, 64, &echo6(own, len)).unwrap());
        let given = core::mem::take(&mut *GIVEN.lock().unwrap());
        assert_eq!(given.len(), 1);
        assert_eq!((&given[0][8..24], &given[0][24..40], given[0][40]), (&own[..], &PEER[..], 129));
        assert_eq!(given[0].len(), 48 + len);
    }
    from_tunnel(LINK, false, &packet4(PROTOCOL_ICMP, 0, &[], &echo4(56)));
    let sent = core::mem::take(SENT.lock().unwrap().as_mut().unwrap());
    assert_eq!(sent.len(), 1);
    assert_eq!((&sent[0][12..16], &sent[0][16..20], sent[0][20]), (&HERE4[..], &PEER4[..], 0));
    drop(device);
    assert!(inet6::own(LINK)[0].is_none(), "the addresses go with the device");
}

#[test]
fn no_packet_of_a_tunnel_is_read_past_its_end() {
    let _serial = serial();
    for (flags, frames) in [(IFF_TUN, false), (IFF_TAP, true)] {
        let device = Device::new(flags);
        let own = device.own().unwrap().0;
        let give = |packet: &[u8]| {
            let exact = Box::<[u8]>::from(packet);
            from_tunnel(LINK, false, &exact);
            if frames {
                from_tunnel(LINK, true, &exact);
            }
        };
        let udp = [&[0x30, 0x39, 0x30, 0x3a, 0, 12, 0, 0][..], b"data"].concat();
        let mut tcp = vec![0; 32];
        (tcp[12], tcp[13], tcp[20], tcp[21]) = (0x80, 2, 2, 4);
        // A header for each hop, one with a route, and a fragment's.
        let chain = [&[43, 0, 5, 2, 0, 0, 0, 0, 44, 0, 0, 0, 0, 0, 0, 0, 58, 0, 0, 1, 0, 0, 0, 7][..], &echo6(own, 24)].concat();
        let solicit = [&[135, 0, 0, 0, 0, 0, 0, 0][..], &own, &[1, 1, 2, 0, 0, 0, 0, 9]].concat();
        let quoted = [&[3, 4, 0, 0, 0, 0, 5, 0][..], &packet4(PROTOCOL_UDP, 0, &[], &udp)].concat();
        let whole = [
            packet4(PROTOCOL_ICMP, 0, &[], &echo4(56)),
            packet4(PROTOCOL_ICMP, 0, &[7, 11, 4, 0, 0, 0, 0, 0, 0, 0, 0, 0], &echo4(8)),
            packet4(PROTOCOL_ICMP, 0, &[], &quoted),
            packet4(PROTOCOL_UDP, 0, &[], &udp),
            packet4(PROTOCOL_UDP, 0x2000, &[], &[0; 64]),
            packet4(PROTOCOL_UDP, 0x1fff, &[], &[0; 64]),
            packet4(PROTOCOL_TCP, 0, &[], &tcp),
            ipv6::build(&PEER, &own, ipv6::ICMPV6, 64, &echo6(own, 56)).unwrap(),
            ipv6::build(&PEER, &own, ipv6::HOP_BY_HOP, 64, &chain).unwrap(),
            ipv6::build(&PEER, &own, ipv6::ICMPV6, 255, &sealed(PEER, own, solicit)).unwrap(),
            ipv6::build(&PEER, &own, PROTOCOL_UDP, 64, &udp).unwrap(),
            ipv6::build(&PEER, &own, PROTOCOL_TCP, 64, &tcp).unwrap(),
        ];
        let mut random = Random::new(u64::from(flags));
        for packet in &whole {
            (0..=packet.len()).for_each(|len| give(&packet[..len]));
            // Longer than it says, up to the longest that a write holds.
            for len in [packet.len() + 1, 1500, 65_535, 65_553] {
                let mut long = packet.clone();
                long.resize(len, 0xff);
                give(&long);
            }
            for _ in 0..4000 {
                let mut bad = packet.clone();
                damage(&mut bad, &[0..60.min(packet.len())], &mut random);
                if bad[0] >> 4 == 4 && random.below(4) != 0 {
                    // With its checksum right it gets further.
                    let header = (usize::from(bad[0] & 15) * 4).clamp(20, bad.len());
                    bad[10..12].fill(0);
                    let sum = internet_checksum(&bad[..header]);
                    bad[10..12].copy_from_slice(&sum.to_be_bytes());
                }
                bad.truncate(1 + random.below(bad.len()));
                give(&bad);
            }
            SENT.lock().unwrap().as_mut().unwrap().clear();
            GIVEN.lock().unwrap().clear();
        }
        // It still answers.
        give(&packet4(PROTOCOL_ICMP, 0, &[], &echo4(0)));
        assert!(!SENT.lock().unwrap().as_ref().unwrap().is_empty());
    }
}
