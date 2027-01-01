//! Packet sockets (packet(7)): AF_PACKET, SOCK_RAW for whole Ethernet frames
//! and SOCK_DGRAM for what follows the Ethernet header.
//!
//! What they do here:
//! - Only a privileged process opens one (EPERM), as packet(7) requires
//!   CAP_NET_RAW. The protocol socket(2) and bind(2) give is an ethertype in
//!   network order: ETH_P_ALL takes frames of any type, 0 takes no frame.
//! - A socket receives the frames the ports receive, and those they send except
//!   the socket's own, each with a `struct sockaddr_ll` saying who sent it and
//!   how it was addressed (PACKET_HOST, BROADCAST, MULTICAST, OTHERHOST,
//!   OUTGOING). A frame to a multicast group passes only when the host takes
//!   the group or a socket asks for it.
//! - A packet that goes through `lo` is received twice, on its way out and on
//!   its way in, behind an Ethernet header without addresses. One that `lo` had no
//!   room for is not. Of what the host sends, a socket for one ethertype sees
//!   nothing, as on Linux.
//! - A tunnel device's packets are seen as a port's are. A TUN's have no header and
//!   no addresses.
//! - PACKET_ADD_MEMBERSHIP asks a port for a group, for all groups, or for
//!   every frame (promiscuous mode), until PACKET_DROP_MEMBERSHIP or the
//!   socket's end. What it brings, every packet socket receives.
//! - SO_ATTACH_FILTER's program (`filter.rs`) picks and cuts what is queued,
//!   and SO_LOCK_FILTER keeps it.
//! - PACKET_STATISTICS counts the packets, and among them those that found no
//!   room, since it was last asked. SO_TIMESTAMP and SO_TIMESTAMPNS tell when a
//!   packet came.
//! - A send goes out of its interface as it is (SOCK_RAW) or behind the header
//!   built from the destination's address and protocol (SOCK_DGRAM).
//!
//! Not here: the rings of PACKET_RX_RING and PACKET_TX_RING, PACKET_AUXDATA,
//! and PACKET_FANOUT, which are ENOPROTOOPT. connect, listen, accept, shutdown,
//! and getpeername are EOPNOTSUPP, as Linux answered them.
//!
//! Lock order: the registry, a socket's state, and then what the sockets ask of the
//! device together (`ASKED`).

use alloc::collections::VecDeque;
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicUsize, Ordering};

use super::addr::SockAddr;
use super::datagram::{now, poll_bits};
use super::filter::{self, Filter};
use super::object::{OptBuf, ProtoOps, RecvMsg, SendMsg, Socket, SocketProto};
use super::opts::{int_value, SOL_SOCKET, SO_DETACH_FILTER, SO_LOCK_FILTER};
use super::wait::wait_until;
use crate::net::diag::{self, PacketRow};
use crate::net::ethernet::{ETHERTYPE_IPV4, ETHERTYPE_IPV6};
use crate::net::interface::{Kind, Link, Tunnel, MAX_PORTS};
use crate::net::link_layer::{
    self, Frame, LinkAddr, AF_PACKET, ARPHRD_ETHER, ARPHRD_LOOPBACK, ARPHRD_NONE, ETHERNET_HEADER,
    PACKET_MULTICAST, PACKET_OTHERHOST,
};
use crate::process::privilege::{require, Operation};
use crate::sync::IrqSpinLock;
use crate::syscall::errno::{
    EAGAIN, EINVAL, EMSGSIZE, ENETDOWN, ENOBUFS, ENODEV, ENOENT, ENOMEM, ENOPROTOOPT, ENXIO, EOPNOTSUPP, EPERM,
};

