//! sock_diag(7): the TCP, UDP, raw, UNIX, and packet sockets, for a netlink socket of
//! NETLINK_SOCK_DIAG, and SOCK_DESTROY for the IP ones. `/proc/net/tcp` and its like
//! have the same rows with less in them (`tcp::rows`).
//!
//! Every user may list the sockets of all, as with the tables of proc_pid_net(5). Only
//! one with CAP_NET_ADMIN learns of marks and of a packet socket's filter, may ask for
//! sockets by mark, and may close one.
//!
//! A list takes a short hold of each table for a few sockets at a time, then asks each
//! socket for itself, with no table held.

use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;

use super::diag::{self, InetWanted, Protocol, Traits, UnixWanted, Wanted, DESTROY};
use super::ip::Ip;
use super::netlink::{requests_by, unsupported, Answer, Options, Refusal, Request};
use super::{socket_rows::Inet, tcp};
use crate::process::privilege::{require, Operation};
use crate::process::user_ns::UserNs;
use crate::socket::object::{unix_sockets, Socket, SocketProto};
use crate::socket::{icmp, icmp6, packet, udp};
use crate::syscall::errno::{EBUSY, ENOENT, EOPNOTSUPP, ESTALE};

const AF_INET6: u16 = 10;

/// How many times one datagram may have the sockets walked.
const WALKS: usize = 16;

/// Who asks.
struct Reader {
    namespace: UserNs,
    privileged: bool,
}

/// Answer the requests in `data` for the socket with `port`, as
/// `rtnetlink::answer` does its own.
pub fn answer(data: &[u8], port: u32, options: Options, limit: usize) -> Result<Vec<Vec<u8>>, i32> {
    let mut answer = Answer::new(port, limit);
    let reader = Reader {
        namespace: crate::process::namespaces::user_ns(),
        privileged: require(Operation::NetAdmin).is_ok(),
    };
    let mut walks = WALKS;
    for request in requests_by(data, |request| request.kind != DESTROY) {
        let result = carry_out(&request, &reader, &mut walks, &mut answer);
        answer.end(&request, result, options);
        if answer.failed() {
            break;
        }
    }
    answer.finish()
}

fn carry_out(request: &Request, reader: &Reader, walks: &mut usize, answer: &mut Answer) -> Result<(), Refusal> {
    let destroys = request.kind == DESTROY;
    if !destroys && request.kind != diag::BY_FAMILY {
        return Err(unsupported("Sockets are listed or closed here, and nothing else"));
    }
    let wanted = Wanted::parse(request, reader.privileged)?;
    let is_walk = !matches!(&wanted, Wanted::Inet(one) if !request.dumps() && !matches!(one.protocol, Protocol::Raw(_)));
    if is_walk {
        *walks = walks.checked_sub(1).ok_or(EBUSY)?;
    }
    match wanted {
        Wanted::Inet(wanted) if destroys => destroy(&wanted, reader),
        _ if destroys => Err(EOPNOTSUPP.into()),
        Wanted::Inet(wanted) if request.dumps() => list(request, &wanted, reader, answer),
        Wanted::Inet(wanted) => {
            let (row, socket, info) = find(&wanted)?;
            let own = socket.as_deref().map(|socket| traits(socket, reader));
            answer.inet(request, &wanted, &row, own.as_ref(), info.as_ref().map(|info| &info[..]), reader.privileged);
            Ok(())
        }
        Wanted::Unix(wanted) => unix(request, &wanted, reader, answer),
        Wanted::Packet(wanted) => {
            for socket in packet::sockets()?.iter().filter_map(Weak::upgrade) {
                let SocketProto::Packet(sock) = &socket.proto else { continue };
                let mut row = sock.row(&socket)?;
                (row.uid, row.buffers) = (reader.namespace.uid(socket.common.uid), buffers(&socket));
                answer.packet(request, &wanted, &row, reader.privileged);
                if answer.failed() {
                    break;
                }
            }
            Ok(())
        }
    }
}

fn buffers(socket: &Socket) -> (u32, u32) {
    let of = |bytes| u32::try_from(bytes).unwrap_or(u32::MAX);
    socket.common.with_opts(|o| (of(o.rcvbuf), of(o.sndbuf)))
}

