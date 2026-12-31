//! What the sender of a packet is told that rules reject: an ICMP error, or a
//! reset of its connection. No packet of either kind draws another, nor does one
//! to many hosts.

use super::super::icmp::{self, ICMP_DEST_UNREACHABLE};
use super::super::icmpv6;
use super::super::inet6;
use super::super::interface::Link;
use super::super::ip::Ip;
use super::super::ipv4::{self, Fields, Ipv4Packet, PROTOCOL_TCP};
use super::super::ipv6::{self, Ipv6Packet, Payload};
use super::super::tcp::{tcp_checksum, TCP_HEADER_MIN_SIZE};
use super::expr::Reject;
use super::track::{self, Seen};

const FIN: u8 = 1;
const SYN: u8 = 2;
const RST: u8 = 4;
const ACK: u8 = 16;

/// The connection of an answer to a packet of the connection `seen`: it is about
/// that one, and goes the other way.
pub fn answers(seen: Seen) -> Seen {
    match seen.entry {
        Some((reply, status)) => Seen { state: track::RELATED, entry: Some((!reply, status)) },
        None => Seen { state: track::INVALID, entry: None },
    }
}

/// The reset that answers `segment`, of which `len` bytes were sent (RFC 9293
/// section 3.5.2). None for a reset, and for a damaged one, whose ports may be
/// another connection's.
fn reset(segment: &[u8], len: usize, from: Ip, to: Ip) -> Option<[u8; TCP_HEADER_MIN_SIZE]> {
    let header = segment.first_chunk::<TCP_HEADER_MIN_SIZE>()?;
    let data = len.checked_sub(usize::from(header[12] >> 4) * 4)?;
    let flags = header[13];
    if flags & RST != 0 || segment.len() >= len && tcp_checksum(from, to, &segment[..len]) != 0 {
        return None;
    }
    let mut out = [0; TCP_HEADER_MIN_SIZE];
    out[..2].copy_from_slice(&header[2..4]);
    out[2..4].copy_from_slice(&header[..2]);
    out[12] = (TCP_HEADER_MIN_SIZE as u8 / 4) << 4;
    if flags & ACK != 0 {
        out[4..8].copy_from_slice(&header[8..12]);
        out[13] = RST;
    } else {
        let sequence = u32::from_be_bytes([header[4], header[5], header[6], header[7]]);
        let ends = [SYN, FIN].iter().filter(|flag| flags & **flag != 0).count();
        let next = sequence.wrapping_add((data + ends) as u32);
        out[8..12].copy_from_slice(&next.to_be_bytes());
        out[13] = RST | ACK;
    }
    let checksum = tcp_checksum(to, from, &out);
    out[16..18].copy_from_slice(&checksum.to_be_bytes());
    Some(out)
}

pub fn answer4(ip: &Ipv4Packet, reject: Reject, seen: Option<Seen>) {
    if ipv4::is_multicast(ip.dst_ip) || super::super::is_broadcast_addr(ip.dst_ip) {
        return;
    }
    let seen = seen.map(answers);
    let code = match reject {
        Reject::Reset => {
            let len = usize::from(ip.total_length) - ip.header.len();
            let segment = (ip.protocol == PROTOCOL_TCP).then_some(ip.payload);
            let (from, to) = (ip.src_ip.into(), ip.dst_ip.into());
            if let Some(reset) = segment.and_then(|segment| reset(segment, len, from, to)) {
                let fields = Fields { seen, ..ipv4::DEFAULT_TTL.into() };
                // As lost as any other packet, when it cannot be sent.
                let _ = super::super::ip_output(ip.dst_ip, ip.src_ip, PROTOCOL_TCP, fields, &reset);
            }
            return;
        }
        Reject::Unreachable(code) => code,
        // No route, the port, the host, and a prohibition (nft(8)).
        Reject::Either(code) => [0, 3, 1, 13][usize::from(code & 3)],
    };
    // Of a packet on its way out or through, the error is from this host itself.
    let config = super::super::config();
    let own = [ip.dst_ip, ip.src_ip].into_iter().find(|addr| config.is_local(*addr));
    let from = own.unwrap_or_else(|| config.source(ip.src_ip));
    icmp::tell(ip, from, (ICMP_DEST_UNREACHABLE, code), 0, seen);
}

pub fn answer6(ip: &Ipv6Packet, reject: Reject, seen: Option<Seen>) {
    if ipv6::is_multicast(&ip.dst) {
        return;
    }
    let sender = seen.map_or(inet6::Sender::Host, |seen| inet6::Sender::Firewall(answers(seen)));
    let code = match reject {
        Reject::Reset => {
            let segment = match ip.payload() {
                Payload::Upper { next: ipv6::TCP, message, .. } => message,
                _ => return,
            };
            let len = ipv6::HEADER_SIZE + ip.payload_len() - (ip.bytes.len() - segment.len());
            if let Some(reset) = reset(segment, len, ip.src.into(), ip.dst.into()) {
                let _ = inet6::output(&ip.dst, &ip.src, ipv6::TCP, inet6::answering(ip), &reset, sender);
            }
            return;
        }
        Reject::Unreachable(code) => code,
        Reject::Either(code) => [0, 4, 3, 1][usize::from(code & 3)],
    };
    let own = |addr: &ipv6::Addr| inet6::here(None, addr, Some(ip.link)).is_some();
    let here = [ip.dst, ip.src].into_iter().find(own);
    let by = Some(ip.link).filter(|_| ipv6::is_link_local(&ip.src));
    let Some(from) = here.or_else(|| inet6::source_to(&ip.src, by)) else { return };
    // What this host sent itself is answered however often it comes.
    let link = if own(&ip.src) { Link::Loopback } else { ip.link };
    inet6::tell(&Ipv6Packet { link, ..*ip }, &from, (icmpv6::DESTINATION_UNREACHABLE, code), 0, sender);
}
