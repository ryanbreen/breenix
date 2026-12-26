//! IPv6 on this host: `::1` on `lo`, and on `eth0` a link-local address and
//! one for each prefix that a router lets hosts make addresses under.
//!
//! It neither fragments nor reassembles: a message over the interface's MTU is
//! refused, and a fragment is dropped.
//!
//! `ipv6.rs`, `icmpv6.rs`, `own6.rs`, `router6.rs`, and `ndisc.rs` parse and
//! decide; this file holds their state and carries out what they ask. `ND` is
//! held only inside `with_nd`, which returns before a packet is sent.

use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use super::config_rows::{self, Inet6Row};
use super::icmpv6::{self, Quote};
use super::interface::{Link, LOOPBACK_MTU};
use super::ipv4::Handled;
use super::ipv6::{self, Addr, Ipv6Packet, Marks, Payload};
use super::ndisc::{self, Action, Ndisc, Own, Sent, Status};
use super::own6::{self, ADDRESSES};
use super::packet::{Fragments, Head};
use super::router6;
use super::{counters, dhcp, ethernet, nd_timer, tcp, udp, BatchError, TxError};
use crate::socket::icmp6::Watchers;
use crate::sync::IrqSpinLock;

/// The hop limit of a packet whose sender did not choose one, while no router
/// gave another: RFC 1700's recommended default, which RFC 4861 section 6.3.2
/// has a host use.
const HOP_LIMIT: u8 = 64;

/// The least time between two error messages to other hosts (RFC 4443 section
/// 2.4(f) requires a limit and leaves its form open).
const ERROR_INTERVAL_MS: u64 = 100;

static ND: IrqSpinLock<Ndisc> = IrqSpinLock::new(Ndisc::new());
/// Whether `eth0` has an IPv6 address, tentative or not: what receive asks of
/// each multicast frame before it takes `ND`.
static ON: AtomicBool = AtomicBool::new(false);
static LAST_ERROR_MS: AtomicU64 = AtomicU64::new(0);

fn with_nd<R>(f: impl FnOnce(&mut Ndisc) -> R) -> R {
    f(&mut ND.lock())
}

fn now_ms() -> u64 {
    super::monotonic_ns() / 1_000_000
}

/// `eth0`'s addresses, the link-local one first.
pub fn own() -> [Option<Own>; ADDRESSES] {
    let mut list = [None; ADDRESSES];
    with_nd(|nd| list.iter_mut().zip(nd.own().iter()).for_each(|(slot, own)| *slot = Some(*own)));
    list
}

/// Whether `addr` is `eth0`'s, tentative or not.
pub fn has(addr: &Addr) -> bool {
    on() && with_nd(|nd| nd.own().find(addr).is_some())
}

/// Whether `addr` is `eth0`'s and may be used.
pub fn is_own(addr: &Addr) -> bool {
    on() && with_nd(|nd| nd.own().usable(addr))
}

/// Whether a packet to the unicast address `dst`, another host's, has a way
/// out; with `on_link`, one without a router.
pub fn reaches(dst: &Addr, on_link: bool) -> bool {
    let now = now_ms();
    with_nd(|nd| nd.reaches(dst, on_link, now))
}

/// The address to send from to `dst`, while there is one to use.
pub fn source_to(dst: &Addr) -> Option<Addr> {
    let now = now_ms();
    with_nd(|nd| nd.own().source_to(dst, now))
}

/// `eth0`'s MTU for IPv6: a router can lower it (RFC 4861 section 6.3.4).
pub fn link_mtu() -> u16 {
    let own = super::config().mtu;
    let told = with_nd(|nd| nd.routes().mtu);
    told.and_then(|mtu| u16::try_from(mtu).ok()).map_or(own, |mtu| mtu.min(own))
}

/// The most a packet to `dst` may have.
pub fn path_mtu(dst: &Addr) -> u32 {
    if *dst == ipv6::LOOPBACK || is_own(dst) {
        LOOPBACK_MTU
    } else {
        link_mtu().into()
    }
}

/// The hop limit of a packet whose sender did not choose one.
pub fn hop_limit() -> u8 {
    with_nd(|nd| nd.routes().hop_limit).unwrap_or(HOP_LIMIT)
}

