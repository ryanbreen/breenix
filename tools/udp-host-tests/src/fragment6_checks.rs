//! IPv6 fragments (RFC 8200 section 4.5) and path MTU discovery (RFC 8201)
//! through the kernel's own files. The options' ranges are what a Linux
//! container answered to the same calls.
use super::inet6_checks::*;
use super::tests::serial;
use super::udp6_checks::*;
use super::*;
use crate::errno::*;
use crate::net::fragment6::{self, Packets};
use crate::net::reassembly::Reassembly;
use crate::net::interface::Link;
use crate::net::ipv6::{self, Addr, Ipv6Packet, Marks, Payload, LOOPBACK};
use crate::net::udp::try_build_udp6_packet;
use crate::net::{inet6, MTU, NOW_MS};
use crate::socket::control::Control6;
use crate::socket::object::{OptBuf, Socket};
use crate::socket::opts::{self, *};
use std::sync::atomic::Ordering;

/// A small generator (xorshift), so that a failure happens again.
struct Dice(u64);

impl Dice {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, end: usize) -> usize {
        self.next() as usize % end
    }
}

fn bytes(len: usize) -> Vec<u8> {
    (0..len).map(|at| (at * 7 + at / 251) as u8).collect()
}

fn cut(message: &[u8], mtu: usize, id: u32) -> Vec<Vec<u8>> {
    let packets: Packets = fragment6::cut(&PEER, &OWN, ipv6::UDP, 64.into(), message, mtu, id).unwrap();
    packets.into_iter().collect()
}

/// A fragment as `next` says, from the peer.
fn fragment(next: u8, offset: u16, more: bool, id: u32, data: &[u8]) -> Vec<u8> {
    let mut payload = vec![next, 0];
    payload.extend_from_slice(&(offset | u16::from(more)).to_be_bytes());
    payload.extend_from_slice(&id.to_be_bytes());
    payload.extend_from_slice(data);
    payload
}

fn arrive_fragment(next: u8, offset: u16, more: bool, id: u32, data: &[u8]) {
    arrive(PEER, OWN, ipv6::FRAGMENT, 64, &fragment(next, offset, more, id, data));
}

/// Give `packet` to `parts`: the packet it completed.
fn take(parts: &mut Reassembly, packet: &[u8], now: u64) -> Option<Vec<u8>> {
    let ip = Ipv6Packet::parse(packet, Link::Ethernet(0)).unwrap();
    let Payload::Part(part) = ip.payload() else { panic!("{:?}", ip.payload()) };
    assert_eq!(part.fault(&ip), None);
    let (key, piece) = fragment6::piece(&ip, &part)?;
    fragment6::whole(&parts.take(key, piece, &fragment6::RULES, now)?)
}

fn got(sk: &Arc<Socket>) -> Result<Vec<u8>, i32> {
    let (n, msg) = recv(sk, 70_000, 0);
    n.map(|_| msg.data)
}

fn send(sk: &Arc<Socket>, len: usize) -> Result<usize, i32> {
    send_with(sk, &bytes(len), Some(at(PEER, 700, ETH)), Control6::default())
}

/// Ten minutes later the path may be another.
fn forget_paths() {
    NOW_MS.fetch_add(10 * 60_000, Ordering::Relaxed);
}

/// The lengths of the packets sent since the last call.
fn lengths() -> Vec<usize> {
    frames().into_iter().map(|(_, packet)| packet.len()).collect()
}

/// A router's report that `packet` was too big for a link of `mtu` bytes.
fn too_big(packet: &[u8], mtu: u32) {
    let mut message = vec![2, 0, 0, 0];
    message.extend_from_slice(&mtu.to_be_bytes());
    message.extend_from_slice(&packet[..packet.len().min(1232)]);
    arrive_icmp(GLOBAL, OWN, 60, message);
}

