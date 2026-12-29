//! Where reads stop around an urgent byte: POSIX's out-of-band data mark
//! (XSH 2.10.12). What a read past the mark does, and MSG_WAITALL and MSG_PEEK
//! at it, were observed on Linux from outside.
use crate::errno::{EAGAIN, EFAULT, EINVAL, ENOPROTOOPT, ESRCH};
use crate::harness::{self, Flow};
use crate::ipc::poll::events::{POLLIN, POLLPRI};
use crate::net::tcp;
use crate::process;
use crate::socket::object::{OptBuf, RecvMsg, Socket, SocketProto};
use crate::socket::opts::{self, SOL_SOCKET, SO_OOBINLINE};
use crate::socket::owner::{self, Target};
use crate::socket::tcp::TcpSock;
use crate::syscall::signal;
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
        cred: None,
        control: Default::default(),
    };
    sk.ops().recvmsg(sk, &mut msg).map(|_| msg.data)
}

const READERS: [fn(&Arc<Socket>, usize, u32) -> Read; 2] = [recvfrom, recvmsg];

fn events(flow: &Flow) -> i16 {
    tcp::tcp_readiness(&flow.id).unwrap() as i16 & (POLLIN | POLLPRI)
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

fn set_inline(sk: &Arc<Socket>, on: bool) {
    opts::setsockopt(sk, SOL_SOCKET, SO_OOBINLINE, &i32::from(on).to_ne_bytes()).unwrap();
}

fn at_mark(sk: &Socket) -> bool {
    sk.ops().at_mark(sk).unwrap()
}

/// One step of a plan: what it does, and what it returns.
enum Step {
    /// A read of up to this many bytes with these flags.
    Read(usize, u32, Result<&'static [u8], i32>),
    /// The peer sends these bytes; the last is urgent if the flag is set.
    Send(&'static [u8], bool),
    /// SO_OOBINLINE goes on or off.
    Inline(bool),
}

/// Runs `steps`, and compares the mark, SIOCATMARK's answer, and poll's events
/// after each. The expected answers were observed on Linux, except where a
/// comment says what differs and why.
fn follow(name: &str, inline: bool, port: u16, steps: &[(Step, bool, i16)]) {
    use Step::{Inline, Read, Send};
    for (path, read) in READERS.into_iter().enumerate() {
        let (flow, sk) = connected(port + path as u16);
        set_inline(&sk, inline);
        let mut next = flow.peer_next();
        for (at, (step, mark, poll)) in steps.iter().enumerate() {
            let place = format!("{name}, inline {inline}, path {path}, step {at}");
            match *step {
                Read(cap, flags, expected) => {
                    let got = read(&sk, cap, flags | MSG_DONTWAIT);
                    assert_eq!(got, expected.map(<[u8]>::to_vec), "{place}");
                }
                Send(bytes, urgent) => {
                    let end = if urgent { bytes.len() as u16 } else { 0 };
                    if urgent {
                        flow.send_urgent_at(next, bytes, end);
                    } else {
                        flow.send_at(next, bytes);
                    }
                    next = next.wrapping_add(bytes.len() as u32);
                }
                Inline(on) => set_inline(&sk, on),
            }
            assert_eq!((at_mark(&sk), events(&flow)), (*mark, *poll), "{place}");
        }
        tcp::tcp_close_connection(&flow.id, true, false).unwrap();
    }
}

#[test]
fn the_mark_is_right_before_at_and_after_it() {
    use Step::{Read, Send};
    let _serial = harness::lock(5_484_000);
    const BOTH: i16 = POLLIN | POLLPRI;
    for (inline, port) in [(false, 40700), (true, 40702)] {
        let at_the_mark: &'static [u8] = if inline { b"Xd" } else { b"de" };
        let rest: &'static [u8] = if inline { b"ef" } else { b"f" };
        follow("before, at, and after", inline, port, &[
            (Send(b"abc", false), false, POLLIN),
            (Send(b"X", true), false, BOTH),
            (Send(b"def", false), false, BOTH),
            (Read(2, 0, Ok(b"ab")), false, BOTH),
            (Read(9, 0, Ok(b"c")), true, BOTH),
            (Read(2, 0, Ok(at_the_mark)), false, POLLIN),
            (Read(9, 0, Ok(rest)), false, 0),
            (Read(1, MSG_OOB, Err(EINVAL)), false, 0),
        ]);
    }
    follow("in one segment", true, 40704, &[
        (Send(b"abcX", true), false, BOTH),
        (Read(9, 0, Ok(b"abc")), true, BOTH),
        (Read(1, MSG_OOB, Err(EINVAL)), true, BOTH),
        (Read(9, MSG_PEEK, Ok(b"X")), true, BOTH),
        (Read(9, 0, Ok(b"X")), false, 0),
    ]);
    // Read apart, the byte leaves its mark behind until a read goes past it.
    follow("read apart", false, 40706, &[
        (Send(b"abcX", true), false, BOTH),
        (Read(1, MSG_OOB, Ok(b"X")), false, POLLIN),
        (Read(9, 0, Ok(b"abc")), true, 0),
        (Read(1, MSG_OOB, Err(EINVAL)), true, 0),
        (Send(b"def", false), true, POLLIN),
        (Read(9, 0, Ok(b"def")), false, 0),
    ]);
    // A failed read does not go past the mark: Linux gives the byte up here.
    follow("alone", false, 40708, &[
        (Send(b"X", true), true, POLLPRI),
        (Read(9, 0, Err(EAGAIN)), true, POLLPRI),
        (Read(1, MSG_OOB | MSG_PEEK, Ok(b"X")), true, POLLPRI),
        (Read(1, MSG_OOB, Ok(b"X")), true, 0),
        (Read(9, 0, Err(EAGAIN)), true, 0),
    ]);
    follow("alone", true, 40710, &[
        (Send(b"X", true), true, BOTH),
        (Read(9, 0, Ok(b"X")), false, 0),
        (Read(9, 0, Err(EAGAIN)), false, 0),
    ]);
}

/// The byte an older mark named is ordinary data once a newer one is known, so
/// it is read once, in its place: unless recv(MSG_OOB) has read it.
#[test]
fn a_second_urgent_byte_loses_and_doubles_nothing() {
    use Step::{Read, Send};
    let _serial = harness::lock(5_485_000);
    const BOTH: i16 = POLLIN | POLLPRI;
    for (inline, port) in [(false, 40720), (true, 40722)] {
        let (last, poll): (&'static [u8], i16) = if inline { (b"Yef", BOTH) } else { (b"ef", BOTH) };
        follow("two unread", inline, port, &[
            (Send(b"abX", true), false, BOTH),
            (Send(b"cdY", true), false, BOTH),
            (Send(b"ef", false), false, BOTH),
            (Read(9, 0, Ok(b"abXcd")), true, poll),
            (Read(9, 0, Ok(last)), false, 0),
        ]);
    }
    // Linux returns X a second time here.
    follow("the first read apart", false, 40724, &[
        (Send(b"abX", true), false, BOTH),
        (Read(1, MSG_OOB, Ok(b"X")), false, POLLIN),
        (Send(b"cdY", true), false, BOTH),
        (Read(9, 0, Ok(b"abcd")), true, POLLPRI),
        (Read(1, MSG_OOB, Ok(b"Y")), true, 0),
    ]);
    // Linux loses X here, though no read has gone past it.
    follow("the second at the first mark", false, 40726, &[
        (Send(b"abX", true), false, BOTH),
        (Read(9, 0, Ok(b"ab")), true, POLLPRI),
        (Send(b"cdY", true), false, BOTH),
        (Read(9, 0, Ok(b"Xcd")), true, POLLPRI),
        (Read(1, MSG_OOB, Ok(b"Y")), true, 0),
    ]);
    // A read that asked for more, and found none, has gone past X.
    follow("the second after a read at the first mark", false, 40730, &[
        (Send(b"X", true), true, POLLPRI),
        (Read(9, MSG_PEEK, Err(EAGAIN)), true, POLLPRI),
        (Read(9, 0, Err(EAGAIN)), true, POLLPRI),
        (Send(b"cdY", true), false, BOTH),
        (Read(9, 0, Ok(b"cd")), true, POLLPRI),
    ]);
    follow("two alone", false, 40728, &[
        (Send(b"X", true), true, POLLPRI),
        (Read(1, MSG_OOB, Ok(b"X")), true, 0),
        (Send(b"Y", true), true, POLLPRI),
        (Read(9, 0, Err(EAGAIN)), true, POLLPRI),
        (Read(1, MSG_OOB, Ok(b"Y")), true, 0),
        (Send(b"z", false), true, POLLIN),
        (Read(9, 0, Ok(b"z")), false, 0),
    ]);
}

#[test]
fn turning_oobinline_on_and_off_moves_the_byte_and_never_copies_it() {
    use Step::{Inline, Read, Send};
    let _serial = harness::lock(5_486_000);
    const BOTH: i16 = POLLIN | POLLPRI;
    follow("on", false, 40740, &[
        (Send(b"abX", true), false, BOTH),
        (Read(9, 0, Ok(b"ab")), true, POLLPRI),
        (Inline(true), true, BOTH),
        (Read(9, 0, Ok(b"X")), false, 0),
    ]);
    // Linux returns X a second time here.
    follow("on after the byte", false, 40742, &[
        (Send(b"abX", true), false, BOTH),
        (Send(b"cd", false), false, BOTH),
        (Read(1, MSG_OOB, Ok(b"X")), false, POLLIN),
        (Inline(true), false, POLLIN),
        (Read(9, 0, Ok(b"ab")), true, POLLIN),
        (Read(9, 0, Ok(b"cd")), false, 0),
    ]);
    follow("off", true, 40744, &[
        (Send(b"abX", true), false, BOTH),
        (Send(b"cd", false), false, BOTH),
        (Inline(false), false, BOTH),
        (Read(1, MSG_OOB, Ok(b"X")), false, POLLIN),
        (Read(9, 0, Ok(b"ab")), true, POLLIN),
        (Read(9, 0, Ok(b"cd")), false, 0),
    ]);
}

#[test]
fn the_option_reads_back_and_reaches_only_its_socket() {
    let _serial = harness::lock(5_487_000);
    let (_flow, sk) = connected(40760);
    let get = |sk: &Socket| {
        let mut out = OptBuf::new();
        opts::getsockopt(sk, SOL_SOCKET, SO_OOBINLINE, &mut out).unwrap();
        out.bytes[0]
    };
    assert_eq!(get(&sk), 0);
    set_inline(&sk, true);
    assert_eq!(get(&sk), 1);
    assert_eq!(opts::setsockopt(&sk, SOL_SOCKET, SO_OOBINLINE, &[1]), Err(EINVAL));
    assert_eq!(opts::setsockopt(&sk, SOL_SOCKET, 200, &[1, 0, 0, 0]), Err(ENOPROTOOPT));
    let unconnected = Socket::new(2, 1, 6, SocketProto::Tcp(TcpSock::new())).unwrap();
    assert_eq!((get(&unconnected), at_mark(&unconnected)), (0, false));
}

/// The peer names a byte it has yet to send (RFC 9293 3.8.5): the mark is known
/// from then on, and a read that waits for more ends there.
#[test]
fn a_mark_is_known_before_its_byte_arrives() {
    let _serial = harness::lock(5_488_000);
    for (path, read) in READERS.into_iter().enumerate() {
        for inline in [false, true] {
            let port = 40770 + path as u16 * 2 + u16::from(inline);
            let (flow, sk) = connected(port);
            set_inline(&sk, inline);
            let next = flow.peer_next();
            flow.send_at(next, b"ab");
            flow.send_urgent_at(next + 2, b"", 3);
            assert!(!at_mark(&sk));
            assert_eq!(read(&sk, 9, MSG_OOB), Err(if inline { EINVAL } else { EAGAIN }));
            flow.send_at(next + 2, b"cd");
            // The waiting read is told of a mark right behind what it has.
            assert_eq!(read(&sk, 9, MSG_WAITALL), Ok(b"abcd".to_vec()), "path {path}");
            assert!(at_mark(&sk));
            flow.send_at(next + 4, b"X");
            assert!(at_mark(&sk));
            if inline {
                assert_eq!(read(&sk, 9, 0), Ok(b"X".to_vec()));
            } else {
                assert_eq!(read(&sk, 9, MSG_OOB), Ok(b"X".to_vec()));
            }
            tcp::tcp_close_connection(&flow.id, true, false).unwrap();
        }
    }
}

/// recvfrom(2) copies with the connection unlocked, so everything else can
/// happen while it does.
#[test]
fn what_happens_during_a_copy_keeps_every_byte_once() {
    let _serial = harness::lock(5_489_000);
    type During = fn(&Flow, &Arc<Socket>);
    let plans: [(&str, bool, During, &[u8], &[u8]); 5] = [
        // The copy of "cd" started at the mark, behind the held X.
        ("take", false, |_, sk| assert_eq!(recvmsg(sk, 1, MSG_OOB), Ok(b"X".to_vec())), b"cd", b""),
        ("take, then a newer one", false, |flow, sk| {
            assert_eq!(recvmsg(sk, 1, MSG_OOB), Ok(b"X".to_vec()));
            flow.send_urgent_at(flow.peer_next() + 5, b"eY", 2);
        }, b"cde", b""),
        ("a newer one", false, |flow, _| flow.send_urgent_at(flow.peer_next() + 5, b"eY", 2), b"cde", b""),
        ("on", false, |_, sk| set_inline(sk, true), b"cd", b""),
        // The copy began with X in line: it is this read's, not MSG_OOB's.
        ("off", true, |_, sk| {
            set_inline(sk, false);
            assert_eq!(recvmsg(sk, 1, MSG_OOB), Err(EINVAL));
        }, b"Xcd", b""),
    ];
    for (at, (name, inline, during, expected, rest)) in plans.into_iter().enumerate() {
        let (flow, sk) = connected(40790 + at as u16);
        set_inline(&sk, inline);
        flow.send_urgent_at(flow.peer_next(), b"abXcd", 3);
        assert_eq!(recvfrom(&sk, 9, 0), Ok(b"ab".to_vec()));
        let tcp::ReceiveReady::Read(lease) =
            tcp::tcp_reserve_receive(&flow.id, 9, false, 0, false).unwrap()
        else {
            panic!("{name}: nothing to read");
        };
        let mut got = Vec::new();
        lease
            .deliver(|_, piece| {
                if got.is_empty() {
                    during(&flow, &sk);
                }
                got.extend_from_slice(piece);
                Ok(())
            })
            .unwrap();
        assert_eq!(got, expected, "{name}");
        let after = recvfrom(&sk, 9, MSG_DONTWAIT);
        assert_eq!(after.unwrap_or_default(), rest, "{name}");
        tcp::tcp_close_connection(&flow.id, true, false).unwrap();
    }
}

/// The urgent byte goes back where it was when its reader's memory faults, not
/// into the ordinary stream.
#[test]
fn an_urgent_byte_that_cannot_be_copied_stays_urgent() {
    let _serial = harness::lock(5_490_000);
    let (flow, sk) = connected(40800);
    flow.send_urgent_at(flow.peer_next(), b"abX", 3);
    let mut msg = RecvMsg {
        cap: 1,
        data: Vec::new(),
        flags: MSG_OOB,
        nonblock: false,
        out_flags: 0,
        from: None,
        rights: Vec::new(),
        cred: None,
        control: Default::default(),
    };
    let failed = sk.ops().recvmsg_with(&sk, &mut msg, &mut |_| Err(EFAULT));
    assert_eq!(failed, Err(EFAULT));
    assert_eq!(recvfrom(&sk, 9, MSG_OOB), Ok(b"X".to_vec()));
    assert_eq!(recvfrom(&sk, 9, 0), Ok(b"ab".to_vec()));
    // Nor does MSG_OOB read what an earlier receive left behind.
    assert!(sk.common.put_back(b"stash".to_vec(), Vec::new()).is_ok());
    assert!(!at_mark(&sk));
    assert_eq!(recvfrom(&sk, 9, MSG_OOB), Err(EINVAL));
    assert_eq!(recvfrom(&sk, 9, 0), Ok(b"stash".to_vec()));
}

/// recv(MSG_OOB) copies with the connection unlocked too. Whether its copy
/// succeeds or fails, each byte is then read once, in its place.
#[test]
fn what_happens_while_msg_oob_copies_keeps_every_byte_once() {
    let _serial = harness::lock(5_493_000);
    type During = fn(&Flow, &Arc<Socket>);
    let newer: During = |flow, _| flow.send_urgent_at(flow.peer_next() + 3, b"cdY", 3);
    let newer_taken: During = |flow, sk| {
        flow.send_urgent_at(flow.peer_next() + 3, b"cdY", 3);
        assert_eq!(recvmsg(sk, 1, MSG_OOB), Ok(b"Y".to_vec()));
    };
    let taken: During = |_, sk| assert_eq!(recvmsg(sk, 1, MSG_OOB), Ok(b"X".to_vec()));
    let read_in_line: During = |_, sk| {
        set_inline(sk, true);
        assert_eq!(recvfrom(sk, 9, 0), Ok(b"ab".to_vec()));
        assert_eq!(recvfrom(sk, 9, 0), Ok(b"X".to_vec()));
    };
    let announced: During = |flow, _| flow.send_urgent_at(flow.peer_next() + 3, b"cd", 3);
    // What happens, what a copy that succeeds gives, and what is left after a
    // copy that succeeds and after one that fails: ordinary bytes, and urgent.
    type Left = (&'static [u8], Read);
    let y = || Ok(b"Y".to_vec());
    let plans: [(&str, During, Read, Left, Left); 5] = [
        ("a newer one", newer, y(), (b"abXcd", Err(EINVAL)), (b"abXcd", y())),
        ("a newer one, taken", newer_taken, Err(EINVAL), (b"abXcd", Err(EINVAL)), (b"abXcd", Err(EINVAL))),
        ("taken", taken, Err(EINVAL), (b"ab", Err(EINVAL)), (b"ab", Err(EINVAL))),
        ("read in line", read_in_line, Err(EINVAL), (b"", Err(EINVAL)), (b"", Err(EINVAL))),
        ("a newer one announced", announced, Err(EAGAIN), (b"abXcd", Err(EAGAIN)), (b"abXcd", Err(EAGAIN))),
    ];
    for (at, (name, during, success, after_success, after_failure)) in plans.into_iter().enumerate() {
        for fails in [true, false] {
            let place = format!("{name}, fails {fails}");
            let (flow, sk) = connected(40830 + at as u16 * 2 + u16::from(fails));
            flow.send_urgent_at(flow.peer_next(), b"abX", 3);
            let mut msg = RecvMsg {
                cap: 1,
                data: Vec::new(),
                flags: MSG_OOB,
                nonblock: false,
                out_flags: 0,
                from: None,
                rights: Vec::new(),
                cred: None,
                control: Default::default(),
            };
            let mut copies = 0;
            let result = sk.ops().recvmsg_with(&sk, &mut msg, &mut |_| {
                copies += 1;
                if copies == 1 {
                    during(&flow, &sk);
                }
                if fails { Err(EFAULT) } else { Ok(()) }
            });
            let got = result.map(|_| msg.data);
            let ((rest, urgent), expected) =
                if fails { (after_failure.clone(), Err(EFAULT)) } else { (after_success.clone(), success.clone()) };
            assert_eq!(got, expected, "{place}");
            assert_eq!(recvfrom(&sk, 9, MSG_DONTWAIT).unwrap_or_default(), rest, "{place}");
            assert_eq!(recvfrom(&sk, 9, MSG_OOB), urgent, "{place}");
            assert_eq!(recvfrom(&sk, 9, MSG_DONTWAIT), Err(EAGAIN), "{place}");
            tcp::tcp_close_connection(&flow.id, true, false).unwrap();
        }
    }
}

/// A read has gone past X in vain, SO_OOBINLINE then gives X to another read,
/// and a newer byte comes while that one copies X with the option off again.
#[test]
fn a_newer_byte_leaves_the_one_a_read_is_copying() {
    let _serial = harness::lock(5_494_000);
    let (flow, sk) = connected(40850);
    let next = flow.peer_next();
    flow.send_urgent_at(next, b"X", 1);
    assert_eq!(recvfrom(&sk, 9, MSG_DONTWAIT), Err(EAGAIN));
    set_inline(&sk, true);
    let tcp::ReceiveReady::Read(lease) =
        tcp::tcp_reserve_receive(&flow.id, 1, false, 0, false).unwrap()
    else {
        panic!("nothing to read");
    };
    let mut got = Vec::new();
    lease
        .deliver(|_, piece| {
            set_inline(&sk, false);
            flow.send_urgent_at(next + 1, b"cdY", 3);
            got.extend_from_slice(piece);
            Ok(())
        })
        .unwrap();
    assert_eq!(got, b"X");
    assert_eq!(recvfrom(&sk, 9, MSG_DONTWAIT), Ok(b"cd".to_vec()));
    assert_eq!(recvfrom(&sk, 9, MSG_OOB), Ok(b"Y".to_vec()));
}

/// A peer that sends urgent bytes alone, and a reader that never asks for them:
/// what follows still arrives, and the bytes hold no packet memory.
#[test]
fn an_urgent_byte_nobody_reads_stops_nothing() {
    let _serial = harness::lock(5_491_000);
    let mut flow = Flow::connect(40810);
    let sk = Socket::new(2, 1, 6, SocketProto::Tcp(TcpSock::connected(flow.id))).unwrap();
    let mut next = flow.peer_next();
    for at in 0..200u32 {
        flow.send_urgent_at(next, &[at as u8], 1);
        next = next.wrapping_add(1);
        if at % 64 == 63 {
            let got = recvfrom(&sk, 100, MSG_DONTWAIT).unwrap();
            assert_eq!(got.len(), if at == 63 { 63 } else { 64 });
            assert_eq!(got.last(), Some(&(at as u8 - 1)));
        }
    }
    flow.send_at(next, b"end");
    let mut last = recvfrom(&sk, 100, 0).unwrap();
    last.extend(recvfrom(&sk, 100, MSG_DONTWAIT).unwrap());
    let expected: Vec<u8> = (191..199).chain(*b"end").collect();
    assert_eq!(last, expected);
    flow.set_window(65535);
}

use crate::process::{pid_ns::PidNs, ProcessId};
fn owner_of(value: i32) -> Option<Target> {
    Target::from_int(value, &PidNs::FIRST).unwrap()
}

/// SIGURG goes to the socket's owner, once for each urgent byte the peer names.
#[test]
fn sigurg_goes_to_the_owner_once_for_each_urgent_byte() {
    let _serial = harness::lock(5_492_000);
    let (flow, sk) = connected(40820);
    tcp::tcp_set_owner(&flow.id, Arc::downgrade(&sk));
    let mut next = flow.peer_next();
    let mut send = |bytes: &[u8], urgent: bool| {
        if urgent {
            flow.send_urgent_at(next, bytes, bytes.len() as u16);
        } else {
            flow.send_at(next, bytes);
        }
        next = next.wrapping_add(bytes.len() as u32);
        tcp::send_owed_signals();
        signal::SENT.take()
    };
    assert_eq!(send(b"X", true), []);
    owner::set(&sk, owner_of(7)).unwrap();
    assert_eq!(send(b"plain", false), []);
    assert_eq!(send(b"X", true), [(Target::Process(ProcessId(7)), 23)]);
    owner::set(&sk, owner_of(-9)).unwrap();
    assert_eq!(send(b"abcY", true), [(Target::Group(ProcessId(9)), 23)]);
    // The same byte again, as when an ACK was lost.
    flow.send_urgent_at(flow.peer_next(), b"X", 1);
    tcp::send_owed_signals();
    assert_eq!(signal::SENT.take(), []);
    // Announced first, and then sent: one byte, one signal.
    flow.send_urgent_at(flow.peer_next() + 11, b"", 2);
    tcp::send_owed_signals();
    assert_eq!(signal::SENT.take(), [(Target::Group(ProcessId(9)), 23)]);
    flow.send_urgent_at(flow.peer_next() + 11, b"zZ", 2);
    tcp::send_owed_signals();
    assert_eq!(signal::SENT.take(), []);
    // An owner that is not there changes nothing, and 0 takes it away.
    signal::EXISTS.set(false);
    assert_eq!(owner::set(&sk, owner_of(8)), Err(ESRCH));
    signal::EXISTS.set(true);
    assert_eq!(sk.common.owner(), Some(Target::Group(ProcessId(9))));
    owner::set(&sk, None).unwrap();
    flow.send_urgent_at(flow.peer_next() + 13, b"W", 1);
    tcp::send_owed_signals();
    assert_eq!(signal::SENT.take(), []);
    // A socket accept returns starts without its listener's owner.
    owner::set(&sk, owner_of(7)).unwrap();
    let child = Socket::new_child(&sk, SocketProto::Tcp(TcpSock::new())).unwrap();
    assert_eq!(child.common.owner(), None);
}

#[test]
fn an_owner_is_the_same_in_each_form() {
    for (value, ex) in [(0, [1, 0]), (5, [1, 5]), (-5, [2, 5]), (i32::MAX, [1, i32::MAX])] {
        let target = Target::from_int(value, &PidNs::FIRST).unwrap();
        assert_eq!((Target::to_int(target, &PidNs::FIRST), Target::to_ex(target, &PidNs::FIRST)), (value, ex));
        assert_eq!(Target::from_ex(ex, &PidNs::FIRST), Ok(target));
    }
    assert_eq!(Target::from_int(i32::MIN, &PidNs::FIRST), Err(EINVAL));
    assert_eq!(Target::from_ex([2, 0], &PidNs::FIRST), Ok(None));
    for bad in [[0, 5], [3, 5], [1, -5], [2, i32::MIN]] {
        assert_eq!(Target::from_ex(bad, &PidNs::FIRST), Err(EINVAL), "{bad:?}");
    }
}
