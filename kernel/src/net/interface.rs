//! The interface table: `lo`, a port of a network card each (`eth0`, `eth1`, and so
//! on), the bond of several of those (`bond_table.rs`), and the tunnel devices
//! (`tunnel_table.rs`), their IPv4 addresses, and the
//! IPv4 routes through them. Pure state. `net/mod.rs` holds the one table behind
//! its lock, `netdevice` applies the netdevice(7) and route(8) requests to it,
//! and `config_rows` prints it.
//!
//! `NetConfig::way` alone says by which interface, from which address, and to which
//! neighbor a packet leaves. Two ports can be in one network, or each have a default
//! route. The first that got its route keeps it: another's goes behind. A port without
//! a link does not count while one with a link leads to the destination, and what is
//! from a port's own address leaves by that port if it leads there as well as the best
//! does (RFC 1122 section 3.3.4.2, the strong model). With one port none of this makes
//! a difference.
//!
//! What the sender wishes of the way is a `Wish`. A socket makes it, once, and it goes
//! with the datagram or the connection down to the driver, beside the source and the
//! destination that the header has: each look-up on the way, for the size of a segment
//! too or after a translation, is made with that one.
//!
//! Errors are the errnos Linux returned for the same request, observed in a
//! container and recorded in `tools/net-host-tests/src/interface_checks.rs`.

use crate::syscall::errno::{
    EADDRNOTAVAIL, EBUSY, EDOM, EEXIST, EINVAL, ENETDOWN, ENETUNREACH, ENOBUFS, ENODEV, ENOENT,
    EOPNOTSUPP, ESRCH,
};

#[path = "bond_table.rs"]
mod bond_table;
#[path = "rule_table.rs"]
mod rule_table;
#[path = "tunnel_table.rs"]
mod tunnel_table;
pub use rule_table::{Rule, WhichRule, LOCAL, MAIN};
use rule_table::{RuleNow, MAX_RULES};
pub use tunnel_table::*;

/// netdevice(7): the size of `ifr_name`, its terminating NUL included.
pub const IFNAMSIZ: usize = 16;
pub type Name = [u8; IFNAMSIZ];

/// The ports of network cards there can be.
pub const CARDS: usize = 4;
/// Those, and behind the last one that there is the bond, which is a port to all that
/// uses one.
pub const MAX_PORTS: usize = CARDS + 1;
/// `lo`, each card's own address, and six more. The bond has that of its ports.
pub const MAX_ADDRESSES: usize = 7 + CARDS;
/// 14 set by hand or for aliases, and each card's own.
pub const MAX_ROUTES: usize = 14 + LEASE_ROUTES * CARDS;
/// Link-layer multicast addresses a port keeps; SIOCADDMULTI past them is ENOBUFS.
pub const MAX_MULTICAST: usize = 16;
/// Routes a DHCP lease can bring beside its default route.
pub const LEASE_EXTRA_ROUTES: usize = 4;
/// Route slots that routes added by hand and aliases leave free for each port, for
/// the route to the network of its own address and a DHCP lease's routes.
const LEASE_ROUTES: usize = 2 + LEASE_EXTRA_ROUTES;
/// How far behind the other ports' default routes a further one goes.
const BEHIND: u32 = 100;

/// The smallest interface MTU: the datagram RFC 791 requires an internet
/// module to forward unfragmented.
pub const MIN_MTU: u32 = 68;
pub const MAX_MTU: u32 = super::ethernet::ETHERNET_MTU as u32;
/// `lo`'s MTU until somebody sets another, as Linux has it.
pub const LOOPBACK_MTU: u32 = 65536;
/// `lo` takes any that ifr_mtu holds, as on Linux. Below `MIN_MTU` it has no
/// IPv4 address, and below IPv6's least MTU no `::1`: what a smaller one took
/// comes back when `lo` goes down and up. Far below what anybody sets, a long
/// datagram can need more fragments than its receiver puts together, and a
/// connection from before does not learn the MTU when its address comes back.
const LOOPBACK_MOST: u32 = i32::MAX as u32;

// route(8) and the rt_flags word of /proc/net/route.
pub const RTF_UP: u16 = 0x0001;
pub const RTF_GATEWAY: u16 = 0x0002;
pub const RTF_HOST: u16 = 0x0004;
pub const RTF_MTU: u16 = 0x0040;
pub const RTF_WINDOW: u16 = 0x0080;
pub const RTF_IRTT: u16 = 0x0100;
pub const RTF_REJECT: u16 = 0x0200;

const ANY: [u8; 4] = [0; 4];
const ALL_ONES: [u8; 4] = [255; 4];
/// Every host of `lo`'s network, which is this one (RFC 1122 section 3.2.1.3).
const LOOPBACK_BROADCAST: [u8; 4] = [127, 255, 255, 255];
const LOCALHOST: [u8; 4] = [127, 0, 0, 1];

/// rtnetlink(7)'s scopes: how far from this host an address is good for.
pub const SCOPE_GLOBAL: u8 = 0;
pub const SCOPE_LINK: u8 = 253;
pub const SCOPE_HOST: u8 = 254;
/// A time that an address has no end at.
pub const NEVER: u64 = u64::MAX;

/// A network interface.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Link {
    Loopback,
    /// This port of the machine's network cards, counted from 0. The number behind the
    /// last is the bond's.
    Ethernet(u8),
    /// The tunnel device with this index.
    Tunnel(u16),
}

impl Link {
    /// The first port, which there always is.
    pub const FIRST: Link = Link::Ethernet(0);

    /// netdevice(7)'s interface index, which a rename keeps.
    pub const fn index(self) -> i32 {
        match self {
            Link::Loopback => 1,
            Link::Ethernet(port) => 2 + port as i32,
            Link::Tunnel(index) => index as i32,
        }
    }

    /// The number of a card's port.
    pub fn port(self) -> Option<usize> {
        if let Link::Ethernet(port) = self { Some(usize::from(port)) } else { None }
    }

    pub fn is_port(self) -> bool {
        self.port().is_some()
    }
}

/// The interfaces' names. `lo` and the ports have theirs at each boot, and a tunnel
/// device has what it was made with; SIOCSIFNAME changes one (netdevice(7)).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Names {
    loopback: Name,
    ethernet: [Name; MAX_PORTS],
    /// The ports there are.
    ports: u8,
    tunnels: List<(u16, Name), MAX_TUNNELS>,
}

impl Names {
    pub const DEFAULT: Names = Names {
        loopback: name("lo"),
        ethernet: [name("eth0"), name("eth1"), name("eth2"), name("eth3"), [0; IFNAMSIZ]],
        ports: 1,
        tunnels: List::new((0, [0; IFNAMSIZ])),
    };

    /// The interfaces there are, in the order of their indexes.
    pub fn links(&self) -> impl Iterator<Item = Link> + Clone + '_ {
        let tunnels = self.tunnels.as_slice().iter().map(|(index, _)| Link::Tunnel(*index));
        core::iter::once(Link::Loopback).chain(self.ports()).chain(tunnels)
    }

    /// Those of them that are a card's ports. There is always one, whether a card is
    /// there or not (`netdevice::present`).
    pub fn ports(&self) -> impl Iterator<Item = Link> + Clone {
        (0..self.ports).map(Link::Ethernet)
    }

    /// The interface with this index.
    pub fn link(&self, index: i32) -> Option<Link> {
        self.links().find(|link| link.index() == index)
    }

    /// Empty for a tunnel device that is gone.
    pub fn get(&self, link: Link) -> &Name {
        const NOBODY: &Name = &[0; IFNAMSIZ];
        match link {
            Link::Loopback => &self.loopback,
            Link::Ethernet(port) => self.ethernet.get(usize::from(port)).unwrap_or(NOBODY),
            Link::Tunnel(index) => {
                let named = self.tunnels.as_slice().iter().find(|(other, _)| *other == index);
                named.map_or(NOBODY, |(_, name)| name)
            }
        }
    }

    fn set(&mut self, link: Link, name: Name) {
        match link {
            Link::Loopback => self.loopback = name,
            Link::Ethernet(port) => {
                if let Some(old) = self.ethernet.get_mut(usize::from(port)) {
                    *old = name;
                }
            }
            Link::Tunnel(index) => {
                for (_, old) in self.tunnels.as_mut_slice().iter_mut().filter(|(other, _)| *other == index) {
                    *old = name;
                }
            }
        }
    }

    /// The name as text; a byte that is not UTF-8 shows as `?`.
    pub fn text(&self, link: Link) -> &str {
        core::str::from_utf8(text(self.get(link))).unwrap_or("?")
    }

    /// The interface `name` names, by itself or through a label such as
    /// `eth0:1`. ENODEV for any other name.
    pub fn of(&self, name: &Name) -> Result<Link, i32> {
        let base = text(name).split(|&byte| byte == b':').next().unwrap_or(&[]);
        self.links()
            .find(|link| text(self.get(*link)) == base)
            .ok_or(ENODEV)
    }

    /// The interface `name` names by itself, not through a label.
    pub fn exactly(&self, name: &Name) -> Result<Link, i32> {
        self.links()
            .find(|link| text(self.get(*link)) == text(name))
            .ok_or(ENODEV)
    }

    /// The interface whose name is `bytes`, as SO_BINDTODEVICE gives one.
    pub fn named(&self, bytes: &[u8]) -> Option<Link> {
        self.links().find(|link| text(self.get(*link)) == bytes)
    }
}

/// Whether `new`, an `ifr_newname` field, may name an interface. As Linux
/// answered (`interface_checks.rs`): not empty, `.`, or `..`, and without `/`,
/// `:`, or white space, which would make it a path or a label. A field with
/// no NUL holds no name. `%`, which Linux expands to a number, is refused
/// here, where only a new tunnel device's is expanded (`tunnel_table.rs`).
fn valid_name(new: &Name) -> bool {
    let name = text(new);
    new.contains(&0)
        && !matches!(name, b"" | b"." | b"..")
        && !name.iter().any(|&byte| matches!(byte, b'/' | b':' | b'%') || byte.is_ascii_whitespace())
}

