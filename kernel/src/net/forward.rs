//! Packets for other hosts (RFC 1812, RFC 8200, and RFC 4443), which this host
//! sends on when it is told to, and the settings that tell it
//! (networking/ip-sysctl).
//!
//! `ipv4.rs` and `inet6.rs` give a packet here that came in a frame to this host
//! and is to no address of its own. It leaves by the interface its route names,
//! which can be the one it came by. The rules see it on the way
//! (`firewall::crosses`). Tunnel devices have `eth0`'s settings.

use alloc::vec::Vec;

use super::arp_pending::{self, Forwarded};
use super::counters::Mib;
use super::firewall::{self, Goes, Journey, Pass, Seen};
use super::fragment::{self, DONT_FRAGMENT, MORE_FRAGMENTS};
use super::fragment6::{self, Packets};
use super::icmp::{self, ICMP_DEST_UNREACHABLE, ICMP_TIME_EXCEEDED};
use super::icmpv6;
use super::ip::Ip;
use super::ipv4::{self, Ipv4Packet, IPV4_HEADER_MIN_SIZE};
use super::ipv6::{self, Ipv6Packet};
use super::{inet6, with_config, Toward, TxError, Way, Wish};
use crate::sync::IrqSpinLock;

/// Network unreachable, and too big to go on whole (RFC 792).
const NO_ROUTE: u8 = 0;
const FRAGMENTATION_NEEDED: u8 = 4;
/// A redirect's kind, for one host.
const REDIRECT: (u8, u8) = (5, 1);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Setting {
    Forwards4,
    Forwards6,
    Redirects,
    /// Whether this host answers for the neighbors that `proxies` has for IPv6.
    ProxyNdp,
}

/// Whose setting it is: of all interfaces, of new ones, or of one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    All,
    Default,
    Ethernet,
    Loopback,
}

static SETTINGS: IrqSpinLock<[[i32; 4]; 4]> = IrqSpinLock::new([[0; 4], [0; 4], [1; 4], [0; 4]]);

pub fn get(setting: Setting, place: Place) -> i32 {
    SETTINGS.lock()[setting as usize][place as usize]
}

/// Set it as it was written. A packet asks the interface it came by, and the
/// setting of all writes the others: IPv4's when it changes, and IPv6's always.
pub fn set(setting: Setting, place: Place, value: i32) {
    let routes = {
        let mut settings = SETTINGS.lock();
        let row = &mut settings[setting as usize];
        let before = core::mem::replace(&mut row[place as usize], value);
        let spreads = match setting {
            Setting::Forwards4 => before != value,
            Setting::Forwards6 => true,
            Setting::Redirects | Setting::ProxyNdp => false,
        };
        if place == Place::All && spreads {
            *row = [value; 4];
        }
        let on = |setting: Setting| settings[setting as usize][Place::Ethernet as usize] != 0;
        firewall::set_forwards(false, on(Setting::Forwards4));
        firewall::set_forwards(true, on(Setting::Forwards6));
        on(Setting::Forwards6)
    };
    if setting == Setting::Forwards6 {
        inet6::set_router(routes);
    }
}

/// Who was told of a better way, how often, and when it is told again.
#[derive(Clone, Copy)]
struct Told {
    who: Ip,
    times: u32,
    next: u64,
}

/// Whether to tell `who`, whose address ends in `low`, of a better way: at once,
/// and then at longer and longer intervals, for some do not listen.
fn may_redirect(who: Ip, low: u8) -> bool {
    const FIRST_MS: u64 = 1_000;
    const MOST: u32 = 6;
    static TOLD: IrqSpinLock<[Told; 16]> = IrqSpinLock::new([Told { who: Ip::ANY_V4, times: 0, next: 0 }; 16]);
    let now = inet6::now_ms();
    let mut told = TOLD.lock();
    let told = &mut told[usize::from(low) % 16];
    if told.who != who || now >= told.next + (FIRST_MS << MOST) {
        *told = Told { who, times: 0, next: 0 };
    }
    if now < told.next {
        return false;
    }
    *told = Told { who, times: MOST.min(told.times + 1), next: now + (FIRST_MS << told.times) };
    true
}

fn copy(packet: &[u8]) -> Option<Vec<u8>> {
    let mut copy = Vec::new();
    copy.try_reserve_exact(packet.len()).ok()?;
    copy.extend_from_slice(packet);
    Some(copy)
}

fn seal(header: &mut [u8]) {
    header[10..12].fill(0);
    let checksum = ipv4::internet_checksum(header);
    header[10..12].copy_from_slice(&checksum.to_be_bytes());
}

