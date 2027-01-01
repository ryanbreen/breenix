//! sock_diag(7): the TCP, UDP, raw, UNIX, and packet sockets, for a netlink socket of
//! NETLINK_SOCK_DIAG, and SOCK_DESTROY for the IP ones. `/proc/net/tcp` and its like
//! have the same rows with less in them (`tcp::rows`).
//!
//! Every user may list the sockets of all, as with the tables of proc_pid_net(5). Only
//! one with CAP_NET_ADMIN learns of marks and of a packet socket's filter, may ask for
//! sockets by mark, and may close one.
//!
//! A list is made in parts, as its reader reads it (`Dump`): a short hold of a table for a
//! few sockets at a time, and then each is asked for itself, with no table held. So it
//! takes no more memory than a datagram until then. A socket that changes meanwhile may be
//! missing or there twice, and one that is there all the time is never missing.

use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;

use super::diag::{self, InetWanted, Protocol, Traits, UnixRow, UnixWanted, Wanted, DESTROY};
use super::ip::Ip;
use super::netlink::{requests_by, unsupported, Answer, Options, Refusal, Request, To};
use super::{socket_rows::Inet, tcp};
use crate::process::privilege::{require, Operation};
use crate::process::user_ns::UserNs;
use crate::socket::object::{next_ino, unix_sockets, unix_sockets_before, Socket, SocketProto};
use crate::socket::{icmp, icmp6, packet, udp};
use crate::syscall::errno::{EBUSY, ENOENT, ENOMEM, EOPNOTSUPP, ESTALE};

const AF_INET6: u16 = 10;

/// How many times one datagram may have the sockets walked.
const WALKS: usize = 16;

/// Who asks.
#[derive(Clone)]
struct Reader {
    namespace: UserNs,
    privileged: bool,
}

/// What comes of a datagram: the datagrams that answer it, and a list that goes on after
/// them as it is read.
pub type Reply = (Vec<Vec<u8>>, Option<Dump>);

/// Answer the requests in `data` for the socket with `port`, as
/// `rtnetlink::answer` does its own. `claim` says whether the socket's one list may be this
/// datagram's, which it is from then on.
pub fn answer(
    data: &[u8],
    port: u32,
    options: Options,
    limit: usize,
    mut claim: impl FnMut() -> bool,
) -> Result<Reply, i32> {
    let mut answer = Answer::new(port, limit);
    let reader = Reader {
        namespace: crate::process::namespaces::user_ns(),
        privileged: require(Operation::NetAdmin).is_ok(),
    };
    let (mut walks, mut dump) = (WALKS, None);
    for request in requests_by(data, |request| request.kind != DESTROY) {
        let result = if request.dumps() {
            // As with the firewall's, a socket has one list at a time.
            let begun = if dump.is_some() || !claim() { Err(EBUSY.into()) } else { begin(&request, &reader, &mut walks, port) };
            match begun {
                Ok(mut list) => {
                    // A short one is over at once, and another can follow it.
                    if answer.has_room() {
                        answer.push(list.next(FIRST)?);
                    }
                    dump = Some(list).filter(|list| !list.is_over());
                    continue;
                }
                Err(refusal) => Err(refusal),
            }
        } else {
            carry_out(&request, &reader, &mut walks, &mut answer)
        };
        answer.end(&request, result, options);
        if answer.failed() {
            break;
        }
    }
    Ok((answer.finish()?, dump))
}

fn walk(walks: &mut usize) -> Result<(), Refusal> {
    *walks = walks.checked_sub(1).ok_or(EBUSY)?;
    Ok(())
}

fn begin(request: &Request, reader: &Reader, walks: &mut usize, port: u32) -> Result<Dump, Refusal> {
    let wanted = wanted(request, reader)?;
    walk(walks)?;
    Ok(Dump::new(wanted, reader.clone(), request.into(), port))
}

fn wanted(request: &Request, reader: &Reader) -> Result<Wanted, Refusal> {
    if !matches!(request.kind, DESTROY | diag::BY_FAMILY) {
        return Err(unsupported("Sockets are listed or closed here, and nothing else"));
    }
    Wanted::parse(request, reader.privileged)
}

/// A request for one socket.
fn carry_out(request: &Request, reader: &Reader, walks: &mut usize, answer: &mut Answer) -> Result<(), Refusal> {
    let wanted = wanted(request, reader)?;
    if !matches!(&wanted, Wanted::Inet(one) if !matches!(one.protocol, Protocol::Raw(_))) {
        walk(walks)?;
    }
    match wanted {
        Wanted::Inet(wanted) if request.kind == DESTROY => destroy(&wanted, reader),
        Wanted::Inet(wanted) => {
            let (_, row, socket, info) = find(&wanted)?;
            let own = socket.as_deref().map(|socket| traits(socket, reader));
            answer.inet(request, &wanted, &row, own.as_ref(), info.as_ref().map(|info| &info[..]), reader.privileged);
            Ok(())
        }
        Wanted::Unix(wanted) if request.kind != DESTROY => unix(request, &wanted, reader, answer),
        _ => Err(EOPNOTSUPP.into()),
    }
}

