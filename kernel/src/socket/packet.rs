//! Packet sockets (packet(7)): AF_PACKET, SOCK_RAW for whole Ethernet frames
//! and SOCK_DGRAM for what follows the Ethernet header.
//!
//! What they do here:
//! - Only a privileged process opens one (EPERM), as packet(7) requires
//!   CAP_NET_RAW. The protocol socket(2) and bind(2) give is an ethertype in
//!   network order: ETH_P_ALL takes frames of any type, 0 takes no frame.
//! - A socket receives the frames `eth0` receives, and those it sends except
//!   the socket's own, each with a `struct sockaddr_ll` saying who sent it and
//!   how it was addressed (PACKET_HOST, BROADCAST, MULTICAST, OUTGOING). A
//!   frame to a multicast group passes only when the group is on `eth0`'s
//!   list (SIOCADDMULTI) or is the broadcast address.
//! - A send goes out of `eth0` as it is (SOCK_RAW) or behind the header built
//!   from the destination's address and protocol (SOCK_DGRAM).
//!
//! Stubs, documented as such: `lo` keeps no Ethernet frames here, so a socket
//! bound to it receives no frame and a send through it is EOPNOTSUPP;
//! PACKET_ADD_MEMBERSHIP and PACKET_DROP_MEMBERSHIP are EOPNOTSUPP (use
//! SIOCADDMULTI); frames the virtio device segments for TCP are not seen.
//! connect, listen, accept, shutdown, and getpeername are EOPNOTSUPP, as
//! Linux answered them.
//!
//! Lock order: the registry, then a socket's state. The receive and send
//! paths only try the registry.

use alloc::collections::VecDeque;
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicUsize, Ordering};

use super::addr::SockAddr;
use super::datagram::poll_bits;
use super::object::{ProtoOps, RecvMsg, SendMsg, Socket, SocketProto};
use super::wait::wait_until;
use crate::net::link_layer::{self, Frame, LinkAddr, AF_PACKET, ARPHRD_ETHER};
use crate::process::privilege::{require, Operation};
use crate::sync::IrqSpinLock;
use crate::syscall::errno::{
    EAGAIN, EINVAL, EMSGSIZE, ENETDOWN, ENOBUFS, ENOMEM, ENOPROTOOPT, ENXIO, EOPNOTSUPP,
};

const SOCK_RAW: u16 = 3;
// send(2) and recv(2).
const MSG_OOB: u32 = 0x1;
const MSG_PEEK: u32 = 0x2;
const MSG_TRUNC: u32 = 0x20;
const MSG_DONTWAIT: u32 = 0x40;
const MSG_ERRQUEUE: u32 = 0x2000;
/// SOL_PACKET and its membership options (the libc crate's numbers).
const SOL_PACKET: i32 = 263;
const PACKET_ADD_MEMBERSHIP: i32 = 1;
const PACKET_DROP_MEMBERSHIP: i32 = 2;
/// The libc crate's ARPHRD_LOOPBACK, `lo`'s hardware type.
const ARPHRD_LOOPBACK: u16 = 772;
/// The interface indexes SIOCGIFINDEX gives `lo` and `eth0`.
const LOOPBACK_INDEX: i32 = 1;
const ETHERNET_INDEX: i32 = 2;
const ETHERNET_HEADER: usize = 14;

struct Received {
    from: LinkAddr,
    data: Vec<u8>,
}

struct State {
    /// The ethertype taken, in host order; 0 takes no frame.
    protocol: u16,
    /// The interface bind(2) named; 0 for any.
    ifindex: i32,
    rx: VecDeque<Received>,
    /// What `rx` holds, each frame's bookkeeping included.
    bytes: usize,
}

impl State {
    const OVERHEAD: usize = core::mem::size_of::<Received>();

