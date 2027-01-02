use crate::addr::*;
use crate::object::*;
use crate::proto::UnixSock;
fn sk(kind: u16) -> std::sync::Arc<Socket> {
    Socket::new(1, kind, 0, SocketProto::Unix(UnixSock::new(kind))).unwrap()
}
fn send(sk: &std::sync::Arc<Socket>, data: &[u8]) -> Result<usize, i32> {
    sk.ops().sendmsg(
        sk,
        &mut SendMsg {
            data,
            dest: None,
            flags: 0,
            nonblock: true,
            rights: Vec::new(),
            cred: caller_ucred(),
        },
    )
}
fn receive(sk: &std::sync::Arc<Socket>, cap: usize, flags: u32) -> Result<RecvMsg, i32> {
    let mut msg = RecvMsg {
        cap,
        data: Vec::new(),
        flags,
        nonblock: true,
        out_flags: 0,
        from: None,
        rights: Vec::new(), cred: None,
    };
    sk.ops().recvmsg(sk, &mut msg)?;
    Ok(msg)
}
fn pair(kind: u16) -> (std::sync::Arc<Socket>, std::sync::Arc<Socket>) {
    UnixSock::new_pair(kind, caller_ucred()).unwrap()
}
#[test]
fn root_only_endpoint_checks_each_send_after_uid_drop() {
    const OPTION: i32=0x4252_0001;
    for kind in [1,2,5] {
        let (a,b)=pair(kind);
        assert_eq!(send(&a,b"ordinary"),Ok(8));
        assert_eq!(receive(&b,64,0).unwrap().data,b"ordinary");
        set_effective_uid(0);
        for size in 0..4 {
            assert_eq!(b.ops().setsockopt(&b,1,OPTION,&[1,0,0,0][..size]),Err(22));
        }
        assert_eq!(b.ops().setsockopt(&b,1,OPTION,&1i32.to_ne_bytes()),Ok(()));
        assert_eq!(send(&a,b"root"),Ok(4));
        assert_eq!(receive(&b,64,0).unwrap().data,b"root");
        set_effective_uid(1000);
        assert_eq!(send(&a,b"BAD"),Err(1));
        assert!(matches!(receive(&b,64,0),Err(11)),"denied bytes reached queue");
        assert_eq!(b.ops().setsockopt(&b,1,OPTION,&0i32.to_ne_bytes()),Err(1));
        assert_eq!(send(&b,b"reply"),Ok(5));
        assert_eq!(receive(&a,64,0).unwrap().data,b"reply");
        set_effective_uid(0);
        let mut option=OptBuf {bytes:[0;16],len:0};
        b.ops().getsockopt(&b,1,OPTION,&mut option).unwrap();
        assert_eq!(option.len,4);
        assert_eq!(&option.bytes[..4],&1i32.to_ne_bytes());
        assert_eq!(send(&a,b"recovery"),Ok(8));
        assert_eq!(receive(&b,64,0).unwrap().data,b"recovery");
        set_effective_uid(2);
    }
}
/// What Linux gives: a stream's read that tells who sent ends where the sender changes.
#[test]
fn a_read_that_tells_who_sent_ends_where_the_sender_changes() {
    let (a, b) = pair(1);
    let option = |on: i32| b.ops().setsockopt(&b, 1, 16, &on.to_ne_bytes());
    for (passes, reads) in [(1, &[1, 2, 1][..]), (0, &[4])] {
        option(passes).unwrap();
        for user in [2, 5, 5, 2] {
            set_effective_uid(user);
            send(&a, b"x").unwrap();
        }
        for &length in reads {
            // MSG_WAITALL does not read on either.
            let got = receive(&b, 4, if passes == 1 { 0x100 } else { 0 }).unwrap();
            assert_eq!(got.data.len(), length);
        }
        assert!(matches!(receive(&b, 4, 0), Err(11)));
    }
    set_effective_uid(2);
}
#[test]
fn bidirectional_stream_and_record_socketpairs() {
    for kind in [1, 2, 5] {
        let (a, b) = pair(kind);
        assert_eq!(send(&a, b"ping"), Ok(4));
        assert_eq!(receive(&b, 64, 0).unwrap().data, b"ping");
        assert_eq!(send(&b, b"pong"), Ok(4));
        assert_eq!(receive(&a, 64, 0).unwrap().data, b"pong");
    }
}
#[test]
fn dup_references_delay_eof_and_epipe() {
    let (a, b) = pair(1);
    let dup = b.clone();
    drop(b);
    assert_eq!(send(&a, b"x"), Ok(1));
    assert_eq!(receive(&dup, 1, 0).unwrap().data, b"x");
    drop(dup);
    assert_eq!(send(&a, b"x"), Err(32));
    assert_eq!(receive(&a, 64, 0).unwrap().data, b"");
}
#[test]
fn records_and_truncation() {
    for kind in [2, 5] {
        let (a, b) = pair(kind);
        send(&a, b"abcdef").unwrap();
        send(&a, b"ghi").unwrap();
        let m = receive(&b, 3, 2).unwrap();
        assert_eq!(m.data, b"abc");
        assert_eq!(m.out_flags, 32);
        let m = receive(&b, 8, 0).unwrap();
        assert_eq!(m.data, b"abcdef");
        assert_eq!(receive(&b, 8, 0).unwrap().data, b"ghi");
    }
}
#[test]
fn stream_peek_does_not_consume() {
    let (a, b) = pair(1);
    send(&a, b"abcdef").unwrap();
    assert_eq!(receive(&b, 3, 2).unwrap().data, b"abc");
    assert_eq!(receive(&b, 8, 0).unwrap().data, b"abcdef");
}
#[test]
fn empty_datagrams_are_readable_and_consumed() {
    let (a, b) = pair(2);
    assert_eq!(send(&a, b""), Ok(0));
    assert_eq!(b.ops().poll(&b) & 1, 1);
    assert_eq!(receive(&b, 8, 0).unwrap().data, b"");
    assert_eq!(b.ops().poll(&b) & 1, 0);
}
#[test]
fn named_connect_accept_and_credentials() {
    let l = sk(1);
    let name = SockAddr::Unix(UnixName::Abstract(b"proto-listen".to_vec()));
    l.ops().bind(&l, &name).unwrap();
    l.ops().listen(&l, 0).unwrap();
    let c = sk(1);
    c.ops().connect(&c, &name, true).unwrap();
    let (s, from) = l.ops().accept(&l, true).unwrap();
    assert_eq!(from, SockAddr::Unix(UnixName::Unnamed));
    assert_eq!(c.ops().peer_name(&c).unwrap(), name);
    assert_eq!(s.ops().local_name(&s), name);
    assert_eq!(s.ops().try_local_name(&s), Ok(name.clone()));
    send(&c, b"ok").unwrap();
    assert_eq!(receive(&s, 4, 0).unwrap().data, b"ok");
    let mut out = OptBuf {
        bytes: [0; 16],
        len: 0,
    };
    s.ops().getsockopt(&s, 1, 17, &mut out).unwrap();
    assert_eq!(out.len, 12);
    assert_eq!(u32::from_ne_bytes(out.bytes[..4].try_into().unwrap()), 1);
}
#[test]
fn refusal_and_protocol_mismatch() {
    let l = sk(1);
    let name = SockAddr::Unix(UnixName::Abstract(b"proto-refuse".to_vec()));
    l.ops().bind(&l, &name).unwrap();
    assert_eq!(sk(1).ops().connect(&sk(1), &name, true), Err(111));
    let d = sk(2);
    let name = SockAddr::Unix(UnixName::Abstract(b"proto-dg".to_vec()));
    d.ops().bind(&d, &name).unwrap();
    let c = sk(1);
    assert_eq!(c.ops().connect(&c, &name, true), Err(91));
}
#[test]
fn queue_full_and_read_frees_space() {
    let (a, b) = pair(1);
    assert_eq!(send(&a, &vec![0; 65536]), Ok(65536));
    assert_eq!(send(&a, b"x"), Err(11));
    receive(&b, 1, 0).unwrap();
    assert_eq!(send(&a, b"x"), Ok(1));
}
#[test]
fn shutdown_half_close_wakes_eof() {
    let (a, b) = pair(1);
    a.ops().shutdown(&a, 1).unwrap();
    assert_eq!(send(&a, b"x"), Err(32));
    assert_eq!(receive(&b, 1, 0).unwrap().data, b"");
    assert_eq!(b.ops().poll(&b) & 0x2001, 0x2001);
    assert_eq!(send(&b, b"y"), Ok(1));
    assert_eq!(receive(&a, 8, 0).unwrap().data, b"y");
}

