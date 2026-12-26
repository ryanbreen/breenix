//! IPv6 on this host: `::1` on `lo`, and one link-local address on `eth0`.
//!
//! A node of this kind has no router, so it sends to itself, to its link's
//! neighbors, and to multicast groups, and it takes packets from the wire only
//! from link-local addresses. It neither fragments nor reassembles: a message
//! over the interface's MTU is refused, and a fragment is dropped.
//!
//! `ipv6.rs`, `icmpv6.rs`, and `ndisc.rs` parse and decide; this file holds
//! their state and carries out what they ask. `ND` is held only inside
//! `with_nd`, which returns before a packet is sent.

use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use super::config_rows::{self, Inet6Row};
use super::icmpv6::{self, Quote};
use super::interface::{Link, LOOPBACK_MTU};
use super::ipv4::Handled;
use super::ipv6::{self, Addr, Ipv6Packet, Marks, Payload};
use super::ndisc::{self, Action, Ndisc, Own, Sent, Status};
use super::packet::{Fragments, Head};
use super::{counters, dhcp, ethernet, nd_timer, tcp, udp, BatchError, TxError};
use crate::socket::icmp6::Watchers;
use crate::sync::IrqSpinLock;

/// The hop limit of a packet whose sender did not choose one: RFC 1700's
/// recommended default, which RFC 4861 section 6.3.2 has a host use.
pub const HOP_LIMIT: u8 = 64;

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

/// `eth0`'s link-local address, while the interface can carry IPv6.
pub fn own() -> Option<Own> {
    if !on() {
        return None;
    }
    with_nd(|nd| nd.own())
}

/// `own`, once it may be used.
pub fn own_valid() -> Option<Addr> {
    own().filter(|own| own.status == Status::Valid).map(|own| own.addr)
}

/// Whether `addr` is `eth0`'s, tentative or not.
pub fn has(addr: &Addr) -> bool {
    own().is_some_and(|own| own.addr == *addr)
}

/// Whether `addr` is `eth0`'s and may be used.
pub fn is_own(addr: &Addr) -> bool {
    own_valid() == Some(*addr)
}

/// Whether a packet to the unicast address `dst`, another host's, has a way
/// out; with `on_link`, one without a router.
pub fn reaches(dst: &Addr, _on_link: bool) -> bool {
    ipv6::is_link_local(dst)
}

/// The address to send from to `dst`, while there is one to use.
pub fn source_to(_dst: &Addr) -> Option<Addr> {
    own_valid()
}

/// The most a packet to `dst` may have.
pub fn path_mtu(dst: &Addr) -> u32 {
    if *dst == ipv6::LOOPBACK || is_own(dst) {
        LOOPBACK_MTU
    } else {
        super::config().mtu.into()
    }
}

