//! What TCP asks of IP: the one place in TCP where the two versions differ.

use super::super::inet6::{self, Fit};
use super::super::interface::{Link, Wish};
use super::super::ip::Ip;
use super::super::ipv4::{Ipv4Packet, IPV4_HEADER_MIN_SIZE, PROTOCOL_TCP};
use super::super::ipv6::{self, Ipv6Packet, Marks};
use super::super::packet::{Fragments, Head};
use super::super::BatchError;
use super::{ETHERNET_MSS, LOOPBACK_MSS, TCP_HEADER_MIN_SIZE};
use crate::net;
use crate::syscall::errno::{EADDRNOTAVAIL, ENETUNREACH};

/// Where a received segment came from and where it was sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Arrived {
    pub link: Link,
    pub src: Ip,
    pub dst: Ip,
}

impl From<&Ipv4Packet<'_>> for Arrived {
    fn from(ip: &Ipv4Packet<'_>) -> Self {
        Self { link: ip.link, src: ip.src_ip.into(), dst: ip.dst_ip.into() }
    }
}

impl From<&Ipv6Packet<'_>> for Arrived {
    fn from(ip: &Ipv6Packet<'_>) -> Self {
        Self { link: ip.link, src: ip.src.into(), dst: ip.dst.into() }
    }
}

/// What a socket's options say of its packets: IP_TTL and IP_TOS of IPv4 ones,
/// and the rest of IPv6 ones.
#[derive(Clone, Copy, Debug)]
pub struct IpFields {
    pub ttl: u8,
    pub tos: u8,
    /// IPV6_UNICAST_HOPS. None is the default, which a router can set.
    pub hops: Option<u8>,
    /// IPV6_TCLASS.
    pub traffic_class: u8,
    /// IPV6_MTU_DISCOVER and IPV6_MTU.
    pub fit: Fit,
    /// SO_BINDTODEVICE or the interface that the peer's address names, and SO_DONTROUTE.
    pub wish: Wish,
    /// TCP_MAXSEG: the most data a segment of either end may carry.
    pub segment: Option<u16>,
}

impl IpFields {
    /// What goes with a packet from `local` to `remote`.
    pub fn to(&self, local: Ip, remote: Ip) -> Marks {
        let wish = self.wish;
        if remote.is_v4() {
            return Marks { hop_limit: self.ttl, traffic_class: self.tos, wish };
        }
        let usual = || inet6::hop_limit(inet6::way(Some(&local.as_v6()), &remote.as_v6(), wish));
        Marks { hop_limit: self.hops.unwrap_or_else(usual), traffic_class: self.traffic_class, wish }
    }

    /// The most data a segment from `local` to `remote` may carry on the path as it is
    /// known (RFC 8201 section 5.4). An IPv4 connection learns that of its path itself.
    pub fn path_mss(&self, local: Ip, remote: Ip) -> u16 {
        if remote.is_v4() {
            return u16::MAX;
        }
        data_in(inet6::path_mtu(Some(&local.as_v6()), &remote.as_v6(), self.wish, self.fit))
    }

    /// The most data IPV6_MTU lets a segment to `remote` carry.
    pub fn most_mss(&self, remote: Ip) -> u16 {
        if remote.is_v4() { u16::MAX } else { data_in(self.fit.most) }
    }
}

impl From<u8> for IpFields {
    fn from(ttl: u8) -> Self {
        Self { ttl, tos: 0, hops: Some(ttl), traffic_class: 0, fit: Fit::CUT, wish: Wish::default(), segment: None }
    }
}

/// `link`, where the peer's address `remote` is of one interface alone, so that a
/// connection stays on the one that it came by.
pub fn zone(remote: Ip, link: Option<Link>) -> Option<Link> {
    link.filter(|_| !remote.is_v4() && ipv6::is_link_local(&remote.as_v6()))
}

/// The TCP data in an IPv6 packet of `mtu` bytes.
fn data_in(mtu: u32) -> u16 {
    let headers = (ipv6::HEADER_SIZE + TCP_HEADER_MIN_SIZE) as u16;
    u16::try_from(mtu).unwrap_or(u16::MAX).saturating_sub(headers).max(1)
}

