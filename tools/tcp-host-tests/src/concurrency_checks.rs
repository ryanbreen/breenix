//! Drive TCP's production ownership boundaries with a scripted peer.

use crate::harness::{self, Flow, PEER_IP, PEER_PORT};
use crate::net::ipv4::Ipv4Packet;
use crate::net::tcp::concurrency_probe::{held, with_hook, Event, Lock};
use crate::net::tcp::{self, ConnectionId, TcpFlags, TcpState};
use crate::net::LOCAL_IP;
use crate::process::process::ProcessId;
use std::cell::Cell;
use std::rc::Rc;

fn abort(flow: &Flow) {
    tcp::tcp_close_connection(&flow.id, true, false).unwrap();
}

#[test]
fn tcp_concurrency_receive_at_owner_release_is_delivered_once() {
    let _clock = harness::lock(6_000_000);
    let flow = Flow::connect(43610);
    let independent = Flow::connect(43611);
    let seq = flow.peer_next();
    let reached = Rc::new(Cell::new(false));
    with_hook(
        {
            let reached = reached.clone();
            move |event| {
                if event != Event::LastDrain(43610) || reached.replace(true) {
                    return;
                }
                assert!(matches!(held().as_slice(), [Lock("state", _)]));
                // A producer on another CPU must return with both the queued
                // RX and the unrelated flow's completed receive while this
                // owner still holds state.
                std::thread::scope(|scope| {
                    scope
                        .spawn(|| {
                            flow.send_at(seq, b"once");
                            independent.send_at(independent.peer_next(), b"other");
                            assert_eq!(independent.read(5), 5);
                        })
                        .join()
                        .unwrap();
                });
            }
        },
        || flow.ack(flow.data_start),
    );
    assert!(reached.get());
    let mut bytes = [0; 4];
    assert_eq!(tcp::tcp_recv(&flow.id, &mut bytes), Ok(4));
    assert_eq!(&bytes, b"once");
    assert!(!tcp::tcp_has_data(&flow.id));
    abort(&flow);
    abort(&independent);
}

#[test]
fn tcp_concurrency_receive_during_read_snapshot_drains_before_copy() {
    let _clock = harness::lock(6_050_000);
    let flow = Flow::connect(43612);
    let seq = flow.peer_next();
    flow.send_at(seq, b"head");
    let tcp::ReceiveReady::Read(lease) = tcp::tcp_reserve_receive(&flow.id, 4, false, 0).unwrap()
    else {
        panic!("first segment was not ready");
    };
    let copied = with_hook(
        move |event| {
            if event == Event::ReceiveRead(43612) {
                assert!(matches!(held().as_slice(), [Lock("state", _)]));
                std::thread::scope(|scope| {
                    scope
                        .spawn(|| flow.send_at(seq.wrapping_add(4), b"tail"))
                        .join()
                        .unwrap();
                });
            }
        },
        || {
            lease.deliver(|offset, bytes| {
                assert_eq!((offset, bytes), (0, &b"head"[..]));
                assert_eq!(
                    tcp::tcp_snapshot(&flow.id).unwrap().rx_len,
                    8,
                    "RX queued under the reader still needs a worker pass"
                );
                Ok(())
            })
        },
    );
    assert_eq!(copied, Ok(4));
    let mut tail = [0; 4];
    assert_eq!(tcp::tcp_recv(&flow.id, &mut tail), Ok(4));
    assert_eq!(&tail, b"tail");
    assert!(!tcp::tcp_has_data(&flow.id));
    abort(&flow);
}

