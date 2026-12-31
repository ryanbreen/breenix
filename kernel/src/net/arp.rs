//! ARP (Address Resolution Protocol) implementation
//!
//! Implements RFC 826 for IPv4-to-Ethernet address resolution, on the ports of
//! network cards and on the tunnel devices that carry Ethernet frames.

use spin::Mutex;

use super::interface::{Link, MAX_PORTS};
use super::ethernet::{self, EthernetFrame, BROADCAST_MAC, ETHERTYPE_ARP};
use super::netdevice::{ATF_COM, ATF_PERM};
use crate::syscall::errno::ENOBUFS;

/// ARP hardware type for Ethernet
pub const ARP_HTYPE_ETHERNET: u16 = 1;

/// ARP protocol type for IPv4
pub const ARP_PTYPE_IPV4: u16 = 0x0800;

/// ARP operation: request
pub const ARP_OP_REQUEST: u16 = 1;

/// ARP operation: reply
pub const ARP_OP_REPLY: u16 = 2;

/// ARP packet header size for Ethernet/IPv4
pub const ARP_PACKET_SIZE: usize = 28;

/// The entries that each port has room for.
const PORT_ENTRIES: usize = 16;

/// Maximum ARP cache entries
const ARP_CACHE_SIZE: usize = PORT_ENTRIES * MAX_PORTS;

/// The most of an interface's entries that are set to stay. The other half is left
/// to learn in.
const MAX_PERMANENT: usize = PORT_ENTRIES / 2;

/// ARP cache entry
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Entry {
    pub link: Link,
    pub ip: [u8; 4],
    pub mac: [u8; 6],
    /// Set by arp(7)'s ATF_PERM: neither relearned nor evicted.
    permanent: bool,
}

impl Entry {
    /// arp(7)'s flags word. Only resolved neighbors are kept, so each entry
    /// is complete.
    pub fn flags(&self) -> i32 {
        ATF_COM | if self.permanent { ATF_PERM } else { 0 }
    }

    fn is_of(&self, link: Link, ip: &[u8; 4]) -> bool {
        self.link == link && self.ip == *ip
    }
}

/// ARP cache
static ARP_CACHE: Mutex<[Option<Entry>; ARP_CACHE_SIZE]> = Mutex::new([None; ARP_CACHE_SIZE]);

/// Initialize ARP subsystem
pub fn init() {
    // Cache is already initialized with default values
    #[cfg(target_arch = "x86_64")]
    log::debug!("ARP: Cache initialized ({} entries)", ARP_CACHE_SIZE);
}

/// Parsed ARP packet
#[derive(Debug)]
#[allow(dead_code)] // Protocol fields - all are part of the ARP specification
pub struct ArpPacket {
    /// Hardware type (should be 1 for Ethernet)
    pub htype: u16,
    /// Protocol type (should be 0x0800 for IPv4)
    pub ptype: u16,
    /// Hardware address length (6 for Ethernet)
    pub hlen: u8,
    /// Protocol address length (4 for IPv4)
    pub plen: u8,
    /// Operation (1 = request, 2 = reply)
    pub operation: u16,
    /// Sender hardware address (MAC)
    pub sender_mac: [u8; 6],
    /// Sender protocol address (IP)
    pub sender_ip: [u8; 4],
    /// Target hardware address (MAC)
    pub target_mac: [u8; 6],
    /// Target protocol address (IP)
    pub target_ip: [u8; 4],
}

impl ArpPacket {
    /// Parse an ARP packet from raw bytes
    pub fn parse(data: &[u8]) -> Option<Self> {
        if data.len() < ARP_PACKET_SIZE {
            return None;
        }

        let htype = u16::from_be_bytes([data[0], data[1]]);
        let ptype = u16::from_be_bytes([data[2], data[3]]);
        let hlen = data[4];
        let plen = data[5];
        let operation = u16::from_be_bytes([data[6], data[7]]);

        // Validate this is Ethernet/IPv4 ARP
        if htype != ARP_HTYPE_ETHERNET || ptype != ARP_PTYPE_IPV4 || hlen != 6 || plen != 4 {
            return None;
        }

        let sender_mac = [data[8], data[9], data[10], data[11], data[12], data[13]];
        let sender_ip = [data[14], data[15], data[16], data[17]];
        let target_mac = [data[18], data[19], data[20], data[21], data[22], data[23]];
        let target_ip = [data[24], data[25], data[26], data[27]];

        Some(ArpPacket {
            htype,
            ptype,
            hlen,
            plen,
            operation,
            sender_mac,
            sender_ip,
            target_mac,
            target_ip,
        })
    }

