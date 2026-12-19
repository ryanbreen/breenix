//! Where reads stop around an urgent byte: POSIX's out-of-band data mark
//! (XSH 2.10.12). What a read past the mark does, and MSG_WAITALL and MSG_PEEK
//! at it, were observed on Linux from outside.
use crate::errno::{EAGAIN, EINVAL};
use crate::harness::{self, Flow};
use crate::ipc::poll::events::{POLLIN, POLLPRI};
use crate::net::tcp;
use crate::process;
use crate::socket::object::{RecvMsg, Socket, SocketProto};
use crate::socket::tcp::TcpSock;
use crate::syscall::{socket::sys_recvfrom, SyscallResult};
use std::sync::Arc;

const MSG_OOB: u32 = 0x1;
const MSG_PEEK: u32 = 0x2;
const MSG_TRUNC: u32 = 0x20;
const MSG_DONTWAIT: u32 = 0x40;
const MSG_WAITALL: u32 = 0x100;
const MSG_ERRQUEUE: u32 = 0x2000;

type Read = Result<Vec<u8>, i32>;

fn connected(port: u16) -> (Flow, Arc<Socket>) {
    let flow = Flow::connect(port);
    let sk = Socket::new(2, 1, 6, SocketProto::Tcp(TcpSock::connected(flow.id))).unwrap();
    (flow, sk)
}

/// recvfrom(2), whose copy runs outside the connection lock.
fn recvfrom(sk: &Arc<Socket>, cap: usize, flags: u32) -> Read {
    let mut bytes = vec![0u8; cap];
    let result = process::with_socket_fd(sk.clone(), || {
        sys_recvfrom(3, bytes.as_mut_ptr() as u64, cap as u64, flags as u64, 0, 0)
    });
    match result {
        SyscallResult::Ok(len) => {
            bytes.truncate(len as usize);
            Ok(bytes)
        }
        SyscallResult::Err(error) => Err(error as i32),
    }
}

/// The socket's own recvmsg, whose copy runs under it.
fn recvmsg(sk: &Arc<Socket>, cap: usize, flags: u32) -> Read {
    let mut msg = RecvMsg {
        cap,
        data: Vec::new(),
        flags,
        nonblock: flags & MSG_DONTWAIT != 0,
        out_flags: 0,
        from: None,
        rights: Vec::new(),
        control: Default::default(),
    };
    sk.ops().recvmsg(sk, &mut msg).map(|_| msg.data)
}

const READERS: [fn(&Arc<Socket>, usize, u32) -> Read; 2] = [recvfrom, recvmsg];

fn events(flow: &Flow) -> i16 {
    tcp::tcp_poll_events(&flow.id).unwrap() as i16 & (POLLIN | POLLPRI)
}

#[test]
fn a_read_stops_at_the_urgent_mark_and_the_next_goes_past_it() {
    let _serial = harness::lock(5_480_000);
    let data = |bytes: &[u8]| -> Read { Ok(bytes.to_vec()) };
    // Each plan reads "ab", the urgent "!", and "cd", with room to spare.
    let plans: [&[(u32, Read)]; 6] = [
        &[(0, data(b"ab")), (MSG_OOB, data(b"!")), (0, data(b"cd"))],
        &[(MSG_OOB, data(b"!")), (0, data(b"ab")), (0, data(b"cd"))],
        // Reading past the mark gives up the byte there.
        &[(0, data(b"ab")), (0, data(b"cd")), (MSG_OOB, Err(EINVAL))],
        &[(MSG_PEEK, data(b"ab")), (0, data(b"ab")), (MSG_PEEK, data(b"cd")), (MSG_OOB, data(b"!"))],
        &[(MSG_WAITALL, data(b"ab")), (0, data(b"cd"))],
        // A peek that waits for more than the mark allows returns what is there.
        &[(MSG_PEEK | MSG_WAITALL, data(b"ab")), (0, data(b"ab"))],
    ];
    for (path, read) in READERS.into_iter().enumerate() {
        for (at, plan) in plans.iter().enumerate() {
            let (flow, sk) = connected(40600 + (path * 10 + at) as u16);
            flow.send_urgent_at(flow.peer_next(), b"ab!cd", 3);
            for (flags, expected) in *plan {
                assert_eq!(read(&sk, 4, flags | MSG_DONTWAIT), *expected, "path {path}, plan {at}");
            }
        }
        // A read shorter than the bytes before the mark keeps its place.
        let (flow, sk) = connected(40606 + path as u16 * 10);
        flow.send_urgent_at(flow.peer_next(), b"abc!d", 4);
        let reads = [2, 2, 2].map(|cap| read(&sk, cap, MSG_DONTWAIT).unwrap());
        assert_eq!(reads, [&b"ab"[..], b"c", b"d"]);
        // MSG_TRUNC takes the bytes without copying them, up to the mark.
        let (flow, sk) = connected(40607 + path as u16 * 10);
        flow.send_urgent_at(flow.peer_next(), b"ab!cd", 3);
        read(&sk, 4, MSG_TRUNC | MSG_DONTWAIT).unwrap();
        assert_eq!(read(&sk, 4, MSG_DONTWAIT), data(b"cd"));
    }
}

