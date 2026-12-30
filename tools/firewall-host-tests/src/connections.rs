//! The table of connections. What Linux says of the same packets is in
//! tools/firewall-suite.

use crate::support::*;
use crate::track::{Seen, Table, ESTABLISHED, INVALID, MOST, NEW, RELATED, UNTRACKED};

const FIN: u8 = 1;
const SYN: u8 = 2;
const RST: u8 = 4;
const ACK: u8 = 16;

struct Wire {
    table: Table,
    now: u64,
}

impl Wire {
    fn new() -> Self {
        Self { table: Table::new(*b"0123456789abcdef").unwrap(), now: 1000 }
    }

    /// What a packet is, and let it pass.
    fn pass(&self, bytes: &[u8]) -> u32 {
        let (Seen { state, .. }, birth) = self.table.look(&packet(bytes, ETH0), self.now);
        assert!(birth.is_none_or(|birth| self.table.add(birth, self.now)));
        state
    }

    fn there(&self, port: u16, flags: u8, sequence: u32, ack: u32, data: usize) -> u32 {
        self.pass(&ip("10.0.0.2", "10.0.0.1", TCP, &tcp(port, 80, flags, sequence, ack, data)))
    }

    fn back(&self, port: u16, flags: u8, sequence: u32, ack: u32, data: usize) -> u32 {
        self.pass(&ip("10.0.0.1", "10.0.0.2", TCP, &tcp(80, port, flags, sequence, ack, data)))
    }

    fn open(&self, port: u16) {
        assert_eq!(self.there(port, SYN, 100, 0, 0), NEW);
        assert_eq!(self.back(port, SYN | ACK, 500, 101, 0), ESTABLISHED);
        assert_eq!(self.there(port, ACK, 101, 501, 0), ESTABLISHED);
    }
}

#[test]
fn a_connection_opens_talks_and_ends() {
    let wire = Wire::new();
    wire.open(3000);
    assert_eq!(wire.there(3000, ACK, 101, 501, 10), ESTABLISHED);
    assert_eq!(wire.back(3000, ACK, 501, 111, 0), ESTABLISHED);
    // What is far from what the other end expects is nobody's.
    assert_eq!(wire.back(3000, RST, 900_000, 0, 0), INVALID);
    assert_eq!(wire.there(3000, ACK, 9_000_000, 501, 5), INVALID);
    assert_eq!(wire.there(3000, FIN | ACK, 111, 501, 0), ESTABLISHED);
    assert_eq!(wire.back(3000, ACK, 501, 112, 0), ESTABLISHED);
    assert_eq!(wire.back(3000, FIN | ACK, 501, 112, 0), ESTABLISHED);
    assert_eq!(wire.there(3000, ACK, 112, 502, 0), ESTABLISHED);
    // The same ports begin another one.
    assert_eq!(wire.there(3000, SYN, 70_000, 0, 0), NEW);
    assert_eq!(wire.table.count(wire.now), 1);
}

#[test]
fn a_packet_alone_begins_a_connection_or_none() {
    let wire = Wire::new();
    for (flags, state) in [(SYN | ACK, INVALID), (ACK, NEW), (RST, INVALID), (FIN, INVALID), (0, INVALID), (SYN | FIN, INVALID)] {
        assert_eq!(wire.there(3000 + u16::from(flags), flags, 1, 1, 0), state, "{flags}");
    }
}

#[test]
fn errors_and_answers_belong_to_their_question() {
    let wire = Wire::new();
    let ask = ip("10.0.0.2", "10.0.0.1", UDP, &udp(5000, 53, 5));
    let error = |quoted: &[u8]| ip("10.0.0.9", "10.0.0.2", 1, &[&[3, 1, 0, 0, 0, 0, 0, 0], quoted].concat());
    assert_eq!(wire.pass(&error(&ask)), INVALID);
    assert_eq!(wire.pass(&ask), NEW);
    assert_eq!(wire.pass(&error(&ask)), RELATED);
    assert_eq!(wire.pass(&error(&ask[..24])), INVALID);
    assert_eq!(wire.pass(&ip("10.0.0.1", "10.0.0.2", UDP, &udp(53, 5000, 5))), ESTABLISHED);
    assert_eq!(wire.pass(&ip("10.0.0.1", "10.0.0.2", UDP, &udp(54, 5000, 5))), NEW);
    let echo = |from, to, kind| ip(from, to, 58, &[kind, 0, 0, 0, 0, 7, 0, 1]);
    assert_eq!(wire.pass(&echo("fd00::1", "fd00::2", 129)), INVALID);
    assert_eq!(wire.pass(&echo("fd00::1", "fd00::2", 128)), NEW);
    assert_eq!(wire.pass(&echo("fd00::2", "fd00::1", 129)), ESTABLISHED);
    assert_eq!(wire.pass(&echo("fd00::2", "fd00::1", 135)), UNTRACKED);
}

