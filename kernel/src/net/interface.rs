//! The interface table: `lo`, `eth0`, and the tunnel devices (`tunnel_table.rs`),
//! their IPv4 addresses, and the IPv4 routes through them. Pure state. `net/mod.rs` holds the one table behind
//! its lock, `netdevice` applies the netdevice(7) and route(8) requests to it,
//! and `config_rows` prints it.
//!
//! Errors are the errnos Linux returned for the same request, observed in a
//! container and recorded in `tools/net-host-tests/src/interface_checks.rs`.

use crate::syscall::errno::{
    EADDRNOTAVAIL, EBUSY, EEXIST, EINVAL, ENETDOWN, ENETUNREACH, ENOBUFS, ENODEV, ENOENT, EOPNOTSUPP,
    ESRCH,
};

#[path = "tunnel_table.rs"]
mod tunnel_table;
pub use tunnel_table::*;

/// netdevice(7): the size of `ifr_name`, its terminating NUL included.
pub const IFNAMSIZ: usize = 16;
pub type Name = [u8; IFNAMSIZ];

/// `lo`, `eth0`'s own address, and six more.
pub const MAX_ADDRESSES: usize = 8;
pub const MAX_ROUTES: usize = 20;
/// Link-layer multicast addresses `eth0` keeps; SIOCADDMULTI past them is ENOBUFS.
pub const MAX_MULTICAST: usize = 16;
/// Routes a DHCP lease can bring beside its default route.
pub const LEASE_EXTRA_ROUTES: usize = 4;
/// Route slots that routes added by hand and aliases leave free, for the route
/// to the network of `eth0`'s own address and a DHCP lease's routes.
const LEASE_ROUTES: usize = 2 + LEASE_EXTRA_ROUTES;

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

/// A network interface.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Link {
    Loopback,
    Ethernet,
    /// The tunnel device with this index.
    Tunnel(u16),
}

impl Link {
    /// netdevice(7)'s interface index, which a rename keeps.
    pub const fn index(self) -> i32 {
        match self {
            Link::Loopback => 1,
            Link::Ethernet => 2,
            Link::Tunnel(index) => index as i32,
        }
    }
}

/// The interfaces' names. `lo` and `eth0` have theirs at each boot, and a tunnel
/// device has what it was made with; SIOCSIFNAME changes one (netdevice(7)).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Names {
    loopback: Name,
    ethernet: Name,
    tunnels: List<(u16, Name), MAX_TUNNELS>,
}

impl Names {
    pub const DEFAULT: Names =
        Names { loopback: name("lo"), ethernet: name("eth0"), tunnels: List::new((0, [0; IFNAMSIZ])) };

