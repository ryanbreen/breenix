//! ARP (Address Resolution Protocol) implementation
//!
//! Implements RFC 826 for IPv4-to-Ethernet address resolution, on the ports of
//! network cards and on the tunnel devices that carry Ethernet frames.
//!
//! The entries are IPv6's neighbors with IPv4's addresses (`neighbors.rs`): asked for, and
//! confirmed, in the same way, of those that RFC 1122 section 2.3.2.1 lists.

use alloc::vec::Vec;
use spin::Mutex;

use super::arp_pending::{self, Waiting};
use super::interface::{Link, NetConfig, MAX_PORTS, MAX_TUNNELS};
use super::ethernet::{self, EthernetFrame, BROADCAST_MAC, ETHERTYPE_ARP};
use super::nd_timer;
use super::neighbors::{self, Neighbor, Neighbors, Sent, State, Step, ASK_MS, REACHABLE_MS};
use super::netdevice::{ATF_COM, ATF_PERM};
use crate::syscall::errno::{EINVAL, ENOBUFS, ENOMEM};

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

/// The entries that each interface has room for without the heap (`neighbors.rs`), beside
/// those that are asked for.
const ENTRIES: usize = 32;

/// The most of them that are set to stay.
const MAX_PERMANENT: usize = 8;

/// An entry as others see it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Entry {
    pub link: Link,
    pub ip: [u8; 4],
    /// None while it is asked for.
    pub mac: Option<[u8; 6]>,
    pub state: State,
}

impl Entry {
    fn of(link: Link, neighbor: &Neighbor<[u8; 4], Waiting>, now: u64) -> Self {
        let mac = (!neighbor.is_incomplete()).then_some(neighbor.mac);
        Self { link, ip: neighbor.addr, mac, state: neighbor.state_at(now) }
    }

    /// arp(7)'s flags word: 0 while there is no hardware address.
    pub fn flags(&self) -> i32 {
        match self.state {
            State::Incomplete { .. } => 0,
            State::Permanent => ATF_COM | ATF_PERM,
            _ => ATF_COM,
        }
    }
}

type OnThis = Neighbors<[u8; 4], Waiting, ENTRIES>;

/// The neighbors of one interface.
struct OnLink {
    /// None while this is no interface's.
    link: Option<Link>,
    neighbors: OnThis,
}

/// By the clock of `nd_timer`'s thread.
fn now_ms() -> u64 {
    super::monotonic_ns() / 1_000_000
}

/// ARP cache
static ARP_CACHE: Mutex<[OnLink; MAX_PORTS + MAX_TUNNELS]> =
    Mutex::new([const { OnLink { link: None, neighbors: Neighbors::new() } }; MAX_PORTS + MAX_TUNNELS]);

/// Do `f` with the neighbors of `link`. None for an interface that has none yet.
/// Uses bottom-half exclusion on x86_64 and IRQ masking on aarch64, because the network
/// softirq comes here too.
fn known_on<R>(link: Link, f: impl FnOnce(&mut OnThis) -> R) -> Option<R> {
    let _guard = super::net_lock_guard();
    let mut cache = ARP_CACHE.lock();
    cache.iter_mut().find(|on| on.link == Some(link)).map(|on| f(&mut on.neighbors))
}

/// `known_on`, for one that is to have neighbors. There is a place for each interface that
/// can be, so None is for one that is not on any link.
fn on<R>(link: Link, f: impl FnOnce(&mut OnThis) -> R) -> Option<R> {
    let _guard = super::net_lock_guard();
    let mut cache = ARP_CACHE.lock();
    let at = cache.iter().position(|on| on.link == Some(link));
    let at = at.or_else(|| cache.iter().position(|on| on.link.is_none()))?;
    cache[at].link = Some(link);
    Some(f(&mut cache[at].neighbors))
}