#[test]
fn a_message_cut_for_any_path_is_put_together_again() {
    let mut dice = Dice(0x9e37_79b9_7f4a_7c15);
    let mut parts = Reassembly::new();
    for (round, len) in [1233, 1240, 2464, 9000, 65_535, 65_528].into_iter().cycle().take(60).enumerate() {
        let mtu = 1280 + dice.below((len - 1232).min(4000));
        let message = bytes(len);
        let mut packets = cut(&message, mtu, round as u32);
        assert!(packets.iter().all(|packet| packet.len() <= mtu));
        let (last, before) = packets.split_last().unwrap();
        assert!(before.iter().all(|packet| packet.len() > mtu - 8 && packet.len() % 8 == 0 && packet[43] & 7 == 1));
        assert_eq!(last[43] & 7, 0);
        // In any order, and some twice.
        let again = packets[dice.below(packets.len())].clone();
        for at in (1..packets.len()).rev() {
            packets.swap(at, dice.below(at + 1));
        }
        packets.insert(0, again.clone());
        let mut whole = packets.iter().filter_map(|packet| take(&mut parts, packet, 0));
        let expected = ipv6::build(&PEER, &OWN, ipv6::UDP, 64, &message).unwrap();
        assert!(whole.next() == Some(expected), "{len} bytes for {mtu}");
        // The one that came twice may have started another.
        parts = Reassembly::new();
    }
    assert!(fragment6::cut(&PEER, &OWN, 17, 64.into(), &bytes(65_536), 1500, 0).is_err());
}

#[test]
fn headers_before_the_fragment_header_and_congestion_marks_survive() {
    // Destination options, then the Fragment header (RFC 8200 section 4.5).
    let packet = |class: u8, offset: u16, more: bool, data: &[u8]| {
        let mut payload = vec![ipv6::FRAGMENT, 0, 1, 4, 0, 0, 0, 0];
        payload.extend_from_slice(&fragment(ipv6::UDP, offset, more, 1, data));
        ipv6::build(&PEER, &OWN, 60, Marks { traffic_class: class, ..64.into() }, &payload).unwrap()
    };
    let mut parts = Reassembly::new();
    assert_eq!(take(&mut parts, &packet(2, 16, false, &[2; 5]), 0), None);
    assert_eq!(take(&mut parts, &packet(0xb9, 0, true, &[1; 16]), 0).map(|whole| whole[..2].to_vec()), Some(vec![0x6b, 0x90]));
    take(&mut parts, &packet(3, 16, false, &[2; 5]), 0);
    let whole = take(&mut parts, &packet(1, 0, true, &[1; 16]), 0).unwrap();
    let ip = Ipv6Packet::parse(&whole, Link::Ethernet(0)).unwrap();
    assert_eq!(ip.marks.traffic_class, 3, "one of them met congestion (RFC 3168 section 5.3)");
    let Payload::Upper { next: ipv6::UDP, message, .. } = ip.payload() else { panic!() };
    assert_eq!(message, [&[1; 16][..], &[2; 5]].concat());
}

#[test]
fn a_datagram_in_fragments_reaches_its_socket() {
    let _serial = serial();
    fresh();
    known_peer();
    let (sk, port) = bound(OWN, ETH);
    let data = bytes(5000);
    let packets = cut(&datagram(OWN, port, &data), 1280, 7);
    for packet in packets.iter().rev() {
        assert_eq!(got(&sk), Err(EAGAIN));
        inet6::receive(Link::FIRST, &MAC, packet);
    }
    assert!(got(&sk) == Ok(data));
    // Neighbor discovery does not come in fragments (RFC 6980).
    frames();
    let solicitation = sealed(PEER, OWN, neighbor(135, 0, OWN, &link_option(1, PEER_MAC)));
    arrive(PEER, OWN, ipv6::FRAGMENT, 255, &fragment(ipv6::ICMPV6, 0, true, 8, &solicitation[..16]));
    arrive(PEER, OWN, ipv6::FRAGMENT, 255, &fragment(ipv6::ICMPV6, 16, false, 8, &solicitation[16..]));
    assert!(frames().is_empty());
    // An echo request does, and its answer is cut like it.
    let mut echo = vec![128, 0, 0, 0, 0, 1, 0, 1];
    echo.extend_from_slice(&bytes(3000));
    let echo = sealed(PEER, OWN, echo);
    arrive(PEER, OWN, ipv6::FRAGMENT, 64, &fragment(ipv6::ICMPV6, 0, true, 9, &echo[..2000]));
    arrive(PEER, OWN, ipv6::FRAGMENT, 64, &fragment(ipv6::ICMPV6, 2000, false, 9, &echo[2000..]));
    let mut parts = Reassembly::new();
    let whole = frames().iter().find_map(|(_, packet)| take(&mut parts, packet, 0)).unwrap();
    assert_eq!((whole.len(), whole[40]), (3048, 129));
}

