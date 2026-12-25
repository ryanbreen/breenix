//! ICMP (Internet Control Message Protocol) implementation
//!
//! Implements ICMP echo (ping) request and reply (RFC 792).

use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

use super::counters::{self, Mib};
use super::ipv4::{self, Handled, Ipv4Packet, PROTOCOL_ICMP};
use super::TxError;
use crate::socket::icmp::Watchers;

static RX_REPLY_DROPS: AtomicU64 = AtomicU64::new(0);

pub fn rx_reply_drops() -> u64 {
    RX_REPLY_DROPS.load(Ordering::Relaxed)
}

/// ICMP type: Echo Reply
pub const ICMP_ECHO_REPLY: u8 = 0;

#[cfg(target_arch = "x86_64")]
static GATEWAY_ECHO_RECEIVED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

#[cfg(target_arch = "x86_64")]
pub(crate) fn gateway_echo_received() -> bool {
    GATEWAY_ECHO_RECEIVED.load(core::sync::atomic::Ordering::Acquire)
}

/// ICMP type: Destination Unreachable
pub const ICMP_DEST_UNREACHABLE: u8 = 3;

/// ICMP type: Echo Request
pub const ICMP_ECHO_REQUEST: u8 = 8;

/// ICMP type: Time Exceeded. Code 0 is a TTL that ran out in transit.
pub const ICMP_TIME_EXCEEDED: u8 = 11;

/// ICMP type: Parameter Problem
pub const ICMP_PARAMETER_PROBLEM: u8 = 12;

/// ICMP header size
pub const ICMP_HEADER_SIZE: usize = 8;

/// What an error returns at least of the payload it quotes (RFC 792): for UDP
/// and ICMP, the header.
const ICMP_QUOTED: usize = 8;

// TCP data sent by this stack has a base IPv4 header and a base TCP header.
const TCP_IPV4_HEADERS: u16 = ipv4::IPV4_HEADER_MIN_SIZE as u16 + 20;
const MIN_IPV4_MTU: u16 = 68;
// Keep ICMP-driven TCP sizing at or above the default IPv4 path MTU floor
// used by Linux. The wire minimum still determines whether a report is valid.
const MIN_TCP_PATH_MTU: u16 = 552;

/// An IPv4 fragmentation-needed report quoting a TCP segment.
#[derive(Clone, Copy, Debug)]
pub(crate) struct TcpMtuQuote {
    pub src: [u8; 4],
    pub dst: [u8; 4],
    pub src_port: u16,
    pub dst_port: u16,
    sequence: u32,
    packet_len: u16,
    next_hop_mtu: u16,
}

impl TcpMtuQuote {
    fn parse(icmp: &IcmpPacket<'_>, local_ip: [u8; 4]) -> Option<Self> {
        let ip_len = ipv4::IPV4_HEADER_MIN_SIZE;
        let quote = icmp.payload.get(..ip_len + 8)?;
        // RFC 1191 puts the next-hop MTU in the field used by echo's sequence.
        let next_hop_mtu = icmp.sequence;
        let packet_len = u16::from_be_bytes([quote[2], quote[3]]);
        let flags = u16::from_be_bytes([quote[6], quote[7]]);
        if icmp.code != 4
            || quote[0] != 0x45
            || quote[9] != ipv4::PROTOCOL_TCP
            || quote[12..16] != local_ip
            || flags != 0x4000
            || next_hop_mtu < MIN_IPV4_MTU
            || next_hop_mtu >= packet_len
        {
            return None;
        }
        let data = &quote[ip_len..];
        Some(Self {
            src: local_ip,
            dst: [quote[16], quote[17], quote[18], quote[19]],
            src_port: u16::from_be_bytes([data[0], data[1]]),
            dst_port: u16::from_be_bytes([data[2], data[3]]),
            sequence: u32::from_be_bytes([data[4], data[5], data[6], data[7]]),
            packet_len,
            next_hop_mtu,
        })
    }

    /// The path MTU a connection that accepts this report sizes for: the
    /// next hop's, kept at or above `MIN_TCP_PATH_MTU`.
    fn accepted_mtu(&self) -> u16 {
        self.next_hop_mtu.max(MIN_TCP_PATH_MTU)
    }

