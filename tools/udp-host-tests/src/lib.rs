//! Host endpoint checks use the production UDP implementation. Hardware output
//! and timed waiting are outside these checks; the harness only delivers local
//! datagrams and permits nonblocking receive, so it cannot certify guest waits.
#![feature(allocator_api)]
extern crate alloc;
use alloc::sync::Arc;

#[path = "../../test-support/masked.rs"]
pub mod masked;
#[cfg(test)]
#[path = "../../test-support/own_process.rs"]
mod own_process;
#[cfg(test)]
use own_process::in_own_process;
#[path = "../../../kernel/src/log_notice.rs"]
pub mod log_notice;
pub mod serial {
    pub fn write_notices() {
        panic!("no heap notices in endpoint checks")
    }
}
#[path = "../../../kernel/src/syscall/errno.rs"]
pub mod errno;
pub mod syscall {
    pub use crate::errno;
}
/// The caller's identity, held where a check sets it.
pub mod process {
    /// The namespaces of every caller and reader are the first ones.
    pub mod user_ns {
        #[derive(Clone)]
        pub struct UserNs;
        impl UserNs {
            pub fn uid(&self, user: crate::attrs::Kuid) -> u32 {
                user.number()
            }
        }
    }
    pub mod namespaces {
        pub fn user_ns() -> super::user_ns::UserNs {
            super::user_ns::UserNs
        }
    }
    pub mod privilege {
        std::thread_local! {
            pub static EUID: core::cell::Cell<u32> = const { core::cell::Cell::new(0) };
        }
        pub enum Operation {
            LowPort,
            RawSocket,
            BindToDevice,
            NetAdmin,
        }
        pub fn require(operation: Operation) -> Result<(), u64> {
            if EUID.get() == 0 {
                return Ok(());
            }
            Err(match operation {
                Operation::LowPort => crate::errno::EACCES,
                Operation::RawSocket | Operation::BindToDevice | Operation::NetAdmin => crate::errno::EPERM,
            } as u64)
        }
    }
}
#[path = "../../../kernel/src/fs/attrs.rs"]
pub mod attrs;
pub mod fs {
    pub use crate::attrs;
    pub mod permissions {
        use core::cell::{Cell, RefCell};
        std::thread_local! {
            pub static EGID: Cell<u32> = const { Cell::new(0) };
            pub static GROUPS: RefCell<Vec<u32>> = const { RefCell::new(Vec::new()) };
        }
        pub struct Credentials;
        impl Credentials {
            pub fn current(_real: bool) -> Result<Self, u64> {
                Ok(Self)
            }
            pub fn in_group_between(&self, low: u32, high: u32) -> bool {
                (low..=high).contains(&EGID.get())
                    || GROUPS.with_borrow(|groups| groups.iter().any(|gid| (low..=high).contains(gid)))
            }
        }
    }
}
pub mod net;
pub mod socket;
/// tools/sync-host-tests checks the kernel's own.
pub mod sync {
    pub use crate::masked::IrqSpinLock;
}
#[path = "../../../kernel/src/random/siphash.rs"]
pub mod siphash;
/// The kernel pool's interface for ports, identifiers, and the flow key; the
/// host only needs varied values.
#[path = "../../../kernel/src/random/blake2s.rs"]
pub mod blake2s;
#[path = "../../../kernel/src/random/erase.rs"]
pub mod erase;
pub mod random {
    pub use crate::{blake2s, siphash};
    pub fn fill(out: &mut [u8]) {
        for chunk in out.chunks_mut(8) {
            chunk.copy_from_slice(&next_u64().to_ne_bytes()[..chunk.len()]);
        }
    }
    use std::sync::atomic::{AtomicU64, Ordering};
    pub fn next_u64() -> u64 {
        static NEXT: AtomicU64 = AtomicU64::new(0x9e37_79b9_7f4a_7c15);
        let mut x = NEXT.fetch_add(0x9e37_79b9_7f4a_7c15, Ordering::Relaxed);
        x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        x ^ (x >> 31)
    }
}

pub fn endpoint() -> Arc<socket::object::Socket> {
    socket::object::Socket::new(
        2,
        2,
        17,
        socket::object::SocketProto::Udp(socket::udp::UdpSock::new().unwrap()),
    )
    .unwrap()
}
pub fn address(port: u16) -> socket::addr::SockAddr {
    socket::addr::SockAddr::Inet {
        addr: [127, 0, 0, 1],
        port,
    }
}
/// Run `f` while another thread holds what `hold` gives, for a little of it.
pub fn while_held<G>(hold: impl FnOnce() -> G + Send, f: impl FnOnce()) {
    let (held, holds) = std::sync::mpsc::channel();
    std::thread::scope(|scope| {
        scope.spawn(move || {
            let guard = hold();
            held.send(()).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(50));
            drop(guard);
        });
        holds.recv().unwrap();
        f();
    });
}

pub fn send(
    sk: &Arc<socket::object::Socket>,
    data: &[u8],
    dest: Option<socket::addr::SockAddr>,
) -> Result<usize, i32> {
    sk.ops().sendmsg(
        sk,
        &mut socket::object::SendMsg {
            data,
            dest,
            flags: 0,
            nonblock: true,
            rights: Vec::new(),
            cred: (),
            info: None,
            control6: Default::default(),
        },
    )
}
pub fn recv(
    sk: &Arc<socket::object::Socket>,
    cap: usize,
    flags: u32,
) -> (Result<usize, i32>, socket::object::RecvMsg) {
    let mut msg = socket::object::RecvMsg {
        cap,
        data: Vec::new(),
        flags,
        nonblock: true,
        out_flags: 0,
        from: None,
        rights: Vec::new(),
        control: Default::default(),
    };
    let result = sk.ops().recvmsg(sk, &mut msg);
    (result, msg)
}
#[cfg(test)]
#[path = "../../test-support/fail_alloc.rs"]
mod fail_alloc;