const SOCK_RAW: u16 = 3;
// send(2) and recv(2).
const MSG_OOB: u32 = 0x1;
const MSG_PEEK: u32 = 0x2;
const MSG_TRUNC: u32 = 0x20;
const MSG_DONTWAIT: u32 = 0x40;
const MSG_ERRQUEUE: u32 = 0x2000;
/// SOL_PACKET and its options (the libc crate's numbers).
const SOL_PACKET: i32 = 263;
const PACKET_ADD_MEMBERSHIP: i32 = 1;
const PACKET_DROP_MEMBERSHIP: i32 = 2;
const PACKET_STATISTICS: i32 = 6;
// What a membership asks for (packet(7)).
const PACKET_MR_MULTICAST: u16 = 0;
const PACKET_MR_PROMISC: u16 = 1;
const PACKET_MR_ALLMULTI: u16 = 2;
/// Another address for this host, for which a port has to take every frame.
const PACKET_MR_UNICAST: u16 = 3;
/// The interface index SIOCGIFINDEX gives `lo`.
const LOOPBACK_INDEX: i32 = 1;

/// The card's port with this interface index.
fn port(ifindex: i32) -> Option<Link> {
    crate::net::link_of(ifindex).filter(|link| link.is_port())
}

struct Received {
    from: LinkAddr,
    /// When it came: nanoseconds since the epoch.
    time: u64,
    data: Vec<u8>,
}

/// A struct packet_mreq: what a socket asks of an interface.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Membership {
    ifindex: i32,
    kind: u16,
    len: u16,
    addr: [u8; 8],
}

impl Membership {
    /// The most of one socket.
    const MAX: usize = 64;

    /// EINVAL for less than the structure, and for an address longer than it.
    fn parse(value: &[u8]) -> Result<Self, i32> {
        let value: &[u8; 16] = value.first_chunk().ok_or(EINVAL)?;
        let [a, b, c, d, kind @ .., e, f, _, _, _, _, _, _, _, _] = *value;
        let mut addr = [0; 8];
        addr.copy_from_slice(&value[8..]);
        let len = u16::from_ne_bytes([e, f]);
        if usize::from(len) > addr.len() {
            return Err(EINVAL);
        }
        Ok(Self { ifindex: i32::from_ne_bytes([a, b, c, d]), kind: u16::from_ne_bytes(kind), len, addr })
    }

    fn group(&self) -> [u8; 6] {
        core::array::from_fn(|n| self.addr[n])
    }
}

/// What the packet sockets ask of a port together: how many ask for every
/// frame, how many for every group, and the groups that others ask for, one as
/// often as it is asked for.
struct Asked {
    promiscuous: usize,
    all: usize,
    groups: Vec<[u8; 6]>,
}

static ASKED: IrqSpinLock<[Asked; MAX_PORTS]> =
    IrqSpinLock::new([const { Asked { promiscuous: 0, all: 0, groups: Vec::new() } }; MAX_PORTS]);

/// Whether the sockets ask the port `link` for multicast groups, and for every
/// frame.
pub fn asks(link: Link) -> (bool, bool) {
    let Some(port) = link.port() else { return (false, false) };
    let asked = &ASKED.lock()[port];
    (asked.all != 0 || !asked.groups.is_empty(), asked.promiscuous != 0)
}

/// Whether a socket asks the port `link` for the group of a frame to `mac`.
fn asks_for(link: Link, mac: &[u8; 6]) -> bool {
    let Some(port) = link.port() else { return false };
    let asked = &ASKED.lock()[port];
    asked.promiscuous != 0 || asked.all != 0 || asked.groups.contains(mac)
}

/// Have what `membership` says among what is asked of its port, or no longer. `lo`
/// has it all. `apply_multicast_filter` tells the device afterward.
fn ask(membership: &Membership, more: bool) -> Result<(), i32> {
    let Some(port) = port(membership.ifindex).and_then(Link::port) else {
        return Ok(());
    };
    let asked = &mut ASKED.lock()[port];
    let count = |count: &mut usize| *count = if more { *count + 1 } else { count.saturating_sub(1) };
    match membership.kind {
        PACKET_MR_PROMISC | PACKET_MR_UNICAST => count(&mut asked.promiscuous),
        PACKET_MR_ALLMULTI => count(&mut asked.all),
        PACKET_MR_MULTICAST if more => {
            asked.groups.try_reserve(1).map_err(|_| ENOBUFS)?;
            asked.groups.push(membership.group());
        }
        PACKET_MR_MULTICAST => {
            if let Some(at) = asked.groups.iter().position(|group| *group == membership.group()) {
                asked.groups.swap_remove(at);
            }
        }
        _ => {}
    }
    Ok(())
}