/// The DNS servers routers told of (RFC 8106).
pub fn servers() -> [Option<Addr>; router6::SERVERS] {
    let mut list = [None; router6::SERVERS];
    let now = now_ms();
    with_nd(|nd| list.iter_mut().zip(nd.routes().servers(now)).for_each(|(slot, addr)| *slot = Some(*addr)));
    list
}

/// Make the addresses of prefixes with `key` (RFC 7217) from now on.
pub fn set_key(key: [u8; 16]) {
    let now = now_ms();
    with_nd(|nd| nd.set_key(key, now));
    pump();
}

/// The key `set_key` got.
pub fn key() -> Option<[u8; 16]> {
    with_nd(|nd| nd.key())
}

/// Whether `eth0` has IPv6 groups to receive.
pub fn on() -> bool {
    ON.load(Ordering::Acquire)
}

fn random() -> [u64; 2] {
    [crate::random::next_u64(), crate::random::next_u64()]
}

/// Bring IPv6 up or down on `eth0` to match the interface: it needs
/// `kndiscd` for its timers, a hardware address, to be up with a carrier, and
/// the MTU RFC 8200 asks for.
/// Run after each change of those. It reads them again until they hold still,
/// so concurrent changes end at the interface's state.
pub fn refresh() {
    let wanted = || {
        let config = super::config();
        let able = nd_timer::running()
            && config.up
            && dhcp::carrier()
            && usize::from(config.mtu) >= ipv6::MIN_MTU;
        super::own_mac().filter(|_| able)
    };
    let mut mac = wanted();
    loop {
        let (random, boot_key) = (random(), random());
        let mut key = [0; 16];
        key[..8].copy_from_slice(&boot_key[0].to_ne_bytes());
        key[8..].copy_from_slice(&boot_key[1].to_ne_bytes());
        let now = now_ms();
        let changed = with_nd(|nd| {
            if nd.mac() == mac {
                return false;
            }
            match mac {
                Some(mac) => nd.start(mac, now, random, key),
                None => nd.stop(),
            }
            ON.store(mac.is_some(), Ordering::Release);
            true
        });
        if changed {
            super::apply_multicast_filter();
        }
        let again = wanted();
        if again == mac {
            break;
        }
        mac = again;
    }
    pump();
}

/// Do what neighbor discovery has due, and have the thread do the rest.
pub fn pump() {
    nd_timer::note(run_due());
}

/// Do what neighbor discovery has due. Returns when it next has something.
pub fn run_due() -> Option<u64> {
    loop {
        let now = now_ms();
        let (action, next) = with_nd(|nd| (nd.poll(now), nd.next_due()));
        match action {
            Some(action) => carry_out(action),
            None => return next,
        }
    }
}

fn carry_out(action: Action) {
    match action {
        Action::Discover { to, message, probe } => {
            // A lost solicitation is sent again when its timer fires.
            let sent = transmit(&to, message.bytes()).is_ok();
            if let Some(nonce) = probe {
                let now = now_ms();
                with_nd(|nd| nd.probe_done(nonce, sent, now));
            }
        }
        // The send was accepted when the packet was queued. The MTU may have
        // been lowered since.
        Action::Forward { to, packet } => {
            if packet.len() <= usize::from(link_mtu()) {
                let _ = transmit(&to, &packet);
            }
        }
        Action::Unreachable(packets) => {
            for packet in packets.iter().flatten() {
                // Without memory for it the error is lost, as it can be on a
                // wire.
                let _ = report_unreachable(packet);
            }
        }
    }
}

/// Tell this host that the neighbor `packet` was to go to did not answer, at
/// the address the packet is from. The report does not go by `lo`, which may
/// be down.
fn report_unreachable(packet: &[u8]) -> Result<(), TxError> {
    let Some(Ipv6Packet { src: own, .. }) = Ipv6Packet::parse(packet, Link::Ethernet) else {
        return Ok(());
    };
    let kind = (icmpv6::DESTINATION_UNREACHABLE, icmpv6::ADDRESS_UNREACHABLE);
    let error = icmpv6::error(&own, &own, kind, 0, packet)?;
    let report = ipv6::build(&own, &own, ipv6::ICMPV6, HOP_LIMIT, &error)?;
    super::enqueue_local_packet(report, Link::Ethernet)
}

