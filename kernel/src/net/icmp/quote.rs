//! What a report of a packet that was too big says of a TCP segment (RFC 1191, RFC 8201).

use super::super::ip::Ip;
use super::super::{ipv4, ipv6};

/// The base TCP header.
const TCP_HEADER: u16 = 20;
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
    /// The path MTU a connection that accepts this report sizes for: the
    /// next hop's, kept at or above `MIN_TCP_PATH_MTU`, or IPv6's minimum.
    pub(crate) fn accepted_mtu(&self) -> u16 {
        let least = if self.dst.is_v4() { MIN_TCP_PATH_MTU } else { ipv6::MIN_MTU as u16 };
        self.next_hop_mtu.max(least)
    }

    /// Accept a reduction only for a segment's data still in flight. All of it is counted
    /// in bytes of data: `options` is what each segment of the connection has beside them.
    pub(crate) fn smaller_mss(
        &self,
        options: u16,
        current_mss: u16,
        first_unacked: u32,
        outstanding: usize,
    ) -> Option<u16> {
        let offset = self.sequence.wrapping_sub(first_unacked) as usize;
        let ip_header = if self.dst.is_v4() { ipv4::IPV4_HEADER_MIN_SIZE } else { ipv6::HEADER_SIZE };
        let headers = ip_header as u16 + TCP_HEADER + options;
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
