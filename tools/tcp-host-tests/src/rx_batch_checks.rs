//! Receive aggregation (`tcp::RxBatch`) against per-segment delivery.
//!
//! Each check feeds one segment train twice: segment by segment through
//! `handle_tcp`, as the receive path delivered it before aggregation, and in
//! receive batches through `RxBatch`, each segment in its own DMA frame that
//! TCP may keep, as the virtio-net MMIO driver hands over a replenished frame.
//! The two connections must read the same bytes in the same order, reach the
//! same end of stream and send the same final acknowledgement. The batched
//! side must also join its in-order runs: the receive units, readable notices
//! and ACKs it counts are what per-segment delivery would fail.

use crate::{
    harness::{self, Flow, PEER_IP, SMSS},
    net::{self, tcp},
    process,
    socket::{
        object::{Socket, SocketProto},
        tcp::TcpSock,
    },
    syscall::{self, SyscallResult},
};
use alloc::sync::Arc;
use core::cell::RefCell;
use net::packet::{FramePool, FramePoolBuilder, Fragments};
use std::sync::OnceLock;

const L2_L3: usize = 34;
const MSS: u32 = SMSS;

thread_local! {
    static ON_COPY: RefCell<Option<Box<dyn FnOnce()>>> = RefCell::new(None);
}

/// Called from the user-copy shim: runs a hook armed by the check once.
pub fn after_user_copy() {
    if let Some(hook) = ON_COPY.with(|slot| slot.borrow_mut().take()) {
        hook();
    }
}

/// One segment of a train: its offset into the peer's stream, its length,
/// and whether it carries the FIN.
#[derive(Clone, Copy)]
struct Seg {
    at: u32,
    len: u32,
    fin: bool,
}

fn data(n: u32) -> Seg {
    Seg { at: n * MSS, len: MSS, fin: false }
}

/// The peer's stream: a byte's value follows from its offset, so a misplaced
/// or repeated segment shows.
fn stream_byte(offset: u32) -> u8 {
    (offset.wrapping_mul(7) ^ (offset >> 8)) as u8
}

/// A connection with a socket that hears its notices.
struct Receiver {
    flow: Flow,
    socket: Arc<Socket>,
    base: u32,
}

impl Receiver {
    fn open(port: u16) -> Self {
        let flow = Flow::connect(port);
        let socket = Socket::new(2, 1, 6, SocketProto::Tcp(TcpSock::connected(flow.id))).unwrap();
        tcp::tcp_set_owner(&flow.id, Arc::downgrade(&socket));
        let base = flow.peer_next();
        flow.sent();
        Self { flow, socket, base }
    }

    fn segment(&self, seg: Seg) -> Vec<u8> {
        let payload: Vec<u8> = (seg.at..seg.at + seg.len).map(stream_byte).collect();
        let mut flags = tcp::TcpFlags::ack();
        flags.fin = seg.fin;
        tcp::build_tcp_packet_with_checksum(
            PEER_IP,
            net::LOCAL_IP,
            self.flow.id.remote_port,
            self.flow.id.local_port,
            self.base.wrapping_add(seg.at),
            self.flow.data_start,
            flags,
            65_535,
            &payload,
        )
    }

    fn ip(&self) -> net::ipv4::Ipv4Packet<'static> {
        net::ipv4::Ipv4Packet {
            src_ip: PEER_IP,
            dst_ip: net::LOCAL_IP,
            link: crate::net::interface::Link::Ethernet(0),
            payload: &[],
            ttl: 64,
            tos: 0,
        }
    }

    /// Per-segment delivery, as before aggregation.
    fn one_by_one(&self, train: &[Seg]) {
        for &seg in train {
            let segment = self.segment(seg);
            tcp::handle_tcp(&self.ip(), segment.as_slice());
            tcp::drain_deferred_tx();
        }
    }

    /// One receive batch, as the NetRx softirq feeds it: each segment in its
    /// own frame behind Ethernet and IPv4 headers, then the end of the batch.
    fn batch(&self, train: &[Seg]) {
        let ip = self.ip();
        let mut batch = tcp::RxBatch::new();
        for &seg in train {
            let segment = self.segment(seg);
            let mut frame = rx_frames().take().expect("a free receive frame");
            let bytes = frame.writable();
            bytes[..L2_L3].fill(0);
            bytes[12..14].copy_from_slice(&0x800u16.to_be_bytes());
            bytes[L2_L3..L2_L3 + segment.len()].copy_from_slice(&segment);
            let frames = Fragments::from_fragment(frame.into_fragment(0..L2_L3 + segment.len()));
            batch.add(&ip, &frames, L2_L3, segment.len(), true);
        }
        batch.finish();
        tcp::drain_deferred_tx();
    }

    /// Let any delayed ACK go, then the last ACK this end sent, relative to
    /// the peer's first byte.
    fn last_ack(&self) -> u32 {
        harness::advance(500);
        tcp::run_timers();
        let sent = self.flow.sent();
        sent.last().expect("an acknowledgement").ack.wrapping_sub(self.base)
    }

    /// Read everything queued, in 64 KiB reads. True at the end of the stream.
    fn read_all(&self, into: &mut Vec<u8>) -> bool {
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            match tcp::tcp_recv(&self.flow.id, &mut buf) {
                Ok(0) => return true,
                Ok(n) => into.extend_from_slice(&buf[..n]),
                Err(_) => return false,
            }
        }
    }

    fn close(self) {
        tcp::tcp_close_connection(&self.flow.id, true, false).unwrap();
        drop(self.socket);
    }
}