struct State {
    /// The ethertype taken, in host order; 0 takes no frame.
    protocol: u16,
    /// The interface bind(2) named; 0 for any.
    ifindex: i32,
    rx: VecDeque<Received>,
    /// What `rx` holds, each frame's bookkeeping included.
    bytes: usize,
    /// PACKET_STATISTICS: the frames taken, and those of them that found no
    /// room, since it was last read.
    packets: u32,
    dropped: u32,
    filter: Option<Filter>,
    /// SO_LOCK_FILTER: the filter stays as it is.
    locked: bool,
    memberships: Vec<Membership>,
}

impl State {
    const OVERHEAD: usize = core::mem::size_of::<Received>();

    const fn new(protocol: u16) -> Self {
        Self {
            protocol,
            ifindex: 0,
            rx: VecDeque::new(),
            bytes: 0,
            packets: 0,
            dropped: 0,
            filter: None,
            locked: false,
            memberships: Vec::new(),
        }
    }

    fn clear(&mut self) {
        self.rx.clear();
        self.bytes = 0;
    }
}

pub struct PacketSock {
    raw: bool,
    state: IrqSpinLock<State>,
}

static REGISTRY: IrqSpinLock<Vec<Weak<Socket>>> = IrqSpinLock::new(Vec::new());
/// The length of `REGISTRY`, so that frames pass without a lock while no
/// packet socket is open.
static ENTRIES: AtomicUsize = AtomicUsize::new(0);

fn with_registry<R>(f: impl FnOnce(&mut Vec<Weak<Socket>>) -> R) -> R {
    let mut entries = REGISTRY.lock();
    let result = f(&mut entries);
    ENTRIES.store(entries.len(), Ordering::Release);
    result
}

/// The open sockets, or ENOMEM without memory for the list.
pub fn sockets() -> Result<Vec<Weak<Socket>>, i32> {
    with_registry(|entries| {
        let mut list = Vec::new();
        list.try_reserve_exact(entries.len()).map_err(|_| ENOMEM)?;
        list.extend(entries.iter().cloned());
        Ok(list)
    })
}

/// Whether any packet socket is open, so that a frame is worth tapping.
pub fn any_open() -> bool {
    ENTRIES.load(Ordering::Acquire) != 0
}

/// socket(AF_PACKET, `kind`, `protocol`), where `protocol` is the ethertype
/// in network order, for a privileged caller. `check_kind` admitted the type.
pub fn open(kind: u16, protocol: u16) -> Result<Arc<Socket>, i32> {
    require(Operation::RawSocket).map_err(|errno| errno as i32)?;
    let sock = PacketSock {
        raw: kind == SOCK_RAW,
        state: IrqSpinLock::new(State::new(u16::from_be(protocol))),
    };
    let sk = Socket::new(AF_PACKET, kind, protocol, SocketProto::Packet(sock))?;
    with_registry(|entries| {
        entries.retain(|entry| entry.strong_count() != 0);
        entries.try_reserve(1).map_err(|_| ENOBUFS)?;
        entries.push(Arc::downgrade(&sk));
        Ok::<(), i32>(())
    })?;
    Ok(sk)
}

/// Give `bytes`, a frame that the port `link` received (or sent, `outgoing`), to
/// the packet sockets that take it, except `sender`.
pub fn tap(link: Link, bytes: &[u8], outgoing: bool, sender: Option<&Socket>) {
    if !any_open() {
        return;
    }
    let Some(own) = crate::net::link_mac(link) else {
        return;
    };
    let Some(frame) = Frame::of(bytes, own, outgoing) else {
        return;
    };
    let passes = |mac| crate::net::passes_multicast(link, mac) || asks_for(link, mac);
    if frame.pkttype == PACKET_MULTICAST && !bytes.first_chunk().is_some_and(passes) {
        return;
    }
    offer(&frame, link.index(), sender.map(core::ptr::from_ref));
}