impl Reader {
    fn unix_row(&self, wanted: &UnixWanted, socket: &Socket) -> Result<UnixRow, i32> {
        let SocketProto::Unix(sock) = &socket.proto else { return Err(ENOENT) };
        let mut row = sock.row(socket, wanted.shows_waiting())?;
        (row.uid, row.buffers) = (self.namespace.uid(socket.common.uid), buffers(socket));
        Ok(row)
    }
}

/// A place in a list: a table or a port, and where there. Each kind of socket has its own
/// (`Dump::some`).
type Place = (usize, u64);

/// A socket of a list.
enum One {
    Tcp(tcp::Listed),
    Other(Weak<Socket>),
}

/// A list on its way to a program, made as that reads it.
pub struct Dump {
    wanted: Wanted,
    reader: Reader,
    to: To,
    port: u32,
    connections: tcp::List,
    /// A UDP port's binding has a lower number than this, or the same one. Another socket
    /// has a lower one. So no list goes on for as long as others open.
    newest: u64,
    /// What comes next, or None after the last socket.
    place: Option<Place>,
    ended: bool,
}

/// How much the part of a list has that is made before anyone reads.
const FIRST: usize = 4096;

impl Dump {
    fn new(wanted: Wanted, reader: Reader, to: To, port: u32) -> Self {
        let (v6, info) = match &wanted {
            Wanted::Inet(wanted) => (wanted.v6, wanted.asks_info()),
            _ => (false, false),
        };
        let (place, newest) = match &wanted {
            Wanted::Inet(InetWanted { protocol: Protocol::Tcp, .. }) | Wanted::Unix(_) => ((0, u64::MAX), 0),
            Wanted::Inet(InetWanted { protocol: Protocol::Udp, .. }) => ((0, 0), u64::MAX),
            _ => ((0, 0), next_ino()),
        };
        Self { wanted, reader, to, port, connections: tcp::List::new(v6, info), newest, place: Some(place), ended: false }
    }

    /// Whether all of it has been made.
    pub fn is_over(&self) -> bool {
        self.ended
    }

    /// Its next datagram, of `room` bytes or less unless one socket alone is longer.
    pub fn next(&mut self, room: usize) -> Result<Vec<u8>, i32> {
        let mut answer = Answer::part(self.port, room);
        while let Some(place) = self.place {
            let (some, next) = self.some(place)?;
            for (place, one) in some {
                self.tell(one, &mut answer)?;
                if let Some(full) = answer.full()? {
                    return Ok(full);
                }
                self.place = Some(place);
            }
            self.place = next;
        }
        answer.done(self.to);
        if let Some(full) = answer.full()? {
            return Ok(full);
        }
        self.ended = true;
        Ok(answer.finish()?.pop().unwrap_or_default())
    }

    /// The sockets that a short hold of their table finds from `place` on, each with the
    /// place after it, and where the next ones are.
    fn some(&mut self, place: Place) -> Result<(Vec<(Place, One)>, Option<Place>), i32> {
        let (table, at) = place;
        let mut some = Vec::new();
        let next = match &self.wanted {
            Wanted::Inet(InetWanted { protocol: Protocol::Tcp, .. }) => {
                let out = |(table, end): (usize, usize)| (table, end as u64);
                let (found, next) = self.connections.part((table, at as usize))?;
                some.try_reserve_exact(found.len()).map_err(|_| ENOMEM)?;
                some.extend(found.into_iter().map(|(place, listed)| (out(place), One::Tcp(listed))));
                next.map(out)
            }
            Wanted::Inet(InetWanted { protocol: Protocol::Udp, .. }) => {
                let out = |(port, last): udp::BoundAt| (usize::from(port), last);
                let (found, next) = udp::bound_after((table as u16, at), &mut self.newest)?;
                some.try_reserve_exact(found.len()).map_err(|_| ENOMEM)?;
                some.extend(found.into_iter().map(|(place, socket)| (out(place), One::Other(socket))));
                next.map(out)
            }
            Wanted::Unix(_) => {
                let (found, start) = unix_sockets_before(at as usize)?;
                some.try_reserve_exact(found.len()).map_err(|_| ENOMEM)?;
                some.extend(found.into_iter().map(|(at, socket)| ((0, at as u64), One::Other(socket))));
                (start != 0).then_some((0, start as u64))
            }
            // Only the privileged have these, and they have few: all that are left at once.
            Wanted::Inet(wanted) => {
                by_number(raw_sockets(wanted.v6)?, at, self.newest, &mut some)?;
                None
            }
            Wanted::Packet(_) => {
                by_number(packet::sockets()?, at, self.newest, &mut some)?;
                None
            }
        };
        Ok((some, next))
    }

