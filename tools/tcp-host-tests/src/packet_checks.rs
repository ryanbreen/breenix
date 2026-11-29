//! Exercise the socket syscall, TCP and the MMIO rings with one scripted peer.
//! Device DMA and user access are the only external operations in the trace.

use crate::{
    fail_alloc,
    harness::{self, Flow, PEER_IP, SMSS},
    net::{self, tcp},
    process,
    socket::{
        object::{Socket, SocketProto},
        tcp::TcpSock,
    },
    syscall::{self, SyscallResult},
};
use core::cell::Cell;
use virtio_net_host_tests::{
    device::{self, f, Config},
    drivers::virtio::net_mmio,
};

const L2_L3: usize = 34;
const HEADERS: usize = L2_L3 + 20;
const PAYLOAD: usize = SMSS as usize;

thread_local! {
    static WIRE: Cell<bool> = const { Cell::new(false) };
    static COPY: Cell<Option<(usize, usize, usize)>> = const { Cell::new(None) };
    static COPY_BYTES: Cell<usize> = const { Cell::new(0) };
}

pub fn user_copy(dst: usize, src: usize, len: usize) {
    COPY.set(Some((dst, src, len)));
    COPY_BYTES.set(COPY_BYTES.get() + len);
}

pub fn wire_output(segment: &[u8]) -> Option<Result<(), &'static str>> {
    if !WIRE.get() {
        return None;
    }
    let mut frame = [0u8; HEADERS + PAYLOAD];
    frame[12..14].copy_from_slice(&0x800u16.to_be_bytes());
    frame[L2_L3..L2_L3 + segment.len()].copy_from_slice(segment);
    Some(net_mmio::transmit(&frame[..L2_L3 + segment.len()]))
}

pub fn wire_fragments(
    head: &[u8],
    fragments: &net::packet::Fragments,
    mss: Option<u16>,
) -> Option<Result<(), net::BatchError>> {
    if !WIRE.get() {
        return None;
    }
    let mut frame = [0u8; L2_L3 + 60];
    frame[12..14].copy_from_slice(&0x800u16.to_be_bytes());
    frame[L2_L3..L2_L3 + head.len()].copy_from_slice(head);
    let offload = mss.map(|mss| net_mmio::TxOffload::Tcp4 { mss });
    Some(
        net_mmio::transmit_fragments(&frame[..L2_L3 + head.len()], fragments, offload).map_err(
            |error| match error {
                net_mmio::OffloadError::Unsupported(_) => net::BatchError::Unavailable,
                net_mmio::OffloadError::Device(_) => net::BatchError::Refused,
            },
        ),
    )
}

fn drain_device() {
    device::with(|d| {
        d.process_tx(1);
        assert!(d.errors.is_empty(), "{:?}", d.errors);
    });
}

fn deliver_to_tcp(flow: &Flow, payload: &[u8]) -> usize {
    deliver_to_tcp_at(flow, flow.peer_next(), payload)
}

fn deliver_to_tcp_at(flow: &Flow, seq: u32, payload: &[u8]) -> usize {
    let segment = tcp::build_tcp_packet_with_checksum(
        PEER_IP,
        net::LOCAL_IP,
        flow.id.remote_port,
        flow.id.local_port,
        seq,
        flow.info().send_unack,
        tcp::TcpFlags::ack(),
        65_535,
        payload,
    );
    let mut frame = [0u8; HEADERS + PAYLOAD];
    let frame = &mut frame[..L2_L3 + segment.len()];
    frame[L2_L3..].copy_from_slice(&segment);
    let addr = device::with(|d| {
        let addr = d.next_rx_buffer(0) as usize + d.header_len() + HEADERS;
        assert!(d.deliver(0, frame));
        addr
    });
    addr
}

fn receive_dma() -> bool {
    let frame = net_mmio::receive().expect("RX completion");
    let replenished = frame.replenished;
    receive_dma_with_refill(&frame, replenished);
    drop(frame);
    net_mmio::recycle_rx_buffers();
    replenished
}

fn receive_dma_with_refill(frame: &net_mmio::RxFrame, replenished: bool) {
    let ip = net::ipv4::Ipv4Packet {
        src_ip: PEER_IP,
        dst_ip: net::LOCAL_IP,
        payload: &[],
    };
    tcp::handle_tcp(
        &ip,
        tcp::TcpInput::Owned {
            data: &frame.frames,
            offset: L2_L3,
            len: frame.frames.len() - L2_L3,
            replenished,
        },
    );
}

