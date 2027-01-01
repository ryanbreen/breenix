//! A port's IPv6 routes: where a packet goes first, as routers tell (RFC 4861
//! sections 5.2, 6.3, and 8.3, with RFC 4191's router preference) and as set by
//! hand. Routers also give the link's parameters, and the DNS servers and search
//! domains (RFC 8106).
//!
//! Pure state, with the time passed in as monotonic milliseconds. `ndisc.rs`
//! holds it and sends the solicitations.

use super::domain::{self, Domain};
use super::icmpv6;
use super::ipv6::{self, Addr, Ipv6Packet, MIN_MTU};
use super::own6::{masked, under, Lifetimes, Mode, FOREVER};
use crate::syscall::errno::{EEXIST, EHOSTUNREACH, EINVAL, ENOBUFS, ENOENT, EOPNOTSUPP, ESRCH};

/// How a host asks for an advertisement.
pub const ROUTER_SOLICITATION: u8 = 133;
pub const ROUTER_ADVERTISEMENT: u8 = 134;

// Options (RFC 4861 section 4.6, RFC 8106 section 5.1), whose lengths count in
// units of 8 bytes.
pub const SOURCE_LINK_ADDRESS: u8 = 1;
pub const TARGET_LINK_ADDRESS: u8 = 2;
const PREFIX_INFORMATION: u8 = 3;
const MTU: u8 = 5;
const RDNSS: u8 = 25;
const DNSSL: u8 = 31;
pub const OPTION: usize = 8;

// An advertisement's flags (section 4.2): addresses, or the settings alone, come
// from a DHCPv6 server.
const MANAGED: u8 = 0x80;
const OTHER: u8 = 0x40;

// A prefix's flags (section 4.6.2).
const ON_LINK: u8 = 0x80;
const AUTONOMOUS: u8 = 0x40;

/// An advertisement before its options (section 4.2).
const FIXED: usize = 16;
/// A redirect before its options (section 4.5): the target and the
/// destination follow the ICMPv6 header.
const REDIRECT_FIXED: usize = icmpv6::MESSAGE_HEADER + 32;

/// How many of each are kept. The host requirements ask for two routers
/// (RFC 4861 section 6.3.4) and three servers (RFC 8106 section 5.3.1).
pub const ROUTERS: usize = 4;
pub const PREFIXES: usize = 8;
const REDIRECTS: usize = 8;
/// Routes set by hand.
pub const MANUAL: usize = 16;
pub const SERVERS: usize = 3;
pub const DOMAINS: usize = 4;

// RFC 4861 section 10, with RFC 7559's backoff in place of a last
// solicitation: a router that comes up later is found.
const MAX_SOLICITATION_DELAY_MS: u64 = 1_000;
const FIRST_INTERVAL_MS: u64 = 4_000;
const MAX_INTERVAL_MS: u64 = 3_600_000;

/// The options in `area`, each with its type and length. None if one is
/// malformed, which makes the message so (RFC 4861 section 4.6).
pub fn options(area: &[u8]) -> Option<impl Iterator<Item = &[u8]> + Clone> {
    fn next<'a>(area: &mut &'a [u8]) -> Option<&'a [u8]> {
        let len = usize::from(*area.get(1)?) * OPTION;
        let (option, rest) = area.split_at_checked(len).filter(|_| len != 0)?;
        *area = rest;
        Some(option)
    }
    let mut check = area;
    while !check.is_empty() {
        next(&mut check)?;
    }
    let mut rest = area;
    Some(core::iter::from_fn(move || next(&mut rest)))
}

/// The hardware address in a link-layer address option. None for one that is
/// not Ethernet's (RFC 2464 section 6), or is a group's or 0.
pub fn link_address(option: &[u8]) -> Option<[u8; 6]> {
    let mac: [u8; 6] = option.get(2..)?.try_into().ok()?;
    (mac[0] & 1 == 0 && mac != [0; 6]).then_some(mac)
}