/// `text` as an interface name field: NUL-padded, its last byte a NUL.
pub const fn name(text: &str) -> Name {
    let bytes = text.as_bytes();
    let mut name = [0; IFNAMSIZ];
    let mut at = 0;
    while at < bytes.len() && at < IFNAMSIZ - 1 {
        name[at] = bytes[at];
        at += 1;
    }
    name
}

/// The bytes of `name` before its first NUL; its last byte counts as one.
pub fn text(name: &Name) -> &[u8] {
    let end = name.iter().position(|&byte| byte == 0).unwrap_or(IFNAMSIZ - 1);
    &name[..end.min(IFNAMSIZ - 1)]
}

/// The label with everything after its first NUL cleared, so labels compare.
fn label(name: &Name) -> Name {
    let mut label = [0; IFNAMSIZ];
    let text = text(name);
    label[..text.len()].copy_from_slice(text);
    label
}

/// A fixed-capacity ordered list, so changing the table does not allocate.
#[derive(Clone, Copy, Debug)]
pub struct List<T: Copy, const N: usize> {
    items: [T; N],
    len: u8,
}

impl<T: Copy + PartialEq, const N: usize> PartialEq for List<T, N> {
    fn eq(&self, other: &Self) -> bool {
        self.as_slice() == other.as_slice()
    }
}

impl<T: Copy + Eq, const N: usize> Eq for List<T, N> {}

impl<T: Copy, const N: usize> List<T, N> {
    const fn new(fill: T) -> Self {
        const { assert!(N <= u8::MAX as usize) };
        Self { items: [fill; N], len: 0 }
    }

    fn len(&self) -> usize {
        self.len.into()
    }

    pub fn as_slice(&self) -> &[T] {
        &self.items[..self.len()]
    }

    fn as_mut_slice(&mut self) -> &mut [T] {
        let len = self.len();
        &mut self.items[..len]
    }

    /// Put `item` at `at`, ahead of what is there. ENOBUFS when the list is full.
    fn place(&mut self, at: usize, item: T) -> Result<(), i32> {
        let len = self.len();
        if len >= N {
            return Err(ENOBUFS);
        }
        self.items.copy_within(at..len, at + 1);
        self.items[at] = item;
        self.len += 1;
        Ok(())
    }

    fn remove(&mut self, at: usize) -> T {
        let (item, len) = (self.items[at], self.len());
        self.items.copy_within(at + 1..len, at);
        self.len -= 1;
        item
    }

    fn retain(&mut self, mut keep: impl FnMut(&T) -> bool) {
        let mut kept = 0;
        for at in 0..self.len() {
            let item = self.items[at];
            if keep(&item) {
                self.items[kept] = item;
                kept += 1;
            }
        }
        self.len = kept as u8;
    }
}

/// One IPv4 address of an interface.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Address {
    pub link: Link,
    /// The interface's name, or an alias such as `eth0:1`.
    pub label: Name,
    pub ip: [u8; 4],
    /// The other end's address, whose network it is: `ip` without one.
    pub peer: [u8; 4],
    pub mask: [u8; 4],
    /// 0.0.0.0 when the interface or the prefix has no broadcast address.
    pub broadcast: [u8; 4],
    /// One of no more than this host is no source for another.
    pub scope: u8,
    /// When it is no more to be a new source, and when it goes, in monotonic
    /// nanoseconds.
    pub preferred_until: u64,
    pub valid_until: u64,
    /// The first of those is over.
    deprecated: bool,
    /// Assigned by the DHCP lease, and gone when it expires.
    leased: bool,
    /// Set beside the interface's other addresses (`add_address`), with a label
    /// that others can have too. DHCP leaves it alone.
    added: bool,
}

impl Address {
    const LOOPBACK: Address = Address {
        link: Link::Loopback,
        label: name("lo"),
        ip: LOCALHOST,
        peer: LOCALHOST,
        mask: [255, 0, 0, 0],
        broadcast: ANY,
        scope: SCOPE_HOST,
        preferred_until: NEVER,
        valid_until: NEVER,
        deprecated: false,
        leased: false,
        added: false,
    };

    /// The scope that an address has without one said: 127.0.0.0/8 does not leave the
    /// host.
    fn first_scope(ip: [u8; 4]) -> u8 {
        if ip[0] == 127 { SCOPE_HOST } else { SCOPE_GLOBAL }
    }

    pub fn leased(&self) -> bool {
        self.leased
    }

    /// True for an interface's own address, as opposed to one added beside it
    /// and an alias's, whose label is the interface's name, a colon, and more.
    fn own(&self) -> bool {
        !self.added && !text(&self.label).contains(&b':')
    }

    /// Whether it is the one that its port has of itself, or DHCP gives it.
    fn is_ports(&self) -> bool {
        self.link.is_port() && self.own()
    }

    /// The network that its interface has a route to because of this address. The
    /// stack delivers `lo`'s itself, and a /32 without another end holds only the
    /// address.
    pub fn network(&self) -> Option<(Link, [u8; 4], [u8; 4])> {
        let alone = self.mask == ALL_ONES && self.peer == self.ip;
        let routed = self.link != Link::Loopback && self.peer != ANY && !alone;
        routed.then(|| (self.link, masked(self.peer, self.mask), self.mask))
    }

    /// Whether it can be the source of what a route of `link`'s sends on to other
    /// networks, or to the hosts of the link alone.
    fn reaches(&self, near: bool) -> bool {
        self.scope <= if near { SCOPE_LINK } else { SCOPE_GLOBAL }
    }

    /// When its next time is over.
    fn next_end(&self) -> u64 {
        if self.deprecated { self.valid_until } else { self.preferred_until.min(self.valid_until) }
    }

    /// How many of its bits are its network's.
    fn bits(&self) -> u8 {
        u32::from_be_bytes(self.mask).count_ones() as u8
    }

    /// What tells it from the others.
    fn place(&self) -> (Link, [u8; 4], [u8; 4], [u8; 4]) {
        (self.link, self.ip, self.peer, self.mask)
    }
}

/// One IPv4 route.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Route {
    pub dst: [u8; 4],
    pub mask: [u8; 4],
    /// 0.0.0.0 for a directly connected destination.
    pub gateway: [u8; 4],
    pub metric: u32,
    /// Absent in a route that refuses its destination (route(8) `reject`).
    pub link: Option<Link>,
    /// Who made it (rtnetlink(7)'s rtm_protocol).
    pub protocol: u8,
    /// Its gateway was taken for a neighbor though no route says so.
    pub on_link: bool,
    /// The table that it is in. What is no rtnetlink(7) request knows the main one alone.
    pub table: u32,
    /// The address that its flows are from, 0.0.0.0 for the one that fits.
    pub source: [u8; 4],
    /// The longest packet by it, 0 for the interface's.
    pub mtu: u32,
    leased: bool,
}

/// What `Route::protocol` is for the route to an address's own network, one
/// that a program set without saying more, and the DHCP lease's.
pub const BY_KERNEL: u8 = 2;
pub const BY_HAND: u8 = 3;
const BY_DHCP: u8 = 16;

impl Route {
    const EMPTY: Route = Route {
        dst: ANY,
        mask: ANY,
        gateway: ANY,
        metric: 0,
        link: None,
        protocol: BY_KERNEL,
        on_link: false,
        table: MAIN,
        source: ANY,
        mtu: 0,
        leased: false,
    };

    /// Whether it leads the same way as `other`, whoever made either.
    fn same_way(&self, other: &Self) -> bool {
        self.same_place(other)
            && (self.gateway, self.link, self.source, self.mtu) == (other.gateway, other.link, other.source, other.mtu)
    }

    fn same_place(&self, other: &Self) -> bool {
        (self.table, self.dst, self.mask, self.metric) == (other.table, other.dst, other.mask, other.metric)
    }

    /// The flags word /proc/net/route shows.
    pub fn flags(&self) -> u16 {
        let mut flags = RTF_UP;
        if self.gateway != ANY {
            flags |= RTF_GATEWAY;
        }
        if self.mask == ALL_ONES {
            flags |= RTF_HOST;
        }
        if self.link.is_none() {
            flags |= RTF_REJECT;
        }
        flags
    }

    /// The main table first, and within each longer prefixes first, then lower metrics.
    fn rank(&self) -> (bool, u32, u32, u32) {
        (self.table != MAIN, self.table, 32 - u32::from_be_bytes(self.mask).count_ones(), self.metric)
    }
}

/// An address packets are accepted for, and its subnet's broadcast address.
#[derive(Clone, Copy, Debug)]
struct Local {
    link: Link,
    ip: [u8; 4],
    /// How many bits of it count: those of its network on `lo`, all of whose hosts this
    /// one is.
    bits: u8,
    /// It is for this host alone.
    inner: bool,
    broadcast: [u8; 4],
}

impl Local {
    fn is(&self, addr: [u8; 4]) -> bool {
        leads((self.ip, self.bits), addr)
    }
}

/// Whether the first bits of `addr` are those of `net`.
fn leads((net, bits): ([u8; 4], u8), addr: [u8; 4]) -> bool {
    let differs = u32::from_be_bytes(net) ^ u32::from_be_bytes(addr);
    u64::from(differs) >> (32 - bits) == 0
}

/// A route as output uses it, without padding since there are many in each copy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(packed)]
struct Hop {
    dst: [u8; 4],
    /// How many bits of it count.
    bits: u8,
    gateway: [u8; 4],
    /// The address a new flow through this route is sent from.
    source: [u8; 4],
    /// The longest packet by it, 0 for the interface's.
    mtu: u16,
    link: Option<Link>,
    table: u32,
}

impl Hop {
    fn leads_to(&self, dst: [u8; 4]) -> bool {
        leads((self.dst, self.bits), dst)
    }

    fn link(&self) -> Option<Link> {
        self.link
    }

    /// Whether the destination is on the interface's own network.
    fn is_near(&self) -> bool {
        self.gateway == ANY
    }
}