// Fill the real virtqueue with device-owned copies, then queue a full
// segment in smaller writes. The sender may retry when descriptors return.
fn send_with_ring_full(flow: &Flow, payload: &[u8; PAYLOAD], stride: usize) -> Vec<u64> {
    let frame = [0u8; 64];
    let mut filled = 0;
    while net_mmio::transmit(&frame).is_ok() {
        filled += 1;
        assert!(filled <= 16);
    }
    drain_device();
    let before = flow.info().send_max;
    let wire_before = device::with(|d| d.tx.len());
    let mut addresses = Vec::new();
    for part in payload.chunks(stride) {
        assert_eq!(
            syscall::socket::sys_sendto(3, part.as_ptr() as u64, part.len() as u64, 0, 0, 0),
            SyscallResult::Ok(part.len() as u64),
        );
        addresses.push(COPY.get().unwrap().0 as u64);
    }
    assert_eq!(
        flow.info().send_max,
        before,
        "a refused segment must stay unsent"
    );
    assert_eq!(device::with(|d| d.tx.len()), wire_before);
    device::with(|d| d.complete_tx(1, usize::MAX));
    assert_ne!(net_mmio::reclaim_tx_completed(), 0);
    tcp::drain_deferred_tx();
    drain_device();
    let sent = flow.info().send_max;
    assert_eq!(sent, before.wrapping_add(PAYLOAD as u32));
    flow.ack(sent);

    let dma_addresses = device::with(|d| {
        let packet = &d.tx[wire_before];
        assert_eq!(&packet.bytes[d.header_len() + HEADERS..], payload);
        assert_eq!(
            tcp::tcp_checksum(
                net::LOCAL_IP,
                PEER_IP,
                &packet.bytes[d.header_len() + L2_L3..]
            ),
            0
        );
        packet
            .descriptors
            .iter()
            .filter_map(|&(addr, _, _)| addresses.contains(&addr).then_some(addr))
            .collect()
    });
    device::with(|d| d.complete_tx(1, usize::MAX));
    net_mmio::reclaim_tx_completed();
    dma_addresses
}

fn assert_dma_keeps_frame_after_ack(bus: u64) {
    let mut all_free = Vec::new();
    while let Ok(frame) = tcp::tcp_send_frame() {
        assert_ne!(
            frame.bus(),
            bus,
            "ACK freed backing while DMA still owned it"
        );
        all_free.push(frame);
    }
    device::with(|d| d.complete_tx(1, 1));
    assert_eq!(net_mmio::reclaim_tx_completed(), 1);
    assert_eq!(
        tcp::tcp_send_frame().unwrap().bus(),
        bus,
        "DMA retirement frees the last reference"
    );
}

#[test]
fn packet_storage_moves_between_user_tcp_and_dma() {
    let _serial = harness::lock(5_000_000);
    let flow = Flow::connect(40501);
    let followup = Flow::connect(40507);
    let sk = Socket::new(2, 1, 6, SocketProto::Tcp(TcpSock::connected(flow.id))).unwrap();
    let payload = core::array::from_fn::<_, PAYLOAD, _>(|i| (i % 251) as u8);
    let mut cfg = Config::legacy(f::MAC | f::STATUS | f::ANY_LAYOUT);
    cfg.queue_max = 16;
    device::install(cfg);
    net_mmio::init().expect("fake virtio init");
    device::with(|d| {
        d.hold_tx = true;
        d.suppress_notify = true;
        d.publish_avail_event(1);
    });
    WIRE.set(true);
    process::with_socket_fd(sk.clone(), || {
        COPY_BYTES.set(0);
        let (sent, tx_allocs) = fail_alloc::count(|| {
            syscall::socket::sys_sendto(3, payload.as_ptr() as u64, payload.len() as u64, 0, 0, 0)
        });
        assert_eq!(sent, SyscallResult::Ok(PAYLOAD as u64));
        let tx_copy_bytes = COPY_BYTES.get();
        let tx_destination = COPY.get().unwrap().0;
        // Put the TCP and DMA retirements in the reverse order.
        drain_device();
        flow.ack(flow.at(1));
        let tx_direct = device::with(|d| {
            let packet = &d.tx[0];
            let start = d.header_len() + HEADERS;
            assert_eq!(&packet.bytes[start..], payload);
            assert_eq!(
                tcp::tcp_checksum(
                    net::LOCAL_IP,
                    PEER_IP,
                    &packet.bytes[d.header_len() + L2_L3..]
                ),
                0
            );
            let mut offset = start;
            for &(addr, len, _) in &packet.descriptors {
                let len = len as usize;
                if offset < len {
                    assert_eq!(
                        unsafe {
                            core::slice::from_raw_parts(
                                (addr as usize + offset) as *const u8,
                                PAYLOAD.min(len - offset),
                            )
                        },
                        &payload[..PAYLOAD.min(len - offset)]
                    );
                    return addr as usize + offset == tx_destination;
                }
                offset -= len;
            }
            false
        });

        assert!(tx_direct, "the driver must gather the user-filled frame");
        assert_dma_keeps_frame_after_ack(tx_destination as u64);

        let rx_source = deliver_to_tcp(&flow, &payload);
        let mut received = [0u8; PAYLOAD];
        let mut arrival_clones = 0;
        COPY_BYTES.set(0);
        let (read, rx_allocs) = fail_alloc::count(|| {
            net::packet::FRAME_CLONES.set(0);
            receive_dma();
            arrival_clones = net::packet::FRAME_CLONES.get();
            syscall::socket::sys_recvfrom(3, received.as_mut_ptr() as u64, PAYLOAD as u64, 0, 0, 0)
        });
        assert_eq!(read, SyscallResult::Ok(PAYLOAD as u64));
        assert_eq!(received, payload);
        assert!(
            arrival_clones <= 2,
            "one in-order DMA frame took {arrival_clones} reference acquisitions before copy-out"
        );
        let rx_direct = COPY.get().unwrap().1 == rx_source;
        let rx_copy_bytes = COPY_BYTES.get();
        let odd_join_direct = send_with_ring_full(&flow, &payload, 733).len() == 2;
        assert!(
            send_with_ring_full(&flow, &payload, 81).is_empty(),
            "a chain larger than the ring must use the copy buffers",
        );
        assert_eq!(
            (tx_copy_bytes, rx_direct.then_some(rx_copy_bytes), tx_allocs, rx_allocs, tx_direct, odd_join_direct),
            (PAYLOAD, Some(PAYLOAD), 0, 0, true, true),
            "(TX user copy bytes, RX bytes copied from DMA, TX heap, RX heap, TX directly from user copy, odd TX fragments directly from user copy)"
        );

        let mut rx = [0; PAYLOAD];
        deliver_to_tcp(&followup, &payload);
        let held = net_mmio::receive().unwrap();
        receive_dma_with_refill(&held, false);
        drop(held);
        net_mmio::recycle_rx_buffers();
        assert_eq!(tcp::tcp_recv(&followup.id, &mut rx), Ok(PAYLOAD));
        assert_eq!(rx, payload);
        tcp::tcp_close_connection(&followup.id, true, false).unwrap();
    });
    WIRE.set(false);
    drop(sk);
}