#[test]
fn poll_follows_the_urgent_byte_and_a_newer_one_moves_the_mark() {
    let _serial = harness::lock(5_481_000);
    let (flow, sk) = connected(40630);
    let next = flow.peer_next();
    flow.send_urgent_at(next, b"ab!", 3);
    assert_eq!(events(&flow), POLLIN | POLLPRI);
    assert_eq!(recvfrom(&sk, 4, MSG_DONTWAIT), Ok(b"ab".to_vec()));
    assert_eq!(events(&flow), POLLPRI);
    assert_eq!(recvfrom(&sk, 4, MSG_DONTWAIT), Err(EAGAIN));
    flow.send_at(next + 3, b"cd");
    flow.send_urgent_at(next + 5, b"?e", 1);
    assert_eq!(recvfrom(&sk, 4, MSG_DONTWAIT), Ok(b"cd".to_vec()));
    assert_eq!(recvfrom(&sk, 4, MSG_OOB), Ok(b"?".to_vec()));
    assert_eq!(recvfrom(&sk, 4, MSG_DONTWAIT), Ok(b"e".to_vec()));
    assert_eq!(events(&flow), 0);
}

/// ip(7): TCP has no error queue. That MSG_ERRQUEUE is then EAGAIN, at once and
/// in each state, was observed on Linux.
#[test]
fn reading_the_error_queue_takes_nothing_from_the_stream() {
    let _serial = harness::lock(5_483_000);
    let unconnected = Socket::new(2, 1, 6, SocketProto::Tcp(TcpSock::new())).unwrap();
    assert_eq!(recvfrom(&unconnected, 4, MSG_ERRQUEUE), Err(EAGAIN));
    let (flow, sk) = connected(40650);
    flow.send_urgent_at(flow.peer_next(), b"ab!", 3);
    for flags in [MSG_ERRQUEUE, MSG_ERRQUEUE | MSG_OOB] {
        assert_eq!(recvfrom(&sk, 4, flags), Err(EAGAIN));
    }
    // Bytes an earlier receive could not copy come first.
    assert!(sk.common.put_back(b"stash".to_vec(), Vec::new()).is_ok());
    assert_eq!(recvfrom(&sk, 9, MSG_ERRQUEUE), Err(EAGAIN));
    let reads = [0, 0, MSG_OOB].map(|flags| recvfrom(&sk, 9, flags | MSG_DONTWAIT).unwrap());
    assert_eq!(reads, [&b"stash"[..], b"ab", b"!"]);
}

/// The mark arrives, with bytes after it, while MSG_WAITALL waits for more.
#[test]
fn a_waiting_read_ends_at_a_mark_that_arrives() {
    let _serial = harness::lock(5_482_000);
    for (path, read) in READERS.into_iter().enumerate() {
        let (flow, sk) = connected(40640 + path as u16);
        let next = flow.peer_next();
        flow.send_at(next, b"ab");
        crate::socket::wait::on_wait(move || flow.send_urgent_at(next + 2, b"!cd", 1));
        assert_eq!(read(&sk, 4, MSG_WAITALL), Ok(b"ab".to_vec()), "path {path}");
        assert_eq!(read(&sk, 4, MSG_OOB), Ok(b"!".to_vec()), "path {path}");
        assert_eq!(read(&sk, 4, MSG_DONTWAIT), Ok(b"cd".to_vec()), "path {path}");
    }
}