#[cfg(test)]
#[allow(dead_code)] // The checks here damage packets, and make none.
#[path = "../../test-support/damage.rs"]
mod damage;
#[cfg(test)]
mod dhcp6_checks;
#[cfg(test)]
mod diag_checks;
#[cfg(test)]
mod ethtool_checks;
#[cfg(test)]
mod fragment6_checks;
#[cfg(test)]
mod fragment_checks;
#[cfg(test)]
mod groups6_checks;
#[cfg(test)]
mod icmp_checks;
#[cfg(test)]
mod inet6_checks;
#[cfg(test)]
mod ip4_checks;
#[cfg(test)]
mod netlink_checks;
#[cfg(test)]
mod option_checks;
#[cfg(test)]
mod reject_checks;
#[cfg(test)]
mod router6_checks;
#[cfg(test)]
mod tunnel_checks;
#[cfg(test)]
mod udp6_checks;
#[cfg(test)]
mod udp_ends_checks;
#[cfg(test)]
mod tests {
    use super::*;
    use socket::addr::SockAddr;
    use socket::object::ProtoOps;
    use std::sync::atomic::Ordering;
    /// Every check uses the production SOCKET_REGISTRY, one per process. A
    /// receive refuses input while another holder has it (#908), so a check
    /// binding on one test thread drops a datagram another is delivering.
    /// The checks therefore hold this for their whole body.
    pub(crate) fn serial() -> std::sync::MutexGuard<'static, ()> {
        static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());
        SERIAL.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }
    /// Whether `port` is one that a socket without a bind gets, those of
    /// net.ipv4.ip_local_port_range.
    fn own_port(port: u16) -> bool {
        use crate::net::tcp_ident::{EPHEMERAL_FIRST, EPHEMERAL_LAST};
        (EPHEMERAL_FIRST..=EPHEMERAL_LAST).contains(&port)
    }
    /// Nothing caps the sockets that share a port, so interrupts are not masked
    /// for as long as looking at each takes: not for a datagram to the port, nor
    /// for a read of /proc/net/udp.
    #[test]
    fn a_port_of_many_sockets_masks_interrupts_a_few_at_a_time() {
        let _serial = serial();
        let bound = || {
            let sk = endpoint();
            sk.common.with_opts(|o| o.reuseaddr = true);
            sk.ops().bind(&sk, &address(45311)).unwrap();
            sk
        };
        let mut sharers: Vec<_> = (0..20_000).map(|_| bound()).collect();
        let sender = endpoint();
        let masked = masked::longest(|| {
            assert_eq!(send(&sender, b"x", Some(address(45311))), Ok(1));
            assert!(socket::udp::bound_sockets().unwrap().len() > sharers.len());
        });
        // The one bound last has it, also once the one before it is gone.
        assert_eq!(recv(sharers.last().unwrap(), 9, 0).0, Ok(1));
        sharers.swap_remove(sharers.len() - 2);
        sharers.pop();
        assert_eq!(send(&sender, b"y", Some(address(45311))), Ok(1));
        assert_eq!(recv(&sharers[sharers.len() - 1], 9, 0).0, Ok(1));
        assert!(masked < std::time::Duration::from_micros(100), "masked for {masked:?}");
    }
    /// A socket that leaves its port and binds it again while the port's sockets
    /// are copied gets a broadcast once, and has one row in /proc/net/udp.
    #[test]
    fn a_socket_that_binds_again_is_copied_once() {
        let _serial = serial();
        let any = |port| SockAddr::Inet { addr: [0; 4], port };
        let packet = net::ipv4::Ipv4Packet::try_build([127, 0, 0, 2], [255; 4], 17, 64, b"").unwrap();
        let ip = net::ipv4::Ipv4Packet::parse(&packet).unwrap();
        let arrival = socket::datagram::Arrival::of(&ip);
        let check = |read: &dyn Fn(u16)| {
            let sharer = || {
                let sk = endpoint();
                sk.common.with_opts(|o| o.reuseaddr = true);
                sk
            };
            let first = sharer();
            first.ops().connect(&first, &address(45312), false).unwrap();
            let SockAddr::Inet { port, .. } = first.ops().local_name(&first) else { panic!() };
            let others: Vec<_> = (0..100).map(|_| sharer()).collect();
            others.iter().for_each(|sk| sk.ops().bind(sk, &any(port)).unwrap());
            let mut moving = Some(first.clone());
            masked::with_pauses(
                move || {
                    if let Some(sk) = moving.take() {
                        sk.ops().connect(&sk, &SockAddr::Unspec, false).unwrap();
                        sk.ops().bind(&sk, &any(port)).unwrap();
                    }
                },
                || read(port),
            );
            (first, others)
        };
        let (first, others) = check(&|port| {
            let taken = socket::udp::deliver(&arrival, port, [127, 0, 0, 2].into(), 5000, b"x");
            assert_eq!(taken, socket::udp::Delivery::Taken);
        });
        assert_eq!(recv(&others[99], 9, 0).0, Ok(1));
        let _ = recv(&first, 9, 0);
        assert_eq!(recv(&first, 9, 0).0, Err(errno::EAGAIN), "delivered twice");
        check(&|_| {
            let bound = socket::udp::bound_sockets().unwrap();
            let sockets: std::collections::HashSet<_> = bound.iter().map(|sk| sk.as_ptr()).collect();
            assert_eq!(bound.len(), sockets.len(), "a socket has two rows");
        });
    }
    /// A socket that leaves its port and binds another one, once it was found for
    /// a datagram or an ICMP error and before that is queued, gets neither.
    #[test]
    fn what_came_for_a_port_does_not_follow_a_socket_to_another() {
        use socket::udp::{deliver, report, Returned};
        const LOCAL: [u8; 4] = [127, 0, 0, 1];
        const PEER: [u8; 4] = [127, 0, 0, 2];
        let _serial = serial();
        // `skipped` holds of a lock end before the socket moves.
        let check = |to: [u8; 4], skipped: usize, moves: bool, input: &dyn Fn(&socket::datagram::Arrival, u16)| {
            let packet = net::ipv4::Ipv4Packet::try_build(PEER, to, 17, 64, b"").unwrap();
            let ip = net::ipv4::Ipv4Packet::parse(&packet).unwrap();
            let arrival = socket::datagram::Arrival::of(&ip);
            // Either gives a socket without a port one. A connected socket gets
            // no broadcast.
            let join = move |sk: &Arc<socket::object::Socket>| {
                let to_peer = SockAddr::Inet { addr: PEER, port: 5000 };
                if to == LOCAL {
                    sk.ops().connect(sk, &to_peer, false).unwrap();
                } else {
                    send(sk, b"", Some(to_peer)).unwrap();
                }
            };
            let sk = endpoint();
            join(&sk);
            let SockAddr::Inet { port, .. } = sk.ops().local_name(&sk) else { panic!() };
            let mut holds = 0;
            let moving = sk.clone();
            masked::with_pauses(
                move || {
                    holds += 1;
                    if moves && holds == skipped + 1 {
                        moving.ops().connect(&moving, &SockAddr::Unspec, false).unwrap();
                        moving.ops().bind(&moving, &SockAddr::Inet { addr: [0; 4], port: 45313 }).unwrap();
                        join(&moving);
                    }
                },
                || input(&arrival, port),
            );
            let SockAddr::Inet { port: now, .. } = sk.ops().local_name(&sk) else { panic!() };
            assert_eq!(now == 45313, moves);
            recv(&sk, 9, 0).0
        };
        let datagram = |arrival: &_, port| {
            deliver(arrival, port, PEER.into(), 5000, b"x");
        };
        let error = |arrival: &_, port| {
            let cause = net::icmp::Cause { kind: 3, code: 3, errno: errno::ECONNREFUSED, hard: true, mtu: 0 };
            let returned = Returned { cause, src: (LOCAL.into(), port), dst: (PEER.into(), 5000), payload: b"" };
            report(arrival, PEER.into(), &returned);
        };
        for to in [LOCAL, [255; 4]] {
            assert_eq!(check(to, 0, false, &datagram), Ok(1));
            assert_eq!(check(to, 0, true, &datagram), Err(errno::EAGAIN), "to {to:?}, after it was found");
            assert_eq!(check(to, 1, true, &datagram), Err(errno::EAGAIN), "to {to:?}, after it was chosen");
        }
        assert_eq!(check(LOCAL, 0, false, &error), Err(errno::ECONNREFUSED));
        assert_eq!(check(LOCAL, 0, true, &error), Err(errno::EAGAIN), "after it was found");
        assert_eq!(check(LOCAL, 1, true, &error), Err(errno::EAGAIN), "after it was chosen");
    }
    /// A read of /proc/net/udp ends, and has the sockets of the ports behind,
    /// however many sockets are bound to a port meanwhile.
    #[test]
    fn sockets_bound_meanwhile_do_not_prolong_a_read() {
        let _serial = serial();
        let bind = |port| {
            let sk = endpoint();
            sk.common.with_opts(|o| o.reuseaddr = true);
            sk.ops().bind(&sk, &address(port)).unwrap();
            sk
        };
        let _shared: Vec<_> = (0..65).map(|_| bind(45314)).collect();
        let behind = bind(45315);
        let (mut added, mut holds) = (Vec::new(), 0);
        let bound = masked::with_pauses(
            move || {
                holds += 1;
                assert!(holds < 20, "the read goes on for as long as sockets are bound");
                added.extend((0..64).map(|_| bind(45314)));
            },
            || socket::udp::bound_sockets().unwrap(),
        );
        assert!(bound.iter().any(|sk| sk.as_ptr() == Arc::as_ptr(&behind)));
    }
    #[test]
    fn e1_16_send_allocation_sweep() {
        let _serial = serial();
        for nth in 0..8 {
            let sender = endpoint();
            let receiver = endpoint();
            sender.ops().bind(&sender, &address(45308)).unwrap();
            receiver.ops().bind(&receiver, &address(45309)).unwrap();
            let mut msg = socket::object::SendMsg {
                data: b"prefix",
                dest: Some(address(45309)),
                flags: 0x8000, // MSG_MORE
                nonblock: true,
                rights: Vec::new(),
                cred: (),
                info: None,
                control6: Default::default(),
            };
            assert_eq!(sender.ops().sendmsg(&sender, &mut msg), Ok(6));
            msg.data = &[b'x'; 64];
            let (result, failed) =
                crate::fail_alloc::fail_nth(nth, || sender.ops().sendmsg(&sender, &mut msg));
            assert_eq!(recv(&receiver, 80, 0).0, Err(errno::EAGAIN));
            if failed {
                assert_eq!(result, Err(errno::ENOBUFS));
                assert_eq!(sender.ops().sendmsg(&sender, &mut msg), Ok(64));
            } else {
                assert_eq!(result, Ok(64));
            }
            msg.data = b"end";
            msg.flags = 0;
            assert_eq!(sender.ops().sendmsg(&sender, &mut msg), Ok(3));
            let (count, message) = recv(&receiver, 80, 0);
            assert_eq!(count, Ok(73));
            assert_eq!(&message.data[..6], b"prefix");
            assert_eq!(&message.data[6..70], &[b'x'; 64]);
            assert_eq!(&message.data[70..], b"end");
            if !failed {
                assert!(nth > 0);
                return;
            }
        }
        panic!("send never completed");
    }

    #[test]
    fn e1_16_cork_flush_retries_only_the_unaccepted_suffix() {
        let _serial = serial();
        for nth in 0..=2 {
            let sender = endpoint();
            let receiver = endpoint();
            receiver.ops().bind(&receiver, &address(45309)).unwrap();
            let mut msg = socket::object::SendMsg {
                data: b"prefix",
                dest: Some(address(45309)),
                flags: 0x8000, // MSG_MORE
                nonblock: true,
                rights: Vec::new(),
                cred: (),
                info: None,
                control6: Default::default(),
            };
            assert_eq!(sender.ops().sendmsg(&sender, &mut msg), Ok(6));
            let suffix = [b'x'; 64];
            msg.data = &suffix;
            msg.flags = 0;
            // Cork growth, UDP packet construction, then IPv4 packet construction.
            let (result, failed) =
                crate::fail_alloc::fail_nth(nth, || sender.ops().sendmsg(&sender, &mut msg));
            assert!(failed, "allocation {nth}");
            assert_eq!(result, Err(errno::ENOBUFS), "allocation {nth}");
            assert_eq!(recv(&receiver, 80, 0).0, Err(errno::EAGAIN));
            assert_eq!(sender.ops().sendmsg(&sender, &mut msg), Ok(suffix.len()));
            let (count, message) = recv(&receiver, 80, 0);
            assert_eq!(count, Ok(6 + suffix.len()), "allocation {nth}");
            assert_eq!(&message.data[..6], b"prefix");
            assert_eq!(&message.data[6..], &suffix);
            assert_eq!(recv(&receiver, 80, 0).0, Err(errno::EAGAIN));
        }
    }

    #[test]
    fn e1_16_receive_allocation_sweep() {
        use socket::udp::{deliver, rx_alloc_drops, Delivery};

        let _serial = serial();
        let packet =
            net::ipv4::Ipv4Packet::try_build([127, 0, 0, 2], [127, 0, 0, 1], 17, 64, b"").unwrap();
        let ip = net::ipv4::Ipv4Packet::parse(&packet).unwrap();
        let arrival = socket::datagram::Arrival::of(&ip);
        for nth in 0..=3 {
            let receiver = endpoint();
            receiver.ops().bind(&receiver, &address(45309)).unwrap();
            let offer = || deliver(&arrival, 45309, [127, 0, 0, 2].into(), 5000, b"datagram");
            let before = rx_alloc_drops();
            let (result, failed) = crate::fail_alloc::fail_nth(nth, offer);
            assert_eq!(result, Delivery::Taken);
            if failed {
                assert_eq!(rx_alloc_drops() - before, 1, "allocation {nth}");
                assert_eq!(recv(&receiver, 16, 0).0, Err(errno::EAGAIN));
                assert_eq!(offer(), Delivery::Taken);
            } else {
                assert_eq!(nth, 3, "lookup snapshot, payload, and queue slot");
                assert_eq!(rx_alloc_drops(), before);
            }
            assert_eq!(recv(&receiver, 16, 0).1.data, b"datagram");
            assert_eq!(recv(&receiver, 16, 0).0, Err(errno::EAGAIN));
        }
    }

    /// A blocking send that finds another send's cork flush in progress waits
    /// for it. When registering that wait is refused, the send reports ENOBUFS,
    /// as its other refused send allocations do, and leaves the receiver empty; the
    /// flush in progress still delivers its datagram once.
    #[test]
    fn e1_16_refused_send_wait_reports_enobufs() {
        use socket::object::SendMsg;

        let _serial = serial();
        let sender = endpoint();
        let receiver = endpoint();
        receiver.ops().bind(&receiver, &address(45310)).unwrap();
        let mut first = SendMsg {
            data: b"prefix",
            dest: Some(address(45310)),
            flags: 0x8000, // MSG_MORE
            nonblock: true,
            rights: Vec::new(),
            cred: (),
            info: None,
            control6: Default::default(),
        };
        assert_eq!(sender.ops().sendmsg(&sender, &mut first), Ok(6));
        let outcome = Arc::new(std::sync::Mutex::new(None));
        let (blocked, record) = (sender.clone(), outcome.clone());
        net::DURING_OUTPUT.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move || {
                let mut late = SendMsg {
                    data: b"late",
                    dest: Some(address(45310)),
                    flags: 0,
                    nonblock: false,
                    rights: Vec::new(),
                    cred: (),
                    info: None,
                control6: Default::default(),
                };
                let result =
                    crate::fail_alloc::fail_nth(0, || blocked.ops().sendmsg(&blocked, &mut late));
                *record.lock().unwrap() = Some(result);
            }))
        });
        first.data = b"end";
        first.flags = 0;
        assert_eq!(sender.ops().sendmsg(&sender, &mut first), Ok(3));
        let (result, failed) = outcome.lock().unwrap().take().expect("the second send ran");
        assert!(failed, "the second send must register a wait");
        assert_eq!(result, Err(errno::ENOBUFS));
        let (count, message) = recv(&receiver, 16, 0);
        assert_eq!(count, Ok(9));
        assert_eq!(message.data, b"prefixend");
        assert_eq!(recv(&receiver, 16, 0).0, Err(errno::EAGAIN));
        assert_eq!(send(&sender, b"late", Some(address(45310))), Ok(4));
        assert_eq!(recv(&receiver, 16, 0).1.data, b"late");
    }

    /// A port-unreachable error refused by IP output is counted, does not go
    /// out, and gives its rate-limit allowance back: the next datagram
    /// to a closed port draws its error, and the one after is still limited.
    #[test]
    fn e1_16_refused_icmp_error_returns_its_allowance() {
        let _serial = serial();
        // Later than the allowance any earlier check took.
        time::TICKS.fetch_add(1_000, Ordering::Relaxed);
        let udp = [0x9c, 0x40, 0xb1, 0x57, 0, 8, 0, 0];
        let packet = net::ipv4::Ipv4Packet::try_build(
            [10, 0, 2, 7],
            [10, 0, 2, 15],
            net::ipv4::PROTOCOL_UDP,
            64,
            &udp,
        )
        .unwrap();
        let ip = net::ipv4::Ipv4Packet::parse(&packet).unwrap();
        let sent = || net::ICMP_OUTPUT.load(Ordering::Relaxed);
        let (before, drops) = (sent(), net::icmp::rx_reply_drops());
        let ((), refused) =
            crate::fail_alloc::fail_nth(0, || net::icmp::send_port_unreachable(&ip, &udp));
        assert!(refused, "IP output did not allocate");
        assert_eq!((sent(), net::icmp::rx_reply_drops()), (before, drops + 1));
        net::icmp::send_port_unreachable(&ip, &udp);
        assert_eq!(sent(), before + 1, "the refused error kept its allowance");
        net::icmp::send_port_unreachable(&ip, &udp);
        assert_eq!(sent(), before + 1, "a second error in the same tick was sent");
    }

    /// RFC 2011: icmpOutMsgs counts each attempt, and icmpOutErrors only those
    /// that fail within ICMP, not those IP cannot route.
    #[test]
    fn icmp_counts_attempts_and_only_its_own_errors() {
        use net::counters::{value, Mib};
        let _serial = serial();
        let echo = net::icmp::IcmpPacket::try_echo_request(7, 1, b"ping").unwrap();
        let packet = net::ipv4::Ipv4Packet::try_build(
            [203, 0, 113, 1], [10, 0, 2, 15], net::ipv4::PROTOCOL_ICMP, 64, &echo,
        )
        .unwrap();
        let ip = net::ipv4::Ipv4Packet::parse(&packet).unwrap();
        let answer = || net::icmp::handle_icmp(&ip, &net::icmp::IcmpPacket::parse(&echo).unwrap(), false);
        let counts = || (value(Mib::IcmpOutMsgs), value(Mib::IcmpOutErrors));
        let (messages, errors) = counts();
        net::NO_DEFAULT_ROUTE.store(true, Ordering::Relaxed);
        answer();
        net::NO_DEFAULT_ROUTE.store(false, Ordering::Relaxed);
        assert_eq!(counts(), (messages + 1, errors), "IP has no route for the reply");
        let (_, refused) = crate::fail_alloc::fail_nth(0, answer);
        assert!(refused, "building the reply did not allocate");
        assert_eq!(counts(), (messages + 2, errors + 1), "ICMP has no memory for the reply");
    }

    #[test]
    fn connecting_without_a_route_leaves_the_socket_unconnected() {
        let _serial = serial();
        let sk = endpoint();
        let far = || socket::addr::SockAddr::Inet { addr: [203, 0, 113, 1], port: 9 };
        net::NO_DEFAULT_ROUTE.store(true, Ordering::Relaxed);
        let refused = sk.ops().connect(&sk, &far(), false);
        net::NO_DEFAULT_ROUTE.store(false, Ordering::Relaxed);
        assert_eq!(refused, Err(errno::ENETUNREACH));
        assert_eq!(send(&sk, b"x", None), Err(errno::EDESTADDRREQ));
        assert_eq!(sk.ops().connect(&sk, &far(), false), Ok(()));
    }

    #[test]
    fn dup_reference_keeps_binding_until_last_detached_release() {
        let _serial = serial();
        let a = endpoint();
        a.ops().bind(&a, &address(45212)).unwrap();
        let duplicate = a.clone();
        drop(a);
        let b = endpoint();
        assert_eq!(b.ops().bind(&b, &address(45212)), Err(98));
        drop(duplicate);
        b.ops().bind(&b, &address(45212)).unwrap();
    }
    #[test]
    fn deferred_release_identity_cannot_remove_a_replacement_binding() {
        let _serial = serial();
        let a = endpoint();
        a.ops().bind(&a, &address(45213)).unwrap();
        let mut original = Arc::try_unwrap(a).ok().unwrap();
        let detached = match &mut original.proto {
            socket::object::SocketProto::Udp(udp) => udp.detach(),
            _ => unreachable!(),
        };
        let b = endpoint();
        b.ops().bind(&b, &address(45213)).unwrap();
        detached.release(&original);
        let c = endpoint();
        assert_eq!(c.ops().bind(&c, &address(45213)), Err(98));
    }
    #[test]
    fn maximum_datagram_and_odd_checksum_roundtrip() {
        let _serial = serial();
        let a = endpoint();
        let b = endpoint();
        b.ops().bind(&b, &address(45214)).unwrap();
        let data = vec![0x5a; 65507];
        assert_eq!(send(&a, &data, Some(address(45214))), Ok(65507));
        let (n, msg) = recv(&b, 65535, 0);
        assert_eq!(n, Ok(65507));
        assert_eq!(msg.data, data);
        let wire =
            net::udp::try_build_udp_packet([127, 0, 0, 1], [127, 0, 0, 2], 1, 2, b"odd").unwrap();
        assert_eq!(
            net::udp::udp_checksum([127, 0, 0, 1], [127, 0, 0, 2], &wire),
            0
        );
        let mut corrupt = wire.clone();
        corrupt[8] ^= 1;
        assert_ne!(
            net::udp::udp_checksum([127, 0, 0, 1], [127, 0, 0, 2], &corrupt),
            0
        );
    }
    #[test]
    fn bad_inbound_checksum_is_dropped_and_zero_checksum_is_valid() {
        let _serial = serial();
        let b = endpoint();
        b.ops().bind(&b, &address(45215)).unwrap();
        let mut wire =
            net::udp::try_build_udp_packet([127, 0, 0, 2], [127, 0, 0, 1], 123, 45215, b"checksum")
                .unwrap();
        wire[8] ^= 1;
        net::ip_output([127, 0, 0, 2], [127, 0, 0, 1], 17, net::ipv4::DEFAULT_TTL, &wire).unwrap();
        assert_eq!(recv(&b, 16, 0).0, Err(11));
        wire[6..8].fill(0);
        net::ip_output([127, 0, 0, 2], [127, 0, 0, 1], 17, net::ipv4::DEFAULT_TTL, &wire).unwrap();
        assert_eq!(recv(&b, 16, 0).0, Ok(8));
    }
    #[test]
    fn connected_reuse_binding_beats_a_later_unconnected_binding() {
        let _serial = serial();
        let peer = endpoint();
        peer.ops().bind(&peer, &address(45216)).unwrap();
        let a = endpoint();
        a.common.with_opts(|o| o.reuseaddr = true);
        a.ops().bind(&a, &address(45217)).unwrap();
        a.ops().connect(&a, &address(45216), false).unwrap();
        let b = endpoint();
        b.common.with_opts(|o| o.reuseaddr = true);
        b.ops().bind(&b, &address(45217)).unwrap();
        send(&peer, b"peer", Some(address(45217))).unwrap();
        assert_eq!(recv(&a, 8, 0).1.data, b"peer");
        assert_eq!(recv(&b, 8, 0).0, Err(11));
        let third = endpoint();
        send(&third, b"third", Some(address(45217))).unwrap();
        assert_eq!(recv(&b, 8, 0).1.data, b"third");
    }
    #[test]
    fn per_call_nonblocking_and_out_of_band_rejection() {
        let _serial = serial();
        let s = endpoint();
        let mut msg = socket::object::RecvMsg {
            cap: 8,
            data: Vec::new(),
            flags: 0x40,
            nonblock: false,
            out_flags: 0,
            from: None,
            rights: Vec::new(),
            control: Default::default(),
        };
        assert_eq!(s.ops().recvmsg(&s, &mut msg), Err(11));
        msg.flags = 1;
        assert_eq!(s.ops().recvmsg(&s, &mut msg), Err(95));
    }
    #[test]
    fn msg_more_coalesces_one_datagram_and_preserves_first_destination() {
        let _serial = serial();
        let a = endpoint();
        let b = endpoint();
        let c = endpoint();
        b.ops().bind(&b, &address(45218)).unwrap();
        c.ops().bind(&c, &address(45219)).unwrap();
        let mut msg = socket::object::SendMsg {
            data: b"part",
            dest: Some(address(45218)),
            flags: 0x8000,
            nonblock: true,
            rights: Vec::new(),
            cred: (),
            info: None,
            control6: Default::default(),
        };
        assert_eq!(a.ops().sendmsg(&a, &mut msg), Ok(4));
        assert_eq!(recv(&b, 16, 0).0, Err(11));
        msg.data = b"two";
        msg.dest = Some(address(45219));
        msg.flags = 0;
        assert_eq!(a.ops().sendmsg(&a, &mut msg), Ok(3));
        assert_eq!(recv(&b, 16, 0).1.data, b"parttwo");
        assert_eq!(recv(&c, 16, 0).0, Err(11));
    }
    #[test]
    fn cork_overflow_discards_unfinished_datagram_without_delivering_fragments() {
        let _serial = serial();
        let a = endpoint();
        let b = endpoint();
        b.ops().bind(&b, &address(45220)).unwrap();
        let data = vec![1; 65507];
        let mut msg = socket::object::SendMsg {
            data: &data,
            dest: Some(address(45220)),
            flags: 0x8000,
            nonblock: true,
            rights: Vec::new(),
            cred: (),
            info: None,
            control6: Default::default(),
        };
        assert_eq!(a.ops().sendmsg(&a, &mut msg), Ok(65507));
        msg.data = b"x";
        msg.flags = 0;
        assert_eq!(a.ops().sendmsg(&a, &mut msg), Err(90));
        assert_eq!(recv(&b, 16, 0).0, Err(11));
        send(&a, b"new", Some(address(45220))).unwrap();
        assert_eq!(recv(&b, 16, 0).1.data, b"new");
    }
    #[test]
    fn dont_route_rejects_a_gateway_destination() {
        let _serial = serial();
        let a = endpoint();
        let mut msg = socket::object::SendMsg {
            data: b"x",
            dest: Some(SockAddr::Inet {
                addr: [192, 0, 2, 1],
                port: 53,
            }),
            flags: 4,
            nonblock: true,
            rights: Vec::new(),
            cred: (),
            info: None,
            control6: Default::default(),
        };
        assert_eq!(a.ops().sendmsg(&a, &mut msg), Err(101));
        msg.dest = Some(SockAddr::Inet {
            addr: [10, 0, 2, 3],
            port: 53,
        });
        assert_eq!(a.ops().sendmsg(&a, &mut msg), Ok(1));
    }
    #[test]
    fn bind_names_ephemeral_validation_and_double_bind() {
        let _serial = serial();
        let s = endpoint();
        assert_eq!(
            s.ops().bind(
                &s,
                &SockAddr::Inet {
                    addr: [192, 0, 2, 1],
                    port: 45200
                }
            ),
            Err(99)
        );
        s.ops().bind(&s, &address(0)).unwrap();
        assert!(
            matches!(s.ops().local_name(&s),SockAddr::Inet{addr:[127,0,0,1],port} if own_port(port))
        );
        assert_eq!(s.ops().bind(&s, &address(0)), Err(22));
        assert_eq!(s.ops().peer_name(&s), Err(107));
    }
    #[test]
    fn explicit_bind_is_exclusive_and_close_releases() {
        let _serial = serial();
        let a = endpoint();
        a.ops().bind(&a, &address(45201)).unwrap();
        let b = endpoint();
        assert_eq!(b.ops().bind(&b, &address(45201)), Err(98));
        drop(a);
        b.ops().bind(&b, &address(45201)).unwrap();
    }
    #[test]
    fn reuse_requires_all_holders_and_last_bound_receives() {
        let _serial = serial();
        let a = endpoint();
        a.common.with_opts(|o| o.reuseaddr = true);
        a.ops().bind(&a, &address(45202)).unwrap();
        let b = endpoint();
        assert_eq!(b.ops().bind(&b, &address(45202)), Err(98));
        b.common.with_opts(|o| o.reuseaddr = true);
        b.ops().bind(&b, &address(45202)).unwrap();
        let sender = endpoint();
        send(&sender, b"last", Some(address(45202))).unwrap();
        assert_eq!(recv(&b, 8, 0).0, Ok(4));
        assert_eq!(recv(&a, 8, 0).0, Err(11));
    }
    #[test]
    fn autobind_source_and_datagram_boundaries() {
        let _serial = serial();
        let a = endpoint();
        let b = endpoint();
        b.ops().bind(&b, &address(45203)).unwrap();
        send(&a, b"first", Some(address(45203))).unwrap();
        send(&a, b"next", Some(address(45203))).unwrap();
        let (n, msg) = recv(&b, 8, 0);
        assert_eq!(n, Ok(5));
        assert_eq!(msg.data, b"first");
        assert!(matches!(msg.from,Some(SockAddr::Inet{addr:[127,0,0,1],port}) if own_port(port)));
        assert_eq!(recv(&b, 8, 0).1.data, b"next");
    }
    #[test]
    fn truncation_and_peek_do_not_split_datagrams() {
        let _serial = serial();
        let a = endpoint();
        let b = endpoint();
        b.ops().bind(&b, &address(45204)).unwrap();
        send(&a, b"abcdef", Some(address(45204))).unwrap();
        let (n, msg) = recv(&b, 2, 2 | 32);
        assert_eq!(n, Ok(6));
        assert_eq!(msg.data, b"ab");
        assert_eq!(msg.out_flags, 32);
        let (n, msg) = recv(&b, 3, 0);
        assert_eq!(n, Ok(3));
        assert_eq!(msg.data, b"abc");
        assert_eq!(msg.out_flags, 32);
        assert_eq!(recv(&b, 8, 0).0, Err(11));
    }
    #[test]
    fn empty_datagram_is_a_message() {
        let _serial = serial();
        let a = endpoint();
        let b = endpoint();
        b.ops().bind(&b, &address(45205)).unwrap();
        send(&a, b"", Some(address(45205))).unwrap();
        send(&a, b"x", Some(address(45205))).unwrap();
        assert_eq!(recv(&b, 8, 0).0, Ok(0));
        assert_eq!(recv(&b, 8, 0).0, Ok(1));
        assert_eq!(recv(&b, 8, 0).0, Err(11));
    }
    #[test]
    fn connect_peer_filters_and_unspec_disconnects() {
        let _serial = serial();
        let a = endpoint();
        a.ops().bind(&a, &address(45206)).unwrap();
        let b = endpoint();
        b.ops().bind(&b, &address(45207)).unwrap();
        let c = endpoint();
        c.ops().bind(&c, &address(45208)).unwrap();
        a.ops().connect(&a, &address(45207), false).unwrap();
        assert_eq!(a.ops().peer_name(&a), Ok(address(45207)));
        send(&c, b"third", Some(address(45206))).unwrap();
        send(&b, b"peer", Some(address(45206))).unwrap();
        assert_eq!(recv(&a, 8, 0).1.data, b"peer");
        assert_eq!(recv(&a, 8, 0).0, Err(11));
        send(&a, b"conn", None).unwrap();
        assert_eq!(recv(&b, 8, 0).1.data, b"conn");
        a.ops().connect(&a, &SockAddr::Unspec, false).unwrap();
        assert_eq!(a.ops().peer_name(&a), Err(107));
        assert_eq!(send(&a, b"x", None), Err(89));
    }
    #[test]
    fn icmp_error_read_clear_and_poll() {
        let _serial = serial();
        let a = endpoint();
        a.ops().connect(&a, &address(45209), false).unwrap();
        assert_eq!(send(&a, b"x", None), Ok(1));
        assert_ne!(a.ops().poll(&a) & 8, 0);
        assert_eq!(recv(&a, 8, 0).0, Err(111));
        assert_eq!(a.ops().poll(&a) & 8, 0);
        assert_eq!(recv(&a, 8, 0).0, Err(11));
    }
    #[test]
    fn oversize_and_broadcast_permission() {
        let _serial = serial();
        let a = endpoint();
        assert_eq!(send(&a, &vec![0; 65508], Some(address(45210))), Err(90));
        let broad = SockAddr::Inet {
            addr: [255; 4],
            port: 45210,
        };
        assert_eq!(send(&a, b"x", Some(broad.clone())), Err(13));
        a.common.with_opts(|o| o.broadcast = true);
        assert_eq!(send(&a, b"x", Some(broad)), Ok(1));
    }
    #[test]
    fn full_receive_queue_preserves_accepted_messages_and_bounds_empty_messages() {
        let _serial = serial();
        let a = endpoint();
        let b = endpoint();
        b.ops().bind(&b, &address(45211)).unwrap();
        b.common.with_opts(|o| o.rcvbuf = 80);
        send(&a, b"first", Some(address(45211))).unwrap();
        send(&a, b"second", Some(address(45211))).unwrap();
        send(&a, b"dropped", Some(address(45211))).unwrap();
        assert_eq!(recv(&b, 16, 0).1.data, b"first");
        assert_eq!(recv(&b, 16, 0).1.data, b"second");
        assert_eq!(recv(&b, 16, 0).0, Err(11));
        for _ in 0..100 {
            send(&a, b"", Some(address(45211))).unwrap();
        }
        assert_eq!(recv(&b, 0, 0).0, Ok(0));
        assert_eq!(recv(&b, 0, 0).0, Ok(0));
        assert_eq!(recv(&b, 0, 0).0, Err(11));
    }
    #[test]
    fn shutdown_read_keeps_later_messages_and_reports_rdhup() {
        let _serial = serial();
        let a = endpoint();
        let b = endpoint();
        b.ops().bind(&b, &address(45301)).unwrap();
        assert_eq!(b.ops().shutdown(&b, 0), Err(107));
        assert_ne!(b.ops().poll(&b) & 0x2000, 0);
        assert_eq!(recv(&b, 8, 0).0, Ok(0));
        send(&a, b"late", Some(address(45301))).unwrap();
        assert_eq!(recv(&b, 8, 0).1.data, b"late");
        assert_eq!(recv(&b, 8, 0).0, Ok(0));
    }
    #[test]
    fn disconnect_releases_autobound_port() {
        let _serial = serial();
        let a = endpoint();
        a.ops().connect(&a, &address(45302), false).unwrap();
        let old = a.ops().local_name(&a);
        assert!(matches!(old, SockAddr::Inet { port, .. } if port != 0));
        a.ops().connect(&a, &SockAddr::Unspec, false).unwrap();
        assert_eq!(
            a.ops().local_name(&a),
            SockAddr::Inet {
                addr: [0; 4],
                port: 0
            }
        );
        let b = endpoint();
        b.ops().bind(&b, &old).unwrap();
    }
    /// As on Linux: the address stays, and a port that no program named is free again.
    #[test]
    fn disconnect_releases_a_port_that_bind_found() {
        let _serial = serial();
        let of = |sk: &Arc<socket::object::Socket>| match sk.ops().local_name(sk) {
            SockAddr::Inet { addr, port } => (addr, port),
            other => panic!("{other:?}"),
        };
        for named in [false, true] {
            let a = endpoint();
            a.ops().bind(&a, &address(if named { 45304 } else { 0 })).unwrap();
            let (host, port) = of(&a);
            a.ops().connect(&a, &address(45305), false).unwrap();
            for _ in 0..2 {
                a.ops().connect(&a, &SockAddr::Unspec, false).unwrap();
                assert_eq!(of(&a), (host, if named { port } else { 0 }));
            }
            let b = endpoint();
            assert_eq!(b.ops().bind(&b, &address(port)).is_ok(), !named);
            if !named {
                // The next port is bound with the address that stayed.
                send(&a, b"x", Some(address(45305))).unwrap();
                assert!(matches!(of(&a), (addr, next) if addr == host && next != 0 && next != port));
            }
        }
    }
    #[test]
    fn errqueue_does_not_consume_normal_messages() {
        let _serial = serial();
        let a = endpoint();
        let b = endpoint();
        b.ops().bind(&b, &address(45303)).unwrap();
        send(&a, b"data", Some(address(45303))).unwrap();
        assert_eq!(recv(&b, 8, 0x2000).0, Err(11));
        assert_eq!(recv(&b, 8, 0).1.data, b"data");
    }
    #[test]
    fn broadcast_loopback_only_wildcard_and_broadcast_bindings_receive() {
        let _serial = serial();
        let a = endpoint();
        let b = endpoint();
        let c = endpoint();
        let d = endpoint();
        for sk in [&b, &c, &d] {
            sk.common.with_opts(|o| o.reuseaddr = true);
        }
        b.ops()
            .bind(
                &b,
                &SockAddr::Inet {
                    addr: [0; 4],
                    port: 45304,
                },
            )
            .unwrap();
        c.ops()
            .bind(
                &c,
                &SockAddr::Inet {
                    addr: [10, 0, 2, 15],
                    port: 45304,
                },
            )
            .unwrap();
        let dst = SockAddr::Inet {
            addr: [255; 4],
            port: 45304,
        };
        d.ops().bind(&d, &dst).unwrap();
        a.common.with_opts(|o| o.broadcast = true);
        send(&a, b"broadcast", Some(dst)).unwrap();
        assert_eq!(recv(&b, 16, 0).1.data, b"broadcast");
        assert_eq!(recv(&d, 16, 0).1.data, b"broadcast");
        assert_eq!(recv(&c, 16, 0).0, Err(11));
    }
    #[test]
    fn small_receive_buffer_admits_one_oversized_packet() {
        let _serial = serial();
        let a = endpoint();
        let b = endpoint();
        b.ops().bind(&b, &address(45305)).unwrap();
        b.common.with_opts(|o| o.rcvbuf = 2272);
        send(&a, &vec![7; 3000], Some(address(45305))).unwrap();
        send(&a, b"drop", Some(address(45305))).unwrap();
        assert_eq!(recv(&b, 4096, 0).0, Ok(3000));
        assert_eq!(recv(&b, 8, 0).0, Err(11));
    }
    #[test]
    fn unspec_send_and_bind_keep_address_and_port() {
        let _serial = serial();
        let a = endpoint();
        let b = endpoint();
        b.ops()
            .bind(
                &b,
                &SockAddr::UnspecInet {
                    addr: [0; 4],
                    port: 45306,
                },
            )
            .unwrap();
        send(
            &a,
            b"unspec",
            Some(SockAddr::UnspecInet {
                addr: [127, 0, 0, 1],
                port: 45306,
            }),
        )
        .unwrap();
        assert_eq!(recv(&b, 8, 0).1.data, b"unspec");
        assert_eq!(
            a.ops().bind(
                &a,
                &SockAddr::Inet {
                    addr: [192, 0, 2, 1],
                    port: 45307
                }
            ),
            Err(99)
        );
    }
    /// TCP is told that its peer cannot be reached, as RFC 1122 section 4.2.3.9
    /// asks. A TTL that ran out and a packet that was too big are no such news.
    #[test]
    fn tcp_is_told_of_an_unreachable_peer() {
        let _serial = serial();
        const HERE: [u8; 4] = [10, 0, 2, 15];
        const PEER: [u8; 4] = [203, 0, 113, 9];
        let mut syn = [0u8; 20];
        syn[..8].copy_from_slice(&[0xc3, 0x50, 0, 80, 1, 2, 3, 4]);
        let quoted = net::ipv4::Ipv4Packet::try_build(HERE, PEER, net::ipv4::PROTOCOL_TCP, 64, &syn).unwrap();
        let told = |to: [u8; 4], kind: u8, code: u8| {
            let mut error = vec![kind, code, 0, 0, 0, 0, 0, 0];
            error.extend_from_slice(&quoted[..28]);
            let sum = net::ipv4::internet_checksum(&error);
            error[2..4].copy_from_slice(&sum.to_be_bytes());
            let packet =
                net::ipv4::Ipv4Packet::try_build([203, 0, 113, 1], to, net::ipv4::PROTOCOL_ICMP, 64, &error).unwrap();
            net::tcp::ERRORS.lock().unwrap().clear();
            let ip = net::ipv4::Ipv4Packet::parse(&packet).unwrap();
            net::icmp::handle_icmp(&ip, &net::icmp::IcmpPacket::parse(ip.payload).unwrap(), false);
            std::mem::take(&mut *net::tcp::ERRORS.lock().unwrap())
        };
        let id = net::tcp::ConnectionId { local_ip: HERE.into(), local_port: 50000, remote_ip: PEER.into(), remote_port: 80 };
        for (code, errno) in [(0, 101), (1, 113), (3, 111), (13, 113)] {
            assert_eq!(told(HERE, 3, code), [(id, 0x0102_0304, errno)], "code {code}");
        }
        assert_eq!(told([127, 0, 0, 1], 3, 1), [], "of another host's packet");
        for (kind, code) in [(3, 4), (11, 0)] {
            assert_eq!(told(HERE, kind, code), [], "type {kind}, code {code}");
        }
    }
    #[test]
    fn loopback_source_cannot_leave_host() {
        let _serial = serial();
        let a = endpoint();
        a.ops().bind(&a, &address(45308)).unwrap();
        assert_eq!(
            send(
                &a,
                b"x",
                Some(SockAddr::Inet {
                    addr: [8, 8, 8, 8],
                    port: 53
                })
            ),
            Err(22)
        );
    }
    #[test]
    fn icmp_error_selects_one_reuse_socket() {
        let _serial = serial();
        let a = endpoint();
        let b = endpoint();
        for sk in [&a, &b] {
            sk.common.with_opts(|o| o.reuseaddr = true);
            sk.ops().bind(sk, &address(45309)).unwrap();
            sk.ops().connect(sk, &address(45310), false).unwrap();
        }
        let here = [127, 0, 0, 1];
        let sent = net::udp::try_build_udp_packet(here, here, 45309, 45310, b"x").unwrap();
        let packet = net::ipv4::Ipv4Packet::try_build(here, here, 17, 64, &sent).unwrap();
        net::icmp::send_port_unreachable(&net::ipv4::Ipv4Packet::parse(&packet).unwrap(), &sent);
        assert_eq!(a.common.peek_error(), 0);
        assert_eq!(b.common.peek_error(), 111);
    }
}