fn word(bytes: &[u8], at: usize) -> u32 {
    u32::from_be_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

fn addr(bytes: &[u8], at: usize) -> Addr {
    core::array::from_fn(|n| bytes[at + n])
}

/// A lifetime in seconds as milliseconds; all ones is one without an end.
fn lifetime(seconds: u32) -> u64 {
    if seconds == u32::MAX { FOREVER } else { u64::from(seconds) * 1_000 }
}

/// The metrics of the ways a router or an address brings, which Linux gives
/// them too. The lower one goes first.
pub const LINK_METRIC: u32 = 256;
pub const ROUTER_METRIC: u32 = 1024;

/// Who made a route (rtnetlink(7)'s rtm_protocol): this host for its own
/// addresses, or a router's advertisement.
pub const BY_KERNEL: u8 = 2;
pub const BY_ROUTER: u8 = 9;

/// A route set by hand.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Route {
    pub dst: Addr,
    pub len: u8,
    pub to: Hop,
    pub metric: u32,
    /// Who says it set the route (rtnetlink(7)'s rtm_protocol).
    pub protocol: u8,
    pub until: u64,
    /// Its gateway is taken for a neighbor though no route says so.
    pub on_link: bool,
    /// The address that its flows are from, while that is this host's.
    pub source: Option<Addr>,
    /// The longest packet by it, 0 for the interface's.
    pub mtu: u16,
}

/// Where the packets of a route go first.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hop {
    /// To their destination, a neighbor.
    Link,
    Via(Addr),
    /// Nowhere: the destination counts as one without a route.
    Refused,
}

impl Route {
    fn same_place(&self, other: &Self) -> bool {
        (self.dst, self.len, self.metric) == (other.dst, other.len, other.metric)
    }

    /// Which of two routes to a destination it takes: the longer prefix, and
    /// then the lower metric.
    fn rank(&self) -> (u8, core::cmp::Reverse<u32>) {
        (self.len, core::cmp::Reverse(self.metric))
    }
}

/// The routes to take away: a gateway, a metric, or a protocol left out matches
/// any.
#[derive(Clone, Copy, Debug)]
pub struct Which {
    pub dst: Addr,
    pub len: u8,
    pub to: Option<Hop>,
    pub metric: Option<u32>,
    /// Who set it, as `Route::protocol` has it.
    pub protocol: Option<u8>,
    /// A source or an MTU is that of one set by hand.
    pub source: Option<Addr>,
    pub mtu: Option<u16>,
}

/// A router this host may send through.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Router {
    pub addr: Addr,
    pub until: u64,
    /// RFC 4191's: 1 is high, 0 medium, and -1 low.
    pub preference: i8,
    /// How often it was silent when it was asked for its hardware address,
    /// since it last answered.
    failures: u32,
}

/// A prefix whose addresses are on the link.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Prefix {
    pub addr: Addr,
    pub len: u8,
    pub until: u64,
}

/// A better first hop for one destination.
#[derive(Clone, Copy)]
struct Redirect {
    dst: Addr,
    hop: Addr,
    /// When it was learned: the oldest makes room.
    at: u64,
}

/// A server or a domain that a router told of.
#[derive(Clone, Copy)]
struct Told<T> {
    what: T,
    until: u64,
}

/// A message tells of `said`, each until a time. In a full list what is new
/// takes the place of what ends first. A message with something new, or with
/// another order, has all of its own go first, in the order it has them (RFC
/// 8106 sections 6.2 and 6.3). One that only tells again moves nothing, so two
/// routers do not take turns.
fn told<T: Copy + PartialEq>(list: &mut [Option<Told<T>>], said: impl Iterator<Item = (T, u64)> + Clone, now: u64) {
    list.iter_mut().filter(|slot| slot.is_some_and(|told| now >= told.until)).for_each(|slot| *slot = None);
    let (mut last, mut moves) = (0, false);
    for (what, until) in said.clone() {
        if let Some(at) = list.iter().position(|slot| slot.is_some_and(|told| told.what == what)) {
            list[at] = (until > now).then_some(Told { what, until });
            moves |= at < last;
            last = at;
        } else if until > now {
            let slot = slot(list, |told| told.until);
            if slot.is_none_or(|told| told.until < until) {
                *slot = Some(Told { what, until });
                moves = true;
            }
        }
    }
    if !moves {
        return;
    }
    let mut front = 0;
    for (what, _) in said {
        if let Some(at) = list[front..].iter().position(|slot| slot.is_some_and(|told| told.what == what)) {
            list[front..=front + at].rotate_right(1);
            front += 1;
        }
    }
}