/// What the sender of a packet wishes of its way.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Wish {
    /// The interface that it leaves by: the one that its socket is bound to or that the
    /// send names, or the zone of an IPv6 address.
    pub by: Option<Link>,
    /// Only to a host that no router leads to (MSG_DONTROUTE).
    pub near: bool,
    /// Its source need not be this host's (IP_TRANSPARENT).
    pub foreign: bool,
    /// The mark that the rules see (SO_MARK).
    pub mark: u32,
}

/// The interface that another host's packet came by, and where it is from.
pub type Came = (Link, [u8; 4]);

impl From<Option<Link>> for Wish {
    fn from(by: Option<Link>) -> Self {
        Self { by, ..Self::default() }
    }
}

impl From<Link> for Wish {
    fn from(by: Link) -> Self {
        Some(by).into()
    }
}

/// Whom a packet goes to on the interface of its way.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Toward {
    /// This host itself.
    Here,
    /// Each host of the link.
    All,
    /// The hosts of the link that are in the group.
    Group,
    /// This neighbor: the destination, or a router.
    Next([u8; 4]),
}

/// How a packet leaves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Way {
    pub link: Link,
    /// The address it is from: the one that the sender has, or else the one to take.
    pub source: [u8; 4],
    pub toward: Toward,
    /// The longest packet that its route takes, 0 for the interface's.
    pub mtu: u16,
    /// The table of that.
    pub table: u32,
}

impl Way {
    /// Whether a packet to `dst` gets there without a router.
    pub fn is_near(&self, dst: [u8; 4]) -> bool {
        !matches!(self.toward, Toward::Next(hop) if hop != dst)
    }
}

/// What the packet paths need of a tunnel device.
#[derive(Clone, Copy, Debug)]
pub struct TunnelNow {
    pub index: u16,
    pub kind: Kind,
    pub mac: [u8; 6],
    pub mtu: u16,
}

/// What the packet paths need of a card's port.
#[derive(Clone, Copy, Debug)]
struct PortNow {
    up: bool,
    linked: bool,
    /// It belongs to the bond, which speaks for it.
    bonded: bool,
    mtu: u16,
}

/// What the packet paths need of the table.
#[derive(Clone, Copy, Debug)]
pub struct NetConfig {
    /// The first address of a card's port; 0.0.0.0 until one has any.
    pub ip_addr: [u8; 4],
    /// The default route's gateway; 0.0.0.0 without a default route.
    pub gateway: [u8; 4],
    ports: [PortNow; MAX_PORTS],
    /// How many of those there are.
    port_count: u8,
    /// `lo` is up.
    pub loopback_up: bool,
    /// `lo`'s MTU, and whether it has kept `::1` under it.
    pub loopback_mtu: u32,
    pub loopback6: bool,
    /// The tunnel devices that are up.
    tunnels: List<TunnelNow, MAX_TUNNELS>,
    locals: List<Local, MAX_ADDRESSES>,
    /// Ordered as a lookup tries them, the main table's first.
    hops: List<Hop, MAX_ROUTES>,
    main_hops: u8,
    /// Somebody's rules say where to look.
    ruled: bool,
    rules: List<RuleNow, MAX_RULES>,
}

impl NetConfig {
    const EMPTY: NetConfig = NetConfig {
        ip_addr: ANY,
        gateway: ANY,
        ports: [PortNow { up: true, linked: true, bonded: false, mtu: MAX_MTU as u16 }; MAX_PORTS],
        port_count: 1,
        loopback_up: true,
        loopback_mtu: LOOPBACK_MTU,
        loopback6: true,
        tunnels: List::new(TunnelNow { index: 0, kind: Kind::Tun, mac: [0; 6], mtu: 0 }),
        locals: List::new(Local { link: Link::Loopback, ip: ANY, bits: 32, inner: false, broadcast: ANY }),
        hops: List::new(Hop { dst: ANY, bits: 0, gateway: ANY, source: ANY, mtu: 0, link: None, table: MAIN }),
        main_hops: 0,
        ruled: false,
        rules: List::new(RuleNow::NONE),
    };

    /// Whether IPv4 goes over `lo`.
    pub fn loops(&self) -> bool {
        self.loopback_up && self.loopback_mtu >= MIN_MTU
    }

    /// Whether `lo` has `::1`.
    pub fn loops6(&self) -> bool {
        self.loopback_up && self.loopback6
    }

    /// The longest IPv4 packet over `lo`: its length has 16 bits.
    pub fn looped_mtu(&self) -> u16 {
        u16::try_from(self.loopback_mtu).unwrap_or(u16::MAX)
    }

    /// The MTU of `link`, 0 for a tunnel device that is not up.
    pub fn mtu_by(&self, link: Link) -> u16 {
        match link {
            Link::Loopback => self.looped_mtu(),
            Link::Ethernet(port) => self.port(port).map_or(0, |port| port.mtu),
            Link::Tunnel(index) => self.tunnel(index).map_or(0, |tunnel| tunnel.mtu),
        }
    }

    /// The longest packet that goes by `way`.
    pub fn mtu_of(&self, way: &Way) -> u16 {
        let link = self.mtu_by(way.link);
        if way.mtu == 0 { link } else { link.min(way.mtu) }
    }

    pub fn is_up(&self, link: Link) -> bool {
        match link {
            Link::Loopback => self.loopback_up,
            Link::Ethernet(port) => self.port(port).is_some_and(|port| port.up),
            Link::Tunnel(index) => self.tunnel(index).is_some(),
        }
    }

    fn port(&self, port: u8) -> Option<&PortNow> {
        self.ports[..usize::from(self.port_count)].get(usize::from(port))
    }