#[test]
fn connection_reads_release_fragment_admission() {
    let _serial = harness::lock(5_100_000);
    let mut first = Flow::connect(40502);
    let mut second = Flow::connect(40503);

    // A slow reader consumes the fragment allowance before its byte window.
    for _ in 0..96 {
        first.send(64);
    }
    let drops = harness::stat("rx_admission_drops");
    let first_overflow = [0x5a; 64];
    first.send(first_overflow.len());
    assert_eq!(harness::stat("rx_admission_drops"), drops + 1);

    second.send(64);
    assert_eq!(second.read(64), 64);
    assert_eq!(first.read(64), 64);
    // The next write to the freed slot is accepted at the original sequence.
    let segment = tcp::build_tcp_packet_with_checksum(
        PEER_IP,
        net::LOCAL_IP,
        first.id.remote_port,
        first.id.local_port,
        first.peer_next().wrapping_sub(64),
        first.info().send_unack,
        tcp::TcpFlags::ack(),
        65_535,
        &first_overflow,
    );
    let ip = net::ipv4::Ipv4Packet {
        src_ip: PEER_IP,
        dst_ip: net::LOCAL_IP,
        payload: &segment,
    };
    tcp::handle_tcp(&ip, segment.as_slice());
    assert_eq!(first.read(96 * 64), 96 * 64);
    tcp::tcp_close_connection(&first.id, true, false).unwrap();
    tcp::tcp_close_connection(&second.id, true, false).unwrap();
}

#[test]
fn connection_ack_releases_fragment_admission() {
    let _serial = harness::lock(5_200_000);
    let first = Flow::connect(40504);
    let second = Flow::connect(40505);

    for _ in 0..64 {
        first.write(64);
    }
    assert_eq!(
        tcp::tcp_sendmsg(&first.id, &[0x5a; 64], false),
        Err(crate::errno::EAGAIN)
    );
    second.write(64);
    first.ack(first.info().send_max);
    first.write(64);
    tcp::tcp_close_connection(&first.id, true, false).unwrap();
    tcp::tcp_close_connection(&second.id, true, false).unwrap();
}

#[test]
fn shared_pressure_keeps_a_borrowed_receiver_moving() {
    let _serial = harness::lock(5_400_000);
    let mut slow: Vec<_> = (40510..40514).map(Flow::connect).collect();
    for flow in &mut slow {
        for _ in 0..96 {
            flow.send(64);
        }
    }
    let mut reader = Flow::connect(40514);
    let reads: Vec<_> = (0..2)
        .map(|_| {
            reader.send(64);
            tcp::tcp_recv(&reader.id, &mut [0; 64])
        })
        .collect();
    for flow in slow.iter().chain([&reader]) {
        tcp::tcp_close_connection(&flow.id, true, false).unwrap();
    }
    assert_eq!(reads, [Ok(64), Ok(64)], "reader can recycle its frame under pressure");
}

#[test]
fn shared_pressure_keeps_a_full_loopback_segment_moving() {
    let _serial = harness::lock(5_450_000);
    // Three unread streams hold 224 of the 224 shared copy frames. Each small
    // borrowed segment occupies one frame, regardless of its byte length.
    let mut slow: Vec<_> = (40560..40563).map(Flow::connect).collect();
    for (flow, segments) in slow.iter_mut().zip([96, 96, 32]) {
        for _ in 0..segments {
            flow.send(64);
        }
        assert!(matches!(
            tcp::tcp_recvmsg(&flow.id, tcp::RecvInto::Discard(8192), true, 0),
            Ok(tcp::RecvResult::Data(n)) if n == segments * 64
        ));
    }
    let mut reader = Flow::loopback(40563);
    let len = usize::from(tcp::LOOPBACK_MSS);
    let mut bytes = vec![0; len];
    // Both receives need the same four reserve frames, with a read in between.
    let reads: Vec<_> = (0..2)
        .map(|_| {
            reader.send(len);
            tcp::tcp_recv(&reader.id, &mut bytes)
        })
        .collect();
    for flow in slow.iter().chain([&reader]) {
        tcp::tcp_close_connection(&flow.id, true, false).unwrap();
    }
    assert_eq!(reads, [Ok(len), Ok(len)]);
    assert!(bytes.iter().all(|&byte| byte == 0xa5));
}