#[test]
fn stream_reads_and_peeks_coalesce_writes() {
    let (a, b) = pair(1);
    send(&a, b"abc").unwrap();
    send(&a, b"def").unwrap();
    assert_eq!(receive(&b, 6, 2).unwrap().data, b"abcdef");
    assert_eq!(receive(&b, 6, 0).unwrap().data, b"abcdef");
}

#[test]
fn closing_peer_interrupts_a_blocked_full_send() {
    let (a, b) = pair(1);
    send(&a, &vec![0; 65536]).unwrap();
    let sender = a.clone();
    let task = std::thread::spawn(move || {
        sender.ops().sendmsg(
            &sender,
            &mut SendMsg {
                data: b"x",
                dest: None,
                flags: 0,
                nonblock: false,
                rights: Vec::new(),
                cred: caller_ucred(),
            },
        )
    });
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
    while !a.common.waiting.load(std::sync::atomic::Ordering::Acquire) {
        assert!(
            std::time::Instant::now() < deadline,
            "sender did not reach a full-queue wait"
        );
        std::thread::yield_now();
    }
    drop(b);
    assert_eq!(task.join().unwrap(), Err(32));
}

#[test]
fn ancillary_rights_are_peeked_and_transferred_once() {
    let (a, b) = pair(1);
    let file = std::sync::Arc::new(());
    send(&a, b"abc").unwrap();
    let mut msg = SendMsg {
        data: b"F",
        dest: None,
        flags: 0,
        nonblock: true,
        rights: vec![crate::ipc::fd::FileDescriptor {
            kind: crate::ipc::fd::FdKind::File(file.clone()),
        }],
        cred: caller_ucred(),
    };
    assert_eq!(a.ops().sendmsg(&a, &mut msg), Ok(1));
    assert!(msg.rights.is_empty());
    send(&a, b"xyz").unwrap();
    let peek = receive(&b, 16, 2).unwrap();
    assert_eq!(peek.data, b"abcF");
    assert_eq!(peek.rights.len(), 1);
    drop(peek);
    let got = receive(&b, 16, 0).unwrap();
    assert_eq!(got.data, b"abcF");
    assert_eq!(got.rights.len(), 1);
    assert_eq!(std::sync::Arc::strong_count(&file), 2);
    assert_eq!(receive(&b, 16, 0).unwrap().data, b"xyz");
    drop(got);
    assert_eq!(std::sync::Arc::strong_count(&file), 1);
}
#[test]
fn waitall_collects_a_split_stream() {
    let (a, b) = pair(1);
    let sender = a.clone();
    let task = std::thread::spawn(move || {
        send(&sender, b"abc").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(15));
        send(&sender, b"defgh").unwrap();
    });
    let mut msg = RecvMsg {
        cap: 8,
        data: Vec::new(),
        flags: 0x100,
        nonblock: false,
        out_flags: 0,
        from: None,
        rights: Vec::new(), cred: None,
    };
    assert_eq!(b.ops().recvmsg(&b, &mut msg), Ok(8));
    assert_eq!(msg.data, b"abcdefgh");
    task.join().unwrap();
}
#[test]
fn connected_datagram_reports_peer_closure() {
    let (a, b) = pair(2);
    drop(b);
    assert_eq!(send(&a, b"x"), Err(111));
}

