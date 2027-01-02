//! Both ends of one loopback connection are this TCP, and each one's segments
//! go to the other. Whatever the two disagree about, they come to rest.

use crate::harness::{self, Sent, LOOPBACK_IP};
use crate::net::interface::Link;
use crate::net::tcp::{self, Arrived, ConnectionId, TcpFlags};
use crate::process::process::ProcessId;

/// More segments than any exchange here needs without the clock moving.
const ENDLESS: usize = 5_000;

struct Pair {
    ends: [ConnectionId; 2],
}

fn deliver(sent: &Sent) {
    let mut segment = tcp::build_tcp_packet_with_checksum(
        LOOPBACK_IP,
        LOOPBACK_IP,
        sent.src_port,
        sent.dst_port,
        sent.seq,
        sent.ack,
        TcpFlags::from_byte(sent.flags),
        sent.window,
        &vec![0x5a; sent.len],
    );
    if let Some(mss) = sent.mss {
        // The options of a SYN: the MSS, and a window scale where one was offered.
        let [hi, lo] = mss.to_be_bytes();
        segment.extend_from_slice(&[2, 4, hi, lo]);
        segment.extend_from_slice(&sent.shift.map_or([1; 4], |shift| [3, 3, shift, 1]));
        segment[12] = 7 << 4;
        segment[16..18].fill(0);
        let sum = tcp::tcp_checksum(LOOPBACK_IP, LOOPBACK_IP, &segment);
        segment[16..18].copy_from_slice(&sum.to_be_bytes());
    }
    let ip = Arrived { link: Link::Loopback, src: LOOPBACK_IP.into(), dst: LOOPBACK_IP.into() };
    tcp::handle_tcp(ip, segment.as_slice());
}

impl Pair {
    fn open(client: u16, server: u16) -> Pair {
        let size = tcp::DEFAULT_RCVBUF;
        let listener = tcp::tcp_listen(LOOPBACK_IP, server, 4, ProcessId(1), false, 64, size, 0, None).unwrap();
        let near = tcp::tcp_connect([0; 4], client, LOOPBACK_IP, server, ProcessId(1), 64, size).unwrap();
        settle([client, server]);
        let far = tcp::tcp_accept_socket(listener).expect("accept").expect("a connection");
        Pair { ends: [near, far] }
    }

    fn settle(&self) -> usize {
        settle(self.ends.map(|end| end.local_port))
    }

    /// Write until the send buffer is full.
    fn fill(&self, end: usize) -> usize {
        let mut wrote = 0;
        while let Ok(took) = tcp::tcp_sendmsg(&self.ends[end], &[0x5a; 32_768], false) {
            wrote += took;
        }
        wrote
    }

    fn read(&self, end: usize) -> usize {
        let mut buffer = vec![0; 1 << 20];
        tcp::tcp_recv(&self.ends[end], &mut buffer).unwrap_or(0)
    }

    /// Let `ms` pass, and count the segments that each timer sets off.
    fn pass(&self, ms: u64) -> usize {
        let end = harness::now_ms() + ms;
        let mut segments = 0;
        while harness::now_ms() < end {
            harness::advance(10);
            tcp::run_timers();
            tcp::drain_deferred_tx();
            segments += self.settle();
        }
        segments
    }
}

/// Deliver what the ends of `ports` send each other until neither sends more.
/// The clock stands still.
fn settle(ports: [u16; 2]) -> usize {
    let mut segments = 0;
    loop {
        let sent = ports.map(harness::take_sent).concat();
        if sent.is_empty() {
            return segments;
        }
        for segment in &sent {
            deliver(segment);
        }
        tcp::drain_deferred_tx();
        segments += sent.len();
        assert!(segments < ENDLESS, "the ends answer each other without end: {:?}", &sent[..sent.len().min(4)]);
    }
}