#[test]
fn peek_waitall_returns_at_the_receive_fragment_cap() {
    const SMALL_SEGMENT: usize = 64;
    const FRAGMENT_CAP: usize = 96;
    const MSG_PEEK: u64 = 0x2;
    const MSG_WAITALL: u64 = 0x100;

    let _serial = harness::lock(5_470_000);
    let mut flow = Flow::connect(40564);
    let id = flow.id;
    let socket = Socket::new(2, 1, 6, SocketProto::Tcp(TcpSock::connected(id))).unwrap();
    for _ in 0..FRAGMENT_CAP - 2 {
        flow.send(SMALL_SEGMENT);
    }
    let two_slots = flow.sent().last().unwrap().window;
    flow.send(SMALL_SEGMENT);
    // Run the final in-order arrival at the first blocking readiness check.
    // The fixture returns EAGAIN if the syscall would still sleep after it.
    crate::socket::wait::on_wait(move || flow.send(SMALL_SEGMENT));
    let mut bytes = vec![0; (FRAGMENT_CAP + 1) * SMALL_SEGMENT];
    let peek = process::with_socket_fd(socket.clone(), || {
        syscall::socket::sys_recvfrom(
            3,
            bytes.as_mut_ptr() as u64,
            bytes.len() as u64,
            MSG_PEEK | MSG_WAITALL,
            0,
            0,
        )
    });
    let closed = harness::take_sent(id.local_port).last().unwrap().window;
    let mut consumed = vec![0; SMALL_SEGMENT];
    assert_eq!(tcp::tcp_recv(&id, &mut consumed), Ok(SMALL_SEGMENT));
    let reopened = harness::take_sent(id.local_port).last().map(|ack| ack.window);
    drop(socket);

    assert_eq!(peek, SyscallResult::Ok((FRAGMENT_CAP * SMALL_SEGMENT) as u64));
    assert_eq!((two_slots, closed, reopened), (2 * SMSS as u16, 0, Some(SMSS as u16)));
    assert!(bytes[..FRAGMENT_CAP * SMALL_SEGMENT].iter().all(|&byte| byte == 0xa5));
    assert_eq!(consumed, bytes[..SMALL_SEGMENT], "peek must leave the prefix queued");
}

#[test]
fn peek_waitall_returns_after_gap_repair_at_the_fragment_cap() {
    const SEGMENT: usize = 64;
    const PREFIX: usize = 94 * SEGMENT;
    const FULL: usize = PREFIX + 2 * SEGMENT;
    const MSG_PEEK: u64 = 0x2;
    const MSG_WAITALL: u64 = 0x100;

    let _serial = harness::lock(5_475_000);
    let results = [(40568, SEGMENT), (40569, 3 * SEGMENT)].map(|(port, repair_len)| {
        let mut flow = Flow::connect(port);
        let id = flow.id;
        let socket = Socket::new(2, 1, 6, SocketProto::Tcp(TcpSock::connected(id))).unwrap();
        for _ in 0..94 {
            flow.send(SEGMENT);
        }
        let hole = flow.peer_next();
        let saved = [0x5a; SEGMENT];
        flow.send_at(hole.wrapping_add(SEGMENT as u32), &saved);
        // The second repair also covers the saved span and one segment after
        // it. It replaces the span it covers, so its 192 bytes take one slot.
        crate::socket::wait::on_wait(move || {
            flow.send_at(hole, &vec![0xa5; repair_len]);
        });
        let mut bytes = [0u8; FULL + SEGMENT];
        let peek = process::with_socket_fd(socket.clone(), || {
            syscall::socket::sys_recvfrom(
                3,
                bytes.as_mut_ptr() as u64,
                bytes.len() as u64,
                MSG_PEEK | MSG_WAITALL,
                0,
                0,
            )
        });
        let ack = harness::take_sent(id.local_port).pop().unwrap();
        let mut read = [0u8; FULL + SEGMENT];
        let consumed = tcp::tcp_recv(&id, &mut read);
        drop(socket);
        let queued = PREFIX + repair_len.max(2 * SEGMENT);
        let mut expected = vec![0xa5; queued];
        if repair_len == SEGMENT {
            expected[PREFIX + SEGMENT..].copy_from_slice(&saved);
        }
        (
            peek,
            ack.ack.wrapping_sub(hole),
            ack.window,
            consumed,
            bytes[..queued] == expected[..],
            read[..queued] == expected[..],
        )
    });
    let adjacent = (SyscallResult::Ok(FULL as u64), (2 * SEGMENT) as u32, 0, Ok(FULL), true, true);
    // One slot stays free; the right edge offered before the repair holds.
    let overlapping = (
        SyscallResult::Ok((FULL + SEGMENT) as u64),
        (3 * SEGMENT) as u32,
        (SMSS as usize - 3 * SEGMENT) as u16,
        Ok(FULL + SEGMENT),
        true,
        true,
    );
    assert_eq!(results[0], adjacent, "adjacent repair");
    assert_eq!(results[1], overlapping, "overlapping repair");
}