/// Frames for the batched side, standing in for the driver's receive pool.
fn rx_frames() -> &'static FramePool {
    static POOL: OnceLock<FramePool> = OnceLock::new();
    POOL.get_or_init(|| {
        let mut pool = FramePoolBuilder::<512>::new();
        pool.provision(512);
        pool.finish()
    })
}

const COUNTERS: [&str; 4] = ["rx_data_segments", "rx_units", "rx_reader_notices", "acks_sent"];

fn counters() -> [u64; 4] {
    COUNTERS.map(harness::stat)
}

fn since(before: [u64; 4]) -> [u64; 4] {
    let now = counters();
    core::array::from_fn(|i| now[i] - before[i])
}

/// What one side of a check saw.
#[derive(PartialEq, Eq)]
struct Seen {
    bytes: Vec<u8>,
    eof: bool,
    /// The final acknowledgement, relative to the peer's first byte. Windows
    /// differ: per-segment delivery acknowledges more often, so its right edge
    /// moves during a batch.
    ack: u32,
}

/// Feed `batches` to a per-segment receiver and to a batched one. Between
/// batches, each reads what it holds when `read_between` is set. Returns both
/// sides' view and the batched side's counter deltas (data segments, units,
/// readable notices, ACKs).
fn compare(ports: (u16, u16), batches: &[Vec<Seg>], read_between: bool) -> (Seen, Seen, [u64; 4]) {
    let reference = Receiver::open(ports.0);
    let batched = Receiver::open(ports.1);
    let mut seen = [Vec::new(), Vec::new()];
    let mut eof = [false, false];
    let mut acks = [0, 0];
    let mut work = [0; 4];
    for train in batches {
        reference.one_by_one(train);
        let before = counters();
        batched.batch(train);
        let delta = since(before);
        for (total, add) in work.iter_mut().zip(delta) {
            *total += add;
        }
        acks = [reference.last_ack(), batched.last_ack()];
        if read_between {
            eof[0] = reference.read_all(&mut seen[0]);
            eof[1] = batched.read_all(&mut seen[1]);
        }
    }
    eof[0] |= reference.read_all(&mut seen[0]);
    eof[1] |= batched.read_all(&mut seen[1]);
    let [ref_bytes, batch_bytes] = seen;
    reference.close();
    batched.close();
    (
        Seen { bytes: ref_bytes, eof: eof[0], ack: acks[0] },
        Seen { bytes: batch_bytes, eof: eof[1], ack: acks[1] },
        work,
    )
}

impl core::fmt::Debug for Seen {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let wrong = self.bytes.iter().enumerate().position(|(i, &b)| b != stream_byte(i as u32));
        write!(f, "{} bytes (first out of place: {wrong:?}), eof {}, ack {}", self.bytes.len(), self.eof, self.ack)
    }
}

fn stream(len: u32) -> Vec<u8> {
    (0..len).map(stream_byte).collect()
}

#[test]
fn an_in_order_batch_is_one_unit_one_notice_and_one_ack() {
    let _serial = harness::lock(7_000_000);
    let train: Vec<Seg> = (0..16).map(data).collect();
    let (reference, batched, work) = compare((40701, 40702), &[train], false);
    assert_eq!(batched, reference);
    assert!(batched.bytes == stream(16 * MSS), "{batched:?}");
    assert_eq!(batched.ack, 16 * MSS);
    // Per-segment delivery: 16 units, 16 notices, 8 ACKs.
    assert_eq!(work, [16, 1, 1, 1], "(data segments, units, readable notices, ACKs)");
}