    /// The interfaces there are, in the order of their indexes.
    pub fn links(&self) -> impl Iterator<Item = Link> + Clone + '_ {
        let tunnels = self.tunnels.as_slice().iter().map(|(index, _)| Link::Tunnel(*index));
        [Link::Loopback, Link::Ethernet].into_iter().chain(tunnels)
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
            Link::Ethernet => &self.ethernet,
            Link::Tunnel(index) => {
                let named = self.tunnels.as_slice().iter().find(|(other, _)| *other == index);
                named.map_or(NOBODY, |(_, name)| name)
            }
        }
    }

    fn set(&mut self, link: Link, name: Name) {
        match link {
            Link::Loopback => self.loopback = name,
            Link::Ethernet => self.ethernet = name,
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
    len: usize,
}

impl<T: Copy + PartialEq, const N: usize> PartialEq for List<T, N> {
    fn eq(&self, other: &Self) -> bool {
        self.as_slice() == other.as_slice()
    }
}

impl<T: Copy + Eq, const N: usize> Eq for List<T, N> {}

impl<T: Copy, const N: usize> List<T, N> {
    const fn new(fill: T) -> Self {
        Self { items: [fill; N], len: 0 }
    }

    pub fn as_slice(&self) -> &[T] {
        &self.items[..self.len]
    }

    fn as_mut_slice(&mut self) -> &mut [T] {
        &mut self.items[..self.len]
    }

    /// Put `item` at `at`, ahead of what is there. ENOBUFS when the list is full.
    fn place(&mut self, at: usize, item: T) -> Result<(), i32> {
        if self.len >= N {
            return Err(ENOBUFS);
        }
        self.items.copy_within(at..self.len, at + 1);
        self.items[at] = item;
        self.len += 1;
        Ok(())
    }

    fn remove(&mut self, at: usize) -> T {
        let item = self.items[at];
        self.items.copy_within(at + 1..self.len, at);
        self.len -= 1;
        item
    }

    fn retain(&mut self, mut keep: impl FnMut(&T) -> bool) {
        let mut kept = 0;
        for at in 0..self.len {
            let item = self.items[at];
            if keep(&item) {
                self.items[kept] = item;
                kept += 1;
            }
        }
        self.len = kept;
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
        leased: false,
        added: false,
    };

    pub fn leased(&self) -> bool {
        self.leased
    }

    /// True for an interface's own address, as opposed to one added beside it
    /// and an alias's, whose label is the interface's name, a colon, and more.
    fn own(&self) -> bool {
        !self.added && !text(&self.label).contains(&b':')
    }

    /// Whether it is the one that `eth0` has of itself, or DHCP gives it.
    fn is_ethernets(&self) -> bool {
        self.link == Link::Ethernet && self.own()
    }

    /// The network that its interface has a route to because of this address. The
    /// stack delivers `lo`'s itself, and a /32 without another end holds only the
    /// address.
    pub fn network(&self) -> Option<(Link, [u8; 4], [u8; 4])> {
        let alone = self.mask == ALL_ONES && self.peer == self.ip;
        let routed = self.link != Link::Loopback && self.peer != ANY && !alone;
        routed.then(|| (self.link, masked(self.peer, self.mask), self.mask))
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
        leased: false,
    };

    /// Whether it leads the same way as `other`, whoever made either.
    fn same_way(&self, other: &Self) -> bool {
        self.same_place(other) && (self.gateway, self.link) == (other.gateway, other.link)
    }

    fn same_place(&self, other: &Self) -> bool {
        (self.dst, self.mask, self.metric) == (other.dst, other.mask, other.metric)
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

    /// Longer prefixes first, then lower metrics.
    fn rank(&self) -> (u32, u32) {
        (32 - u32::from_be_bytes(self.mask).count_ones(), self.metric)
    }
}

/// An address packets are accepted for, and its subnet's broadcast address.
#[derive(Clone, Copy, Debug)]
struct Local {
    link: Link,
    ip: [u8; 4],
    broadcast: [u8; 4],
}

/// A route as output uses it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hop {
    dst: [u8; 4],
    mask: [u8; 4],
    gateway: [u8; 4],
    /// The address a new flow through this route is sent from.
    pub source: [u8; 4],
    pub link: Option<Link>,
}

impl Hop {
    /// The address to resolve for a packet to `dst` sent through this route.
    pub fn next_hop(&self, dst: [u8; 4]) -> [u8; 4] {
        if self.gateway == ANY {
            dst
        } else {
            self.gateway
        }
    }

    /// True when the destination is on the interface's own network.
    pub fn on_link(&self) -> bool {
        self.gateway == ANY
    }
}

/// What the packet paths need of the table, copied out of its lock.
#[derive(Clone, Copy, Debug)]
pub struct NetConfig {
    /// `eth0`'s first address; 0.0.0.0 until it has one.
    pub ip_addr: [u8; 4],
    /// The default route's gateway; 0.0.0.0 without a default route.
    pub gateway: [u8; 4],
    /// `eth0`'s MTU.
    pub mtu: u16,
    /// `eth0` and `lo` are up.
    pub up: bool,
    pub loopback_up: bool,
    /// `lo`'s MTU, and whether it has kept `::1` under it.
    pub loopback_mtu: u32,
    pub loopback6: bool,
    /// The tunnel devices that are up.
    tunnels: List<Tunnel, MAX_TUNNELS>,
    locals: List<Local, MAX_ADDRESSES>,
    /// Ordered as a lookup tries them.
    hops: List<Hop, MAX_ROUTES>,
}

impl NetConfig {
    const EMPTY: NetConfig = NetConfig {
        ip_addr: ANY,
        gateway: ANY,
        mtu: MAX_MTU as u16,
        up: true,
        loopback_up: true,
        loopback_mtu: LOOPBACK_MTU,
        loopback6: true,
        tunnels: List::new(Tunnel::NONE),
        locals: List::new(Local { link: Link::Loopback, ip: ANY, broadcast: ANY }),
        hops: List::new(Hop { dst: ANY, mask: ANY, gateway: ANY, source: ANY, link: None }),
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
            Link::Ethernet => self.mtu,
            Link::Tunnel(index) => self.tunnel(index).map_or(0, |tunnel| tunnel.mtu as u16),
        }
    }

    pub fn is_up(&self, link: Link) -> bool {
        match link {
            Link::Loopback => self.loopback_up,
            Link::Ethernet => self.up,
            Link::Tunnel(index) => self.tunnel(index).is_some(),
        }
    }

    /// The tunnel device with this index, while it is up.
    pub fn tunnel(&self, index: u16) -> Option<&Tunnel> {
        self.tunnels.as_slice().iter().find(|tunnel| tunnel.index == index)
    }

    /// The tunnel devices that are up.
    pub fn tunnels(&self) -> &[Tunnel] {
        self.tunnels.as_slice()
    }

    /// Whether `link` is a TUN that is up: it has one other end, and no neighbors to
    /// ask for.
    pub fn points(&self, link: Link) -> bool {
        matches!(link, Link::Tunnel(index) if self.tunnel(index).is_some_and(|tunnel| tunnel.kind == Kind::Tun))
    }

    /// True when `eth0` has an address.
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

    /// True for an interface address other than the loopback network's.
    pub fn owns(&self, addr: [u8; 4]) -> bool {
        self.locals.as_slice().iter().any(|local| local.ip == addr)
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

    /// The route to `dst`, if a route matches and does not refuse it: the
    /// longest matching prefix, the lowest metric within it.
    pub fn route(&self, dst: [u8; 4]) -> Option<&Hop> {
        self.hops
            .as_slice()
            .iter()
            .find(|hop| in_subnet(dst, hop.dst, hop.mask))
            .filter(|hop| hop.link.is_some())
    }

    /// The interface whose address `addr` is.
    pub fn link_of(&self, addr: [u8; 4]) -> Option<Link> {
        self.locals.as_slice().iter().find(|local| local.ip == addr).map(|local| local.link)
    }

    /// True when `link` has an address.
    pub fn has_address_on(&self, link: Link) -> bool {
        self.locals.as_slice().iter().any(|local| local.link == link)
    }

    /// The first address of `link`; `eth0`'s for one without any.
    pub fn address_on(&self, link: Link) -> [u8; 4] {
        let local = self.locals.as_slice().iter().find(|local| local.link == link);
        local.map_or(self.ip_addr, |local| local.ip)
    }

    /// The interface all of whose hosts `dst` is, while it is up: `eth0`'s hosts
    /// are all that 255.255.255.255 names.
    pub fn broadcasts_on(&self, dst: [u8; 4]) -> Option<Link> {
        if dst == ALL_ONES || dst == LOOPBACK_BROADCAST {
            return self.up.then_some(Link::Ethernet);
        }
        let local = self.locals.as_slice().iter().find(|local| dst != ANY && local.broadcast == dst);
        local.map(|local| local.link)
    }

    /// The interface a packet to `dst` leaves by, if IP output has a way to it.
    pub fn link_to(&self, dst: [u8; 4]) -> Option<Link> {
        if self.is_local(dst) {
            self.loops().then_some(Link::Loopback)
        } else if let Some(link) = self.broadcasts_on(dst) {
            Some(link)
        } else {
            self.route(dst).and_then(|hop| hop.link)
        }
    }

    /// Whether IP output has a way to `dst`, broadcast included.
    pub fn reaches(&self, dst: [u8; 4]) -> bool {
        self.link_to(dst).is_some()
    }

    /// The address a new flow to `dst` is sent from: 127.0.0.1 to the loopback
    /// network, `dst` itself when it is this host's, else its route's.
    pub fn source(&self, dst: [u8; 4]) -> [u8; 4] {
        if dst[0] == 127 {
            LOCALHOST
        } else if self.owns(dst) {
            dst
        } else {
            self.route(dst).map_or(self.ip_addr, |hop| hop.source)
        }
    }
}

/// The addressing a DHCP lease assigns `eth0`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Lease {
    pub ip: [u8; 4],
    pub mask: [u8; 4],
    /// 0.0.0.0 when the server named no router. It need not be on the network of
    /// `ip`: a machine with a netmask of 32 bits has no other host on its own.
    pub gateway: [u8; 4],
    pub routes: [Option<LeaseRoute>; LEASE_EXTRA_ROUTES],
    /// The MTU of the network, when the server named one that `eth0` can have.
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
}

