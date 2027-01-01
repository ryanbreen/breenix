//! IPv6 on this host: `::1` on `lo`, and on each port of a network card a link-local
//! address, one for each prefix that a router lets hosts make addresses under, and
//! those that a server leases or that are set by hand. A tunnel device has a
//! link-local one and those set by hand.
//!
//! `ipv6.rs`, `icmpv6.rs`, `own6.rs`, `router6.rs`, `dhcp6.rs`, `mld.rs`,
//! `fragment6.rs`, and `ndisc.rs` parse and decide; this file holds their state and carries out what
//! they ask. The neighbor discovery of an interface is held only inside
//! `with_link`, which returns before a packet is sent.

use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU16, AtomicU64, AtomicUsize, Ordering};

use super::config_rows::{self, Inet6Row};
use super::counters::{self, Mib};
use super::arp;
use super::arp_pending::Forwarded;
use super::firewall::{self, Goes, Journey, Pass, Seen, Stopped};
use super::fragment6::{self, Fragment, Packets};
use super::icmp::TcpMtuQuote;
use super::icmpv6::{self, Quote};
use super::interface::{self, Link, Wish, MAX_PORTS, MAX_TUNNELS};
use super::ipv4::Handled;
use super::ipv6::{self, Addr, Ipv6Packet, Marks, Payload};
use super::ndisc::{self, Action, Ndisc, Own, Sent, Status, Temporary, Trust};
use super::neighbors::Lack;
use super::own6::{self, ADDRESSES};
use super::packet::{Fragments, Head};
use super::router6::{self, Hop, Route};
use super::domain::Domain;
use super::{
    bond, dhcp, dhcp6, ethernet, forward, igmp, mld, nd_timer, notices, parts, pmtu, ports, tcp, udp, BatchError,
    TxError,
};
use crate::socket::icmp6::Watchers;
use crate::socket::paths6;
use crate::sync::IrqSpinLock;
use crate::syscall::errno::{ENODEV, ENOENT, ENOMEM};

/// The hop limit of a packet whose sender did not choose one, while no router
/// gave another: RFC 1700's recommended default, which RFC 4861 section 6.3.2
/// has a host use.
const HOP_LIMIT: u8 = 64;

/// The least time between two error messages to other hosts (RFC 4443 section
/// 2.4(f) requires a limit and leaves its form open).
const ERROR_INTERVAL_MS: u64 = 100;

static LAST_ERROR_MS: AtomicU64 = AtomicU64::new(0);

/// What a port of a network card has of its own.
struct Port {
    /// Whether it has an IPv6 address, tentative or not: what receive asks of each
    /// multicast frame before it takes `nd`.
    on: AtomicBool,
    nd: IrqSpinLock<Ndisc>,
}

static PORTS: [Port; MAX_PORTS] =
    [const { Port { on: AtomicBool::new(false), nd: IrqSpinLock::new(Ndisc::new()) } }; MAX_PORTS];

/// Have the neighbor discovery of every port take a setting that is the host's.
fn with_ports(mut f: impl FnMut(&mut Ndisc)) {
    PORTS.iter().for_each(|port| f(&mut port.nd.lock()));
}

/// Such a setting, as the first port has it.
fn setting<R>(f: impl FnOnce(&mut Ndisc) -> R) -> R {
    f(&mut PORTS[0].nd.lock())
}

/// What a tunnel device has of its own.
struct Tunnel {
    /// The device's index, or 0 while this is nobody's.
    index: AtomicU16,
    /// Whether it has IPv6 now.
    on: AtomicBool,
    nd: IrqSpinLock<Ndisc>,
}

static TUNNELS: [Tunnel; MAX_TUNNELS] = [const {
    Tunnel { index: AtomicU16::new(0), on: AtomicBool::new(false), nd: IrqSpinLock::new(Ndisc::new()) }
}; MAX_TUNNELS];
/// How many interfaces beside the first port have IPv6: without any, nothing asks
/// which one a packet goes by.
static OTHERS_ON: AtomicUsize = AtomicUsize::new(0);

/// The addresses that `lo` has beside `::1`, each this host's on all of its links.
static INNER: IrqSpinLock<own6::Addresses> = IrqSpinLock::new(own6::Addresses::new());
/// Whether there are some: without any, nothing takes that lock.
static HAS_INNER: AtomicBool = AtomicBool::new(false);

/// Do `f` with them, which may change them.
fn with_inner<R>(f: impl FnOnce(&mut own6::Addresses) -> R) -> R {
    let mut own = INNER.lock();
    let result = f(&mut own);
    HAS_INNER.store(own.iter().next().is_some(), Ordering::Release);
    result
}

/// Whether `addr` is one of them.
fn inner(addr: &Addr) -> bool {
    HAS_INNER.load(Ordering::Acquire) && INNER.lock().usable(addr)
}

/// The only interface that has IPv6, when that is known without a look at each.
fn only() -> Option<Link> {
    (OTHERS_ON.load(Ordering::Acquire) == 0).then_some(Link::FIRST)
}

fn count_others() {
    let ports = PORTS[1..].iter().filter(|port| port.on.load(Ordering::Acquire)).count();
    let tunnels = TUNNELS.iter().filter(|tunnel| tunnel.on.load(Ordering::Acquire)).count();
    OTHERS_ON.store(ports + tunnels, Ordering::Release);
}

/// Do `f` with the neighbor discovery of `link`. None for `lo`, and for one that is
/// gone.
fn with_link<R>(link: Link, f: impl FnOnce(&mut Ndisc) -> R) -> Option<R> {
    match link {
        Link::Loopback => None,
        Link::Ethernet(port) => PORTS.get(usize::from(port)).map(|port| f(&mut port.nd.lock())),
        Link::Tunnel(index) => {
            let tunnel = TUNNELS.iter().find(|tunnel| tunnel.index.load(Ordering::Acquire) == index)?;
            let mut nd = tunnel.nd.lock();
            (tunnel.index.load(Ordering::Acquire) == index).then(|| f(&mut nd))
        }
    }
}

/// The interfaces that have what `with_link` gives, the ports first.
fn links() -> impl Iterator<Item = Link> {
    let index = |tunnel: &Tunnel| tunnel.index.load(Ordering::Acquire);
    ports::links().chain(TUNNELS.iter().map(index).filter(|index| *index != 0).map(Link::Tunnel))
}

/// Those of them that have IPv6 now.
fn links_on() -> impl Iterator<Item = Link> {
    let alone = only().is_some();
    let (ports, tunnels) = if alone { (&PORTS[..1], &TUNNELS[..0]) } else { (&PORTS[..], &TUNNELS[..]) };
    let ports = ports.iter().enumerate().filter(|(_, port)| port.on.load(Ordering::Acquire));
    let tunnels = tunnels.iter().filter(|tunnel| tunnel.on.load(Ordering::Acquire));
    let tunnels = tunnels.map(|tunnel| Link::Tunnel(tunnel.index.load(Ordering::Acquire)));
    ports.map(|(at, _)| Link::Ethernet(at as u8)).chain(tunnels)
}

/// The interface of a packet that nothing tells one of: the first port that has
/// IPv6.
pub fn usual() -> Link {
    links_on().find(|link| link.is_port()).unwrap_or(Link::FIRST)
}

/// The first interface that `has` finds something of.
fn link_with(has: impl Fn(&Ndisc) -> bool) -> Option<Link> {
    links_on().find(|link| with_link(*link, |nd| has(nd)) == Some(true))
}

/// The interface that a packet from `src` to `dst`, another host's, leaves by: the one
/// that its sender wishes. A link-local address and a group are on each link, so
/// the source tells which; for another one it is the best route's. Of ports whose
/// routes have the same prefix it is the one that `src` is of (RFC 1122 section
/// 3.3.4.2's strong model). A port without a link has no IPv6 and does not count. This
/// is `interface::NetConfig::way` for IPv6, with `here`, `reaches`, and `source_to`.
pub fn way(src: Option<&Addr>, dst: &Addr, wish: impl Into<Wish>) -> Link {
    let wish = wish.into();
    if let Some(link) = wish.by.filter(|link| *link != Link::Loopback) {
        return link;
    }
    if let Some(link) = only() {
        return link;
    }
    let own = src.and_then(link_of).filter(|own| *own != Link::Loopback);
    if ipv6::is_multicast(dst) || ipv6::is_link_local(dst) {
        return own.unwrap_or_else(usual);
    }
    let now = now_ms();
    let leads = |nd: &Ndisc| !wish.near || nd.reaches(dst, true, now);
    let rank = |link: Link| with_link(link, |nd| nd.rank(dst, now).filter(|_| leads(nd))).flatten();
    let mut best = None;
    for link in links_on() {
        let rank = rank(link);
        // Of equals the first.
        if rank > best.map(|(rank, _)| rank) {
            best = rank.map(|rank| (rank, link));
        }
    }
    let Some(((len, _), link)) = best else { return usual() };
    let as_long = |own: &Link| own.is_port() && rank(*own).is_some_and(|(own, _)| own == len);
    own.filter(|_| link.is_port()).filter(as_long).unwrap_or(link)
}

/// The interface whose address `addr` is, tentative or not.
pub fn link_of(addr: &Addr) -> Option<Link> {
    link_with(|nd| nd.own().find(addr).is_some()).or_else(|| inner(addr).then_some(Link::Loopback))
}

/// The interface whose address `dst` is, when a packet from `src` to it stays on this
/// host, `::1` being `lo`'s. A link-local address is this host's on its own link alone,
/// and another host can have it on another one (RFC 4007 section 6): what tells the link
/// is what tells `way`.
pub fn here(src: Option<&Addr>, dst: &Addr, wish: impl Into<Wish>) -> Option<Link> {
    if *dst == ipv6::LOOPBACK {
        return Some(Link::Loopback);
    }
    if !ipv6::is_link_local(dst) {
        return link_with(|nd| nd.own().usable(dst)).or_else(|| inner(dst).then_some(Link::Loopback));
    }
    let link = way(src, dst, wish);
    (with_link(link, |nd| nd.own().usable(dst)) == Some(true)).then_some(link)
}

/// The addresses in use, in `list`, which can be too short for all of them.
pub fn usable(list: &mut [Option<Addr>]) {
    let mut free = list.iter_mut();
    for link in links_on() {
        with_link(link, |nd| {
            for own in nd.own().iter().filter(|own| own.status == Status::Valid) {
                if let Some(slot) = free.next() {
                    *slot = Some(own.addr);
                }
            }
        });
    }
    for own in own(Link::Loopback).into_iter().flatten() {
        if let Some(slot) = free.next() {
            *slot = Some(own.addr);
        }
    }
}

