//! Translated packets and connections: what `nat.rs` makes of a packet, against
//! checksums taken anew, and what the table answers for connections that share an
//! address.

use std::net::IpAddr;
use std::sync::atomic::{AtomicU32, Ordering};

use crate::damage::Random;
use crate::nat::{rewrite, End, Side, Turn};
use crate::run::Packet;
use crate::support::*;
use crate::track::{Birth, Ports, Table, ESTABLISHED, INVALID, NEW, RELATED};

const ICMP: u8 = 1;
const ICMP6: u8 = 58;
const SYN: u8 = 2;
const RST: u8 = 4;
const ACK: u8 = 16;

fn end(addr: &str, port: u16) -> End {
    let mut bytes = [0; 16];
    match addr.parse().unwrap() {
        IpAddr::V4(addr) => bytes[..4].copy_from_slice(&addr.octets()),
        IpAddr::V6(addr) => bytes = addr.octets(),
    }
    (bytes, port)
}

/// The checksum of `parts` without the field at `field` of the last.
fn sum(parts: &[&[u8]], field: usize) -> u16 {
    let mut parts: Vec<Vec<u8>> = parts.iter().map(|part| part.to_vec()).collect();
    parts.last_mut().unwrap()[field..field + 2].fill(0);
    let words = parts.iter().flat_map(|part| part.chunks(2));
    let mut sum: u64 = words.map(|pair| u64::from(pair[0]) << 8 | u64::from(*pair.get(1).unwrap_or(&0))).sum();
    while sum >> 16 != 0 {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    !(sum as u16)
}

/// Where a packet has checksums, and what they are to be: its own, and behind them
/// those of a packet that it quotes.
fn sums(packet: &[u8]) -> Vec<(usize, u16)> {
    let v6 = packet[0] >> 4 == 6;
    let (at, protocol, addrs) = if v6 { (40, packet[6], &packet[8..40]) } else { (20, packet[9], &packet[12..20]) };
    let mut list = if v6 { Vec::new() } else { vec![(10, sum(&[&packet[..20]], 10))] };
    let length = |at: usize| usize::from(u16::from_be_bytes([packet[at], packet[at + 1]]));
    let len = if v6 { length(4) } else { length(2) - 20 };
    let data = &packet[at..];
    let field = match protocol {
        TCP => 16,
        UDP => 6,
        ICMP | ICMP6 => 2,
        _ => return list,
    };
    // A quoted packet can be cut short.
    if data.len() < len {
        return list;
    }
    let pseudo = [&(len as u32).to_be_bytes()[..], &[0, protocol]].concat();
    let right = if protocol == ICMP { sum(&[data], field) } else { sum(&[addrs, &pseudo, data], field) };
    list.push((at + field, if protocol == UDP && right == 0 { u16::MAX } else { right }));
    if protocol == ICMP && data[0] == 3 || protocol == ICMP6 && data[0] < 128 {
        list.extend(sums(&data[8..]).into_iter().map(|(place, right)| (at + 8 + place, right)));
    }
    list
}

/// Have the checksums be right, the inner ones first.
fn seal(mut packet: Vec<u8>) -> Vec<u8> {
    for index in (0..sums(&packet).len()).rev() {
        let (at, right) = sums(&packet)[index];
        packet[at..at + 2].copy_from_slice(&right.to_be_bytes());
    }
    packet
}

fn check(packet: &[u8]) {
    for (at, right) in sums(packet) {
        assert_eq!(u16::from_be_bytes([packet[at], packet[at + 1]]), right, "at {at} of {packet:02x?}");
    }
}

/// The ends that the network header and the ports say, those of the question for an
/// echo. `quoted` is where the packet starts.
fn ends(packet: &[u8]) -> (End, End) {
    let v6 = packet[0] >> 4 == 6;
    let (at, len, start, protocol) = if v6 { (8, 16, 40, packet[6]) } else { (12, 4, 20, packet[9]) };
    let addr = |at: usize| {
        let mut addr = [0; 16];
        addr[..len].copy_from_slice(&packet[at..at + len]);
        addr
    };
    let word = |at: usize| u16::from_be_bytes([packet[start + at], packet[start + at + 1]]);
    let ports = match protocol {
        TCP | UDP => (word(0), word(2)),
        ICMP | ICMP6 => (word(4), word(4)),
        _ => (0, 0),
    };
    ((addr(at), ports.0), (addr(at + len), ports.1))
}

/// A packet of any protocol from one end to the other, with some data.
fn made(random: &mut Random, v6: bool, from: &str, to: &str) -> Vec<u8> {
    let (size, data) = (random.below(60), random.next() as u16);
    let ports = (data, random.next() as u16);
    let mut body = match random.below(4) {
        0 => tcp(ports.0, ports.1, ACK, 5, 6, size),
        1 => udp(ports.0, ports.1, size),
        2 => [&[if v6 { 128 } else { 8 }, 0, 0, 0][..], &ports.0.to_be_bytes(), &[0, 1], &vec![7; size]].concat(),
        _ => vec![9; 8 + size],
    };
    let protocol = match body.len() - size {
        20 => TCP,
        _ if body[..2] == ports.0.to_be_bytes() => UDP,
        _ if body[0] == 9 => 47,
        _ => if v6 { ICMP6 } else { ICMP },
    };
    let header = if protocol == TCP { 20 } else { 8 };
    let filled = random.bytes(size);
    body[header..].copy_from_slice(&filled);
    seal(ip(from, to, protocol, &body))
}

#[test]
fn a_rewritten_packet_has_its_new_ends_and_right_checksums() {
    let mut random = Random::new(3);
    for round in 0..20_000 {
        let v6 = round % 2 == 1;
        let [here, far, new, router] = if v6 { ["fd00::2", "fd01::2", "2001:db8::77", "fd01::9"] } else { ["10.0.0.2", "10.1.0.2", "192.0.2.77", "10.1.0.9"] };
        let mut packet = made(&mut random, v6, here, far);
        let no_sum = packet[9] == UDP && !v6 && round % 3 == 0;
        if no_sum {
            packet[26..28].fill(0);
        }
        let (from, to) = ends(&packet);
        let ports = matches!(packet[if v6 { 6 } else { 9 }], TCP | UDP | ICMP | ICMP6);
        let end = end(new, if ports { random.next() as u16 } else { 0 });
        let echo = packet[if v6 { 6 } else { 9 }] == if v6 { ICMP6 } else { ICMP };
        // An echo's number is of who asks.
        for (side, turn) in [(Side::From, Turn { from: Some(end), ..Turn::default() }), (Side::To, Turn { to: Some(end), ..Turn::default() })] {
            let mut now = packet.clone();
            rewrite(&mut now, v6, side, &turn).unwrap();
            let expected = match side {
                Side::From => (end, if echo { (to.0, end.1) } else { to }),
                Side::To => (from, if echo { (end.0, to.1) } else { end }),
            };
            assert_eq!(ends(&now), expected);
            if no_sum {
                assert_eq!(now[26..28], [0, 0]);
            } else {
                check(&now);
            }
        }
        // An error about it, on its way back to where the packet is from in truth,
        // from the far end or from a router, with all of the packet or the least.
        let cut = if round % 3 == 0 { packet.len() } else { if v6 { 48 } else { 28 } };
        let teller = if round % 5 == 0 { router } else { far };
        let (protocol, kind) = if v6 { (ICMP6, 1) } else { (ICMP, 3) };
        let error = seal(ip(teller, here, protocol, &[&[kind, 1, 0, 0, 0, 0, 0, 0][..], &packet[..cut]].concat()));
        for side in [Side::From, Side::To] {
            let mut now = error.clone();
            let turn = Turn { from: Some(end), to: Some(end), about: true };
            rewrite(&mut now, v6, side, &turn).unwrap();
            let quoted = &now[if v6 { 48 } else { 28 }..];
            let (outer, inner) = (ends(&now), ends(quoted));
            match side {
                // Who gets it is the one that the quoted packet is from.
                Side::To => assert_eq!((outer.1.0, inner.0), (end.0, end)),
                Side::From => assert_eq!((outer.0.0, inner.1.0), (end.0, end.0)),
            }
            if !no_sum {
                check(&now);
            }
        }
    }
}

/// Damaged packets are rewritten or refused.
#[test]
fn damaged_packets_are_rewritten_or_refused() {
    let mut random = Random::new(4);
    for round in 0..100_000 {
        let v6 = round % 2 == 1;
        let [here, far] = if v6 { ["fd00::2", "fd01::2"] } else { ["10.0.0.2", "10.1.0.2"] };
        let mut packet = made(&mut random, v6, here, far);
        if round % 3 == 0 {
            let kind = if v6 { (ICMP6, 1) } else { (ICMP, 3) };
            packet = ip(far, here, kind.0, &[&[kind.1, 1, 0, 0, 0, 0, 0, 0][..], &packet].concat());
        }
        for _ in 0..random.below(4) {
            let at = 1 + random.below(packet.len() - 1);
            packet[at] = random.next() as u8;
        }
        packet.truncate(1 + random.below(packet.len()));
        let new = (random.bytes(16).try_into().unwrap(), random.next() as u16);
        let turn = Turn { from: Some(new), to: Some(new), about: round % 3 == 0 };
        let len = packet.len();
        let _ = rewrite(&mut packet, v6, if round % 4 < 2 { Side::From } else { Side::To }, &turn);
        assert_eq!(packet.len(), len);
    }
}

/// A host between two networks that translates: 10.0.0.0/24 behind 192.0.2.1.
struct Router {
    table: Table,
    now: u64,
    ports: Ports,
    random: std::sync::Mutex<Random>,
}

impl Router {
    fn new(range: Option<(u16, u16)>) -> Self {
        Self { table: Table::new(*b"0123456789abcdef").unwrap(), now: 1000, ports: Ports { range, random: false }, random: Random::new(5).into() }
    }

    /// Send a packet through it: its state, and what it is then. None when it is
    /// lost. What comes from 10.0.0.0/24 is disguised, and what is to port 8080 of
    /// 192.0.2.1 goes to port 80 of 10.0.0.2.
    fn pass(&self, bytes: &[u8]) -> (u32, Option<Vec<u8>>) {
        self.pass_as(bytes, |birth| birth.disguise(end("192.0.2.1", 0).0))
    }

    /// The same, with something else done to have it disguised.
    fn pass_as(&self, bytes: &[u8], disguise: impl Fn(&mut Birth)) -> (u32, Option<Vec<u8>>) {
        let through = Packet { output: ETH0, ..packet(bytes, ETH0) };
        let (mut seen, mut trip) = self.table.look(&through, self.now);
        let mut turn = trip.turn;
        if let Some(birth) = &mut trip.birth {
            if birth.way().to == end("192.0.2.1", 8080) {
                birth.redirect(end("10.0.0.2", 80));
            }
            birth.passes();
            if birth.way().from.0.starts_with(&[10, 0, 0]) || birth.way().from.0[0] == 0xfd {
                disguise(birth);
            }
            if !self.table.settle(birth, self.ports, &|| self.random.lock().unwrap().next(), self.now) {
                return (seen.state, None);
            }
            (seen, turn) = (birth.seen(), Some(birth.turn()));
        }
        let mut now = bytes.to_vec();
        for side in [Side::To, Side::From] {
            if let Some(turn) = &turn {
                rewrite(&mut now, bytes[0] >> 4 == 6, side, turn).unwrap();
            }
        }
        if trip.birth.is_some_and(|birth| !self.table.add(birth, self.now)) {
            return (seen.state, None);
        }
        check(&now);
        (seen.state, Some(now))
    }
}

fn sealed(from: &str, to: &str, protocol: u8, body: &[u8]) -> Vec<u8> {
    seal(ip(from, to, protocol, body))
}

/// The packet that answers one with these ends.
fn answer(packet: &[u8], data: usize) -> Vec<u8> {
    let (from, to) = ends(packet);
    let name = |end: End| std::net::Ipv4Addr::from(<[u8; 4]>::try_from(&end.0[..4]).unwrap()).to_string();
    sealed(&name(to), &name(from), UDP, &udp(to.1, from.1, data))
}

fn refused(router: &str, packet: &[u8]) -> Vec<u8> {
    let (from, _) = ends(packet);
    let to = std::net::Ipv4Addr::from(<[u8; 4]>::try_from(&from.0[..4]).unwrap()).to_string();
    sealed(router, &to, ICMP, &[&[3, 1, 0, 0, 0, 0, 0, 0][..], packet].concat())
}

#[test]
fn two_hosts_share_an_address_and_get_their_own_answers() {
    let router = Router::new(None);
    let asks = ["10.0.0.2", "10.0.0.3"].map(|from| sealed(from, "198.51.100.1", UDP, &udp(5000, 53, 5)));
    let out = asks.each_ref().map(|ask| router.pass(ask).1.unwrap());
    assert_eq!(ends(&out[0]).0, end("192.0.2.1", 5000));
    assert_eq!(ends(&out[1]).0.0, end("192.0.2.1", 0).0);
    assert_ne!(ends(&out[1]).0.1, 5000);
    for (ask, out) in asks.iter().zip(&out) {
        // The same way for each packet of it, also before an answer.
        assert_eq!(router.pass(ask), (NEW, Some(out.clone())));
        assert_eq!(router.pass(&answer(out, 9)), (ESTABLISHED, Some(answer(ask, 9))));
        // Of a router on the way, and of the server.
        assert_eq!(router.pass(&refused("198.51.100.9", out)), (RELATED, Some(refused("198.51.100.9", ask))));
        assert_eq!(router.pass(&refused("198.51.100.1", out)), (RELATED, Some(refused("198.51.100.1", ask))));
        assert_eq!(router.pass(ask), (ESTABLISHED, Some(out.clone())));
    }
    // One of a stranger's to the shared address finds nobody behind it.
    let mut stranger = answer(&out[0], 9);
    stranger[15] = 2;
    let stranger = seal(stranger);
    assert_eq!(router.pass(&stranger), (NEW, Some(stranger.clone())));
    assert_eq!(router.table.count(router.now), 3);
}

#[test]
fn a_range_of_ports_has_as_many_connections_to_one_server() {
    let router = Router::new(Some((4000, 4002)));
    let ask = |port: u16, server: &str| sealed("10.0.0.2", server, UDP, &udp(port, 53, 5));
    let mut ports: Vec<u16> = (0..3).map(|at| ends(&router.pass(&ask(6000 + at, "198.51.100.1")).1.unwrap()).0.1).collect();
    ports.sort();
    assert_eq!(ports, [4000, 4001, 4002]);
    assert_eq!(router.pass(&ask(6003, "198.51.100.1")), (NEW, None));
    // To another one they are free.
    assert!(router.pass(&ask(6003, "198.51.100.2")).1.is_some());
    // And here again once the others are forgotten.
    let later = Router { now: router.now + 31_000, ..router };
    assert!(later.pass(&ask(6003, "198.51.100.1")).1.is_some());
}

#[test]
fn a_connection_to_a_host_behind_it_lives_and_ends() {
    let router = Router::new(None);
    let there = |flags, sequence, ack| sealed("198.51.100.7", "192.0.2.1", TCP, &tcp(3000, 8080, flags, sequence, ack, 0));
    let inside = |flags, sequence, ack| sealed("198.51.100.7", "10.0.0.2", TCP, &tcp(3000, 80, flags, sequence, ack, 0));
    let back = |flags, sequence, ack| sealed("10.0.0.2", "198.51.100.7", TCP, &tcp(80, 3000, flags, sequence, ack, 0));
    let outside = |flags, sequence, ack| sealed("192.0.2.1", "198.51.100.7", TCP, &tcp(8080, 3000, flags, sequence, ack, 0));
    assert_eq!(router.pass(&there(SYN, 100, 0)), (NEW, Some(inside(SYN, 100, 0))));
    assert_eq!(router.pass(&back(SYN | ACK, 500, 101)), (ESTABLISHED, Some(outside(SYN | ACK, 500, 101))));
    assert_eq!(router.pass(&there(ACK, 101, 501)), (ESTABLISHED, Some(inside(ACK, 101, 501))));
    // What is none of it tells no address from inside either.
    assert_eq!(router.pass(&back(ACK, 90_000_000, 101)), (INVALID, Some(outside(ACK, 90_000_000, 101))));
    assert_eq!(router.pass(&there(RST, 101, 0)), (ESTABLISHED, Some(inside(RST, 101, 0))));
    assert_eq!(router.pass(&there(SYN, 70_000, 0)), (NEW, Some(inside(SYN, 70_000, 0))));
    assert_eq!(router.table.count(router.now), 1);
}

#[test]
fn forged_questions_through_it_leave_memory_and_time_bounded() {
    let router = Router::new(Some((1, 60_000)));
    // All to one server, so that they share its ports: each looks for a free one.
    let begin = std::time::Instant::now();
    for round in 0..200_000u32 {
        let from = std::net::Ipv4Addr::from(0x0a00_0000 + (round & 0xff)).to_string();
        router.pass(&sealed(&from, "198.51.100.1", UDP, &udp((round >> 8) as u16, 53, 0)));
    }
    assert!(router.table.count(router.now) <= crate::track::MOST);
    assert!(begin.elapsed().as_secs() < 30, "{:?}", begin.elapsed());
}

/// The table is full of open connections but for one place of each part. One that is
/// translated needs two, so it gets both of them in two parts, or none in one.
#[test]
fn a_translated_connection_gets_two_places_or_none() {
    let router = Router::new(None);
    let (host, peer) = ("192.0.2.1", |number: u32| std::net::Ipv4Addr::from(0xc633_6400 + number).to_string());
    // Out of this host itself, so that they count as open.
    let open = |number: u32| {
        let (peer, port) = (peer(number >> 14), (number & 0x3fff) as u16 + 1);
        let out = |flags, sequence, ack| ip(host, &peer, TCP, &tcp(port, 80, flags, sequence, ack, 0));
        let ask = out(SYN, 100, 0);
        let (_, trip) = router.table.look(&leaving(&ask, ETH0), router.now);
        if !trip.birth.is_some_and(|birth| router.table.add(birth, router.now)) {
            return false;
        }
        router.table.look(&packet(&ip(&peer, host, TCP, &tcp(80, port, SYN | ACK, 500, 101, 0)), ETH0), router.now);
        router.table.look(&leaving(&out(ACK, 101, 501), ETH0), router.now);
        true
    };
    let there: Vec<u32> = (0..60_000).filter(|number| open(*number)).collect();
    assert_eq!(router.table.count(router.now), crate::track::MOST);
    // Each reset makes one of the first of them the next to go, in any part.
    let reset = |number: u32| {
        let segment = ip(&peer(number >> 14), host, TCP, &tcp(80, (number & 0x3fff) as u16 + 1, RST, 501, 0, 0));
        assert_eq!(router.table.look(&packet(&segment, ETH0), router.now).0.state, ESTABLISHED);
    };
    // How many got in, how many of those had one way alone, and how many pushed out one
    // and did not get in.
    let (mut kept, mut broken, mut lost) = (0, 0, 0);
    for round in 0..64 {
        reset(there[usize::from(round)]);
        for port in 0..50 {
            let ask = sealed("10.0.0.2", "203.0.113.5", UDP, &udp(5000 + round * 50 + port, 53, 5));
            let before = router.table.count(router.now);
            if let Some(out) = router.pass(&ask).1 {
                kept += 1;
                broken += u32::from(router.pass(&answer(&out, 9)) != (ESTABLISHED, Some(answer(&ask, 9))));
            } else {
                lost += before - router.table.count(router.now);
            }
        }
    }
    assert!(kept > 0);
    assert_eq!((broken, lost), (0, 0));
    // No other open connection had to go for them.
    for number in &there[64..] {
        let segment = ip(host, &peer(number >> 14), TCP, &tcp((number & 0x3fff) as u16 + 1, 80, ACK, 101, 501, 0));
        assert_eq!(router.table.look(&leaving(&segment, ETH0), router.now).0.state, ESTABLISHED);
    }
}

/// The first packet of a connection comes twice at once. Whichever is let through has
/// an answer that finds back.
#[test]
fn two_first_packets_at_once_make_one_whole_connection() {
    let router = Router::new(None);
    let turn = AtomicU32::new(0);
    let meet = |at: u32| {
        turn.fetch_add(1, Ordering::SeqCst);
        while turn.load(Ordering::SeqCst) < 2 * at {
            std::hint::spin_loop();
        }
    };
    let broken = AtomicU32::new(0);
    let side = || {
        for round in 0..20_000 {
            let from = std::net::Ipv4Addr::from(0x0a00_0002 + (round >> 14)).to_string();
            let ask = sealed(&from, "198.51.100.1", UDP, &udp((round & 0x3fff) as u16 + 1024, 53, 5));
            meet(2 * round + 1);
            let out = router.pass(&ask).1;
            meet(2 * round + 2);
            if out.is_some_and(|out| router.pass(&answer(&out, 9)) != (ESTABLISHED, Some(answer(&ask, 9)))) {
                broken.fetch_add(1, Ordering::SeqCst);
            }
        }
    };
    std::thread::scope(|scope| {
        scope.spawn(side);
        side();
    });
    assert_eq!(broken.into_inner(), 0);
}

#[test]
fn a_masqueraded_connection_ends_with_its_address() {
    let router = Router::new(None);
    let from = |addr: &'static str| {
        let sweeps = router.table.sweeps();
        move |birth: &mut Birth| birth.masquerade(end(addr, 0).0, sweeps)
    };
    let ask = |port: u16| sealed("10.0.0.2", "198.51.100.1", UDP, &udp(port, 53, 5));
    let ask6 = sealed("fd00::2", "2001:db8::1", UDP, &udp(5000, 53, 5));
    let written = router.pass(&ask(5001));
    let first = router.pass_as(&ask(5000), from("192.0.2.1")).1.unwrap();
    let first6 = router.pass_as(&ask6, from("2001:db8::7"));
    // One of this host's own, whose address is that one already.
    let own = ip("192.0.2.1", "198.51.100.1", UDP, &udp(5002, 53, 5));
    let begins = || {
        let (_, trip) = router.table.look(&leaving(&own, ETH0), router.now);
        let Some(mut birth) = trip.birth else { return false };
        from("192.0.2.1")(&mut birth);
        assert!(router.table.settle(&mut birth, router.ports, &|| 0, router.now) && router.table.add(birth, router.now));
        true
    };
    assert!(begins() && !begins());
    // Another address is there too, and then it is alone.
    assert_eq!(router.pass_as(&ask(5000), from("192.0.2.7")), (NEW, Some(first.clone())));
    let late = from("192.0.2.1");
    router.table.sweep(|v6, addr| v6 || *addr == end("192.0.2.7", 0).0);
    assert_eq!(router.pass(&answer(&first, 9)), (NEW, Some(answer(&first, 9))));
    assert_eq!(ends(&router.pass_as(&ask(5000), from("192.0.2.7")).1.unwrap()).0, end("192.0.2.7", 5000));
    assert!(begins());
    assert_eq!(router.pass(&ask(5001)), written);
    assert_eq!(router.pass_as(&ask6, from("2001:db8::8")), first6);
    router.table.sweep(|v6, _| !v6);
    assert_eq!(ends(&router.pass_as(&ask6, from("2001:db8::8")).1.unwrap()).0, end("2001:db8::8", 5000));
    // One whose address was looked up before that, and which comes to the table after.
    assert_eq!(router.pass_as(&ask(5003), late).1, None);
    assert!(router.pass_as(&ask(5003), from("192.0.2.7")).1.is_some());
}