#[test]
fn faults_and_missing_fragments_are_told_to_the_sender() {
    let _serial = serial();
    fresh();
    known_peer();
    // The error that came back: its type, code, and pointer.
    let error = || {
        let sent = frames();
        after(101);
        sent.iter().find(|(_, packet)| packet[40] < 128).map(|(_, packet)| (packet[40], packet[41], u32::from_be_bytes(packet[44..48].try_into().unwrap())))
    };
    arrive_fragment(ipv6::UDP, 0, true, 1, &[0; 15]);
    assert_eq!(error(), Some((4, 0, 4)), "not a multiple of 8: the payload length");
    arrive_fragment(ipv6::UDP, 65_528, false, 1, &[0; 7]);
    assert_eq!(error(), None);
    arrive_fragment(ipv6::UDP, 65_528, false, 1, &[0; 8]);
    assert_eq!(error(), Some((4, 0, 42)), "it ends past 65535: the fragment offset");
    // RFC 7112: the first fragment has all the headers.
    arrive_fragment(60, 0, true, 2, &[58, 1, 1, 4, 0, 0, 0, 0]);
    assert_eq!(error(), Some((4, 3, 0)));
    // A minute after the first of them came.
    arrive_fragment(ipv6::UDP, 0, true, 3, &[0; 16]);
    arrive_fragment(ipv6::UDP, 24, true, 4, &[0; 16]);
    after(59_000);
    assert_eq!(error(), None);
    after(1_000);
    assert_eq!(error(), Some((3, 1, 0)), "only the one whose first fragment came");
    after(60_000);
    assert_eq!(error(), None);
    // One for a group draws none.
    arrive(PEER, ipv6::ALL_NODES, ipv6::FRAGMENT, 64, &fragment(ipv6::UDP, 0, true, 5, &[0; 16]));
    after(60_000);
    assert_eq!(error(), None);
}

#[test]
fn a_flood_of_fragments_costs_a_bounded_amount() {
    let mut parts = Reassembly::new();
    let part = |id: u32, offset: usize, more: bool, len: usize| {
        let payload = fragment(ipv6::UDP, offset as u16, more, id, &vec![1; len]);
        ipv6::build(&PEER, &OWN, ipv6::FRAGMENT, 64, &payload).unwrap()
    };
    // The 33rd packet takes the place of the first.
    for id in 0..33 {
        assert_eq!(take(&mut parts, &part(id, 0, true, 8), u64::from(id)), None);
    }
    assert_eq!(parts.next_due(), Some(60_001));
    assert_eq!(take(&mut parts, &part(32, 8, false, 8), 0).map(|whole| whole.len()), Some(56));
    assert_eq!(take(&mut parts, &part(0, 8, false, 8), 0), None);
    // So does the memory of a few large ones.
    parts = Reassembly::new();
    for id in 0..20 {
        assert_eq!(take(&mut parts, &part(id, 0, true, 60_000), u64::from(id)), None);
    }
    assert_eq!(parts.next_due(), Some(60_003), "17 of them fit in 1 MiB");
    // A packet in more than 64 pieces goes.
    parts = Reassembly::new();
    for at in 0..65 {
        assert_eq!(take(&mut parts, &part(1, 8 + at * 16, true, 8), 0), None);
    }
    assert_eq!(parts.next_due(), None);
    // Overlaps, and an end that moves (RFC 5722).
    for (first, second) in [
        ((0, true, 16), (8, true, 16)),
        ((8, true, 16), (0, true, 16)),
        ((0, true, 24), (8, true, 8)),
        ((8, true, 8), (0, true, 24)),
        ((8, false, 8), (16, false, 8)),
        ((8, false, 8), (16, true, 8)),
        ((16, true, 8), (8, false, 8)),
    ] {
        parts = Reassembly::new();
        for (offset, more, len) in [first, second] {
            assert_eq!(take(&mut parts, &part(1, offset, more, len), 0), None);
        }
        assert_eq!(parts.next_due(), None, "{first:?} {second:?}");
    }
}