fn transmit(to: &[u8; 6], packet: &[u8]) -> Result<(), TxError> {
    super::send_ethernet(to, ethernet::ETHERTYPE_IPV6, packet).map_err(|_| TxError::NoBufs)
}

/// The Ethernet groups `eth0` receives for IPv6: the all-nodes group (RFC 4291
/// section 2.7.1) and the solicited-node group of each of its addresses.
pub fn groups() -> impl Iterator<Item = [u8; 6]> {
    let own = own();
    let all = own[0].map(|_| ipv6::group_mac(&ipv6::ALL_NODES));
    let of = move |at: usize| own[at].map(|own| ipv6::group_mac(&ipv6::solicited_node(&own.addr)));
    // Two addresses can end alike, and share theirs.
    let each = (0..ADDRESSES).filter(move |&at| (0..at).all(|before| of(before) != of(at)));
    all.into_iter().chain(each.filter_map(of))
}

/// Whether `eth0` receives frames to `mac` for IPv6.
pub fn listens(mac: &[u8; 6]) -> bool {
    on() && mac[..2] == [0x33; 2] && groups().any(|group| group == *mac)
}

/// Whether this host is in the group `addr`.
fn member(nd: &Ndisc, addr: &Addr) -> bool {
    *addr == ipv6::ALL_NODES
        || *addr == ipv6::INTERFACE_ALL_NODES
        || nd.own().iter().any(|own| ipv6::solicited_node(&own.addr) == *addr)
}

/// Who a packet is from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sender {
    /// This host, which answers another.
    Host,
    /// A socket. With `loop_back`, a group this host is in gets a copy here too
    /// (IPV6_MULTICAST_LOOP).
    Socket { loop_back: bool },
}

/// Send `message`, of the protocol `next` and with its checksum, from `src` to
/// `dst`. An address of this host's own is delivered here; anything else goes
/// to `eth0`'s link. A packet waiting for its neighbor's hardware address
/// counts as sent. The caller drains the loopback queue once its locks are
/// free.
pub fn output(
    src: &Addr,
    dst: &Addr,
    next: u8,
    marks: Marks,
    message: &[u8],
    sender: Sender,
) -> Result<(), TxError> {
    let link = if *dst == ipv6::LOOPBACK { Link::Loopback } else { Link::Ethernet };
    let to_self = link == Link::Loopback || is_own(dst);
    let mtu = if to_self { LOOPBACK_MTU as usize } else { usize::from(link_mtu()) };
    if ipv6::HEADER_SIZE + message.len() > mtu {
        return Err(TxError::MsgSize);
    }
    let packet = || ipv6::build(src, dst, next, marks, message);
    if to_self {
        // Its own address is reached over `lo` too, whichever link names it.
        if !super::config().loopback_up {
            return Err(TxError::NoRoute);
        }
        let packet = packet()?;
        let bytes = ethernet::ETHERNET_HEADER_SIZE + packet.len();
        let queued = super::enqueue_local_packet(packet, link);
        counters::LOOPBACK.sent(bytes, queued.is_ok());
        if queued.is_ok() {
            counters::LOOPBACK.received(bytes, &[0; 6]);
        }
        return queued;
    }
    if ipv6::is_multicast(dst) {
        let (usable, member) = with_nd(|nd| (nd.own().usable(src), member(nd, dst)));
        if !usable {
            return Err(TxError::NoRoute);
        }
        let packet = packet()?;
        // The interface-local scope stays on the host (RFC 4291 section 2.7),
        // and so does a packet with no hop to spend.
        let stays = ipv6::group_scope(dst) <= 1 || marks.hop_limit == 0;
        if !stays {
            transmit(&ipv6::group_mac(dst), &packet)?;
        }
        if sender == (Sender::Socket { loop_back: true }) && member {
            let copied = super::enqueue_local_packet(packet, link);
            if stays {
                return copied;
            }
        }
        return Ok(());
    }
    let (packet, now) = (packet()?, now_ms());
    let asked = sender != Sender::Host;
    let (sent, due) = with_nd(|nd| (nd.send(src, dst, packet, asked, now), nd.next_due()));
    match sent {
        Sent::Now(mac, packet) => {
            // The neighbor may have to confirm its address later.
            nd_timer::note(due);
            transmit(&mac, &packet)
        }
        Sent::Held => {
            pump();
            Ok(())
        }
        Sent::Refused => Err(TxError::NoRoute),
    }
}