/// A later out-of-order segment may not take the last slot the repair at
/// RCV.NXT needs (RFC 9293 3.10.7.4 lets a receiver drop it; the peer sends
/// it again, and the repair makes progress now).
#[test]
fn gap_admission_leaves_the_hole_its_slot_at_the_fragment_cap() {
    const SEGMENT: usize = 64;
    const PREFIX: usize = 94 * SEGMENT;

    let _serial = harness::lock(5_476_000);
    let mut flow = Flow::connect(40571);
    for _ in 0..94 {
        flow.send(SEGMENT);
    }
    let hole = flow.peer_next();
    flow.send_at(hole.wrapping_add(SEGMENT as u32), &[0x5a; SEGMENT]);
    let offer = flow.sent().pop().map(|ack| ack.window);
    let drops = harness::stat("rx_admission_drops");
    flow.send_at(hole.wrapping_add(3 * SEGMENT as u32), &[0x5a; SEGMENT]);
    let later_drops = harness::stat("rx_admission_drops") - drops;
    flow.send_at(hole, &[0xa5; SEGMENT]);
    let ack = flow.sent().pop().unwrap();
    let mut read = vec![0u8; PREFIX + 4 * SEGMENT];
    let consumed = tcp::tcp_recv(&flow.id, &mut read);
    tcp::tcp_close_connection(&flow.id, true, false).unwrap();

    assert_eq!(offer, Some(SMSS as u16), "one slot is offered");
    assert_eq!(
        (later_drops, ack.ack.wrapping_sub(hole), consumed),
        (1, (2 * SEGMENT) as u32, Ok(PREFIX + 2 * SEGMENT))
    );
}

/// A segment at RCV.NXT is admitted even when no slot is free: it discards
/// out-of-order spans, highest sequence first, until it fits (RFC 2018 §8
/// lets a receiver discard SACKed data it has not acknowledged), and the
/// ACKs after it stop naming the discarded range.
#[test]
fn repair_at_rcv_nxt_discards_the_highest_span_when_no_slot_is_free() {
    const SEGMENT: usize = 64;
    const STRIDE: u32 = 2 * SEGMENT as u32;
    const PREFIX: usize = 64 * SEGMENT;

    let _serial = harness::lock(5_478_000);
    let mut flow = Flow::connect_sack(40572);
    for _ in 0..64 {
        flow.send(SEGMENT);
    }
    let hole = flow.peer_next();
    let span = |i: u32| (hole + i * STRIDE, hole + i * STRIDE + SEGMENT as u32);
    // Gap admission keeps one slot for RCV.NXT: 31 spans beside 64 unread
    // segments. The first piece of the hole then takes the last slot.
    for i in 1..=31 {
        flow.send_at(span(i).0, &[0x5a; SEGMENT]);
    }
    flow.send_at(hole, &[0xa5; SEGMENT]);
    let full = flow.sent().pop().map(|ack| (ack.window, ack.sack));
    let drops = harness::stat("rx_admission_drops");
    flow.send_at(hole + SEGMENT as u32, &[0xa5; SEGMENT]);
    let repair_drops = harness::stat("rx_admission_drops") - drops;
    let ack = flow.sent().pop().unwrap();
    let mut read = vec![0u8; PREFIX + 4 * SEGMENT];
    let consumed = tcp::tcp_recv(&flow.id, &mut read);
    tcp::tcp_close_connection(&flow.id, true, false).unwrap();

    let newest = |from: u32| (0..4).map(|n| span(from - n)).collect::<Vec<_>>();
    assert_eq!(full, Some((0, newest(31))), "every slot is held");
    assert_eq!(
        (repair_drops, ack.ack.wrapping_sub(hole), ack.sack, consumed),
        (0, 3 * SEGMENT as u32, newest(30), Ok(PREFIX + 3 * SEGMENT))
    );
    assert!(read[PREFIX..PREFIX + 2 * SEGMENT].iter().all(|&byte| byte == 0xa5));
    assert!(read[PREFIX + 2 * SEGMENT..PREFIX + 3 * SEGMENT].iter().all(|&byte| byte == 0x5a));
}

/// A span inside a repair's second fragment returns its slot only once the
/// repair is taken past it, which the first fragment cannot reach with no
/// slot free. The repair discards that span instead, so the first 4 KiB
/// fragment gets in and the ACK moves.
#[test]
fn repair_at_rcv_nxt_discards_a_span_its_first_fragment_cannot_reach() {
    const SEGMENT: usize = 64;
    const FRAME: usize = 4096;
    const PREFIX: usize = 95 * SEGMENT;

    let _serial = harness::lock(5_478_100);
    let mut flow = Flow::connect_sack(40573);
    for _ in 0..94 {
        flow.send(SEGMENT);
    }
    let hole = flow.peer_next();
    let next = hole + SEGMENT as u32;
    // The repair at `next` is copied as a 4 KiB fragment and a 64-byte one.
    // The only span lies in the second.
    let span = (next + FRAME as u32 + 16, next + FRAME as u32 + 48);
    flow.send_at(span.0, &[0x5a; 32]);
    flow.send_at(hole, &[0xa5; SEGMENT]);
    let full = flow
        .sent()
        .pop()
        .map(|ack| (ack.ack.wrapping_sub(hole), ack.window, ack.sack));
    let drops = harness::stat("rx_admission_drops");
    flow.send_at(next, &[0xa5; FRAME + SEGMENT]);
    let repair_drops = harness::stat("rx_admission_drops") - drops;
    let ack = flow.sent().pop().unwrap();
    let mut read = vec![0u8; PREFIX + FRAME + SEGMENT];
    let consumed = tcp::tcp_recv(&flow.id, &mut read);
    tcp::tcp_close_connection(&flow.id, true, false).unwrap();

    assert_eq!(full, Some((SEGMENT as u32, 0, vec![span])), "every slot is held");
    assert_eq!(
        (repair_drops, ack.ack.wrapping_sub(next), ack.sack, consumed),
        (0, FRAME as u32, Vec::new(), Ok(PREFIX + FRAME))
    );
    assert!(read[PREFIX..PREFIX + FRAME].iter().all(|&byte| byte == 0xa5));
}