pub fn now_ms() -> u64 {
    super::monotonic_ns() / 1_000_000
}

/// The addresses of `link`, but not `::1`, the link-local one first.
pub fn own(link: Link) -> [Option<Own>; ADDRESSES] {
    let mut list = [None; ADDRESSES];
    let mut copy = |own: &own6::Addresses| list.iter_mut().zip(own.iter()).for_each(|(slot, own)| *slot = Some(*own));
    if link != Link::Loopback {
        with_link(link, |nd| copy(nd.own()));
    } else if HAS_INNER.load(Ordering::Acquire) && super::config().loops6() {
        copy(&INNER.lock());
    }
    list
}

/// Whether `addr` is this host's, but not `::1`, and may be used.
pub fn is_own(addr: &Addr) -> bool {
    link_with(|nd| nd.own().usable(addr)).is_some() || inner(addr)
}

/// Whether `link` has IPv6.
pub fn is_on(link: Link) -> bool {
    links_on().any(|on| on == link)
}

/// Whether a packet from `src` to the unicast address `dst`, another host's, has a way
/// out as its sender wishes.
pub fn reaches(src: Option<&Addr>, dst: &Addr, wish: impl Into<Wish>) -> bool {
    let wish = wish.into();
    leads(way(src, dst, wish), dst, wish)
}

/// The same for one that leaves by `link`.
fn leads(link: Link, dst: &Addr, wish: Wish) -> bool {
    let now = now_ms();
    with_link(link, |nd| nd.reaches(dst, wish.near, now)) == Some(true)
}

/// The address to send from to `dst`, while there is one to use: of the interface
/// it goes by, unless that has none whose scope reaches so far and another does
/// (RFC 6724 section 5, rules 2 and 5), or its route has one of its own.
pub fn source_to(dst: &Addr, wish: impl Into<Wish>) -> Option<Addr> {
    let now = now_ms();
    let link = way(None, dst, wish);
    let source = |link: Link| with_link(link, |nd| nd.source_to(dst, now)).flatten();
    let named = with_link(link, |nd| nd.route_source(dst, now)).flatten();
    if named.as_ref().is_some_and(is_own) {
        return named;
    }
    let first = source(link);
    let far = |addr: &Addr| own6::scope(addr) >= own6::scope(dst);
    if first.as_ref().is_some_and(far) {
        return first;
    }
    let others = links_on().filter(|other| only().is_none() && *other != link).filter_map(source).find(far);
    let inner = || with_inner(|own| own.source_to(dst, false, now)).filter(far);
    others.or_else(|| if HAS_INNER.load(Ordering::Acquire) { inner() } else { None }).or(first)
}

/// The longest packet that goes to `dst` by `link`, as far as that and its route say.
fn way_mtu(link: Link, dst: &Addr) -> u16 {
    let own = super::with_config(|config| config.mtu_by(link));
    let now = now_ms();
    with_link(link, |nd| nd.mtu_to(dst, now)).flatten().map_or(own, |mtu| mtu.min(own))
}

/// The MTU of the route to `dst` by `link`, 0 without one of its own.
pub fn route_mtu(link: Link, dst: &Addr) -> u16 {
    let now = now_ms();
    with_link(link, |nd| nd.routes().mtu_to(dst, now, nd.own().connected(dst))).flatten().unwrap_or(0)
}

/// The same for a packet from `src`, as its sender wishes of its way.
pub fn mtu_toward(src: Option<&Addr>, dst: &Addr, wish: Wish) -> u16 {
    way_mtu(way(src, dst, wish), dst)
}

/// The MTU of `link` for IPv6: a port's router can lower it (RFC 4861 section
/// 6.3.4).
pub fn link_mtu(link: Link) -> u16 {
    let own = super::with_config(|config| config.mtu_by(link));
    let told = with_link(link, |nd| nd.routes().mtu).flatten();
    told.and_then(|mtu| u16::try_from(mtu).ok()).map_or(own, |mtu| mtu.min(own))
}

/// How a packet meets a path too narrow for it (ipv6(7)).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fit {
    /// One of `pmtu`'s modes. No router cuts an IPv6 packet, so DONT is WANT
    /// here: this host cuts for the path.
    pub mode: u8,
    /// The most the socket has a packet be (IPV6_MTU).
    pub most: u32,
}

impl Fit {
    /// Cut for the path.
    pub const CUT: Self = Self { mode: pmtu::WANT, most: u32::MAX };
    /// Whole, whatever the path is said to take: TCP sizes its own segments
    /// (`tcp::IpFields::path_mss`).
    const WHOLE: Self = Self { mode: pmtu::PROBE, most: u32::MAX };
}

/// The most a packet from `src` to `dst` may have, sent as `fit` says.
pub fn path_mtu(src: Option<&Addr>, dst: &Addr, wish: impl Into<Wish>, fit: Fit) -> u32 {
    let wish = wish.into();
    let out = if here(src, dst, wish).is_some() { None } else { Some(way(src, dst, wish)) };
    path_mtu_by(out, dst, fit)
}

/// `path_mtu`, for one that leaves by `link`, or stays on this host without one.
fn path_mtu_by(link: Option<Link>, dst: &Addr, fit: Fit) -> u32 {
    let path = if let Some(link) = link {
        let learned = if fit.mode == pmtu::PROBE { None } else { super::learned_path_mtu(*dst) };
        let way = if fit.mode == pmtu::PROBE { link_mtu(link) } else { way_mtu(link, dst) };
        learned.unwrap_or(u16::MAX).min(way).into()
    } else {
        // This host's other addresses stay when `lo` has no room for IPv6.
        super::with_config(|config| config.loopback_mtu).max(ipv6::MIN_MTU as u32)
    };
    path.min(fit.most)
}

/// The hop limit of a packet by `link` whose sender did not choose one: what a router
/// there says (RFC 4861 section 6.3.2).
pub fn hop_limit(link: Link) -> u8 {
    with_link(link, |nd| nd.routes().hop_limit).flatten().unwrap_or(HOP_LIMIT)
}

/// What goes with an answer to `ip`: to a link-local address by the interface that `ip`
/// came by.
pub fn answering(ip: &Ipv6Packet) -> Marks {
    let wish = Some(ip.link).filter(|_| ipv6::is_link_local(&ip.src)).into();
    Marks { wish, ..hop_limit(way(Some(&ip.dst), &ip.src, wish)).into() }
}

/// What is kept of a DHCPv6 server's and the routers' words on DNS, for each port.
const SERVERS: usize = (dhcp6::SERVERS + router6::SERVERS) * MAX_PORTS;