#[test]
fn unconnected_errors_and_poll_match_linux() {
    for kind in [1, 5] {
        let a = sk(kind);
        assert_eq!(send(&a, b"x"), Err(107));
        assert_eq!(a.ops().poll(&a) & 0x14, 0x14);
        let mut msg = SendMsg {
            data: b"x",
            dest: Some(SockAddr::Unix(UnixName::Unnamed)),
            flags: 0,
            nonblock: true,
            rights: Vec::new(),
            cred: caller_ucred(),
        };
        assert_eq!(a.ops().sendmsg(&a, &mut msg), Err(95));
    }
    let d = sk(2);
    assert!(matches!(d.ops().accept(&d, true), Err(95)));
}
#[test]
fn read_shutdown_preserves_queued_bytes_and_rejects_new_writes() {
    for kind in [1, 2, 5] {
        let (a, b) = pair(kind);
        send(&a, b"before").unwrap();
        b.ops().shutdown(&b, 0).unwrap();
        assert_eq!(send(&a, b"after"), Err(32));
        assert_eq!(receive(&b, 64, 0).unwrap().data, b"before");
        assert_eq!(receive(&b, 64, 0).unwrap().data, b"");
    }
}
#[test]
fn close_with_unread_bytes_resets_peer_then_returns_eof() {
    let (a, b) = pair(1);
    send(&a, b"unread").unwrap();
    drop(b);
    assert!(matches!(receive(&a, 64, 0), Err(104)));
    assert_eq!(receive(&a, 64, 0).unwrap().data, b"");
}
#[test]
fn listener_close_resets_pending_connections() {
    let l = sk(1);
    let name = SockAddr::Unix(UnixName::Abstract(b"reset-pending".to_vec()));
    l.ops().bind(&l, &name).unwrap();
    l.ops().listen(&l, 1).unwrap();
    let c = sk(1);
    c.ops().connect(&c, &name, true).unwrap();
    drop(l);
    assert!(matches!(receive(&c, 1, 0), Err(104)));
}
/// Defect: shutdown(2) of a listening socket was ENOTCONN, and another thread's accept
/// slept on. As on Linux it ends with EINVAL, those that wait are accepted first, and
/// nobody else connects.
#[test]
fn a_shutdown_ends_the_accept_of_another_thread() {
    use std::sync::atomic::Ordering::Acquire;
    for (how, name, polled) in [(0, b"shut-rd", 0x2001), (2, b"shut-rw", 0x2011)] {
        let name = SockAddr::Unix(UnixName::Abstract(name.to_vec()));
        let server = sk(1);
        server.ops().bind(&server, &name).unwrap();
        assert_eq!(server.ops().shutdown(&server, how), Err(107), "it does not listen yet");
        server.ops().listen(&server, 5).unwrap();
        let sleeper = server.clone();
        let task = std::thread::spawn(move || sleeper.ops().accept(&sleeper, false).map(|_| ()));
        while !server.common.waiting.load(Acquire) {
            std::thread::yield_now();
        }
        // Nobody who accepts minds that it writes no more.
        server.ops().shutdown(&server, 1).unwrap();
        assert_eq!(server.ops().poll(&server), 0);
        server.ops().shutdown(&server, how).unwrap();
        assert_eq!(task.join().unwrap(), Err(22));
        assert_eq!(server.ops().poll(&server), 0x2011);
        assert_eq!(server.ops().accept(&server, true).err(), Some(11));
        assert_eq!(sk(1).ops().connect(&sk(1), &name, true), Err(111));

        let server = sk(1);
        let name = SockAddr::Unix(UnixName::Abstract(vec![how + b'0']));
        server.ops().bind(&server, &name).unwrap();
        server.ops().listen(&server, 5).unwrap();
        let client = sk(1);
        client.ops().connect(&client, &name, true).unwrap();
        server.ops().shutdown(&server, how).unwrap();
        assert!(server.ops().accept(&server, false).is_ok());
        assert_eq!(server.ops().accept(&server, false).err(), Some(22));
        assert_eq!(server.ops().poll(&server), polled);
    }
}
#[test]
fn datagram_nonblocking_sender_gets_space_and_close_notifications() {
    let (a, b) = pair(2);
    send(&a, &vec![0; 65504]).unwrap();
    send(&a, &vec![0; 32]).unwrap();
    assert_eq!(send(&a, b"x"), Err(11));
    let before = a.common.seq.load(std::sync::atomic::Ordering::Acquire);
    receive(&b, 65536, 0).unwrap();
    assert!(a.common.seq.load(std::sync::atomic::Ordering::Acquire) > before);
    assert_eq!(a.ops().poll(&a) & 4, 4);
    drop(b);
    assert_eq!(a.ops().poll(&a) & 12, 12);
}
#[test]
fn blocking_stream_send_finishes_after_reader_frees_space() {
    let (a, b) = pair(1);
    let sender = a.clone();
    let task = std::thread::spawn(move || {
        sender.ops().sendmsg(
            &sender,
            &mut SendMsg {
                data: &vec![42; 140000],
                dest: None,
                flags: 0,
                nonblock: false,
                rights: Vec::new(),
                cred: caller_ucred(),
            },
        )
    });
    let mut count = 0;
    while count < 140000 {
        let mut msg = RecvMsg {
            cap: 40000,
            data: Vec::new(),
            flags: 0,
            nonblock: false,
            out_flags: 0,
            from: None,
            rights: Vec::new(), cred: None,
        };
        b.ops().recvmsg(&b, &mut msg).unwrap();
        assert!(msg.data.iter().all(|b| *b == 42));
        count += msg.data.len();
    }
    assert_eq!(task.join().unwrap(), Ok(140000));
}
#[test]
fn self_connect_and_competing_connects_do_not_overwrite_peer() {
    let l = sk(1);
    let name = SockAddr::Unix(UnixName::Abstract(b"self-connect".to_vec()));
    l.ops().bind(&l, &name).unwrap();
    l.ops().listen(&l, 8).unwrap();
    assert_eq!(l.ops().connect(&l, &name, true), Err(22));
    let c = sk(1);
    let mut tasks = Vec::new();
    for _ in 0..2 {
        let c = c.clone();
        let name = name.clone();
        tasks.push(std::thread::spawn(move || c.ops().connect(&c, &name, true)));
    }
    let mut results: Vec<_> = tasks.into_iter().map(|t| t.join().unwrap()).collect();
    results.sort();
    assert_eq!(results, vec![Ok(()), Err(106)]);
    assert!(l.ops().accept(&l, true).is_ok());
    assert!(matches!(l.ops().accept(&l, true), Err(11)));
}
#[test]
fn datagram_connect_rejects_receiver_connected_elsewhere() {
    let (a, b) = pair(2);
    let name = SockAddr::Unix(UnixName::Abstract(b"dgram-exclusive".to_vec()));
    b.ops().bind(&b, &name).unwrap();
    let c = sk(2);
    assert_eq!(c.ops().connect(&c, &name, true), Err(1));
    assert_eq!(send(&a, b"ok"), Ok(2));
}
#[test]
fn credentials_and_unnamed_datagram_source_match_linux() {
    let l = sk(1);
    let name = SockAddr::Unix(UnixName::Abstract(b"listen-cred".to_vec()));
    l.ops().bind(&l, &name).unwrap();
    l.ops().listen(&l, 1).unwrap();
    let mut out = OptBuf {
        bytes: [0; 16],
        len: 0,
    };
    l.ops().getsockopt(&l, 1, 17, &mut out).unwrap();
    assert_eq!(u32::from_ne_bytes(out.bytes[..4].try_into().unwrap()), 1);
    let (a, b) = pair(2);
    send(&a, b"x").unwrap();
    assert_eq!(receive(&b, 1, 0).unwrap().from, None);
}
#[test]
fn rights_graph_rejects_depth_growth_from_either_end() {
    use crate::ipc::fd::{FdKind, FileDescriptor};
    use crate::unix_msg::UnixMsg;
    let nodes: Vec<_> = (0..6).map(|_| sk(2)).collect();
    let mut messages = Vec::new();
    for i in 0..4 {
        let mut m = UnixMsg::new(
            b"x",
            vec![FileDescriptor {
                kind: FdKind::Socket(nodes[i + 1].clone()),
            }],
            caller_ucred(),
            UnixName::Unnamed,
        )
        .unwrap();
        m.register_rights(std::sync::Arc::as_ptr(&nodes[i]) as usize)
            .unwrap();
        messages.push(m);
    }
    let mut m = UnixMsg::new(
        b"x",
        vec![FileDescriptor {
            kind: FdKind::Socket(nodes[5].clone()),
        }],
        caller_ucred(),
        UnixName::Unnamed,
    )
    .unwrap();
    assert_eq!(
        m.register_rights(std::sync::Arc::as_ptr(&nodes[4]) as usize),
        Err(109)
    );
    drop(messages);
    m.register_rights(std::sync::Arc::as_ptr(&nodes[4]) as usize)
        .unwrap();
}

