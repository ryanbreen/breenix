//! ICMP (Internet Control Message Protocol) implementation
//!
//! Implements ICMP echo (ping) request and reply (RFC 792).

use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

use super::counters::{self, Mib};
use super::ipv4::{self, Handled, Ipv4Packet, PROTOCOL_ICMP};
use super::TxError;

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

/// ICMP header size
pub const ICMP_HEADER_SIZE: usize = 8;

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

    /// Accept a reduction only for a segment's data still in flight.
    pub(crate) fn smaller_mss(
        &self,
        current_mss: u16,
        first_unacked: u32,
        outstanding: usize,
    ) -> Option<u16> {
        let offset = self.sequence.wrapping_sub(first_unacked) as usize;
        let quoted_data = self.packet_len.checked_sub(TCP_IPV4_HEADERS)?;
        let candidate = self.next_hop_mtu.max(MIN_TCP_PATH_MTU) - TCP_IPV4_HEADERS;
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
pub fn send(src: [u8; 4], dst: [u8; 4], message: &[u8]) -> Result<(), TxError> {
    counters::icmp_sent(message[0]);
    super::ip_output(src, dst, PROTOCOL_ICMP, ipv4::DEFAULT_TTL, message)
}

/// Handle an incoming ICMP packet
pub fn handle_icmp(ip: &Ipv4Packet, icmp: &IcmpPacket) -> Handled {
    if ipv4::internet_checksum(ip.payload) != 0 {
        counters::count(Mib::IcmpInMsgs);
        counters::count(Mib::IcmpInErrors);
        counters::count(Mib::IcmpInCsumErrors);
        return Handled::Done;
    }
    let handled = handle_message(ip, icmp);
    if handled == Handled::Done {
        counters::icmp_received(icmp.icmp_type);
    }
    handled
}

fn handle_message(ip: &Ipv4Packet, icmp: &IcmpPacket) -> Handled {
    match icmp.icmp_type {
        ICMP_ECHO_REQUEST => {
            let Ok(reply) = IcmpPacket::build_echo(
                ICMP_ECHO_REPLY, icmp.identifier, icmp.sequence, icmp.payload,
            ) else {
                RX_REPLY_DROPS.fetch_add(1, Ordering::Relaxed);
                return Handled::Done;
            };
            if let Err(TxError::NoBufs) = send(ip.dst_ip, ip.src_ip, &reply) {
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
        ICMP_DEST_UNREACHABLE => {
            if let Some(quote) = TcpMtuQuote::parse(icmp, ip.dst_ip) {
                super::tcp::handle_path_mtu(quote);
            } else if let Some((src, src_port, dst, dst_port, errno)) = udp_error_quote(icmp) {
                return super::udp::udp_icmp_error(src, src_port, dst, dst_port, errno);
            }
        }
        _ => {}
    }
    Handled::Done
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
    if let Err(TxError::NoBufs) = send(ip.dst_ip, ip.src_ip, &packet[..len]) {
        RX_REPLY_DROPS.fetch_add(1, Ordering::Relaxed);
        // The error did not go out, so the next one may use this allowance, unless
        // another error has taken a later one meanwhile.
        if let Some((next, taken)) = allowance {
            let _ = NEXT.compare_exchange(taken, next, Ordering::Relaxed, Ordering::Relaxed);
        }
    }
}

/// Extract an original UDP flow from an ICMP error. RFC 792 quotations may be
/// shorter than the original IP total length, so a full IPv4 parse is inappropriate.
pub fn udp_error_quote(icmp: &IcmpPacket) -> Option<([u8; 4], u16, [u8; 4], u16, i32)> {
    if icmp.icmp_type != ICMP_DEST_UNREACHABLE {
        return None;
    }
    let data = icmp.payload;
    if data.len() < 20 || data[0] >> 4 != 4 || data[0] & 15 < 5 || data[9] != ipv4::PROTOCOL_UDP {
        return None;
    }
    let header_len = (data[0] as usize & 15) * 4;
    if data.len() < header_len + 8
        || (u16::from_be_bytes([data[2], data[3]]) as usize) < header_len + 8
        || u16::from_be_bytes([data[6], data[7]]) & 0x1fff != 0
    {
        return None;
    }
    let udp_len = u16::from_be_bytes([data[header_len + 4], data[header_len + 5]]) as usize;
    let ip_len = u16::from_be_bytes([data[2], data[3]]) as usize;
    if udp_len < 8 || udp_len > ip_len - header_len {
        return None;
    }
    use crate::syscall::errno::*;
    let errno = match icmp.code {
        2 => ENOPROTOOPT,
        3 => ECONNREFUSED,
        4 => EMSGSIZE,
        6 | 9 => ENETUNREACH,
        7 => EHOSTDOWN,
        8 => ENONET,
        10 | 13 | 14 | 15 => EHOSTUNREACH,
        _ => return None, // Linux ignores transient errors without IP_RECVERR.
    };
    Some((
        [data[12], data[13], data[14], data[15]],
        u16::from_be_bytes([data[header_len], data[header_len + 1]]),
        [data[16], data[17], data[18], data[19]],
        u16::from_be_bytes([data[header_len + 2], data[header_len + 3]]),
        errno,
    ))
}