/// Send a TCP segment, `head` and `fragments`, to a neighbor whose hardware
/// address is known, when `eth0`'s device gathers a frame from its parts.
pub fn send_tcp_fragments(
    src: &Addr,
    dst: &Addr,
    marks: Marks,
    mut head: Head,
    fragments: &Fragments,
) -> Result<(), BatchError> {
    let len = head.bytes().len() + fragments.len();
    if !super::gathers()
        || *dst == ipv6::LOOPBACK
        || is_own(dst)
        || ipv6::HEADER_SIZE + len > path_mtu(dst) as usize
    {
        return Err(BatchError::Unavailable);
    }
    let len = u16::try_from(len).map_err(|_| BatchError::Unavailable)?;
    let now = now_ms();
    let (mac, due) = with_nd(|nd| (nd.known(src, dst, now), nd.next_due()));
    let mac = mac.ok_or(BatchError::Unavailable)?;
    nd_timer::note(due);
    let header = head.prepend(ipv6::HEADER_SIZE).first_chunk_mut();
    let header = header.ok_or(BatchError::Unavailable)?;
    ipv6::write_header(header, src, dst, ipv6::TCP, marks, len);
    super::send_gathered(&mac, ethernet::ETHERTYPE_IPV6, head, fragments, None)
}

/// Whether `ip`, in a frame to `mac`, is a TCP segment for this host right
/// behind the header, which TCP may take from the frame's buffers itself.
/// `receive` takes the others.
#[cfg(target_arch = "aarch64")]
pub fn takes_tcp(mac: &[u8; 6], ip: &Ipv6Packet, available: usize) -> bool {
    ip.first() == ipv6::TCP
        && !ipv6::is_multicast(&ip.dst)
        && ipv6::HEADER_SIZE + ip.payload_len() <= available
        && admits(mac, ip, None)
}

/// Receive `data`, the payload of a frame `eth0` took that was sent to `mac`.
/// A packet whose delivery would have to be offered again is lost, as IPv4's
/// is.
pub fn receive(mac: &[u8; 6], data: &[u8]) {
    if !on() {
        return;
    }
    let Some(ip) = Ipv6Packet::parse(data, Link::Ethernet) else { return };
    let kind = match ip.payload() {
        Payload::Upper { next: ipv6::ICMPV6, message, .. } => message.first().copied(),
        _ => None,
    };
    if admits(mac, &ip, kind) {
        let _ = handle(&ip);
    }
}

/// Whether this host takes `ip` from a frame to `mac`. `kind` is the type of
/// the ICMPv6 message it carries.
fn admits(mac: &[u8; 6], ip: &Ipv6Packet, kind: Option<u8>) -> bool {
    let group = ipv6::is_multicast(&ip.dst);
    // Drop what no wire has. The interface-local scope stays on its host (RFC
    // 4291 section 2.7), and so does `::1`; no packet is from a group; an
    // IPv4-mapped address would pass for IPv4's; and a packet to one host
    // inside a frame to many could make each of them answer it (RFC 4443
    // section 2.4(e)).
    if ipv6::is_multicast(&ip.src)
        || ip.src == ipv6::LOOPBACK
        || ipv6::is_v4_mapped(&ip.src)
        || group && ipv6::group_scope(&ip.dst) <= 1
        || !group && mac[0] & 1 != 0
    {
        return false;
    }
    let (from_own, at, member) = with_nd(|nd| {
        let own = nd.own();
        (own.find(&ip.src).is_some(), own.find(&ip.dst).map(|own| own.status), group && member(nd, &ip.dst))
    });
    // Another node with this host's address is told of by its advertisement;
    // whatever else comes from that address is forged.
    if from_own && kind != Some(ndisc::NEIGHBOR_ADVERTISEMENT) {
        return false;
    }
    // Until an address is this host's, only neighbor discovery reaches it
    // (RFC 4862 section 5.4).
    let discovery = matches!(kind, Some(ndisc::NEIGHBOR_SOLICITATION | ndisc::NEIGHBOR_ADVERTISEMENT));
    member || at.is_some_and(|status| status == Status::Valid || discovery)
}