/// Send `rights` with `data` over `from`.
fn send_with(
    from: &std::sync::Arc<Socket>,
    data: &[u8],
    rights: Vec<crate::ipc::fd::FdKind>,
    nonblock: bool,
) -> Result<usize, i32> {
    let rights = rights.into_iter().map(|kind| crate::ipc::fd::FileDescriptor { kind }).collect();
    from.ops().sendmsg(from, &mut SendMsg { data, dest: None, flags: 0, nonblock, rights, cred: caller_ucred() })
}
fn send_rights(from: &std::sync::Arc<Socket>, rights: Vec<crate::ipc::fd::FdKind>) -> Result<usize, i32> {
    send_with(from, b"x", rights, true)
}
/// Send over `from` until the other end's queue is full.
fn fill(from: &std::sync::Arc<Socket>) {
    while send(from, &[0; 4096]).is_ok() {}
}
/// Wait until a send over `from` waits for room.
fn until_it_waits(from: &std::sync::Arc<Socket>) {
    while !from.common.waiting.load(std::sync::atomic::Ordering::Acquire) {
        std::thread::yield_now();
    }
}

/// A socket sent over itself, or two sent over each other, would keep each
/// other after the last descriptor for them closes. Both sends are refused, so
/// nothing has to be collected later. A socket in flight that can still be
/// received stays.
#[test]
fn sockets_never_hold_each_other_in_a_circle() {
    use crate::ipc::fd::FdKind;
    use std::sync::Arc;
    for kind in [1, 2, 5] {
        let (a, b) = pair(kind);
        assert_eq!(send_rights(&a, vec![FdKind::Socket(b.clone())]), Err(109), "over itself");

        let (c, d) = pair(kind);
        assert_eq!(send_rights(&a, vec![FdKind::Socket(d.clone())]), Ok(1));
        assert_eq!(send_rights(&c, vec![FdKind::Socket(b.clone())]), Err(109), "over each other");
        let ends = [&a, &b, &c, &d].map(Arc::downgrade);
        drop((a, c, d));
        assert!(ends[3].upgrade().is_some(), "b can still receive it");
        let received = receive(&b, 64, 0).unwrap();
        assert_eq!(received.rights.len(), 1);
        drop((received, b));
        assert!(ends.iter().all(|end| end.upgrade().is_none()));
    }
}

/// A send that waits for room keeps the socket that it sends. If that one holds
/// the receiver, nobody could make room after the last descriptor closes, and the
/// send would wait for good: it is refused, whichever of the two comes first.
#[test]
fn a_send_that_waits_closes_no_circle() {
    use crate::ipc::fd::FdKind;
    use std::sync::Arc;
    for kind in [1, 2, 5] {
        let (a, b) = pair(kind);
        let (c, d) = pair(kind);
        fill(&c);
        assert_eq!(send_rights(&a, vec![FdKind::Socket(d.clone())]), Ok(1));
        assert_eq!(send_with(&c, b"x", vec![FdKind::Socket(b.clone())], false), Err(109), "d is in b's queue");
        drop(receive(&b, 64, 0).unwrap());

        std::thread::scope(|scope| {
            let waits = scope.spawn(|| send_with(&c, b"x", vec![FdKind::Socket(b.clone())], false));
            until_it_waits(&c);
            assert_eq!(send_rights(&a, vec![FdKind::Socket(d.clone())]), Err(109), "b waits for d's queue");
            while !waits.is_finished() {
                let _ = receive(&d, 4096, 0);
            }
            assert_eq!(waits.join().unwrap(), Ok(1));
        });
        let ends = [&a, &b, &c, &d].map(Arc::downgrade);
        drop((a, b, c, d));
        assert!(ends.iter().all(|end| end.upgrade().is_none()));
    }
}

/// A send that waits for room keeps its own socket too, whatever it sends. If that
/// one's queue holds the receiver, nobody could make room after the last descriptor
/// closes: whichever comes second is refused. Once the send is through, or if it
/// only waits for one that waits for it, nothing is.
#[test]
fn a_send_that_waits_keeps_its_own_socket() {
    use crate::ipc::fd::FdKind;
    use std::sync::Arc;
    let file = Arc::new(());
    for kind in [1, 2, 5] {
        let (a, b) = pair(kind);
        fill(&a);
        assert_eq!(send_rights(&b, vec![FdKind::Socket(b.clone())]), Ok(1));
        assert_eq!(send_with(&a, b"x", vec![FdKind::Socket(sk(kind))], false), Err(109), "b is in a's queue");
        assert_eq!(send_with(&a, b"x", vec![FdKind::File(file.clone())], false), Err(109), "b is in a's queue");
        drop(receive(&a, 64, 0).unwrap());

        std::thread::scope(|scope| {
            let waits = scope.spawn(|| send_with(&a, b"x", vec![FdKind::Socket(sk(kind))], false));
            until_it_waits(&a);
            assert_eq!(send_rights(&b, vec![FdKind::Socket(b.clone())]), Err(109), "a waits for b's queue");
            while !waits.is_finished() {
                let _ = receive(&b, 4096, 0);
            }
            assert_eq!(waits.join().unwrap(), Ok(1));
        });
        assert_eq!(send_rights(&b, vec![FdKind::Socket(b.clone())]), Ok(1), "a waits no longer");
        let first = [&a, &b].map(Arc::downgrade);
        drop((a, b));
        assert!(first.iter().all(|end| end.upgrade().is_none()));

        let (a, b) = pair(kind);
        fill(&a);
        fill(&b);
        std::thread::scope(|scope| {
            let sends = [&a, &b].map(|from| {
                let right = FdKind::File(file.clone());
                let waits = scope.spawn(move || send_with(from, b"x", vec![right], false));
                until_it_waits(from);
                waits
            });
            while !sends.iter().all(|waits| waits.is_finished()) {
                let _ = receive(&a, 4096, 0);
                let _ = receive(&b, 4096, 0);
            }
            assert!(sends.into_iter().all(|waits| waits.join().unwrap() == Ok(1)));
        });
        let ends = [&a, &b].map(Arc::downgrade);
        drop((a, b));
        assert!(ends.iter().all(|end| end.upgrade().is_none()));
    }
    assert_eq!(Arc::strong_count(&file), 1);
}