/// The same for `bytes`, which went by the tunnel device `link`.
pub fn tap_link(link: Link, bytes: &[u8], outgoing: bool, sender: Option<&Socket>) {
    if !any_open() {
        return;
    }
    let Some(tunnel) = tunnel(link.index()) else { return };
    let frame = match tunnel.kind {
        Kind::Tun => Frame::bare(bytes, outgoing),
        Kind::Tap => Frame::of(bytes, tunnel.mac, outgoing),
    };
    if let Some(frame) = frame {
        offer(&frame, link.index(), sender.map(core::ptr::from_ref));
    }
}

/// The tunnel device with this index, up or down.
fn tunnel(ifindex: i32) -> Option<Tunnel> {
    let tunnels = crate::net::control::tunnels();
    tunnels.as_slice().iter().find(|tunnel| i32::from(tunnel.index) == ifindex).copied()
}

/// What packet sockets see of a packet that goes through `lo` besides itself. It
/// waits with the packet, and `tap` shows both.
pub struct Looped {
    header: [u8; ETHERNET_HEADER],
    /// The packet socket that built the frame, which sees only its way in.
    sender: Option<Weak<Socket>>,
}

impl Looped {
    /// Of a packet that the stack sends. None while no packet socket is open.
    pub fn of(packet: &[u8]) -> Option<Self> {
        let v6 = packet.first().is_some_and(|first| first >> 4 == 6);
        let ethertype = if v6 { ETHERTYPE_IPV6 } else { ETHERTYPE_IPV4 };
        any_open().then(|| Self { header: link_layer::header([0; 6], [0; 6], ethertype), sender: None })
    }

    /// Of the packet in a frame that `sender` built with this header.
    pub fn sent_by(header: [u8; ETHERNET_HEADER], sender: &Arc<Socket>) -> Self {
        Self { header, sender: Some(Arc::downgrade(sender)) }
    }

    /// Whether `lo` keeps the frame for this host.
    pub fn is_for_this_host(&self) -> bool {
        Frame::of(&self.header, [0; 6], false).is_some_and(|frame| frame.pkttype != PACKET_OTHERHOST)
    }

    /// Show the packet sockets `packet` on its way out, and on its way in.
    pub fn tap(self, packet: &[u8]) {
        let mut bytes = Vec::new();
        if !any_open() || bytes.try_reserve_exact(ETHERNET_HEADER + packet.len()).is_err() {
            return;
        }
        bytes.extend_from_slice(&self.header);
        bytes.extend_from_slice(packet);
        let sender = self.sender.as_ref().map(Weak::as_ptr);
        for (outgoing, sender) in [(true, sender), (false, None)] {
            if let Some(frame) = Frame::of(&bytes, [0; 6], outgoing) {
                offer(&frame, LOOPBACK_INDEX, sender);
            }
        }
    }
}

fn offer(frame: &Frame, ifindex: i32, sender: Option<*const Socket>) {
    let time = now();
    let mut sockets = Vec::new();
    {
        let entries = REGISTRY.lock();
        if sockets.try_reserve_exact(entries.len()).is_err() {
            return;
        }
        sockets.extend(entries.iter().cloned());
    }
    for weak in sockets {
        // Outside the registry: dropping the last reference enters it.
        let Some(sk) = weak.upgrade() else {
            continue;
        };
        if sender == Some(Arc::as_ptr(&sk)) {
            continue;
        }
        if let SocketProto::Packet(sock) = &sk.proto {
            if sock.deliver(&sk, frame, ifindex, time) {
                sk.common.notify_readable();
            }
        }
    }
}

