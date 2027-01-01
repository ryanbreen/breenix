//! IPv6 on `lo` and on `eth0`'s link, for the users suite: ICMPv6 echo through
//! the datagram ICMP socket (icmp(7), ipv6(7)), UDP and TCP over `::1`, sockets
//! that serve both kinds of address, the link-local address and its duplicate
//! address detection (RFC 4862), neighbor discovery (RFC 4861), and raw sockets
//! and groups (RFC 3542, RFC 3493). Numbers and layouts are the libc crate's.
//!
//! What leaves the machine is neighbor discovery's, where one address nobody
//! has is asked for by its solicited-node group, and the reports of one group
//! joined and left (RFC 3810).
use super::suite_net_needs::{link_addr, own_mac, read, Fd, AF_PACKET, ETHERNET, ETH_P_ALL, LOOPBACK, SOCK_DGRAM, SOCK_RAW};
use super::suite_net_raw::with_ping_groups;
use super::{as_user, ok, refused, sc, want, A, B, UA};
use breenix_suite::suite::{fail, CaseError, CaseResult};
use libbreenix::syscall::nr;
use std::io::{ErrorKind, Read, Write};
use std::net::{Ipv4Addr, Ipv6Addr, Shutdown, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::time::{Duration, Instant};

const AF_INET: u64 = 2;
const AF_INET6: u64 = 10;
const ICMPV6: u64 = 58;

const EPERM: i64 = 1;
const EACCES: i64 = 13;
const EINVAL: i64 = 22;
const EAFNOSUPPORT: i64 = 97;
const EMSGSIZE: i64 = 90;
const EADDRINUSE: i64 = 98;
const EADDRNOTAVAIL: i64 = 99;
const ENETUNREACH: i64 = 101;
const ECONNREFUSED: i64 = 111;
const EHOSTUNREACH: i32 = 113;

const IPPROTO_IPV6: i32 = 41;
const ICMP6_FILTER: i32 = 1;
const IPV6_CHECKSUM: i32 = 7;
const IPV6_UNICAST_HOPS: i32 = 16;
const IPV6_JOIN_GROUP: i32 = 20;
const IPV6_LEAVE_GROUP: i32 = 21;
const IPV6_MTU: i32 = 24;
const IPV6_RECVERR: i32 = 25;
const IPV6_V6ONLY: i32 = 26;
const IPV6_RECVPKTINFO: i32 = 49;
const IPV6_PKTINFO: i32 = 50;
const IPV6_RECVHOPLIMIT: i32 = 51;
const IPV6_HOPLIMIT: i32 = 52;
const IPV6_DONTFRAG: i32 = 62;
const IPV6_RECVTCLASS: i32 = 66;
const IPV6_TCLASS: i32 = 67;
const MSG_DONTWAIT: u64 = 0x40;
const MSG_ERRQUEUE: u64 = 0x2000;
const PACKET_OUTGOING: u8 = 4;

const ECHO_REQUEST: u8 = 128;
const ECHO_REPLY: u8 = 129;
const NEIGHBOR_SOLICITATION: u8 = 135;
/// sizeof(struct sockaddr_in6).
const NAME: usize = 28;

const LO: [u8; 16] = [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1];
/// An interface identifier made from no hardware address, which nobody has.
const NOBODY: [u8; 16] = [0xfe, 0x80, 0, 0, 0, 0, 0, 0, 0x5a, 0x67, 0x11, 0x9b, 0x3c, 0x42, 0x77, 0xe1];
/// A group of this link that nobody else is in.
const GROUP: [u8; 16] = [0xff, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x5a, 0x67, 0x11, 0x9b];
/// A protocol for experiments (RFC 3692).
const EXPERIMENT: u64 = 253;
/// A documentation address (RFC 3849).
const GLOBAL: [u8; 16] = [0x20, 0x01, 0x0d, 0xb8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1];

fn name(addr: [u8; 16], port: u16, scope: i32) -> [u8; NAME] {
    let mut bytes = [0u8; NAME];
    bytes[..2].copy_from_slice(&(AF_INET6 as u16).to_ne_bytes());
    bytes[2..4].copy_from_slice(&port.to_be_bytes());
    bytes[8..24].copy_from_slice(&addr);
    bytes[24..].copy_from_slice(&scope.to_ne_bytes());
    bytes
}

fn echo(payload: &[u8]) -> Vec<u8> {
    // The identifier, 77, is the caller's; the kernel puts its own there.
    let mut message = vec![ECHO_REQUEST, 0, 0, 0, 0, 77, 0, 1];
    message.extend_from_slice(payload);
    message
}

/// What one recvmsg(2) gave.
pub(super) struct Received {
    pub(super) data: Vec<u8>,
    pub(super) from: [u8; NAME],
    /// The control messages: level, type, and data.
    pub(super) control: Vec<(i32, i32, Vec<u8>)>,
}

/// recvmsg(2) within `wait`.
pub(super) fn receive(sock: &Fd, what: &str, flags: u64, wait: Duration) -> Result<Received, String> {
    let end = Instant::now() + wait;
    loop {
        let (mut data, mut from, mut control) = ([0u8; 2048], [0u8; NAME], [0u64; 32]);
        let part = [data.as_mut_ptr() as u64, data.len() as u64];
        // struct msghdr: name, namelen, iov, iovlen, control, controllen, flags.
        let mut msg = [
            from.as_mut_ptr() as u64, NAME as u64, part.as_ptr() as u64, 1,
            control.as_mut_ptr() as u64, std::mem::size_of_val(&control) as u64, 0,
        ];
        let n = sc(nr::RECVMSG, &[sock.raw(), msg.as_mut_ptr() as u64, flags | MSG_DONTWAIT]);
        if n == -11 && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(5));
            continue;
        }
        let n = ok(&format!("receiving {what}"), n)? as usize;
        let name = if from[..2] == (AF_PACKET as u16).to_ne_bytes() { 20 } else { NAME };
        want(msg[1] as u32 as usize == name, format!("{what} came with an address of {} bytes", msg[1] as u32))?;
        let (mut rest, mut messages) = (&control[..msg[5] as usize / 8], Vec::new());
        while let [len, kind, body @ ..] = rest {
            let (len, words) = (*len as usize - 16, (*len as usize).div_ceil(8) - 2);
            let bytes: Vec<u8> = body[..words].iter().flat_map(|word| word.to_ne_bytes()).collect();
            messages.push((*kind as u32 as i32, (*kind >> 32) as i32, bytes[..len].to_vec()));
            rest = &body[words..];
        }
        return Ok(Received { data: data[..n].to_vec(), from, control: messages });
    }
}