#[test]
fn random_fragments_never_make_a_packet_that_was_not_sent() {
    let _serial = serial();
    fresh();
    known_peer();
    let (sk, port) = bound(OWN, ETH);
    let mut dice = Dice(42);
    let message = datagram(OWN, port, &bytes(3000));
    for _ in 0..20_000 {
        let mut packets = cut(&message, 1280, dice.below(3) as u32);
        let packet = &mut packets[0];
        // A few of its bytes are others, from the length on, and it may be cut.
        for _ in 0..1 + dice.below(4) {
            let at = [4, 5, 6, 40, 41, 42, 43, 44, 47, 48 + dice.below(8)][dice.below(10)];
            packet[at] = dice.next() as u8;
        }
        packet.truncate(1 + dice.below(packet.len()));
        inet6::receive(Link::FIRST, &MAC, packet);
        let whole = packets.swap_remove(1 + dice.below(packets.len() - 1));
        inet6::receive(Link::FIRST, &MAC, &whole);
        if let Ok(data) = got(&sk) {
            assert!(data == bytes(3000));
        }
        after(20);
    }
}

#[test]
fn a_datagram_over_the_path_mtu_is_cut_or_refused_as_the_socket_asks() {
    let _serial = serial();
    fresh();
    let (sk, _) = bound(OWN, ETH);
    // The whole datagram waits for the neighbor.
    assert_eq!(send(&sk, 4000), Ok(4000));
    assert_eq!(lengths(), [72], "a solicitation");
    resolve_peer();
    let sent: Vec<_> = frames().into_iter().map(|(_, packet)| packet).collect();
    assert_eq!(sent.iter().map(Vec::len).collect::<Vec<_>>(), [1496, 1496, 1160]);
    assert!(sent.iter().all(|packet| packet[44..48] == sent[0][44..48]), "one identification");
    // RFC 8201 section 4: it falls to what a router says, and not under 1280.
    too_big(&sent[0], 1400);
    assert_eq!((send(&sk, 1352), send(&sk, 1353)), (Ok(1352), Ok(1353)));
    assert_eq!(lengths(), [1400, 1400, 57]);
    too_big(&sent[0], 1450);
    too_big(&sent[0], 1279);
    too_big(&sent[0], 0);
    send(&sk, 1353).unwrap();
    assert_eq!(lengths(), [1400, 57]);
    // DO, and RFC 3542's IPV6_DONTFRAG, refuse it. A socket that hears of
    // errors is told how much there is room for.
    for (name, value) in [(IPV6_MTU_DISCOVER, 2), (IPV6_DONTFRAG, 1)] {
        set(&sk, name, value).unwrap();
        set(&sk, IPV6_RECVERR, 1).unwrap();
        assert_eq!((send(&sk, 1353), send(&sk, 1352)), (Err(EMSGSIZE), Ok(1352)));
        let (_, msg) = recv(&sk, 100, MSG_ERRQUEUE);
        let error = control(&msg).into_iter().find(|(_, kind, _)| *kind == IPV6_RECVERR).unwrap().2;
        assert_eq!((error[0], &error[4..8], &error[8..12]), (90, &[1, 0, 0, 0][..], &1400u32.to_ne_bytes()[..]));
        set(&sk, IPV6_MTU_DISCOVER, 1).unwrap();
        set(&sk, IPV6_DONTFRAG, 0).unwrap();
    }
    // PROBE looks at the link's MTU only.
    set(&sk, IPV6_MTU_DISCOVER, 3).unwrap();
    lengths();
    assert_eq!((send(&sk, 1452), send(&sk, 1453), lengths()), (Ok(1452), Err(EMSGSIZE), vec![1500]));
    set(&sk, IPV6_MTU_DISCOVER, 1).unwrap();
    // IPV6_MTU is the most, and not what it reads as.
    set(&sk, IPV6_MTU, 1280).unwrap();
    send(&sk, 1300).unwrap();
    assert_eq!(lengths(), [1280, 124]);
    assert_eq!(get(&sk, IPV6_MTU), Err(ENOTCONN));
    sk.ops().connect(&sk, &at(PEER, 700, ETH), true).unwrap();
    assert_eq!(get(&sk, IPV6_MTU), Ok(1400));
    set(&sk, IPV6_MTU, 0).unwrap();
    forget_paths();
    assert_eq!(get(&sk, IPV6_MTU), Ok(1500));
}