    /// The ports of the machine's cards that stand for themselves, and the bond of the
    /// others.
    pub fn ports(&self) -> impl Iterator<Item = Link> + Clone + '_ {
        (0..self.port_count).filter(|port| !self.ports[usize::from(*port)].bonded).map(Link::Ethernet)
    }

    /// Whether what is sent by `link` can arrive: a port needs a cable for that.
    fn is_linked(&self, link: Link) -> bool {
        if let Link::Ethernet(port) = link { self.port(port).is_some_and(|port| port.linked) } else { true }
    }

    /// The tunnel device with this index, while it is up.
    pub fn tunnel(&self, index: u16) -> Option<&TunnelNow> {
        self.tunnels.as_slice().iter().find(|tunnel| tunnel.index == index)
    }

    /// Whether `link` is a TUN that is up: it has one other end, and no neighbors to
    /// ask for.
    pub fn points(&self, link: Link) -> bool {
        matches!(link, Link::Tunnel(index) if self.tunnel(index).is_some_and(|tunnel| tunnel.kind == Kind::Tun))
    }

    /// True when a card's port has an address.
    pub fn has_address(&self) -> bool {
        self.ip_addr != ANY
    }

    /// The interface addresses other than the loopback network's.
    pub fn own(&self) -> impl Iterator<Item = [u8; 4]> + '_ {
        self.locals.as_slice().iter().map(|local| local.ip)
    }

    /// Those of interfaces that are up.
    pub fn own_up(&self) -> impl Iterator<Item = [u8; 4]> + '_ {
        self.locals.as_slice().iter().filter(|local| self.is_up(local.link)).map(|local| local.ip)
    }

    /// True for an interface address other than the loopback network's, and for each of
    /// another network that `lo` has.
    pub fn owns(&self, addr: [u8; 4]) -> bool {
        self.local(addr).is_some()
    }

    fn local(&self, addr: [u8; 4]) -> Option<&Local> {
        self.locals.as_slice().iter().find(|local| local.is(addr))
    }

    pub fn is_local(&self, addr: [u8; 4]) -> bool {
        addr[0] == 127 || self.owns(addr)
    }

    pub fn is_broadcast(&self, addr: [u8; 4]) -> bool {
        addr == ALL_ONES
            || addr == LOOPBACK_BROADCAST
            || addr != ANY
                && self.locals.as_slice().iter().any(|local| local.broadcast == addr)
    }

    /// How a packet from `src` to `dst` leaves, if it can as its sender wishes. `src` is
    /// 0.0.0.0 while the sender has no address.
    pub fn way(&self, src: [u8; 4], dst: [u8; 4], wish: impl Into<Wish>) -> Option<Way> {
        self.way_as(src, dst, wish.into(), None)
    }

    /// The same for another host's packet.
    pub fn way_on(&self, came: Came, dst: [u8; 4]) -> Option<Way> {
        self.way_as(ANY, dst, Wish::default(), Some(came))
    }

    fn way_as(&self, src: [u8; 4], dst: [u8; 4], wish: Wish, came: Option<Came>) -> Option<Way> {
        let by = wish.by;
        let from = |own: [u8; 4]| if src == ANY { own } else { src };
        let local = if dst[0] == 127 { Some(LOCALHOST) } else { self.local(dst).map(|local| local.ip) };
        if let Some(own) = local {
            let here = self.loops() && by.is_none_or(|by| by == Link::Loopback);
            let way = Way { link: Link::Loopback, source: from(own), toward: Toward::Here, mtu: 0, table: LOCAL };
            return here.then_some(way);
        }
        if let Some((link, own)) = self.everybody(src, dst, by) {
            return Some(Way { link, source: from(own), toward: Toward::All, mtu: 0, table: LOCAL });
        }
        if dst[0] & 0xf0 == 0xe0 {
            // Its hosts are on the link, wherever a router leads.
            let any = Wish { by: None, near: false, ..wish };
            let link = by.or_else(|| self.hop(src, dst, &any, came)?.link).filter(|link| self.is_up(*link))?;
            if link == Link::Loopback && !self.loops() {
                return None;
            }
            let own = if link == Link::Loopback { LOCALHOST } else { self.speaks_as(link) };
            return Some(Way { link, source: from(own), toward: Toward::Group, mtu: 0, table: MAIN });
        }
        let hop = self.hop(src, dst, &wish, came)?;
        let next = if hop.is_near() { dst } else { hop.gateway };
        let Hop { mtu, table, .. } = *hop;
        Some(Way { link: hop.link?, source: from(hop.source), toward: Toward::Next(next), mtu, table })
    }

    /// The route of such a packet: the main table's, unless somebody's rules say more.
    fn hop(&self, src: [u8; 4], dst: [u8; 4], wish: &Wish, came: Option<Came>) -> Option<&Hop> {
        if self.ruled { self.ruled_hop(src, dst, wish, came) } else { self.hop_among(self.main(), src, dst, wish) }
    }

    /// The routes of the main table.
    fn main(&self) -> &[Hop] {
        &self.hops.as_slice()[..usize::from(self.main_hops)]
    }

    /// That of `hops`, one table's, among those of `by` if that is named, and of the
    /// `near` ones, which need no router, if only they will do: the one with the longest
    /// prefix, and the lowest metric within it. One by a port without a link does not
    /// count while there is another. With the same prefix the port whose address `src`
    /// is goes first.
    fn hop_among<'a>(&self, hops: &'a [Hop], src: [u8; 4], dst: [u8; 4], wish: &Wish) -> Option<&'a Hop> {
        let Wish { by, near, .. } = *wish;
        // A route that refuses its destination has no interface, and refuses it by each.
        let named = |hop: &Hop| by.is_none() || hop.link().is_none_or(|link| by == Some(link));
        let mut matching = hops.iter().filter(|hop| hop.leads_to(dst) && named(hop) && (!near || hop.is_near()));
        let mut rest = matching.clone();
        let mut best = matching.next()?;
        if self.port_count == 1 || by.is_some() || !best.link.is_some_and(Link::is_port) {
            return Some(best);
        }
        let cut = |hop: &Hop| hop.link.is_some_and(|link| !self.is_linked(link));
        if cut(best) {
            // Only another port stands in for one without a link, and a refusal stands.
            let stands_in = |hop: &&Hop| !cut(hop) && hop.link().is_none_or(Link::is_port);
            best = matching.find(stands_in).unwrap_or(best);
        }
        let Some(link) = best.link else { return Some(best) };
        let own = self.link_of(src).filter(|own| own.is_port() && link.is_port() && *own != link);
        let as_good = |hop: &&Hop| hop.bits == best.bits && hop.link() == own && cut(hop) == cut(best);
        Some(own.and_then(|_| rest.find(as_good)).unwrap_or(best))
    }

    /// The interface all of whose hosts `dst` is, for such a packet, and this host's
    /// address there. 255.255.255.255 names the hosts of one port, or of `by`.
    fn everybody(&self, src: [u8; 4], dst: [u8; 4], by: Option<Link>) -> Option<(Link, [u8; 4])> {
        let named = |link: Link| by.is_none_or(|by| by == link);
        // The first of the most worth.
        let most = |best: Option<((bool, bool), Link, [u8; 4])>, (link, ip): (Link, [u8; 4])| {
            let worth = (self.is_linked(link), link.is_port() && src != ANY && self.link_of(src) == Some(link));
            Some(best.filter(|best| best.0 >= worth).unwrap_or((worth, link, ip)))
        };
        let best = if dst == ALL_ONES {
            let tunnel = by.filter(|by| matches!(by, Link::Tunnel(_)));
            let up = self.ports().chain(tunnel).filter(|link| named(*link) && self.is_up(*link));
            up.map(|link| (link, self.speaks_as(link))).fold(None, most)
        } else {
            let locals = self.locals.as_slice().iter().filter(|local| dst != ANY && local.broadcast == dst);
            locals.filter(|local| named(local.link)).map(|local| (local.link, local.ip)).fold(None, most)
        };
        best.map(|(_, link, ip)| (link, ip))
    }

    /// The interface whose address `addr` is.
    pub fn link_of(&self, addr: [u8; 4]) -> Option<Link> {
        self.local(addr).map(|local| local.link)
    }

    /// The first address of `link` that is not for this host alone, if it has one.
    pub fn address_on(&self, link: Link) -> Option<[u8; 4]> {
        let mut of_link = self.locals.as_slice().iter().filter(|local| local.link == link);
        let first = of_link.clone().next();
        of_link.find(|local| !local.inner).or(first).map(|local| local.ip)
    }

    /// The same, and a port's for an interface without any, as on Linux.
    pub fn speaks_as(&self, link: Link) -> [u8; 4] {
        self.address_on(link).unwrap_or(self.ip_addr)
    }

    /// The address to ask the neighbors on `link` for `dst` from: `dst` itself when it is
    /// this host's, which tells them of it.
    pub fn asks_from(&self, link: Link, dst: [u8; 4]) -> [u8; 4] {
        if self.owns(dst) {
            return dst;
        }
        self.way(ANY, dst, Some(link)).map_or_else(|| self.speaks_as(link), |way| way.source)
    }

    /// Whether a route leads by `link` to the router `addr`.
    pub fn leads_by(&self, link: Link, addr: [u8; 4]) -> bool {
        self.hops.as_slice().iter().any(|hop| hop.link() == Some(link) && !hop.is_near() && hop.gateway == addr)
    }

    /// Whether `link` answers for `addr`, an address of this host's, when a neighbor
    /// there asks whose it is. A port does not for another port's: with both in one
    /// network each would.
    pub fn answers_for(&self, link: Link, addr: [u8; 4]) -> bool {
        let own = |local: &Local| local.is(addr) && !(link.is_port() && local.link.is_port() && local.link != link);
        self.locals.as_slice().iter().any(own)
    }

    /// The address of this host's that `dst` is told of from: the one of the way there,
    /// or while there is none a port's.
    pub fn source(&self, dst: [u8; 4]) -> [u8; 4] {
        self.way(ANY, dst, None).map_or(self.ip_addr, |way| way.source)
    }
}

/// The addressing a DHCP lease assigns a port.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Lease {
    pub ip: [u8; 4],
    pub mask: [u8; 4],
    /// 0.0.0.0 when the server named no router. It need not be on the network of
    /// `ip`: a machine with a netmask of 32 bits has no other host on its own.
    pub gateway: [u8; 4],
    pub routes: [Option<LeaseRoute>; LEASE_EXTRA_ROUTES],
    /// The MTU of the network, when the server named one that the port can have.
    pub mtu: Option<u16>,
    /// Monotonic nanoseconds.
    pub expires_at: u64,
}

/// An address to add beside the others or to delete, as rtnetlink(7) carries
/// it.
#[derive(Clone, Copy, Debug)]
pub struct AddressRequest {
    pub link: Link,
    pub ip: [u8; 4],
    /// The other end's address: absent without one, and to delete one whatever
    /// that is.
    pub peer: Option<[u8; 4]>,
    /// Absent to delete one whatever its netmask is.
    pub mask: Option<[u8; 4]>,
    /// Absent for the one its network has.
    pub broadcast: Option<[u8; 4]>,
    /// Absent for the interface's name, and to delete one whatever its label is.
    pub label: Option<Name>,
    /// Absent for the one of its kind. One that is there keeps its own.
    pub scope: Option<u8>,
    /// When it is no more to be a new source, and when it goes: `NEVER` for each without
    /// an end.
    pub preferred_until: u64,
    pub valid_until: u64,
}

impl AddressRequest {
    /// One that says nothing but the address, and its netmask if it has one.
    pub fn new(link: Link, ip: [u8; 4], mask: Option<[u8; 4]>) -> Self {
        Self {
            link,
            ip,
            peer: None,
            mask,
            broadcast: None,
            label: None,
            scope: None,
            preferred_until: NEVER,
            valid_until: NEVER,
        }
    }
}

/// A route that a DHCP lease brings beside its default route.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LeaseRoute {
    pub dst: [u8; 4],
    pub mask: [u8; 4],
    /// 0.0.0.0 for a directly connected destination.
    pub gateway: [u8; 4],
}

impl LeaseRoute {
    /// `None` unless `mask` is a prefix, and `dst` has no bit outside of it.
    pub fn new(dst: [u8; 4], mask: [u8; 4], gateway: [u8; 4]) -> Option<Self> {
        (contiguous(mask) && masked(dst, mask) == dst).then_some(Self { dst, mask, gateway })
    }
}

/// A route to add or delete, as `struct rtentry` carries it.
#[derive(Clone, Copy, Debug, Default)]
pub struct RouteRequest {
    pub dst: [u8; 4],
    pub mask: [u8; 4],
    pub gateway: [u8; 4],
    pub flags: u16,
    /// Absent, it is 0 in a new route, and any in one to delete.
    pub metric: Option<u32>,
    pub link: Option<Link>,
    /// Who sets it. 0 is `BY_HAND`, and in one to delete anybody.
    pub protocol: u8,
    /// Take the gateway for a neighbor on `link`, whatever the routes say.
    pub on_link: bool,
    /// The table it is in. 0 is the main one.
    pub table: u32,
    /// The address its flows are from: 0.0.0.0 for the one that fits, and in one to
    /// delete for any.
    pub source: [u8; 4],
    /// The longest packet by it: absent or 0 for the interface's, and absent in one to
    /// delete for any.
    pub mtu: Option<u32>,
}

/// What `set_route` does when there is a route to the destination with the
/// metric.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Present {
    /// The new one goes ahead of it, unless it leads the same way.
    Joined,
    Refused,
    /// The new one takes its place.
    Replaced {
        /// Whether there may be none.
        or_added: bool,
    },
}

impl RouteRequest {
    fn mask(&self) -> Result<[u8; 4], i32> {
        let mask = if self.flags & RTF_HOST != 0 { ALL_ONES } else { self.mask };
        if !contiguous(mask) || masked(self.dst, mask) != self.dst {
            return Err(EINVAL);
        }
        Ok(mask)
    }

    fn table(&self) -> u32 {
        if self.table == 0 { MAIN } else { self.table }
    }
}

/// What the table has of a card's port.
#[derive(Clone, Copy)]
struct Port {
    up: bool,
    /// The other end answers, as far as is known.
    linked: bool,
    /// It belongs to the bond.
    bonded: bool,
    mtu: u32,
    lease: Option<Lease>,
    /// The metric of its default routes, which it keeps from its first one on.
    metric: Option<u32>,
    /// The link-layer multicast list (netdevice(7) SIOCADDMULTI).
    multicast: List<[u8; 6], MAX_MULTICAST>,
}