/// Receive a packet from the loopback queue. `Retry` is `ipv4`'s.
pub fn handle_local(data: &[u8], link: Link) -> Handled {
    Ipv6Packet::parse(data, link).map_or(Handled::Done, |ip| handle(&ip))
}

fn handle(ip: &Ipv6Packet) -> Handled {
    match ip.payload() {
        Payload::Upper { next: ipv6::UDP, message, .. } => return udp::handle_udp6(ip, message),
        // TCP does not answer what a group got (RFC 9293 section 3.9.2.3).
        Payload::Upper { next: ipv6::TCP, .. } if ipv6::is_multicast(&ip.dst) => {}
        Payload::Upper { next: ipv6::TCP, message, .. } => tcp::handle_tcp(ip, message),
        Payload::Upper { message, fragment, .. } => return handle_icmp(ip, message, fragment),
        Payload::Discard => {}
        Payload::Problem { code, pointer, multicast } => {
            let kind = (icmpv6::PARAMETER_PROBLEM, code);
            if multicast {
                answer_error(ip, kind, pointer);
            } else {
                complain(ip, kind, pointer);
            }
        }
    }
    Handled::Done
}

fn handle_icmp(ip: &Ipv6Packet, message: &[u8], fragment: bool) -> Handled {
    if !icmpv6::intact(ip, message) {
        return Handled::Done;
    }
    match message[0] {
        // Neighbor discovery is the wire's, and not in fragments (RFC 6980).
        kind @ (router6::ROUTER_SOLICITATION
        | router6::ROUTER_ADVERTISEMENT
        | ndisc::NEIGHBOR_SOLICITATION
        | ndisc::NEIGHBOR_ADVERTISEMENT
        | icmpv6::REDIRECT) => {
            if ip.link == Link::Ethernet && !fragment {
                discover(ip, kind, message);
            }
        }
        icmpv6::ECHO_REQUEST => answer_echo(ip, message),
        icmpv6::ECHO_REPLY => {
            let Some(watchers) = Watchers::of(icmpv6::echo_ident(message)) else {
                return Handled::Retry;
            };
            watchers.deliver(ip, message);
        }
        _ => {
            // An error goes to the source of the packet it quotes, which was
            // one of this host's addresses if a socket here sent it.
            let ours = |quote: &Quote| quote.src == ip.dst && !ipv6::is_multicast(&ip.dst);
            if let Some(quote) = Quote::of(message).filter(ours) {
                if let Some((local_port, remote_port, seq)) = quote.tcp() {
                    if quote.cause.kind == icmpv6::DESTINATION_UNREACHABLE {
                        let (local_ip, remote_ip) = (quote.src.into(), quote.dst.into());
                        let id = tcp::ConnectionId { local_ip, local_port, remote_ip, remote_port };
                        tcp::handle_unreachable(&id, seq, quote.cause.errno);
                    }
                    return Handled::Done;
                }
                let Some(ident) = quote.echo_ident() else {
                    return udp::udp_icmp6_error(ip, &quote);
                };
                let Some(watchers) = Watchers::of(ident) else {
                    return Handled::Retry;
                };
                watchers.report(ip, &quote);
            }
        }
    }
    Handled::Done
}

/// Handle `message`, of neighbor discovery's `kind`. A host does nothing with
/// a router's solicitation.
fn discover(ip: &Ipv6Packet, kind: u8, message: &[u8]) {
    let (now, random, mtu) = (now_ms(), random(), link_mtu());
    let answer = with_nd(|nd| {
        match kind {
            ndisc::NEIGHBOR_SOLICITATION => return nd.solicited(ip, message, now),
            ndisc::NEIGHBOR_ADVERTISEMENT => nd.advertised(ip, message, now),
            router6::ROUTER_ADVERTISEMENT => nd.router_advertised(ip, message, now, random),
            icmpv6::REDIRECT => nd.redirected(ip, message, now),
            _ => {}
        }
        None
    });
    if let Some(answer) = answer {
        carry_out(answer);
    }
    if link_mtu() < mtu {
        tcp::limit_mss(super::config().mtu);
    }
    pump();
}