/// What an IP socket says of itself beside its row.
fn traits(socket: &Socket, reader: &Reader) -> Traits {
    let v6 = socket.family == AF_INET6;
    let (automatic, drops, whole) = match &socket.proto {
        SocketProto::Udp(sock) => {
            let (chosen, drops) = sock.traits();
            (chosen, drops, false)
        }
        SocketProto::Tcp(sock) => (sock.has_chosen_port(), 0, false),
        SocketProto::Icmp(sock) => {
            let (_, (drops, whole)) = sock.row(socket);
            (false, drops, whole)
        }
        SocketProto::Icmp6(sock) => (false, sock.row(socket).1, false),
        _ => (false, 0, false),
    };
    let (rcvbuf, sndbuf) = buffers(socket);
    let is_tcp = matches!(socket.proto, SocketProto::Tcp(_));
    socket.common.with_opts(|o| {
        let bits = [
            (if v6 { o.recverr6 } else { o.recverr }, diag::RECVERR),
            (is_tcp, diag::CONNECTION),
            (whole, diag::WHOLE_PACKETS),
            (if v6 { o.multicast_loop } else { o.multicast_loop4 }, diag::MULTICAST_LOOP),
            (o.transparent, diag::TRANSPARENT),
            (!v6 && o.multicast_all4, diag::MULTICAST_ALL),
        ];
        Traits {
            uid: reader.namespace.uid(socket.common.uid),
            ino: socket.common.ino(),
            automatic,
            device: o.device.map_or(0, |link| link.index() as u32),
            mark: o.mark,
            priority: o.priority as u32,
            tos: o.tos,
            traffic_class: o.traffic_class,
            v6only: o.v6only,
            options: bits.iter().filter(|(on, _)| *on).map(|(_, bit)| bit).sum(),
            rcvbuf,
            sndbuf,
            drops,
            protocol: socket.protocol as u8,
        }
    })
}

/// The row of a UDP socket that has a port, or of a raw one.
fn row_of(socket: &Socket) -> Option<Inet> {
    let common = &socket.common;
    let row = match &socket.proto {
        SocketProto::Udp(sock) => {
            let (local, peer, tx, rx) = sock.endpoints()?;
            Inet::udp(local, peer, tx, rx)
        }
        SocketProto::Icmp(sock) => sock.row(socket).0,
        SocketProto::Icmp6(sock) => sock.row(socket).0,
        _ => return None,
    };
    Some(Inet { shut: u8::from(common.shut_rd()) | u8::from(common.shut_wr()) << 1, ..row })
}

fn raw_sockets(v6: bool) -> Result<Vec<Weak<Socket>>, i32> {
    if v6 { icmp6::raw_sockets() } else { icmp::raw_sockets() }
}

fn list(request: &Request, wanted: &InetWanted, reader: &Reader, answer: &mut Answer) -> Result<(), Refusal> {
    let filter = wanted.filter.as_ref();
    let takes = |row: &Inet, own: Option<&Traits>| {
        wanted.lists(row) && filter.is_none_or(|filter| filter.takes(wanted.v6, row, own))
    };
    let mut tell = |row: &Inet, socket: Option<&Socket>, info: Option<&[u8]>| {
        // Most requests are for few states, and need no more of the others.
        if !wanted.lists(row) {
            return true;
        }
        let own = socket.map(|socket| traits(socket, reader));
        if takes(row, own.as_ref()) {
            answer.inet(request, wanted, row, own.as_ref(), info, reader.privileged);
        }
        !answer.failed()
    };
    let sockets = match wanted.protocol {
        Protocol::Tcp if wanted.asks_info() => {
            for (row, owner, info) in tcp::rows_and_info(wanted.v6)? {
                let owner = owner.and_then(|owner| owner.upgrade());
                if !tell(&row, owner.as_deref(), info.as_ref().map(|info| &info[..])) {
                    break;
                }
            }
            return Ok(());
        }
        Protocol::Tcp => {
            for (row, owner) in tcp::rows(wanted.v6)? {
                let owner = owner.and_then(|owner| owner.upgrade());
                if !tell(&row, owner.as_deref(), None) {
                    break;
                }
            }
            return Ok(());
        }
        Protocol::Udp => udp::bound_sockets()?,
        Protocol::Raw(_) => raw_sockets(wanted.v6)?,
    };
    for socket in sockets.iter().filter_map(Weak::upgrade) {
        if (socket.family == AF_INET6) != wanted.v6 {
            continue;
        }
        if let Some(row) = row_of(&socket) {
            if !tell(&row, Some(&*socket), None) {
                break;
            }
        }
    }
    Ok(())
}