impl Port {
    const NEW: Port = Port {
        up: true,
        linked: true,
        bonded: false,
        mtu: MAX_MTU,
        lease: None,
        metric: None,
        multicast: List::new([0; 6]),
    };
}

pub struct Table {
    loopback_up: bool,
    loopback_mtu: u32,
    loopback6: bool,
    /// The first `names.ports` are there.
    ports: [Port; MAX_PORTS],
    addresses: List<Address, MAX_ADDRESSES>,
    /// Ordered by `Route::rank`, the newest first among equals.
    routes: List<Route, MAX_ROUTES>,
    /// Ordered by their priorities, the oldest first among equals.
    rules: List<Rule, MAX_RULES>,
    /// The tables that had a route, which stay there without one.
    tables: List<u32, MAX_ROUTES>,
    config: NetConfig,
    /// When the first lease or address ends, or an address is no more to be a new source,
    /// in monotonic nanoseconds: `NEVER` without one.
    ends: u64,
    names: Names,
    tunnels: List<Tunnel, MAX_TUNNELS>,
    /// The last of the ports is a bond.
    has_bond: bool,
    /// The index of the tunnel device made last, or of the last port.
    last_index: u16,
}

impl Table {
    /// `lo` configured, and `eth0` up without an address.
    pub const fn new() -> Self {
        let mut addresses = List::new(Address::LOOPBACK);
        addresses.len = 1;
        let mut rules = List::new(Rule::START[0]);
        rules.items[1] = Rule::START[1];
        rules.len = 2;
        Self {
            loopback_up: true,
            loopback_mtu: LOOPBACK_MTU,
            loopback6: true,
            ports: [Port::NEW; MAX_PORTS],
            addresses,
            routes: List::new(Route::EMPTY),
            rules,
            tables: List::new(rule_table::MAIN),
            config: NetConfig::EMPTY,
            ends: NEVER,
            names: Names::DEFAULT,
            tunnels: List::new(Tunnel::NONE),
            has_bond: false,
            last_index: 3,
        }
    }

    /// The machine's cards have `count` ports, at most `CARDS`. It is told at boot,
    /// before there can be a tunnel device, whose indexes come after the ports'.
    pub fn set_ports(&mut self, count: usize) {
        self.names.ports = count.clamp(1, CARDS) as u8;
        self.last_index = self.last_index.max(self.last_port_index());
        self.refresh();
    }

    /// How many ports the cards have.
    fn cards(&self) -> u8 {
        self.names.ports - u8::from(self.has_bond)
    }

    /// That of a bond, whether there is one or not.
    fn last_port_index(&self) -> u16 {
        2 + u16::from(self.cards())
    }

    fn port(&self, link: Link) -> Option<&Port> {
        self.ports[..usize::from(self.names.ports)].get(link.port()?)
    }

    fn port_mut(&mut self, link: Link) -> Option<&mut Port> {
        self.ports[..usize::from(self.names.ports)].get_mut(link.port()?)
    }

    /// Whether the port's cable leads to another end now.
    pub fn set_linked(&mut self, link: Link, linked: bool) {
        if let Some(port) = self.port_mut(link) {
            port.linked = linked;
            self.refresh();
        }
    }

    pub fn names(&self) -> &Names {
        &self.names
    }

    /// SIOCSIFNAME: give the interface `from` names the name `to`, and its
    /// aliases' labels the same start. EPERM is the caller's to check. ENODEV
    /// unless `from` is an interface's own name, EINVAL for a name
    /// `valid_name` refuses or an alias label it would make too long, EBUSY
    /// while the interface is up (netdevice(7)), and EEXIST for another
    /// interface's name. Renaming to the same name is accepted and changes no name.
    pub fn rename(&mut self, from: &Name, to: &Name) -> Result<(), i32> {
        let link = self.names.exactly(from)?;
        if !valid_name(to) {
            return Err(EINVAL);
        }
        let to = label(to);
        if *self.names.get(link) == to {
            return Ok(());
        }
        if self.is_up(link) {
            return Err(EBUSY);
        }
        if self.names.exactly(&to).is_ok() {
            return Err(EEXIST);
        }
        let new_len = text(&to).len();
        let mut relabeled = self.addresses;
        for address in relabeled.as_mut_slice() {
            if address.link != link {
                continue;
            }
            let old = text(&address.label);
            let colon = old.iter().position(|&byte| byte == b':').unwrap_or(old.len());
            let suffix_len = old.len() - colon;
            if new_len + suffix_len > IFNAMSIZ - 1 {
                return Err(EINVAL);
            }
            let mut fresh = [0; IFNAMSIZ];
            fresh[..new_len].copy_from_slice(text(&to));
            fresh[new_len..new_len + suffix_len].copy_from_slice(&old[colon..]);
            address.label = fresh;
        }
        self.addresses = relabeled;
        self.names.set(link, to);
        // A rule has the name of its interface.
        self.refresh();
        Ok(())
    }

    /// The link-layer multicast addresses `link` takes. Only a port has any.
    pub fn multicast(&self, link: Link) -> &[[u8; 6]] {
        self.port(link).map_or(&[], |port| port.multicast.as_slice())
    }

    /// SIOCADDMULTI and SIOCDELMULTI on `link` with `mac`. As Linux answered:
    /// `lo` keeps no list (EINVAL), an address already on the list is not
    /// added twice, and deleting one that is not there is ENOENT. ENOBUFS once
    /// `MAX_MULTICAST` are listed. Returns whether the list changed.
    pub fn change_multicast(&mut self, link: Link, mac: [u8; 6], add: bool) -> Result<bool, i32> {
        let list = &mut self.port_mut(link).ok_or(EINVAL)?.multicast;
        let at = list.as_slice().iter().position(|listed| *listed == mac);
        match (add, at) {
            (true, Some(_)) => Ok(false),
            (true, None) if list.len() >= MAX_MULTICAST => Err(ENOBUFS),
            (true, None) => {
                list.place(list.len(), mac)?;
                Ok(true)
            }
            (false, Some(at)) => {
                list.remove(at);
                Ok(true)
            }
            (false, None) => Err(ENOENT),
        }
    }

    /// What `ask` finds in the packet paths' view. A lease stops counting at its expiry
    /// even when the DHCP worker has not removed it yet; `now` is read only for a lease.
    pub fn with_config<R>(&self, now: impl FnOnce() -> u64, ask: impl FnOnce(&NetConfig) -> R) -> R {
        if self.ends != NEVER {
            let now = now();
            if now >= self.ends {
                return ask(&self.snapshot(now));
            }
        }
        ask(&self.config)
    }

    /// The view itself, copied.
    pub fn config(&self, now: impl FnOnce() -> u64) -> NetConfig {
        self.with_config(now, |config| *config)
    }

    pub fn is_up(&self, link: Link) -> bool {
        match link {
            Link::Loopback => self.loopback_up,
            Link::Ethernet(_) => self.port(link).is_some_and(|port| port.up),
            Link::Tunnel(_) => self.tunnel(link).is_some_and(|tunnel| tunnel.up),
        }
    }

    pub fn mtu(&self, link: Link) -> u32 {
        match link {
            Link::Loopback => self.loopback_mtu,
            Link::Ethernet(_) => self.port(link).map_or(0, |port| port.mtu),
            Link::Tunnel(_) => self.tunnel(link).map_or(0, |tunnel| tunnel.mtu),
        }
    }

    /// The netmask of an address set without one: its class's (RFC 791 3.2), or
    /// on a device with one other end the address alone.
    fn first_mask(&self, link: Link, ip: [u8; 4]) -> [u8; 4] {
        if self.points(link) { ALL_ONES } else { class_mask(ip) }
    }

    /// The broadcast address of the network of `peer`, 0.0.0.0 without one.
    fn first_broadcast(&self, link: Link, peer: [u8; 4], mask: [u8; 4]) -> [u8; 4] {
        if self.points(link) || peer == ANY { ANY } else { broadcast_of(link, peer, mask) }
    }

    pub fn addresses(&self) -> &[Address] {
        self.addresses.as_slice()
    }

    /// The addresses, copied for a reader that will not hold the table's lock.
    pub fn address_list(&self) -> List<Address, MAX_ADDRESSES> {
        self.addresses
    }

    /// The routes of all tables, those of the main one first.
    pub fn routes(&self) -> &[Route] {
        self.routes.as_slice()
    }

    /// Those of the main one.
    pub fn main_routes(&self) -> &[Route] {
        let others = self.routes().iter().position(|route| route.table != MAIN);
        &self.routes()[..others.unwrap_or(self.routes.len())]
    }

    /// The routes, copied for a reader that will not hold the table's lock.
    pub fn route_list(&self) -> List<Route, MAX_ROUTES> {
        self.routes
    }

    fn position(&self, name: &Name) -> Option<usize> {
        let label = label(name);
        self.addresses().iter().position(|address| address.label == label)
    }

    /// The address `name` labels: ENODEV for no such interface, and
    /// EADDRNOTAVAIL when it has no address by that name.
    pub fn address(&self, name: &Name) -> Result<&Address, i32> {
        self.names.of(name)?;
        let at = self.position(name).ok_or(EADDRNOTAVAIL)?;
        Ok(&self.addresses.as_slice()[at])
    }