/// What an advertisement says about addresses and neighbors, for `ndisc.rs`
/// to apply. The rest of it is applied here.
pub struct Advertised<'a> {
    /// The router's hardware address.
    pub mac: Option<[u8; 6]>,
    /// Neighbor unreachability detection's times, where it gives them.
    pub reachable_ms: Option<u32>,
    pub retrans_ms: Option<u32>,
    /// Whether a DHCPv6 server has addresses for this host, and whether one has
    /// other settings.
    pub managed: bool,
    pub other: bool,
    options: &'a [u8],
}

impl Advertised<'_> {
    /// The prefixes to make addresses under (RFC 4862 section 5.5.3).
    pub fn made_under(&self) -> impl Iterator<Item = (Addr, Lifetimes)> + '_ {
        options(self.options).into_iter().flatten().filter_map(|option| {
            let given = PrefixInformation::of(option)?;
            let sound = given.lifetimes.preferred <= given.lifetimes.valid
                && given.len == super::own6::PREFIX;
            (given.flags & AUTONOMOUS != 0 && sound).then_some((given.addr, given.lifetimes))
        })
    }
}

struct PrefixInformation {
    addr: Addr,
    len: u8,
    flags: u8,
    lifetimes: Lifetimes,
}

impl PrefixInformation {
    /// A prefix information option, unless it is another one, or its prefix is
    /// one no host has: the link-local prefix is not a router's to give.
    fn of(option: &[u8]) -> Option<Self> {
        if option[0] != PREFIX_INFORMATION || option.len() != 4 * OPTION {
            return None;
        }
        let given = Self {
            addr: addr(option, 16),
            len: option[2],
            flags: option[3],
            lifetimes: Lifetimes {
                valid: lifetime(word(option, 4)),
                preferred: lifetime(word(option, 8)),
            },
        };
        let usable = given.len <= 128 && is_host(&given.addr) && !ipv6::is_link_local(&given.addr);
        usable.then_some(given)
    }
}

/// Whether `addr` can be another host's or a router's.
pub fn is_host(addr: &Addr) -> bool {
    !(ipv6::is_multicast(addr) || ipv6::is_v4_mapped(addr) || *addr == ipv6::LOOPBACK || *addr == ipv6::UNSPECIFIED)
}

pub struct Routes {
    routers: [Option<Router>; ROUTERS],
    prefixes: [Option<Prefix>; PREFIXES],
    redirects: [Option<Redirect>; REDIRECTS],
    manual: [Option<Route>; MANUAL],
    /// One of those has an MTU.
    narrow: bool,
    servers: [Option<Told<Addr>>; SERVERS],
    domains: [Option<Told<Domain>>; DOMAINS],
    /// The hop limit of a packet whose sender did not choose one, and the
    /// link's MTU, once a router gave them.
    pub hop_limit: Option<u8>,
    pub mtu: Option<u32>,
    /// When the next solicitation is sent, and how long after it the one
    /// behind it is.
    solicit_at: Option<u64>,
    interval: u64,
}

/// The slot to put a new entry in: a free one, or the one that `rank` puts
/// first.
fn slot<T, K: Ord>(table: &mut [Option<T>], rank: impl Fn(&T) -> K) -> &mut Option<T> {
    let at = table.iter().position(Option::is_none).or_else(|| {
        (0..table.len()).min_by_key(|&at| table[at].as_ref().map(&rank))
    });
    &mut table[at.unwrap_or(0)]
}

impl Routes {
    pub const fn new() -> Self {
        Self {
            routers: [None; ROUTERS],
            prefixes: [None; PREFIXES],
            redirects: [None; REDIRECTS],
            manual: [None; MANUAL],
            narrow: false,
            servers: [None; SERVERS],
            domains: [None; DOMAINS],
            hop_limit: None,
            mtu: None,
            solicit_at: None,
            interval: 0,
        }
    }

    /// The link is gone, and with it all that routers told. The routes set by
    /// hand wait for the next.
    pub fn stop(&mut self) {
        *self = Self { manual: self.manual, narrow: self.narrow, ..Self::new() };
    }