/// Sends that wait for each other's sockets make a chain that may be as long as it
/// likes, for its edges cost nothing: a right that goes in at its free end is a chain
/// of one, whatever the order in which the sends began. A right that closes the chain
/// to a circle is refused, and one more send that waits is not.
#[test]
fn a_long_chain_of_sends_that_wait_refuses_only_a_circle_of_rights() {
    use crate::ipc::fd::{FdKind, FileDescriptor};
    use std::sync::Arc;
    const SENDS: usize = 20;
    let file = Arc::new(());
    let name = |at: usize| Some(SockAddr::Unix(UnixName::Abstract(format!("chain-{at}").into_bytes())));
    let send_to = |from: &Arc<Socket>, to: usize, right: Option<FdKind>, data: &[u8], nonblock: bool| {
        let rights = right.into_iter().map(|kind| FileDescriptor { kind }).collect();
        from.ops().sendmsg(from, &mut SendMsg { data, dest: name(to), flags: 0, nonblock, rights, cred: caller_ucred() })
    };
    let chain: Vec<_> = (0..=SENDS).map(|_| sk(2)).collect();
    for (at, socket) in chain.iter().enumerate() {
        socket.ops().bind(socket, &name(at).unwrap()).unwrap();
    }
    let other = sk(2);
    let fill = |to: usize| while send_to(&other, to, None, &[0; 4096], true).is_ok() {};
    std::thread::scope(|scope| {
        let mut sends = Vec::new();
        let mut wait = |from: usize, to: usize| {
            fill(to);
            let (socket, right) = (&chain[from], FdKind::File(file.clone()));
            sends.push(scope.spawn(move || send_to(socket, to, Some(right), b"x", false)));
            until_it_waits(socket);
        };
        // The last link first, so that a pass over the edges in their order brings what
        // the free end holds one socket further.
        (0..SENDS).rev().for_each(|at| wait(at, at + 1));
        assert_eq!(send_to(&other, 0, Some(FdKind::Socket(sk(2))), b"x", true), Ok(1), "a chain of one");
        assert_eq!(send_to(&other, 0, Some(FdKind::Socket(chain[SENDS].clone())), b"x", true), Err(109), "a circle");
        drop(receive(&chain[0], 64, 0).unwrap());
        wait(SENDS, 0);
        while !sends.iter().all(|send| send.is_finished()) {
            chain.iter().for_each(|socket| drop(receive(socket, 4096, 0)));
        }
        assert!(sends.into_iter().all(|send| send.join().unwrap() == Ok(1)));
    });
    drop(chain);
    assert_eq!(Arc::strong_count(&file), 1);
}

/// No reader can make room for rights that take more than the whole send buffer, so
/// a stream does not wait for it. A byte with them is enough.
#[test]
fn rights_that_no_send_buffer_has_room_for_are_refused() {
    use crate::ipc::fd::{FdKind, FileDescriptor};
    let file = std::sync::Arc::new(());
    let rights = || (0..253).map(|_| FdKind::File(file.clone())).collect::<Vec<_>>();
    let size = 253 * core::mem::size_of::<FileDescriptor>();
    for kind in [1, 2, 5] {
        let (a, b) = pair(kind);
        a.common.sndbuf.store(size, std::sync::atomic::Ordering::Release);
        for nonblock in [false, true] {
            assert_eq!(send_with(&a, b"x", rights(), nonblock), Err(90));
        }
        a.common.sndbuf.store(size + 1, std::sync::atomic::Ordering::Release);
        assert_eq!(send_with(&a, b"x", rights(), false), Ok(1));
        assert_eq!(receive(&b, 1, 0).unwrap().rights.len(), 253);
    }
    assert_eq!(std::sync::Arc::strong_count(&file), 1);
}

/// The limit is the one that the process has when the queue has room, not when the
/// send began to wait: another thread may have changed it.
#[test]
fn a_send_that_waited_goes_by_the_limit_of_now() {
    use crate::ipc::fd::FdKind;
    use crate::object::{join_rights_process, rights_process, set_rights_sender};
    let file = std::sync::Arc::new(());
    let some = |count: usize| (0..count).map(|_| FdKind::File(file.clone())).collect::<Vec<_>>();
    for (kind, limit, result) in [(1, 64, Ok(1)), (2, 64, Ok(1)), (5, 64, Ok(1)), (2, 16, Err(109))] {
        let (a, b) = pair(kind);
        let (c, _d) = pair(kind);
        fill(&a);
        set_rights_sender(93, Some(80 - limit));
        let process = rights_process();
        std::thread::scope(|scope| {
            let waits = scope.spawn(|| {
                join_rights_process(process);
                send_with(&a, b"x", some(1), false)
            });
            until_it_waits(&a);
            set_rights_sender(93, Some(limit));
            assert_eq!(send_rights(&c, some(17)), Ok(1));
            while !waits.is_finished() {
                let _ = receive(&b, 4096, 0);
            }
            assert_eq!(waits.join().unwrap(), result);
        });
    }
}