/// Each of `all` once, in their order.
fn distinct<'a, T: PartialEq + 'a>(all: impl Iterator<Item = &'a T> + Clone) -> impl Iterator<Item = &'a T> {
    let before = all.clone();
    all.enumerate().filter(move |(at, new)| !before.clone().take(*at).any(|old| old == *new)).map(|(_, new)| new)
}

/// The DNS servers a DHCPv6 server told of, and behind them those of routers
/// (RFC 8106 section 5.3.1), of the first port and then of the others.
/// Each comes with the port it was told on.
pub fn servers() -> [Option<(Addr, Link)>; SERVERS] {
    let mut list = [None; SERVERS];
    let (now, mut count) = (now_ms(), 0);
    for link in ports::links() {
        with_link(link, |nd| {
            for addr in distinct(nd.dhcp().servers().chain(nd.routes().servers(now))) {
                // A link-local one is another on another link.
                let same = |(old, at): &(Addr, Link)| old == addr && (*at == link || !ipv6::is_link_local(addr));
                if count < SERVERS && !list[..count].iter().flatten().any(same) {
                    list[count] = Some((*addr, link));
                    count += 1;
                }
            }
        });
    }
    list
}

/// Give `each` the domains to look for names in, in the same order: one that two
/// ports tell of comes twice. It runs with neighbor discovery locked, so it only
/// takes a copy.
pub fn domains(mut each: impl FnMut(&Domain)) {
    let now = now_ms();
    for link in ports::links() {
        with_link(link, |nd| distinct(nd.dhcp().domains().chain(nd.routes().domains(now))).for_each(&mut each));
    }
}

/// The most characters of a line that each reader of resolv.conf(5) here takes
/// whole, and how many domains of it they search.
pub const SEARCH_LINE: usize = 1024;
const SEARCHED: usize = 6;

/// Put resolv.conf(5)'s line of those domains behind `text`, with as many whole
/// ones as its readers take, and nothing without any. `text` has room for it,
/// since nothing grows with neighbor discovery locked.
pub fn search(text: &mut String) {
    let (start, mut count, mut fits) = (text.len(), 0, true);
    domains(|domain| {
        if text[start..].split_whitespace().skip(1).any(|before| before == domain.as_str()) {
            return;
        }
        let word = if count == 0 { "search " } else { " " };
        fits &= count < SEARCHED && text.len() - start + word.len() + domain.as_str().len() <= SEARCH_LINE;
        if fits {
            text.push_str(word);
            text.push_str(domain.as_str());
            count += 1;
        }
    });
    if count != 0 {
        text.push('\n');
    }
}

/// Have the DHCPv6 client of `link` give its lease back, or renew it or look for
/// one. False when no router has it ask for anything.
pub fn dhcp_request(link: Link, request: dhcp::Request) -> bool {
    let now = now_ms();
    let runs = with_link(link, |nd| {
        match request {
            dhcp::Request::Release => nd.release(now),
            dhcp::Request::Renew => nd.renew(now),
        }
        nd.dhcp().wanted()
    });
    pump();
    runs == Some(true)
}

/// Have the DHCPv6 client take the datagram `message` of `ip`, sent to `port`.
/// False when it is not for the client, or none is there.
pub fn dhcp_received(ip: &Ipv6Packet, port: u16, message: &[u8]) -> bool {
    if port != dhcp6::CLIENT_PORT || !ip.link.is_port() || ipv6::is_multicast(&ip.dst) {
        return false;
    }
    let now = now_ms();
    let taken = with_link(ip.link, |nd| nd.dhcp_received(message, now)) == Some(true);
    if taken {
        pump();
    }
    taken
}

/// /proc/breenix/dhcp6: what the DHCPv6 client of each port does, and its lease,
/// with an empty line between two ports.
pub fn proc_dhcp6() -> Result<String, i32> {
    let names = super::control::names();
    let mut text = String::new();
    // A port that no driver found has a client that does nothing.
    let first = (ports::count() == 0).then_some(Link::FIRST);
    for link in ports::links().chain(first) {
        // Three lines, three of each address, and two times, none of 80 bytes.
        text.try_reserve(80 * (5 + 3 * dhcp6::ADDRESSES)).map_err(|_| ENOMEM)?;
        if !text.is_empty() {
            text.push('\n');
        }
        show_dhcp6(link, names.text(link), &mut text);
    }
    Ok(text)
}

fn show_dhcp6(link: Link, name: &str, text: &mut String) {
    use core::fmt::Write;
    let now = now_ms();
    let Some((shown, leased)) = with_link(link, |nd| (nd.dhcp().shown(), *nd.dhcp().leased())) else { return };
    let _ = writeln!(text, "interface: {name}\nstate: {}", shown.state);
    let mut time = |name: &str, at: u64, addr: Option<Addr>| {
        if let Some(addr) = addr {
            let _ = writeln!(text, "address: {}", core::net::Ipv6Addr::from(addr));
        }
        let _ = match at {
            own6::FOREVER => writeln!(text, "{name}: never"),
            at => writeln!(text, "{name}: {}", at.saturating_sub(now) / 1_000),
        };
    };
    for leased in leased.iter().flatten() {
        time("preferred_in", leased.preferred_until, Some(leased.addr));
        time("expires_in", leased.valid_until, None);
    }
    if leased.iter().any(Option::is_some) {
        time("renew_in", shown.renew_at, None);
        time("rebind_in", shown.rebind_at, None);
    }
}

/// Make the addresses of prefixes with `key` (RFC 7217) from now on.
pub fn set_key(key: [u8; 16]) {
    let now = now_ms();
    with_ports(|nd| nd.set_key(key, now));
    pump();
}

/// The key `set_key` got.
pub fn key() -> Option<[u8; 16]> {
    setting(|nd| nd.key())
}

/// Whether the port `link` has IPv6 groups to receive.
fn port_on(link: Link) -> bool {
    link.port().and_then(|port| PORTS.get(port)).is_some_and(|port| port.on.load(Ordering::Acquire))
}

/// Whether a port has.
pub fn on() -> bool {
    PORTS.iter().any(|port| port.on.load(Ordering::Acquire))
}

fn random() -> [u64; 2] {
    [crate::random::next_u64(), crate::random::next_u64()]
}

/// Bring IPv6 up or down on each interface to match it. Run after each change of
/// one.
pub fn refresh() {
    ports::links().for_each(refresh_port);
    refresh_tunnels();
    count_others();
    pump();
}

/// Bring it up or down on the port `link`: it needs `kndiscd` for its timers, a
/// hardware address, to be up with a link, and the MTU RFC 8200 asks for. This
/// reads them again until they hold still, so concurrent changes end at the
/// interface's state.
fn refresh_port(link: Link) {
    let Some(port) = link.port().and_then(|port| PORTS.get(port)) else { return };
    let wanted = || {
        let config = super::config();
        let able = nd_timer::running()
            && config.is_up(link)
            && ports::linked(link)
            && !ports::is_bonded(link)
            && usize::from(config.mtu_by(link)) >= ipv6::MIN_MTU;
        ports::mac(link).filter(|_| able)
    };
    let mut mac = wanted();
    loop {
        let (random, mut keys) = (random(), [[0; 16]; 2]);
        keys.iter_mut().for_each(|key| crate::random::fill(key));
        let now = now_ms();
        let changed = {
            let mut nd = port.nd.lock();
            let changed = nd.mac() != mac;
            if changed {
                match mac {
                    Some(mac) => nd.start(mac, now, random, keys),
                    None => nd.stop(),
                }
                port.on.store(mac.is_some(), Ordering::Release);
            }
            changed
        };
        if changed {
            count_others();
            super::apply_multicast_filter();
            if mac.is_none() {
                parts::forget();
            } else {
                igmp::restate(link);
            }
        }
        let again = wanted();
        if again == mac {
            break;
        }
        mac = again;
    }
}

/// Bring IPv6 up or down on each tunnel device to match it, and forget those that
/// are gone. One at a time does, so the last one ends at the devices' state.
fn refresh_tunnels() {
    static REFRESHING: IrqSpinLock<()> = IrqSpinLock::new(());
    let (random, mut keys) = (random(), [[0; 16]; 2]);
    keys.iter_mut().for_each(|key| crate::random::fill(key));
    let now = now_ms();
    // Ahead of the lock: the end of the table's own guard runs no work under it.
    let _guard = super::net_lock_guard();
    let _one = REFRESHING.lock();
    let devices = super::control::tunnels();
    let devices = devices.as_slice();
    for tunnel in &TUNNELS {
        let index = tunnel.index.load(Ordering::Acquire);
        if index != 0 && !devices.iter().any(|device| device.index == index) {
            let mut nd = tunnel.nd.lock();
            tunnel.on.store(false, Ordering::Release);
            tunnel.index.store(0, Ordering::Release);
            nd.reset();
        }
    }
    for device in devices {
        let whose = |index: u16| TUNNELS.iter().find(|tunnel| tunnel.index.load(Ordering::Acquire) == index);
        // There are as many of these as devices there can be.
        let Some(tunnel) = whose(device.index).or_else(|| whose(0)) else { continue };
        let able = nd_timer::running() && device.up && device.mtu >= ipv6::MIN_MTU as u32;
        let wanted = able.then_some(device.mac);
        let mut nd = tunnel.nd.lock();
        if tunnel.index.swap(device.index, Ordering::AcqRel) == 0 {
            // A TAP can have a router on it, but its program is trusted with less
            // than a cable is.
            nd.set_trust(Trust { accept_ra: 0, autoconf: false }, now);
            nd.set_router(firewall::forwards(true), now);
        }
        if nd.mac() != wanted {
            match wanted {
                Some(_) if device.kind == interface::Kind::Tun => nd.start_bare(random),
                Some(mac) => nd.start(mac, now, random, keys),
                None => nd.stop(),
            }
        }
        tunnel.on.store(wanted.is_some(), Ordering::Release);
    }
}

/// When a list of an interface's addresses, routes, or neighbors is next another
/// one though nothing is done: a router's time is over, for one.
pub fn next_change() -> Option<u64> {
    let now = now_ms();
    links().filter_map(|link| with_link(link, |nd| nd.next_change(now)).flatten()).min()
}

/// Do what neighbor discovery has due after a change, and have the thread do
/// the rest.
pub fn pump() {
    nd_timer::note(run_due());
    notices::changed();
}

/// Do what neighbor discovery and IGMP have due, and give up on packets of either
/// version whose fragments did not all come. Returns when it next has something.
pub fn run_due() -> Option<u64> {
    loop {
        let now = now_ms();
        let mut next: Option<u64> = None;
        let asked = links().find_map(|link| {
            let (action, due) = with_link(link, |nd| (nd.poll(now), nd.next_due()))?;
            next = next.into_iter().chain(due).min();
            action.map(|action| (link, action))
        });
        if let Some((link, action)) = asked {
            carry_out(link, action);
            continue;
        }
        let (gone, late) = parts::expire(now);
        match gone {
            Some((key, first)) if key.src.is_v4() => parts::report_late4(first),
            Some((_, first)) => {
                counters::count6(Mib::IpReasmTimeout);
                counters::count6(Mib::IpReasmFails);
                first.iter().for_each(|first| report_late(first));
            }
            None => {
                let inner = HAS_INNER.load(Ordering::Acquire);
                let ends = if inner { with_inner(|own| ended(own, now)) } else { None };
                let others = igmp::run_due().into_iter().chain(arp::run_due()).chain(ends);
                let others = others.chain(super::control::end_addresses());
                let others = others.chain(bond::run_due());
                return next.into_iter().chain(late).chain(others).min();
            }
        }
    }
}

/// Take those away whose time is over at `now`, and give when that of another is.
fn ended(own: &mut own6::Addresses, now: u64) -> Option<u64> {
    own.expire(now);
    let times = own.iter().flat_map(|own| [own.preferred_until, own.valid_until]);
    times.filter(|at| *at > now && *at != own6::FOREVER).min()
}

/// Tell the sender of `first`, a first fragment, that the others did not come
/// in time (RFC 8200 section 4.5).
fn report_late(first: &[u8]) {
    if let Some(ip) = Ipv6Packet::parse(first, usual()) {
        complain(&ip, (icmpv6::TIME_EXCEEDED, icmpv6::REASSEMBLY_TIME), 0);
    }
}

/// Do what the discovery of `link` asks.
fn carry_out(link: Link, action: Action) {
    match action {
        Action::Discover { to, message, probe } => {
            counters::count6(Mib::IpOutRequests);
            counters::icmp6_sent(message.bytes()[ipv6::HEADER_SIZE]);
            // A lost solicitation is sent again when its timer fires.
            let sent = !lets_out(link, message.bytes()) || transmit(link, &to, message.bytes()).is_ok();
            if let Some(nonce) = probe {
                let now = now_ms();
                with_link(link, |nd| nd.probe_done(nonce, sent, now));
            }
        }
        // As a socket's, and as one that is lost when it cannot be sent: the
        // client sends it again.
        Action::Dhcp { src, message } => {
            let (group, sender) = (&dhcp6::SERVERS_GROUP, Sender::Socket { loop_back: false, fit: Fit::CUT });
            let marks = Marks { wish: link.into(), ..hop_limit(link).into() };
            let ports = (dhcp6::CLIENT_PORT, dhcp6::SERVER_PORT);
            if let Ok(datagram) = udp::try_build_udp6_packet(&src, group, ports.0, ports.1, message.bytes()) {
                if output(&src, group, ipv6::UDP, marks, &datagram, sender).is_ok() {
                    counters::count6(Mib::UdpOutDatagrams);
                }
            }
        }
        // One that is lost is made up for by the next.
        Action::Groups(message) => {
            counters::count6(Mib::IpOutRequests);
            counters::icmp6_sent(message.kind());
            if lets_out(link, message.bytes()) {
                let _ = transmit(link, &ipv6::group_mac(&message.to), message.bytes());
            }
        }
        // The send was accepted when the packets were queued. The MTU may have
        // been lowered since.
        Action::Forward { to, packets } => {
            let mtu = usize::from(link_mtu(link));
            if packets.iter().all(|packet| packet.len() <= mtu) {
                let _ = transmit_all(link, &to, &packets);
            }
        }
        Action::Unreachable(waiting) => {
            for packets in waiting.iter().flatten() {
                // Nobody is to be told of an answer that is lost.
                if packets.forwarded.is_none() && is_answer(&packets.first) {
                    continue;
                }
                if let Some(Forwarded { quote, seen }) = &packets.forwarded {
                    let ip = Ipv6Packet::parse_header(quote, link);
                    if let Some((ip, from)) = ip.and_then(|ip| Some((ip, source_to(&ip.src, answering(&ip).wish)?))) {
                        let kind = (icmpv6::DESTINATION_UNREACHABLE, icmpv6::ADDRESS_UNREACHABLE);
                        tell(&ip, &from, kind, 0, Sender::Host(*seen));
                    }
                    continue;
                }
                // Without memory for it the error is lost, as it can be on a
                // wire.
                let _ = report_unreachable(link, &packets.first);
            }
        }
    }
}

/// Another port carries for the bond `link`: advertise its addresses by that, and have
/// `kndiscd` report its groups again. Returns whether there was an address to tell of.
pub fn announce(link: Link) -> bool {
    let mut told = false;
    for nth in 0..ADDRESSES {
        if let Some(action) = with_link(link, |nd| nd.moved(nth, now_ms())).flatten() {
            carry_out(link, action);
            told = true;
        }
    }
    nd_timer::note(Some(0));
    told
}

/// Whether the firewall lets out a message about `link`. One that it stops is
/// lost, as on a wire.
fn lets_out(link: Link, message: &[u8]) -> bool {
    let lets = firewall::lets_out6(message, message.len(), link, None).is_ok();
    if !lets {
        counters::count6(Mib::IpOutDiscards);
    }
    lets
}

/// Tell this host that the neighbor on `link` that `packet` was to go to did not
/// answer, at the address the packet is from. The report does not go by `lo`, which
/// may be down.
fn report_unreachable(link: Link, packet: &[u8]) -> Result<(), TxError> {
    let Some(Ipv6Packet { src: own, .. }) = Ipv6Packet::parse(packet, link) else {
        return Ok(());
    };
    let kind = (icmpv6::DESTINATION_UNREACHABLE, icmpv6::ADDRESS_UNREACHABLE);
    let error = icmpv6::error(&own, &own, kind, 0, packet)?;
    let report = ipv6::build(&own, &own, ipv6::ICMPV6, HOP_LIMIT, &error)?;
    super::enqueue_local_packet(report, link, Pass::default().looped())
}

/// Whether `packet`, one of this host's, answers another host.
fn is_answer(packet: &[u8]) -> bool {
    let next = packet.get(ipv6::NEXT_HEADER_AT).copied().unwrap_or_default();
    super::ip::is_answer(next, packet.get(ipv6::HEADER_SIZE..).unwrap_or_default())
}

fn transmit(link: Link, to: &[u8; 6], packet: &[u8]) -> Result<(), TxError> {
    super::send_ipv6_to(link, to, packet).map_err(|_| TxError::NoBufs)?;
    counters::ip6_sent(packet.len(), to[0] & 1 != 0);
    Ok(())
}

/// A datagram the device takes part of is lost.
fn transmit_all(link: Link, to: &[u8; 6], packets: &Packets) -> Result<(), TxError> {
    packets.iter().try_for_each(|packet| transmit(link, to, packet))
}

/// The most `groups` gives.
pub const GROUPS: usize = 1 + mld::GROUPS;

/// The groups `link` receives, with how many use each: the all-nodes group (RFC
/// 4291 section 2.7.1), the solicited-node group of each of its addresses, and
/// those that sockets joined.
pub fn groups(link: Link) -> impl Iterator<Item = (Addr, u32)> {
    let mut list = [None; GROUPS];
    if is_on(link) {
        let all = core::iter::once((&ipv6::ALL_NODES, 1));
        with_link(link, |nd| {
            let groups = all.chain(nd.groups().iter());
            list.iter_mut().zip(groups).for_each(|(slot, (addr, users))| *slot = Some((*addr, users)));
        });
    }
    list.into_iter().flatten()
}

/// Whether the port `link` receives frames to `mac` for IPv6.
pub fn listens(link: Link, mac: &[u8; 6]) -> bool {
    let joined = |nd: &mut Ndisc| nd.groups().iter().any(|(addr, _)| ipv6::group_mac(addr) == *mac);
    port_on(link)
        && mac[..2] == [0x33; 2]
        && (*mac == ipv6::group_mac(&ipv6::ALL_NODES) || with_link(link, joined) == Some(true))
}

/// Whether this host is in the group `addr`.
fn member(nd: &Ndisc, addr: &Addr) -> bool {
    *addr == ipv6::ALL_NODES || *addr == ipv6::INTERFACE_ALL_NODES || nd.groups().joined(addr)
}

/// One more socket is in the group `addr` on `link`, or one less. `pump` has the
/// link told.
pub fn join(link: Link, addr: &Addr) -> Result<(), i32> {
    let now = now_ms();
    with_link(link, |nd| nd.groups_mut().join(addr, now)).ok_or(ENODEV)?
}

pub fn leave(link: Link, addr: &Addr) {
    let now = now_ms();
    with_link(link, |nd| nd.groups_mut().leave(addr, now));
}

/// /proc/net/igmp6, for interfaces with these names.
pub fn igmp6(names: &interface::Names) -> Result<String, i32> {
    let mut out = String::new();
    for link in links() {
        groups(link).try_for_each(|(addr, users)| {
            config_rows::igmp6_row(&mut out, link.index(), names.text(link), &addr, users)
        })?;
    }
    Ok(out)
}

/// Who a packet is from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sender {
    /// This host, which answers another. The connection is that of the packet that
    /// it answers, when the firewall knows it.
    Host(Option<Seen>),
    /// A socket's datagram. With `loop_back`, a group this host is in gets a
    /// copy here too (IPV6_MULTICAST_LOOP).
    Socket { loop_back: bool, fit: Fit },
    /// TCP.
    Tcp,
    /// The firewall, which tells the sender of a packet, of this connection if it has
    /// one, that it is rejected. It may do so in the name of the host that the packet was
    /// to.
    Firewall(Option<Seen>),
}

