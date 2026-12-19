//! The interface table: `lo` and `eth0`, their IPv4 addresses, and the IPv4
//! routes through them. Pure state. `net/mod.rs` holds the one table behind
//! its lock, `netdevice` applies the netdevice(7) and route(8) requests to it,
//! and `config_rows` prints it.
//!
//! Errors are the errnos Linux returned for the same request, observed in a
//! container and recorded in `tools/net-host-tests/src/interface_checks.rs`.

use crate::syscall::errno::{
    EADDRNOTAVAIL, EEXIST, EINVAL, ENETDOWN, ENETUNREACH, ENOBUFS, ENODEV, EOPNOTSUPP, ESRCH,
};

/// netdevice(7): the size of `ifr_name`, its terminating NUL included.
pub const IFNAMSIZ: usize = 16;
pub type Name = [u8; IFNAMSIZ];

/// `lo`, `eth0`'s own address, and six more.
pub const MAX_ADDRESSES: usize = 8;
pub const MAX_ROUTES: usize = 16;
/// Route slots that routes added by hand and aliases leave free, for the route
/// to the network of `eth0`'s own address and a DHCP lease's default route.
const LEASE_ROUTES: usize = 2;

/// The smallest interface MTU: the datagram RFC 791 requires an internet
/// module to forward unfragmented.
pub const MIN_MTU: u32 = 68;
pub const MAX_MTU: u32 = super::ethernet::ETHERNET_MTU as u32;
/// Loopback's fixed MTU, as Linux reports for `lo`.
pub const LOOPBACK_MTU: u32 = 65536;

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
const LOCALHOST: [u8; 4] = [127, 0, 0, 1];

/// A network interface.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Link {
    Loopback,
    Ethernet,
}

impl Link {
    pub const ALL: [Link; 2] = [Link::Loopback, Link::Ethernet];

    pub const fn name(self) -> &'static str {
        match self {
            Link::Loopback => "lo",
            Link::Ethernet => "eth0",
        }
    }

    /// netdevice(7)'s interface index.
    pub const fn index(self) -> i32 {
        match self {
            Link::Loopback => 1,
            Link::Ethernet => 2,
        }
    }

    pub fn from_index(index: i32) -> Option<Link> {
        Link::ALL.into_iter().find(|link| link.index() == index)
    }

    /// The interface `name` names, by itself or through a label such as
    /// `eth0:1`. ENODEV for any other name.
    pub fn of(name: &Name) -> Result<Link, i32> {
        let base = text(name).split(|&byte| byte == b':').next().unwrap_or(&[]);
        Link::ALL
            .into_iter()
            .find(|link| link.name().as_bytes() == base)
            .ok_or(ENODEV)
    }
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

impl<T: Copy, const N: usize> List<T, N> {
    const fn new(fill: T) -> Self {
        Self { items: [fill; N], len: 0 }
    }

    pub fn as_slice(&self) -> &[T] {
        &self.items[..self.len]
    }

    fn place(&mut self, at: usize, item: T) {
        assert!(self.len < N && at <= self.len, "the caller checked for room");
        self.items.copy_within(at..self.len, at + 1);
        self.items[at] = item;
        self.len += 1;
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
    pub mask: [u8; 4],
    /// 0.0.0.0 when the interface or the prefix has no broadcast address.
    pub broadcast: [u8; 4],
    /// Assigned by the DHCP lease, and gone when it expires.
    leased: bool,
}

impl Address {
    const LOOPBACK: Address = Address {
        link: Link::Loopback,
        label: name("lo"),
        ip: LOCALHOST,
        mask: [255, 0, 0, 0],
        broadcast: ANY,
        leased: false,
    };

    /// True for an interface's own address, as opposed to an alias's.
    fn own(&self) -> bool {
        self.label == name(self.link.name())
    }

    /// The network `eth0` has a route to because of this address. The stack
    /// delivers `lo`'s itself, and a /32 holds only the address.
    fn network(&self) -> Option<([u8; 4], [u8; 4])> {
        let routed = self.link == Link::Ethernet && self.mask != ALL_ONES;
        routed.then(|| (masked(self.ip, self.mask), self.mask))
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
    leased: bool,
}

impl Route {
    const EMPTY: Route = Route {
        dst: ANY,
        mask: ANY,
        gateway: ANY,
        metric: 0,
        link: None,
        leased: false,
    };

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
        locals: List::new(Local { ip: ANY, broadcast: ANY }),
        hops: List::new(Hop { dst: ANY, mask: ANY, gateway: ANY, source: ANY, link: None }),
    };