#[test]
fn tcp_concurrency_close_cancels_prepared_output_and_reuses_tuple() {
    let _clock = harness::lock(6_100_000);
    let flow = Flow::connect(43620);
    let independent = Flow::connect(43621);
    let retired = Rc::new(Cell::new(0));
    let replacement = Rc::new(Cell::new(None));
    let replaced = Rc::new(Cell::new(false));
    with_hook(
        {
            let (retired, replacement, replaced) =
                (retired.clone(), replacement.clone(), replaced.clone());
            move |event| match event {
                Event::Prepared(43620) if !replaced.replace(true) => {
                    assert!(held().is_empty(), "device submission under {:?}", held());
                    flow.send_at(flow.peer_next(), b"old RX");
                    assert!(
                        !tcp::tcp_has_data(&flow.id),
                        "RX bypassed the reserved TX handoff"
                    );
                    abort(&flow);
                    harness::take_sent(43620);
                    let fresh = Flow::connect(43620);
                    independent.send_at(independent.peer_next(), b"other");
                    assert_eq!(independent.read(5), 5);
                    replacement.set(Some(fresh));
                }
                Event::Retired(43620) => retired.set(retired.get() + 1),
                _ => {}
            }
        },
        || flow.write(7),
    );
    let fresh = replacement.take().expect("old output was prepared");
    assert_eq!(retired.get(), 1);
    assert!(
        harness::data(&fresh.sent()).is_empty(),
        "old data left on reused tuple"
    );
    assert!(!tcp::tcp_has_data(&fresh.id));
    fresh.send_at(fresh.peer_next(), b"new RX");
    let mut bytes = [0; 6];
    assert_eq!(tcp::tcp_recv(&fresh.id, &mut bytes), Ok(6));
    assert_eq!(&bytes, b"new RX");
    assert!(!tcp::tcp_has_data(&fresh.id));
    abort(&fresh);
    abort(&independent);
}

fn listener(port: u16) -> tcp::ListenerId {
    tcp::tcp_listen(
        LOCAL_IP,
        port,
        1,
        ProcessId(1),
        false,
        64,
        tcp::DEFAULT_RCVBUF,
        None,
    )
    .unwrap()
}

fn deliver(child: &ConnectionId, seq: u32, ack: u32, flags: TcpFlags) {
    let wire = tcp::build_tcp_packet_with_checksum(
        child.remote_ip,
        child.local_ip,
        child.remote_port,
        child.local_port,
        seq,
        ack,
        flags,
        u16::MAX,
        &[],
    );
    let ip = Ipv4Packet {
        src_ip: child.remote_ip,
        dst_ip: child.local_ip,
        payload: &wire,
    };
    tcp::handle_tcp(&ip, wire.as_slice());
}

#[test]
fn tcp_concurrency_listener_close_during_ready_publication_releases_child() {
    let _clock = harness::lock(6_200_000);
    let port = 43630;
    let old = listener(port);
    let child = ConnectionId {
        local_ip: LOCAL_IP,
        local_port: port,
        remote_ip: PEER_IP,
        remote_port: PEER_PORT,
    };
    deliver(&child, 10, 0, TcpFlags::syn());
    let snapshot = tcp::tcp_snapshot(&child).unwrap();
    assert_eq!((snapshot.rx_publish_ns, snapshot.rx_len), (0, 0));
    let ack = snapshot.send_next;
    let retired = Rc::new(Cell::new(0));
    with_hook(
        {
            let retired = retired.clone();
            move |event| match event {
                Event::ChildReady(43630) => {
                    assert!(held().is_empty(), "listener publication under {:?}", held());
                    tcp::tcp_unlisten(old);
                }
                Event::Retired(43630) => retired.set(retired.get() + 1),
                _ => {}
            }
        },
        || deliver(&child, 11, ack, TcpFlags::ack()),
    );
    assert_eq!(retired.get(), 1);
    assert_eq!(tcp::tcp_get_state(&child), None);
    assert_eq!(tcp::tcp_pending_accept_depth(old), 0);
    assert_eq!(tcp::tcp_accept(old), None);
    let new = listener(port);
    deliver(&child, 20, 0, TcpFlags::syn());
    let ack = tcp::tcp_sender_info(&child).unwrap().send_next;
    deliver(&child, 21, ack, TcpFlags::ack());
    assert_eq!(tcp::tcp_pending_accept_depth(new), 1);
    assert_eq!(tcp::tcp_accept(new), Some(child));
    assert_eq!(tcp::tcp_get_state(&child), Some(TcpState::Established));
    tcp::tcp_close_connection(&child, true, false).unwrap();
    tcp::tcp_unlisten(new);
}