/// The address an answer to `ip` is sent from: the one it was sent to, or for
/// a group the one RFC 6724 chooses (RFC 4443 section 2.2). Not found when `ip`
/// has no sender to answer.
fn answers_from(ip: &Ipv6Packet) -> Option<Addr> {
    if ip.src == ipv6::UNSPECIFIED {
        None
    } else if ipv6::is_multicast(&ip.dst) {
        source_to(&ip.src)
    } else {
        Some(ip.dst)
    }
}

/// RFC 4443 section 4.2. A reply this host cannot send is lost.
fn answer_echo(ip: &Ipv6Packet, message: &[u8]) {
    let Some(src) = answers_from(ip) else { return };
    let mut reply = Vec::new();
    if reply.try_reserve_exact(message.len()).is_err() {
        return;
    }
    reply.extend_from_slice(message);
    reply[0] = icmpv6::ECHO_REPLY;
    icmpv6::seal(&src, &ip.src, &mut reply);
    let _ = output(&src, &ip.src, ipv6::ICMPV6, hop_limit().into(), &reply, Sender::Host);
}

/// Tell `ip`'s sender that this host could not process it, unless it went to a
/// group (RFC 4443 section 2.4(e)).
pub fn complain(ip: &Ipv6Packet, kind: (u8, u8), word: u32) {
    if !ipv6::is_multicast(&ip.dst) {
        answer_error(ip, kind, word);
    }
}

/// Answer `ip` with the ICMPv6 error of type and code `kind`, at most one per
/// `ERROR_INTERVAL_MS` over the wire.
fn answer_error(ip: &Ipv6Packet, kind: (u8, u8), word: u32) {
    if !ip.draws_errors() {
        return;
    }
    let Some(src) = answers_from(ip) else { return };
    if ip.link != Link::Loopback {
        let (last, now) = (LAST_ERROR_MS.load(Ordering::Relaxed), now_ms());
        let due = now >= last.saturating_add(ERROR_INTERVAL_MS);
        if !due || LAST_ERROR_MS.compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed).is_err() {
            return;
        }
    }
    if let Ok(error) = icmpv6::error(&src, &ip.src, kind, word, ip.bytes) {
        let _ = output(&src, &ip.src, ipv6::ICMPV6, hop_limit().into(), &error, Sender::Host);
    }
}

/// /proc/net/if_inet6 (proc_pid_net(5)), for interfaces with these names.
pub fn if_inet6(loopback: &str, ethernet: &str, loopback_up: bool) -> Result<String, i32> {
    let mut out = String::new();
    if loopback_up {
        config_rows::if_inet6_row(&mut out, &Inet6Row {
            addr: ipv6::LOOPBACK,
            index: Link::Loopback.index(),
            prefix: 128,
            scope: config_rows::SCOPE_HOST,
            flags: config_rows::IFA_F_PERMANENT,
            device: loopback,
        })?;
    }
    let now = now_ms();
    for own in own().iter().flatten() {
        let lasting = own.valid_until == own6::FOREVER;
        config_rows::if_inet6_row(&mut out, &Inet6Row {
            addr: own.addr,
            index: Link::Ethernet.index(),
            prefix: own6::PREFIX,
            scope: match own.addr {
                addr if ipv6::is_link_local(&addr) => config_rows::SCOPE_LINK,
                addr if own6::is_site_local(&addr) => config_rows::SCOPE_SITE,
                _ => config_rows::SCOPE_GLOBAL,
            },
            flags: u8::from(lasting) * config_rows::IFA_F_PERMANENT
                | u8::from(own.deprecated(now)) * config_rows::IFA_F_DEPRECATED
                | match own.status {
                    Status::Valid => 0,
                    Status::Tentative => config_rows::IFA_F_TENTATIVE,
                    Status::Duplicate => config_rows::IFA_F_TENTATIVE | config_rows::IFA_F_DADFAILED,
                },
            device: ethernet,
        })?;
    }
    Ok(out)
}