/// RFC 3542 section 11.3: what did not fit where comes as a message without
/// data.
#[test]
fn a_socket_is_told_of_the_path_mtu_it_ran_into() {
    let _serial = serial();
    fresh();
    known_peer();
    let (sk, _) = bound(OWN, ETH);
    let info = |port: u16, mtu: u32| {
        let head = [&10u16.to_ne_bytes()[..], &port.to_be_bytes(), &[0; 4], &PEER, &ETH.to_ne_bytes()];
        [&head.concat()[..], &mtu.to_ne_bytes()].concat()
    };
    for on in [0, 1] {
        set(&sk, IPV6_RECVPATHMTU, on).unwrap();
        frames();
        send(&sk, 1452).unwrap();
        too_big(&frames()[0].1, 1400);
        let (n, msg) = recv(&sk, 100, 0);
        if on == 0 {
            assert_eq!(n, Err(EAGAIN));
            continue;
        }
        assert_eq!((n, control(&msg)), (Ok(0), vec![(41, IPV6_PATHMTU, info(700, 1400))]));
        assert_eq!(recv(&sk, 100, 0).0, Err(EAGAIN), "once");
    }
    let mut out = OptBuf::new();
    assert_eq!(opts::getsockopt(&sk, 41, IPV6_PATHMTU, &mut out), Err(ENOTCONN));
    sk.ops().connect(&sk, &at(PEER, 700, ETH), true).unwrap();
    opts::getsockopt(&sk, 41, IPV6_PATHMTU, &mut out).unwrap();
    assert_eq!(out.bytes[..out.len], info(700, 1400)[..]);
    forget_paths();
}

/// Nothing caps the sockets that ask, so interrupts are not masked for as long
/// as telling all of them takes.
#[test]
fn many_sockets_are_told_a_few_at_a_time() {
    let _serial = serial();
    fresh();
    known_peer();
    let sockets: Vec<_> = (0..20_000).map(|_| crate::socket::icmp6::open_raw(253).unwrap()).collect();
    sockets.iter().for_each(|sk| set(sk, IPV6_RECVPATHMTU, 1).unwrap());
    let masked = crate::masked::longest(|| crate::socket::paths6::tell((PEER.into(), 0), 1400));
    for sk in [&sockets[0], &sockets[10_000], &sockets[19_999]] {
        assert_eq!(control(&recv(sk, 100, 0).1).len(), 1);
    }
    assert!(masked < std::time::Duration::from_micros(100), "masked for {masked:?}");
}

/// A socket that reads its notice and asks anew, while the others are still
/// told, is not told again.
#[test]
fn a_socket_that_asks_anew_is_told_once() {
    let _serial = serial();
    fresh();
    known_peer();
    let sockets: Vec<_> = (0..100).map(|_| crate::socket::icmp6::open_raw(253).unwrap()).collect();
    sockets.iter().for_each(|sk| set(sk, IPV6_RECVPATHMTU, 1).unwrap());
    let first = sockets[0].clone();
    let mut told = false;
    let pause = move || {
        if !told && recv(&first, 100, 0).0.is_ok() {
            told = true;
            set(&first, IPV6_RECVPATHMTU, 0).unwrap();
            set(&first, IPV6_RECVPATHMTU, 1).unwrap();
        }
    };
    crate::masked::with_pauses(pause, || crate::socket::paths6::tell((PEER.into(), 0), 1400));
    assert_eq!(recv(&sockets[0], 100, 0).0, Err(EAGAIN), "told twice, or never");
    assert_eq!(control(&recv(&sockets[99], 100, 0).1).len(), 1);
    crate::socket::paths6::tell((PEER.into(), 0), 1300);
    assert_eq!(control(&recv(&sockets[0], 100, 0).1).len(), 1, "it follows again");
}