pub struct Table {
    up: bool,
    loopback_up: bool,
    loopback_mtu: u32,
    loopback6: bool,
    mtu: u32,
    addresses: List<Address, MAX_ADDRESSES>,
    /// Ordered by `Route::rank`, the newest first among equals.
    routes: List<Route, MAX_ROUTES>,
    lease: Option<Lease>,
    config: NetConfig,
    names: Names,
    tunnels: List<Tunnel, MAX_TUNNELS>,
    /// The index of the tunnel device made last.
    last_index: u16,
    /// `eth0`'s link-layer multicast list (netdevice(7) SIOCADDMULTI).
    multicast: List<[u8; 6], MAX_MULTICAST>,
}

impl Table {
    /// `lo` configured, and `eth0` up without an address.
    pub const fn new() -> Self {
        let mut addresses = List::new(Address::LOOPBACK);
        addresses.len = 1;
        Self {
            up: true,
            loopback_up: true,
            loopback_mtu: LOOPBACK_MTU,
            loopback6: true,
            mtu: MAX_MTU,
            addresses,
            routes: List::new(Route::EMPTY),
            lease: None,
            config: NetConfig::EMPTY,
            names: Names::DEFAULT,
            tunnels: List::new(Tunnel::NONE),
            last_index: 2,
            multicast: List::new([0; 6]),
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
        Ok(())
    }

    /// The link-layer multicast addresses `eth0` takes.
    pub fn multicast(&self) -> &[[u8; 6]] {
        self.multicast.as_slice()
    }

    /// SIOCADDMULTI and SIOCDELMULTI on `link` with `mac`. As Linux answered:
    /// `lo` keeps no list (EINVAL), an address already on the list is not
    /// added twice, and deleting one that is not there is ENOENT. ENOBUFS once
    /// `MAX_MULTICAST` are listed. Returns whether the list changed.
    pub fn change_multicast(&mut self, link: Link, mac: [u8; 6], add: bool) -> Result<bool, i32> {
        if link != Link::Ethernet {
            return Err(EINVAL);
        }
        let at = self.multicast().iter().position(|listed| *listed == mac);
        match (add, at) {
            (true, Some(_)) => Ok(false),
            (true, None) if self.multicast.len >= MAX_MULTICAST => Err(ENOBUFS),
            (true, None) => {
                self.multicast.place(self.multicast.len, mac)?;
                Ok(true)
            }
            (false, Some(at)) => {
                self.multicast.remove(at);
                Ok(true)
            }
            (false, None) => Err(ENOENT),
        }
    }

    /// The packet paths' view. A lease stops counting at its expiry even when
    /// the DHCP worker has not removed it yet; `now` is read only for a lease.
    pub fn config(&self, now: impl FnOnce() -> u64) -> NetConfig {
        match self.lease {
            Some(lease) if lease.expires_at != u64::MAX && now() >= lease.expires_at => {
                self.snapshot(false)
            }
            _ => self.config,
        }
    }

    pub fn is_up(&self, link: Link) -> bool {
        match link {
            Link::Loopback => self.loopback_up,
            Link::Ethernet => self.up,
            Link::Tunnel(_) => self.tunnel(link).is_some_and(|tunnel| tunnel.up),
        }
    }

    pub fn mtu(&self, link: Link) -> u32 {
        match link {
            Link::Loopback => self.loopback_mtu,
            Link::Ethernet => self.mtu,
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

    pub fn routes(&self) -> &[Route] {
        self.routes.as_slice()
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
    /// replacing the one it had; 0.0.0.0 removes it. Returns whether `eth0`'s own
    /// address was set, which takes it from DHCP.
    pub fn set_address(&mut self, name: &Name, ip: [u8; 4]) -> Result<bool, i32> {
        let link = self.names.of(name)?;
        let label = label(name);
        let own = !text(&label).contains(&b':');
        let at = self.position(name);
        let takes_over = link == Link::Ethernet && own;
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
                self.take_over_lease();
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
            leased: false,
            added: false,
        };
        self.room_for_address(&address, at)?;
        let slot = match at {
            Some(at) => {
                self.remove_address(at);
                at
            }
            None if takes_over => self.ethernet_front(),
            None => self.addresses.len,
        };
        self.addresses.place(slot, address)?;
        self.connect(address);
        self.refresh();
        Ok(takes_over)
    }

    /// Add an address beside those the interface has, for the network with its
    /// netmask.
    pub fn add_address(&mut self, request: &AddressRequest) -> Result<(), i32> {
        let AddressRequest { link, ip, mask, broadcast, label, peer } = *request;
        let (mask, peer) = (mask.unwrap_or(ALL_ONES), peer.unwrap_or(ip));
        if ip[0] == 0 || ip[0] >= 224 || !contiguous(mask) {
            return Err(EINVAL);
        }
        let label = label.unwrap_or(*self.names.get(link));
        if self.names.of(&label)? != link {
            return Err(EINVAL);
        }
        if self.addresses().iter().any(|old| old.place() == (link, ip, peer, mask)) {
            return Err(EEXIST);
        }
        self.room_beside_a_lease()?;
        let broadcast = broadcast.unwrap_or(self.first_broadcast(link, peer, mask));
        let address = Address { link, label, ip, peer, mask, broadcast, leased: false, added: true };
        self.room_for_address(&address, None)?;
        self.addresses.place(self.addresses.len, address)?;
        self.connect(address);
        self.refresh();
        Ok(())
    }

    /// Give an address that is there the request's broadcast address. One that
    /// is left out stays as it is. EOPNOTSUPP for another label: whose address
    /// it is follows from that.
    pub fn replace_address(&mut self, request: &AddressRequest) -> Result<(), i32> {
        let peer = request.peer.unwrap_or(request.ip);
        let place = (request.link, request.ip, peer, request.mask.unwrap_or(ALL_ONES));
        let at = self.addresses().iter().position(|old| old.place() == place);
        let address = &mut self.addresses.items[at.ok_or(EADDRNOTAVAIL)?];
        if request.label.is_some_and(|name| label(&name) != address.label) {
            return Err(EOPNOTSUPP);
        }
        address.broadcast = request.broadcast.unwrap_or(address.broadcast);
        self.refresh();
        Ok(())
    }

    /// Delete an address. Returns whether it was `eth0`'s own, which takes it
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
        Ok(address.is_ethernets())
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
                    self.addresses.place(self.addresses.len, Address::LOOPBACK)?;
                }
                self.loopback_up = up;
                self.loopback6 = up && self.loopback_mtu >= super::ipv6::MIN_MTU as u32;
            }
            Link::Ethernet => self.up = up,
            Link::Tunnel(_) => self.tunnel_mut(link).ok_or(ENODEV)?.up = up,
        }
        if up {
            let addresses = self.addresses;
            for address in addresses.as_slice().iter().filter(|address| address.link == link) {
                self.connect(*address);
            }
            if link == Link::Ethernet {
                self.add_lease_routes();
            }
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
            Link::Ethernet => (MIN_MTU..=MAX_MTU).contains(&mtu),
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
            Link::Ethernet => self.mtu = mtu,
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
            leased: false,
        };
        if request.flags & RTF_REJECT == 0 {
            if request.flags & RTF_GATEWAY != 0 {
                let gateway = request.gateway;
                if gateway == ANY || self.config.is_local(gateway) {
                    return Err(EINVAL);
                }
                let link = if request.on_link {
                    request.link.ok_or(ENODEV)?
                } else {
                    let hop = self.config.route(gateway).filter(|hop| hop.on_link());
                    hop.and_then(|hop| hop.link).ok_or(ENETUNREACH)?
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
        self.refresh();
        Ok(())
    }

    /// Delete the first route the request describes; a gateway, metric,
    /// interface, or protocol it leaves out matches any.
    pub fn delete_route(&mut self, request: &RouteRequest) -> Result<(), i32> {
        let mask = request.mask()?;
        let at = self
            .routes()
            .iter()
            .position(|route| {
                route.dst == request.dst
                    && route.mask == mask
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

    /// Configure `eth0` from `lease`. A renewal of the same configuration only
    /// moves its expiry, so a default route the administrator deleted stays
    /// deleted, unless `reinstall` says the link came back. An error leaves
    /// `eth0` without an address, for `clear_lease` to end.
    pub fn set_lease(&mut self, lease: Lease, reinstall: bool) -> Result<(), i32> {
        let held = self.lease.filter(|old| {
            Lease { expires_at: lease.expires_at, ..*old } == lease
        });
        self.lease = Some(lease);
        if held.is_some() && !reinstall {
            return Ok(());
        }
        // Held and reinstalled, the address stays, so routes added by hand do.
        let kept = self.addresses().iter().find(|address| {
            address.leased && (address.ip, address.mask) == (lease.ip, lease.mask)
        });
        let address = match kept.copied() {
            Some(address) => address,
            None => {
                while let Some(at) = self.own_address() {
                    self.remove_address(at);
                }
                let address = Address {
                    link: Link::Ethernet,
                    label: *self.names.get(Link::Ethernet),
                    ip: lease.ip,
                    peer: lease.ip,
                    mask: lease.mask,
                    broadcast: broadcast_of(Link::Ethernet, lease.ip, lease.mask),
                    leased: true,
                    added: false,
                };
                // One that was added is the lease's now.
                let same = |old: &Address| old.link == Link::Ethernet && (old.ip, old.mask) == (lease.ip, lease.mask);
                if let Some(at) = self.addresses().iter().position(same) {
                    self.remove_address(at);
                }
                self.addresses.place(self.ethernet_front(), address)?;
                address
            }
        };
        self.routes.retain(|route| !route.leased);
        self.connect(address);
        self.add_lease_routes();
        if let Some(mtu) = lease.mtu {
            self.mtu = u32::from(mtu).clamp(MIN_MTU, MAX_MTU);
        }
        self.refresh();
        Ok(())
    }

    /// Add the lease's default route, if it has one, and its other routes, as far
    /// as there is room, unless `eth0` is down.
    fn add_lease_routes(&mut self) {
        let Some(lease) = self.lease.filter(|_| self.up) else {
            return;
        };
        let default = (lease.gateway != ANY).then_some(LeaseRoute { dst: ANY, mask: ANY, gateway: lease.gateway });
        for route in [default].into_iter().chain(lease.routes).flatten() {
            let _ = self.insert_route(Route {
                dst: route.dst,
                mask: route.mask,
                gateway: route.gateway,
                link: Some(Link::Ethernet),
                protocol: BY_DHCP,
                leased: true,
                ..Route::EMPTY
            });
        }
    }

    /// Remove the lease's address and routes, and the MTU it named.
    pub fn clear_lease(&mut self) {
        if self.lease.take().is_some_and(|lease| lease.mtu.is_some()) {
            self.mtu = MAX_MTU;
        }
        if let Some(at) = self.addresses().iter().position(|address| address.leased) {
            self.remove_address(at);
        }
        self.routes.retain(|route| !route.leased);
        self.refresh();
    }

    /// Configure `eth0` without DHCP, replacing what it had.
    pub fn set_static(&mut self, ip: [u8; 4], mask: [u8; 4], gateway: [u8; 4]) -> Result<(), i32> {
        let routes = [None; LEASE_EXTRA_ROUTES];
        self.set_lease(Lease { ip, mask, gateway, routes, mtu: None, expires_at: u64::MAX }, true)?;
        self.take_over_lease();
        Ok(())
    }

    /// Keep the lease's address and routes, and forget they were leased.
    fn take_over_lease(&mut self) {
        self.lease = None;
        for address in &mut self.addresses.items[..self.addresses.len] {
            address.leased = false;
        }
        for route in &mut self.routes.items[..self.routes.len] {
            route.leased = false;
            if route.protocol == BY_DHCP {
                route.protocol = BY_HAND;
            }
        }
        self.refresh();
    }

    /// The DHCP lease that configures `eth0`.
    pub fn lease(&self) -> Option<Lease> {
        self.lease
    }

    fn own_address(&self) -> Option<usize> {
        self.addresses().iter().position(Address::is_ethernets)
    }

    fn has_own_address(&self) -> bool {
        self.own_address().is_some()
    }

    /// ENOBUFS unless one more address, which is not `eth0`'s own, leaves a slot
    /// for that one: a lease can bring it at any time.
    fn room_beside_a_lease(&self) -> Result<(), i32> {
        if self.addresses.len + usize::from(!self.has_own_address()) >= MAX_ADDRESSES {
            return Err(ENOBUFS);
        }
        Ok(())
    }

    /// Where `eth0`'s own address goes: ahead of its aliases.
    fn ethernet_front(&self) -> usize {
        let first = self.addresses().iter().position(|address| address.link == Link::Ethernet);
        first.unwrap_or(self.addresses.len)
    }

    /// Whether the route to the network of `address`, in place of the one at
    /// `replacing`, fits. `eth0`'s own address has a slot kept for it.
    fn room_for_address(&self, address: &Address, replacing: Option<usize>) -> Result<(), i32> {
        if address.is_ethernets() || address.network().is_none() {
            return Ok(());
        }
        self.room_for_route(replacing)
    }

    /// ENOBUFS unless one more route leaves `LEASE_ROUTES` slots free. Counted
    /// are the routes added by hand, and one for each alias, whose route comes
    /// back when the interface does; the alias at `replacing` is on its way out.
    fn room_for_route(&self, replacing: Option<usize>) -> Result<(), i32> {
        let connected = |route: &Route| {
            route.gateway == ANY
                && route.metric == 0
                && route.link.is_some_and(|link| {
                    self.addresses().iter().any(|a| a.network() == Some((link, route.dst, route.mask)))
                })
        };
        let by_hand = self.routes().iter().filter(|route| !route.leased && !connected(route));
        let aliases = self.addresses().iter().enumerate().filter(|(at, address)| {
            !address.is_ethernets() && address.network().is_some() && Some(*at) != replacing
        });
        if by_hand.count() + aliases.count() + 1 > MAX_ROUTES - LEASE_ROUTES {
            return Err(ENOBUFS);
        }
        Ok(())
    }

    fn insert_route(&mut self, route: Route) -> Result<(), i32> {
        let at = self.routes().iter().position(|old| old.rank() >= route.rank());
        self.routes.place(at.unwrap_or(self.routes.len), route)
    }

    /// Add the route to `address`'s own network, unless the interface is down
    /// or another address brought it, as far as there is room.
    fn connect(&mut self, address: Address) {
        let Some((link, dst, mask)) = address.network().filter(|_| self.is_up(address.link)) else {
            return;
        };
        if self.connected(link, dst, mask).is_none() {
            let _ = self.insert_route(Route {
                dst,
                mask,
                link: Some(link),
                leased: address.leased,
                ..Route::EMPTY
            });
        }
    }

    fn connected(&self, link: Link, dst: [u8; 4], mask: [u8; 4]) -> Option<usize> {
        self.routes().iter().position(|route| {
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

    /// Remove an address and the route to its network. An interface's last address
    /// takes the rest of its routes along; `lo` keeps those.
    fn remove_address(&mut self, at: usize) {
        let address = self.addresses.remove(at);
        self.disconnect(address);
        if address.link != Link::Loopback && !self.addresses().iter().any(|other| other.link == address.link) {
            self.routes.retain(|route| route.link != Some(address.link));
        }
    }

    fn refresh(&mut self) {
        self.config = self.snapshot(true);
    }

    /// The packet paths' view, with or without what the lease brought. Its lists
    /// are as long as the table's, so `place` has room.
    fn snapshot(&self, leased: bool) -> NetConfig {
        let mut config = NetConfig {
            mtu: self.mtu as u16,
            up: self.up,
            loopback_up: self.loopback_up,
            loopback_mtu: self.loopback_mtu,
            loopback6: self.loopback6,
            ..NetConfig::EMPTY
        };
        for tunnel in self.tunnels.as_slice().iter().filter(|tunnel| tunnel.up) {
            let _ = config.tunnels.place(config.tunnels.len, *tunnel);
        }
        let visible = |address: &&Address| leased || !address.leased;
        for address in self.addresses().iter().filter(visible) {
            if address.link == Link::Ethernet && config.ip_addr == ANY {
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
                let at = config.locals.len;
                let _ = config.locals.place(at, Local { link: address.link, ip: address.ip, broadcast });
            }
        }
        for route in self.routes().iter().filter(|route| leased || !route.leased) {
            if route.mask == ANY && config.gateway == ANY {
                config.gateway = route.gateway;
            }
            let via = if route.gateway == ANY { route.dst } else { route.gateway };
            let mut on_link = self
                .addresses()
                .iter()
                .filter(visible)
                .filter(|address| Some(address.link) == route.link);
            let first = on_link.clone().next();
            let source = on_link
                .find(|address| in_subnet(via, masked(address.peer, address.mask), address.mask))
                .or(first)
                .map_or(ANY, |address| address.ip);
            let at = config.hops.len;
            let _ = config.hops.place(
                at,
                Hop {
                    dst: route.dst,
                    mask: route.mask,
                    gateway: route.gateway,
                    source,
                    link: route.link,
                },
            );
        }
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