/// Both applications write and neither reads. Each end then probes the other's
/// shut window with a byte that the other drops, and still they agree on the
/// numbers. When one reads, all that both wrote arrives.
#[test]
fn two_full_ends_come_to_rest_and_go_on_when_one_reads() {
    let _serial = harness::lock(13_000_000);
    let pair = Pair::open(43_001, 43_002);
    let mut wrote = [0; 2];
    for _ in 0..200 {
        for end in 0..2 {
            wrote[end] += pair.fill(end);
        }
        pair.settle();
    }
    assert!(wrote.iter().all(|&bytes| bytes > tcp::DEFAULT_RCVBUF), "{wrote:?}");
    let probing = pair.pass(20_000);
    assert!(probing < 50, "{probing} segments in 20 seconds of probes");

    // The first reads: the second's data arrives, and the first's stays.
    let mut read = [0; 2];
    for _ in 0..200 {
        read[0] += pair.read(0);
        pair.settle();
    }
    assert_eq!(read[0], wrote[1], "the second end's data after its window opened");
    pair.pass(20_000);
    for _ in 0..200 {
        read[1] += pair.read(1);
        pair.settle();
        pair.pass(10);
    }
    assert_eq!(read[1], wrote[0]);
    for end in pair.ends {
        tcp::tcp_close_connection(&end, true, false).unwrap();
    }
    pair.settle();
}

/// Another TCP may count the byte of a probe that this end dropped, and then its
/// acknowledgements come from just behind the shut window. They still count,
/// and draw no answer.
#[test]
fn an_acknowledgement_from_behind_a_dropped_probe_counts() {
    let _serial = harness::lock(15_000_000);
    let pair = Pair::open(43_005, 43_006);
    let near = pair.ends[0];
    for _ in 0..200 {
        pair.fill(1);
        pair.settle();
    }
    pair.pass(2_000);
    assert_eq!(tcp::tcp_sendmsg(&near, &[0x5a; 100], false), Ok(100));
    let sent = harness::take_sent(near.local_port).pop().expect("the data");
    assert_eq!((sent.len, sent.window), (100, 0));
    deliver(&Sent {
        src_port: near.remote_port,
        dst_port: near.local_port,
        seq: sent.ack.wrapping_add(1),
        ack: sent.seq.wrapping_add(100),
        flags: TcpFlags::ack().to_byte(),
        len: 0,
        window: 0,
        ..sent
    });
    let info = tcp::tcp_sender_info(&near).unwrap();
    assert_eq!((info.send_unack, info.send_window), (info.send_max, 0));
    assert_eq!(harness::take_sent(near.local_port), []);
    for end in pair.ends {
        tcp::tcp_close_connection(&end, true, false).unwrap();
    }
    pair.settle();
}

/// Two ends whose numbers disagree, as after a middlebox that changed them,
/// answer one segment without data and then wait (RFC 5961 section 7).
#[test]
fn an_unacceptable_acknowledgement_is_answered_now_and_then() {
    let _serial = harness::lock(14_000_000);
    let pair = Pair::open(43_003, 43_004);
    let near = pair.ends[0];
    let stray = Sent {
        src_port: near.remote_port,
        dst_port: near.local_port,
        seq: 0,
        ack: 0,
        flags: TcpFlags::ack().to_byte(),
        len: 0,
        window: 1000,
        mss: None,
        shift: None,
        sack: Vec::new(),
    };
    let info = tcp::tcp_sender_info(&near).unwrap();
    // Two numbers that no window reaches.
    let stray = Sent { seq: info.send_max ^ 0x8000_0000, ack: info.send_max, ..stray };
    let answers = |n: usize| {
        (0..n).for_each(|_| deliver(&stray));
        harness::take_sent(near.local_port).len()
    };
    assert_eq!(answers(1_000), 1);
    harness::advance(499);
    assert_eq!(answers(10), 0);
    harness::advance(1);
    assert_eq!(answers(10), 1);
    for end in pair.ends {
        tcp::tcp_close_connection(&end, true, false).unwrap();
    }
    pair.settle();
}