/// Whether `eth0` has IPv6 groups to receive.
pub fn on() -> bool {
    ON.load(Ordering::Acquire)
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
        let random = [crate::random::next_u64(), crate::random::next_u64()];
        let now = now_ms();
        let changed = with_nd(|nd| {
            if nd.mac() == mac {
                return false;
            }
            match mac {
                Some(mac) => nd.start(mac, now, random),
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
            if packet.len() <= usize::from(super::config().mtu) {
                let _ = transmit(&to, &packet);
            }
        }
        Action::Unreachable(packets) => {
            let Some(own) = own_valid() else { return };
            for packet in packets.iter().flatten() {
                // Without memory for it the error is lost, as it can be on a
                // wire.
                let _ = report_unreachable(&own, packet);
            }
        }
    }
}

/// Tell this host, at `own`, that `packet`'s neighbor did not answer. The
/// report does not go by `lo`, which may be down.
fn report_unreachable(own: &Addr, packet: &[u8]) -> Result<(), TxError> {
    let kind = (icmpv6::DESTINATION_UNREACHABLE, icmpv6::ADDRESS_UNREACHABLE);
    let error = icmpv6::error(own, own, kind, 0, packet)?;
    let report = ipv6::build(own, own, ipv6::ICMPV6, HOP_LIMIT, &error)?;
    super::enqueue_local_packet(report, Link::Ethernet)
}

fn transmit(to: &[u8; 6], packet: &[u8]) -> Result<(), TxError> {
    super::send_ethernet(to, ethernet::ETHERTYPE_IPV6, packet).map_err(|_| TxError::NoBufs)
}

/// The two Ethernet groups `eth0` receives for IPv6: the all-nodes group (RFC
/// 4291 section 2.7.1) and the solicited-node group of its address.
pub fn groups() -> Option<[[u8; 6]; 2]> {
    let own = own()?;
    let solicited = ipv6::solicited_node(&own.addr);
    Some([ipv6::group_mac(&ipv6::ALL_NODES), ipv6::group_mac(&solicited)])
}

/// Whether `eth0` receives frames to `mac` for IPv6.
pub fn listens(mac: &[u8; 6]) -> bool {
    groups().is_some_and(|groups| groups.contains(mac))
}

/// Whether this host, at `own`, is in the group `addr`.
fn member(addr: &Addr, own: &Addr) -> bool {
    [ipv6::ALL_NODES, ipv6::INTERFACE_ALL_NODES, ipv6::solicited_node(own)].contains(addr)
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
    let own = own_valid();
    let link = if *dst == ipv6::LOOPBACK { Link::Loopback } else { Link::Ethernet };
    let to_self = link == Link::Loopback || own == Some(*dst);
    let config = super::config();
    let mtu = if to_self { LOOPBACK_MTU as usize } else { usize::from(config.mtu) };
    if ipv6::HEADER_SIZE + message.len() > mtu {
        return Err(TxError::MsgSize);
    }
    let packet = || ipv6::build(src, dst, next, marks, message);
    if to_self {
        // Its own address is reached over `lo` too, whichever link names it.
        if !config.loopback_up {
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
    let own = own.ok_or(TxError::NoRoute)?;
    if ipv6::is_multicast(dst) {
        let packet = packet()?;
        // The interface-local scope stays on the host (RFC 4291 section 2.7),
        // and so does a packet with no hop to spend.
        let stays = ipv6::group_scope(dst) <= 1 || marks.hop_limit == 0;
        if !stays {
            transmit(&ipv6::group_mac(dst), &packet)?;
        }
        if sender == (Sender::Socket { loop_back: true }) && member(dst, &own) {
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
        && own().is_some_and(|own| admits(mac, ip, None, &own))
}

/// Receive `data`, the payload of a frame `eth0` took that was sent to `mac`.
/// A packet whose delivery would have to be offered again is lost, as IPv4's
/// is.
pub fn receive(mac: &[u8; 6], data: &[u8]) {
    let Some(own) = own() else { return };
    let Some(ip) = Ipv6Packet::parse(data, Link::Ethernet) else { return };
    let kind = match ip.payload() {
        Payload::Upper { next: ipv6::ICMPV6, message, .. } => message.first().copied(),
        _ => None,
    };
    if admits(mac, &ip, kind, &own) {
        let _ = handle(&ip);
    }
}

/// Whether this host, at `own`, takes `ip` from a frame to `mac`. `kind` is the
/// type of the ICMPv6 message it carries.
fn admits(mac: &[u8; 6], ip: &Ipv6Packet, kind: Option<u8>, own: &Own) -> bool {
    let group = ipv6::is_multicast(&ip.dst);
    // Drop what is not from this link and for this host. The interface-local
    // scope has no wire (RFC 4291 section 2.7), and a packet to one host
    // inside a frame to many could make each of them answer it (RFC 4443
    // section 2.4(e)).
    if !(ip.src == ipv6::UNSPECIFIED || ipv6::is_link_local(&ip.src))
        || !(ip.dst == own.addr || member(&ip.dst, &own.addr))
        || group && ipv6::group_scope(&ip.dst) <= 1
        || !group && mac[0] & 1 != 0
    {
        return false;
    }
    // Another node with this host's address is told of by its advertisement;
    // whatever else comes from that address is forged.
    if ip.src == own.addr && kind != Some(ndisc::NEIGHBOR_ADVERTISEMENT) {
        return false;
    }
    // Until the address is this host's, only neighbor discovery reaches it
    // (RFC 4862 section 5.4).
    let discovery = matches!(kind, Some(ndisc::NEIGHBOR_SOLICITATION | ndisc::NEIGHBOR_ADVERTISEMENT));
    group || own.status == Status::Valid || discovery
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
        ndisc::NEIGHBOR_SOLICITATION | ndisc::NEIGHBOR_ADVERTISEMENT => {
            if ip.link == Link::Ethernet && !fragment {
                let now = now_ms();
                let answer = with_nd(|nd| {
                    if message[0] == ndisc::NEIGHBOR_SOLICITATION {
                        return nd.solicited(ip, message);
                    }
                    nd.advertised(ip, message, now);
                    None
                });
                if let Some(answer) = answer {
                    carry_out(answer);
                }
                pump();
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

/// The address an answer to `ip` is sent from: the one it was sent to, or
/// this host's own for a group. Not found when `ip` has no sender to answer.
fn answers_from(ip: &Ipv6Packet) -> Option<Addr> {
    if ip.src == ipv6::UNSPECIFIED {
        return None;
    }
    if ip.dst == ipv6::LOOPBACK {
        return Some(ip.dst);
    }
    own_valid()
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
    let _ = output(&src, &ip.src, ipv6::ICMPV6, HOP_LIMIT.into(), &reply, Sender::Host);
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
        let _ = output(&src, &ip.src, ipv6::ICMPV6, HOP_LIMIT.into(), &error, Sender::Host);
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
    if let Some(own) = own() {
        config_rows::if_inet6_row(&mut out, &Inet6Row {
            addr: own.addr,
            index: Link::Ethernet.index(),
            prefix: 64,
            scope: config_rows::SCOPE_LINK,
            flags: config_rows::IFA_F_PERMANENT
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