/// The MSS of a peer at `remote` whose SYN has no MSS option (RFC 9293 section
/// 3.7.1): what the least MTU of its version leaves.
pub fn default_mss(remote: Ip) -> u16 {
    if remote.is_v4() { 536 } else { data_in(ipv6::MIN_MTU as u32) }
}

/// The pseudo-header's part of the checksum of a segment of `len` bytes (RFC
/// 9293 section 3.1, RFC 8200 section 8.1), not folded. The prefix of an
/// IPv4-mapped address adds 0xffff, which is 0 in a one's complement sum.
pub fn pseudo_header(src: Ip, dst: Ip, len: usize) -> u64 {
    let sum = super::checksum_words(0, &src.as_v6());
    super::checksum_words(sum, &dst.as_v6()) + u64::from(PROTOCOL_TCP) + (len as u64 & 0xffff)
}

/// Whether what goes from `local` to `remote` stays on this host.
fn is_local(local: Ip, remote: Ip, wish: Wish) -> bool {
    match remote.as_v4() {
        Some(v4) => net::with_config(|config| config.is_local(v4)),
        None => inet6::here(Some(&local.as_v6()), &remote.as_v6(), wish).is_some(),
    }
}

/// The local address of a segment sent to `dst`, which IP took for this host.
pub fn local_of(dst: Ip) -> Ip {
    dst.as_v4().map_or(dst, |v4| net::with_config(|config| net::local_ip_of_inbound(config, v4)).into())
}

/// The MSS this host offers for a connection of `local` with `remote`, which the
/// path does not change (RFC 8201 section 5.4).
pub fn local_mss(local: Ip, remote: Ip, wish: Wish) -> u16 {
    if is_local(local, remote, wish) {
        loopback_mss(net::with_config(|config| config.loopback_mtu), remote)
    } else {
        way_mss(net::mtu_toward(local, remote, wish), remote)
    }
}

/// The TCP data one packet to `remote`, this host, carries while `lo`'s MTU is
/// `mtu`.
fn loopback_mss(mtu: u32, remote: Ip) -> u16 {
    let header = if remote.is_v4() { IPV4_HEADER_MIN_SIZE } else { ipv6::HEADER_SIZE };
    let room = mtu.saturating_sub((header + TCP_HEADER_MIN_SIZE) as u32).max(1);
    LOOPBACK_MSS.min(u16::try_from(room).unwrap_or(u16::MAX))
}

/// The TCP data one packet to `remote` carries when its way takes `mtu` bytes.
fn way_mss(mtu: u16, remote: Ip) -> u16 {
    let header = if remote.is_v4() { IPV4_HEADER_MIN_SIZE } else { ipv6::HEADER_SIZE };
    ETHERNET_MSS.min(mtu.saturating_sub((header + TCP_HEADER_MIN_SIZE) as u16).max(1))
}

/// The most a segment of `local` to `remote` may carry once `link`'s MTU is `mtu`.
/// None when it does not go there.
pub fn mss_limit(link: Link, mtu: u16, local: Ip, remote: Ip, wish: Wish) -> Option<u16> {
    let goes = !is_local(local, remote, wish) && net::link_toward(local, remote, wish) == link;
    goes.then(|| way_mss(mtu.min(net::mtu_toward(local, remote, wish)), remote))
}

/// The same by what its way takes now, for one to another host.
pub fn way_mss_limit(local: Ip, remote: Ip, wish: Wish) -> Option<u16> {
    (!is_local(local, remote, wish)).then(|| way_mss(net::mtu_toward(local, remote, wish), remote))
}

/// The same for `lo`'s MTU.
pub fn loopback_mss_limit(mtu: u32, local: Ip, remote: Ip, wish: Wish) -> Option<u16> {
    is_local(local, remote, wish).then(|| loopback_mss(mtu, remote))
}