/// `packet`, a datagram or a fragment, in packets of at most `most` bytes,
/// whether its sender allows that or not.
pub fn cut4(packet: Vec<u8>, most: u16) -> Result<Vec<Vec<u8>>, TxError> {
    let mut packets = Vec::new();
    if packet.len() <= usize::from(most) {
        packets.try_reserve_exact(1).map_err(|_| TxError::NoBufs)?;
        packets.push(packet);
        return Ok(packets);
    }
    let ip = Ipv4Packet::parse(&packet).ok_or(TxError::MsgSize)?;
    let header = ip.header.len();
    // `pieces` counts the header without options.
    let room = usize::from(most).saturating_sub(header - IPV4_HEADER_MIN_SIZE);
    let pieces = fragment::pieces(ip.payload.len(), room).ok_or(TxError::MsgSize)?;
    packets.try_reserve_exact(ip.payload.len() * 2 / room.max(1) + 2).map_err(|_| TxError::NoBufs)?;
    let (at, more) = (ip.flags_fragment & 0x1fff, ip.flags_fragment & MORE_FRAGMENTS);
    // One that was not to be cut can be without a number.
    let id = if ip.identification == 0 { crate::random::next_u64() as u16 } else { ip.identification };
    let later = ip.options().ok_or(TxError::MsgSize)?.later();
    for piece in pieces {
        let len = header + piece.len;
        let mut part = Vec::new();
        part.try_reserve_exact(len).map_err(|_| TxError::NoBufs)?;
        part.extend_from_slice(ip.header);
        part.extend_from_slice(&ip.payload[piece.start..][..piece.len]);
        if piece.start != 0 {
            part[IPV4_HEADER_MIN_SIZE..header].copy_from_slice(later.bytes());
        }
        part[2..4].copy_from_slice(&(len as u16).to_be_bytes());
        part[4..6].copy_from_slice(&id.to_be_bytes());
        part[6..8].copy_from_slice(&((piece.flags_offset | more) + at).to_be_bytes());
        seal(&mut part[..header]);
        packets.push(part);
    }
    Ok(packets)
}

/// What the sender of a packet that waits for its next hop is told of.
fn quote(came: &[u8], most: usize, pass: &Pass) -> Option<Forwarded> {
    Some(Forwarded { quote: copy(&came[..came.len().min(most)])?, seen: pass.answer() })
}

/// Send `ip` on, whose header is right and whose source is another host's.
/// Returns what became of it, to be counted.
pub fn forward4(ip: &Ipv4Packet, pass: &mut Pass, journey: &mut Journey) -> Mib {
    let came = journey.came(ip.bytes);
    let tell = |packet: &[u8], kind: (u8, u8), word: u32, seen: Option<Seen>| {
        if let Some(packet) = Ipv4Packet::parse(packet) {
            icmp::tell(&packet, with_config(|cfg| cfg.source(packet.src_ip)), kind, word, seen, false);
        }
    };
    let (from, to) = (ip.src_ip, ip.dst_ip);
    if ipv4::never_passes(from) || ipv4::never_passes(to) {
        return Mib::IpInAddrErrors;
    }
    let options = if ip.header.len() == IPV4_HEADER_MIN_SIZE {
        None
    } else {
        match ip.options() {
            None => return Mib::IpInHdrErrors,
            Some(options) if options.is_routed() => return Mib::IpInDiscards,
            options => options,
        }
    };
    let wish = Wish { came: Some((ip.link, from)), ..Wish::default() };
    let way = with_config(|cfg| cfg.way([0; 4], to, wish).map(|way| (way, cfg.mtu_of(&way))));
    let Some((Way { link, source, toward: Toward::Next(next_hop), .. }, mtu)) = way else {
        tell(came, (ICMP_DEST_UNREACHABLE, NO_ROUTE), 0, pass.answer());
        return Mib::IpOutNoRoutes;
    };
    if ip.ttl <= 1 {
        tell(came, (ICMP_TIME_EXCEEDED, 0), 0, pass.answer());
        return Mib::IpInHdrErrors;
    }
    // One that came in fragments may leave in as many.
    let most = pass.joined.map_or(mtu, |longest| longest.min(mtu));
    if pass.joined.is_none() && ip.bytes.len() > usize::from(most) && ip.flags_fragment & DONT_FRAGMENT != 0 {
        tell(came, (ICMP_DEST_UNREACHABLE, FRAGMENTATION_NEEDED), most.into(), pass.answer());
        return Mib::IpFragFails;
    }
    let Some(mut now) = copy(ip.bytes) else { return Mib::IpOutDiscards };
    now[8] -= 1;
    let header = &mut now[..ip.header.len()];
    if let Some(options) = &options {
        let options = options.arrived(source, super::is_local_addr, super::since_midnight());
        header[IPV4_HEADER_MIN_SIZE..].copy_from_slice(options.bytes());
    }
    seal(header);
    if firewall::sees_crossings() {
        match firewall::crosses(&now, came, false, (ip.link, link), pass, journey) {
            Goes::On => {}
            Goes::As(new) => now = new,
            Goes::Nowhere => return Mib::IpInDiscards,
        }
    }
    // The sender can reach the next hop itself when both are on one link (RFC 1812
    // section 5.2.7.2, and RFC 1620). With a translated packet that would not do.
    let near = |addr| with_config(|cfg| cfg.way([0; 4], addr, Some(link))).is_some_and(|way| way.is_near(addr));
    if options.is_none()
        && ip.link == link
        && !with_config(|cfg| cfg.points(link))
        && now[12..20] == came[12..20]
        && near(from)
        && from != next_hop
        && get(Setting::Redirects, Place::All).max(get(Setting::Redirects, Place::Ethernet)) != 0
        && may_redirect(from.into(), from[3])
    {
        tell(&now, REDIRECT, u32::from_be_bytes(next_hop), pass.answer());
    }
    let Ok(packets) = cut4(now, most) else { return Mib::IpOutDiscards };
    if let Some(mac) = super::neighbor_mac(link, &next_hop, false) {
        let sent = packets.iter().try_for_each(|packet| super::send_ipv4_to(link, &mac, packet, true));
        return if sent.is_ok() { Mib::IpForwDatagrams } else { Mib::IpOutDiscards };
    }
    // As much as an error returns.
    let quote = quote(came, 576 - 28, pass);
    let queued = quote.is_some() && arp_pending::enqueue_arp_pending(link, next_hop, packets, true, quote).is_ok();
    if queued { Mib::IpForwDatagrams } else { Mib::IpOutDiscards }
}