/// Each socket that asked is told of each path, whichever sent the packet, in
/// turn with the datagrams (RFC 3542 section 11.3).
#[test]
fn every_socket_that_asked_is_told_of_every_path() {
    let _serial = serial();
    fresh();
    known_peer();
    let ((sender, port), (other, _), (connected, _)) = (bound(OWN, ETH), bound(OWN, ETH), bound(OWN, ETH));
    connected.ops().connect(&connected, &at(PEER, 9, ETH), true).unwrap();
    let raw = crate::socket::icmp6::open_raw(253).unwrap();
    let all = [&sender, &other, &connected, &raw];
    all.iter().for_each(|sk| set(sk, IPV6_RECVPATHMTU, 1).unwrap());
    let report = |dst: Addr, mtu: u32| {
        let datagram = try_build_udp6_packet(&OWN, &dst, port, 700, &[0; 1400]).unwrap();
        too_big(&ipv6::build(&OWN, &dst, ipv6::UDP, 64, &datagram).unwrap(), mtu);
    };
    // The address and the MTU of the next notice, or the next datagram's bytes.
    let next = |sk: &Arc<Socket>, flags: u32| {
        let (n, msg) = recv(sk, 100, flags);
        n.map(|_| match &control(&msg)[..] {
            [(41, IPV6_PATHMTU, info)] => (info[8..24].to_vec(), u32::from_ne_bytes(info[28..].try_into().unwrap())),
            _ => (msg.data, 0),
        })
    };
    arrive(PEER, OWN, ipv6::UDP, 64, &datagram(OWN, port, b"first"));
    report(PEER, 1400);
    report(GLOBAL, 1300);
    let told = [Ok((PEER.to_vec(), 1400)), Ok((GLOBAL.to_vec(), 1300)), Err(EAGAIN)];
    assert_eq!(next(&sender, 0), Ok((b"first".to_vec(), 0)));
    assert_eq!(next(&sender, 2), told[0], "only looked at");
    for sk in [&sender, &other, &raw] {
        assert_eq!([next(sk, 0), next(sk, 0), next(sk, 0)], told);
        assert_eq!(sk.ops().poll(sk) & 1, 0);
    }
    assert_eq!([next(&connected, 0), next(&connected, 0)], [told[0].clone(), Err(EAGAIN)], "its peer's alone");
    // Turning it off forgets them.
    report(PEER, 1290);
    set(&other, IPV6_RECVPATHMTU, 0).unwrap();
    set(&other, IPV6_RECVPATHMTU, 1).unwrap();
    assert_eq!((next(&other, 0), next(&raw, 0)), (Err(EAGAIN), Ok((PEER.to_vec(), 1290))));
    forget_paths();
}

#[test]
fn the_options_about_fragments_keep_linuxs_ranges() {
    let _serial = serial();
    let sk = udp6();
    assert_eq!((get(&sk, IPV6_MTU_DISCOVER), get(&sk, IPV6_DONTFRAG), get(&sk, IPV6_MTU)), (Ok(1), Ok(0), Err(ENOTCONN)));
    for (value, result) in [(-1, Err(EINVAL)), (0, Ok(())), (3, Ok(())), (6, Err(EINVAL))] {
        assert_eq!(set(&sk, IPV6_MTU_DISCOVER, value), result);
    }
    assert_eq!(opts::setsockopt(&sk, 41, IPV6_MTU_DISCOVER, &[1]), Err(EINVAL), "an int, not a byte");
    for (value, result) in [(-1, Err(EINVAL)), (1, Err(EINVAL)), (1279, Err(EINVAL)), (1280, Ok(())), (70_000, Ok(())), (0, Ok(()))] {
        assert_eq!(set(&sk, IPV6_MTU, value), result);
    }
    set(&sk, IPV6_DONTFRAG, -1).unwrap();
    assert_eq!(get(&sk, IPV6_DONTFRAG), Ok(1));
}

#[test]
fn the_longest_datagram_crosses_this_host() {
    let _serial = serial();
    fresh();
    let (server, port) = bound(LOOPBACK, 0);
    let client = udp6();
    let to = Some(at(LOOPBACK, port, 0));
    let send = |len: usize| send_with(&client, &bytes(len), to.clone(), Control6::default());
    for len in [65_488, 65_489, 65_527] {
        assert_eq!(send(len), Ok(len));
        assert!(got(&server) == Ok(bytes(len)), "{len}");
    }
    // No packet holds the next one, and the queue tells how much there is
    // room for, as tracepath's first probe asks.
    set(&client, IPV6_RECVERR, 1).unwrap();
    assert_eq!(send(65_528), Err(EMSGSIZE));
    let (_, msg) = recv(&client, 100, MSG_ERRQUEUE);
    let error = control(&msg).into_iter().find(|(_, kind, _)| *kind == IPV6_RECVERR).unwrap().2;
    assert_eq!((error[0], &error[8..12]), (90, &65_536u32.to_ne_bytes()[..]));
    set(&client, IPV6_RECVERR, 0).unwrap();
    set(&client, IPV6_MTU_DISCOVER, 2).unwrap();
    assert_eq!((send(65_488), send(65_489)), (Ok(65_488), Err(EMSGSIZE)));
}