#[test]
fn repairs_duplicates_and_a_fin_in_one_batch_keep_the_stream_in_order() {
    let _serial = harness::lock(7_100_000);
    let fin = Seg { at: 6 * MSS, len: 100, fin: true };
    // 0-1 in order; 3-4 beyond a hole; 1 again, then 2, which fills the hole;
    // 5 alone; the FIN segment last.
    let train = vec![data(0), data(1), data(3), data(4), data(1), data(2), data(5), fin];
    let (reference, batched, work) = compare((40703, 40704), &[train], false);
    assert_eq!(batched, reference);
    assert!(batched.bytes == stream(6 * MSS + 100), "{batched:?}");
    assert!(batched.eof);
    assert_eq!(batched.ack, 6 * MSS + 101, "the FIN takes one sequence number");
    // Units: [0,1] [3,4] [1,2] [5] [FIN]; one notice at the end of the batch.
    assert_eq!(&work[..3], &[8, 5, 1], "(data segments, units, readable notices)");
}

#[test]
fn a_batch_past_the_receive_window_keeps_what_fits_and_takes_the_resend() {
    let _serial = harness::lock(7_200_000);
    // 80 full segments overrun the 53,248-byte window the connection offers;
    // the peer sends the whole train again each time the reader has drained,
    // and the third time the rest fits.
    let train: Vec<Seg> = (0..80).map(data).collect();
    let (reference, batched, work) =
        compare((40705, 40706), &[train.clone(), train.clone(), train], true);
    assert_eq!(batched, reference);
    assert!(batched.bytes == stream(80 * MSS), "{batched:?}");
    assert_eq!(batched.ack, 80 * MSS);
    // Each batch is three units, since a unit holds at most 32 fragments:
    // 0-31, 32-63 and 64-79. Each batch brings new bytes: one notice each.
    assert_eq!(&work[..3], &[240, 9, 3], "(data segments, units, readable notices)");
}

#[test]
fn a_read_takes_what_arrives_during_its_copy_up_to_its_room() {
    let _serial = harness::lock(7_300_000);
    let receiver = Receiver::open(40707);
    receiver.one_by_one(&[data(0), data(1)]);
    // Three more segments arrive while the read copies the first two.
    let id = receiver.flow.id;
    let late: Vec<Vec<u8>> = (2..5).map(|n| receiver.segment(data(n))).collect();
    ON_COPY.with(|slot| {
        *slot.borrow_mut() = Some(Box::new(move || {
            for segment in &late {
                let ip = net::ipv4::Ipv4Packet { src_ip: PEER_IP, dst_ip: id.local_ip.v4_part(), link: crate::net::interface::Link::Ethernet(0), payload: &[], ttl: 64, tos: 0 };
                tcp::handle_tcp(&ip, segment.as_slice());
            }
        }))
    });
    let room = 4 * MSS as usize + 100;
    let mut bytes = vec![0u8; room];
    let read = process::with_socket_fd(receiver.socket.clone(), || {
        syscall::socket::sys_recvfrom(3, bytes.as_mut_ptr() as u64, room as u64, 0, 0, 0)
    });
    let mut rest = Vec::new();
    receiver.read_all(&mut rest);
    receiver.close();
    assert_eq!(read, SyscallResult::Ok(room as u64), "the read stops at its room, not at the two queued segments");
    assert!(bytes == stream(room as u32), "the read's bytes are out of order");
    assert!(rest == stream(5 * MSS)[room..], "the bytes after the read are out of order");
}

#[test]
fn out_of_order_segments_joined_in_a_unit_each_draw_a_duplicate_ack() {
    let _serial = harness::lock(7_400_000);
    // Segment 1 is lost: 2 through 9 join into one unit above RCV.NXT.
    let train: Vec<Seg> = core::iter::once(0).chain(2..10).map(data).collect();
    let acks_of_hole = |receiver: &Receiver| {
        receiver
            .flow
            .sent()
            .iter()
            .filter(|s| s.len == 0 && s.ack.wrapping_sub(receiver.base) == MSS)
            .count()
    };
    let reference = Receiver::open(40711);
    reference.one_by_one(&train);
    let per_segment = acks_of_hole(&reference);
    let batched = Receiver::open(40712);
    batched.batch(&train);
    let per_batch = acks_of_hole(&batched);
    reference.close();
    batched.close();
    assert_eq!(per_segment, 8, "per-segment delivery acknowledges byte {MSS} once per segment above it");
    assert_eq!(per_batch, per_segment, "RFC 5681 4.2: each out-of-order segment draws a duplicate ACK");
}