#[test]
fn dev86_in_order_burst_does_not_overflow_dispatch_or_create_slot_loss() {
    const SEGMENT: usize = 512;
    const PORT: u16 = 43650;
    const SEGMENTS: usize = 66;

    let _clock = harness::lock(6_300_000);
    let flow = Flow::connect_sack(PORT);
    let start = flow.peer_next();
    let before_dispatch = harness::stat("rx_backlog_dispatch_drops");
    let before_slots = harness::stat("rx_slot_drops");
    let submitted = Rc::new(Cell::new(false));
    with_hook(
        {
            let submitted = submitted.clone();
            move |event| {
                if event == Event::Submit(PORT) && !submitted.replace(true) {
                    for i in 0..33 {
                        let offset = (i * SEGMENT) as u32;
                        flow.send_at(start.wrapping_add(offset), &[i as u8; SEGMENT]);
                    }
                }
            }
        },
        || flow.write(7),
    );
    assert!(submitted.get());
    let received_on_release = tcp::tcp_snapshot(&flow.id).unwrap().rx_len;
    for i in 33..SEGMENTS {
        let offset = (i * SEGMENT) as u32;
        flow.send_at(start.wrapping_add(offset), &[i as u8; SEGMENT]);
    }
    let dispatch_loss = harness::stat("rx_backlog_dispatch_drops") - before_dispatch;
    let slot_loss = harness::stat("rx_slot_drops") - before_slots;
    let mut received = vec![0; SEGMENTS * SEGMENT];
    let mut read = 0;
    while let Ok(len) = tcp::tcp_recv(&flow.id, &mut received[read..]) {
        if len == 0 {
            break;
        }
        read += len;
    }
    abort(&flow);
    assert_eq!(
        (dispatch_loss, slot_loss, received_on_release, read),
        (0, 0, 33 * SEGMENT, received.len()),
        "the releasing output owner drains the burst without opening a hole"
    );
    for (i, segment) in received.chunks_exact(SEGMENT).enumerate() {
        assert!(segment.iter().all(|&byte| byte == i as u8));
    }
}

#[test]
fn dev86_in_order_burst_uses_window_on_wire_before_submit_returns() {
    const PORT: u16 = 43653;
    const SEGMENT: usize = harness::SMSS as usize;
    const SEGMENTS: usize = 33;

    let _clock = harness::lock(6_350_000);
    let mut flow = Flow::connect(PORT);
    let capacity = tcp::DEFAULT_RCVBUF / 2;
    for offset in (0..capacity).step_by(SEGMENT) {
        flow.send((capacity - offset).min(SEGMENT));
    }
    let closed = flow.sent().pop().unwrap();
    let start = flow.peer_next();
    assert_eq!((closed.ack, closed.window), (start, 0));

    let before_dispatch = harness::stat("rx_backlog_dispatch_drops");
    let seen = Rc::new(Cell::new(false));
    with_hook(
        {
            let seen = seen.clone();
            move |event| {
                if event != Event::WireOutput(PORT) || seen.replace(true) {
                    return;
                }
                let update = flow.sent().pop().unwrap();
                assert_eq!(update.ack, start);
                assert!(usize::from(update.window) >= SEGMENTS * SEGMENT);
                for i in 0..SEGMENTS {
                    flow.send_at(
                        start.wrapping_add((i * SEGMENT) as u32),
                        &[i as u8; SEGMENT],
                    );
                }
            }
        },
        || assert_eq!(flow.read(capacity), capacity),
    );
    assert!(seen.get());
    let dispatch_drops = harness::stat("rx_backlog_dispatch_drops") - before_dispatch;
    let mut received = vec![0; SEGMENTS * SEGMENT];
    let read = tcp::tcp_recv(&flow.id, &mut received);
    abort(&flow);
    assert_eq!((dispatch_drops, read), (0, Ok(received.len())));
    for (i, segment) in received.chunks_exact(SEGMENT).enumerate() {
        assert!(segment.iter().all(|&byte| byte == i as u8));
    }
}