/// A queued span whose urgent byte splits it into two stream entries needs
/// one slot more than its own once in-order bytes reach it. With no slot
/// free, the farther span gives way, so the urgent span is taken and the
/// ACK moves past it; a short retransmission ending inside the urgent span
/// is then a duplicate.
#[test]
fn urgent_span_at_rcv_nxt_discards_a_farther_span() {
    const SEGMENT: usize = 64;
    const URGENT_AT: usize = 32;

    let _serial = harness::lock(5_478_200);
    let mut flow = Flow::connect_sack(40574);
    for _ in 0..93 {
        flow.send(SEGMENT);
    }
    let hole = flow.peer_next();
    let next = hole + SEGMENT as u32;
    let urgent = (next, next + SEGMENT as u32);
    let farther = (next + 2 * SEGMENT as u32, next + 3 * SEGMENT as u32);
    let mut bytes = vec![0x5a; SEGMENT];
    bytes[URGENT_AT] = 0xee;
    // The urgent pointer names the byte before it.
    flow.send_urgent_at(urgent.0, &bytes, URGENT_AT as u16 + 1);
    flow.send_at(farther.0, &[0x3c; SEGMENT]);
    let held = flow.sent().pop().map(|ack| ack.sack);
    // The hole's piece takes the last free slot; the urgent span after it
    // needs two entries where its own slot is the only one.
    let drops = harness::stat("rx_admission_drops");
    flow.send_at(hole, &[0xa5; SEGMENT]);
    flow.send_at(next, &bytes[..16]);
    let repair_drops = harness::stat("rx_admission_drops") - drops;
    let ack = flow.sent().pop().unwrap();
    let oob = tcp::tcp_recv_oob(&flow.id, false);
    tcp::tcp_close_connection(&flow.id, true, false).unwrap();

    assert_eq!(held, Some(vec![farther, urgent]), "both spans are queued");
    assert_eq!(
        (repair_drops, ack.ack.wrapping_sub(next), ack.sack, oob),
        (0, SEGMENT as u32, Vec::new(), Ok(Some(0xee)))
    );
}

/// With no farther span, an urgent span at RCV.NXT that cannot be taken is
/// the highest span left, so it gives way to a short retransmission ending
/// inside it and the ACK moves by the retransmitted bytes.
#[test]
fn short_repair_inside_the_last_urgent_span_at_rcv_nxt_takes_its_slot() {
    const SEGMENT: usize = 64;
    const URGENT_AT: usize = 32;
    const REPAIR: usize = 16;

    let _serial = harness::lock(5_478_300);
    let mut flow = Flow::connect_sack(40575);
    for _ in 0..94 {
        flow.send(SEGMENT);
    }
    let hole = flow.peer_next();
    let next = hole + SEGMENT as u32;
    let urgent = (next, next + SEGMENT as u32);
    let mut bytes = vec![0x5a; SEGMENT];
    bytes[URGENT_AT] = 0xee;
    flow.send_urgent_at(urgent.0, &bytes, URGENT_AT as u16 + 1);
    // The hole's piece takes the last free slot. The urgent span then needs
    // two entries where its own slot is the only one, so it stays queued.
    flow.send_at(hole, &[0xa5; SEGMENT]);
    let full = flow
        .sent()
        .pop()
        .map(|ack| (ack.ack.wrapping_sub(hole), ack.window, ack.sack));
    let drops = harness::stat("rx_admission_drops");
    flow.send_at(next, &bytes[..REPAIR]);
    let repair_drops = harness::stat("rx_admission_drops") - drops;
    let ack = flow.sent().pop().unwrap();
    tcp::tcp_close_connection(&flow.id, true, false).unwrap();

    assert_eq!(
        full,
        Some((SEGMENT as u32, 0, vec![urgent])),
        "the urgent span waits at RCV.NXT with 96 of 96 slots held"
    );
    assert_eq!(
        (repair_drops, ack.ack.wrapping_sub(next), ack.sack),
        (0, REPAIR as u32, Vec::new())
    );
}

/// A byte-full window that a short read leaves closed (receiver SWS
/// avoidance) holds the peer at a window of 0, so a peek for more than the queued
/// bytes can only return what is queued.
#[test]
fn peek_waitall_returns_when_silly_window_avoidance_holds_the_window_closed() {
    const SHORT_READ: usize = 512;
    const MSG_PEEK: u64 = 0x2;
    const MSG_WAITALL: u64 = 0x100;

    let _serial = harness::lock(5_477_000);
    let mut flow = Flow::connect(40570);
    let id = flow.id;
    let socket = Socket::new(2, 1, 6, SocketProto::Tcp(TcpSock::connected(id))).unwrap();
    let rcv_cap = tcp::DEFAULT_RCVBUF / 2;
    let mut remaining = rcv_cap;
    while remaining > 0 {
        let len = remaining.min(PAYLOAD);
        flow.send(len);
        remaining -= len;
    }
    let closed = flow.sent().pop().map(|ack| ack.window);
    let mut short = [0; SHORT_READ];
    let short_read = tcp::tcp_recv(&id, &mut short);
    let update = flow.sent().pop().map(|ack| ack.window);
    // No wait hook: the fixture reports EAGAIN if the peek would sleep.
    let mut bytes = vec![0u8; rcv_cap];
    let peek = process::with_socket_fd(socket.clone(), || {
        syscall::socket::sys_recvfrom(
            3,
            bytes.as_mut_ptr() as u64,
            bytes.len() as u64,
            MSG_PEEK | MSG_WAITALL,
            0,
            0,
        )
    });
    drop(socket);

    assert_eq!((closed, short_read, update), (Some(0), Ok(SHORT_READ), None));
    assert_eq!(peek, SyscallResult::Ok((rcv_cap - SHORT_READ) as u64));
    assert!(bytes[..rcv_cap - SHORT_READ].iter().all(|&byte| byte == 0xa5));
}