impl Sender {
    fn fit(self) -> Fit {
        match self {
            Self::Host(_) | Self::Firewall(_) => Fit::CUT,
            Self::Socket { fit, .. } => fit,
            Self::Tcp => Fit::WHOLE,
        }
    }
}

/// Send `message`, of the protocol `next` and with its checksum, from `src` to
/// `dst`, in fragments where the path or the socket needs them. An address of
/// this host's own is delivered here; anything else goes to the link of its way. A
/// datagram waiting for its neighbor's hardware address counts as sent. The
/// caller drains the loopback queue once its locks are free.
pub fn output(
    src: &Addr,
    dst: &Addr,
    next: u8,
    marks: Marks,
    message: &[u8],
    sender: Sender,
) -> Result<(), TxError> {
    counters::count6(Mib::IpOutRequests);
    if let (ipv6::ICMPV6, Some(kind)) = (next, message.first()) {
        counters::icmp6_sent(*kind);
    }
    let sent = route_output(src, dst, next, marks, message, sender);
    match sent {
        Ok(()) => {}
        Err(TxError::NoRoute) => counters::count6(Mib::IpOutNoRoutes),
        Err(_) => counters::count6(Mib::IpOutDiscards),
    }
    if sent == Err(TxError::Filtered) && sender == Sender::Tcp {
        // Lost, as on a wire: the connection goes on or gives up in its own time.
        return Ok(());
    }
    sent
}

/// Whether `lo` takes what is for this host's address on `own`.
fn loops(own: Link) -> bool {
    super::with_config(|config| if own == Link::Loopback { config.loops6() } else { config.loopback_up })
}

/// Why a packet does not go as it is.
enum Halt {
    Lost(TxError),
    /// It is this one, whole, and the firewall may translate it.
    Changes(Vec<u8>),
}

impl From<TxError> for Halt {
    fn from(error: TxError) -> Self {
        Self::Lost(error)
    }
}

fn route_output(
    src: &Addr,
    dst: &Addr,
    next: u8,
    marks: Marks,
    message: &[u8],
    sender: Sender,
) -> Result<(), TxError> {
    match route_unchanged(src, dst, next, marks, message, sender) {
        Ok(()) => Ok(()),
        Err(Halt::Lost(error)) => Err(error),
        Err(Halt::Changes(packet)) => {
            depart(&packet, path_mtu(Some(src), dst, marks.wish, sender.fit()), marks.wish)
        }
    }
}

/// Send a whole packet of this host as the firewall may translate it, to another
/// host, maybe, and by another way then, still as its sender wishes. It leaves in
/// packets of at most `most` bytes.
fn depart(packet: &[u8], most: u32, wish: Wish) -> Result<(), TxError> {
    let (mut pass, mut journey) = (Pass::default(), Journey::default());
    let out = |packet: &[u8]| {
        let [src, dst]: [Addr; 2] = [8, 24].map(|at| core::array::from_fn(|n| packet[at + n]));
        let looped = here(Some(&src), &dst, wish);
        (dst, looped, if looped.is_some() { Link::Loopback } else { way(Some(&src), &dst, wish) })
    };
    let copy;
    let now = match firewall::departs(packet, true, out(packet).2, &mut pass, &mut journey) {
        Goes::On => packet,
        Goes::As(new) => {
            copy = new;
            &copy
        }
        Goes::Nowhere => return Err(TxError::Filtered),
    };
    let (dst, looped, link) = out(now);
    let now = match firewall::leaves(now, packet, true, link, &mut pass, &mut journey) {
        Goes::On => {
            let mut whole = Vec::new();
            whole.try_reserve_exact(now.len()).map_err(|_| TxError::NoBufs)?;
            whole.extend_from_slice(now);
            whole
        }
        Goes::As(new) => new,
        Goes::Nowhere => return Err(TxError::Filtered),
    };
    if let Some(own) = looped {
        if !loops(own) {
            return Err(TxError::NoRoute);
        }
        let len = now.len();
        super::send_looped(now, own, pass)?;
        counters::ip6_sent(len, false);
        return Ok(());
    }
    // `::1` is on no wire (RFC 4291 section 2.5.3).
    if now[8..24] == ipv6::LOOPBACK || !goes(link, &dst, wish) {
        return Err(TxError::NoRoute);
    }
    let most = (most as usize).min(link_mtu(link).into());
    let asked = !is_answer(&now);
    let packets = if now.len() > most {
        fragment6::split(&now, most, crate::random::next_u64() as u32)?
    } else {
        Packets::one(now)
    };
    send_on(link, &dst, packets, asked)
}

/// Send `packets` on by `link` to `dst` that are another host's. Their sender is
/// told of `quote` when the next one does not answer.
pub fn pass_on(
    link: Link,
    dst: &Addr,
    mut packets: Packets,
    quote: impl FnOnce() -> Option<Forwarded>,
) -> Result<(), TxError> {
    let now = now_ms();
    let known = with_link(link, |nd| (nd.known_to(dst, false, now), nd.next_due()));
    if let Some((Some(mac), due)) = known {
        nd_timer::note(due);
        return transmit_all(link, &mac, &packets);
    }
    packets.forwarded = Some(quote().ok_or(TxError::NoBufs)?);
    send_on(link, dst, packets, false)
}

