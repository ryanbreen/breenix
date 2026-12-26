//! What routers tell `eth0`: where a packet goes first (RFC 4861 sections 5.2,
//! 6.3, and 8.3, with RFC 4191's router preference), the link's parameters, and
//! the DNS servers (RFC 8106).
//!
//! Pure state, with the time passed in as monotonic milliseconds. `ndisc.rs`
//! holds it and sends the solicitations.

use super::icmpv6;
use super::ipv6::{self, Addr, Ipv6Packet, MIN_MTU};
use super::own6::{Lifetimes, FOREVER};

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
pub const OPTION: usize = 8;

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
pub const SERVERS: usize = 3;

// RFC 4861 section 10, with RFC 7559's backoff in place of a last
// solicitation: a router that comes up later is found.
const MAX_SOLICITATION_DELAY_MS: u64 = 1_000;
const FIRST_INTERVAL_MS: u64 = 4_000;
const MAX_INTERVAL_MS: u64 = 3_600_000;

/// The options in `area`, each with its type and length. None if one is
/// malformed, which makes the message so (RFC 4861 section 4.6).
pub fn options(area: &[u8]) -> Option<impl Iterator<Item = &[u8]>> {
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

/// Whether `addr` is under the first `len` bits of `prefix`.
fn under(addr: &Addr, prefix: &Addr, len: u8) -> bool {
    (u128::from_be_bytes(*addr) ^ u128::from_be_bytes(*prefix)).leading_zeros() >= u32::from(len)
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

#[derive(Clone, Copy)]
struct Server {
    addr: Addr,
    until: u64,
}

/// What an advertisement says about addresses and neighbors, for `ndisc.rs`
/// to apply. The rest of it is applied here.
pub struct Advertised<'a> {
    /// The router's hardware address.
    pub mac: Option<[u8; 6]>,
    /// Neighbor unreachability detection's times, where it gives them.
    pub reachable_ms: Option<u32>,
    pub retrans_ms: Option<u32>,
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
fn is_host(addr: &Addr) -> bool {
    !(ipv6::is_multicast(addr) || ipv6::is_v4_mapped(addr) || *addr == ipv6::LOOPBACK || *addr == ipv6::UNSPECIFIED)
}

pub struct Routes {
    routers: [Option<Router>; ROUTERS],
    prefixes: [Option<Prefix>; PREFIXES],
    redirects: [Option<Redirect>; REDIRECTS],
    servers: [Option<Server>; SERVERS],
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
            servers: [None; SERVERS],
            hop_limit: None,
            mtu: None,
            solicit_at: None,
            interval: 0,
        }
    }

    pub fn routers(&self, now: u64) -> impl Iterator<Item = &Router> {
        self.routers.iter().flatten().filter(move |router| now < router.until)
    }

    pub fn prefixes(&self, now: u64) -> impl Iterator<Item = &Prefix> {
        self.prefixes.iter().flatten().filter(move |prefix| now < prefix.until)
    }

    /// The DNS servers routers told of.
    pub fn servers(&self, now: u64) -> impl Iterator<Item = &Addr> {
        self.servers.iter().flatten().filter(move |server| now < server.until).map(|server| &server.addr)
    }

    /// Ask for a router, after the random delay of RFC 4861 section 6.3.7.
    pub fn solicit(&mut self, now: u64, random: u64) {
        self.solicit_at = Some(now + random % MAX_SOLICITATION_DELAY_MS);
        self.interval = FIRST_INTERVAL_MS + random % (FIRST_INTERVAL_MS / 10);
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
                RDNSS if option.len() >= 3 * OPTION => {
                    let until = now.saturating_add(lifetime(word(option, 4)));
                    for at in (OPTION..option.len() - 15).step_by(16) {
                        self.server(addr(option, at), until, now);
                    }
                }
                _ => {}
            }
        }
        if message[4] != 0 {
            self.hop_limit = Some(message[4]);
        }
        let seconds = u16::from_be_bytes([message[6], message[7]]);
        self.router(&ip.src, message[5], u64::from(seconds) * 1_000, now);
        let time = |at| Some(word(message, at)).filter(|time| *time != 0);
        Some(Advertised { mac, reachable_ms: time(8), retrans_ms: time(12), options: area })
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

    fn server(&mut self, addr: Addr, until: u64, now: u64) {
        if !is_host(&addr) {
            return;
        }
        if let Some(server) = self.servers.iter_mut().flatten().find(|server| server.addr == addr) {
            server.until = until;
        } else if until > now {
            let slot = slot(&mut self.servers, |server| server.until);
            if slot.is_none_or(|server| server.until < until) {
                *slot = Some(Server { addr, until });
            }
        }
    }

    /// Whether `dst` is a neighbor.
    pub fn is_neighbor(&self, dst: &Addr, now: u64) -> bool {
        ipv6::is_link_local(dst) || self.prefixes(now).any(|prefix| under(dst, &prefix.addr, prefix.len))
    }

    /// Where a packet to the unicast address `dst` goes first (section 5.2):
    /// to itself when it is on the link, and otherwise to a router. Of the
    /// routers, one that can be reached goes first, as one does of which
    /// nothing is known, and then the one with the highest preference (RFC 4191
    /// section 3.2); of silent ones, the one that was asked the least, so each
    /// has its turn (section 6.3.6). Between equals, one whose hardware address
    /// is known saves asking for it.
    pub fn next_hop(&self, dst: &Addr, now: u64, known: impl Fn(&Addr) -> bool) -> Option<Addr> {
        if ipv6::is_link_local(dst) {
            return Some(*dst);
        }
        if let Some(redirect) = self.redirects.iter().flatten().find(|redirect| redirect.dst == *dst) {
            return Some(redirect.hop);
        }
        if self.is_neighbor(dst, now) {
            return Some(*dst);
        }
        self.routers(now)
            .min_by_key(|router| {
                let known = known(&router.addr);
                (if known { 0 } else { router.failures }, -router.preference, !known)
            })
            .map(|router| router.addr)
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
        known: impl Fn(&Addr) -> bool,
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
            || self.next_hop(&dst, now, known) != Some(ip.src)
            || !self.routers(now).any(|router| router.addr == ip.src)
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