/// A send that waits for room has nothing in flight, so it takes nothing from the
/// user's other sends, as on Linux 7.0 in black-box runs. What it holds has a
/// limit of its own.
#[test]
fn a_send_that_waits_has_no_rights_in_flight() {
    use crate::ipc::fd::FdKind;
    use crate::object::set_rights_sender;
    let file = std::sync::Arc::new(());
    let some = |count: usize| (0..count).map(|_| FdKind::File(file.clone())).collect::<Vec<_>>();
    let (a, b) = pair(2);
    let (c, _d) = pair(2);
    fill(&a);
    set_rights_sender(91, Some(16));
    std::thread::scope(|scope| {
        let waits = scope.spawn(|| {
            set_rights_sender(91, Some(16));
            send_with(&a, b"x", some(17), false)
        });
        until_it_waits(&a);
        assert_eq!(send_rights(&c, some(1)), Ok(1));
        receive(&b, 4096, 0).unwrap();
        assert_eq!(waits.join().unwrap(), Ok(1));
    });
    assert_eq!(send_rights(&c, some(1)), Err(109), "18 are in flight now");

    let pairs: Vec<_> = (0..6).map(|_| pair(2)).collect();
    pairs.iter().for_each(|(from, _)| fill(from));
    std::thread::scope(|scope| {
        for (from, _) in &pairs[..5] {
            scope.spawn(|| {
                set_rights_sender(92, Some(16));
                send_with(from, b"x", some(253), false)
            });
            until_it_waits(from);
        }
        set_rights_sender(92, Some(16));
        assert_eq!(send_with(&pairs[5].0, b"x", some(1), false), Err(109), "5 * 253 wait");
        pairs.iter().for_each(|(_, to)| drop(receive(to, 4096, 0).unwrap()));
    });
    set_rights_sender(2, Some(1024));
    let (a, _b) = pair(2);
    assert_eq!(send_with(&a, &[0; 65500], some(253), false), Err(90), "no queue has room for it");
}

/// unix(7) ETOOMANYREFS: a user has as many descriptors in flight as the
/// RLIMIT_NOFILE of the process that sends more, and one message past it. The
/// numbers are those of Linux 7.0 in black-box runs.
#[test]
fn rights_in_flight_are_limited_for_each_user() {
    use crate::ipc::fd::FdKind;
    use crate::object::set_rights_sender;
    let file = std::sync::Arc::new(());
    let some = |count: usize| (0..count).map(|_| FdKind::File(file.clone())).collect::<Vec<_>>();
    let (a, b) = pair(2);
    let (c, d) = pair(2);
    set_rights_sender(81, Some(64));
    let sent = (0..100).take_while(|_| send_rights(&a, some(10)).is_ok()).count();
    assert_eq!(sent, 7);
    assert_eq!(send_rights(&a, some(1)), Err(109));
    assert_eq!(send(&a, b"plain"), Ok(5));
    assert_eq!(std::sync::Arc::strong_count(&file), 71, "a refused send keeps nothing");
    // Another process of the user has its own limit for the same number.
    set_rights_sender(81, Some(32));
    assert_eq!(send_rights(&c, some(1)), Err(109));
    set_rights_sender(81, Some(200));
    assert_eq!(send_rights(&c, some(1)), Ok(1));
    // A privileged sender and another user go on.
    set_rights_sender(81, None);
    assert_eq!(send_rights(&c, some(1)), Ok(1));
    set_rights_sender(82, Some(64));
    assert_eq!(send_rights(&c, some(1)), Ok(1));
    // Received, or closed with its socket, a descriptor is no longer in flight.
    set_rights_sender(81, Some(64));
    drop(receive(&b, 64, 0).unwrap());
    assert_eq!(send_rights(&c, some(1)), Ok(1));
    drop((a, b, c, d));
    set_rights_sender(81, Some(0));
    let (a, b) = pair(2);
    assert_eq!(send_rights(&a, some(10)), Ok(1));
    assert_eq!(send_rights(&a, some(1)), Err(109));
    drop((a, b));
    assert_eq!(std::sync::Arc::strong_count(&file), 1);
}

/// With thousands of sockets in flight, a send of one more neither sorts nor
/// searches for all of them while interrupts are masked. Its chain is still
/// found, also through sockets whose places others had before.
#[test]
fn a_send_among_many_rights_masks_interrupts_briefly() {
    use crate::ipc::fd::{FdKind, FileDescriptor};
    use crate::unix_msg::UnixMsg;
    use std::sync::Arc;
    let message = |rights: &[Arc<Socket>], receiver: &Arc<Socket>| {
        let rights = rights.iter().map(|sk| FileDescriptor { kind: FdKind::Socket(sk.clone()) }).collect();
        let mut m = UnixMsg::new(b"x", rights, caller_ucred(), UnixName::Unnamed).unwrap();
        m.register_rights(Arc::as_ptr(receiver) as usize).map(|()| m)
    };
    let sockets: Vec<_> = (0..8_000).map(|_| sk(2)).collect();
    let ends: Vec<_> = (0..32).map(|_| sk(2)).collect();
    for _ in 0..2 {
        let mut flight: Vec<_> =
            sockets.chunks(250).zip(&ends).map(|(rights, to)| message(rights, to).unwrap()).collect();
        let masked = crate::masked::longest(|| flight.push(message(&ends[1..2], &ends[0]).unwrap()));
        assert!(masked < std::time::Duration::from_millis(2), "masked for {masked:?}");
        for at in 1..3 {
            flight.push(message(&ends[at + 1..at + 2], &ends[at]).unwrap());
        }
        // ends[0] to ends[3] and what that holds is a chain of four.
        assert_eq!(message(&ends[..1], &ends[31]).err(), Some(109));
    }
}

#[test]
fn failed_receive_delivery_keeps_bytes_and_rights_queued() {
    for kind in [1, 2, 5] {
        let (a, b) = pair(kind);
        let file = std::sync::Arc::new(());
        a.ops()
            .sendmsg(
                &a,
                &mut SendMsg {
                    data: b"preserved",
                    dest: None,
                    flags: 0,
                    nonblock: true,
                    rights: vec![crate::ipc::fd::FileDescriptor {
                        kind: crate::ipc::fd::FdKind::File(file.clone()),
                    }],
                    cred: caller_ucred(),
                },
            )
            .unwrap();
        let mut msg = RecvMsg {
            cap: 64,
            data: Vec::new(),
            flags: 0,
            nonblock: true,
            out_flags: 0,
            from: None,
            rights: Vec::new(), cred: None,
        };
        assert_eq!(
            b.ops().recvmsg_with(&b, &mut msg, &mut |snapshot| {
                assert_eq!(snapshot.data, b"preserved");
                assert_eq!(snapshot.rights.len(), 1);
                Err(14)
            }),
            Err(14)
        );
        assert_eq!(std::sync::Arc::strong_count(&file), 2);
        let got = receive(&b, 64, 0).unwrap();
        assert_eq!(got.data, b"preserved");
        assert_eq!(got.rights.len(), 1);
        drop(got);
        assert_eq!(std::sync::Arc::strong_count(&file), 1);
    }
}


