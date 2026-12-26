//! What TCP asks of IP: the one place in TCP where the two versions differ.

use super::super::interface::Link;
use super::super::ip::Ip;
use super::super::ipv4::{Ipv4Packet, IPV4_HEADER_MIN_SIZE, PROTOCOL_TCP};
use super::super::ipv6::{self, Ipv6Packet, Marks};
use super::super::packet::{Fragments, Head};
use super::super::{inet6, BatchError};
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

/// What a socket's options put in the header of its packets: IP_TTL in an IPv4
/// one, and IPV6_UNICAST_HOPS and IPV6_TCLASS in an IPv6 one.
#[derive(Clone, Copy, Debug)]
pub struct IpFields {
    pub ttl: u8,
    pub v6: Marks,
}

impl IpFields {
    pub fn to(&self, remote: Ip) -> Marks {
        if remote.is_v4() {
            self.ttl.into()
        } else {
            self.v6
        }
    }
}

impl From<u8> for IpFields {
    fn from(ttl: u8) -> Self {
        Self { ttl, v6: ttl.into() }
    }
}

/// The pseudo-header's part of the checksum of a segment of `len` bytes (RFC
/// 9293 section 3.1, RFC 8200 section 8.1), not folded. The prefix of an
/// IPv4-mapped address adds 0xffff, which is 0 in a one's complement sum.
pub fn pseudo_header(src: Ip, dst: Ip, len: usize) -> u64 {
    let sum = super::checksum_words(0, src.as_v6());
    super::checksum_words(sum, dst.as_v6()) + u64::from(PROTOCOL_TCP) + (len as u64 & 0xffff)
}

fn is_local(addr: Ip) -> bool {
    match addr.as_v4() {
        Some(v4) => net::is_local_addr_in(&net::config(), v4),
        None => *addr.as_v6() == ipv6::LOOPBACK || inet6::is_own(addr.as_v6()),
    }
}

/// The local address of a segment sent to `dst`, which IP took for this host.
pub fn local_of(dst: Ip) -> Ip {
    dst.as_v4().map_or(dst, |v4| net::local_ip_of_inbound(&net::config(), v4).into())
}

/// The MSS this host offers for a connection with `remote`.
pub fn local_mss(remote: Ip) -> u16 {
    if is_local(remote) {
        LOOPBACK_MSS
    } else {
        ethernet_mss(net::config().mtu, remote)
    }
}

/// The TCP data one packet to `remote` carries over `eth0` while its MTU is
/// `mtu`, which a router can lower for IPv6.
fn ethernet_mss(mtu: u16, remote: Ip) -> u16 {
    let (mtu, header) = if remote.is_v4() {
        (mtu, IPV4_HEADER_MIN_SIZE)
    } else {
        (mtu.min(inet6::link_mtu()), ipv6::HEADER_SIZE)
    };
    ETHERNET_MSS.min(mtu.saturating_sub((header + TCP_HEADER_MIN_SIZE) as u16).max(1))
}

/// The most a segment to `remote` may carry once `eth0`'s MTU is `mtu`. None
/// when it does not go there.
pub fn mss_limit(mtu: u16, remote: Ip) -> Option<u16> {
    (!is_local(remote)).then(|| ethernet_mss(mtu, remote))
}

/// The address to connect to `remote` from: `from`, or while that is
/// `0.0.0.0` the one IP chooses. A socket chooses an IPv6 one itself, because
/// the choice can depend on its options. ENETUNREACH without a way there by
/// `device`.
pub fn source(from: Ip, remote: Ip, device: Option<Link>) -> Result<Ip, i32> {
    let Some(v4) = remote.as_v4() else {
        // TCP does not speak to groups (RFC 9293 section 3.9.2.3).
        return match remote {
            _ if ipv6::is_multicast(remote.as_v6()) => Err(ENETUNREACH),
            _ if from.is_any() => Err(EADDRNOTAVAIL),
            _ => Ok(from),
        };
    };
    let config = net::config();
    if !net::reaches_in(&config, v4) || !net::leaves_by_in(&config, v4, device) {
        return Err(ENETUNREACH);
    }
    // A connection to the loopback network is made from 127.0.0.1, so its
    // peer sees 127.0.0.1. The peer replies from the address the SYN was sent
    // to, any 127.x.x.x, which is this connection's remote address.
    Ok(if from.is_any() { net::source_ip_in(&config, v4).into() } else { from })
}

/// Hand IP a contiguous segment. False when it refused it.
pub fn send(src: Ip, dst: Ip, marks: Marks, segment: &[u8]) -> bool {
    if let (Some(src), Some(dst)) = (src.as_v4(), dst.as_v4()) {
        return net::send_ipv4_from(src, dst, PROTOCOL_TCP, marks.hop_limit, segment).is_ok();
    }
    let sender = inet6::Sender::Socket { loop_back: false };
    inet6::output(src.as_v6(), dst.as_v6(), ipv6::TCP, marks, segment, sender).is_ok()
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
        return net::send_tcp_fragments(src, dst, marks.hop_limit, head, fragments, mss);
    }
    if mss.is_some() {
        return Err(BatchError::Unavailable);
    }
    inet6::send_tcp_fragments(src.as_v6(), dst.as_v6(), marks, head, fragments)
}

/// The most data one segmentation batch to `dst` carries. IPv6 has none.
pub fn batch_limit(dst: Ip) -> Option<usize> {
    net::tcp_batch_limit(dst.as_v4()?)
}

/// Send the SYN+ACK of a new child on the receive path. A refusal by the device
/// leaves it to the child's timer; false, without memory for it, refuses the
/// child.
pub fn send_syn_ack(src: Ip, dst: Ip, marks: Marks, segment: &[u8]) -> bool {
    if let (Some(src), Some(dst)) = (src.as_v4(), dst.as_v4()) {
        let mac = net::current_packet_src_mac();
        return net::try_send_syn_ack(src, dst, mac, marks.hop_limit, segment).is_ok();
    }
    send(src, dst, marks, segment)
}
