//! A UDP socket's own address and port over every row of four calls that connect it,
//! disconnect it (`AF_UNSPEC`), and send. Linux 6.12 answered all 6250 rows, and these
//! rules say the same:
//!
//! | The socket was bound to | An address of the host | The wildcard, or nothing   |
//! |-------------------------|------------------------|----------------------------|
//! | connect                 | the address stays      | the route's, if it has none |
//! | connect again           | the address stays      | the first one stays        |
//! | sendto leaves from      | the address            | its own, or the route's    |
//! | AF_UNSPEC               | the address stays      | the wildcard               |
//!
//! Each call but `AF_UNSPEC` gives a socket without a port one, at the address that the
//! program bound. `AF_UNSPEC` takes the port away unless the program named it. IPv4 and
//! IPv6 do the same.
//!
//! When the host loses the source that a connect found, the next connect finds another,
//! unless the socket is transparent. Linux keeps the one that is gone until `AF_UNSPEC`:
//! over IPv4 connect and send then fail with ENETUNREACH, and over IPv6 they go on.
use super::inet6_checks::{fresh, GLOBAL};
use super::tests::serial;
use super::udp6_checks::{at, mapped, udp6};
use super::*;
use crate::net::inet6;
use crate::net::interface::Link;
use crate::net::ipv6::{Addr, LOOPBACK};
use crate::net::own6::{Lifetimes, Manual, Mode, FOREVER};
use crate::socket::addr::SockAddr;
use crate::socket::object::Socket;

/// A host's address, by its place in `Family::hosts`.
type Host = usize;
const ANY: Host = 0;
const OWN: Host = 1;
/// The two that a socket connects and sends to. Each is the source of a route to itself.
const PEERS: [Host; 2] = [2, 3];
const OTHER: Host = 4;

struct Family {
    socket: fn() -> Arc<Socket>,
    hosts: &'static [fn(u16) -> SockAddr],
}

fn v6(last: u8) -> Addr {
    let mut addr = GLOBAL;
    addr[15] = last;
    addr
}

/// The hosts of `a_connect_finds_another_source_once_the_host_lost_the_first`: the
/// wildcard, the address that goes, the one that comes, and `lo`'s.
const CHANGING: [Family; 3] = [
    Family {
        socket: endpoint,
        hosts: &[
            |port| SockAddr::Inet { addr: [0; 4], port },
            |port| SockAddr::Inet { addr: [10, 0, 2, 15], port },
            |port| SockAddr::Inet { addr: [10, 0, 2, 77], port },
            |port| SockAddr::Inet { addr: [127, 0, 0, 1], port },
        ],
    },
    Family {
        socket: udp6,
        hosts: &[
            |port| at([0; 16], port, 0),
            |port| at(v6(0x11), port, 0),
            |port| at(v6(0x12), port, 0),
            |port| at(LOOPBACK, port, 0),
        ],
    },
    // IPv4 by an IPv6 socket.
    Family {
        socket: udp6,
        hosts: &[
            |port| at([0; 16], port, 0),
            |port| at(mapped([10, 0, 2, 15]), port, 0),
            |port| at(mapped([10, 0, 2, 77]), port, 0),
            |port| at(mapped([127, 0, 0, 1]), port, 0),
        ],
    },
];

const FAMILIES: [Family; 2] = [
    Family {
        socket: endpoint,
        hosts: &[
            |port| SockAddr::Inet { addr: [0; 4], port },
            |port| SockAddr::Inet { addr: [127, 0, 0, 2], port },
            |port| SockAddr::Inet { addr: [127, 0, 0, 1], port },
            |port| SockAddr::Inet { addr: [10, 0, 2, 15], port },
            |port| SockAddr::Inet { addr: [127, 0, 0, 4], port },
        ],
    },
    Family {
        socket: udp6,
        hosts: &[
            |port| at([0; 16], port, 0),
            |port| at(v6(0x12), port, 0),
            |port| at(v6(0x11), port, 0),
            |port| at(v6(0x13), port, 0),
            |port| at(v6(0x14), port, 0),
        ],
    },
];

impl Family {
    fn read(&self, name: &SockAddr) -> (Host, u16) {
        let (SockAddr::Inet { port, .. } | SockAddr::Inet6 { port, .. }) = *name else { panic!("{name:?}") };
        let host = self.hosts.iter().position(|host| host(port) == *name);
        (host.unwrap_or_else(|| panic!("{name:?}")), port)
    }
    fn bound(&self, host: Host, port: u16) -> Result<(Arc<Socket>, u16), i32> {
        let sk = (self.socket)();
        sk.ops().bind(&sk, &self.hosts[host](port))?;
        let (_, port) = self.read(&sk.ops().local_name(&sk));
        Ok((sk, port))
    }
}

#[derive(Clone, Copy, Debug)]
enum Call {
    Connect(Host),
    Send(Host),
    Unspec,
}

/// Give the host `v6(last)`.
fn add(last: u8) {
    let lifetimes = Lifetimes { preferred: FOREVER, valid: FOREVER };
    let own = Manual { addr: v6(last), prefix: 128, peer: None, connects: true, checked: false, lifetimes };
    inet6::set_address(Link::Ethernet(0), &own, Mode { create: true, exclusive: true, replace: false }).unwrap();
}