#[test]
fn a_report_on_a_fragment_or_a_tcp_segment_finds_its_owner() {
    use crate::net::tcp::CONNECTION;
    let _serial = serial();
    fresh();
    known_peer();
    let (sk, _) = bound(OWN, ETH);
    set(&sk, IPV6_RECVERR, 1).unwrap();
    frames();
    send(&sk, 3000).unwrap();
    let sent = frames();
    // The first fragment names the socket, and a later one only the path.
    let mut unreachable = vec![1, 4, 0, 0, 0, 0, 0, 0];
    unreachable.extend_from_slice(&sent[0].1[..1232]);
    arrive_icmp(PEER, OWN, 64, unreachable.clone());
    let (n, msg) = recv(&sk, 70_000, MSG_ERRQUEUE);
    assert_eq!((n, &msg.data[..]), (Ok(1176), &bytes(3000)[..1176]));
    unreachable.splice(8.., sent[1].1[..1232].iter().copied());
    arrive_icmp(PEER, OWN, 64, unreachable);
    assert_eq!(recv(&sk, 100, MSG_ERRQUEUE).0, Err(EAGAIN));
    too_big(&sent[1].1, 1300);
    assert_eq!(inet6::path_mtu(None, &PEER, None, inet6::Fit::CUT), 1300);

    // TCP's connection takes the report, or it says nothing of the path.
    let far = |last: u8| -> Addr { core::array::from_fn(|at| if at == 15 { last } else { PEER[at] }) };
    let segment = |dst: Addr| {
        let mut segment = vec![0; 1460];
        segment[..8].copy_from_slice(&[0x30, 0x39, 0x01, 0xbb, 0, 0, 0, 100]);
        ipv6::build(&OWN, &dst, ipv6::TCP, 64, &segment).unwrap()
    };
    for (last, connection, mtu, path) in [
        (0x30, None, 1400, 1500),
        (0x31, Some((1440, 100, 1440)), 1400, 1400),
        (0x32, Some((1440, 5000, 1440)), 1400, 1500),
        (0x33, Some((1440, 100, 1440)), 1279, 1500),
        (0x34, Some((1440, 100, 1440)), 1500, 1500),
    ] {
        *CONNECTION.lock().unwrap() = connection;
        too_big(&segment(far(last)), mtu);
        assert_eq!(inet6::path_mtu(None, &far(last), None, inet6::Fit::CUT), path, "{last:x}");
    }
    *CONNECTION.lock().unwrap() = None;
    forget_paths();
}

#[test]
fn a_refused_allocation_loses_a_fragment_and_not_the_host() {
    let _serial = serial();
    fresh();
    known_peer();
    let (sk, port) = bound(OWN, ETH);
    let data = bytes(3000);
    for nth in 0.. {
        let to = Some(at(PEER, 700, ETH));
        let (sent, failed) = fail_alloc::fail_nth(nth, || send_with(&sk, &data, to, Control6::default()));
        if !failed {
            assert_eq!(sent, Ok(3000));
            break;
        }
        assert_eq!(sent, Err(ENOBUFS));
    }
    let packets = cut(&try_build_udp6_packet(&PEER, &OWN, 700, port, &bytes(3000)).unwrap(), 1500, 5);
    for nth in 0.. {
        let ((), failed) = fail_alloc::fail_nth(nth, || {
            packets.iter().for_each(|packet| inet6::receive(Link::FIRST, &MAC, packet));
        });
        let data = got(&sk);
        if !failed {
            assert!(data == Ok(bytes(3000)));
            break;
        }
        // What is left of the last try is out of the way of the next.
        after(60_000);
        packets.iter().for_each(|_| after(101));
    }
}

#[test]
fn a_datagram_that_waited_is_cut_for_the_link_that_is_left() {
    let _serial = serial();
    fresh();
    let (sk, _) = bound(OWN, ETH);
    send(&sk, 4000).unwrap();
    MTU.store(1280, Ordering::Relaxed);
    frames();
    resolve_peer();
    let sent = lengths();
    MTU.store(1500, Ordering::Relaxed);
    assert!(sent.is_empty(), "it was cut for 1500 bytes");
}