    /// Give `name` the address `ip` with the netmask it has without one said,
    /// replacing the one it had; 0.0.0.0 removes it. Returns whether a port's own
    /// address was set, which takes it from DHCP.
    pub fn set_address(&mut self, name: &Name, ip: [u8; 4]) -> Result<bool, i32> {
        let link = self.names.of(name)?;
        if self.is_bonded(link) && ip != [0; 4] {
            return Err(EBUSY);
        }
        let label = label(name);
        let own = !text(&label).contains(&b':');
        let at = self.position(name);
        let takes_over = link.is_port() && own;
        if ip == ANY {
            if let Some(at) = at {
                self.remove_address(at);
                self.refresh();
            }
            return Ok(takes_over);
        }
        if ip[0] == 0 || ip[0] >= 224 {
            return Err(EINVAL);
        }
        // The stack delivers 127.0.0.0/8 itself, so `lo` keeps 127.0.0.1.
        if link == Link::Loopback && own && ip != LOCALHOST {
            return Err(EINVAL);
        }
        if let Some(address) = at.map(|at| self.addresses()[at]).filter(|old| old.ip == ip) {
            // What the lease brought is the administrator's now. Its default
            // route gives up the slot kept for a lease.
            if address.leased {
                self.room_for_route(None)?;
                self.take_over_lease(link);
            }
            return Ok(takes_over);
        }
        if at.is_none() && !takes_over {
            self.room_beside_a_lease()?;
        }
        let mask = self.first_mask(link, ip);
        let address = Address {
            link,
            label,
            ip,
            peer: ip,
            mask,
            broadcast: self.first_broadcast(link, ip, mask),
            scope: Address::first_scope(ip),
            ..Address::LOOPBACK
        };
        self.room_for_address(&address, at)?;
        let slot = match at {
            Some(at) => {
                self.remove_address(at);
                at
            }
            None if takes_over => self.front_of(link),
            None => self.addresses.len(),
        };
        self.addresses.place(slot, address)?;
        self.connect(address);
        self.refresh();
        Ok(takes_over)
    }

    /// Add an address beside those the interface has, for the network with its
    /// netmask. A port keeps its DHCP client, and a lease then stands beside it.
    /// EDOM for another scope than the one that an address in its network has.
    pub fn add_address(&mut self, request: &AddressRequest) -> Result<(), i32> {
        let AddressRequest { link, ip, mask, broadcast, label, peer, scope, preferred_until, valid_until } = *request;
        let (mask, peer) = (mask.unwrap_or(ALL_ONES), peer.unwrap_or(ip));
        if ip[0] == 0 || ip[0] >= 224 || !contiguous(mask) {
            return Err(EINVAL);
        }
        let scope = scope.unwrap_or(Address::first_scope(ip));
        // Its bond has the addresses.
        if self.is_bonded(link) {
            return Err(EBUSY);
        }
        let label = label.unwrap_or(*self.names.get(link));
        if self.names.of(&label)? != link {
            return Err(EINVAL);
        }
        if self.addresses().iter().any(|old| old.place() == (link, ip, peer, mask)) {
            return Err(EEXIST);
        }
        let beside = |old: &&Address| (old.link, old.mask) == (link, mask) && masked(old.peer, mask) == masked(peer, mask);
        if self.addresses().iter().find(beside).is_some_and(|old| old.scope != scope) {
            return Err(EDOM);
        }
        self.room_beside_a_lease()?;
        let broadcast = broadcast.unwrap_or(self.first_broadcast(link, peer, mask));
        let deprecated = preferred_until == 0;
        let address = Address {
            link, label, ip, peer, mask, broadcast, scope, preferred_until, valid_until, deprecated, leased: false, added: true,
        };
        self.room_for_address(&address, None)?;
        self.addresses.place(self.addresses.len(), address)?;
        self.connect(address);
        self.refresh();
        Ok(())
    }

    /// Give an address that is there the request's times, and its broadcast address. One
    /// that is left out stays as it is. EOPNOTSUPP for another label, since whose address
    /// it is follows from that, and EBUSY for an end of one that DHCP gives its own.
    pub fn replace_address(&mut self, request: &AddressRequest) -> Result<(), i32> {
        let peer = request.peer.unwrap_or(request.ip);
        let place = (request.link, request.ip, peer, request.mask.unwrap_or(ALL_ONES));
        let at = self.addresses().iter().position(|old| old.place() == place);
        let address = &mut self.addresses.items[at.ok_or(EADDRNOTAVAIL)?];
        if request.label.is_some_and(|name| label(&name) != address.label) {
            return Err(EOPNOTSUPP);
        }
        let ends = (request.preferred_until, request.valid_until);
        if address.leased && ends != (NEVER, NEVER) {
            return Err(EBUSY);
        }
        address.broadcast = request.broadcast.unwrap_or(address.broadcast);
        (address.preferred_until, address.valid_until) = ends;
        address.deprecated = request.preferred_until == 0;
        self.refresh();
        Ok(())
    }

    /// Take the addresses away whose time is over at `now`, and give how long the others
    /// have: when to call this again.
    pub fn end_addresses(&mut self, now: u64) -> u64 {
        let mut changed = false;
        while let Some(at) = self.addresses().iter().position(|address| address.valid_until <= now) {
            self.remove_address(at);
            changed = true;
        }
        for address in self.addresses.as_mut_slice().iter_mut().filter(|address| address.preferred_until <= now) {
            changed |= !address.deprecated;
            address.deprecated = true;
        }
        if changed {
            self.refresh();
        }
        self.addresses().iter().map(Address::next_end).min().unwrap_or(NEVER)
    }

    /// Delete an address. Returns whether it was a port's own, which takes it
    /// from DHCP.
    pub fn delete_address(&mut self, request: &AddressRequest) -> Result<bool, i32> {
        let wanted = |address: &Address| {
            (address.link, address.ip) == (request.link, request.ip)
                && request.mask.is_none_or(|mask| mask == address.mask)
                && request.peer.is_none_or(|peer| peer == address.peer)
                && request.label.is_none_or(|name| label(&name) == address.label)
        };
        let at = self.addresses().iter().position(wanted).ok_or(EADDRNOTAVAIL)?;
        let address = self.addresses()[at];
        // The stack delivers 127.0.0.0/8 itself, so `lo` keeps 127.0.0.1.
        if address.ip == LOCALHOST && !address.added {
            return Err(EOPNOTSUPP);
        }
        self.remove_address(at);
        self.refresh();
        Ok(address.is_ports())
    }

    pub fn set_netmask(&mut self, name: &Name, mask: [u8; 4]) -> Result<(), i32> {
        let mut address = *self.address(name)?;
        if !contiguous(mask) {
            return Err(EINVAL);
        }
        if address.mask == mask {
            return Ok(());
        }
        let at = self.position(name).ok_or(EADDRNOTAVAIL)?;
        self.room_for_address(&Address { mask, ..address }, Some(at))?;
        let derived = address.broadcast == self.first_broadcast(address.link, address.peer, address.mask);
        self.addresses.remove(at);
        self.disconnect(address);
        address.mask = mask;
        if derived {
            address.broadcast = self.first_broadcast(address.link, address.peer, mask);
        }
        self.addresses.place(at, address)?;
        self.connect(address);
        self.refresh();
        Ok(())
    }

    /// SIOCSIFDSTADDR: the address at the other end of `name`'s, whose network the
    /// interface then has its route to. With 0.0.0.0 it has none.
    pub fn set_destination(&mut self, name: &Name, peer: [u8; 4]) -> Result<(), i32> {
        let mut address = *self.address(name)?;
        if address.link == Link::Loopback {
            return Err(EOPNOTSUPP);
        }
        let at = self.position(name).ok_or(EADDRNOTAVAIL)?;
        self.room_for_address(&Address { peer, ..address }, Some(at))?;
        self.addresses.remove(at);
        self.disconnect(address);
        address.peer = peer;
        self.addresses.place(at, address)?;
        self.connect(address);
        self.refresh();
        Ok(())
    }

    pub fn set_broadcast(&mut self, name: &Name, broadcast: [u8; 4]) -> Result<(), i32> {
        self.address(name)?;
        let at = self.position(name).ok_or(EADDRNOTAVAIL)?;
        self.addresses.items[at].broadcast = broadcast;
        self.refresh();
        Ok(())
    }

    /// netdevice(7)'s IFF_UP. Taking an alias down removes its address; taking
    /// an interface down removes its routes, and bringing it up restores only
    /// those to its own networks and the lease's default route. ENOBUFS when
    /// `lo` lost its address (`set_mtu`) and others have taken the place.
    pub fn set_up(&mut self, name: &Name, up: bool) -> Result<(), i32> {
        let link = self.names.of(name)?;
        if text(name).contains(&b':') {
            self.address(name)?;
            if !up {
                let at = self.position(name).ok_or(EADDRNOTAVAIL)?;
                self.remove_address(at);
                self.refresh();
            }
            return Ok(());
        }
        if self.is_up(link) == up {
            return Ok(());
        }
        match link {
            Link::Loopback => {
                let gone = !self.addresses().iter().any(|address| address.ip == LOCALHOST);
                if up && gone && self.loopback_mtu >= MIN_MTU {
                    self.room_beside_a_lease()?;
                    self.addresses.place(self.addresses.len(), Address::LOOPBACK)?;
                }
                self.loopback_up = up;
                self.loopback6 = up && self.loopback_mtu >= super::ipv6::MIN_MTU as u32;
            }
            Link::Ethernet(_) => self.port_mut(link).ok_or(ENODEV)?.up = up,
            Link::Tunnel(_) => self.tunnel_mut(link).ok_or(ENODEV)?.up = up,
        }
        if up {
            let addresses = self.addresses;
            for address in addresses.as_slice().iter().filter(|address| address.link == link) {
                self.connect(*address);
            }
            self.add_lease_routes(link);
        } else {
            self.routes.retain(|route| route.link != Some(link));
        }
        self.refresh();
        Ok(())
    }

    pub fn set_mtu(&mut self, name: &Name, mtu: u32) -> Result<(), i32> {
        let link = self.names.of(name)?;
        let valid = match link {
            Link::Loopback => mtu <= LOOPBACK_MOST,
            Link::Ethernet(_) => (MIN_MTU..=MAX_MTU).contains(&mtu),
            Link::Tunnel(_) => self.tunnel(link).is_some_and(|tunnel| (MIN_MTU..=tunnel.kind.most()).contains(&mtu)),
        };
        if !valid {
            return Err(EINVAL);
        }
        match link {
            Link::Loopback => {
                self.loopback_mtu = mtu;
                self.loopback6 &= mtu >= super::ipv6::MIN_MTU as u32;
                while let Some(at) = self
                    .addresses()
                    .iter()
                    .position(|address| mtu < MIN_MTU && address.link == Link::Loopback)
                {
                    self.remove_address(at);
                }
            }
            Link::Ethernet(_) => self.port_mut(link).ok_or(ENODEV)?.mtu = mtu,
            Link::Tunnel(_) => self.tunnel_mut(link).ok_or(ENODEV)?.mtu = mtu,
        }
        self.refresh();
        Ok(())
    }