    /// True when `eth0` has an address.
    pub fn has_address(&self) -> bool {
        self.ip_addr != ANY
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

    /// The interface a packet to `dst` leaves by, if IP output has a way to it.
    pub fn link_to(&self, dst: [u8; 4]) -> Option<Link> {
        if self.is_local(dst) {
            self.loopback_up.then_some(Link::Loopback)
        } else if self.up && self.is_broadcast(dst) {
            Some(Link::Ethernet)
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
    /// 0.0.0.0 when the server named no router.
    pub gateway: [u8; 4],
    /// Monotonic nanoseconds.
    pub expires_at: u64,
}

/// A route to add or delete, as `struct rtentry` carries it.
#[derive(Clone, Copy, Debug, Default)]
pub struct RouteRequest {
    pub dst: [u8; 4],
    pub mask: [u8; 4],
    pub gateway: [u8; 4],
    pub flags: u16,
    /// One more than the metric; 0 leaves it out.
    pub metric: i16,
    pub link: Option<Link>,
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
    mtu: u32,
    addresses: List<Address, MAX_ADDRESSES>,
    /// Ordered by `Route::rank`, the newest first among equals.
    routes: List<Route, MAX_ROUTES>,
    lease: Option<Lease>,
    config: NetConfig,
}

impl Table {
    /// `lo` configured, and `eth0` up without an address.
    pub const fn new() -> Self {
        let mut addresses = List::new(Address::LOOPBACK);
        addresses.len = 1;
        Self {
            up: true,
            loopback_up: true,
            mtu: MAX_MTU,
            addresses,
            routes: List::new(Route::EMPTY),
            lease: None,
            config: NetConfig::EMPTY,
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
        }
    }

    pub fn mtu(&self, link: Link) -> u32 {
        match link {
            Link::Loopback => LOOPBACK_MTU,
            Link::Ethernet => self.mtu,
        }
    }

    pub fn addresses(&self) -> &[Address] {
        self.addresses.as_slice()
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
        Link::of(name)?;
        let at = self.position(name).ok_or(EADDRNOTAVAIL)?;
        Ok(&self.addresses.as_slice()[at])
    }

    /// Give `name` the address `ip` with its class's netmask (RFC 791 3.2),
    /// replacing the one it had; 0.0.0.0 removes it. Returns whether `eth0`'s own
    /// address was set, which takes it from DHCP.
    pub fn set_address(&mut self, name: &Name, ip: [u8; 4]) -> Result<bool, i32> {
        let link = Link::of(name)?;
        let label = label(name);
        let own = label == self::name(link.name());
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
        // `eth0`'s own slot stays free for a lease.
        let spare = if takes_over { 0 } else { usize::from(!self.has_own_address()) };
        if at.is_none() && self.addresses.len + spare >= MAX_ADDRESSES {
            return Err(ENOBUFS);
        }
        let mask = class_mask(ip);
        let address = Address {
            link,
            label,
            ip,
            mask,
            broadcast: broadcast_of(link, ip, mask),
            leased: false,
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
        self.addresses.place(slot, address);
        self.connect(address);
        self.refresh();
        Ok(takes_over)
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
        let derived = address.broadcast == broadcast_of(address.link, address.ip, address.mask);
        self.addresses.remove(at);
        self.disconnect(address);
        address.mask = mask;
        if derived {
            address.broadcast = broadcast_of(address.link, address.ip, mask);
        }
        self.addresses.place(at, address);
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
    /// those to its own networks and the lease's default route.
    pub fn set_up(&mut self, name: &Name, up: bool) -> Result<(), i32> {
        let link = Link::of(name)?;
        if label(name) != self::name(link.name()) {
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
            Link::Loopback => self.loopback_up = up,
            Link::Ethernet => self.up = up,
        }
        if up {
            let addresses = self.addresses;
            for address in addresses.as_slice().iter().filter(|address| address.link == link) {
                self.connect(*address);
            }
            if link == Link::Ethernet {
                self.add_lease_gateway();
            }
        } else {
            self.routes.retain(|route| route.link != Some(link));
        }
        self.refresh();
        Ok(())
    }

    pub fn set_mtu(&mut self, name: &Name, mtu: u32) -> Result<(), i32> {
        let valid = match Link::of(name)? {
            Link::Loopback => mtu == LOOPBACK_MTU,
            Link::Ethernet => (MIN_MTU..=MAX_MTU).contains(&mtu),
        };
        if !valid {
            return Err(EINVAL);
        }
        if Link::of(name)? == Link::Ethernet {
            self.mtu = mtu;
            self.refresh();
        }
        Ok(())
    }

    pub fn add_route(&mut self, request: &RouteRequest) -> Result<(), i32> {
        let mask = request.mask()?;
        if request.flags & (RTF_MTU | RTF_WINDOW | RTF_IRTT) != 0 {
            return Err(EOPNOTSUPP);
        }
        let mut route = Route {
            dst: request.dst,
            mask,
            gateway: ANY,
            metric: u32::from(request.metric.max(1) as u16) - 1,
            link: None,
            leased: false,
        };
        if request.flags & RTF_REJECT == 0 {
            if request.flags & RTF_GATEWAY != 0 {
                let gateway = request.gateway;
                if gateway == ANY || self.config.is_local(gateway) {
                    return Err(EINVAL);
                }
                let hop = self.config.route(gateway).filter(|hop| hop.on_link());
                let link = hop.and_then(|hop| hop.link).ok_or(ENETUNREACH)?;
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
        if self.routes().iter().any(|old| Route { leased: false, ..*old } == route) {
            return Err(EEXIST);
        }
        self.room_for_route(None)?;
        self.insert_route(route);
        self.refresh();
        Ok(())
    }

    /// Delete the first route the request describes; a gateway, metric, or
    /// interface it leaves out matches any.
    pub fn delete_route(&mut self, request: &RouteRequest) -> Result<(), i32> {
        let mask = request.mask()?;
        let at = self
            .routes()
            .iter()
            .position(|route| {
                route.dst == request.dst
                    && route.mask == mask
                    && (request.gateway == ANY || route.gateway == request.gateway)
                    && (request.metric <= 0 || route.metric == request.metric as u32 - 1)
                    && (request.link.is_none() || route.link == request.link)
            })
            .ok_or(ESRCH)?;
        self.routes.remove(at);
        self.refresh();
        Ok(())
    }

    /// Configure `eth0` from `lease`. A renewal of the same configuration only
    /// moves its expiry, so a default route the administrator deleted stays
    /// deleted, unless `reinstall` says the link came back.
    pub fn set_lease(&mut self, lease: Lease, reinstall: bool) {
        let held = self.lease.filter(|old| {
            (old.ip, old.mask, old.gateway) == (lease.ip, lease.mask, lease.gateway)
        });
        self.lease = Some(lease);
        if held.is_some() && !reinstall {
            return;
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
                    label: name(Link::Ethernet.name()),
                    ip: lease.ip,
                    mask: lease.mask,
                    broadcast: broadcast_of(Link::Ethernet, lease.ip, lease.mask),
                    leased: true,
                };
                self.addresses.place(self.ethernet_front(), address);
                address
            }
        };
        self.routes.retain(|route| !(route.leased && route.gateway != ANY));
        self.connect(address);
        self.add_lease_gateway();
        self.refresh();
    }

    /// Add the lease's default route, unless `eth0` is down or the lease has no gateway.
    fn add_lease_gateway(&mut self) {
        let Some(lease) = self.lease.filter(|lease| lease.gateway != ANY && self.up) else {
            return;
        };
        if self.routes.len < MAX_ROUTES {
            self.insert_route(Route {
                gateway: lease.gateway,
                link: Some(Link::Ethernet),
                leased: true,
                ..Route::EMPTY
            });
        }
    }

    /// Remove the lease's address and routes.
    pub fn clear_lease(&mut self) {
        self.lease = None;
        if let Some(at) = self.addresses().iter().position(|address| address.leased) {
            self.remove_address(at);
        }
        self.routes.retain(|route| !(route.leased && route.gateway != ANY));
        self.refresh();
    }

    /// Configure `eth0` without DHCP, replacing what it had.
    pub fn set_static(&mut self, ip: [u8; 4], mask: [u8; 4], gateway: [u8; 4]) {
        self.set_lease(Lease { ip, mask, gateway, expires_at: u64::MAX }, true);
        self.take_over_lease();
    }

    /// Keep the lease's address and routes, and forget they were leased.
    fn take_over_lease(&mut self) {
        self.lease = None;
        for address in &mut self.addresses.items[..self.addresses.len] {
            address.leased = false;
        }
        for route in &mut self.routes.items[..self.routes.len] {
            route.leased = false;
        }
        self.refresh();
    }

    fn own_address(&self) -> Option<usize> {
        self.position(&name(Link::Ethernet.name()))
    }

    fn has_own_address(&self) -> bool {
        self.own_address().is_some()
    }

    /// Where `eth0`'s own address goes: ahead of its aliases.
    fn ethernet_front(&self) -> usize {
        let first = self.addresses().iter().position(|address| address.link == Link::Ethernet);
        first.unwrap_or(self.addresses.len)
    }

    /// Whether the route to the network of `address`, in place of the one at
    /// `replacing`, fits. `eth0`'s own address has a slot kept for it.
    fn room_for_address(&self, address: &Address, replacing: Option<usize>) -> Result<(), i32> {
        if address.own() || address.network().is_none() {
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
                && route.link == Some(Link::Ethernet)
                && self.addresses().iter().any(|a| a.network() == Some((route.dst, route.mask)))
        };
        let by_hand = self.routes().iter().filter(|route| !route.leased && !connected(route));
        let aliases = self.addresses().iter().enumerate().filter(|(at, address)| {
            !address.own() && address.network().is_some() && Some(*at) != replacing
        });
        if by_hand.count() + aliases.count() + 1 > MAX_ROUTES - LEASE_ROUTES {
            return Err(ENOBUFS);
        }
        Ok(())
    }

    fn insert_route(&mut self, route: Route) {
        let at = self.routes().iter().position(|old| old.rank() >= route.rank());
        self.routes.place(at.unwrap_or(self.routes.len), route);
    }

    /// Add the route to `address`'s own network, unless the interface is down
    /// or another address brought it.
    fn connect(&mut self, address: Address) {
        let Some((dst, mask)) = address.network().filter(|_| self.up) else {
            return;
        };
        if self.connected(dst, mask).is_none() && self.routes.len < MAX_ROUTES {
            self.insert_route(Route {
                dst,
                mask,
                link: Some(Link::Ethernet),
                leased: address.leased,
                ..Route::EMPTY
            });
        }
    }

    fn connected(&self, dst: [u8; 4], mask: [u8; 4]) -> Option<usize> {
        self.routes().iter().position(|route| {
            (route.dst, route.mask, route.gateway, route.metric) == (dst, mask, ANY, 0)
                && route.link == Some(Link::Ethernet)
        })
    }

    /// Undo `connect` for an address already out of the table, unless another
    /// address is on the same network.
    fn disconnect(&mut self, address: Address) {
        let Some((dst, mask)) = address.network() else {
            return;
        };
        let Some(at) = self.connected(dst, mask) else {
            return;
        };
        let other = self.addresses().iter().find(|other| other.network() == Some((dst, mask)));
        match other.map(|other| other.leased) {
            Some(leased) => self.routes.items[at].leased = leased,
            None => {
                self.routes.remove(at);
            }
        }
    }

    /// Remove an address and the route to its network. `eth0`'s last address
    /// takes the rest of its routes along.
    fn remove_address(&mut self, at: usize) {
        let address = self.addresses.remove(at);
        self.disconnect(address);
        if address.link == Link::Ethernet
            && !self.addresses().iter().any(|other| other.link == Link::Ethernet)
        {
            self.routes.retain(|route| route.link != Some(Link::Ethernet));
        }
    }

    fn refresh(&mut self) {
        self.config = self.snapshot(true);
    }

    /// The packet paths' view, with or without what the lease brought.
    fn snapshot(&self, leased: bool) -> NetConfig {
        let mut config = NetConfig {
            mtu: self.mtu as u16,
            up: self.up,
            loopback_up: self.loopback_up,
            ..NetConfig::EMPTY
        };
        let visible = |address: &&Address| leased || !address.leased;
        for address in self.addresses().iter().filter(visible) {
            if address.link == Link::Ethernet && config.ip_addr == ANY {
                config.ip_addr = address.ip;
            }
            if address.ip[0] != 127 {
                let broadcast = if self.up { address.broadcast } else { ANY };
                let at = config.locals.len;
                config.locals.place(at, Local { ip: address.ip, broadcast });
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
                .find(|address| in_subnet(via, masked(address.ip, address.mask), address.mask))
                .or(first)
                .map_or(ANY, |address| address.ip);
            let at = config.hops.len;
            config.hops.place(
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