fn open() -> Result<Fd, String> {
    Fd::socket(AF_INET6, SOCK_DGRAM, ICMPV6)
}

fn turn_on(sock: &Fd, options: &[i32]) -> Result<(), String> {
    for option in options {
        ok(&format!("option {option}"), sock.set(IPPROTO_IPV6, *option, &1i32.to_ne_bytes()))?;
    }
    Ok(())
}

/// Send an echo request to `to` and check the reply: the kernel's identifier,
/// the name it comes from, and what the control messages say of it.
fn ping(sock: &Fd, to: [u8; 16], scope: i32, link: i32) -> Result<(), String> {
    let request = echo(b"breenix");
    let sent = ok("the echo request", sock.sendto(&request, Some(&name(to, 0, scope))))?;
    want(sent as usize == request.len(), format!("sent {sent} bytes"))?;
    let (mut own, mut len) = ([0u8; NAME], NAME as u32);
    ok("getsockname", sc(nr::GETSOCKNAME, &[sock.raw(), own.as_mut_ptr() as u64, &mut len as *mut u32 as u64]))?;
    let ident = [own[2], own[3]];
    want(ident != [0, 0] && ident != [0, 77], format!("the identifier is {ident:?}"))?;
    let got = receive(sock, "the echo reply", 0, Duration::from_secs(2))?;
    want(
        got.data[..2] == [ECHO_REPLY, 0] && got.data[4..6] == ident && got.data[6..] == request[6..],
        format!("the reply is {:?}", got.data),
    )?;
    want(got.from == name(to, 0, scope), format!("the reply came from {:?}", got.from))?;
    let mut info = to.to_vec();
    info.extend_from_slice(&link.to_ne_bytes());
    let told = [(IPPROTO_IPV6, IPV6_PKTINFO, info), (IPPROTO_IPV6, IPV6_HOPLIMIT, 64i32.to_ne_bytes().to_vec())];
    want(got.control == told, format!("the control messages are {:?}", got.control))
}