    pub fn add_route(&mut self, request: &RouteRequest) -> Result<(), i32> {
        self.set_route(request, Present::Joined)
    }

    pub fn set_route(&mut self, request: &RouteRequest, present: Present) -> Result<(), i32> {
        let mask = request.mask()?;
        if request.flags & (RTF_MTU | RTF_WINDOW | RTF_IRTT) != 0 {
            return Err(EOPNOTSUPP);
        }
        let mut route = Route {
            dst: request.dst,
            mask,
            gateway: ANY,
            metric: request.metric.unwrap_or(0),
            link: None,
            protocol: if request.protocol == 0 { BY_HAND } else { request.protocol },
            on_link: request.on_link,
            table: request.table(),
            source: request.source,
            mtu: request.mtu.unwrap_or(0),
            leased: false,
        };
        if route.source != ANY && !self.config.is_local(route.source) {
            return Err(EADDRNOTAVAIL);
        }
        if request.flags & RTF_REJECT == 0 {
            if request.flags & RTF_GATEWAY != 0 {
                let gateway = request.gateway;
                if gateway == ANY || self.config.is_local(gateway) {
                    return Err(EINVAL);
                }
                let link = if request.on_link {
                    request.link.ok_or(ENODEV)?
                } else {
                    // A neighbor is one though its port has no link now.
                    let near = Wish { by: request.link, near: true, ..Wish::default() };
                    let hop = self.config.hop_among(self.config.main(), ANY, gateway, &near);
                    let leads_there = |other: &&Route| {
                        (other.table, other.gateway) == (route.table, ANY)
                            && in_subnet(gateway, other.dst, other.mask)
                            && (request.link.is_none() || other.link == request.link)
                    };
                    let beside = || self.routes().iter().find(leads_there)?.link;
                    hop.and_then(|hop| hop.link).or_else(beside).ok_or(ENETUNREACH)?
                };
                if request.link.is_some_and(|wanted| wanted != link) {
                    return Err(ENETUNREACH);
                }
                route.gateway = gateway;
                route.link = Some(link);
            } else if request.gateway != ANY {
                return Err(ENETUNREACH);
            } else {
                route.link = Some(request.link.ok_or(ENODEV)?);
            }
            if route.link.is_some_and(|link| !self.is_up(link)) {
                return Err(ENETDOWN);
            }
        }
        let same = self.routes().iter().position(|old| match present {
            Present::Joined => old.same_way(&route),
            _ => old.same_place(&route),
        });
        match (present, same) {
            (Present::Joined | Present::Refused, Some(_)) => return Err(EEXIST),
            (Present::Replaced { or_added: false }, None) => return Err(ENOENT),
            (Present::Replaced { .. }, Some(at)) => {
                self.routes.remove(at);
            }
            _ => self.room_for_route(None)?,
        }
        self.insert_route(route)?;
        self.keep_table(route.table);
        self.refresh();
        Ok(())
    }

    /// Delete the first route the request describes; a gateway, metric, interface,
    /// source, MTU, or protocol it leaves out matches any.
    pub fn delete_route(&mut self, request: &RouteRequest) -> Result<(), i32> {
        let mask = request.mask()?;
        let at = self
            .routes()
            .iter()
            .position(|route| {
                (route.table, route.dst) == (request.table(), request.dst)
                    && route.mask == mask
                    && (request.source == ANY || route.source == request.source)
                    && request.mtu.is_none_or(|mtu| mtu == route.mtu)
                    && (request.gateway == ANY || route.gateway == request.gateway)
                    && request.metric.is_none_or(|metric| metric == route.metric)
                    && (request.link.is_none() || route.link == request.link)
                    && (request.protocol == 0 || route.protocol == request.protocol)
            })
            .ok_or(ESRCH)?;
        self.routes.remove(at);
        self.refresh();
        Ok(())
    }

    /// Configure the port `link` from `lease`. A renewal of the same configuration
    /// only moves its expiry, so a default route the administrator deleted stays
    /// deleted, unless `reinstall` says the link came back. An error leaves
    /// the port without an address, for `clear_lease` to end.
    pub fn set_lease(&mut self, link: Link, lease: Lease, reinstall: bool) -> Result<(), i32> {
        let behind = self.behind_other_ports(link);
        let port = self.port_mut(link).filter(|port| !port.bonded).ok_or(ENODEV)?;
        if lease.gateway != ANY {
            port.metric.get_or_insert(behind);
        }
        let held = port.lease.filter(|old| {
            Lease { expires_at: lease.expires_at, ..*old } == lease
        });
        port.lease = Some(lease);
        if held.is_some() && !reinstall {
            self.ends = self.first_end();
            return Ok(());
        }
        let scope = Address::first_scope(lease.ip);
        // Held and reinstalled, the address stays, so routes added by hand do.
        let kept = self.addresses().iter().find(|address| {
            address.leased && (address.link, address.ip, address.mask) == (link, lease.ip, lease.mask)
        });
        let address = match kept.copied() {
            Some(address) => address,
            None => {
                while let Some(at) = self.own_address(link) {
                    self.remove_address(at);
                }
                let address = Address {
                    link,
                    label: *self.names.get(link),
                    ip: lease.ip,
                    peer: lease.ip,
                    mask: lease.mask,
                    broadcast: broadcast_of(link, lease.ip, lease.mask),
                    scope,
                    leased: true,
                    ..Address::LOOPBACK
                };
                // One that was added is the lease's now.
                let same = |old: &Address| (old.link, old.ip, old.mask) == (link, lease.ip, lease.mask);
                if let Some(at) = self.addresses().iter().position(same) {
                    self.remove_address(at);
                }
                self.addresses.place(self.front_of(link), address)?;
                address
            }
        };
        self.routes.retain(|route| !(route.leased && route.link == Some(link)));
        self.connect(address);
        self.add_lease_routes(link);
        if let Some(mtu) = lease.mtu {
            self.port_mut(link).ok_or(ENODEV)?.mtu = u32::from(mtu).clamp(MIN_MTU, MAX_MTU);
        }
        self.refresh();
        Ok(())
    }

    /// The metric with which a default route of `link` goes behind those that the other
    /// ports have and have had, 0 without any.
    fn behind_other_ports(&self, link: Link) -> u32 {
        let theirs = |route: &&Route| route.mask == ANY && route.link.is_some_and(|by| by.is_port() && by != link);
        let set = self.main_routes().iter().filter(theirs).map(|route| route.metric);
        let others = self.ports.iter().enumerate().filter(|(at, _)| Some(*at) != link.port());
        let last = set.chain(others.filter_map(|(_, port)| port.metric)).max();
        last.map_or(0, |metric| metric.saturating_add(BEHIND))
    }

    fn first_end(&self) -> u64 {
        let leases = self.ports.iter().filter_map(|port| Some(port.lease?.expires_at));
        leases.chain(self.addresses().iter().map(Address::next_end)).min().unwrap_or(NEVER)
    }

    /// Add the default route of `link`'s lease, if it has one, and its other routes,
    /// as far as there is room, unless the port is down.
    fn add_lease_routes(&mut self, link: Link) {
        let Some(port) = self.port(link).filter(|port| port.up) else { return };
        let Some(lease) = port.lease else { return };
        // Without a default route the others go behind those of the other ports too.
        let metric = port.metric.unwrap_or_else(|| self.behind_other_ports(link));
        let default = (lease.gateway != ANY).then_some(LeaseRoute { dst: ANY, mask: ANY, gateway: lease.gateway });
        for route in [default].into_iter().chain(lease.routes).flatten() {
            let _ = self.insert_route(Route {
                dst: route.dst,
                mask: route.mask,
                gateway: route.gateway,
                metric,
                link: Some(link),
                protocol: BY_DHCP,
                leased: true,
                ..Route::EMPTY
            });
        }
    }

    /// Remove the address and routes of `link`'s lease, and the MTU it named.
    pub fn clear_lease(&mut self, link: Link) {
        if let Some(port) = self.port_mut(link) {
            if port.lease.take().is_some_and(|lease| lease.mtu.is_some()) {
                port.mtu = MAX_MTU;
            }
        }
        if let Some(at) = self.addresses().iter().position(|address| address.leased && address.link == link) {
            self.remove_address(at);
        }
        self.routes.retain(|route| !(route.leased && route.link == Some(link)));
        self.refresh();
    }

    /// Configure the port `link` without DHCP, replacing what it had.
    pub fn set_static(&mut self, link: Link, ip: [u8; 4], mask: [u8; 4], gateway: [u8; 4]) -> Result<(), i32> {
        let routes = [None; LEASE_EXTRA_ROUTES];
        self.set_lease(link, Lease { ip, mask, gateway, routes, mtu: None, expires_at: u64::MAX }, true)?;
        self.take_over_lease(link);
        Ok(())
    }

    /// Keep the address and routes of `link`'s lease, and forget they were leased.
    fn take_over_lease(&mut self, link: Link) {
        if let Some(port) = self.port_mut(link) {
            port.lease = None;
        }
        for address in self.addresses.as_mut_slice().iter_mut().filter(|address| address.link == link) {
            address.leased = false;
        }
        for route in self.routes.as_mut_slice().iter_mut().filter(|route| route.link == Some(link)) {
            route.leased = false;
            if route.protocol == BY_DHCP {
                route.protocol = BY_HAND;
            }
        }
        self.refresh();
    }

    /// The DHCP lease that configures the port `link`.
    pub fn lease(&self, link: Link) -> Option<Lease> {
        self.port(link)?.lease
    }

    fn own_address(&self, link: Link) -> Option<usize> {
        self.addresses().iter().position(|address| address.link == link && address.is_ports())
    }