    /// Accept a reduction only for a segment's data still in flight.
    pub(crate) fn smaller_mss(
        &self,
        current_mss: u16,
        first_unacked: u32,
        outstanding: usize,
    ) -> Option<u16> {
        let offset = self.sequence.wrapping_sub(first_unacked) as usize;
        let quoted_data = self.packet_len.checked_sub(TCP_IPV4_HEADERS)?;
        let candidate = self.accepted_mtu() - TCP_IPV4_HEADERS;
        if offset < outstanding
            && usize::from(quoted_data) <= outstanding - offset
            && quoted_data <= current_mss
            && candidate < current_mss
        {
            Some(candidate)
        } else {
            None
        }
    }
}

/// What an ICMP error says went wrong, as sockets report it (ip(7)
/// IP_RECVERR, and RFC 1122 3.2.2.1 for which errors are hints).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cause {
    pub kind: u8,
    pub code: u8,
    pub errno: i32,
    /// A connected socket is told even without IP_RECVERR. The others may pass:
    /// an unreachable network or host, for any or for one type of service, a
    /// failed source route, and a TTL that ran out.
    pub hard: bool,
    /// RFC 1191's next-hop MTU, when the packet was too big; otherwise 0.
    pub mtu: u32,
}

impl Cause {
    /// The cause of an error message (types and codes of RFC 792, RFC 1122
    /// 3.2.2.1, and RFC 1812 5.2.7.1). None for a query, a reply, a Source
    /// Quench, which RFC 6633 has hosts ignore, a Redirect, which is the
    /// routes' business, a lost fragment, and a code nobody has defined.
    fn of(icmp: &IcmpPacket) -> Option<Self> {
        use crate::syscall::errno::*;
        let (errno, hard) = match (icmp.icmp_type, icmp.code) {
            (ICMP_DEST_UNREACHABLE, 0) => (ENETUNREACH, false),
            (ICMP_DEST_UNREACHABLE, 1) => (EHOSTUNREACH, false),
            (ICMP_DEST_UNREACHABLE, 2) => (ENOPROTOOPT, true),
            (ICMP_DEST_UNREACHABLE, 3) => (ECONNREFUSED, true),
            (ICMP_DEST_UNREACHABLE, 4) => (EMSGSIZE, true),
            (ICMP_DEST_UNREACHABLE, 5) => (EOPNOTSUPP, false),
            (ICMP_DEST_UNREACHABLE, 6 | 9) => (ENETUNREACH, true),
            (ICMP_DEST_UNREACHABLE, 7) => (EHOSTDOWN, true),
            (ICMP_DEST_UNREACHABLE, 8) => (ENONET, true),
            (ICMP_DEST_UNREACHABLE, 10 | 13..=15) => (EHOSTUNREACH, true),
            // No route takes this type of service now; one may later.
            (ICMP_DEST_UNREACHABLE, 11) => (ENETUNREACH, false),
            (ICMP_DEST_UNREACHABLE, 12) => (EHOSTUNREACH, false),
            (ICMP_TIME_EXCEEDED, 0) => (EHOSTUNREACH, false),
            (ICMP_PARAMETER_PROBLEM, _) => (EPROTO, true),
            _ => return None,
        };
        // RFC 1191 section 4 puts the MTU in the low half of the header's
        // second word, where an echo has its sequence number.
        let mtu = if errno == EMSGSIZE { u32::from(icmp.sequence) } else { 0 };
        Some(Self { kind: icmp.icmp_type, code: icmp.code, errno, hard, mtu })
    }
}

/// An ICMP error and the packet it quotes: its IP header and as much after it
/// as the sender of the error returned, 8 bytes or more (RFC 792).
#[derive(Debug)]
pub struct Quote<'a> {
    pub cause: Cause,
    pub src: [u8; 4],
    pub dst: [u8; 4],
    pub protocol: u8,
    /// The quoted packet's payload as far as it was returned.
    pub l4: &'a [u8],
    /// The length the payload had.
    l4_len: usize,
    /// The quoted datagram's total length, header included.
    pub total: u16,
    /// Whether it carried Don't Fragment (RFC 791).
    pub dont_fragment: bool,
}