#[test]
fn e1_16_send_allocation_sweep() {
    use crate::ipc::fd::{FdKind, FileDescriptor};
    use std::sync::Arc;

    for kind in [1, 2, 5] {
        let mut completed = false;
        for nth in 0..8 {
            let (sender, receiver) = pair(kind);
            // Initialize the host Mutex and Condvar before the kernel allocation sweep.
            sender.common.notify();
            receiver.common.notify();
            let file = Arc::new(());
            let mut msg = SendMsg {
                data: b"with rights",
                dest: None,
                flags: 0,
                nonblock: true,
                rights: vec![FileDescriptor { kind: FdKind::File(file.clone()) }],
                cred: caller_ucred(),
            };
            let (result, failed) =
                crate::fail_alloc::fail_nth(nth, || sender.ops().sendmsg(&sender, &mut msg));
            if failed {
                assert_eq!(result, Err(crate::syscall::errno::ENOBUFS));
                assert!(matches!(receive(&receiver, 32, 0), Err(11)));
                assert_eq!(Arc::strong_count(&file), 1, "failed send retained rights");
                assert_eq!(send(&sender, b"retry"), Ok(5));
                assert_eq!(receive(&receiver, 32, 0).unwrap().data, b"retry");
            } else {
                assert!(nth >= 2);
                assert_eq!(result, Ok(11));
                let received = receive(&receiver, 32, 0).unwrap();
                assert_eq!(received.data, b"with rights");
                assert_eq!(received.rights.len(), 1);
                completed = true;
                break;
            }
        }
        assert!(completed, "send never completed for socket type {kind}");
    }
}

/// getsockname(2) and getpeername(2) list ENOBUFS, not ENOMEM, for a call
/// the system lacks the resources to finish. A refused name copy changes
/// neither name, so the same query succeeds once memory returns.
#[test]
fn e1_16_name_queries_report_enobufs_when_the_copy_is_refused() {
    let l = sk(1);
    let name = SockAddr::Unix(UnixName::Abstract(b"e1-16-names".to_vec()));
    l.ops().bind(&l, &name).unwrap();
    l.ops().listen(&l, 0).unwrap();
    let c = sk(1);
    c.ops().connect(&c, &name, true).unwrap();
    let (s, _) = l.ops().accept(&l, true).unwrap();
    let (result, failed) = crate::fail_alloc::fail_nth(0, || s.ops().try_local_name(&s));
    assert!(failed, "the local name query must copy the name");
    assert_eq!(result, Err(crate::syscall::errno::ENOBUFS));
    let (result, failed) = crate::fail_alloc::fail_nth(0, || c.ops().peer_name(&c));
    assert!(failed, "the peer name query must copy the name");
    assert_eq!(result, Err(crate::syscall::errno::ENOBUFS));
    assert_eq!(s.ops().try_local_name(&s), Ok(name.clone()));
    assert_eq!(c.ops().peer_name(&c), Ok(name));
}

/// connect(2) of a datagram socket is one-way: a wait on it learns of the room its
/// peer makes, of the peer's shutdown, and of its end, though the peer is not
/// connected back.
#[test]
fn a_wait_on_a_datagram_socket_learns_of_its_one_way_peer() {
    use std::sync::atomic::Ordering;
    let told = |sk: &std::sync::Arc<Socket>, change: &mut dyn FnMut()| {
        assert_eq!(sk.ops().expect_changes(sk), Ok(()));
        let before = sk.common.seq.load(Ordering::Acquire);
        change();
        sk.common.seq.load(Ordering::Acquire) != before
    };
    let name = SockAddr::Unix(UnixName::Abstract(b"one-way".to_vec()));
    let elsewhere = SockAddr::Unix(UnixName::Abstract(b"one-way-elsewhere".to_vec()));
    let (a, b, c) = (sk(2), sk(2), sk(2));
    b.ops().bind(&b, &name).unwrap();
    a.ops().connect(&a, &name, true).unwrap();
    c.ops().bind(&c, &elsewhere).unwrap();
    while send(&a, &[7; 1024]).is_ok() {}
    assert_eq!(a.ops().poll(&a) & 4, 0);
    assert!(told(&a, &mut || drop(receive(&b, 1024, 0).unwrap())), "the room");
    assert_eq!(a.ops().poll(&a) & 4, 4);
    // Only a connected socket can be shut down.
    b.ops().connect(&b, &elsewhere, true).unwrap();
    assert!(told(&a, &mut || b.ops().shutdown(&b, 0).unwrap()), "the shutdown");
    let mut b = Some(b);
    assert!(told(&a, &mut || drop(b.take())), "the end");
    assert_ne!(a.ops().poll(&a) & 8, 0);
    // With no peer there is nothing to be told of.
    assert!(!told(&a, &mut || ()));
}

/// A datagram socket with an abstract name.
fn named(name: &[u8]) -> (std::sync::Arc<Socket>, SockAddr) {
    let (socket, name) = (sk(2), SockAddr::Unix(UnixName::Abstract(name.to_vec())));
    socket.ops().bind(&socket, &name).unwrap();
    (socket, name)
}

/// How a datagram socket's peer can change, for a socket connected to it.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Change {
    /// It takes a datagram.
    Room,
    /// It shuts its receive side down.
    Shutdown,
    /// Its last reference goes, and its release runs then or later.
    End,
    /// The socket connects to another peer.
    Elsewhere,
    /// To another, and to the first again.
    ElsewhereAndBack,
    /// To none.
    Nowhere,
}

/// What epoll_wait does with one EPOLLET interest for output, step by step, so that a
/// change can come between any two.
const STEPS: usize = 7;

/// A change of a peer that is not connected back is never both unseen and counted as
/// seen, wherever it falls: before a look, between its counts and its answer, before
/// the wait is registered or before it asks, and in its sleep. What the socket can do
/// after it is reported by a look, or the wait is woken, each of several exclusive ones.
#[test]
fn a_change_of_a_one_way_peer_is_news_wherever_it_falls() {
    use Change::*;
    let mut cases = Vec::new();
    for at in 0..STEPS {
        for change in [Room, Shutdown, Elsewhere, ElsewhereAndBack, Nowhere] {
            cases.push((change, at, at));
        }
        // The release that tells of an end can come after the end shows.
        cases.extend((at..STEPS).map(|told| (End, at, told)));
    }
    for (change, at, told) in cases {
        // 208 datagrams of 1,024 bytes fill the queue to the last byte.
        for full in [true, false] {
            news(change, at, told, full);
        }
    }
}

