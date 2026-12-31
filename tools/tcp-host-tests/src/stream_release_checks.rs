//! An accepted connection's stream buffers once nobody can use them (DEV-144(2)(b), A4).
//!
//! gui-apps' after-reading found six accepted connections still holding their
//! stream buffers (2048 and 1024 bytes each, reserved at accept): the Gus Kit
//! host closed first, so its accepted connections waited out TIME_WAIT (60 s)
//! past the suite's end. The row has to stay for TIME_WAIT (RFC 9293 3.6.1);
//! the buffers do not. Once the owner has closed and the peer has acknowledged
//! its FIN, every byte sent is acknowledged and nobody is left to read.
//!
//! Each check accepts a connection from the scripted peer, as accept(2) does
//! (`tcp_accept_socket`, which reserves the stream), and walks it to TIME_WAIT
//! by one order of closes.

use crate::harness::{self, PEER_IP, PEER_PORT};
use crate::net::tcp::lookup_probe::{stream_capacity, Fixture};
use crate::net::tcp::*;
use crate::net::LOCAL_IP;
use crate::process::process::ProcessId;

const ACK: u8 = 0x10;
const FIN: u8 = 0x01;
const PSH: u8 = 0x08;
const SYN: u8 = 0x02;

/// An accepted connection and the scripted peer's sequence state.
struct Accepted {
    id: ConnectionId,
    /// The peer's next sequence number.
    peer: u32,
    /// Our next sequence number, which the peer acknowledges.
    ours: u32,
}

impl Accepted {
    fn new(port: u16) -> Self {
        let listener =
            tcp_listen(LOCAL_IP, port, 4, ProcessId(1), false, 64, DEFAULT_RCVBUF, 0, None).unwrap();
        segment(port, 19, 0, SYN, &[]);
        let reply = harness::take_sent(port);
        assert_eq!(reply.len(), 1, "the SYN+ACK: {reply:?}");
        let ours = reply[0].seq.wrapping_add(1);
        segment(port, 20, ours, ACK, &[]);
        let id = tcp_accept_socket(listener)
            .expect("the handshake left a child to accept")
            .expect("accept reserved the stream");
        let (tx, rx) = stream_capacity(&id).unwrap();
        assert!(tx >= 64 && rx >= 128, "accept reserved ({tx}, {rx}) stream entries");
        Self { id, peer: 20, ours }
    }

    fn port(&self) -> u16 {
        self.id.local_port
    }

    /// The peer acknowledges our FIN.
    fn ack_fin(&self) {
        segment(self.port(), self.peer, self.ours.wrapping_add(1), ACK, &[]);
    }

    /// The peer sends `payload` and its FIN, acknowledging up to `ack`.
    fn fin(&mut self, ack: u32, payload: &[u8]) {
        segment(self.port(), self.peer, ack, FIN | ACK | PSH, payload);
        self.peer = self.peer.wrapping_add(payload.len() as u32 + 1);
    }

    fn state(&self) -> Option<TcpState> {
        tcp_get_state(&self.id)
    }

    fn capacity(&self) -> (usize, usize) {
        stream_capacity(&self.id).expect("the connection is in the table")
    }
}

/// One segment from the scripted peer to `port`, as the receive path hands it
/// to TCP, then the deferred output that pass would send.
fn segment(port: u16, seq: u32, ack: u32, flags: u8, payload: &[u8]) {
    let mut wire = Vec::new();
    wire.extend_from_slice(&PEER_PORT.to_be_bytes());
    wire.extend_from_slice(&port.to_be_bytes());
    wire.extend_from_slice(&seq.to_be_bytes());
    wire.extend_from_slice(&ack.to_be_bytes());
    wire.push(5 << 4);
    wire.push(flags);
    wire.extend_from_slice(&u16::MAX.to_be_bytes());
    wire.extend_from_slice(&[0, 0, 0, 0]);
    wire.extend_from_slice(payload);
    let checksum = tcp_checksum(PEER_IP, LOCAL_IP, &wire);
    wire[16..18].copy_from_slice(&checksum.to_be_bytes());
    let ip = crate::net::ipv4::Ipv4Packet {
        src_ip: PEER_IP,
        dst_ip: LOCAL_IP,
        link: crate::net::interface::Link::Ethernet(0),
        payload: &wire,
        ttl: 64,
        tos: 0,
    };
    handle_tcp(&ip, wire.as_slice());
    drain_deferred_tx();
}

#[test]
fn an_orphan_gives_back_its_stream_once_its_fin_is_acknowledged() {
    let _clock = harness::lock(1000);
    let _fixture = Fixture::new();
    let mut c = Accepted::new(15040);
    // The owner closes first, as the Gus Kit host did.
    tcp_close_connection(&c.id, false, false).unwrap();
    assert_eq!(c.state(), Some(TcpState::FinWait1));
    c.ack_fin();
    assert_eq!(c.state(), Some(TcpState::FinWait2));
    assert_eq!(c.capacity(), (0, 0), "an orphan in FIN_WAIT2 kept its stream");
    let ack = c.ours.wrapping_add(1);
    c.fin(ack, &[]);
    assert_eq!(c.state(), Some(TcpState::TimeWait));
    assert_eq!(c.capacity(), (0, 0), "an orphan in TIME_WAIT kept its stream");
    // The row itself stays for TIME_WAIT, then leaves.
    harness::advance(TIME_WAIT_MS);
    run_timers();
    assert_eq!(c.state(), None);
}

#[test]
fn an_owned_connection_keeps_its_stream_until_its_owner_closes() {
    let _clock = harness::lock(1000);
    let _fixture = Fixture::new();
    let mut c = Accepted::new(15041);
    let reserved = c.capacity();
    // shutdown(SHUT_WR): the FIN goes, the socket stays open.
    tcp_shutdown(&c.id, false, true);
    c.ack_fin();
    assert_eq!(c.state(), Some(TcpState::FinWait2));
    assert_eq!(c.capacity(), reserved, "an owned FIN_WAIT2 gave up its stream");
    let ack = c.ours.wrapping_add(1);
    c.fin(ack, b"hello");
    assert_eq!(c.state(), Some(TcpState::TimeWait));
    assert_ne!(c.capacity(), (0, 0), "an owned TIME_WAIT gave up unread data");
    let mut read = [0; 8];
    assert_eq!(tcp_recv(&c.id, &mut read), Ok(5));
    assert_eq!(&read[..5], b"hello");
    tcp_close_connection(&c.id, false, false).unwrap();
    assert_eq!(c.state(), Some(TcpState::TimeWait));
    assert_eq!(c.capacity(), (0, 0), "closing in TIME_WAIT kept the stream");
}

#[test]
fn a_simultaneous_close_gives_back_the_stream_in_time_wait() {
    let _clock = harness::lock(1000);
    let _fixture = Fixture::new();
    let mut c = Accepted::new(15042);
    tcp_close_connection(&c.id, false, false).unwrap();
    // The peer's FIN crosses ours: it does not acknowledge our FIN yet.
    let ack = c.ours;
    c.fin(ack, &[]);
    assert_eq!(c.state(), Some(TcpState::Closing));
    c.ack_fin();
    assert_eq!(c.state(), Some(TcpState::TimeWait));
    assert_eq!(c.capacity(), (0, 0), "an orphan reaching TIME_WAIT from CLOSING kept its stream");
}