type Found = (Inet, Option<Arc<Socket>>, Option<tcp::info::Info>);

/// The one socket with the ends of a request, and with its cookie if it has one.
fn find(wanted: &InetWanted) -> Result<Found, i32> {
    let (row, socket, info) = match wanted.protocol {
        Protocol::Tcp => {
            let (row, owner, info) = tcp::find(wanted.v6, wanted.local, wanted.peer).ok_or(ENOENT)?;
            (row, owner.and_then(|owner| owner.upgrade()), info)
        }
        Protocol::Udp => {
            let socket = udp::find(wanted.v6, wanted.local, wanted.peer)?.ok_or(ENOENT)?;
            (row_of(&socket).ok_or(ENOENT)?, Some(socket), None)
        }
        Protocol::Raw(protocol) => {
            // Several may have the same protocol and ends, and only the cookie tells
            // them apart.
            let is_it = |socket: &Arc<Socket>| {
                let same = |own: Ip, asked: Ip| own == asked || own.is_any() && asked.is_any();
                socket.protocol == u16::from(protocol)
                    && wanted.cookie.is_none_or(|cookie| cookie == socket.common.ino())
                    && row_of(socket).is_some_and(|row| same(row.local.0, wanted.local.0) && same(row.peer.0, wanted.peer.0))
            };
            let socket = raw_sockets(wanted.v6)?.iter().filter_map(Weak::upgrade).find(is_it).ok_or(ENOENT)?;
            (row_of(&socket).ok_or(ENOENT)?, Some(socket), None)
        }
    };
    let ino = socket.as_ref().map_or(0, |socket| socket.common.ino());
    if wanted.cookie.is_some_and(|cookie| cookie != ino) { Err(ENOENT) } else { Ok((row, socket, info)) }
}

/// SOCK_DESTROY: end a socket's connection, or its listening, as if an error had come.
/// Its program still has it, and hears ECONNABORTED.
fn destroy(wanted: &InetWanted, reader: &Reader) -> Result<(), Refusal> {
    let (row, socket, _) = find(wanted)?;
    if !reader.privileged {
        require(Operation::NetAdmin).map_err(|errno| errno as i32)?;
    }
    match socket.as_deref().map(|socket| (socket, &socket.proto)) {
        Some((socket, SocketProto::Udp(sock))) => sock.abort(socket),
        Some((socket, SocketProto::Icmp(sock))) => sock.abort(socket),
        Some((socket, SocketProto::Icmp6(sock))) => sock.abort(socket),
        Some((socket, SocketProto::Tcp(sock))) if row.state == super::socket_rows::LISTEN => sock.abort_listening(socket),
        _ => {
            let ((local_ip, local_port), (remote_ip, remote_port)) = (row.local, row.peer);
            if !tcp::tcp_abort(&tcp::ConnectionId { local_ip, local_port, remote_ip, remote_port }) {
                return Err(ENOENT.into());
            }
        }
    }
    Ok(())
}

/// A list of UNIX sockets, or one by its inode.
fn unix(request: &Request, wanted: &UnixWanted, reader: &Reader, answer: &mut Answer) -> Result<(), Refusal> {
    let sockets = unix_sockets()?;
    let mut sockets = sockets.iter().filter_map(Weak::upgrade);
    let row = |socket: &Socket| {
        let SocketProto::Unix(sock) = &socket.proto else { return Err(ENOENT) };
        let mut row = sock.row(socket, wanted.shows_waiting())?;
        (row.uid, row.buffers) = (reader.namespace.uid(socket.common.uid), buffers(socket));
        Ok(row)
    };
    if !request.dumps() {
        if wanted.ino == 0 {
            return Err(super::netlink::malformed("The request names no socket and asks for no list"));
        }
        let socket = sockets.find(|socket| socket.common.ino() == u64::from(wanted.ino)).ok_or(ENOENT)?;
        let row = row(&socket)?;
        if row.ino.is_none() {
            return Err(ENOENT.into());
        }
        if wanted.cookie.is_some_and(|cookie| cookie != socket.common.ino()) {
            return Err(ESTALE.into());
        }
        answer.unix(request, wanted, &row);
        return Ok(());
    }
    for socket in sockets {
        let row = row(&socket)?;
        if wanted.states >> row.state & 1 != 0 {
            answer.unix(request, wanted, &row);
        }
        if answer.failed() {
            break;
        }
    }
    Ok(())
}