    /// Build an ARP packet
    pub fn build(
        operation: u16,
        sender_mac: &[u8; 6],
        sender_ip: &[u8; 4],
        target_mac: &[u8; 6],
        target_ip: &[u8; 4],
    ) -> [u8; ARP_PACKET_SIZE] {
        let mut packet = [0; ARP_PACKET_SIZE];
        packet[0..2].copy_from_slice(&ARP_HTYPE_ETHERNET.to_be_bytes());
        packet[2..4].copy_from_slice(&ARP_PTYPE_IPV4.to_be_bytes());
        packet[4] = 6;
        packet[5] = 4;
        packet[6..8].copy_from_slice(&operation.to_be_bytes());
        packet[8..14].copy_from_slice(sender_mac);
        packet[14..18].copy_from_slice(sender_ip);
        packet[18..24].copy_from_slice(target_mac);
        packet[24..28].copy_from_slice(target_ip);
        packet
    }
}

/// An ARP packet in a minimum-size Ethernet II frame, padded and built in
/// place, so ARP output has no allocation to refuse.
fn arp_frame(
    src_mac: &[u8; 6],
    dst_mac: &[u8; 6],
    packet: &[u8; ARP_PACKET_SIZE],
) -> [u8; ethernet::ETHERNET_MIN_SIZE] {
    const _: () = assert!(
        ethernet::ETHERNET_HEADER_SIZE + ARP_PACKET_SIZE <= ethernet::ETHERNET_MIN_SIZE
    );
    let mut frame = [0; ethernet::ETHERNET_MIN_SIZE];
    EthernetFrame::write_header(&mut frame, src_mac, dst_mac, ETHERTYPE_ARP);
    frame[ethernet::ETHERNET_HEADER_SIZE..][..ARP_PACKET_SIZE].copy_from_slice(packet);
    frame
}

/// Handle an ARP packet that came by `link`
pub fn handle_arp(link: Link, eth_frame: &EthernetFrame, arp: &ArpPacket) {
    crate::tracing::providers::net_rx::count_arp();

    let config = super::config();
    let our_mac = match super::link_mac(link) {
        Some(mac) => mac,
        None => return,
    };

    super::dhcp::observe_arp(link, arp.sender_mac, arp.sender_ip, arp.target_ip);
    // An unconfigured interface must not answer probes for 0.0.0.0.
    if config.address_on(link).is_none() {
        return;
    }

    // Always learn from ARP packets (update cache with sender info). A probe has no
    // address of the sender's yet (RFC 5227 section 1.1).
    if arp.sender_ip != [0; 4] {
        if update_cache(link, &arp.sender_ip, &arp.sender_mac) {
            super::notices::changed();
        }
        super::flush_arp_pending_packets(link, &arp.sender_ip, &arp.sender_mac);
    }

    // Check if this ARP is for us
    if !config.answers_for(link, arp.target_ip) {
        return;
    }

    match arp.operation {
        ARP_OP_REQUEST => {
            let reply = ArpPacket::build(
                ARP_OP_REPLY,
                &our_mac,
                &arp.target_ip,
                &arp.sender_mac,
                &arp.sender_ip,
            );

            let _ = super::transmit_frame(link, &arp_frame(&our_mac, &eth_frame.src_mac, &reply));
        }
        ARP_OP_REPLY => {
            if link.is_port() && arp.sender_ip == config.gateway {
                static NOTICE: crate::log_notice::Node = crate::log_notice::Node::new();
                static POSTED: core::sync::atomic::AtomicBool =
                    core::sync::atomic::AtomicBool::new(false);
                if !POSTED.swap(true, core::sync::atomic::Ordering::Relaxed) {
                    let mut line = *b"NET: ARP resolved gateway MAC: 00:00:00:00:00:00";
                    let hex = b"0123456789abcdef";
                    for (i, byte) in arp.sender_mac.iter().enumerate() {
                        line[31 + i * 3] = hex[(byte >> 4) as usize];
                        line[32 + i * 3] = hex[(byte & 15) as usize];
                    }
                    if let Ok(text) = core::str::from_utf8(&line) {
                        NOTICE.post_again(text);
                    }
                }
            }
        }
        _ => {}
    }
}

/// Update the ARP cache with a new entry. Returns whether that is news.
/// Uses bottom-half exclusion on x86_64 and IRQ masking on aarch64 because the
/// network softirq also calls this through process_rx → handle_arp.
fn update_cache(link: Link, ip: &[u8; 4], mac: &[u8; 6]) -> bool {
    let _guard = super::net_lock_guard();
    let mut cache = ARP_CACHE.lock();

    let known = cache.iter().position(|slot| slot.is_some_and(|entry| entry.is_of(link, ip)));
    let before = known.and_then(|at| cache[at]);
    if before.is_some_and(|entry| entry.permanent) {
        return false;
    }
    store(&mut cache, known, Entry { link, ip: *ip, mac: *mac, permanent: false });
    before.is_none_or(|entry| entry.mac != *mac)
}