impl PacketSock {
    fn with_state<R>(&self, f: impl FnOnce(&mut State) -> R) -> R {
        f(&mut self.state.lock())
    }

    /// What /proc/net/packet and sock_diag(7) tell of it.
    pub(crate) fn row(&self, sk: &Socket) -> Result<PacketRow, i32> {
        let mut memberships: Vec<diag::Membership> = Vec::new();
        memberships.try_reserve_exact(Membership::MAX).map_err(|_| ENOMEM)?;
        self.with_state(|s| {
            for &Membership { ifindex, kind, len, addr: address } in &s.memberships {
                let index = ifindex as u32;
                match memberships.iter_mut().find(|m| (m.index, m.kind, m.len, m.address) == (index, kind, len, address)) {
                    Some(same) => same.count += 1,
                    None => memberships.push(diag::Membership { index, count: 1, kind, len, address }),
                }
            }
            Ok(PacketRow {
                kind: sk.kind as u8,
                protocol: s.protocol,
                ino: sk.common.ino(),
                index: s.ifindex as u32,
                running: s.protocol != 0,
                rx: s.bytes,
                memberships,
                filter: s.filter.as_ref().map(Filter::program).transpose()?,
                ..PacketRow::default()
            })
        })
    }

    /// The state for a deferred release, leaving this one empty.
    pub(crate) fn detach(&mut self) -> Self {
        let state = core::mem::replace(self.state.get_mut(), State::new(0));
        Self { raw: self.raw, state: IrqSpinLock::new(state) }
    }

    /// Queue `frame`, which passed the interface `ifindex` at `time`, if this
    /// socket takes it; true when queued.
    fn deliver(&self, sk: &Socket, frame: &Frame, ifindex: i32, time: u64) -> bool {
        let limit = sk.common.rcvbuf();
        let hatype = match frame.header {
            0 => ARPHRD_NONE,
            _ if ifindex == LOOPBACK_INDEX => ARPHRD_LOOPBACK,
            _ => ARPHRD_ETHER,
        };
        self.with_state(|s| {
            if !frame.wanted_by(s.protocol) || s.ifindex != 0 && s.ifindex != ifindex {
                return false;
            }
            let mut data = frame.data(self.raw);
            if let Some(filter) = &s.filter {
                let taken = filter.run(&filter::Packet {
                    frame: frame.bytes,
                    start: frame.bytes.len() - data.len(),
                    network: frame.header,
                    protocol: frame.ethertype,
                    kind: frame.pkttype,
                    interface: ifindex,
                    hardware: hatype,
                });
                if taken == 0 {
                    return false;
                }
                data = &data[..data.len().min(taken as usize)];
            }
            s.packets = s.packets.wrapping_add(1);
            let mut copy = Vec::new();
            if s.bytes > limit || s.rx.try_reserve(1).is_err() || copy.try_reserve_exact(data.len()).is_err() {
                s.dropped = s.dropped.wrapping_add(1);
                return false;
            }
            copy.extend_from_slice(data);
            s.bytes += copy.len() + State::OVERHEAD;
            s.rx.push_back(Received { from: frame.source(ifindex, hatype), time, data: copy });
            true
        })
    }

    /// SO_ATTACH_FILTER: take only what `program` says, from now on. EPERM once
    /// the filter is locked.
    pub fn attach(&self, program: &[u8]) -> Result<(), i32> {
        self.replace_filter(Some(Filter::check(program)?))
    }

    fn replace_filter(&self, mut filter: Option<Filter>) -> Result<(), i32> {
        // The old one is freed after the lock.
        self.with_state(|s| {
            if s.locked {
                return Err(EPERM);
            }
            if filter.is_none() && s.filter.is_none() {
                return Err(ENOENT);
            }
            core::mem::swap(&mut s.filter, &mut filter);
            Ok(())
        })
    }