#[test]
fn tcp_concurrency_full_gap_budget_requests_trim_on_holder_next_pass() {
    let _serial = harness::lock(5_480_000);
    let first = Flow::connect_sack(40565);
    let second = Flow::connect_sack(40566);
    let third = Flow::connect_sack(40567);
    let drops = harness::stat("rx_admission_drops");
    for flow in [&first, &second] {
        for i in 1..=32 {
            flow.send_at(flow.peer_next().wrapping_add(i * 2), &[0x5a]);
        }
    }
    assert_eq!(harness::stat("rx_admission_drops"), drops, "64 spans fit");
    first.sent();

    let third_seq = third.peer_next().wrapping_add(2);
    third.send_at(third_seq, &[0xa5]);
    let dropped = harness::stat("rx_admission_drops") - drops;
    let rejected_sack = third.sent().last().unwrap().sack.clone();

    // Visiting the largest holder lets it trim its own highest spans. Its
    // next SACK keeps the hole's nearest spans and omits the farthest one.
    // Ask for an ACK without filling the hole.
    let first_seq = first.peer_next();
    first.send_at(first_seq.wrapping_sub(1), &[0]);
    let sack = first.sent().last().unwrap().sack.clone();

    third.send_at(third_seq, &[0xa5]);
    third.send_at(third.peer_next(), &[1, 2]);
    let mut bytes = [0; 3];
    let third_read = tcp::tcp_recv(&third.id, &mut bytes);
    for flow in [&first, &second, &third] {
        tcp::tcp_close_connection(&flow.id, true, false).unwrap();
    }
    assert_eq!(dropped, 1);
    assert!(rejected_sack.is_empty());
    assert!(!sack.is_empty());
    assert!(sack
        .iter()
        .all(|&(_, end)| end.wrapping_sub(first_seq) <= 43));
    assert_eq!(third_read, Ok(3));
    assert_eq!(bytes, [1, 2, 0xa5]);
}

#[test]
fn tcp_concurrency_gap_holder_close_returns_requested_credit_once() {
    let _serial = harness::lock(5_490_000);
    let first = Flow::connect(43641);
    let second = Flow::connect(43642);
    let third = Flow::connect(43643);
    let fourth = Flow::connect(43644);
    let drops = || harness::stat("rx_admission_drops");
    let fill = |flow: &Flow| {
        for i in 1..=32 {
            flow.send_at(flow.peer_next().wrapping_add(i * 2), &[0x5a]);
        }
    };
    fill(&first);
    fill(&second);

    let before_request = drops();
    third.send_at(third.peer_next().wrapping_add(2), &[0x5a]);
    let requested = drops() - before_request;
    tcp::tcp_close_connection(&first.id, true, false).unwrap();

    let before_fill = drops();
    fill(&third);
    let refill_drops = drops() - before_fill;
    fourth.send_at(fourth.peer_next().wrapping_add(2), &[0x5a]);
    let at_capacity = drops() - before_fill;
    for flow in [&second, &third, &fourth] {
        tcp::tcp_close_connection(&flow.id, true, false).unwrap();
    }
    assert_eq!((requested, refill_drops, at_capacity), (1, 0, 1));
}

#[test]
fn shared_pressure_keeps_mmio_receive_moving() {
    let _serial = harness::lock(5_500_000);
    let mut cfg = Config::legacy(f::MAC | f::STATUS | f::ANY_LAYOUT);
    cfg.queue_max = 16;
    device::install(cfg);
    net_mmio::init().expect("fake virtio init");

    let gaps: Vec<_> = (40520..40523).map(Flow::connect).collect();
    let drops = harness::stat("rx_admission_drops");
    for flow in &gaps {
        for i in 1..=32 {
            deliver_to_tcp_at(flow, flow.peer_next().wrapping_add(i * 2), &[0x3c]);
            receive_dma();
        }
    }
    let gap_drops = harness::stat("rx_admission_drops") - drops;

    let slow: Vec<_> = (40523..40529).map(Flow::connect).collect();
    let packet = [0x5a; 64];
    for flow in &slow {
        for i in 0..96 {
            deliver_to_tcp_at(flow, flow.peer_next().wrapping_add(i * 64), &packet);
            receive_dma();
        }
    }
    let reader = Flow::connect(40529);
    deliver_to_tcp_at(&reader, reader.peer_next(), &packet);
    let replenished = receive_dma();
    let mut bytes = [0; 64];
    let read = tcp::tcp_recv(&reader.id, &mut bytes);
    for flow in slow.iter().chain(&gaps).chain([&reader]) {
        tcp::tcp_close_connection(&flow.id, true, false).unwrap();
    }
    assert!(!replenished, "the reader needed the copy pool to make progress");
    // Only the third holder runs once the budget fills, so the first two
    // keep their 64 spans until a later pass can service the trim request.
    assert_eq!((gap_drops, read, bytes), (32, Ok(64), packet));
}