/// Put `entry` in slot `at`, else in an empty slot, else in place of the first
/// entry that is not permanent. An interface with `PORT_ENTRIES` gives up one of its
/// own, so that the neighbors of one port do not drive out another's.
fn store(cache: &mut [Option<Entry>; ARP_CACHE_SIZE], at: Option<usize>, entry: Entry) {
    let learned = |slot: &Option<Entry>, own: bool| {
        slot.is_some_and(|old| !old.permanent && (!own || old.link == entry.link))
    };
    let full = cache.iter().flatten().filter(|old| old.link == entry.link).count() >= PORT_ENTRIES;
    let slot = at
        .or_else(|| cache.iter().position(|slot| full && learned(slot, true)))
        .or_else(|| cache.iter().position(Option::is_none))
        .or_else(|| cache.iter().position(|slot| learned(slot, false)));
    // The bounds on the permanent ones leave slots that are not.
    if let Some(slot) = slot {
        cache[slot] = Some(entry);
    }
}

/// Set an entry by hand (SIOCSARP). ENOBUFS when no more may be permanent.
pub fn set(link: Link, ip: &[u8; 4], mac: &[u8; 6], permanent: bool) -> Result<(), i32> {
    let _guard = super::net_lock_guard();
    let mut cache = ARP_CACHE.lock();
    let known = cache.iter().position(|slot| slot.is_some_and(|entry| entry.is_of(link, ip)));
    let others = || cache.iter().flatten().filter(|entry| entry.permanent && !entry.is_of(link, ip));
    let own = others().filter(|entry| entry.link == link).count();
    if permanent && (own >= MAX_PERMANENT || others().count() >= MAX_PERMANENT * MAX_PORTS) {
        return Err(ENOBUFS);
    }
    store(&mut cache, known, Entry { link, ip: *ip, mac: *mac, permanent });
    Ok(())
}

/// Delete an entry (SIOCDARP); false when `ip` has no entry.
pub fn remove(link: Link, ip: &[u8; 4]) -> bool {
    let _guard = super::net_lock_guard();
    let mut cache = ARP_CACHE.lock();
    let known = cache.iter_mut().find(|slot| slot.is_some_and(|entry| entry.is_of(link, ip)));
    known.is_some_and(|slot| slot.take().is_some())
}

/// The entry for `ip` on `link`.
pub fn entry(link: Link, ip: &[u8; 4]) -> Option<Entry> {
    entries().into_iter().flatten().find(|entry| entry.is_of(link, ip))
}

/// The cache's entries, in order.
pub fn entries() -> [Option<Entry>; ARP_CACHE_SIZE] {
    let _guard = super::net_lock_guard();
    let entries = *ARP_CACHE.lock();
    entries
}

/// Look up a MAC address in the ARP cache.
/// Uses bottom-half exclusion on x86_64 and IRQ masking on aarch64 to prevent
/// same-CPU re-entry from the network softirq.
pub fn lookup(link: Link, ip: &[u8; 4]) -> Option<[u8; 6]> {
    let _guard = super::net_lock_guard();
    let cache = ARP_CACHE.lock();
    let mac = cache.iter().flatten().find(|entry| entry.is_of(link, ip)).map(|entry| entry.mac);
    mac
}

/// Send an ARP request for an IP address on `link`
pub fn request(link: Link, target_ip: &[u8; 4]) -> Result<(), &'static str> {
    let source = super::config().asks_from(link, *target_ip);
    let our_mac = super::link_mac(link).ok_or("Network device not initialized")?;

    let arp_packet = ArpPacket::build(
        ARP_OP_REQUEST,
        &our_mac,
        &source,
        &[0, 0, 0, 0, 0, 0], // Unknown target MAC
        target_ip,
    );

    super::transmit_frame(link, &arp_frame(&our_mac, &BROADCAST_MAC, &arp_packet))?;

    Ok(())
}

/// Send a probe for no address by `link`, whose switches learn from it where `link`'s
/// hardware address is.
pub fn probe_none(link: Link) -> Result<(), &'static str> {
    let mac = super::link_mac(link).ok_or("Network device not initialized")?;
    let probe = ArpPacket::build(ARP_OP_REQUEST, &mac, &[0; 4], &[0; 6], &[0; 4]);
    super::transmit_frame(link, &arp_frame(&mac, &BROADCAST_MAC, &probe))
}

/// Drop the neighbors learned on `link` when DHCP invalidates its configuration.
pub fn clear(link: Link) {
    let _guard = super::net_lock_guard();
    for slot in ARP_CACHE.lock().iter_mut() {
        if slot.is_some_and(|entry| entry.link == link && !entry.permanent) {
            *slot = None;
        }
    }
}

/// Drop the entries of `link`, permanent ones included, when it goes down.
pub fn flush(link: Link) {
    let _guard = super::net_lock_guard();
    for slot in ARP_CACHE.lock().iter_mut() {
        if slot.is_some_and(|entry| entry.link == link) {
            *slot = None;
        }
    }
}