    /// PACKET_ADD_MEMBERSHIP. ENODEV for index 0 and one that no interface has. The
    /// socket's list and what is asked of the device change together, so whoever
    /// takes it off the list, in another thread too, takes back what it asked for.
    fn join(&self, membership: Membership) -> Result<(), i32> {
        crate::net::control::bound_link(membership.ifindex)?.ok_or(ENODEV)?;
        self.with_state(|s| {
            if s.memberships.len() >= Membership::MAX {
                return Err(ENOBUFS);
            }
            s.memberships.try_reserve(1).map_err(|_| ENOBUFS)?;
            ask(&membership, true)?;
            s.memberships.push(membership);
            Ok(())
        })?;
        crate::net::apply_multicast_filter();
        Ok(())
    }

    /// PACKET_DROP_MEMBERSHIP: one of those that are alike. Linux answered nothing
    /// else to one the socket does not have.
    fn leave(&self, membership: &Membership) -> Result<(), i32> {
        self.with_state(|s| {
            let Some(at) = s.memberships.iter().position(|had| had == membership) else {
                return Ok(());
            };
            s.memberships.swap_remove(at);
            ask(membership, false)
        })?;
        crate::net::apply_multicast_filter();
        Ok(())
    }

    /// What a send gives a tunnel device: a TUN takes `data` as it is, whatever the
    /// socket's kind, and a TAP what `frame` makes.
    fn tunnel_frame(
        &self,
        data: &[u8],
        to: Option<&LinkAddr>,
        protocol: u16,
        tunnel: &Tunnel,
    ) -> Result<Vec<u8>, i32> {
        let mtu = tunnel.mtu as usize;
        if tunnel.kind == Kind::Tap {
            return self.frame(data, to, protocol, Some(tunnel.mac), mtu);
        }
        if data.len() > mtu {
            return Err(EMSGSIZE);
        }
        let mut packet = Vec::new();
        packet.try_reserve_exact(data.len()).map_err(|_| ENOBUFS)?;
        packet.extend_from_slice(data);
        Ok(packet)
    }

    /// The frame a send puts on the wire: `data` itself on SOCK_RAW, or
    /// `data` behind the header to `to`'s address with its protocol, or the
    /// socket's, on SOCK_DGRAM, from `src`, where a packet has at most `mtu`
    /// bytes.
    fn frame(
        &self,
        data: &[u8],
        to: Option<&LinkAddr>,
        protocol: u16,
        src: Option<[u8; 6]>,
        mtu: usize,
    ) -> Result<Vec<u8>, i32> {
        let mut frame = Vec::new();
        if self.raw {
            if data.len() < ETHERNET_HEADER {
                return Err(EINVAL);
            }
            if data.len() > ETHERNET_HEADER + mtu {
                return Err(EMSGSIZE);
            }
            frame.try_reserve_exact(data.len()).map_err(|_| ENOBUFS)?;
            frame.extend_from_slice(data);
            return Ok(frame);
        }
        let dst = to.and_then(LinkAddr::mac).ok_or(EINVAL)?;
        if data.len() > mtu {
            return Err(EMSGSIZE);
        }
        let ethertype = to.map(|to| to.protocol).filter(|&p| p != 0).unwrap_or(protocol);
        let src = src.ok_or(ENXIO)?;
        frame.try_reserve_exact(ETHERNET_HEADER + data.len()).map_err(|_| ENOBUFS)?;
        frame.extend_from_slice(&link_layer::header(dst, src, ethertype));
        frame.extend_from_slice(data);
        Ok(frame)
    }
}

/// The address an `AF_PACKET` call names; another family is EINVAL.
fn link_addr(addr: &SockAddr) -> Result<LinkAddr, i32> {
    match addr {
        SockAddr::Packet(addr) => Ok(*addr),
        _ => Err(EINVAL),
    }
}

impl ProtoOps for PacketSock {
    fn notifies(&self) -> bool {
        true
    }