/// Packets from `src` to `dst` seem to get lost: ask the neighbor on their way whether it
/// is still there.
pub fn doubt(src: &Addr, dst: &Addr, wish: Wish) {
    let now = now_ms();
    let due = with_link(way(Some(src), dst, wish), |nd| {
        nd.doubt(dst, now);
        nd.next_due()
    });
    nd_timer::note(due.flatten());
}

/// Send `packets`, which need not be from this host, by `link`, for a socket
/// (`asked`) or for another host.
fn send_on(link: Link, dst: &Addr, packets: Packets, asked: bool) -> Result<(), TxError> {
    let now = now_ms();
    let sent = with_link(link, |nd| (nd.pass_on(dst, packets, asked, now), nd.next_due()));
    let (sent, due) = sent.ok_or(TxError::NoRoute)?;
    carry_on(link, sent, due)
}

fn carry_on(link: Link, sent: Sent, due: Option<u64>) -> Result<(), TxError> {
    match sent {
        Sent::Now(mac, packets) => {
            // The neighbor may have to confirm its address later.
            nd_timer::note(due);
            transmit_all(link, &mac, &packets)
        }
        Sent::Held(gone) => {
            if gone.iter().any(Option::is_some) {
                carry_out(link, Action::Unreachable(gone));
            }
            pump();
            Ok(())
        }
        // The host that it came from hears of it, and so does TCP, whose connection goes on or
        // gives up by that: a segment that is refused would come again at once. Any other
        // sender hears it from its call. A connection gets over a want of memory by its timer.
        Sent::Full(packets, lack) => {
            let forwarded = packets.forwarded.is_some();
            let tcp = !forwarded && packets.first.get(ipv6::NEXT_HEADER_AT) == Some(&ipv6::TCP);
            if forwarded || tcp && lack == Lack::Room {
                carry_out(link, Action::Unreachable([Some(packets), None, None]));
            }
            if tcp {
                counters::count6(Mib::IpOutDiscards);
                return Ok(());
            }
            Err(lack.into())
        }
        Sent::Refused => Err(TxError::NoRoute),
    }
}

/// Tell `to`, a neighbor on `link`, that packets to `dst` go straight to `target`, for one
/// `packet` that this host sent on (RFC 4861 sections 4.5 and 8.2).
pub fn redirect(link: Link, to: &Addr, target: &Addr, dst: &Addr, packet: &[u8]) {
    const TARGET_LINK_ADDRESS: u8 = 2;
    const REDIRECTED_HEADER: u8 = 4;
    let now = now_ms();
    let known = with_link(link, |nd| {
        let from = nd.own().link_local().filter(|own| own.status == Status::Valid).map(|own| own.addr);
        (from, nd.known_to(target, false, now).filter(|_| !nd.is_bare()))
    });
    let Some((Some(from), mac)) = known else { return };
    let mut message = Vec::new();
    if message.try_reserve_exact(ipv6::MIN_MTU - ipv6::HEADER_SIZE).is_err() {
        return;
    }
    message.extend_from_slice(&[icmpv6::REDIRECT, 0, 0, 0, 0, 0, 0, 0]);
    message.extend_from_slice(target);
    message.extend_from_slice(dst);
    if let Some(mac) = mac {
        message.extend_from_slice(&[TARGET_LINK_ADDRESS, 1]);
        message.extend_from_slice(&mac);
    }
    let room = ipv6::MIN_MTU - ipv6::HEADER_SIZE - message.len() - 8;
    let quoted = packet.len().min(room) & !7;
    message.extend_from_slice(&[REDIRECTED_HEADER, (quoted / 8 + 1) as u8, 0, 0, 0, 0, 0, 0]);
    message.extend_from_slice(&packet[..quoted]);
    icmpv6::seal(&from, to, &mut message);
    const ON_THE_LINK: u8 = 255;
    let marks = Marks { wish: link.into(), ..ON_THE_LINK.into() };
    let _ = output(&from, to, ipv6::ICMPV6, marks, &message, Sender::Host(None));
}

/// Whether what goes to `dst` by `link` goes as its sender wishes, when that may be
/// without a router alone. Each member of a group is on the link.
fn goes(link: Link, dst: &Addr, wish: Wish) -> bool {
    !wish.near || ipv6::is_multicast(dst) || leads(link, dst, wish)
}

fn route_unchanged(
    src: &Addr,
    dst: &Addr,
    next: u8,
    marks: Marks,
    message: &[u8],
    sender: Sender,
) -> Result<(), Halt> {
    let own = here(Some(src), dst, marks.wish);
    let (to_self, link) = (own.is_some(), own.unwrap_or_else(|| way(Some(src), dst, marks.wish)));
    if !to_self && !goes(link, dst, marks.wish) {
        return Err(TxError::NoRoute.into());
    }
    let fit = sender.fit();
    let mtu = path_mtu_by(Some(link).filter(|_| !to_self), dst, fit) as usize;
    let whole = ipv6::HEADER_SIZE + message.len() <= mtu;
    if !whole && matches!(fit.mode, pmtu::DO | pmtu::PROBE) {
        counters::count6(Mib::IpFragFails);
        return Err(TxError::MsgSize.into());
    }
    let packets = || {
        if whole {
            ipv6::build(src, dst, next, marks, message).map(Packets::one)
        } else {
            let id = crate::random::next_u64() as u32;
            let packets = fragment6::cut(src, dst, next, marks, message, mtu, id)?;
            counters::count6(Mib::IpFragOKs);
            counters::add6(Mib::IpFragCreates, packets.iter().count() as u64);
            Ok(packets)
        }
    };
    // The firewall sees the whole packet, not its fragments.
    let filter = |packets: &mut Packets| -> Result<Pass, Halt> {
        if !firewall::sees_output() {
            return Ok(Pass::default());
        }
        let seen = if let Sender::Host(seen) | Sender::Firewall(seen) = sender { seen } else { None };
        let link = if to_self { Link::Loopback } else { link };
        let packet =
            if whole { core::mem::take(&mut packets.first) } else { ipv6::build(src, dst, next, marks, message)? };
        match firewall::lets_out6(&packet, packet.len(), link, seen) {
            Ok(pass) => {
                if whole {
                    packets.first = packet;
                }
                Ok(pass)
            }
            Err(Stopped::Changes) => Err(Halt::Changes(packet)),
            Err(_) => Err(TxError::Filtered.into()),
        }
    };
    if to_self {
        // Its own address is reached over `lo` too, whichever link names it.
        if !loops(link) {
            return Err(TxError::NoRoute.into());
        }
        let mut packets = packets()?;
        let pass = filter(&mut packets)?;
        return packets.into_iter().try_for_each(|packet| {
            let len = packet.len();
            super::send_looped(packet, link, pass)?;
            counters::ip6_sent(len, false);
            Ok(())
        });
    }
    if ipv6::is_multicast(dst) {
        let member = with_link(link, |nd| (nd.own().usable(src), member(nd, dst)));
        let (usable, member) = member.ok_or(TxError::NoRoute)?;
        if !usable && !marks.wish.foreign && !is_own(src) {
            return Err(TxError::NoRoute.into());
        }
        let mut packets = packets()?;
        let pass = filter(&mut packets)?;
        // The interface-local scope stays on the host (RFC 4291 section 2.7),
        // and so does a packet with no hop to spend.
        let stays = ipv6::group_scope(dst) <= 1 || marks.hop_limit == 0;
        if !stays {
            transmit_all(link, &ipv6::group_mac(dst), &packets)?;
        }
        if matches!(sender, Sender::Socket { loop_back: true, .. }) && member {
            let mut packets = packets.into_iter();
            let copied = packets.try_for_each(|packet| super::enqueue_local_packet(packet, link, pass));
            if stays {
                return Ok(copied?);
            }
        }
        return Ok(());
    }
    let (mut packets, now) = (packets()?, now_ms());
    filter(&mut packets)?;
    let asked = !matches!(sender, Sender::Host(_) | Sender::Firewall(_)) && !super::ip::is_answer(next, message);
    // The firewall resets a connection in the name of whom it is with, and a socket with
    // IPV6_TRANSPARENT sends in any host's.
    let foreign = marks.wish.foreign || matches!(sender, Sender::Firewall(_));
    // An address is this host's on each of its links.
    let others = only().is_none() && !ipv6::is_link_local(src) && is_own(src) || inner(src);
    let sent = with_link(link, |nd| {
        let sent = if foreign || others {
            nd.pass_on(dst, packets, asked, now)
        } else {
            nd.send(src, dst, packets, asked, now)
        };
        (sent, nd.next_due())
    });
    let (sent, due) = sent.ok_or(TxError::NoRoute)?;
    Ok(carry_on(link, sent, due)?)
}

/// Send a TCP segment, `head` and `fragments`, to a neighbor whose hardware
/// address is known, when the device it leaves by gathers a frame from its parts.
pub fn send_tcp_fragments(
    src: &Addr,
    dst: &Addr,
    marks: Marks,
    mut head: Head,
    fragments: &Fragments,
) -> Result<(), BatchError> {
    let len = head.bytes().len() + fragments.len();
    if here(Some(src), dst, marks.wish).is_some() {
        return Err(BatchError::Unavailable);
    }
    let link = way(Some(src), dst, marks.wish);
    if !super::gathers(link) || !goes(link, dst, marks.wish) || ipv6::HEADER_SIZE + len > usize::from(link_mtu(link)) {
        return Err(BatchError::Unavailable);
    }
    let len = u16::try_from(len).map_err(|_| BatchError::Unavailable)?;
    let now = now_ms();
    let (mac, due) =
        with_link(link, |nd| (nd.known(src, dst, now), nd.next_due())).ok_or(BatchError::Unavailable)?;
    let mac = mac.ok_or(BatchError::Unavailable)?;
    nd_timer::note(due);
    let header = head.prepend(ipv6::HEADER_SIZE).first_chunk_mut();
    let header = header.ok_or(BatchError::Unavailable)?;
    ipv6::write_header(header, src, dst, ipv6::TCP, marks, len);
    let packet_len = ipv6::HEADER_SIZE + usize::from(len);
    let passed = firewall::lets_out6(head.bytes(), packet_len, link, None);
    if let Err(Stopped::Scattered | Stopped::Changes) = passed {
        return Err(BatchError::Unavailable);
    }
    counters::count6(Mib::IpOutRequests);
    if passed.is_err() {
        // To TCP it is lost on its way.
        counters::count6(Mib::IpOutDiscards);
        return Ok(());
    }
    counters::ip6_sent(packet_len, false);
    super::send_gathered(link, &mac, ethernet::ETHERTYPE_IPV6, head, fragments, None)
}