pub use masked::without_interrupts as arch_without_interrupts;
pub mod arch_impl {
    pub mod traits {
        pub trait CpuOps {
            fn without_interrupts<R>(f: impl FnOnce() -> R) -> R;
        }
    }
    pub mod aarch64 {
        pub struct Aarch64Cpu;
        impl super::traits::CpuOps for Aarch64Cpu {
            fn without_interrupts<R>(f: impl FnOnce() -> R) -> R {
                crate::arch_without_interrupts(f)
            }
        }
    }
    pub mod x86_64 {
        pub struct X86Cpu;
        impl super::traits::CpuOps for X86Cpu {
            fn without_interrupts<R>(f: impl FnOnce() -> R) -> R {
                crate::arch_without_interrupts(f)
            }
        }
    }
}

pub mod time {
    /// The tick counter ICMP's error rate limit reads, held where a check sets it.
    pub static TICKS: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

    pub fn get_ticks() -> u64 {
        TICKS.load(core::sync::atomic::Ordering::Relaxed)
    }

    /// CLOCK_REALTIME's seconds, which a check advances.
    pub static SECONDS: core::sync::atomic::AtomicI64 =
        core::sync::atomic::AtomicI64::new(1_700_000_000);

    pub fn get_real_time_ns() -> (i64, i64) {
        (SECONDS.load(core::sync::atomic::Ordering::Relaxed), 123_456_789)
    }
}