    /// Choose the interface and protocol: ifindex 0 is any interface, and
    /// protocol 0 keeps the socket's. ENODEV for an index no present
    /// interface has: `eth0`'s while no network device is attached.
    fn bind(&self, _sk: &Arc<Socket>, addr: &SockAddr) -> Result<(), i32> {
        let addr = link_addr(addr)?;
        crate::net::control::bound_link(addr.ifindex)?;
        self.with_state(|s| {
            s.ifindex = addr.ifindex;
            if addr.protocol != 0 {
                s.protocol = addr.protocol;
            }
        });
        Ok(())
    }

    fn connect(&self, _sk: &Arc<Socket>, _addr: &SockAddr, _nonblock: bool) -> Result<(), i32> {
        Err(EOPNOTSUPP)
    }

    fn sendmsg(&self, sk: &Arc<Socket>, msg: &mut SendMsg) -> Result<usize, i32> {
        if msg.flags & MSG_OOB != 0 {
            return Err(EOPNOTSUPP);
        }
        let to = msg.dest.as_ref().map(link_addr).transpose()?;
        let (bound, protocol) = self.with_state(|s| (s.ifindex, s.protocol));
        let ifindex = to.map_or(bound, |to| to.ifindex);
        // packet(7) lists ENOTCONN for no interface address, but Linux was
        // observed to answer ENXIO to an omitted one, index 0, and an unknown
        // index alike.
        match (ifindex, port(ifindex)) {
            (LOOPBACK_INDEX, _) => {
                let config = crate::net::config();
                if !config.loopback_up {
                    return Err(ENETDOWN);
                }
                let mtu = config.loopback_mtu as usize;
                let frame = self.frame(msg.data, to.as_ref(), protocol, Some([0; 6]), mtu)?;
                crate::net::loop_frame(&frame, sk).map_err(|_| ENOBUFS)?;
            }
            (_, Some(link)) => {
                if !crate::net::ethernet_up(link) {
                    return Err(ENETDOWN);
                }
                let mtu = usize::from(crate::net::config().mtu_by(link));
                let frame = self.frame(msg.data, to.as_ref(), protocol, crate::net::link_mac(link), mtu)?;
                crate::net::packet_transmit(link, &frame, sk).map_err(|_| ENOBUFS)?;
            }
            _ => {
                let tunnel = tunnel(ifindex).ok_or(ENXIO)?;
                if !tunnel.up {
                    return Err(ENETDOWN);
                }
                let packet = self.tunnel_frame(msg.data, to.as_ref(), protocol, &tunnel)?;
                crate::net::tunnel::give_from(Link::Tunnel(tunnel.index), packet, sk).map_err(|_| ENOBUFS)?;
            }
        }
        Ok(msg.data.len())
    }

    fn recvmsg(&self, sk: &Arc<Socket>, msg: &mut RecvMsg) -> Result<usize, i32> {
        if msg.flags & MSG_OOB != 0 {
            return Err(EOPNOTSUPP);
        }
        if msg.flags & MSG_ERRQUEUE != 0 {
            return Err(EAGAIN);
        }
        let nonblock = msg.nonblock || msg.flags & MSG_DONTWAIT != 0;
        let stamp = sk.common.with_opts(|o| o.stamp);
        wait_until(sk, nonblock, sk.common.rcv_deadline(), || {
            let pending = sk.common.take_error();
            if pending != 0 {
                return Some(Err(pending));
            }
            self.with_state(|s| {
                let received = s.rx.front()?;
                let len = received.data.len();
                let n = len.min(msg.cap);
                if msg.data.try_reserve(n).is_err() {
                    return Some(Err(ENOMEM));
                }
                msg.data.extend_from_slice(&received.data[..n]);
                if n < len {
                    msg.out_flags |= MSG_TRUNC;
                }
                msg.from = Some(SockAddr::Packet(received.from));
                if let Some(stamp) = stamp {
                    stamp.tell(received.time, &mut msg.control);
                }
                if msg.flags & MSG_PEEK == 0 {
                    s.rx.pop_front();
                    s.bytes -= len + State::OVERHEAD;
                }
                Some(Ok(if msg.flags & MSG_TRUNC != 0 { len } else { n }))
            })
        })
    }