fn news(change: Change, at: usize, told: usize, full: bool) {
    use crate::object::LATER;
    use Change::*;
    use std::sync::atomic::Ordering;
    const OUT_OR_ERR: u16 = 4 | 8;
    let case = format!("{change:?} at {at}, told at {told}, {}", if full { "full" } else { "not full" });
    let ((b, name), (_c, elsewhere)) = (named(b"news"), named(b"news-elsewhere"));
    let a = sk(2);
    a.common.sndbuf.store(208 * 1024, Ordering::Release);
    a.ops().connect(&a, &name, true).unwrap();
    // The interest is reported with room.
    let seen = std::cell::Cell::new(a.ops().edges(&a));
    let before = seen.get();
    assert_eq!(a.ops().poll(&a) & OUT_OR_ERR, 4);
    for sent in 0..if full { 208 } else { 1 } {
        assert_eq!(send(&a, &[7; 1024]), Ok(1024), "{sent}");
    }
    assert_eq!(a.ops().poll(&a) & 4 == 0, full);

    let mut b = Some(b);
    let mut step = |now: usize| {
        if now == at {
            match change {
                Room => drop(receive(b.as_ref().unwrap(), 1024, 0).unwrap()),
                Shutdown => {
                    // Only a connected socket can be shut down.
                    let b = b.as_ref().unwrap();
                    b.ops().connect(b, &elsewhere, true).unwrap();
                    b.ops().shutdown(b, 0).unwrap();
                }
                End => {
                    LATER.set(Some(Vec::new()));
                    drop(b.take());
                }
                Elsewhere => a.ops().connect(&a, &elsewhere, true).unwrap(),
                ElsewhereAndBack => {
                    a.ops().connect(&a, &elsewhere, true).unwrap();
                    a.ops().connect(&a, &name, true).unwrap();
                }
                Nowhere => a.ops().connect(&a, &SockAddr::Unspec, true).unwrap(),
            }
        }
        if now == told && change == End {
            drop(LATER.take());
        }
    };
    // `Interest::look`: the counts, and then the answer.
    let look = |between: &mut dyn FnMut()| {
        let counts = a.ops().edges(&a);
        between();
        let news = a.ops().poll(&a) & OUT_OR_ERR != 0 && counts != seen.get();
        if news {
            seen.set(counts);
        }
        news
    };
    let asleep = &a.common.exclusive;

    step(0);
    let mut reported = look(&mut || step(1));
    step(2);
    // `WaitSet::park`: on the waiters, asking, a look, and the sleep.
    asleep.store(3, Ordering::Release);
    step(3);
    assert_eq!(a.ops().expect_changes(&a), Ok(()), "{case}");
    step(4);
    reported |= look(&mut || step(5));
    step(6);
    let ready = a.ops().poll(&a) & OUT_OR_ERR != 0;
    let woken = asleep.load(Ordering::Acquire) == 0;
    assert!(!ready || reported || woken, "a wait sleeps on: {case}");
    assert!(told < 4 || woken, "a wait that asked was not woken: {case}");
    // A wait of time 0 is one look.
    reported |= look(&mut || ());
    assert_eq!(reported, ready, "a look says nothing of it: {case}");
    let after = a.ops().edges(&a);
    assert!(after.0 > before.0 && after.1 > before.1, "{case}");
    assert_eq!(a.ops().edges(&a), after);
}

/// Either end of a socketpair is a one-way peer once the other connects elsewhere.
#[test]
fn an_end_of_a_pair_that_connects_elsewhere_still_tells_the_other() {
    let ((a, b), (_c, elsewhere)) = (pair(2), named(b"pair-elsewhere"));
    b.ops().connect(&b, &elsewhere, true).unwrap();
    let before = a.ops().edges(&a);
    drop(b);
    assert_ne!(a.ops().poll(&a) & 8, 0);
    let after = a.ops().edges(&a);
    assert!(after.0 > before.0 && after.1 > before.1);
}

/// What sock_diag(7) tells, as Linux has it: an end that waits to be accepted is no
/// program's yet, and its client has a peer with no number until then.
#[test]
fn a_row_tells_the_peer_and_who_waits() {
    let row = |sk: &std::sync::Arc<Socket>| {
        let SocketProto::Unix(sock) = &sk.proto else { unreachable!() };
        sock.row(sk, true).unwrap()
    };
    let name = SockAddr::Unix(UnixName::Path(b"/tmp/ns-rows".to_vec()));
    let server = sk(1);
    server.ops().bind(&server, &name).unwrap();
    server.ops().listen(&server, 5).unwrap();
    let clients: Vec<_> = (0..3).map(|_| sk(1)).collect();
    for client in &clients {
        client.ops().connect(client, &name, true).unwrap();
    }
    let listens = row(&server);
    assert_eq!((listens.state, listens.queues, listens.peer), (10, (3, 5), None));
    assert_eq!((&listens.name[..], listens.place.is_some()), (&b"/tmp/ns-rows\0"[..], true));
    let inodes: Vec<u32> = clients.iter().map(|client| client.common.ino() as u32).collect();
    assert_eq!(listens.waiting, Some(inodes));
    assert_eq!((row(&clients[0]).state, row(&clients[0]).peer), (1, Some(0)));

    let (accepted, _) = server.ops().accept(&server, true).unwrap();
    send(&clients[0], b"four").unwrap();
    clients[0].ops().shutdown(&clients[0], 1).unwrap();
    let (near, far) = (row(&clients[0]), row(&accepted));
    assert_eq!((near.peer, far.peer), (far.ino, near.ino));
    assert_eq!((near.queues, far.queues), ((0, 4), (4, 0)));
    assert_eq!((near.shut, far.shut, far.place), (2, 1, listens.place));
    assert_eq!(row(&server).queues, (2, 5));
    drop(accepted);
    assert_eq!(row(&clients[0]).peer, Some(0));
}

/// Defect: poll told of room for one byte, and a program that then sent more with a send
/// that blocks stood in it. On Linux there is room while no more than a quarter of SO_SNDBUF
/// waits, and a send that does not block still fills the rest.
#[test]
fn a_socket_has_room_while_a_quarter_of_its_buffer_waits() {
    for kind in [1, 5] {
        let (a, b) = pair(kind);
        let limit = a.common.sndbuf();
        let room = || a.ops().poll(&a) & 4 != 0;
        let part = vec![0; limit / 16];
        let mut sent = 0;
        while room() {
            assert_eq!(send(&a, &part), Ok(part.len()));
            sent += part.len();
        }
        assert!((limit / 4..=limit * 3 / 8).contains(&sent), "{sent} of {limit}");
        while let Ok(took) = send(&a, &part) {
            sent += took;
        }
        assert!(sent > limit * 3 / 4, "{sent} of {limit}");
        while !room() {
            sent -= receive(&b, part.len(), 0).unwrap().data.len();
        }
        assert!((limit / 8..=limit / 4).contains(&sent), "{sent} of {limit}");
    }
}