    /// ENOBUFS unless one more address, which is not a port's own, leaves a slot
    /// for that of each port: a lease can bring it at any time.
    fn room_beside_a_lease(&self) -> Result<(), i32> {
        let ports = self.ports.iter().enumerate();
        let ports = ports.filter(|(at, port)| (*at < CARDS || *at < usize::from(self.names.ports)) && !port.bonded);
        let missing = ports.filter(|(at, _)| self.own_address(Link::Ethernet(*at as u8)).is_none()).count();
        if self.addresses.len() + missing.min(CARDS) >= MAX_ADDRESSES {
            return Err(ENOBUFS);
        }
        Ok(())
    }

    /// Where the own address of the port `link` goes: ahead of its aliases.
    fn front_of(&self, link: Link) -> usize {
        let first = self.addresses().iter().position(|address| address.link == link);
        first.unwrap_or(self.addresses.len())
    }

    /// Whether the route to the network of `address`, in place of the one at
    /// `replacing`, fits. A port's own address has a slot kept for it.
    fn room_for_address(&self, address: &Address, replacing: Option<usize>) -> Result<(), i32> {
        if address.is_ports() || address.network().is_none() {
            return Ok(());
        }
        self.room_for_route(replacing)
    }

    /// ENOBUFS unless one more route leaves each port's `LEASE_ROUTES` slots free. Counted
    /// are the routes added by hand, and one for each alias, whose route comes
    /// back when the interface does; the alias at `replacing` is on its way out.
    fn room_for_route(&self, replacing: Option<usize>) -> Result<(), i32> {
        let connected = |route: &Route| {
            route.gateway == ANY
                && route.metric == 0
                && route.table == MAIN
                && route.link.is_some_and(|link| {
                    self.addresses().iter().any(|a| a.network() == Some((link, route.dst, route.mask)))
                })
        };
        let by_hand = self.routes().iter().filter(|route| !route.leased && !connected(route));
        let aliases = self.addresses().iter().enumerate().filter(|(at, address)| {
            !address.is_ports() && address.network().is_some() && Some(*at) != replacing
        });
        if by_hand.count() + aliases.count() + 1 > MAX_ROUTES - LEASE_ROUTES * CARDS {
            return Err(ENOBUFS);
        }
        Ok(())
    }

    fn insert_route(&mut self, route: Route) -> Result<(), i32> {
        let at = self.routes().iter().position(|old| old.rank() >= route.rank());
        self.routes.place(at.unwrap_or(self.routes.len()), route)
    }

    /// Add the route to `address`'s own network, unless the interface is down
    /// or another address brought it, as far as there is room. It goes behind another
    /// port's in the same network.
    fn connect(&mut self, address: Address) {
        let Some((link, dst, mask)) = address.network().filter(|_| self.is_up(address.link)) else {
            return;
        };
        if self.connected(link, dst, mask).is_none() {
            let route = Route { dst, mask, link: Some(link), leased: address.leased, ..Route::EMPTY };
            let theirs = |old: &Route| old.same_place(&route) && old.link.is_some_and(Link::is_port);
            let last = self.routes().iter().rposition(theirs).filter(|_| link.is_port());
            let _ = match last {
                Some(last) => self.routes.place(last + 1, route),
                None => self.insert_route(route),
            };
        }
    }

    fn connected(&self, link: Link, dst: [u8; 4], mask: [u8; 4]) -> Option<usize> {
        self.main_routes().iter().position(|route| {
            (route.dst, route.mask, route.gateway, route.metric) == (dst, mask, ANY, 0) && route.link == Some(link)
        })
    }

    /// Undo `connect` for an address already out of the table, unless another
    /// address is on the same network.
    fn disconnect(&mut self, address: Address) {
        let Some((link, dst, mask)) = address.network() else {
            return;
        };
        let Some(at) = self.connected(link, dst, mask) else {
            return;
        };
        let other = self.addresses().iter().find(|other| other.network() == address.network());
        match other.map(|other| other.leased) {
            Some(leased) => self.routes.items[at].leased = leased,
            None => {
                self.routes.remove(at);
            }
        }
    }

    /// Remove an address, the route to its network, and the routes that are from it. An
    /// interface's last address takes the rest of its routes along; `lo` keeps those.
    fn remove_address(&mut self, at: usize) {
        let address = self.addresses.remove(at);
        self.disconnect(address);
        if !self.addresses().iter().any(|other| other.ip == address.ip) {
            self.routes.retain(|route| route.source != address.ip);
        }
        if address.link != Link::Loopback && !self.addresses().iter().any(|other| other.link == address.link) {
            self.routes.retain(|route| route.link != Some(address.link));
        }
    }

    fn refresh(&mut self) {
        self.config = self.snapshot(0);
        self.ends = self.first_end();
    }

    /// The packet paths' view, without what leases brought that are over at `now`. Its
    /// lists are as long as the table's, so `place` has room.
    fn snapshot(&self, now: u64) -> NetConfig {
        let over = |link: Option<Link>| {
            let lease = link.and_then(|link| self.lease(link));
            lease.is_some_and(|lease| lease.expires_at != NEVER && now >= lease.expires_at)
        };
        let mut config = NetConfig {
            ports: self.ports.map(|port| PortNow {
                up: port.up,
                linked: port.linked,
                bonded: port.bonded,
                mtu: port.mtu as u16,
            }),
            port_count: self.names.ports,
            loopback_up: self.loopback_up,
            loopback_mtu: self.loopback_mtu,
            loopback6: self.loopback6,
            ..NetConfig::EMPTY
        };
        for &Tunnel { index, kind, mac, mtu, .. } in self.tunnels.as_slice().iter().filter(|tunnel| tunnel.up) {
            let tunnel = TunnelNow { index, kind, mac, mtu: mtu as u16 };
            let _ = config.tunnels.place(config.tunnels.len(), tunnel);
        }
        let visible = |address: &&Address| {
            !(address.leased && over(Some(address.link))) && (address.valid_until == NEVER || now < address.valid_until)
        };
        for address in self.addresses().iter().filter(visible) {
            if address.link.is_port() && config.ip_addr == ANY {
                config.ip_addr = address.ip;
            }
            if address.ip[0] != 127 {
                let broadcast = match address.broadcast {
                    _ if !self.is_up(address.link) => ANY,
                    // It says that it has none, and as on Linux takes what is to all.
                    ANY if self.points(address.link) && address.peer != ANY => {
                        broadcast_of(address.link, address.peer, address.mask)
                    }
                    broadcast => broadcast,
                };
                let at = config.locals.len();
                let bits = if address.link == Link::Loopback { address.bits() } else { 32 };
                let inner = address.scope == SCOPE_HOST;
                let _ = config.locals.place(at, Local { link: address.link, ip: address.ip, bits, inner, broadcast });
            }
        }
        // What an interface without an address of its own sends is from another's.
        let others = self.addresses().iter().filter(visible).find(|address| address.scope == SCOPE_GLOBAL);
        let mut tables: List<(u32, u8, u8), MAX_ROUTES> = List::new((0, 0, 0));
        for route in self.routes().iter().filter(|route| !(route.leased && over(route.link))) {
            if route.table == MAIN && route.mask == ANY && config.gateway == ANY {
                config.gateway = route.gateway;
            }
            let near = route.gateway == ANY;
            let via = if near { route.dst } else { route.gateway };
            let on_link = self.addresses().iter().filter(visible).filter(|address| Some(address.link) == route.link);
            // The best is of the neighbor's network, where the route of an address to that
            // network has it whatever its scope, and not for old flows alone.
            let worth = |address: &Address| {
                let fresh = !address.deprecated && now < address.preferred_until;
                let within = in_subnet(via, masked(address.peer, address.mask), address.mask);
                (address.reaches(near) || near && within).then_some((!within, !fresh))
            };
            let source = match route.source {
                ANY => on_link.filter_map(|address| Some((worth(address)?, address.ip))).min_by_key(|(worth, _)| *worth),
                source => Some(((false, false), source)),
            };
            let at = config.hops.len() as u8;
            match tables.as_mut_slice().last_mut().filter(|(table, ..)| *table == route.table) {
                Some((_, _, to)) => *to = at + 1,
                None => _ = tables.place(tables.len(), (route.table, at, at + 1)),
            }
            let _ = config.hops.place(
                at.into(),
                Hop {
                    dst: route.dst,
                    bits: u32::from_be_bytes(route.mask).count_ones() as u8,
                    gateway: route.gateway,
                    source: source.map(|(_, ip)| ip).or(others.map(|other| other.ip)).unwrap_or(ANY),
                    mtu: u16::try_from(route.mtu).unwrap_or(u16::MAX),
                    link: route.link,
                    table: route.table,
                },
            );
        }
        self.set_rules(&mut config, &tables);
        config
    }
}

fn masked(addr: [u8; 4], mask: [u8; 4]) -> [u8; 4] {
    (u32::from_be_bytes(addr) & u32::from_be_bytes(mask)).to_be_bytes()
}

fn in_subnet(addr: [u8; 4], network: [u8; 4], mask: [u8; 4]) -> bool {
    masked(addr, mask) == network
}

/// A netmask's one bits precede its 0 bits.
fn contiguous(mask: [u8; 4]) -> bool {
    let mask = u32::from_be_bytes(mask);
    mask.leading_ones() == mask.count_ones()
}

/// RFC 791 section 3.2's address classes A, B, and C.
fn class_mask(ip: [u8; 4]) -> [u8; 4] {
    match ip[0] {
        0..=127 => [255, 0, 0, 0],
        128..=191 => [255, 255, 0, 0],
        _ => [255, 255, 255, 0],
    }
}

/// The directed broadcast address of `ip`'s network. Loopback does not have
/// one, and neither does a /31 (RFC 3021) or /32.
fn broadcast_of(link: Link, ip: [u8; 4], mask: [u8; 4]) -> [u8; 4] {
    let mask = u32::from_be_bytes(mask);
    if link == Link::Loopback || mask.count_ones() >= 31 {
        return ANY;
    }
    (u32::from_be_bytes(ip) | !mask).to_be_bytes()
}