    fn shutdown(&self, _sk: &Arc<Socket>, _how: u8) -> Result<(), i32> {
        Err(EOPNOTSUPP)
    }

    /// The protocol and interface, and the interface's hardware address: as
    /// Linux reported, the structure up to the end of that address.
    fn try_local_name(&self, _sk: &Socket) -> Result<SockAddr, i32> {
        let (protocol, ifindex) = self.with_state(|s| (s.protocol, s.ifindex));
        let mut addr = [0; 8];
        let (hatype, halen) = match (ifindex, port(ifindex)) {
            (LOOPBACK_INDEX, _) => (ARPHRD_LOOPBACK, 6),
            (_, Some(link)) => match crate::net::link_mac(link) {
                Some(mac) => {
                    addr[..6].copy_from_slice(&mac);
                    (ARPHRD_ETHER, 6)
                }
                None => (ARPHRD_ETHER, 0),
            },
            _ => match tunnel(ifindex) {
                Some(Tunnel { kind: Kind::Tap, mac, .. }) => {
                    addr[..6].copy_from_slice(&mac);
                    (ARPHRD_ETHER, 6)
                }
                Some(_) => (ARPHRD_NONE, 0),
                None => (0, 0),
            },
        };
        Ok(SockAddr::Packet(LinkAddr {
            protocol,
            ifindex,
            hatype,
            pkttype: 0,
            halen,
            addr,
            whole: false,
        }))
    }

    fn peer_name(&self, _sk: &Socket) -> Result<SockAddr, i32> {
        Err(EOPNOTSUPP)
    }

    fn poll(&self, sk: &Socket) -> u16 {
        let readable = self.with_state(|s| !s.rx.is_empty());
        poll_bits(sk, readable, true, false)
    }

    fn getsockopt(&self, _sk: &Socket, level: i32, name: i32, out: &mut OptBuf) -> Result<(), i32> {
        match (level, name) {
            // Reading it starts the count anew (packet(7)).
            (SOL_PACKET, PACKET_STATISTICS) => {
                let (packets, dropped) =
                    self.with_state(|s| (core::mem::take(&mut s.packets), core::mem::take(&mut s.dropped)));
                out.put([packets, dropped].map(u32::to_ne_bytes).as_flattened());
                Ok(())
            }
            (SOL_SOCKET, SO_LOCK_FILTER) => {
                out.put_int(self.with_state(|s| s.locked).into());
                Ok(())
            }
            _ => Err(ENOPROTOOPT),
        }
    }

    /// SO_ATTACH_FILTER, whose program is elsewhere, is `attach`.
    fn setsockopt(&self, _sk: &Socket, level: i32, name: i32, val: &[u8]) -> Result<(), i32> {
        match (level, name) {
            (SOL_PACKET, PACKET_ADD_MEMBERSHIP) => self.join(Membership::parse(val)?),
            (SOL_PACKET, PACKET_DROP_MEMBERSHIP) => self.leave(&Membership::parse(val)?),
            (SOL_SOCKET, SO_DETACH_FILTER) => {
                int_value(val)?;
                self.replace_filter(None)
            }
            // A lock is for good.
            (SOL_SOCKET, SO_LOCK_FILTER) => {
                let lock = int_value(val)? != 0;
                self.with_state(|s| {
                    if s.locked && !lock {
                        return Err(EPERM);
                    }
                    s.locked = lock;
                    Ok(())
                })
            }
            _ => Err(ENOPROTOOPT),
        }
    }

    fn release(&self, _sk: &Socket) {
        // The socket this one's entry refers to is gone by now.
        with_registry(|entries| entries.retain(|entry| entry.strong_count() != 0));
        let memberships = self.with_state(|s| {
            s.clear();
            core::mem::take(&mut s.memberships)
        });
        for membership in &memberships {
            // Less to receive needs no memory, so it does not fail.
            let _ = ask(membership, false);
        }
        if !memberships.is_empty() {
            crate::net::apply_multicast_filter();
        }
    }
}