#[test]
fn a_connect_finds_another_source_once_the_host_lost_the_first() {
    in_own_process(module_path!(), "a_connect_finds_another_source_once_the_host_lost_the_first", || {
        const GOES: Host = 1;
        let _serial = serial();
        fresh();
        for family in &CHANGING {
            for bind in [None, Some(0), Some(45321)] {
                for transparent in [false, true] {
                    for to in [2, 3] {
                        let said = format!("{:?}, bound to {bind:?}, {transparent}", family.hosts[to](0));
                        *crate::net::HOST.lock().unwrap() = [10, 0, 2, 15];
                        add(0x11);
                        let sk = match bind {
                            None => (family.socket)(),
                            Some(port) => family.bound(ANY, port).unwrap().0,
                        };
                        sk.common.with_opts(|o| o.transparent = transparent);
                        let connect = |host: Host, port| sk.ops().connect(&sk, &family.hosts[host](port), false);
                        let name = || family.read(&sk.ops().local_name(&sk));
                        assert_eq!(connect(GOES, 9), Ok(()), "{said}");
                        let (host, port) = name();
                        assert_eq!(host, GOES, "{said}");

                        *crate::net::HOST.lock().unwrap() = [10, 0, 2, 77];
                        inet6::remove_address(Link::Ethernet(0), &v6(0x11), 128).unwrap();
                        add(0x12);
                        let (peer, at) = family.bound(to, 0).unwrap();
                        let source = if transparent { GOES } else { to };
                        assert_eq!(connect(to, at), Ok(()), "{said}");
                        assert_eq!(name(), (source, port), "{said}");
                        assert_eq!(send(&sk, b"x", None), Ok(1), "{said}");
                        let (got, msg) = recv(&peer, 9, 0);
                        assert_eq!((got, family.read(&msg.from.unwrap())), (Ok(1), (source, port)), "{said}");
                        inet6::remove_address(Link::Ethernet(0), &v6(0x12), 128).unwrap();
                    }
                }
            }
        }
    });
}

#[test]
fn a_bound_address_outlives_each_connect_and_disconnect() {
    in_own_process(module_path!(), "a_bound_address_outlives_each_connect_and_disconnect", || {
        let _serial = serial();
        fresh();
        for last in 0x11..=0x14 {
            add(last);
        }
        let [p, q] = PEERS;
        let calls = [Call::Connect(p), Call::Connect(q), Call::Send(p), Call::Send(q), Call::Unspec];
        // What a program binds it to, and whether it names the port.
        let binds = [None, Some((ANY, false)), Some((OWN, false)), Some((ANY, true)), Some((OWN, true))];
        for family in &FAMILIES {
            let peers = PEERS.map(|host| family.bound(host, 0).unwrap());
            for bind in binds {
                for row in 0..calls.len().pow(4) {
                    let row = [125, 25, 5, 1].map(|place| calls[row / place % calls.len()]);
                    walk(family, &peers, bind, &row);
                }
            }
        }
    });
}

fn walk(family: &Family, peers: &[(Arc<Socket>, u16); 2], bind: Option<(Host, bool)>, row: &[Call]) {
    let (given, named) = bind.unwrap_or((ANY, false));
    let (sk, first) = match bind {
        None => ((family.socket)(), 0),
        Some((host, false)) => family.bound(host, 0).unwrap(),
        Some((host, true)) => family.bound(host, 45321).unwrap(),
    };
    let (mut addr, mut port) = (given, first);
    for (step, call) in row.iter().enumerate() {
        let said = || format!("bound to {bind:?}, call {step} of {row:?}");
        let to = |host: Host| &peers[PEERS.iter().position(|peer| *peer == host).unwrap()];
        match *call {
            Call::Connect(host) => {
                assert_eq!(sk.ops().connect(&sk, &family.hosts[host](to(host).1), false), Ok(()), "{}", said());
                addr = if addr == ANY { host } else { addr };
            }
            Call::Send(host) => {
                let (peer, at) = to(host);
                assert_eq!(send(&sk, b"x", Some(family.hosts[host](*at))), Ok(1), "{}", said());
                let (got, msg) = recv(peer, 9, 0);
                assert_eq!(got, Ok(1), "{}", said());
                let (source, _) = family.read(&msg.from.unwrap());
                assert_eq!(source, if addr == ANY { host } else { addr }, "the source, {}", said());
            }
            Call::Unspec => {
                assert_eq!(sk.ops().connect(&sk, &SockAddr::Unspec, false), Ok(()), "{}", said());
                addr = given;
                port = if named { first } else { 0 };
            }
        }
        let (host, now) = family.read(&sk.ops().local_name(&sk));
        assert_eq!(host, addr, "the address, {}", said());
        if matches!(call, Call::Unspec) || port != 0 {
            assert_eq!(now, port, "the port, {}", said());
        }
        assert!(now != 0 || matches!(call, Call::Unspec), "no port, {}", said());
        port = now;
        // Who else can have the port. Linux also narrows the binding of a socket at the
        // wildcard to the source that connect(2) finds. Here it keeps the wildcard's.
        if port != 0 && (given == OWN || addr == ANY) {
            let free = [ANY, OWN, OTHER].map(|host| family.bound(host, port).is_ok());
            assert_eq!(free, [false, false, given == OWN], "the port for others, {}", said());
        }
    }
}