/// The address to connect to `remote` from: `from`, or while that is
/// `0.0.0.0` the one IP chooses. A socket chooses an IPv6 one itself, because
/// the choice can depend on its options. ENETUNREACH without such a way there as
/// `wish` has it, and EADDRNOTAVAIL when `from` is no address of this host's any more,
/// if it has to be one.
pub fn source(from: Ip, remote: Ip, wish: Wish) -> Result<Ip, i32> {
    let Some(v4) = remote.as_v4() else {
        // TCP does not speak to groups (RFC 9293 section 3.9.2.3).
        return match remote {
            _ if ipv6::is_multicast(&remote.as_v6()) => Err(ENETUNREACH),
            _ if from.is_any() => Err(EADDRNOTAVAIL),
            _ => Ok(from),
        };
    };
    let from = if from.is_any() { [0; 4] } else { from.v4_part() };
    // A connection to the loopback network is made from 127.0.0.1, so its
    // peer sees 127.0.0.1. The peer replies from the address the SYN was sent
    // to, any 127.x.x.x, which is this connection's remote address.
    net::with_config(|config| {
        if from != [0; 4] && !wish.foreign && !config.is_local(from) {
            return Err(EADDRNOTAVAIL);
        }
        config.way(from, v4, wish).map(|way| way.source.into()).ok_or(ENETUNREACH)
    })
}

/// Hand IP a contiguous segment. False when it refused it.
pub fn send(src: Ip, dst: Ip, marks: Marks, segment: &[u8]) -> bool {
    if let (Some(src), Some(dst)) = (src.as_v4(), dst.as_v4()) {
        return net::send_ipv4_from(src, dst, PROTOCOL_TCP, marks, segment).is_ok();
    }
    inet6::output(&src.as_v6(), &dst.as_v6(), ipv6::TCP, marks, segment, inet6::Sender::Tcp).is_ok()
}

/// Whether the device on the way to `dst` has no room for a segment with these `ports`.
pub fn is_full(src: Ip, dst: Ip, ports: [u8; 4], wish: Wish) -> bool {
    net::is_full(src, dst, ports, wish) && !is_local(src, dst, wish)
}

/// No answer comes from `dst`: look whether the way to it is still the right one.
pub fn doubt(src: Ip, dst: Ip, wish: Wish) {
    if !is_local(src, dst, wish) {
        net::doubt(src, dst, wish);
    }
}

/// Hand the way out to `dst` a head and fragments, when it can gather them.
pub fn send_fragments(
    src: Ip,
    dst: Ip,
    marks: Marks,
    head: Head,
    fragments: &Fragments,
    mss: Option<u16>,
) -> Result<(), BatchError> {
    if let (Some(src), Some(dst)) = (src.as_v4(), dst.as_v4()) {
        return net::send_tcp_fragments(src, dst, marks, head, fragments, mss);
    }
    if mss.is_some() {
        return Err(BatchError::Unavailable);
    }
    inet6::send_tcp_fragments(&src.as_v6(), &dst.as_v6(), marks, head, fragments)
}

/// The most data one segmentation batch from `src` to `dst` carries. IPv6 has
/// none.
pub fn batch_limit(src: Ip, dst: Ip, wish: Wish) -> Option<usize> {
    net::tcp_batch_limit(src.as_v4()?, dst.as_v4()?, wish)
}

/// Send the SYN+ACK of a new child on the receive path. A refusal by the device
/// leaves it to the child's timer; false, without memory for it, refuses the
/// child.
pub fn send_syn_ack(src: Ip, dst: Ip, marks: Marks, segment: &[u8]) -> bool {
    if let (Some(src), Some(dst)) = (src.as_v4(), dst.as_v4()) {
        // The SYN's sender is not the next hop where the answer goes another way.
        let way = net::with_config(|config| config.way(src, dst, marks.wish));
        let from = net::current_packet_src().filter(|(link, _)| way.is_none_or(|way| way.link == *link));
        return net::try_send_syn_ack(src, dst, from, marks, segment).is_ok();
    }
    send(src, dst, marks, segment)
}
