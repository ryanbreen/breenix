//! ICMP (Internet Control Message Protocol) implementation
//!
//! Implements ICMP echo (ping) request and reply (RFC 792).

use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

use super::counters::{self, Mib};
use super::firewall::Seen;
use super::ip::Ip;
use super::ip_options::Options;
use super::ipv4::{self, Fields, Handled, Ipv4Packet, PROTOCOL_ICMP};
use super::{ipv6, pmtu, TxError};
use crate::socket::icmp::Watchers;

static RX_REPLY_DROPS: AtomicU64 = AtomicU64::new(0);

pub fn rx_reply_drops() -> u64 {
    RX_REPLY_DROPS.load(Ordering::Relaxed)
}

/// ICMP type: Echo Reply
pub const ICMP_ECHO_REPLY: u8 = 0;

#[cfg(target_arch = "x86_64")]
static GATEWAY_ECHO_RECEIVED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// The gateway of the port that asks: another one's than the default route's, when
/// that is a further port.
#[cfg(target_arch = "x86_64")]
static EXPECTED_GATEWAY: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

/// Await an answer of `gateway`, and forget an earlier one.
#[cfg(target_arch = "x86_64")]
pub(crate) fn expect_gateway_echo(gateway: [u8; 4]) {
    EXPECTED_GATEWAY.store(u32::from_be_bytes(gateway), core::sync::atomic::Ordering::Relaxed);
    GATEWAY_ECHO_RECEIVED.store(false, core::sync::atomic::Ordering::Release);
}

#[cfg(target_arch = "x86_64")]
pub(crate) fn gateway_echo_received() -> bool {
    GATEWAY_ECHO_RECEIVED.load(core::sync::atomic::Ordering::Acquire)
}

/// ICMP type: Destination Unreachable
pub const ICMP_DEST_UNREACHABLE: u8 = 3;
/// Its code for a host that does not answer.
pub const HOST_UNREACHABLE: u8 = 1;

/// ICMP type: Echo Request
pub const ICMP_ECHO_REQUEST: u8 = 8;

/// ICMP type: Time Exceeded. Code 0 is a TTL that ran out in transit.
pub const ICMP_TIME_EXCEEDED: u8 = 11;

/// The code of Destination Unreachable for a protocol that nothing here takes.
pub const PROTOCOL_UNREACHABLE: u8 = 2;

/// Its code for fragments of which some did not come in time.
pub const REASSEMBLY_TIME: u8 = 1;

/// ICMP type: Parameter Problem
pub const ICMP_PARAMETER_PROBLEM: u8 = 12;

/// ICMP header size
pub const ICMP_HEADER_SIZE: usize = 8;

/// What an error returns at least of the payload it quotes (RFC 792): for UDP
/// and ICMP, the header.
const ICMP_QUOTED: usize = 8;

/// TCP data sent by this stack has a base IP header and a base TCP header.
const TCP_HEADER: u16 = 20;
const MIN_IPV4_MTU: u16 = 68;
// Keep ICMP-driven TCP sizing at or above the default IPv4 path MTU floor
// used by Linux. The wire minimum still determines whether a report is valid.
const MIN_TCP_PATH_MTU: u16 = 552;

