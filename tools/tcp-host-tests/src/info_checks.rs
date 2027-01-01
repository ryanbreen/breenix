//! TCP_INFO and TCP_MAXSEG (tcp(7)): the figures of a connection that loses a segment.
use crate::harness::{self, Flow, SMSS};
use crate::net::tcp::{self, info};

fn n(info: &info::Info, at: usize) -> u32 {
    u32::from_ne_bytes(info[at..at + 4].try_into().unwrap())
}

fn long(info: &info::Info, at: usize) -> u64 {
    u64::from_ne_bytes(info[at..at + 8].try_into().unwrap())
}

#[test]
fn a_connection_tells_what_it_sent_twice_and_how_long_a_round_trip_takes() {
    let _serial = harness::lock(9_000_000);
    let (flow, _) = Flow::connect_over(47001, 40, true);
    let told = info::of_connection(&flow.id).unwrap();
    assert_eq!((told[0], told[5]), (1, 6), "established, with SACK and scaling");
    assert_eq!((n(&told, 68), n(&told, 148)), (40_000, 40_000), "the handshake's round trip");
    assert_eq!((n(&told, 136), n(&told, 140), long(&told, 120)), (2, 1, 1), "a SYN, its answer, and an ACK");

    flow.write(5 * SMSS as usize);
    let told = info::of_connection(&flow.id).unwrap();
    assert_eq!((n(&told, 24), n(&told, 156), long(&told, 200)), (5, 5, 5 * u64::from(SMSS)));
    harness::advance(40);
    // The first is lost, and the peer says that it has the other four.
    flow.ack_sacked(flow.at(0), &[(flow.at(1), flow.at(5))]);
    let told = info::of_connection(&flow.id).unwrap();
    assert_eq!((told[1], n(&told, 28)), (3, 4), "in recovery, with four held");
    assert_eq!((n(&told, 100), long(&told, 208), n(&told, 156)), (1, SMSS.into(), 6), "one went again");
    harness::advance(40);
    flow.ack(flow.at(5));
    let told = info::of_connection(&flow.id).unwrap();
    assert_eq!((told[1], n(&told, 24), n(&told, 28)), (0, 0, 0));
    assert_eq!(long(&told, 120), 1 + 5 * u64::from(SMSS));
    assert_eq!(n(&told, 80), tcp::tcp_sender_info(&flow.id).unwrap().cwnd / SMSS);
}