/// Whether `ip`, in a frame to `mac`, is a TCP segment for this host right
/// behind the header, which TCP may take from the frame's buffers itself.
/// `receive` takes the others.
#[cfg(target_arch = "aarch64")]
pub fn takes_tcp(mac: &[u8; 6], ip: &Ipv6Packet, available: usize) -> bool {
    ip.first() == ipv6::TCP
        && !ipv6::is_multicast(&ip.dst)
        && ipv6::HEADER_SIZE + ip.payload_len() <= available
        && firewall::reads(ip.bytes.len(), ipv6::HEADER_SIZE + ip.payload_len(), || true)
        && meant(mac, ip, None) == Meant::Here
}

/// Receive `data`, the payload of a frame that the port `link` took and that was
/// sent to `mac`. A packet whose delivery would have to be offered again is lost,
/// as IPv4's is.
pub fn receive(link: Link, mac: &[u8; 6], data: &[u8]) {
    if receive_from(link, mac, data, &mut Pass::default()) == Handled::Retry {
        let group = data.get(24).is_some_and(|first| *first == 0xff);
        counters::ip6_received(data.len(), group);
        counters::count6(Mib::IpInDiscards);
    }
}

/// Receive `data`, which came by `link` in a frame to `mac`, or 0 when its device
/// has no frames. `Retry` is `ipv4`'s.
pub fn receive_from(link: Link, mac: &[u8; 6], data: &[u8], pass: &mut Pass) -> Handled {
    if !is_on(link) {
        return Handled::Done;
    }
    let Some(ip) = Ipv6Packet::parse(data, link) else {
        return discard(Mib::IpInHdrErrors);
    };
    let kind = match ip.payload() {
        Payload::Upper { next: ipv6::ICMPV6, message, .. } => message.first().copied(),
        _ => None,
    };
    let to = meant(mac, &ip, kind);
    if to != Meant::Nobody && proceed(&ip, pass, to) == Handled::Retry {
        return Handled::Retry;
    }
    counters::ip6_received(ip.bytes.len(), ipv6::is_multicast(&ip.dst));
    if to == Meant::Nobody { discard(Mib::IpInAddrErrors) } else { Handled::Done }
}

/// Whom a packet is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Meant {
    Here,
    /// Another host, and this one can send it on.
    Elsewhere,
    Nobody,
}

/// Whom `ip` is for, from a frame to `mac`. `kind` is the type of the ICMPv6
/// message it carries.
fn meant(mac: &[u8; 6], ip: &Ipv6Packet, kind: Option<u8>) -> Meant {
    let group = ipv6::is_multicast(&ip.dst);
    // Drop what no wire has. The interface-local scope stays on its host (RFC
    // 4291 section 2.7), and so does `::1`; no packet is from a group; an
    // IPv4-mapped address would pass for IPv4's; a host without an address asks
    // groups alone, by ICMPv6 (RFC 4861 section 7.1.1, and RFC 3590); and a packet
    // to one host inside a frame to many could make each of them answer it (RFC
    // 4443 section 2.4(e)).
    if ipv6::is_multicast(&ip.src)
        || ip.src == ipv6::LOOPBACK
        || ipv6::is_v4_mapped(&ip.src)
        || ip.src == ipv6::UNSPECIFIED && !(group && kind.is_some())
        || group && ipv6::group_scope(&ip.dst) <= 1
        || !group && mac[0] & 1 != 0
    {
        return Meant::Nobody;
    }
    let here = with_link(ip.link, |nd| {
        let own = nd.own();
        (own.find(&ip.src).is_some(), own.find(&ip.dst).map(|own| own.status), group && member(nd, &ip.dst))
    });
    let Some((mut from_own, mut at, member)) = here else { return Meant::Nobody };
    // An address is this host's on each of its links, but for a link-local one.
    if only().is_none() || HAS_INNER.load(Ordering::Acquire) {
        from_own |= !ipv6::is_link_local(&ip.src) && link_of(&ip.src).is_some();
        if at.is_none() && !group && !ipv6::is_link_local(&ip.dst) && is_own(&ip.dst) {
            at = Some(Status::Valid);
        }
    }
    // Another node with this host's address is told of by its advertisement;
    // whatever else comes from that address is forged.
    if from_own && kind != Some(ndisc::NEIGHBOR_ADVERTISEMENT) {
        return Meant::Nobody;
    }
    // Until an address is this host's, only neighbor discovery reaches it
    // (RFC 4862 section 5.4).
    let discovery = matches!(kind, Some(ndisc::NEIGHBOR_SOLICITATION | ndisc::NEIGHBOR_ADVERTISEMENT));
    match at {
        _ if member => Meant::Here,
        Some(status) if status == Status::Valid || discovery => Meant::Here,
        None if !group && !from_own => Meant::Elsewhere,
        _ => Meant::Nobody,
    }
}

/// Take a packet through what is asked about each that comes, and then to where it
/// is for.
fn proceed(ip: &Ipv6Packet, pass: &mut Pass, to: Meant) -> Handled {
    let mut journey = Journey::default();
    if !firewall::sees_arrivals(pass) {
        return go(ip, pass, &mut journey, to);
    }
    if firewall::joins() {
        if let Payload::Part(fragment) = ip.payload() {
            put_together(ip, &fragment, *pass, to);
            return Handled::Done;
        }
    }
    match firewall::arrives(ip.bytes, true, ip.link, pass, &mut journey) {
        Goes::On => go(ip, pass, &mut journey, to),
        Goes::Nowhere => discard(Mib::IpInDiscards),
        Goes::As(changed) => {
            let Some(now) = Ipv6Packet::parse(&changed, ip.link) else { return discard(Mib::IpInDiscards) };
            let to = if is_own(&now.dst) { Meant::Here } else { Meant::Elsewhere };
            lost(go(&Ipv6Packet { reassembled: ip.reassembled, ..now }, pass, &mut journey, to))
        }
    }
}

fn discard(why: Mib) -> Handled {
    counters::count6(why);
    Handled::Done
}

/// A packet that is not as it came cannot be offered again as it came: one whose
/// receive structure is held is lost.
fn lost(handled: Handled) -> Handled {
    if handled == Handled::Retry { discard(Mib::IpInDiscards) } else { handled }
}

fn go(ip: &Ipv6Packet, pass: &mut Pass, journey: &mut Journey, to: Meant) -> Handled {
    if to == Meant::Here {
        return handle(ip, pass, journey);
    }
    if !firewall::forwards(true) || ip.link == Link::Loopback {
        return discard(Mib::IpInAddrErrors);
    }
    if firewall::joins() {
        if let Payload::Part(fragment) = ip.payload() {
            put_together(ip, &fragment, *pass, to);
            return Handled::Done;
        }
    }
    discard(forward::forward6(ip, pass, journey))
}

/// Receive a packet from the loopback queue. `Retry` is `ipv4`'s.
pub fn handle_local(data: &[u8], link: Link, pass: &mut Pass) -> Handled {
    let Some(ip) = Ipv6Packet::parse(data, link) else {
        return Handled::Done;
    };
    let handled = proceed(&ip, pass, Meant::Here);
    if handled == Handled::Done {
        counters::ip6_received(ip.bytes.len(), ipv6::is_multicast(&ip.dst));
    }
    handled
}

fn handle(ip: &Ipv6Packet, pass: &mut Pass, journey: &mut Journey) -> Handled {
    let payload = ip.payload();
    if let Payload::Part(fragment) = payload {
        put_together(ip, &fragment, *pass, Meant::Here);
        return Handled::Done;
    }
    match firewall::admits6(ip, pass, journey) {
        Goes::On => {}
        Goes::Nowhere => return discard(Mib::IpInDiscards),
        Goes::As(changed) => {
            let Some(now) = Ipv6Packet::parse(&changed, ip.link) else { return discard(Mib::IpInDiscards) };
            return lost(handle(&Ipv6Packet { reassembled: ip.reassembled, ..now }, pass, journey));
        }
    }
    let delivers = matches!(payload, Payload::Upper { .. });
    let handled = take(ip, payload);
    if delivers && handled == Handled::Done {
        counters::count6(Mib::IpInDelivers);
    }
    handled
}