/// An IPv4 fragmentation-needed or an ICMPv6 Packet Too Big report quoting a
/// TCP segment.
#[derive(Clone, Copy, Debug)]
pub(crate) struct TcpMtuQuote {
    pub src: Ip,
    pub dst: Ip,
    pub src_port: u16,
    pub dst_port: u16,
    pub sequence: u32,
    pub packet_len: u16,
    pub next_hop_mtu: u16,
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
            src: local_ip.into(),
            dst: [quote[16], quote[17], quote[18], quote[19]].into(),
            src_port: u16::from_be_bytes([data[0], data[1]]),
            dst_port: u16::from_be_bytes([data[2], data[3]]),
            sequence: u32::from_be_bytes([data[4], data[5], data[6], data[7]]),
            packet_len,
            next_hop_mtu,
        })
    }

    /// The path MTU a connection that accepts this report sizes for: the
    /// next hop's, kept at or above `MIN_TCP_PATH_MTU`, or IPv6's minimum.
    pub(crate) fn accepted_mtu(&self) -> u16 {
        let least = if self.dst.is_v4() { MIN_TCP_PATH_MTU } else { ipv6::MIN_MTU as u16 };
        self.next_hop_mtu.max(least)
    }

    /// Accept a reduction only for a segment's data still in flight.
    pub(crate) fn smaller_mss(
        &self,
        current_mss: u16,
        first_unacked: u32,
        outstanding: usize,
    ) -> Option<u16> {
        let offset = self.sequence.wrapping_sub(first_unacked) as usize;
        let ip_header = if self.dst.is_v4() { ipv4::IPV4_HEADER_MIN_SIZE } else { ipv6::HEADER_SIZE };
        let headers = ip_header as u16 + TCP_HEADER;
        let quoted_data = self.packet_len.checked_sub(headers)?;
        let candidate = self.accepted_mtu() - headers;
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
    /// The cause of an error message, or None if sockets are not told of it. By
    /// errno, the codes of Destination Unreachable that it stands for: 0 to 5
    /// are RFC 792's, 6 to 12 RFC 1122's (3.2.2.1), and 13 to 15 RFC 1812's
    /// (5.2.7.1). A prohibition is reported as the host's, whatever its scope,
    /// except code 9, which names the network.
    ///
    /// Of the other types, a TTL that ran out and a bad header are told. A
    /// fragment that came too late is not, nor is a Redirect, which is for the
    /// routes, nor a Source Quench, which hosts ignore (RFC 6633).
    fn of(icmp: &IcmpPacket) -> Option<Self> {
        use crate::syscall::errno::*;
        const UNREACHABLE: [(i32, &[u8]); 8] = [
            (ENETUNREACH, &[0, 6, 9, 11]),
            (EHOSTUNREACH, &[1, 10, 12, 13, 14, 15]),
            (EHOSTDOWN, &[7]),
            (ENONET, &[8]),
            (ENOPROTOOPT, &[2]),
            (ECONNREFUSED, &[3]),
            (EMSGSIZE, &[4]),
            (EOPNOTSUPP, &[5]),
        ];
        let IcmpPacket { icmp_type: kind, code, .. } = *icmp;
        let unreachable = kind == ICMP_DEST_UNREACHABLE;
        let errno = if unreachable {
            UNREACHABLE.iter().find(|(_, codes)| codes.contains(&code))?.0
        } else if (kind, code) == (ICMP_TIME_EXCEEDED, 0) {
            EHOSTUNREACH
        } else if kind == ICMP_PARAMETER_PROBLEM {
            EPROTO
        } else {
            return None;
        };
        // Another route may avoid these: RFC 1122 has 0, 1, and 5 be hints, and
        // 11 and 12 are 0 and 1 for one type of service.
        let may_pass = kind == ICMP_TIME_EXCEEDED || unreachable && [0, 1, 5, 11, 12].contains(&code);
        // RFC 1191 puts the MTU in the header's last two bytes, echo's sequence.
        let mtu = if errno == EMSGSIZE { u32::from(icmp.sequence) } else { 0 };
        Some(Self { kind, code, errno, hard: !may_pass, mtu })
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

    /// The source port, destination port, and sequence number of a quoted TCP
    /// segment.
    pub fn tcp(&self) -> Option<(u16, u16, u32)> {
        let [a, b, c, d, seq @ ..] = *self.l4.first_chunk::<ICMP_QUOTED>()?;
        (self.protocol == ipv4::PROTOCOL_TCP)
            .then(|| (u16::from_be_bytes([a, b]), u16::from_be_bytes([c, d]), u32::from_be_bytes(seq)))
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

/// `send` with more of the header chosen, for a socket whose IP_MTU_DISCOVER is
/// `mode`.
pub fn send_as(src: [u8; 4], dst: [u8; 4], fields: Fields, message: &[u8], mode: u8) -> Result<(), TxError> {
    counters::icmp_sent(message[0]);
    super::ip_output_as(src, dst, PROTOCOL_ICMP, fields, message, mode)
}

/// Handle an incoming ICMP packet. `Retry`, before it acts on the packet,
/// when a socket registry it needs was held on another CPU. One sent `to_many`
/// is only for the raw sockets: no answer amplifies a stranger's packet (RFC
/// 1122 section 3.2.2.6), and no error is about many hosts.
pub fn handle_icmp(ip: &Ipv4Packet, icmp: &IcmpPacket, to_many: bool) -> Handled {
    let intact = ipv4::internet_checksum(ip.payload) == 0;
    let mut quote = Quote::of(icmp).filter(|_| intact && !to_many);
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
    // The raw sockets of the protocol that an error is about.
    let of_protocol = match &quote {
        Some(quote) if quote.protocol != PROTOCOL_ICMP => Watchers::of_protocol(quote.protocol),
        _ => Watchers::NONE,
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
        } else if let Some((local_port, remote_port, seq)) = quote.tcp() {
            // Code 4 is of the path's MTU. The quote's source is where the error came to.
            if unreachable && icmp.code != 4 && quote.src == ip.dst_ip {
                let (local_ip, remote_ip) = (quote.src.into(), quote.dst.into());
                let id = super::tcp::ConnectionId { local_ip, local_port, remote_ip, remote_port };
                super::tcp::handle_unreachable(&id, seq, quote.cause.errno);
            }
        } else if quote.protocol == PROTOCOL_ICMP {
            watchers.report(ip, quote);
        } else if super::udp::udp_icmp_error(ip, quote) == Handled::Retry {
            return Handled::Retry;
        }
        of_protocol.report(ip, quote);
    }
    watchers.deliver(ip, icmp, intact);
    if intact {
        counters::icmp_received(icmp.icmp_type);
        if !to_many {
            answer(ip, icmp);
        }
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
            // As long as the request, which may have come in fragments, and of its
            // type of service (RFC 1349 section 5.1).
            let options = ip.options().map_or(Options::NONE, |asked| asked.returned());
            let fields = Fields { tos: ip.tos, options: &options, ..ipv4::DEFAULT_TTL.into() };
            let sent = send_as(ip.dst_ip, ip.src_ip, fields, &reply, pmtu::DONT);
            if let Err(TxError::NoBufs) = sent {
                RX_REPLY_DROPS.fetch_add(1, Ordering::Relaxed);
            }
        }
        ICMP_ECHO_REPLY => {
            // Preserve the networking boot stage without taking the logger's
            // locks in NetRx. The idle/thread writer emits this actual event.
            let ours = icmp.identifier == 1 && icmp.sequence == 1;
            #[cfg(target_arch = "x86_64")]
            if ours && EXPECTED_GATEWAY.load(core::sync::atomic::Ordering::Relaxed) == u32::from_be_bytes(ip.src_ip) {
                GATEWAY_ECHO_RECEIVED.store(true, core::sync::atomic::Ordering::Release);
            }
            if ours && ip.src_ip == super::config().gateway {
                static ECHO_REPLY_NOTICE: crate::log_notice::Node = crate::log_notice::Node::new();
                ECHO_REPLY_NOTICE.post_again("NET: ICMP echo reply received from gateway");
            }
        }
        _ => {}
    }
}

/// Whether `l4` is an ICMP error, which draws no other (RFC 1122 section 3.2.2).
fn is_error(ip: &Ipv4Packet, l4: &[u8]) -> bool {
    const SOURCE_QUENCH: u8 = 4;
    const REDIRECT: u8 = 5;
    ip.protocol == PROTOCOL_ICMP
        && matches!(
            l4[0],
            ICMP_DEST_UNREACHABLE | SOURCE_QUENCH | REDIRECT | ICMP_TIME_EXCEEDED | ICMP_PARAMETER_PROBLEM
        )
}

pub fn send_port_unreachable(ip: &Ipv4Packet, l4: &[u8]) {
    send_error(ip, l4, (ICMP_DEST_UNREACHABLE, 3));
}

/// Tell the sender of `ip`, which carries `l4`, of an error of type and code
/// `kind`, with the original IP header and the first eight bytes behind it (RFC
/// 792). Broadcasts, multicast, noninitial fragments, other errors, and invalid
/// sources never draw one.
pub fn send_error(ip: &Ipv4Packet, l4: &[u8], kind: (u8, u8)) {
    tell(&Ipv4Packet { payload: l4, ..*ip }, ip.dst_ip, kind, 0, None);
}

/// `send_error` from this host's address `from`, for a packet that is not to it.
/// `word` is what the kind has behind the checksum, and `seen` the connection of
/// the error, when the firewall knows it.
pub fn tell(ip: &Ipv4Packet, from: [u8; 4], kind: (u8, u8), word: u32, seen: Option<Seen>) {
    let l4 = ip.payload;
    if l4.len() < 8
        || is_error(ip, l4)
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
    if !super::is_local_addr(ip.src_ip) {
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
    // As much of the packet as fits in a datagram of 576 bytes (RFC 1812
    // section 4.3.2.3), as Linux returns it.
    let mut packet = [0u8; 576 - 20];
    (packet[0], packet[1]) = kind;
    packet[4..8].copy_from_slice(&word.to_be_bytes());
    let start = ICMP_HEADER_SIZE + ip.header.len();
    let returned = &l4[..l4.len().min(packet.len() - start)];
    let len = start + returned.len();
    packet[ICMP_HEADER_SIZE..start].copy_from_slice(ip.header);
    packet[start..len].copy_from_slice(returned);
    let checksum = ipv4::internet_checksum(&packet[..len]);
    packet[2..4].copy_from_slice(&checksum.to_be_bytes());
    // With the precedence of internetwork control (RFC 1812 section 4.3.2.5).
    let fields = Fields { tos: 0xc0, seen, ..ipv4::DEFAULT_TTL.into() };
    if let Err(TxError::NoBufs) = send_as(from, ip.src_ip, fields, &packet[..len], pmtu::DONT) {
        RX_REPLY_DROPS.fetch_add(1, Ordering::Relaxed);
        // The error did not go out, so the next one may use this allowance, unless
        // another error has taken a later one meanwhile.
        if let Some((next, taken)) = allowance {
            let _ = NEXT.compare_exchange(taken, next, Ordering::Relaxed, Ordering::Relaxed);
        }
    }
}