#[test]
fn shared_pressure_keeps_a_fresh_writer_moving() {
    let _serial = harness::lock(5_600_000);
    let slow: Vec<_> = (40530..40550).map(Flow::connect).collect();
    let packet = [0x5a; 64];
    for flow in &slow {
        for _ in 0..64 {
            if tcp::tcp_sendmsg(&flow.id, &packet, false) == Err(crate::errno::EAGAIN) {
                break;
            }
        }
    }
    let writer = Flow::connect(40550);
    let ready = || {
        tcp::tcp_poll_events(&writer.id).unwrap() & crate::ipc::poll::events::POLLOUT as u16 != 0
    };
    let write = || tcp::tcp_sendmsg(&writer.id, &packet, false);
    let first = (ready(), write());
    let blocked = (ready(), write());
    writer.ack(writer.info().send_max);
    let after_ack = (ready(), write());
    for flow in slow.iter().chain([&writer]) {
        tcp::tcp_close_connection(&flow.id, true, false).unwrap();
    }
    assert_eq!(first, (true, Ok(64)));
    assert_eq!(blocked, (false, Err(crate::errno::EAGAIN)));
    assert_eq!(after_ack, (true, Ok(64)));
}

#[test]
fn blocking_send_retries_when_shared_backing_returns() {
    let _serial = harness::lock(5_300_000);
    let flow = Flow::connect(40506);
    let sk = Socket::new(2, 1, 6, SocketProto::Tcp(TcpSock::connected(flow.id))).unwrap();
    tcp::tcp_set_owner(&flow.id, std::sync::Arc::downgrade(&sk));
    let mut held = Vec::new();
    while let Ok(frame) = tcp::tcp_send_frame() {
        held.push(frame);
    }
    let held = std::rc::Rc::new(core::cell::RefCell::new(held));
    let release = held.clone();
    let before = sk.common.seq();
    let socket = sk.clone();
    crate::socket::wait::on_wait(move || {
        drop(release.borrow_mut().pop().unwrap());
        let retry = tcp::run_timers().expect("pressure arms a retry");
        harness::set_clock(retry);
        tcp::run_timers();
        assert_ne!(socket.common.seq(), before, "a shared release wakes the socket");
    });
    process::with_socket_fd(sk, || {
        let payload = [0x5a; 64];
        COPY_BYTES.set(0);
        assert_eq!(
            syscall::socket::sys_sendto(3, payload.as_ptr() as u64, payload.len() as u64, 0, 0, 0),
            SyscallResult::Ok(payload.len() as u64)
        );
        assert_eq!(COPY_BYTES.get(), payload.len());
        assert_eq!(
            syscall::socket::sys_sendto(3, payload.as_ptr() as u64, payload.len() as u64, 0x40, 0, 0),
            SyscallResult::Err(crate::errno::EAGAIN as u64)
        );
    });
}

#[test]
fn virtio_completion_at_output_release_sends_the_refused_segment() {
    use crate::net::tcp::concurrency_probe::{with_hook, Event};

    const PORT: u16 = 40580;
    let _serial = harness::lock(5_700_000);
    let flow = Flow::connect(PORT);
    let mut cfg = Config::legacy(f::MAC | f::STATUS | f::ANY_LAYOUT);
    cfg.queue_max = 16;
    device::install(cfg);
    net_mmio::init().expect("fake virtio init");
    device::with(|d| {
        d.hold_tx = true;
        d.suppress_notify = true;
    });
    WIRE.set(true);
    let frame = [0u8; 64];
    let mut filled = 0;
    while net_mmio::transmit(&frame).is_ok() {
        filled += 1;
        assert!(filled <= 16);
    }
    drain_device();
    tcp::drain_deferred_tx();
    let before = flow.info().send_max;
    let interrupted = std::rc::Rc::new(Cell::new(false));
    let submits = std::rc::Rc::new(Cell::new(0));
    with_hook(
        {
            let interrupted = interrupted.clone();
            move |event| {
                if event != Event::Submit(PORT) || interrupted.get() {
                    return;
                }
                // The write's own drive and the closing drive of its send
                // permit both find the ring full. The second is the last
                // output pass before a blocking writer sleeps.
                submits.set(submits.get() + 1);
                if submits.get() == 2 {
                    interrupted.set(true);
                    // Another CPU's receive pass ends meanwhile and takes the
                    // first refusal's retry request; its retry loses the claim.
                    std::thread::scope(|scope| {
                        scope.spawn(tcp::drain_deferred_tx).join().unwrap();
                    });
                    // The device completes the full ring while the owner
                    // submits. Its softirq runs when the output section ends.
                    crate::per_cpu::interrupt(|| {
                        device::with(|d| d.complete_tx(1, usize::MAX));
                        assert_ne!(net_mmio::reclaim_tx_completed(), 0);
                        tcp::drain_deferred_tx();
                    });
                }
            }
        },
        || flow.write(7),
    );
    let sent = flow.info().send_max;
    drain_device();
    device::with(|d| d.complete_tx(1, usize::MAX));
    net_mmio::reclaim_tx_completed();
    WIRE.set(false);
    tcp::tcp_close_connection(&flow.id, true, false).unwrap();
    assert!(interrupted.get());
    // That completion was the last one, so no later completion retries it.
    assert_eq!(sent, before.wrapping_add(7));
}