/// Initialize ARP subsystem
pub fn init() {
    // Cache is already initialized with default values
    #[cfg(target_arch = "x86_64")]
    log::debug!("ARP: Cache initialized (up to {} entries for each interface)", super::neighbors::KNOWN);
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
    // address of the sender's yet (RFC 5227 section 1.1). No host has the hardware address 0.
    if arp.sender_ip != [0; 4] && arp.sender_mac != [0; 6] {
        let answers = arp.operation == ARP_OP_REPLY && config.answers_for(link, arp.target_ip);
        if update_cache(&config, link, &arp.sender_ip, &arp.sender_mac, answers) {
            super::notices::changed();
        }
        super::flush_arp_pending_packets(link, &arp.sender_ip, &arp.sender_mac);
    }

    // Check if this ARP is for us, or for a host that this one answers for.
    if !config.answers_for(link, arp.target_ip)
        && !(arp.operation == ARP_OP_REQUEST && super::proxies::answers4(&config, link, arp.sender_ip, arp.target_ip))
    {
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

/// Take in what a neighbor said of itself. It `answers` when it replied to this host: a
/// request, or a reply that nobody asked for, does not show that it hears this one (RFC
/// 4861 sections 7.2.3 and 7.2.5). Returns whether that is news.
fn update_cache(config: &NetConfig, link: Link, ip: &[u8; 4], mac: &[u8; 6], answers: bool) -> bool {
    let now = now_ms();
    let news = on(link, |neighbors| {
        let news = neighbors.learn(ip, *mac, now, |ip| config.leads_by(link, *ip));
        if let Some(entry) = neighbors.find(ip).filter(|entry| answers && entry.state != State::Permanent) {
            entry.confirm(now, now + REACHABLE_MS);
        }
        news
    });
    news == Some(true)
}

/// Set an entry by hand (SIOCSARP). ENOBUFS when no more may be permanent, or there is no
/// place for it.
pub fn set(link: Link, ip: &[u8; 4], mac: &[u8; 6], permanent: bool) -> Result<(), i32> {
    if *mac == [0; 6] {
        return Err(EINVAL);
    }
    let (config, now) = (super::config(), now_ms());
    let set = on(link, |neighbors| {
        if permanent && neighbors.permanent_beside(ip) >= MAX_PERMANENT {
            return Err(ENOBUFS);
        }
        let entry = neighbors.entry(ip, Some(*mac), true, now, |ip| config.leads_by(link, *ip)).ok_or(ENOBUFS)?;
        entry.move_to(*mac);
        entry.state = if permanent { State::Permanent } else { State::Reachable { until: now + REACHABLE_MS } };
        Ok(())
    });
    set.unwrap_or(Err(ENOBUFS))
}

/// Delete an entry (SIOCDARP); false when `ip` has no entry.
pub fn remove(link: Link, ip: &[u8; 4]) -> bool {
    known_on(link, |neighbors| neighbors.remove(ip)) == Some(true)
}

/// The entry for `ip` on `link`.
pub fn entry(link: Link, ip: &[u8; 4]) -> Option<Entry> {
    let now = now_ms();
    known_on(link, |neighbors| neighbors.get(ip).map(|neighbor| Entry::of(link, neighbor, now)))?
}

/// The entries of `link`, in no order.
pub fn entries(link: Link) -> Result<Vec<Entry>, i32> {
    let now = now_ms();
    let copy = |list: &mut Vec<Entry>, known: &mut OnThis| {
        let count = known.iter().count();
        if count <= list.capacity() {
            list.extend(known.iter().map(|neighbor| Entry::of(link, neighbor, now)));
        }
        count
    };
    neighbors::list(|list| known_on(link, |known| copy(list, known)).unwrap_or(0)).map_err(|_| ENOMEM)
}

/// The hardware address for a packet to `ip`, of a socket or not (`asked`). One that nobody
/// confirmed for a while is to be confirmed.
pub fn lookup(link: Link, ip: &[u8; 4], asked: bool) -> Option<[u8; 6]> {
    let (mac, due) = known_on(link, |neighbors| neighbors.lookup(ip, asked, now_ms()))??;
    if due.is_some() {
        nd_timer::note(due);
    }
    Some(mac)
}

/// Packets to `ip` seem to get lost: ask it whether it is still there.
pub fn doubt(link: Link, ip: &[u8; 4]) {
    let due = known_on(link, |neighbors| {
        neighbors.doubt(ip, now_ms());
        neighbors.next_due()
    });
    nd_timer::note(due.flatten());
}

/// Send `waiting` to `ip` on `link`, for this host (`own`) or another, once its hardware
/// address is known, which is asked for.
pub(super) fn send(link: Link, ip: &[u8; 4], waiting: Waiting, own: bool) -> Sent<Waiting> {
    let (config, now) = (super::config(), now_ms());
    let sent = on(link, |neighbors| match neighbors.send(ip, waiting, own, now, |ip| config.leads_by(link, *ip)) {
        sent @ Sent::Held(..) => (sent, neighbors.first_question(ip, now), neighbors.next_due()),
        sent => (sent, false, neighbors.next_due()),
    });
    // The closure took the packet, and without a place for the interface it is lost.
    let Some((sent, ask, due)) = sent else { return Sent::Held(None, Default::default()) };
    if ask {
        let _ = request(link, ip);
        super::notices::changed();
    }
    nd_timer::note(due);
    sent
}

/// The next of the packets that wait for `ip`.
pub(super) fn take_waiting(link: Link, ip: &[u8; 4]) -> Option<Waiting> {
    known_on(link, |neighbors| neighbors.take_pending(ip))?
}

/// Ask the neighbors that are due, and give up those that did not answer. Returns when there
/// is something to do next. In the thread of `nd_timer`.
pub fn run_due() -> Option<u64> {
    loop {
        let now = now_ms();
        let (found, next) = {
            let _guard = super::net_lock_guard();
            let mut cache = ARP_CACHE.lock();
            let found = cache.iter_mut().find_map(|on| Some((on.link?, on.neighbors.poll(now, ASK_MS)?)));
            (found, cache.iter().filter_map(|on| on.neighbors.next_due()).min())
        };
        let Some((link, (ip, step))) = found else { return next };
        match step {
            Step::Give(mac, waiting) => arp_pending::give(link, &mac, waiting),
            Step::AskAll => _ = request(link, &ip),
            Step::Ask(mac) => _ = ask(link, &ip, &mac),
            Step::Gone(waiting) => {
                super::notices::changed();
                waiting.into_iter().flatten().for_each(arp_pending::unreachable);
            }
        }
    }
}

/// Ask everybody on `link` for an IP address.
pub fn request(link: Link, target_ip: &[u8; 4]) -> Result<(), &'static str> {
    ask(link, target_ip, &BROADCAST_MAC)
}

/// Send an ARP request for `target_ip` to `to`.
fn ask(link: Link, target_ip: &[u8; 4], to: &[u8; 6]) -> Result<(), &'static str> {
    let source = super::config().asks_from(link, *target_ip);
    let our_mac = super::link_mac(link).ok_or("Network device not initialized")?;

    let arp_packet = ArpPacket::build(
        ARP_OP_REQUEST,
        &our_mac,
        &source,
        &[0, 0, 0, 0, 0, 0], // Unknown target MAC
        target_ip,
    );

    super::transmit_frame(link, &arp_frame(&our_mac, to, &arp_packet))?;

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
    known_on(link, Neighbors::forget_learned);
}

/// Drop the entries of `link`, permanent ones included, when it goes down.
pub fn flush(link: Link) {
    let _guard = super::net_lock_guard();
    for on in ARP_CACHE.lock().iter_mut().filter(|on| on.link == Some(link)) {
        *on = OnLink { link: None, neighbors: Neighbors::new() };
    }
}