    /// Write `one` if it is wanted.
    fn tell(&self, one: One, answer: &mut Answer) -> Result<(), i32> {
        let (row, socket, info) = match (&self.wanted, one) {
            (Wanted::Inet(_), One::Tcp((row, owner, info))) => (row, owner.and_then(|owner| owner.upgrade()), info),
            (_, One::Tcp(_)) => return Ok(()),
            (wanted, One::Other(socket)) => {
                // One that is gone is no longer wanted.
                let Some(socket) = socket.upgrade() else { return Ok(()) };
                let row = match wanted {
                    Wanted::Inet(wanted) if (socket.family == AF_INET6) == wanted.v6 => row_of(&socket),
                    Wanted::Inet(_) => None,
                    Wanted::Unix(wanted) => {
                        let row = self.reader.unix_row(wanted, &socket)?;
                        if wanted.states >> row.state & 1 != 0 {
                            answer.unix(self.to, wanted, &row);
                        }
                        None
                    }
                    Wanted::Packet(wanted) => {
                        if let SocketProto::Packet(sock) = &socket.proto {
                            let mut row = sock.row(&socket)?;
                            (row.uid, row.buffers) = (self.reader.namespace.uid(socket.common.uid), buffers(&socket));
                            answer.packet(self.to, wanted, &row, self.reader.privileged);
                        }
                        None
                    }
                };
                let Some(row) = row else { return Ok(()) };
                (row, Some(socket), None)
            }
        };
        let Wanted::Inet(wanted) = &self.wanted else { return Ok(()) };
        // Most requests are for few states, and need no more of the others.
        if !wanted.lists(&row) {
            return Ok(());
        }
        let own = socket.as_deref().map(|socket| traits(socket, &self.reader));
        if wanted.filter.as_ref().is_none_or(|filter| filter.takes(wanted.v6, &row, own.as_ref())) {
            let info = info.as_ref().map(|info| &info[..]);
            answer.inet(self.to, wanted, &row, own.as_ref(), info, self.reader.privileged);
        }
        Ok(())
    }
}

/// Put those of `sockets` in `some` whose numbers are above `last` and below `newest`, the
/// lowest first.
fn by_number(sockets: Vec<Weak<Socket>>, last: u64, newest: u64, some: &mut Vec<(Place, One)>) -> Result<(), i32> {
    some.try_reserve_exact(sockets.len()).map_err(|_| ENOMEM)?;
    for weak in sockets {
        let Some(ino) = weak.upgrade().map(|socket| socket.common.ino()) else { continue };
        if (last + 1..newest).contains(&ino) {
            some.push(((0, ino), One::Other(weak)));
        }
    }
    some.sort_unstable_by_key(|(place, _)| *place);
    Ok(())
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

/// A socket, its row, and the number that no other socket or connection has.
type Found = (u64, Inet, Option<Arc<Socket>>, Option<tcp::info::Info>);

/// The one socket with the ends of a request, and with its cookie if it has one.
fn find(wanted: &InetWanted) -> Result<Found, i32> {
    let (number, row, socket, info) = match wanted.protocol {
        Protocol::Tcp => {
            let (number, (row, owner, info)) = tcp::find(wanted.v6, wanted.local, wanted.peer).ok_or(ENOENT)?;
            (number, row, owner.and_then(|owner| owner.upgrade()), info)
        }
        Protocol::Udp => {
            let socket = udp::find(wanted.v6, wanted.local, wanted.peer)?.ok_or(ENOENT)?;
            (socket.common.ino(), row_of(&socket).ok_or(ENOENT)?, Some(socket), None)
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
            (socket.common.ino(), row_of(&socket).ok_or(ENOENT)?, Some(socket), None)
        }
    };
    let ino = socket.as_ref().map_or(0, |socket| socket.common.ino());
    if wanted.cookie.is_some_and(|cookie| cookie != ino) { Err(ENOENT) } else { Ok((number, row, socket, info)) }
}

/// SOCK_DESTROY: end a socket's connection, or its listening, as if an error had come.
/// Its program still has it, and hears ECONNABORTED.
fn destroy(wanted: &InetWanted, reader: &Reader) -> Result<(), Refusal> {
    let (number, row, socket, _) = find(wanted)?;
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
            if !tcp::tcp_abort(&tcp::ConnectionId { local_ip, local_port, remote_ip, remote_port }, number) {
                return Err(ENOENT.into());
            }
        }
    }
    Ok(())
}

/// One UNIX socket by its inode.
fn unix(request: &Request, wanted: &UnixWanted, reader: &Reader, answer: &mut Answer) -> Result<(), Refusal> {
    if wanted.ino == 0 {
        return Err(super::netlink::malformed("The request names no socket and asks for no list"));
    }
    let sockets = unix_sockets()?;
    let mut sockets = sockets.iter().filter_map(Weak::upgrade);
    let socket = sockets.find(|socket| socket.common.ino() == wanted.ino).ok_or(ENOENT)?;
    let row = reader.unix_row(wanted, &socket)?;
    if row.ino.is_none() {
        return Err(ENOENT.into());
    }
    if wanted.cookie.is_some_and(|cookie| cookie != socket.common.ino()) {
        return Err(ESTALE.into());
    }
    answer.unix(request, wanted, &row);
    Ok(())
}