impl<'a> Quote<'a> {
    /// The error `icmp` reports, if it is one sockets are told of. A quote is
    /// shorter than its own total length, so it is not parsed as a packet.
    pub fn of(icmp: &IcmpPacket<'a>) -> Option<Self> {
        let cause = Cause::of(icmp)?;
        let data = icmp.payload;
        let first = *data.first()?;
        let header_len = usize::from(first & 15) * 4;
        if first >> 4 != 4
            || header_len < ipv4::IPV4_HEADER_MIN_SIZE
            || data.len() < header_len + ICMP_QUOTED
        {
            return None;
        }
        let total = usize::from(u16::from_be_bytes([data[2], data[3]]));
        let flags_offset = u16::from_be_bytes([data[6], data[7]]);
        if total < header_len + ICMP_QUOTED || flags_offset & 0x1fff != 0 {
            return None;
        }
        Some(Self {
            cause,
            src: [data[12], data[13], data[14], data[15]],
            dst: [data[16], data[17], data[18], data[19]],
            protocol: data[9],
            l4: &data[header_len..total.min(data.len())],
            l4_len: total - header_len,
            total: total as u16,
            dont_fragment: flags_offset & 0x4000 != 0,
        })
    }

    /// The source port, destination port, and returned payload of a quoted UDP
    /// datagram.
    pub fn udp(&self) -> Option<(u16, u16, &'a [u8])> {
        let word = |at| u16::from_be_bytes([self.l4[at], self.l4[at + 1]]);
        let len = usize::from(word(4));
        if self.protocol != ipv4::PROTOCOL_UDP || len < ICMP_QUOTED || len > self.l4_len {
            return None;
        }
        Some((word(0), word(2), &self.l4[ICMP_QUOTED..len.min(self.l4.len())]))
    }

    /// The identifier of a quoted echo request.
    pub fn echo_ident(&self) -> Option<u16> {
        (self.protocol == PROTOCOL_ICMP && self.l4[0] == ICMP_ECHO_REQUEST)
            .then(|| u16::from_be_bytes([self.l4[4], self.l4[5]]))
    }
}

/// Parsed ICMP packet
#[derive(Debug)]
#[allow(dead_code)] // Protocol fields - all are part of ICMP specification
pub struct IcmpPacket<'a> {
    /// ICMP type
    pub icmp_type: u8,
    /// ICMP code
    pub code: u8,
    /// Checksum
    pub checksum: u16,
    /// Identifier (for echo request/reply)
    pub identifier: u16,
    /// Sequence number (for echo request/reply)
    pub sequence: u16,
    /// Payload data
    pub payload: &'a [u8],
}

impl<'a> IcmpPacket<'a> {
    /// Parse an ICMP packet from raw bytes
    pub fn parse(data: &'a [u8]) -> Option<Self> {
        if data.len() < ICMP_HEADER_SIZE {
            return None;
        }

        let icmp_type = data[0];
        let code = data[1];
        let checksum = u16::from_be_bytes([data[2], data[3]]);
        let identifier = u16::from_be_bytes([data[4], data[5]]);
        let sequence = u16::from_be_bytes([data[6], data[7]]);
        let payload = &data[ICMP_HEADER_SIZE..];

        Some(IcmpPacket {
            icmp_type,
            code,
            checksum,
            identifier,
            sequence,
            payload,
        })
    }

    /// Build an ICMP echo request packet.
    pub fn try_echo_request(identifier: u16, sequence: u16, payload: &[u8]) -> Result<Vec<u8>, TxError> {
        Self::build_echo(ICMP_ECHO_REQUEST, identifier, sequence, payload)
    }

    #[cfg(test)]
    pub fn echo_request(identifier: u16, sequence: u16, payload: &[u8]) -> Vec<u8> {
        Self::try_echo_request(identifier, sequence, payload).expect("test: ICMP echo request")
    }