#[test]
fn dev86_close_during_submission_retires_only_after_publication() {
    const PORT: u16 = 43651;
    let _clock = harness::lock(6_400_000);
    let flow = Flow::connect(PORT);
    let retired = Rc::new(Cell::new(0));
    let closed_while_publishing = Rc::new(Cell::new(None));
    with_hook(
        {
            let retired = retired.clone();
            let closed_while_publishing = closed_while_publishing.clone();
            move |event| match event {
                Event::Submit(PORT) if closed_while_publishing.get().is_none() => {
                    assert!(held().is_empty());
                    abort(&flow);
                    closed_while_publishing.set(Some(retired.get()));
                }
                Event::Retired(PORT) => retired.set(retired.get() + 1),
                _ => {}
            }
        },
        || flow.write(7),
    );
    assert_eq!(closed_while_publishing.get(), Some(0));
    assert_eq!(retired.get(), 1);
    assert_eq!(harness::data(&flow.sent()), [(flow.data_start, 7)]);
    let replacement = Flow::connect(PORT);
    assert!(!tcp::tcp_has_data(&replacement.id));
    abort(&replacement);
}

#[test]
fn dev87_output_owner_cannot_be_preempted_while_submitting() {
    const PORT: u16 = 43660;
    let _clock = harness::lock(6_700_000);
    let flow = Flow::connect(PORT);
    let preemptible = Rc::new(Cell::new(None));
    with_hook(
        {
            let preemptible = preemptible.clone();
            move |event| {
                if event == Event::Submit(PORT) && preemptible.get().is_none() {
                    preemptible.set(Some(crate::per_cpu::preemptible()));
                }
            }
        },
        || flow.write(2 * harness::SMSS as usize),
    );
    abort(&flow);
    // A preempted owner would leave arrivals queued behind its flag.
    assert_eq!(preemptible.get(), Some(false));
}

#[test]
fn dev87_ack_interrupt_during_submission_runs_after_the_owner_releases() {
    const PORT: u16 = 43661;
    let _clock = harness::lock(6_750_000);
    let flow = Flow::connect(PORT);
    let submitting = Rc::new(Cell::new(false));
    let ran_during_submission = Rc::new(Cell::new(None));
    with_hook(
        {
            let submitting = submitting.clone();
            let ran = ran_during_submission.clone();
            move |event| {
                if event != Event::Submit(PORT) || submitting.get() || ran.get().is_some() {
                    return;
                }
                submitting.set(true);
                let during = submitting.clone();
                let ran = ran.clone();
                // The peer's ACK of the first segment interrupts the owner.
                crate::per_cpu::interrupt(move || {
                    ran.set(Some(during.get()));
                    flow.ack(flow.at(1));
                });
                submitting.set(false);
            }
        },
        || flow.write(4 * harness::SMSS as usize),
    );
    let acknowledged = flow.info().send_unack;
    abort(&flow);
    // The ACK waits for the release instead of running on top of the
    // submission, and the release runs it before the write returns.
    assert_eq!(
        (ran_during_submission.get(), acknowledged),
        (Some(false), flow.at(1))
    );
}

#[test]
fn completion_on_another_cpu_during_a_refused_run_sends_the_output() {
    const PORT: u16 = 43670;
    let _clock = harness::lock(6_800_000);
    let flow = Flow::connect(PORT);
    tcp::drain_deferred_tx();
    let completed = Rc::new(Cell::new(false));
    let releases = Rc::new(Cell::new(0));
    with_hook(
        {
            let completed = completed.clone();
            move |event| match event {
                Event::Submit(PORT) if !completed.get() => harness::refuse_output(true),
                // The write's own drive and the closing drive of its send
                // permit both find the device full. The second is the last
                // output pass before a blocking writer sleeps.
                Event::Releasing(PORT) if !completed.get() => {
                    releases.set(releases.get() + 1);
                    if releases.get() != 2 {
                        return;
                    }
                    completed.set(true);
                    // The device returns its descriptors on another CPU
                    // after the refusal, while this owner holds the claim.
                    std::thread::scope(|scope| {
                        scope
                            .spawn(|| {
                                harness::refuse_output(false);
                                tcp::drain_deferred_tx();
                            })
                            .join()
                            .unwrap();
                    });
                }
                _ => {}
            }
        },
        || flow.write(7),
    );
    assert!(completed.get());
    let sent = harness::data(&flow.sent());
    abort(&flow);
    // The room came back with no completion left to come, so a write that
    // waits for the next one waits for the retransmission timer instead.
    assert_eq!(sent, [(flow.data_start, 7)]);
}