fn take(ip: &Ipv6Packet, payload: Payload) -> Handled {
    match payload {
        Payload::Upper { next: next @ (ipv6::TCP | ipv6::UDP), message, .. } => {
            // Raw sockets see it beside its protocol.
            let watchers = Watchers::raw();
            if next == ipv6::UDP {
                if udp::handle_udp6(ip, message) == Handled::Retry {
                    return Handled::Retry;
                }
            } else if !ipv6::is_multicast(&ip.dst) {
                // TCP does not answer what a group got (RFC 9293 section 3.9.2.3).
                tcp::handle_tcp(ip, message);
            }
            watchers.deliver(ip, next, message);
        }
        Payload::Upper { message, fragment, .. } => return handle_icmp(ip, message, fragment),
        Payload::Other { next, message, pointer } => {
            let watchers = Watchers::raw();
            if watchers.deliver(ip, next, message) {
                counters::count6(Mib::IpInDelivers);
            } else {
                counters::count6(Mib::IpInUnknownProtos);
                complain(ip, (icmpv6::PARAMETER_PROBLEM, ipv6::UNRECOGNIZED_NEXT_HEADER), pointer);
            }
        }
        // `handle` took the part.
        Payload::Part(_) | Payload::Discard => {}
        Payload::Problem { code, pointer, multicast } => {
            counters::count6(match code {
                ipv6::UNRECOGNIZED_NEXT_HEADER => Mib::IpInUnknownProtos,
                _ => Mib::IpInHdrErrors,
            });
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

/// Take `fragment`, which `ip` carries. The last one's packet is handled at
/// once, or from the loopback queue when a registry it needs is held.
fn put_together(ip: &Ipv6Packet, fragment: &Fragment, pass: Pass, to: Meant) {
    counters::count6(Mib::IpReasmReqds);
    if let Some((code, pointer)) = fragment.fault(ip) {
        // Whatever the packet carries: an error message is short enough never
        // to be cut, so this does not answer one.
        counters::count6(Mib::IpInHdrErrors);
        if !ipv6::is_multicast(&ip.dst) && to == Meant::Here {
            send_error(ip, (icmpv6::PARAMETER_PROBLEM, code), pointer);
        }
        return;
    }
    let Some((key, piece)) = fragment6::piece(ip, fragment) else { return };
    let Some(packet) = parts::take(key, piece, &fragment6::RULES, now_ms()) else { return };
    let Some(whole) = fragment6::whole(&packet) else {
        return counters::count6(Mib::IpReasmFails);
    };
    counters::count6(Mib::IpReasmOKs);
    let parsed = Ipv6Packet::parse(&whole, ip.link).map(|ip| Ipv6Packet { reassembled: true, ..ip });
    let mut pass = pass.joined(packet.longest());
    if parsed.is_some_and(|ip| proceed(&ip, &mut pass, to) == Handled::Retry) {
        // Full, the queue loses it, as a wire can.
        let _ = super::enqueue_local_packet(whole, ip.link, pass);
    }
}

/// Learn the path MTU from `quote`, a Packet Too Big report on a packet of
/// this host's (RFC 8201 section 4). TCP's connection checks its own first.
/// Sockets are told of the MTU that is now used.
fn learn_path_mtu(quote: &mut Quote) -> bool {
    let packet_len = u16::try_from(quote.total).unwrap_or(u16::MAX);
    let next_hop_mtu = u16::try_from(quote.cause.mtu).unwrap_or(u16::MAX);
    let Some((src_port, dst_port, sequence)) = quote.tcp() else {
        if let Some(mtu) = super::learn_path_mtu(quote.dst, packet_len, next_hop_mtu) {
            quote.cause.mtu = mtu.into();
        }
        return true;
    };
    let (src, dst) = (quote.src.into(), quote.dst.into());
    let report = TcpMtuQuote { src, dst, src_port, dst_port, sequence, packet_len, next_hop_mtu };
    let accepted = usize::from(next_hop_mtu) >= ipv6::MIN_MTU
        && next_hop_mtu < packet_len
        && tcp::handle_path_mtu(report);
    if accepted {
        super::lower_path_mtu(dst, next_hop_mtu);
    }
    accepted
}

fn handle_icmp(ip: &Ipv6Packet, message: &[u8], fragment: bool) -> Handled {
    if !icmpv6::intact(ip, message) {
        counters::count6(Mib::IcmpInMsgs);
        counters::count6(Mib::IcmpInErrors);
        if message.len() >= icmpv6::MESSAGE_HEADER {
            counters::count6(Mib::IcmpInCsumErrors);
        }
        return Handled::Done;
    }
    // The sockets it is for, before anything is done with it (`icmp::Watchers`):
    // the raw ones, and the one with its identifier or that of what it quotes.
    let ident = match message[0] {
        icmpv6::ECHO_REPLY => Some(icmpv6::echo_ident(message)),
        _ => Quote::of(message).and_then(|quote| quote.echo_ident()),
    };
    let Some(watchers) = Watchers::of(ident) else {
        return Handled::Retry;
    };
    let handled = handle_intact(ip, message, fragment, &watchers);
    if handled == Handled::Done {
        counters::icmp6_received(message[0]);
        watchers.deliver(ip, ipv6::ICMPV6, message);
    }
    handled
}

/// Do what `message` asks of this host. Its sockets get it afterwards.
fn handle_intact(ip: &Ipv6Packet, message: &[u8], fragment: bool, watchers: &Watchers) -> Handled {
    match message[0] {
        // Neighbor discovery is the wire's, and not in fragments (RFC 6980).
        kind @ (router6::ROUTER_SOLICITATION
        | router6::ROUTER_ADVERTISEMENT
        | ndisc::NEIGHBOR_SOLICITATION
        | ndisc::NEIGHBOR_ADVERTISEMENT
        | icmpv6::REDIRECT
        | mld::QUERY
        | mld::REPORT) => {
            if ip.link != Link::Loopback && !fragment {
                discover(ip, kind, message);
            }
        }
        icmpv6::ECHO_REQUEST => answer_echo(ip, message),
        icmpv6::ECHO_REPLY => {}
        _ => {
            // An error goes to the source of the packet it quotes, which was
            // one of this host's addresses if a socket here sent it.
            let ours = |quote: &Quote| quote.src == ip.dst && !ipv6::is_multicast(&ip.dst);
            if let Some(mut quote) = Quote::of(message).filter(ours) {
                let shorter = quote.cause.kind == icmpv6::PACKET_TOO_BIG && learn_path_mtu(&mut quote);
                // Each socket that asked is told of a path, whoever sent the
                // packet (RFC 3542 section 11.3).
                let tell = |port| {
                    if shorter {
                        paths6::tell((quote.dst.into(), port), path_mtu(Some(&quote.src), &quote.dst, None, Fit::CUT));
                    }
                };
                if let Some((local_port, remote_port, seq)) = quote.tcp() {
                    if quote.cause.kind == icmpv6::DESTINATION_UNREACHABLE {
                        let (local_ip, remote_ip) = (quote.src.into(), quote.dst.into());
                        let id = tcp::ConnectionId { local_ip, local_port, remote_ip, remote_port };
                        tcp::handle_unreachable(&id, seq, quote.cause.errno);
                    }
                    watchers.report(ip, &quote);
                    tell(remote_port);
                    return Handled::Done;
                }
                if quote.next == ipv6::UDP {
                    let handled = udp::udp_icmp6_error(ip, &quote);
                    // What comes again is told of then.
                    if handled == Handled::Done {
                        watchers.report(ip, &quote);
                        tell(quote.udp().map_or(0, |(_, port, _)| port));
                    }
                    return handled;
                }
                watchers.report(ip, &quote);
                tell(0);
            }
        }
    }
    Handled::Done
}

/// Handle `message`, of neighbor discovery's `kind` or about groups. A host
/// does nothing with a router's solicitation.
fn discover(ip: &Ipv6Packet, kind: u8, message: &[u8]) {
    let (now, random, mtu) = (now_ms(), random(), link_mtu(ip.link));
    let answer = with_link(ip.link, |nd| {
        match kind {
            _ if nd.is_bare() => {}
            ndisc::NEIGHBOR_SOLICITATION => {
                return nd.solicited(ip, message, now, |target| super::proxies::answers6(ip.link, target));
            }
            ndisc::NEIGHBOR_ADVERTISEMENT => nd.advertised(ip, message, now),
            router6::ROUTER_SOLICITATION => {}
            router6::ROUTER_ADVERTISEMENT => nd.router_advertised(ip, message, now, random),
            icmpv6::REDIRECT => nd.redirected(ip, message, now),
            _ => nd.groups_mut().received(ip, message, now),
        }
        None
    });
    if let Some(answer) = answer.flatten() {
        carry_out(ip.link, answer);
    }
    if link_mtu(ip.link) < mtu {
        tcp::limit_mss(ip.link, super::config().mtu_by(ip.link));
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
        source_to(&ip.src, Some(ip.link))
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
    let _ = output(&src, &ip.src, ipv6::ICMPV6, answering(ip), &reply, Sender::Host(None));
}

/// Tell `ip`'s sender that this host could not process it, unless it went to a
/// group (RFC 4443 section 2.4(e)).
pub fn complain(ip: &Ipv6Packet, kind: (u8, u8), word: u32) {
    if !ipv6::is_multicast(&ip.dst) {
        answer_error(ip, kind, word);
    }
}

/// Answer `ip` with the ICMPv6 error of type and code `kind`, unless it may not
/// be answered with one.
fn answer_error(ip: &Ipv6Packet, kind: (u8, u8), word: u32) {
    if ip.draws_errors() {
        send_error(ip, kind, word);
    }
}

/// Send the error of type and code `kind` about `ip` to its sender, from the
/// address it was sent to.
fn send_error(ip: &Ipv6Packet, kind: (u8, u8), word: u32) {
    if let Some(from) = answers_from(ip) {
        send_error_from(ip, &from, kind, word, Sender::Host(None));
    }
}

/// Tell `ip`'s sender, from this host's address `from`, what became of `ip`, which
/// is not to this host or not let through.
pub fn tell(ip: &Ipv6Packet, from: &Addr, kind: (u8, u8), word: u32, sender: Sender) {
    if ip.draws_errors() && ip.src != ipv6::UNSPECIFIED {
        send_error_from(ip, from, kind, word, sender);
    }
}

/// At most one per `ERROR_INTERVAL_MS` goes over the wire.
fn send_error_from(ip: &Ipv6Packet, from: &Addr, kind: (u8, u8), word: u32, sender: Sender) {
    if ip.link != Link::Loopback {
        let (last, now) = (LAST_ERROR_MS.load(Ordering::Relaxed), now_ms());
        let due = now >= last.saturating_add(ERROR_INTERVAL_MS);
        if !due || LAST_ERROR_MS.compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed).is_err() {
            return;
        }
    }
    if let Ok(error) = icmpv6::error(from, &ip.src, kind, word, ip.bytes) {
        let _ = output(from, &ip.src, ipv6::ICMPV6, answering(ip), &error, sender);
    }
}

/// Change what the neighbor discovery of `link` holds by hand, and do what follows
/// from it.
fn change<R>(link: Link, f: impl FnOnce(&mut Ndisc, u64) -> Result<R, i32>) -> Result<R, i32> {
    let now = now_ms();
    let result = with_link(link, |nd| f(nd, now)).ok_or(ENODEV)??;
    pump();
    Ok(result)
}

/// Set an address of `link`'s by hand.
pub fn set_address(link: Link, new: &own6::Manual, mode: own6::Mode) -> Result<(), i32> {
    let random = random();
    if link == Link::Loopback {
        // Nobody else is there to have it, so it is there at once, as one that was checked.
        let now = own6::Manual { checked: false, ..*new };
        with_inner(|all| {
            let set = all.set(&now, mode, now_ms(), own6::FOREVER, [0; 6]);
            all.iter_mut().filter(|own| own.addr == new.addr).for_each(|own| own.checked = new.checked);
            set
        })?;
        pump();
        return Ok(());
    }
    change(link, |nd, now| nd.set_address(new, mode, now, random))
}

/// Take an address of `link`'s away, and the routes from it when it is this host's no
/// more.
pub fn remove_address(link: Link, addr: &Addr, prefix: u8) -> Result<(), i32> {
    if link == Link::Loopback {
        with_inner(|own| own.remove(addr, prefix))?;
    } else {
        change(link, |nd, now| nd.remove_address(addr, prefix, now))?;
    }
    if link_of(addr).is_none() {
        links().for_each(|link| _ = with_link(link, |nd| nd.forget_source(addr)));
    }
    pump();
    Ok(())
}

/// Set a route through `link` by hand.
pub fn set_route(link: Link, route: router6::Route, mode: own6::Mode) -> Result<(), i32> {
    change(link, |nd, now| nd.set_route(route, mode, now))
}

/// Take away a route through `link`, or without one the first of any.
pub fn remove_route(link: Option<Link>, which: &router6::Which) -> Result<(), i32> {
    if let Some(link) = link {
        return change(link, |nd, now| nd.remove_route(which, now));
    }
    let mut result = change(Link::FIRST, |nd, now| nd.remove_route(which, now));
    for link in links().filter(|link| *link != Link::FIRST) {
        if result.is_ok() {
            break;
        }
        // What the first port says of it stands when no other has it.
        result = change(link, |nd, now| nd.remove_route(which, now)).or(result);
    }
    result
}

/// Set a neighbor of `link`'s by hand, in one of `ndisc`'s states.
pub fn set_neighbor(link: Link, addr: &Addr, mac: [u8; 6], state: u16, mode: own6::Mode) -> Result<(), i32> {
    change(link, |nd, now| nd.set_neighbor(addr, mac, state, mode, now))
}

pub fn remove_neighbor(link: Link, addr: &Addr) -> Result<(), i32> {
    change(link, |nd, _| if nd.remove_neighbor(addr) { Ok(()) } else { Err(ENOENT) })
}

/// The neighbors of `link`.
pub fn neighbors(link: Link) -> Result<Vec<ndisc::Listed>, i32> {
    let now = now_ms();
    let copy = |list: &mut Vec<ndisc::Listed>, nd: &mut Ndisc| {
        let count = nd.neighbors(now).count();
        if count <= list.capacity() {
            list.extend(nd.neighbors(now));
        }
        count
    };
    super::neighbors::list(|list| with_link(link, |nd| copy(list, nd)).unwrap_or(0)).map_err(|_| ENOMEM)
}

/// The neighbor `addr` of `link`.
pub fn neighbor(link: Link, addr: &Addr) -> Option<ndisc::Listed> {
    let now = now_ms();
    with_link(link, |nd| nd.neighbor(addr, now))?
}

/// The interface a packet to the unicast address `dst` leaves by, `by` if that is
/// chosen, and the neighbor there that it goes to.
pub fn next_hop(dst: &Addr, by: Option<Link>) -> Option<(Link, Addr)> {
    let now = now_ms();
    let link = way(None, dst, by);
    with_link(link, |nd| nd.next_hop(dst, now)).flatten().map(|hop| (link, hop))
}

/// What becomes of temporary addresses (RFC 8981).
pub fn temporary() -> Temporary {
    setting(|nd| nd.temporary())
}

pub fn set_temporary(temporary: Temporary) {
    with_ports(|nd| nd.set_temporary(temporary));
    pump();
}

/// What the ports do with a router's advertisement.
pub fn trust() -> Trust {
    setting(|nd| nd.trust())
}

pub fn set_trust(change: impl Fn(&mut Trust)) {
    let now = now_ms();
    with_ports(|nd| {
        let mut trust = nd.trust();
        change(&mut trust);
        nd.set_trust(trust, now);
    });
    pump();
}

/// The interfaces forward IPv6 from now on, or they do not.
pub fn set_router(router: bool) {
    let now = now_ms();
    links().for_each(|link| {
        with_link(link, |nd| nd.set_router(router, now));
    });
    pump();
}

/// `link` was taken down, and what was set by hand on it is gone.
pub fn forget_set(link: Link) {
    with_link(link, Ndisc::forget_set);
}

/// Whose a route is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// The way to other hosts.
    Unicast,
    /// To an address of this host's own.
    Local,
    /// To the groups.
    Multicast,
}

/// A route as this host's lists have it.
#[derive(Clone, Copy, Debug)]
pub struct ListedRoute {
    pub kind: Kind,
    pub link: Link,
    /// RFC 4191's: 1 is high, 0 medium, and -1 low.
    pub preference: i8,
    pub route: Route,
}

/// This host's routes: the ways on the link, the ones set by hand, the routers,
/// and its own addresses.
pub fn list_routes(loopback_up: bool) -> Result<Vec<ListedRoute>, i32> {
    let mut list = Vec::new();
    if loopback_up {
        let to = (ipv6::LOOPBACK, 128, router6::BY_KERNEL, own6::FOREVER);
        let own = listed(Link::Loopback, to);
        list.try_reserve(1).map_err(|_| ENOMEM)?;
        list.push(ListedRoute { kind: Kind::Local, route: Route { metric: 0, ..own.route }, ..own });
        list.try_reserve(2 * ADDRESSES).map_err(|_| ENOMEM)?;
        for addr in self::own(Link::Loopback).into_iter().flatten().map(|own| own.addr) {
            let direct = listed(Link::Loopback, (addr, 128, router6::BY_KERNEL, own6::FOREVER));
            list.push(direct);
            list.push(ListedRoute { kind: Kind::Local, route: Route { metric: 0, ..direct.route }, ..direct });
        }
    }
    links().try_for_each(|link| list_routes_of(link, &mut list))?;
    Ok(list)
}

/// A route on `link` itself, as a list has it, to `dst` under so many bits, from a
/// protocol, and until a time.
fn listed(link: Link, (dst, len, protocol, until): (Addr, u8, u8, u64)) -> ListedRoute {
    let (to, metric) = (Hop::Link, router6::LINK_METRIC);
    let route = Route { dst, len, to, metric, protocol, until, on_link: false, source: None, mtu: 0 };
    ListedRoute { kind: Kind::Unicast, link, preference: 0, route }
}

fn list_routes_of(link: Link, list: &mut Vec<ListedRoute>) -> Result<(), i32> {
    const MOST: usize = 2 + router6::PREFIXES + router6::MANUAL + router6::ROUTERS + 2 * ADDRESSES;
    // Before the lock, under which nothing grows.
    list.try_reserve(MOST).map_err(|_| ENOMEM)?;
    let now = now_ms();
    let on_link = |dst: Addr, len: u8, protocol: u8, until: u64| listed(link, (dst, len, protocol, until));
    let direct = |dst: Addr, len: u8| on_link(dst, len, router6::BY_KERNEL, own6::FOREVER);
    let local = |addr: Addr| {
        let direct = direct(addr, 128);
        ListedRoute { kind: Kind::Local, route: Route { metric: 0, ..direct.route }, ..direct }
    };
    let on = is_on(link);
    with_link(link, |nd| {
        let (table, own) = (nd.routes(), nd.own());
        list.extend(table.prefixes(now).map(|told| on_link(told.addr, told.len, router6::BY_ROUTER, told.until)));
        list.extend(own.connecting().map(|(prefix, len)| direct(prefix, len)));
        if on {
            let link_local = [0xfe, 0x80, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
            list.push(direct(link_local, own6::PREFIX));
        }
        list.extend(table.manual(now).map(|route| {
            let link = if route.to == Hop::Refused { Link::Loopback } else { link };
            ListedRoute { kind: Kind::Unicast, link, preference: 0, route: *route }
        }));
        list.extend(table.routers(now).map(|router| {
            let (to, metric) = (Hop::Via(router.addr), router6::ROUTER_METRIC);
            let told = on_link(ipv6::UNSPECIFIED, 0, router6::BY_ROUTER, router.until);
            ListedRoute { route: Route { to, metric, ..told.route }, preference: router.preference, ..told }
        }));
        let usable = own.iter().filter(|own| own.status == Status::Valid);
        list.extend(usable.map(|own| local(own.addr)));
        if on {
            let groups = [0xff, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
            list.push(ListedRoute { kind: Kind::Multicast, ..direct(groups, 8) });
        }
    });
    Ok(())
}

/// /proc/net/ipv6_route, for interfaces with these names.
pub fn ipv6_route(names: &interface::Names, loopback_up: bool) -> Result<String, i32> {
    use config_rows::*;
    let mut out = String::new();
    for ListedRoute { kind, link, route, .. } in list_routes(loopback_up)? {
        let told = route.protocol == router6::BY_ROUTER;
        let via = if let Hop::Via(via) = route.to { via } else { ipv6::UNSPECIFIED };
        let flags = [
            (true, RTF6_UP),
            (matches!(route.to, Hop::Via(_)), RTF6_GATEWAY),
            (route.to == Hop::Refused, RTF6_REJECT | RTF6_NONEXTHOP),
            (told, RTF6_ADDRCONF),
            (told && route.len == 0, RTF6_DEFAULT),
            (route.until != own6::FOREVER, RTF6_EXPIRES),
            (kind == Kind::Local, RTF6_NONEXTHOP | RTF6_LOCAL),
        ];
        let flags = flags.iter().filter(|(on, _)| *on).fold(0, |all, (_, flag)| all | flag);
        let row = Route6 { dst: route.dst, len: route.len, via, metric: route.metric, flags };
        ipv6_route_row(&mut out, &row, names.text(link))?;
    }
    Ok(out)
}

/// rtnetlink(7)'s flags of an address: IFA_F_PERMANENT and the
/// rest, of which if_inet6 has the first eight.
pub fn address_flags(own: &Own, now: u64) -> u32 {
    use config_rows::*;
    let is = |on: bool, flag: u8| if on { u32::from(flag) } else { 0 };
    is(own.valid_until == own6::FOREVER, IFA_F_PERMANENT)
        | is(own.deprecated(now), IFA_F_DEPRECATED)
        | is(matches!(own.origin, own6::Origin::Temporary { .. }), IFA_F_TEMPORARY)
        | is(!own.checked, IFA_F_NODAD)
        | is(own.status != Status::Valid, IFA_F_TENTATIVE)
        | is(own.status == Status::Duplicate, IFA_F_DADFAILED)
}

/// /proc/net/if_inet6 (proc_pid_net(5)), for interfaces with these names.
pub fn if_inet6(names: &interface::Names, loopback_up: bool) -> Result<String, i32> {
    let mut out = String::new();
    if loopback_up {
        config_rows::if_inet6_row(&mut out, &Inet6Row {
            addr: ipv6::LOOPBACK,
            index: Link::Loopback.index(),
            prefix: 128,
            scope: config_rows::SCOPE_HOST,
            flags: config_rows::IFA_F_PERMANENT,
            device: names.text(Link::Loopback),
        })?;
    }
    let now = now_ms();
    for (link, own) in [Link::Loopback].into_iter().chain(links()).flat_map(|link| own(link).into_iter().flatten().map(move |own| (link, own))) {
        config_rows::if_inet6_row(&mut out, &Inet6Row {
            addr: own.addr,
            index: link.index(),
            prefix: own.prefix,
            scope: match own.addr {
                addr if ipv6::is_link_local(&addr) => config_rows::SCOPE_LINK,
                addr if own6::is_site_local(&addr) => config_rows::SCOPE_SITE,
                _ => config_rows::SCOPE_GLOBAL,
            },
            flags: address_flags(&own, now) as u8,
            device: names.text(link),
        })?;
    }
    Ok(out)
}