/// Defect: a client that got the port of a connection just ended, whose bytes had run
/// ahead of the clock that numbers begin from (RFC 6528), waited a second to connect.
/// The server's TIME_WAIT took the SYN for an old one, and the reset that its answer
/// drew ended that, but the SYN went again only by its timer.
#[test]
fn a_port_used_again_at_once_connects_without_a_wait() {
    let _serial = harness::lock(13_000_000);
    let (client, server) = (43_011, 43_012);
    let size = tcp::DEFAULT_RCVBUF;
    let listener = tcp::tcp_listen(LOOPBACK_IP, server, 4, ProcessId(1), true, 64, size, 0, None).unwrap();
    let again = || harness::stat("syn_retransmits");
    let before = again();
    for turn in 0..3 {
        let near = tcp::tcp_connect([0; 4], client, LOOPBACK_IP, server, ProcessId(1), 64, size).unwrap();
        settle([client, server]);
        assert!(tcp::tcp_is_established(&near), "connection {turn}");
        let far = tcp::tcp_accept_socket(listener).expect("accept").expect("a connection");
        let pair = Pair { ends: [near, far] };
        assert_eq!(tcp::tcp_sendmsg(&near, &[0x5a; 5_000], false), Ok(5_000));
        pair.settle();
        assert_eq!(pair.read(1), 5_000);
        for end in [far, near] {
            tcp::tcp_close(&end).unwrap();
            pair.settle();
        }
    }
    assert_eq!(again(), before + 2);
    tcp::tcp_unlisten(listener);
}

/// Defect: poll(2) told of room as soon as one byte was free. curl sends 16 KiB at a time
/// once it hears of room, with a send that blocks, and stood in the last one until its time
/// was up: a server had refused the upload, and read no more. On Linux a third of the
/// buffer is free before poll, select, and epoll tell of room.
#[test]
fn a_sender_that_waits_for_room_is_free_to_hear_a_refusal() {
    use crate::ipc::poll::events::{POLLIN, POLLOUT};
    let _serial = harness::lock(16_000_000);
    let pair = Pair::open(43_021, 43_022);
    let [near, far] = pair.ends;
    let ready = || tcp::tcp_readiness(&near).unwrap() as i16 & (POLLIN | POLLOUT);
    let head = [0x5a; 167];
    assert_eq!(tcp::tcp_sendmsg(&near, &head, false), Ok(head.len()));
    pair.settle();
    for _ in &head {
        assert_eq!(tcp::tcp_recv(&far, &mut [0]), Ok(1));
    }
    let start = tcp::tcp_sender_info(&near).unwrap().send_unack;
    let mut sent = 0;
    while ready() & POLLOUT != 0 {
        assert_eq!(tcp::tcp_sendmsg(&near, &[0x5a; 16_384], false), Ok(16_384), "after {sent}");
        sent += 16_384;
        pair.settle();
    }
    assert!(sent > tcp::DEFAULT_RCVBUF, "{sent}");
    assert_eq!(tcp::tcp_sendmsg(&far, &[0x5a; 45], false), Ok(45));
    pair.settle();
    assert_ne!(ready() & POLLIN, 0);
    assert_eq!(pair.read(0), 45);

    // A send that does not wait fills the rest, and room comes back with a third free.
    sent += pair.fill(0);
    let waits = || sent - tcp::tcp_sender_info(&near).unwrap().send_unack.wrapping_sub(start) as usize;
    assert!(waits() > tcp::DEFAULT_SNDBUF * 9 / 10);
    while ready() & POLLOUT == 0 {
        assert!(3 * waits() > 2 * tcp::DEFAULT_SNDBUF, "{}", waits());
        assert_ne!(tcp::tcp_recv(&far, &mut [0; 1_024]), Ok(0));
        pair.settle();
    }
    assert!(3 * waits() <= 2 * tcp::DEFAULT_SNDBUF, "{}", waits());
    for end in pair.ends {
        tcp::tcp_close_connection(&end, true, false).unwrap();
    }
    pair.settle();
}