#[test]
fn a_connection_is_forgotten_when_its_time_is_over() {
    let mut wire = Wire::new();
    wire.open(3000);
    assert_eq!(wire.there(3001, SYN, 1, 0, 0), NEW);
    wire.now += 121_000;
    assert_eq!(wire.table.count(wire.now), 1);
    // An answer to a SYN that is forgotten.
    assert_eq!(wire.back(3001, SYN | ACK, 1, 2, 0), INVALID);
    wire.now += 431_000_000;
    assert_eq!(wire.back(3000, ACK, 501, 101, 5), ESTABLISHED);
}

#[test]
fn a_flood_of_syn_pushes_out_no_open_connection() {
    let mut wire = Wire::new();
    let open = 1000;
    (0..open).for_each(|port| wire.open(port));
    for round in 0..8 * MOST as u32 {
        let from = std::net::Ipv4Addr::from(0x0b00_0000 + round).to_string();
        assert_eq!(wire.pass(&ip(&from, "10.0.0.1", TCP, &tcp(9, 80, SYN, 7, 0, 0))), NEW);
        wire.now += u64::from(round % 16 == 0);
    }
    assert_eq!(wire.table.count(wire.now), MOST);
    for port in 0..open {
        assert_eq!(wire.there(port, ACK, 101, 501, 0), ESTABLISHED);
    }
    // The newest of the flood is there, for an answer to it.
    let last = std::net::Ipv4Addr::from(0x0b00_0000 + 8 * MOST as u32 - 1).to_string();
    assert_eq!(wire.pass(&ip("10.0.0.1", &last, TCP, &tcp(80, 9, SYN | ACK, 1, 8, 0))), ESTABLISHED);
}

#[test]
fn a_table_of_open_connections_takes_no_other() {
    let wire = Wire::new();
    let mut open = 0;
    'fill: for host in 0..1000 {
        for port in 0..64 {
            let (there, back) = (format!("10.1.{}.{}", host / 256, host % 256), "10.0.0.1");
            let first = ip(&there, back, TCP, &tcp(port, 80, SYN, 100, 0, 0));
            let (_, birth) = wire.table.look(&packet(&first, ETH0), wire.now);
            if !birth.is_none_or(|birth| wire.table.add(birth, wire.now)) {
                break 'fill;
            }
            wire.pass(&ip(back, &there, TCP, &tcp(80, port, SYN | ACK, 500, 101, 0)));
            wire.pass(&ip(&there, back, TCP, &tcp(port, 80, ACK, 101, 501, 0)));
            open += 1;
        }
    }
    // One of its parts is full first.
    assert!((MOST / 2..MOST).contains(&open), "{open}");
    assert_eq!(wire.table.count(wire.now), open);
}

#[test]
fn damaged_packets_find_a_place_or_none() {
    let wire = Wire::new();
    let mut random = crate::damage::Random::new(5);
    let good = [
        ip("10.0.0.2", "10.0.0.1", TCP, &tcp(1, 80, SYN, 1, 0, 20)),
        ip("fd00::1", "fd00::2", 0, &[&[6u8, 0, 0, 0, 0, 0, 0, 0][..], &tcp(1, 80, ACK, 1, 0, 0)].concat()),
        ip("10.0.0.1", "10.0.0.2", 1, &[&[3, 1, 0, 0, 0, 0, 0, 0][..], &ip("10.0.0.2", "10.0.0.1", UDP, &udp(5, 5, 5))].concat()),
    ];
    for _ in 0..100_000 {
        let mut bytes = good[random.below(3)].clone();
        for _ in 0..random.below(5) {
            let at = 1 + random.below(bytes.len() - 1);
            bytes[at] = random.next() as u8;
        }
        bytes.truncate(1 + random.below(2 * bytes.len()));
        // In two pieces, as from a network card.
        let whole = packet(&bytes, ETH0);
        let (head, body) = bytes.split_at(random.below(bytes.len()));
        let split = crate::run::Packet { head, body, ..whole };
        let (seen, birth) = wire.table.look(&split, wire.now);
        assert!(birth.is_none() || seen.state == NEW);
        birth.map(|birth| wire.table.add(birth, wire.now));
        let log = crate::expr::Log { prefix: Vec::new(), level: 4, flags: 7 };
        assert!(crate::log::Line { log: &log, packet: &split }.to_string().starts_with("IN=eth0 "));
    }
}