/// `forward4` for IPv6, whose routers never cut a packet: one that rules had put
/// together leaves in fragments no longer than those it came in, or than each link
/// takes. A routing header is for whom the packet is to, and nobody on the way looks
/// at it (RFC 8200 section 4).
pub fn forward6(ip: &Ipv6Packet, pass: &mut Pass, journey: &mut Journey) -> Mib {
    let came = journey.came(ip.bytes);
    let tell = |kind: (u8, u8), word: u32, seen: Option<Seen>| {
        let from = inet6::source_to(&ip.src, None);
        if let (Some(came), Some(from)) = (Ipv6Packet::parse(came, ip.link), from) {
            inet6::tell(&came, &from, kind, word, inet6::Sender::Host(seen));
        }
    };
    if ipv6::never_passes(&ip.src) || ipv6::never_passes(&ip.dst) {
        return Mib::IpInAddrErrors;
    }
    let Some((link, next_hop)) = inet6::next_hop(&ip.dst, None) else {
        tell((icmpv6::DESTINATION_UNREACHABLE, NO_ROUTE), 0, pass.answer());
        return Mib::IpOutNoRoutes;
    };
    if ip.marks.hop_limit <= 1 {
        tell((icmpv6::TIME_EXCEEDED, 0), 0, pass.answer());
        return Mib::IpInHdrErrors;
    }
    let mtu = inet6::mtu_toward(None, &ip.dst, link.into());
    if pass.joined.is_none() && ip.bytes.len() > usize::from(mtu) {
        tell((icmpv6::PACKET_TOO_BIG, 0), mtu.into(), pass.answer());
        return Mib::IpFragFails;
    }
    let Some(mut now) = copy(ip.bytes) else { return Mib::IpOutDiscards };
    now[7] -= 1;
    if firewall::sees_crossings() {
        match firewall::crosses(&now, came, true, (ip.link, link), pass, journey) {
            Goes::On => {}
            Goes::As(new) => now = new,
            Goes::Nowhere => return Mib::IpInDiscards,
        }
    }
    let on_link = next_hop == ip.dst || ipv6::is_link_local(&next_hop);
    if on_link
        && ip.link == link
        && now[8..40] == came[8..40]
        && ip.src != next_hop
        && inet6::next_hop(&ip.src, Some(link)) == Some((link, ip.src))
        && may_redirect(ip.src.into(), ip.src[15])
    {
        inet6::redirect(link, &ip.src, &next_hop, &ip.dst, &now);
    }
    let most = pass.joined.map_or(mtu, |longest| longest.min(mtu)).max(ipv6::MIN_MTU as u16);
    let packets = if now.len() > usize::from(most) {
        fragment6::split(&now, most.into(), crate::random::next_u64() as u32)
    } else {
        Ok(Packets::one(now))
    };
    let quote = || quote(came, ipv6::MIN_MTU - ipv6::HEADER_SIZE - icmpv6::MESSAGE_HEADER, pass);
    match packets.and_then(|packets| inet6::pass_on(link, &ip.dst, packets, quote)) {
        Ok(()) => Mib::IpForwDatagrams,
        Err(_) => Mib::IpOutDiscards,
    }
}