    const fn new(protocol: u16) -> Self {
        Self { protocol, ifindex: 0, rx: VecDeque::new(), bytes: 0 }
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

/// Give `bytes`, a frame `eth0` received (or sent, `outgoing`), to the packet
/// sockets that take it, except `sender`. A frame that arrives while a
/// socket is being opened or closed holds the registry elsewhere, and is not
/// tapped.
pub fn tap(bytes: &[u8], outgoing: bool, sender: Option<&Socket>) {
    if !any_open() {
        return;
    }
    let Some(own) = crate::net::own_mac() else {
        return;
    };
    let Some(frame) = Frame::of(bytes, own, outgoing) else {
        return;
    };
    if frame.pkttype == link_layer::PACKET_MULTICAST
        && !link_layer::passes_multicast_list(bytes, crate::net::multicast_groups().as_slice())
    {
        return;
    }
    let mut sockets = Vec::new();
    {
        let Some(entries) = REGISTRY.try_lock() else {
            return;
        };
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
        if sender.is_some_and(|sender| core::ptr::eq(sender, &*sk)) {
            continue;
        }
        if let SocketProto::Packet(sock) = &sk.proto {
            if sock.deliver(&sk, &frame) {
                sk.common.notify_readable();
            }
        }
    }
}

impl PacketSock {
    fn with_state<R>(&self, f: impl FnOnce(&mut State) -> R) -> R {
        f(&mut self.state.lock())
    }

    /// The state for a deferred release, leaving this one empty.
    pub(crate) fn detach(&mut self) -> Self {
        let state = core::mem::replace(self.state.get_mut(), State::new(0));
        Self { raw: self.raw, state: IrqSpinLock::new(state) }
    }

    /// Queue `frame` if this socket takes it; true when queued.
    fn deliver(&self, sk: &Socket, frame: &Frame) -> bool {
        let limit = sk.common.rcvbuf();
        self.with_state(|s| {
            if !frame.wanted_by(s.protocol) || s.ifindex != 0 && s.ifindex != ETHERNET_INDEX {
                return false;
            }
            let data = frame.data(self.raw);
            if s.bytes > limit || s.rx.try_reserve(1).is_err() {
                return false;
            }
            let mut copy = Vec::new();
            if copy.try_reserve_exact(data.len()).is_err() {
                return false;
            }
            copy.extend_from_slice(data);
            s.bytes += copy.len() + State::OVERHEAD;
            s.rx.push_back(Received { from: frame.source(ETHERNET_INDEX), data: copy });
            true
        })
    }

    /// The frame a send puts on the wire: `data` itself on SOCK_RAW, or
    /// `data` behind the header to `to`'s address with its protocol, or the
    /// socket's, on SOCK_DGRAM.
    fn frame(&self, data: &[u8], to: Option<&LinkAddr>, protocol: u16) -> Result<Vec<u8>, i32> {
        let mtu = usize::from(crate::net::config().mtu);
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
        let src = crate::net::own_mac().ok_or(ENXIO)?;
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
        match ifindex {
            0 => return Err(ENXIO),
            LOOPBACK_INDEX => return Err(EOPNOTSUPP),
            ETHERNET_INDEX => {}
            _ => return Err(ENXIO),
        }
        if !crate::net::ethernet_up() {
            return Err(ENETDOWN);
        }
        let frame = self.frame(msg.data, to.as_ref(), protocol)?;
        crate::net::packet_transmit(&frame, sk).map_err(|_| ENOBUFS)?;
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
        let (hatype, halen) = match ifindex {
            ETHERNET_INDEX => match crate::net::own_mac() {
                Some(mac) => {
                    addr[..6].copy_from_slice(&mac);
                    (ARPHRD_ETHER, 6)
                }
                None => (ARPHRD_ETHER, 0),
            },
            LOOPBACK_INDEX => (ARPHRD_LOOPBACK, 6),
            _ => (0, 0),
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

    fn setsockopt(&self, _sk: &Socket, level: i32, name: i32, _val: &[u8]) -> Result<(), i32> {
        match (level, name) {
            (SOL_PACKET, PACKET_ADD_MEMBERSHIP | PACKET_DROP_MEMBERSHIP) => Err(EOPNOTSUPP),
            _ => Err(ENOPROTOOPT),
        }
    }

    fn release(&self, _sk: &Socket) {
        // The socket this one's entry refers to is gone by now.
        with_registry(|entries| entries.retain(|entry| entry.strong_count() != 0));
        self.with_state(State::clear);
    }
}