#[test]
fn arrival_that_loses_its_claim_at_release_is_received_before_preemption() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    const PORT: u16 = 43671;
    let _clock = harness::lock(6_850_000);
    let flow = Flow::connect(PORT);
    let seq = flow.peer_next();
    tcp::drain_deferred_tx();
    let drained = || harness::stat("rx_backlog_wait");
    let before = drained();
    let contended = Arc::new(AtomicBool::new(false));
    let go = Arc::new(AtomicBool::new(false));
    let submitted = Rc::new(Cell::new(false));
    let arrival = Rc::new(core::cell::RefCell::new(None));
    let at_preemption = Rc::new(Cell::new(None));
    with_hook(
        {
            let submitted = submitted.clone();
            let arrival = arrival.clone();
            let at_preemption = at_preemption.clone();
            move |event| match event {
                Event::Submit(PORT) => submitted.set(true),
                // The owner's last state pass of its run: the arrival on
                // another CPU finds state busy, and enters the backlog only
                // after that pass found it empty.
                Event::LastDrain(PORT) if submitted.get() && !contended.load(Ordering::SeqCst) => {
                    let (signal, go) = (contended.clone(), go.clone());
                    *arrival.borrow_mut() = Some(std::thread::spawn(move || {
                        with_hook(
                            move |event| {
                                if event == Event::Contended(PORT) {
                                    signal.store(true, Ordering::SeqCst);
                                    while !go.load(Ordering::SeqCst) {
                                        std::hint::spin_loop();
                                    }
                                }
                            },
                            || flow.send_at(seq, b"late"),
                        );
                    }));
                    while !contended.load(Ordering::SeqCst) {
                        std::hint::spin_loop();
                    }
                }
                Event::Releasing(PORT) => {
                    let Some(arrival) = arrival.borrow_mut().take() else {
                        return;
                    };
                    // Its output claim is lost to this owner.
                    go.store(true, Ordering::SeqCst);
                    arrival.join().unwrap();
                    let at_preemption = at_preemption.clone();
                    crate::per_cpu::at_next_preemption_point(move || {
                        at_preemption.set(Some(drained() - before));
                    });
                }
                _ => {}
            }
        },
        || flow.write(7),
    );
    let mut bytes = [0; 4];
    let read = tcp::tcp_recv(&flow.id, &mut bytes);
    abort(&flow);
    // A switch at the first preemptible point would otherwise leave the
    // segment queued with no owner and no worker until this thread runs.
    assert_eq!(
        (at_preemption.get(), read, &bytes),
        (Some(1), Ok(4), b"late")
    );
}

#[test]
fn contended_in_order_arrival_uses_its_progress_frame_under_copy_pool_pressure() {
    const PORT: u16 = 43672;
    const SEGMENT: [u8; 64] = [0x77; 64];
    let _clock = harness::lock(6_900_000);
    let flow = Flow::connect(PORT);
    let holders: Vec<_> = (43673..43677).map(Flow::connect).collect();
    let pool_drops = || harness::stat("rx_frame_pool_drops");
    let before_fill = pool_drops();
    // Four other connections are sent 384 small segments they do not
    // read, more than the 224 shared copy frames.
    for holder in &holders {
        for i in 0..96 {
            holder.send_at(holder.peer_next().wrapping_add(i * 64), &[0x5a; 64]);
        }
    }
    let exhausted = pool_drops() > before_fill;
    let start = flow.peer_next();
    let before = pool_drops();
    let arrived = Rc::new(Cell::new(false));
    with_hook(
        {
            let arrived = arrived.clone();
            move |event| {
                // The next in-order segment arrives while a submission owns
                // the dispatch, so it takes the contended path.
                if event == Event::Submit(PORT) && !arrived.replace(true) {
                    flow.send_at(start, &SEGMENT);
                }
            }
        },
        || flow.write(7),
    );
    let drops = pool_drops() - before;
    let mut bytes = [0; 64];
    let read = tcp::tcp_recv(&flow.id, &mut bytes);
    for flow in holders.iter().chain([&flow]) {
        abort(flow);
    }
    assert!(exhausted && arrived.get());
    assert_eq!((drops, read, bytes), (0, Ok(64), SEGMENT));
}