    fn build_echo(
        icmp_type: u8,
        identifier: u16,
        sequence: u16,
        payload: &[u8],
    ) -> Result<Vec<u8>, TxError> {
        let size = ICMP_HEADER_SIZE.checked_add(payload.len()).ok_or(TxError::MsgSize)?;
        let mut packet = Vec::new();
        packet.try_reserve_exact(size).map_err(|_| {
            counters::icmp_unbuilt();
            TxError::NoBufs
        })?;

        // Type
        packet.push(icmp_type);
        // Code (0 for echo)
        packet.push(0);
        // Checksum (placeholder)
        packet.extend_from_slice(&[0, 0]);
        // Identifier
        packet.extend_from_slice(&identifier.to_be_bytes());
        // Sequence
        packet.extend_from_slice(&sequence.to_be_bytes());
        // Payload
        packet.extend_from_slice(payload);

        // Calculate and insert checksum
        let checksum = ipv4::internet_checksum(&packet);
        packet[2] = (checksum >> 8) as u8;
        packet[3] = (checksum & 0xFF) as u8;

        Ok(packet)
    }
}

/// Give `message` to IP output, counted as an attempt to send it.
pub fn send(src: [u8; 4], dst: [u8; 4], ttl: u8, message: &[u8]) -> Result<(), TxError> {
    counters::icmp_sent(message[0]);
    super::ip_output(src, dst, PROTOCOL_ICMP, ttl, message)
}

/// `send` for a socket whose IP_MTU_DISCOVER is `mode`.
pub fn send_as(src: [u8; 4], dst: [u8; 4], ttl: u8, message: &[u8], mode: u8) -> Result<(), TxError> {
    counters::icmp_sent(message[0]);
    super::ip_output_as(src, dst, PROTOCOL_ICMP, ttl, message, mode)
}

/// Handle an incoming ICMP packet. `Retry`, before it acts on the packet,
/// when a socket registry it needs was held on another CPU.
pub fn handle_icmp(ip: &Ipv4Packet, icmp: &IcmpPacket) -> Handled {
    let intact = ipv4::internet_checksum(ip.payload) == 0;
    let mut quote = Quote::of(icmp).filter(|_| intact);
    if let Some(quote) = quote.as_mut() {
        learn_path_mtu(quote);
    }
    let ident = match &quote {
        Some(quote) => quote.echo_ident(),
        None => (icmp.icmp_type == ICMP_ECHO_REPLY).then_some(icmp.identifier),
    };
    let Some(watchers) = Watchers::of(ident) else {
        return Handled::Retry;
    };
    if let Some(quote) = &quote {
        let unreachable = icmp.icmp_type == ICMP_DEST_UNREACHABLE;
        if let Some(mtu) = TcpMtuQuote::parse(icmp, ip.dst_ip).filter(|_| unreachable) {
            // A reduction the connection accepted is the path's estimate too,
            // which IP_MTU reads; one it refused is not trusted. `parse`
            // already checked the raw next hop is below the quoted length;
            // TCP's 552-byte floor may then reach that length, so the table
            // takes the accepted size without checking it again.
            if super::tcp::handle_path_mtu(mtu) {
                super::lower_path_mtu(mtu.dst, mtu.accepted_mtu());
            }
        } else if quote.protocol == PROTOCOL_ICMP {
            watchers.report(ip, quote);
        } else if super::udp::udp_icmp_error(ip, quote) == Handled::Retry {
            return Handled::Retry;
        }
    }
    watchers.deliver(ip, icmp, intact);
    if intact {
        counters::icmp_received(icmp.icmp_type);
        answer(ip, icmp);
    } else {
        counters::count(Mib::IcmpInMsgs);
        counters::count(Mib::IcmpInErrors);
        counters::count(Mib::IcmpInCsumErrors);
    }
    Handled::Done
}

/// Learn the path MTU from a Datagram Too Big report (RFC 1191) quoting a
/// UDP or ICMP datagram this host sent with Don't Fragment: only such a
/// datagram could draw one. The report sockets are told of carries the new
/// estimate (IP_MTU_DISCOVER(2const) queues a new error for each incoming
/// MTU update). TCP's own reports go to its connection.
fn learn_path_mtu(quote: &mut Quote) {
    let too_big = (quote.cause.kind, quote.cause.code) == (ICMP_DEST_UNREACHABLE, 4);
    if !too_big
        || !quote.dont_fragment
        || quote.protocol == ipv4::PROTOCOL_TCP
        || !super::is_local_addr(quote.src)
    {
        return;
    }
    let next_hop = u16::try_from(quote.cause.mtu).unwrap_or(0);
    let learned = super::learn_path_mtu(quote.dst, quote.total, next_hop)
        // An older router's report names no MTU; a report offered again
        // after `Handled::Retry` finds the estimate its first pass learned.
        .or_else(|| if next_hop == 0 { super::learned_path_mtu(quote.dst) } else { None });
    if let Some(mtu) = learned {
        quote.cause.mtu = mtu.into();
    }
}