pub(super) fn loopback() -> CaseResult {
    // icmp(7)'s range decides here too: with the kernel's default nobody may, root included.
    with_ping_groups(1, 0, || Ok(refused("root's ICMPv6 socket", sc(nr::SOCKET, &[AF_INET6, SOCK_DGRAM, ICMPV6]), EACCES)?))?;
    with_ping_groups(UA, UA, || {
        as_user(B, || refused("a user of no such group", sc(nr::SOCKET, &[AF_INET6, SOCK_DGRAM, ICMPV6]), EACCES))?;
        as_user(A, || {
            let sock = open()?;
            turn_on(&sock, &[IPV6_RECVPKTINFO, IPV6_RECVHOPLIMIT])?;
            ping(&sock, LO, 0, LOOPBACK)?;
            let to = name(LO, 0, 0);
            for (what, data) in [("an echo reply", vec![ECHO_REPLY; 8]), ("a request cut short", vec![ECHO_REQUEST, 0, 0])] {
                refused(what, sock.sendto(&data, Some(&to)), EINVAL)?;
            }
            refused("a short address", sock.sendto(&echo(b""), Some(&to[..24])), EINVAL)?;
            let mut inet = [0u8; 28];
            inet[..2].copy_from_slice(&(AF_INET as u16).to_ne_bytes());
            refused("an IPv4 address", sock.sendto(&echo(b""), Some(&inet)), EAFNOSUPPORT)?;
            refused("another host's address", open()?.named(nr::BIND, &name(GLOBAL, 0, 0)), EADDRNOTAVAIL)?;
            ok("IPV6_UNICAST_HOPS", sock.set(IPPROTO_IPV6, IPV6_UNICAST_HOPS, &9i32.to_ne_bytes()))?;
            want(sock.get_int(IPPROTO_IPV6, IPV6_UNICAST_HOPS) == Ok(9), "IPV6_UNICAST_HOPS reads back another value")?;
            refused("256 hops", sock.set(IPPROTO_IPV6, IPV6_UNICAST_HOPS, &256i32.to_ne_bytes()), EINVAL)
        })
    })
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// `eth0`'s link-local address, once duplicate address detection has ended: a
/// case can start before the link is up.
fn link_local() -> Result<[u8; 16], CaseError> {
    let [a, b, c, d, e, f] = own_mac(&Fd::socket(AF_INET, SOCK_DGRAM, 0)?)?;
    // RFC 4291 appendix A.
    let addr = [0xfe, 0x80, 0, 0, 0, 0, 0, 0, a ^ 2, b, c, 0xff, 0xfe, d, e, f];
    let row = |flags| format!("{} 02 40 20 {flags}     eth0", hex(&addr));
    let end = Instant::now() + Duration::from_secs(30);
    loop {
        let text = read("/proc/net/if_inet6")?;
        if text.lines().any(|line| line == row("80")) {
            return Ok(addr);
        }
        // IFA_F_PERMANENT and IFA_F_TENTATIVE until then.
        let waiting = text.lines().any(|line| line == row("c0")) || !text.contains("eth0");
        if !waiting || Instant::now() > end {
            return Err(format!("no usable link-local address in /proc/net/if_inet6: {text:?}").into());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

pub(super) fn link() -> CaseResult {
    let own = link_local()?;
    let text = read("/proc/net/if_inet6")?;
    want(text.lines().any(|line| line == format!("{} 01 80 10 80       lo", hex(&LO))), format!("no ::1 in {text:?}"))?;
    // The all-nodes group and the address's solicited-node group (RFC 4291
    // section 2.7.1), as RFC 2464 maps them.
    let groups = read("/proc/net/dev_mcast")?;
    for group in ["333300000001".to_string(), format!("3333ff{}", hex(&own[13..]))] {
        let listed = groups.lines().any(|line| line.split_whitespace().collect::<Vec<_>>() == ["2", "eth0", "1", "0", &group]);
        want(listed, format!("no {group} in {groups:?}"))?;
    }
    with_ping_groups(UA, UA, || {
        as_user(A, || {
            let sock = open()?;
            turn_on(&sock, &[IPV6_RECVPKTINFO, IPV6_RECVHOPLIMIT])?;
            ping(&sock, own, ETHERNET, ETHERNET)?;
            refused("no interface", sock.sendto(&echo(b""), Some(&name(own, 0, 0))), EINVAL)?;
            refused("lo's interface", sock.sendto(&echo(b""), Some(&name(own, 0, LOOPBACK))), ENETUNREACH)?;
            let bound = open()?;
            refused("a bind with no interface", bound.named(nr::BIND, &name(own, 0, 0)), EINVAL)?;
            ok("bind", bound.named(nr::BIND, &name(own, 0, ETHERNET)))?;
            // A reply to ::1 arrives over lo, and names eth0 in its sender's
            // address, so that address can be sent to.
            let local = open()?;
            ok("bind to ::1", local.named(nr::BIND, &name(LO, 0, 0)))?;
            let mut to = name(own, 0, ETHERNET);
            for _ in 0..2 {
                ok("an echo request from ::1", local.sendto(&echo(b""), Some(&to)))?;
                let got = receive(&local, "the reply to ::1", 0, Duration::from_secs(2))?;
                want(got.from == name(own, 0, ETHERNET), format!("the reply to ::1 came from {:?}", got.from))?;
                to = got.from;
            }
            Ok(())
        })
    })
}

pub(super) fn neighbor() -> CaseResult {
    let own = link_local()?;
    let tap = Fd::socket(AF_PACKET, SOCK_DGRAM, u64::from(ETH_P_ALL.to_be()))?;
    ok("bind the tap", tap.named(nr::BIND, &link_addr(0, ETHERNET, None)))?;
    with_ping_groups(0, 0, || {
        let sock = open()?;
        turn_on(&sock, &[IPV6_RECVERR])?;
        ok("the echo request", sock.sendto(&echo(b"anyone"), Some(&name(NOBODY, 0, ETHERNET))))?;
        // Three solicitations a second apart (RFC 4861 section 10), then the
        // error.
        let ours = |data: &[u8], from: &[u8]| {
            data.len() >= 72 && data[40] == NEIGHBOR_SOLICITATION && data[48..64] == NOBODY && from[10] == PACKET_OUTGOING
        };
        let asked = tap.collect(Duration::from_secs(4), 3, ours)?;
        want(asked.len() == 3, format!("{} solicitations went out", asked.len()))?;
        let mut group = [0xff, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0xff, 0, 0, 0];
        group[13..].copy_from_slice(&NOBODY[13..]);
        for (data, _) in &asked {
            want(
                data[7] == 255 && data[8..24] == own && data[24..40] == group && data[64..66] == [1, 1],
                format!("a solicitation is {data:?}"),
            )?;
        }
        let got = receive(&sock, "the error", MSG_ERRQUEUE, Duration::from_secs(4))?;
        want(tap.collect(Duration::from_millis(100), 1, ours)?.is_empty(), "a fourth solicitation went out")?;
        want(got.data[8..] == *b"anyone" && got.from == name(NOBODY, 0, ETHERNET), "the error is about another packet")?;
        let Some((_, _, error)) = got.control.iter().find(|(level, kind, _)| (*level, *kind) == (IPPROTO_IPV6, IPV6_RECVERR)) else {
            return fail("no IPV6_RECVERR message");
        };
        // struct sock_extended_err from ICMPv6: address unreachable, reported
        // by this host.
        want(
            error.len() == 44 && error[..4] == EHOSTUNREACH.to_ne_bytes() && error[4..7] == [3, 1, 3] && error[24..40] == own,
            format!("the error is {error:?}"),
        )?;
        Ok(())
    })
}

/// sendmsg(2) of `data` to `to` with IPV6_PKTINFO's source address and
/// IPV6_TCLASS.
fn send_with(sock: &Fd, data: &[u8], to: &[u8; NAME], source: [u8; 16], class: i32) -> i64 {
    let mut info = [0u8; 24];
    info[..16].copy_from_slice(&source);
    let word = |at: usize| u64::from_ne_bytes(std::array::from_fn(|i| info[at + i]));
    // Two struct cmsghdr: a length, the level and type, and the data.
    let header = |len: u64, kind: i32| [16 + len, IPPROTO_IPV6 as u64 | (kind as u64) << 32];
    let ([a, b], [c, d]) = (header(20, IPV6_PKTINFO), header(4, IPV6_TCLASS));
    let control = [a, b, word(0), word(8), word(16), c, d, u64::from(class as u32)];
    let part = [data.as_ptr() as u64, data.len() as u64];
    let msg = [
        to.as_ptr() as u64, NAME as u64, part.as_ptr() as u64, 1,
        control.as_ptr() as u64, std::mem::size_of_val(&control) as u64, 0,
    ];
    sc(nr::SENDMSG, &[sock.raw(), msg.as_ptr() as u64, 0])
}

fn own_port(sock: &Fd) -> Result<u16, String> {
    let (mut own, mut len) = ([0u8; NAME], NAME as u32);
    ok("getsockname", sc(nr::GETSOCKNAME, &[sock.raw(), own.as_mut_ptr() as u64, &mut len as *mut u32 as u64]))?;
    want(len as usize == NAME, format!("the name has {len} bytes"))?;
    Ok(u16::from_be_bytes([own[2], own[3]]))
}

pub(super) fn udp() -> CaseResult {
    let (server, client) = (Fd::socket(AF_INET6, SOCK_DGRAM, 0)?, Fd::socket(AF_INET6, SOCK_DGRAM, 0)?);
    ok("bind", server.named(nr::BIND, &name(LO, 0, 0)))?;
    turn_on(&server, &[IPV6_RECVPKTINFO, IPV6_RECVHOPLIMIT, IPV6_RECVTCLASS])?;
    let to = name(LO, own_port(&server)?, 0);
    // The traffic class is ECT(0)'s, as QUIC marks its packets (RFC 9000).
    want(send_with(&client, b"breenix", &to, LO, 2) == 7, "sendmsg did not send 7 bytes")?;
    let got = receive(&server, "the datagram", 0, Duration::from_secs(2))?;
    want(got.data == b"breenix" && got.from == name(LO, own_port(&client)?, 0), format!("got {:?} from {:?}", got.data, got.from))?;
    let mut info = LO.to_vec();
    info.extend_from_slice(&LOOPBACK.to_ne_bytes());
    for (kind, value) in [(IPV6_PKTINFO, info), (IPV6_HOPLIMIT, 64i32.to_ne_bytes().to_vec()), (IPV6_TCLASS, 2i32.to_ne_bytes().to_vec())] {
        want(got.control.contains(&(IPPROTO_IPV6, kind, value)), format!("the control messages are {:?}", got.control))?;
    }
    refused("another host's address in IPV6_PKTINFO", send_with(&client, b"", &to, GLOBAL, 0), EINVAL)?;
    // The longest datagram does not fit lo's 65536 bytes with its headers, so
    // it goes as fragments (RFC 8200 section 4.5) unless that is refused.
    let long: Vec<u8> = (0..65527u32).map(|i| (i % 251) as u8).collect();
    ok("SO_RCVBUF", server.set(1, 8, &(1i32 << 19).to_ne_bytes()))?;
    want(client.sendto(&long, Some(&to)) == 65527, "65527 bytes were not sent whole")?;
    let (mut data, end) = (vec![0u8; 65536], Instant::now() + Duration::from_secs(2));
    let n = loop {
        let n = sc(nr::RECVFROM, &[server.raw(), data.as_mut_ptr() as u64, data.len() as u64, MSG_DONTWAIT, 0, 0]);
        if n != -11 || Instant::now() > end {
            break n;
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    want(n == 65527 && data[..65527] == long[..], format!("65527 bytes came back as {n}, or as others"))?;
    turn_on(&client, &[IPV6_DONTFRAG])?;
    refused("65527 bytes in one packet", client.sendto(&long, Some(&to)), EMSGSIZE)?;
    // A closed port is told to a connected socket (RFC 4443 section 3.1).
    ok("connect", client.named(nr::CONNECT, &to))?;
    want(client.get_int(IPPROTO_IPV6, IPV6_MTU) == Ok(65536), "IPV6_MTU is not lo's")?;
    drop(server);
    ok("a datagram to a closed port", client.sendto(b"anyone", None))?;
    refused("the next one", client.sendto(b"anyone", None), ECONNREFUSED)?;
    Ok(())
}

/// Whether `/proc/net/{file}` has a row whose local address and port are
/// these, in the state given.
fn listed(file: &str, addr: Ipv6Addr, port: u16, state: &str) -> Result<bool, String> {
    let words: String = addr.octets().chunks(4).map(|w| format!("{:08X}", u32::from_ne_bytes([w[0], w[1], w[2], w[3]]))).collect();
    let local = format!("{words}:{port:04X}");
    Ok(read(&format!("/proc/net/{file}"))?.lines().any(|line| {
        let row: Vec<_> = line.split_whitespace().collect();
        row.get(1) == Some(&local.as_str()) && row.get(3) == Some(&state)
    }))
}

fn io<T>(what: &str, result: std::io::Result<T>) -> Result<T, String> {
    result.map_err(|error| format!("{what}: {error}"))
}

/// `client` sends 300,000 bytes over the connection `listener` has waiting and
/// reads them back. The peer's address as the listener sees it.
fn exchange(listener: &TcpListener, mut client: TcpStream) -> Result<SocketAddr, String> {
    let (mut served, peer) = io("accept", listener.accept())?;
    let sent: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
    let echo = std::thread::spawn(move || -> std::io::Result<()> {
        let mut buffer = [0u8; 16384];
        loop {
            let n = served.read(&mut buffer)?;
            if n == 0 {
                return Ok(());
            }
            served.write_all(&buffer[..n])?;
        }
    });
    let mut writer = io("a second descriptor", client.try_clone())?;
    let data = sent.clone();
    let write = std::thread::spawn(move || writer.write_all(&data).and_then(|()| writer.shutdown(Shutdown::Write)));
    let mut got = Vec::new();
    io("reading the echo", client.read_to_end(&mut got))?;
    io("writing", write.join().map_err(|_| "the writer panicked")?)?;
    io("echoing", echo.join().map_err(|_| "the server panicked")?)?;
    want(got == sent, format!("{} bytes came back, or others", got.len()))?;
    Ok(peer)
}

pub(super) fn tcp() -> CaseResult {
    let listener = io("listening on ::1", TcpListener::bind((Ipv6Addr::LOCALHOST, 0)))?;
    let port = io("local_addr", listener.local_addr())?.port();
    want(listed("tcp6", Ipv6Addr::LOCALHOST, port, "0A")?, "no row in /proc/net/tcp6 for the listener")?;
    let client = io("connecting to ::1", TcpStream::connect((Ipv6Addr::LOCALHOST, port)))?;
    let own = io("local_addr", client.local_addr())?;
    let peer = exchange(&listener, client)?;
    want(peer == own && peer.ip() == Ipv6Addr::LOCALHOST, format!("the peer is {peer}, and the client {own}"))?;
    drop(listener);
    match TcpStream::connect((Ipv6Addr::LOCALHOST, port)) {
        Err(error) if error.kind() == ErrorKind::ConnectionRefused => Ok(()),
        other => fail(format!("a closed port gave {other:?}")),
    }
}

pub(super) fn dual() -> CaseResult {
    // ipv6(7): a socket bound to :: serves IPv4 too, whose addresses it sees
    // mapped, unless IPV6_V6ONLY is set.
    let both = io("listening on ::", TcpListener::bind((Ipv6Addr::UNSPECIFIED, 0)))?;
    let port = io("local_addr", both.local_addr())?.port();
    let mapped = Ipv4Addr::LOCALHOST.to_ipv6_mapped();
    let client = io("connecting to 127.0.0.1", TcpStream::connect((Ipv4Addr::LOCALHOST, port)))?;
    let peer = exchange(&both, client)?;
    want(peer.ip() == mapped, format!("the IPv4 client is {peer}"))?;
    let client = io("connecting to ::1", TcpStream::connect((Ipv6Addr::LOCALHOST, port)))?;
    let peer = exchange(&both, client)?;
    want(peer.ip() == Ipv6Addr::LOCALHOST, format!("the IPv6 client is {peer}"))?;
    match TcpListener::bind((Ipv4Addr::UNSPECIFIED, port)) {
        Err(error) if error.kind() == ErrorKind::AddrInUse => {}
        other => return fail(format!("0.0.0.0 with the same port gave {other:?}")),
    }
    drop(both);

    let four = io("an IPv4 socket", UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)))?;
    let six = io("an IPv6 socket", UdpSocket::bind((Ipv6Addr::UNSPECIFIED, 0)))?;
    let (four_port, six_port) = (io("local_addr", four.local_addr())?.port(), io("local_addr", six.local_addr())?.port());
    want(listed("udp6", Ipv6Addr::UNSPECIFIED, six_port, "07")?, "no row in /proc/net/udp6")?;
    io("a mapped address", six.send_to(b"mapped", (mapped, four_port)))?;
    let mut data = [0u8; 16];
    let (n, from) = io("recv_from", four.recv_from(&mut data))?;
    want(data[..n] == *b"mapped" && from == SocketAddr::from((Ipv4Addr::LOCALHOST, six_port)), format!("{n} bytes came from {from}"))?;
    io("the answer", four.send_to(b"answer", from))?;
    let (n, from) = io("recv_from", six.recv_from(&mut data))?;
    want(data[..n] == *b"answer" && from == SocketAddr::from((mapped, four_port)), format!("{n} bytes came from {from}"))?;

    let (only, four) = (Fd::socket(AF_INET6, SOCK_DGRAM, 0)?, Fd::socket(AF_INET, SOCK_DGRAM, 0)?);
    want(only.get_int(IPPROTO_IPV6, IPV6_V6ONLY) == Ok(0), "IPV6_V6ONLY is on by default")?;
    turn_on(&only, &[IPV6_V6ONLY])?;
    ok("bind", only.named(nr::BIND, &name([0; 16], 0, 0)))?;
    let port = own_port(&only)?;
    let mut inet = [0u8; 16];
    inet[..2].copy_from_slice(&(AF_INET as u16).to_ne_bytes());
    inet[2..4].copy_from_slice(&port.to_be_bytes());
    ok("0.0.0.0 beside an IPv6-only socket", four.named(nr::BIND, &inet))?;
    refused("a mapped address through it", only.sendto(b"", Some(&name(mapped.octets(), port, 0))), ENETUNREACH)?;
    Ok(())
}

pub(super) fn raw() -> CaseResult {
    as_user(A, || refused("a user's raw socket", sc(nr::SOCKET, &[AF_INET6, SOCK_RAW, ICMPV6]), EPERM))?;
    let (all, some) = (Fd::socket(AF_INET6, SOCK_RAW, ICMPV6)?, Fd::socket(AF_INET6, SOCK_RAW, ICMPV6)?);
    // A set bit keeps a type out (RFC 3542 section 3.2).
    let mut filter = [0xff; 32];
    filter[usize::from(ECHO_REPLY) / 32 * 4..][..4].copy_from_slice(&(!(1u32 << (ECHO_REPLY % 32))).to_ne_bytes());
    ok("ICMP6_FILTER", some.set(ICMPV6 as i32, ICMP6_FILTER, &filter))?;
    let to = name(LO, 0, 0);
    ok("a raw echo request", all.sendto(&echo(b"raw"), Some(&to)))?;
    // The first socket hears both ways, the second one the reply alone, and
    // the kernel put the checksum in.
    for (sock, kind) in [(&all, ECHO_REQUEST), (&all, ECHO_REPLY), (&some, ECHO_REPLY)] {
        let got = receive(sock, "a raw message", 0, Duration::from_secs(2))?;
        let fits = got.data[0] == kind && got.data[2..4] != [0, 0] && got.data[4..] == echo(b"raw")[4..] && got.from == to;
        want(fits, format!("not type {kind}: {:?} from {:?}", got.data, got.from))?;
    }

    // One sum is wrong and does not arrive. The sender with the option has it
    // made right.
    let (summed, plain) = (Fd::socket(AF_INET6, SOCK_RAW, EXPERIMENT)?, Fd::socket(AF_INET6, SOCK_RAW, EXPERIMENT)?);
    refused("an odd offset", summed.set(IPPROTO_IPV6, IPV6_CHECKSUM, &3i32.to_ne_bytes()), EINVAL)?;
    ok("IPV6_CHECKSUM", summed.set(IPPROTO_IPV6, IPV6_CHECKSUM, &2i32.to_ne_bytes()))?;
    want(summed.get_int(IPPROTO_IPV6, IPV6_CHECKSUM) == Ok(2), "IPV6_CHECKSUM reads back another value")?;
    ok("a wrong sum", plain.sendto(b"\x01\x01\x01\x01wrong", Some(&to)))?;
    ok("a right sum", summed.sendto(b"\x01\x01\x01\x01right", Some(&to)))?;
    let got = receive(&summed, "the summed message", 0, Duration::from_secs(2))?;
    want(got.data[4..] == *b"right" && got.data[2..4] != [1, 1], format!("the summed message is {:?}", got.data))?;

    link_local()?;
    let mut request = GROUP.to_vec();
    request.extend_from_slice(&ETHERNET.to_ne_bytes());
    let listed = || read("/proc/net/igmp6").map(|text| text.contains(&hex(&GROUP)));
    ok("joining", all.set(IPPROTO_IPV6, IPV6_JOIN_GROUP, &request))?;
    refused("joining again", all.set(IPPROTO_IPV6, IPV6_JOIN_GROUP, &request), EADDRINUSE)?;
    want(listed()?, "/proc/net/igmp6 does not list the group")?;
    ok("leaving", all.set(IPPROTO_IPV6, IPV6_LEAVE_GROUP, &request))?;
    refused("leaving again", all.set(IPPROTO_IPV6, IPV6_LEAVE_GROUP, &request), EADDRNOTAVAIL)?;
    want(!listed()?, "/proc/net/igmp6 still lists the group")?;
    Ok(())
}