    pub fn routers(&self, now: u64) -> impl Iterator<Item = &Router> {
        self.routers.iter().flatten().filter(move |router| now < router.until)
    }

    pub fn prefixes(&self, now: u64) -> impl Iterator<Item = &Prefix> {
        self.prefixes.iter().flatten().filter(move |prefix| now < prefix.until)
    }

    pub fn manual(&self, now: u64) -> impl Iterator<Item = &Route> {
        self.manual.iter().flatten().filter(move |route| now < route.until)
    }

    /// Whether a route leads to the router `addr`.
    pub fn leads_by(&self, addr: &Addr, now: u64) -> bool {
        self.routers(now).any(|router| router.addr == *addr) || self.manual(now).any(|route| route.to == Hop::Via(*addr))
    }

    /// When each route ends.
    pub fn ends(&self) -> impl Iterator<Item = u64> + '_ {
        let routers = self.routers.iter().flatten().map(|router| router.until);
        let prefixes = self.prefixes.iter().flatten().map(|prefix| prefix.until);
        routers.chain(prefixes).chain(self.manual.iter().flatten().map(|route| route.until))
    }

    /// Set a route by hand. `connected` is `next_hop`'s for its gateway.
    pub fn set(&mut self, mut route: Route, mode: Mode, now: u64, connected: Option<u8>) -> Result<(), i32> {
        if route.len > 128 {
            return Err(EINVAL);
        }
        route.dst = masked(&route.dst, route.len);
        // A neighbor's link-local address and a group are reached on the link,
        // whatever a table says.
        if ipv6::is_multicast(&route.dst) || ipv6::is_link_local(&route.dst) && route.len >= 10 {
            return Err(EOPNOTSUPP);
        }
        if let Hop::Via(via) = route.to {
            if !is_host(&via) {
                return Err(EINVAL);
            }
            if !route.on_link && self.next_hop(&via, now, connected, |_| true) != Some(via) {
                return Err(EHOSTUNREACH);
            }
        }
        self.manual.iter_mut().filter(|slot| slot.is_some_and(|old| now >= old.until)).for_each(|slot| *slot = None);
        let same = self.manual.iter_mut().find(|slot| slot.is_some_and(|old| old.same_place(&route)));
        let slot = match same {
            Some(_) if mode.exclusive || !mode.replace => return Err(EEXIST),
            Some(slot) => slot,
            None if !mode.create => return Err(ENOENT),
            None => self.manual.iter_mut().find(|slot| slot.is_none()).ok_or(ENOBUFS)?,
        };
        *slot = Some(route);
        self.changed();
        Ok(())
    }

    fn changed(&mut self) {
        self.redirects = [None; REDIRECTS];
        self.narrow = self.manual.iter().flatten().any(|route| route.mtu != 0);
    }

    /// Forget the routes from `addr`, which is this host's no more.
    pub fn forget_source(&mut self, addr: &Addr) {
        self.manual.iter_mut().filter(|slot| slot.is_some_and(|route| route.source == Some(*addr))).for_each(|slot| *slot = None);
        self.changed();
    }

    /// Take away the first route that `which` describes. Unless it says who set
    /// it, that is anybody's: a router's comes back when it is told of again.
    pub fn remove(&mut self, which: &Which, now: u64) -> Result<(), i32> {
        let dst = masked(&which.dst, which.len);
        let wants = |to: Hop, metric: u32, protocol: u8| {
            which.to.is_none_or(|wanted| wanted == to)
                && which.metric.is_none_or(|wanted| wanted == metric)
                && which.protocol.is_none_or(|wanted| wanted == protocol)
        };
        let by_hand = |route: Route| {
            (route.dst, route.len) == (dst, which.len)
                && wants(route.to, route.metric, route.protocol)
                && (which.source.is_none() || which.source == route.source)
                && which.mtu.is_none_or(|mtu| mtu == route.mtu)
        };
        let plain = which.source.is_none() && which.mtu.is_none();
        let connects = |prefix: Prefix| {
            plain
                && prefix.len == which.len
                && under(&dst, &prefix.addr, prefix.len)
                && wants(Hop::Link, LINK_METRIC, BY_ROUTER)
        };
        let leads = |router: Router| {
            plain
                && (dst, which.len) == (ipv6::UNSPECIFIED, 0)
                && now < router.until
                && wants(Hop::Via(router.addr), ROUTER_METRIC, BY_ROUTER)
        };
        if let Some(slot) = self.manual.iter_mut().find(|slot| slot.is_some_and(by_hand)) {
            *slot = None;
        } else if let Some(slot) = self.prefixes.iter_mut().find(|slot| slot.is_some_and(connects)) {
            *slot = None;
        } else if let Some(slot) = self.routers.iter_mut().find(|slot| slot.is_some_and(leads)) {
            *slot = None;
        } else {
            return Err(ESRCH);
        }
        self.changed();
        Ok(())
    }

    /// The DNS servers routers told of.
    pub fn servers(&self, now: u64) -> impl Iterator<Item = &Addr> + Clone {
        self.servers.iter().flatten().filter(move |told| now < told.until).map(|told| &told.what)
    }

    /// The domains they have names looked for in.
    pub fn domains(&self, now: u64) -> impl Iterator<Item = &Domain> + Clone {
        self.domains.iter().flatten().filter(move |told| now < told.until).map(|told| &told.what)
    }

    /// Ask for a router, after the random delay of RFC 4861 section 6.3.7.
    pub fn solicit(&mut self, now: u64, random: u64) {
        self.solicit_at = Some(now + random % MAX_SOLICITATION_DELAY_MS);
        self.interval = FIRST_INTERVAL_MS + random % (FIRST_INTERVAL_MS / 10);
    }

    /// Ask no more.
    pub fn stop_soliciting(&mut self) {
        self.solicit_at = None;
    }

    pub fn soliciting(&self) -> Option<u64> {
        self.solicit_at
    }

    /// A solicitation is sent now.
    pub fn solicited(&mut self, now: u64) {
        self.solicit_at = Some(now + self.interval);
        self.interval = (self.interval * 2).min(MAX_INTERVAL_MS);
    }

    /// Take in `message`, an advertisement in `ip` whose checksum is right
    /// (RFC 4861 sections 6.1.2 and 6.3.4).
    pub fn advertised<'a>(&mut self, ip: &Ipv6Packet, message: &'a [u8], now: u64) -> Option<Advertised<'a>> {
        if ip.marks.hop_limit != 255 || !ipv6::is_link_local(&ip.src) || message.len() < FIXED || message[1] != 0 {
            return None;
        }
        let area = &message[FIXED..];
        let mut mac = None;
        for option in options(area)? {
            match option[0] {
                SOURCE_LINK_ADDRESS => mac = link_address(option),
                PREFIX_INFORMATION => self.on_link(option, now),
                MTU if option.len() == OPTION && word(option, 4) >= MIN_MTU as u32 => {
                    self.mtu = Some(word(option, 4));
                }
                _ => {}
            }
        }
        // The lists of a kind, each with when it ends.
        let lists = |kind: u8, least: usize| {
            let some = options(area).into_iter().flatten().filter(move |option| option[0] == kind && option.len() >= least);
            some.map(move |option| (&option[OPTION..], now.saturating_add(lifetime(word(option, 4)))))
        };
        let servers = lists(RDNSS, 3 * OPTION).flat_map(|(list, until)| {
            list.as_chunks().0.iter().filter(|addr| is_host(addr)).map(move |addr| (*addr, until))
        });
        told(&mut self.servers, servers, now);
        let domains = lists(DNSSL, 2 * OPTION).flat_map(|(list, until)| domain::list(list).map(move |domain| (domain, until)));
        told(&mut self.domains, domains, now);
        if message[4] != 0 {
            self.hop_limit = Some(message[4]);
        }
        let seconds = u16::from_be_bytes([message[6], message[7]]);
        self.router(&ip.src, message[5], u64::from(seconds) * 1_000, now);
        let time = |at| Some(word(message, at)).filter(|time| *time != 0);
        let says = |flag| message[5] & flag != 0;
        let (managed, other) = (says(MANAGED), says(OTHER));
        Some(Advertised { mac, reachable_ms: time(8), retrans_ms: time(12), managed, other, options: area })
    }

    fn router(&mut self, addr: &Addr, flags: u8, lifetime: u64, now: u64) {
        if lifetime == 0 {
            return self.not_a_router(addr);
        }
        // One that forwards is found.
        self.solicit_at = None;
        // RFC 4191 section 2.2: 10 is reserved, and means medium.
        let preference = match flags >> 3 & 3 {
            1 => 1,
            3 => -1,
            _ => 0,
        };
        let until = now + lifetime;
        if let Some(router) = self.routers.iter_mut().flatten().find(|router| router.addr == *addr) {
            (router.until, router.preference) = (until, preference);
            return;
        }
        // Advertisements are easy to forge: a full list does not give up a
        // router that still has time.
        let slot = slot(&mut self.routers, |router| router.until);
        if slot.is_none_or(|router| now >= router.until) {
            *slot = Some(Router { addr: *addr, until, preference, failures: 0 });
        }
    }

    fn on_link(&mut self, option: &[u8], now: u64) {
        let Some(given) = PrefixInformation::of(option).filter(|given| given.flags & ON_LINK != 0) else {
            return;
        };
        let until = now.saturating_add(given.lifetimes.valid);
        let known = |prefix: &Prefix| prefix.len == given.len && under(&given.addr, &prefix.addr, given.len);
        if let Some(prefix) = self.prefixes.iter_mut().flatten().find(|prefix| known(prefix)) {
            prefix.until = until;
        } else if until > now {
            let slot = slot(&mut self.prefixes, |prefix| prefix.until);
            if slot.is_none_or(|prefix| now >= prefix.until) {
                *slot = Some(Prefix { addr: given.addr, len: given.len, until });
            }
        }
    }

    /// Where a packet to the unicast address `dst` goes first (section 5.2):
    /// to itself when it is on the link, and otherwise as a route set by hand
    /// says, or to a router. `connected` is the length of the longest prefix
    /// under which an address set by hand has `dst` for a neighbor. Of the
    /// routers, one that can be reached goes first, as one does of which
    /// nothing is known, and then the one with the highest preference (RFC 4191
    /// section 3.2); of silent ones, the one that was asked the least, so each
    /// has its turn (section 6.3.6). Between equals, one whose hardware address
    /// is known saves asking for it.
    pub fn next_hop(
        &self,
        dst: &Addr,
        now: u64,
        connected: Option<u8>,
        known: impl Fn(&Addr) -> bool,
    ) -> Option<Addr> {
        if ipv6::is_link_local(dst) {
            return Some(*dst);
        }
        if let Some(redirect) = self.redirects.iter().flatten().find(|redirect| redirect.dst == *dst) {
            return Some(redirect.hop);
        }
        let told = self.prefixes(now).filter(|prefix| under(dst, &prefix.addr, prefix.len)).map(|prefix| prefix.len);
        let on_link = told.chain(connected).max().map(|len| (len, core::cmp::Reverse(LINK_METRIC)));
        let to = self.by_hand(dst, now);
        if on_link.is_some() && to.is_none_or(|route| on_link >= Some(route.rank())) {
            return Some(*dst);
        }
        let router = self.routers(now).min_by_key(|router| {
            let known = known(&router.addr);
            (if known { 0 } else { router.failures }, -router.preference, !known)
        });
        match to {
            Some(route) if route.len != 0 || route.metric <= ROUTER_METRIC || router.is_none() => match route.to {
                Hop::Link => Some(*dst),
                Hop::Via(via) => Some(via),
                Hop::Refused => None,
            },
            _ => router.map(|router| router.addr),
        }
    }

    /// The best of the routes set by hand to `dst`.
    fn by_hand(&self, dst: &Addr, now: u64) -> Option<&Route> {
        self.manual(now).filter(|route| under(dst, &route.dst, route.len)).max_by_key(|route| route.rank())
    }

    /// The same, when `dst` is reached by it and not by another's. `connected` is
    /// `next_hop`'s.
    pub fn taken(&self, dst: &Addr, now: u64, connected: Option<u8>) -> Option<&Route> {
        let route = self.by_hand(dst, now).filter(|_| !ipv6::is_link_local(dst))?;
        (Some(route.rank()) == self.rank(dst, now, connected)).then_some(route)
    }

    /// The longest packet that the route to `dst` takes, if it has an MTU of its own.
    pub fn mtu_to(&self, dst: &Addr, now: u64, connected: Option<u8>) -> Option<u16> {
        if !self.narrow {
            return None;
        }
        self.taken(dst, now, connected).map(|route| route.mtu).filter(|mtu| *mtu != 0)
    }

    /// How well the best route to the unicast address `dst` fits it, by which one of
    /// another interface is compared with it. `connected` is `next_hop`'s.
    pub fn rank(&self, dst: &Addr, now: u64, connected: Option<u8>) -> Option<(u8, core::cmp::Reverse<u32>)> {
        let told = self.prefixes(now).filter(|prefix| under(dst, &prefix.addr, prefix.len)).map(|prefix| prefix.len);
        let on_link = told.chain(connected).map(|len| (len, core::cmp::Reverse(LINK_METRIC)));
        let manual = self.manual(now).filter(|route| under(dst, &route.dst, route.len)).map(Route::rank);
        let router = self.routers(now).map(|_| (0, core::cmp::Reverse(ROUTER_METRIC)));
        on_link.chain(manual).chain(router).max()
    }

    /// Whether packets go through `addr`.
    pub fn is_gateway(&self, addr: &Addr, now: u64) -> bool {
        self.routers(now).any(|router| router.addr == *addr)
            || self.manual(now).any(|route| route.to == Hop::Via(*addr))
    }

    /// `addr` does not forward packets, or not any more: none goes through it
    /// (sections 6.3.5 and 7.2.5). One that is itself the destination is still
    /// on the link.
    pub fn not_a_router(&mut self, addr: &Addr) {
        self.routers.iter_mut().filter(|slot| slot.is_some_and(|router| router.addr == *addr)).for_each(|slot| *slot = None);
        let through = |redirect: Redirect| redirect.hop == *addr && redirect.dst != *addr;
        self.redirects.iter_mut().filter(|slot| slot.is_some_and(through)).for_each(|slot| *slot = None);
    }

    /// `hop` answered.
    pub fn reachable(&mut self, hop: &Addr) {
        for router in self.routers.iter_mut().flatten().filter(|router| router.addr == *hop) {
            router.failures = 0;
        }
    }

    /// `hop` did not answer.
    pub fn unreachable(&mut self, hop: &Addr) {
        for router in self.routers.iter_mut().flatten().filter(|router| router.addr == *hop) {
            router.failures += 1;
        }
        for slot in &mut self.redirects {
            if slot.is_some_and(|redirect| redirect.hop == *hop) {
                *slot = None;
            }
        }
    }

    /// Take in `message`, a redirect in `ip` whose checksum is right, when it
    /// comes from the router packets to its destination go through now
    /// (sections 8.1 and 8.3). Returns the new first hop, with its hardware
    /// address if it says that.
    pub fn redirected(
        &mut self,
        ip: &Ipv6Packet,
        message: &[u8],
        now: u64,
        next_hop: impl Fn(&Self, &Addr) -> Option<Addr>,
    ) -> Option<(Addr, Option<[u8; 6]>)> {
        if ip.marks.hop_limit != 255 || message.len() < REDIRECT_FIXED || message[1] != 0 {
            return None;
        }
        let (hop, dst) = (addr(message, 8), addr(message, 24));
        let mac = options(&message[REDIRECT_FIXED..])?
            .filter(|option| option[0] == TARGET_LINK_ADDRESS)
            .find_map(link_address);
        if !is_host(&dst)
            || !(ipv6::is_link_local(&hop) || hop == dst)
            || next_hop(self, &dst) != Some(ip.src)
            || !self.is_gateway(&ip.src, now)
        {
            return None;
        }
        let same = self.redirects.iter().position(|slot| slot.is_some_and(|redirect| redirect.dst == dst));
        let slot = match same {
            Some(at) => &mut self.redirects[at],
            None => slot(&mut self.redirects, |redirect| redirect.at),
        };
        *slot = Some(Redirect { dst, hop, at: now });
        Some((hop, mac))
    }
}