/// The kernel's own part in an echo: the reply to a request, and the notice of
/// the gateway's first reply.
fn answer(ip: &Ipv4Packet, icmp: &IcmpPacket) {
    match icmp.icmp_type {
        ICMP_ECHO_REQUEST => {
            let Ok(reply) = IcmpPacket::build_echo(
                ICMP_ECHO_REPLY, icmp.identifier, icmp.sequence, icmp.payload,
            ) else {
                RX_REPLY_DROPS.fetch_add(1, Ordering::Relaxed);
                return;
            };
            let sent = send(ip.dst_ip, ip.src_ip, ipv4::DEFAULT_TTL, &reply);
            if let Err(TxError::NoBufs) = sent {
                RX_REPLY_DROPS.fetch_add(1, Ordering::Relaxed);
            }
        }
        ICMP_ECHO_REPLY => {
            // Preserve the networking boot stage without taking the logger's
            // locks in NetRx. The idle/thread writer emits this actual event.
            if ip.src_ip == super::config().gateway && icmp.identifier == 1 && icmp.sequence == 1 {
                #[cfg(target_arch = "x86_64")]
                GATEWAY_ECHO_RECEIVED.store(true, core::sync::atomic::Ordering::Release);
                static ECHO_REPLY_NOTICE: crate::log_notice::Node = crate::log_notice::Node::new();
                ECHO_REPLY_NOTICE.post_again("NET: ICMP echo reply received from gateway");
            }
        }
        _ => {}
    }
}

/// Send RFC 792 type 3/code 3 with the original IP header and first eight L4 bytes.
/// Broadcasts, multicast, noninitial fragments and invalid sources never draw errors.
pub fn send_port_unreachable(ip: &Ipv4Packet, l4: &[u8]) {
    if l4.len() < 8
        || ip.flags_fragment & 0x1fff != 0
        || super::is_broadcast_addr(ip.dst_ip)
        || ip.dst_ip[0] >= 224
        || ip.src_ip == [0; 4]
        || super::is_broadcast_addr(ip.src_ip)
        || ip.src_ip[0] >= 224
    {
        return;
    }
    // Bound error output globally to ten packets per second. Linux exempts loopback.
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let mut allowance = None;
    if ip.src_ip[0] != 127 {
        let now = crate::time::get_ticks();
        let next = NEXT.load(Ordering::Relaxed);
        let taken = now.saturating_add(100);
        if now < next
            || NEXT
                .compare_exchange(next, taken, Ordering::Relaxed, Ordering::Relaxed)
                .is_err()
        {
            return;
        }
        allowance = Some((next, taken));
    }
    // IHL is at most 60, so this error packet has a fixed stack bound.
    let mut packet = [0u8; ICMP_HEADER_SIZE + 60 + 8];
    packet[0] = ICMP_DEST_UNREACHABLE;
    packet[1] = 3;
    let len = ICMP_HEADER_SIZE + ip.header.len() + 8;
    packet[ICMP_HEADER_SIZE..ICMP_HEADER_SIZE + ip.header.len()].copy_from_slice(ip.header);
    packet[len - 8..len].copy_from_slice(&l4[..8]);
    let checksum = ipv4::internet_checksum(&packet[..len]);
    packet[2..4].copy_from_slice(&checksum.to_be_bytes());
    if let Err(TxError::NoBufs) = send(ip.dst_ip, ip.src_ip, ipv4::DEFAULT_TTL, &packet[..len]) {
        RX_REPLY_DROPS.fetch_add(1, Ordering::Relaxed);
        // The error did not go out, so the next one may use this allowance, unless
        // another error has taken a later one meanwhile.
        if let Some((next, taken)) = allowance {
            let _ = NEXT.compare_exchange(taken, next, Ordering::Relaxed, Ordering::Relaxed);
        }
    }
}
