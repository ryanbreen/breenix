//! Neighbor discovery (RFC 4861) for one Ethernet interface: its neighbors'
//! hardware addresses, the check of its own addresses for duplicates (RFC 4862
//! section 5.4, with RFC 7527's nonce), and what routers tell it. `neighbors.rs` has
//! the states of the neighbors, `own6.rs` the addresses, `router6.rs` the
//! routes, `dhcp6.rs` what a server leases, and `mld.rs` the groups.
//!
//! Pure state, with the time passed in as monotonic milliseconds. The caller
//! holds the lock around each call and then does what `poll` returned: this file
//! does not send or wait. Solicitations and advertisements have a fixed size, so
//! only packets waiting for a neighbor are on the heap.


use super::dhcp6;
use super::fragment6::Packets;
use super::icmpv6;
use super::ipv6::{self, Addr, Ipv6Packet, HEADER_SIZE, ICMPV6, UNSPECIFIED};
use super::mld::{self, Listener};
use super::neighbors::{self, Lack, Neighbor, Neighbors, State, Step, Waited, Waits, ASK_MS, REACHABLE_MS};
use super::own6::{Addresses, Maker, Manual, Mode, Origin, Probe, FOREVER};
pub use super::own6::{Own, Status};
use super::router6::{self, Hop, Route, Routes, Which, ROUTER_SOLICITATION, SOURCE_LINK_ADDRESS, TARGET_LINK_ADDRESS};
use crate::syscall::errno::{EEXIST, EINVAL, ENETDOWN, ENOBUFS, ENOENT, EOPNOTSUPP};

pub const NEIGHBOR_SOLICITATION: u8 = 135;
pub const NEIGHBOR_ADVERTISEMENT: u8 = 136;
/// Both messages before their options: the ICMPv6 header and the target.
const FIXED: usize = icmpv6::MESSAGE_HEADER + 16;
/// A hop limit no router has lowered: the sender is on the link (sections
/// 7.1.1 and 7.1.2).
const HOP_LIMIT: u8 = 255;

/// RFC 3971 section 5.3.2. Each option sent here is 8 bytes.
const NONCE: u8 = 14;
const OPTION: usize = router6::OPTION;

// An advertisement's flags (section 4.4).
const ROUTER: u8 = 0x80;
const SOLICITED: u8 = 0x40;
const OVERRIDE: u8 = 0x20;

/// Section 10's, in milliseconds.
const MAX_SOLICITATION_DELAY_MS: u64 = 1_000;
/// The times a router may set are kept to these, so that a forged one neither
/// floods the link nor stops the timers. The last is section 6.2.1's.
const RETRANS_RANGE_MS: (u64, u64) = (100, 60_000);
const REACHABLE_RANGE_MS: (u64, u64) = (1_000, 3_600_000);

/// What becomes of temporary addresses (RFC 8981), as the setting `use_tempaddr`
/// has it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Temporary {
    #[default]
    Off,
    /// Made, for a program that asks for one.
    Made,
    /// Sent from, unless the program chose another.
    Preferred,
}

impl From<i32> for Temporary {
    fn from(setting: i32) -> Self {
        match setting {
            ..=0 => Self::Off,
            1 => Self::Made,
            2.. => Self::Preferred,
        }
    }
}

/// Neighbors remembered without the heap, beside those that are asked for (`neighbors.rs`).
pub const NEIGHBORS: usize = 32;
/// Those of them that are set to stay. The others are left to learn in.
const MAX_PERMANENT: usize = NEIGHBORS / 2;

/// A solicitation or a neighbor advertisement, IPv6 header included.
#[derive(Clone, Copy, Debug)]
pub struct Message {
    bytes: [u8; HEADER_SIZE + FIXED + OPTION],
    len: usize,
}

impl Message {
    /// `target` is a neighbor message's. A router solicitation has none.
    fn new(
        (kind, flags): (u8, u8),
        src: &Addr,
        dst: &Addr,
        target: Option<&Addr>,
        (option, value): (u8, [u8; 6]),
    ) -> Self {
        let mut bytes = [0; HEADER_SIZE + FIXED + OPTION];
        let mut len = HEADER_SIZE + icmpv6::MESSAGE_HEADER;
        bytes[HEADER_SIZE] = kind;
        bytes[HEADER_SIZE + 4] = flags;
        if let Some(target) = target {
            bytes[len..len + 16].copy_from_slice(target);
            len += 16;
        }
        bytes[len..len + 2].copy_from_slice(&[option, 1]);
        bytes[len + 2..len + OPTION].copy_from_slice(&value);
        len += OPTION;
        let (header, message) = bytes.split_at_mut(HEADER_SIZE);
        let message = &mut message[..len - HEADER_SIZE];
        icmpv6::seal(src, dst, message);
        if let Some(header) = header.first_chunk_mut() {
            ipv6::write_header(header, src, dst, ICMPV6, HOP_LIMIT.into(), message.len() as u16);
        }
        Self { bytes, len }
    }

    pub fn bytes(&self) -> &[u8] {
        &self.bytes[..self.len]
    }
}

impl Waits for Packets {
    fn bytes(&self) -> usize {
        let quote = self.forwarded.as_ref().map_or(0, |forwarded| forwarded.quote.capacity());
        self.iter().map(|packet| size_of_val(packet) + packet.capacity()).sum::<usize>() + quote
    }
}

/// Something for the caller to do once it has let go of the lock.
#[derive(Debug)]
pub enum Action {
    /// Send `message` to the hardware address `to`. `probe` is a duplicate
    /// address probe's nonce: tell `probe_done` whether the device took it.
    Discover { to: [u8; 6], message: Message, probe: Option<[u8; 6]> },
    /// Send `message` from the link-local address `src` to the DHCPv6 servers.
    Dhcp { src: Addr, message: dhcp6::Message },
    /// Send `message` about the groups this host is in.
    Groups(mld::Message),
    /// Send a datagram that waited for `to`.
    Forward { to: [u8; 6], packets: Packets },
    /// Tell the datagrams' senders that the neighbor did not answer.
    Unreachable(Waited<Packets>),
}

/// What became of a packet given to `send`.
#[derive(Debug)]
pub enum Sent {
    /// It goes to this hardware address now.
    Now([u8; 6], Packets),
    /// It waits for the neighbor's answer, in place of these that waited for another one,
    /// which is asked for no more.
    Held(Waited<Packets>),
    /// It cannot wait for the answer.
    Full(Packets, Lack),
    /// Its source is not one of the interface's addresses, or not usable any
    /// more, or its destination has no way out.
    Refused,
}

#[derive(Clone, Copy)]
struct Interface {
    /// The hardware address, and the key of the addresses made with it.
    maker: Maker,
    /// The base reachable time, and what section 6.3.2 makes of it.
    base_ms: u64,
    reachable_ms: u64,
    retrans_ms: u64,
    /// What the delay before the first router solicitation comes from.
    spread: u64,
}

/// Section 6.3.2's 0.5 to 1.5 times the base.
fn spread(base: u64, random: u64) -> u64 {
    base / 2 + random % base
}

/// A neighbor as `neighbors` lists it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Listed {
    pub addr: Addr,
    /// Absent while it is asked for.
    pub mac: Option<[u8; 6]>,
    /// rtnetlink(7)'s ndm_state.
    pub state: u16,
    pub router: bool,
}

// rtnetlink(7)'s states of a neighbor.
pub const NUD_INCOMPLETE: u16 = 0x01;
pub const NUD_REACHABLE: u16 = 0x02;
pub const NUD_STALE: u16 = 0x04;
pub const NUD_DELAY: u16 = 0x08;
pub const NUD_PROBE: u16 = 0x10;
pub const NUD_PERMANENT: u16 = 0x80;

/// The number that rtnetlink(7) has for `state`.
pub fn nud(state: State) -> u16 {
    match state {
        State::Incomplete { .. } => NUD_INCOMPLETE,
        State::Reachable { .. } => NUD_REACHABLE,
        State::Stale => NUD_STALE,
        State::Delay { .. } => NUD_DELAY,
        State::Probe { .. } => NUD_PROBE,
        State::Permanent => NUD_PERMANENT,
    }
}

/// What a host does with a router's advertisement, by the settings of
/// networking/ip-sysctl with these names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Trust {
    /// 0 is to pass over them, 1 to follow them while this host is no router
    /// itself, and 2 to follow them always.
    pub accept_ra: u8,
    /// Whether to make addresses under the prefixes in them.
    pub autoconf: bool,
}

pub struct Ndisc {
    interface: Option<Interface>,
    own: Addresses,
    routes: Routes,
    dhcp: dhcp6::Client,
    groups: Listener,
    /// The key of addresses made from prefixes.
    key: Option<[u8; 16]>,
    temporary: Temporary,
    trust: Trust,
    /// The link has one other end and no hardware addresses, so nobody there is asked
    /// for: `start_bare`.
    bare: bool,
    /// This host forwards packets, and is in the routers' group.
    router: bool,
    in_routers: bool,
    neighbors: Neighbors<Addr, Packets, NEIGHBORS>,
}

/// The options a message carried that matter here.
struct Options {
    link_address: Option<[u8; 6]>,
    nonce: Option<[u8; 6]>,
}

/// Read the options in `area`: the link address option of kind `wanted`, and a
/// nonce of our size. It refuses a malformed one (section 4.6: a length of 0,
/// or past the end), and a link address that is a group's or 0.
fn options(area: &[u8], wanted: u8) -> Option<Options> {
    let mut found = Options { link_address: None, nonce: None };
    for option in router6::options(area)? {
        if option[0] == wanted {
            found.link_address = Some(router6::link_address(option)?);
        } else if option[0] == NONCE && option.len() == OPTION {
            found.nonce = option.last_chunk().copied();
        }
    }
    Some(found)
}

/// The target and options of `message`, a neighbor discovery message in `ip`
/// whose checksum is right, after the checks both kinds share.
fn parse(ip: &Ipv6Packet, message: &[u8], wanted: u8) -> Option<(Addr, Options)> {
    let fixed = message.first_chunk::<FIXED>()?;
    let target: Addr = core::array::from_fn(|n| fixed[icmpv6::MESSAGE_HEADER + n]);
    if ip.marks.hop_limit != HOP_LIMIT || fixed[1] != 0 || ipv6::is_multicast(&target) {
        return None;
    }
    Some((target, options(&message[FIXED..], wanted)?))
}

impl Ndisc {
    pub const fn new() -> Self {
        Self {
            interface: None,
            own: Addresses::new(),
            routes: Routes::new(),
            dhcp: dhcp6::Client::new(),
            groups: Listener::new(),
            key: None,
            temporary: Temporary::Off,
            trust: Trust { accept_ra: 1, autoconf: true },
            bare: false,
            router: false,
            in_routers: false,
            neighbors: Neighbors::new(),
        }
    }

    /// Start with hardware address `mac`: its link-local address is tentative
    /// until a solicitation for it went unanswered. That address keeps `mac`
    /// in it, which each of the link's frames has too. Until there is a key
    /// that outlives the boot (`set_key`), `boot_key` makes the others.
    /// `temporary_key` makes the temporary ones.
    pub fn start(&mut self, mac: [u8; 6], now: u64, random: [u64; 2], [boot_key, temporary_key]: [[u8; 16]; 2]) {
        self.stop();
        let [_, _, nonce @ ..] = random[0].to_ne_bytes();
        // RFC 4862 section 5.4.2 delays the first message, so that nodes
        // started together do not send at the same time.
        let due = now + random[1] % MAX_SOLICITATION_DELAY_MS;
        self.own.start(ipv6::link_local(mac), due, nonce);
        self.dhcp.start(mac, temporary_key);
        self.groups.start(random[0].rotate_left(32) ^ random[1]);
        self.interface = Some(Interface {
            maker: Maker { key: self.key.unwrap_or(boot_key), mac, temporary_key },
            base_ms: REACHABLE_MS,
            reachable_ms: spread(REACHABLE_MS, random[1] >> 32),
            retrans_ms: ASK_MS,
            spread: random[1] >> 16,
        });
    }

    /// Start on a link with one other end and no hardware addresses, a TUN's: each
    /// address is this host's at once, the other end takes whatever a route sends
    /// there, and no message of this protocol goes over it. The link-local address
    /// has a random identifier, as no hardware address can make it.
    pub fn start_bare(&mut self, random: [u64; 2]) {
        self.stop();
        self.bare = true;
        let [_, _, nonce @ ..] = random[0].to_ne_bytes();
        let mut addr = ipv6::link_local([0; 6]);
        addr[8..].copy_from_slice(&random[1].to_ne_bytes());
        self.own.start(addr, FOREVER, nonce);
        self.interface = Some(Interface {
            maker: Maker { key: [0; 16], mac: [0; 6], temporary_key: [0; 16] },
            base_ms: REACHABLE_MS,
            reachable_ms: REACHABLE_MS,
            retrans_ms: ASK_MS,
            spread: 0,
        });
        self.settle_bare();
    }

    /// On such a link nobody else can have an address of this host's.
    fn settle_bare(&mut self) {
        if self.bare && self.interface.is_some() {
            self.own.iter_mut().for_each(|own| own.status = Status::Valid);
        }
    }

    pub fn is_bare(&self) -> bool {
        self.bare
    }

    /// The interface is gone for good, and the next that has this is another one.
    pub fn reset(&mut self) {
        self.stop();
        self.forget_set();
        self.groups = Listener::new();
        self.in_routers = false;
        self.trust = Trust { accept_ra: 1, autoconf: true };
    }

    /// The link is gone. The addresses, routes, and neighbors set by hand to
    /// stay wait for the next one.
    pub fn stop(&mut self) {
        self.interface = None;
        self.bare = false;
        self.dhcp.stop();
        self.groups.stop();
        self.follow_lease(0);
        self.own.stop();
        self.routes.stop();
        self.neighbors.forget_learned();
    }

    /// The interface was taken down, and what was set by hand goes with it.
    pub fn forget_set(&mut self) {
        self.dhcp.forget_release();
        self.own.clear();
        self.routes = Routes::new();
        self.neighbors = Neighbors::new();
    }

    /// Make addresses with `key` from now on: those made with another go, and
    /// the routers are asked for their prefixes again.
    pub fn set_key(&mut self, key: [u8; 16], now: u64) {
        self.key = Some(key);
        if let Some(interface) = self.interface.as_mut().filter(|interface| interface.maker.key != key) {
            interface.maker.key = key;
            self.own.forget_made();
            self.ask_routers(now, 0);
        }
    }

    /// Ask for a router, once there is an address to ask from.
    fn ask_routers(&mut self, now: u64, random: u64) {
        if self.settled() && self.follows() {
            self.routes.solicit(now, random);
        }
    }

    pub fn trust(&self) -> Trust {
        self.trust
    }

    /// Whether this host does what routers say.
    fn follows(&self) -> bool {
        self.trust.accept_ra > u8::from(self.router)
    }

    /// What earlier advertisements said stays until its time is over.
    pub fn set_trust(&mut self, trust: Trust, now: u64) {
        let before = (self.follows(), self.trust.autoconf);
        self.trust = trust;
        self.follow_routers(before, now);
    }

    /// This host is a router from now on, or it is not. A router says so to its
    /// neighbors, is in the routers' group, and follows no redirect.
    pub fn set_router(&mut self, router: bool, now: u64) {
        let before = (self.follows(), self.trust.autoconf);
        if core::mem::replace(&mut self.router, router) == router {
            return;
        }
        if router {
            // Without room for one more group, others do not find it by that.
            self.in_routers = self.groups.join(&ipv6::ALL_ROUTERS, now).is_ok();
        } else if core::mem::take(&mut self.in_routers) {
            self.groups.leave(&ipv6::ALL_ROUTERS, now);
        }
        self.follow_routers(before, now);
    }

    /// Ask routers for what they say, when this host did not follow that `before`,
    /// or made no addresses under it.
    fn follow_routers(&mut self, before: (bool, bool), now: u64) {
        if !self.follows() {
            self.routes.stop_soliciting();
        } else if !before.0 || self.trust.autoconf && !before.1 {
            self.ask_routers(now, 0);
        }
    }

    pub fn key(&self) -> Option<[u8; 16]> {
        self.key
    }

    pub fn mac(&self) -> Option<[u8; 6]> {
        self.interface.map(|interface| interface.maker.mac)
    }

    /// The interface's addresses, the link-local one first.
    pub fn own(&self) -> &Addresses {
        &self.own
    }

    pub fn routes(&self) -> &Routes {
        &self.routes
    }

    /// Whether the link-local address is the interface's own: before that it
    /// speaks to no router, and never if another node has the address (RFC
    /// 4862 section 5.4.5).
    fn settled(&self) -> bool {
        self.own.link_local().is_some_and(|own| own.status == Status::Valid)
    }

    /// Whether the hardware address of `addr` is known.
    fn knows(neighbors: &Neighbors<Addr, Packets, NEIGHBORS>, addr: &Addr) -> bool {
        neighbors.get(addr).is_some_and(|neighbor| !neighbor.is_incomplete())
    }

    /// The neighbor a packet to the unicast address `dst` goes to.
    pub fn next_hop(&self, dst: &Addr, now: u64) -> Option<Addr> {
        self.routes.next_hop(dst, now, self.own.connected(dst), |addr| Self::knows(&self.neighbors, addr))
    }

    /// How well this interface's best route to `dst` fits it (`Routes::rank`).
    pub fn rank(&self, dst: &Addr, now: u64) -> Option<(u8, core::cmp::Reverse<u32>)> {
        self.routes.rank(dst, now, self.own.connected(dst))
    }

    /// Whether a packet to `dst` has a way out; with `on_link`, one without a
    /// router.
    pub fn reaches(&self, dst: &Addr, on_link: bool, now: u64) -> bool {
        self.next_hop(dst, now).is_some_and(|hop| !on_link || hop == *dst)
    }

    /// The longest packet that goes to `dst`, as far as routers and its route say.
    pub fn mtu_to(&self, dst: &Addr, now: u64) -> Option<u16> {
        let told = self.routes.mtu.and_then(|mtu| u16::try_from(mtu).ok());
        told.into_iter().chain(self.routes.mtu_to(dst, now, self.own.connected(dst))).min()
    }

    /// The address that the route to `dst` is from, if it has one of its own.
    pub fn route_source(&self, dst: &Addr, now: u64) -> Option<Addr> {
        self.routes.taken(dst, now, self.own.connected(dst))?.source
    }

    pub fn forget_source(&mut self, addr: &Addr) {
        self.routes.forget_source(addr);
    }

    /// The address to send from to `dst`.
    pub fn source_to(&self, dst: &Addr, now: u64) -> Option<Addr> {
        self.own.source_to(dst, self.temporary == Temporary::Preferred, now)
    }

    /// Set an address by hand.
    pub fn set_address(&mut self, new: &Manual, mode: Mode, now: u64, random: [u64; 2]) -> Result<(), i32> {
        let [_, _, nonce @ ..] = random[0].to_ne_bytes();
        // The other addresses were probed when the link came.
        let due = if self.interface.is_some() { now } else { FOREVER };
        self.own.set(new, mode, now, due, nonce)?;
        self.settle_bare();
        Ok(())
    }

    /// Take an address away. With one of a lease the lease is given back, as
    /// the next renewal would bring the address back.
    pub fn remove_address(&mut self, addr: &Addr, prefix: u8, now: u64) -> Result<(), i32> {
        let leased = self.own.find(addr).is_some_and(|own| own.origin == Origin::Leased);
        self.own.remove(addr, prefix)?;
        if leased {
            self.release(now);
        }
        Ok(())
    }

    pub fn dhcp(&self) -> &dhcp6::Client {
        &self.dhcp
    }

    pub fn groups(&self) -> &Listener {
        &self.groups
    }

    pub fn groups_mut(&mut self) -> &mut Listener {
        &mut self.groups
    }

    /// Give the lease back, and take none until `renew`.
    pub fn release(&mut self, now: u64) {
        self.dhcp.release(now);
        self.follow_lease(now);
    }

    pub fn renew(&mut self, now: u64) {
        self.dhcp.renew(now);
    }

    /// Take in `message`, which came to the DHCPv6 client's port. False when
    /// no client is there.
    pub fn dhcp_received(&mut self, message: &[u8], now: u64) -> bool {
        let taken = self.settled() && self.dhcp.receive(message, now);
        self.follow_lease(now);
        taken
    }

    /// Have the addresses that are leased now.
    fn follow_lease(&mut self, now: u64) {
        let nonce = self.dhcp.nonce();
        self.own.lease(self.dhcp.leased(), now, nonce);
    }

    /// Another node has the tentative address `addr`.
    fn duplicate(&mut self, addr: &Addr, maker: &Maker, now: u64) {
        self.own.duplicate(addr, maker, now);
        self.dhcp.decline(addr, now);
        self.follow_lease(now);
    }

    /// Set a route by hand.
    pub fn set_route(&mut self, route: Route, mode: Mode, now: u64) -> Result<(), i32> {
        let connected = match route.to {
            Hop::Via(via) if self.own.find(&via).is_some() => return Err(EINVAL),
            Hop::Via(via) => self.own.connected(&via),
            Hop::Link | Hop::Refused => None,
        };
        self.routes.set(route, mode, now, connected)
    }

    pub fn remove_route(&mut self, which: &Which, now: u64) -> Result<(), i32> {
        self.routes.remove(which, now).or_else(|error| {
            let connects = which.source.is_none()
                && which.mtu.is_none()
                && which.to.is_none_or(|to| to == Hop::Link)
                && which.metric.is_none_or(|metric| metric == router6::LINK_METRIC)
                && which.protocol.is_none_or(|protocol| protocol == router6::BY_KERNEL);
            if connects && self.own.disconnect(&which.dst, which.len) { Ok(()) } else { Err(error) }
        })
    }

    pub fn temporary(&self) -> Temporary {
        self.temporary
    }

    /// Those that are there stay until their time is over.
    pub fn set_temporary(&mut self, temporary: Temporary) {
        self.temporary = temporary;
    }

    fn listed(&self, neighbor: &Neighbor<Addr, Packets>, now: u64) -> Listed {
        let state = nud(neighbor.state_at(now));
        Listed {
            addr: neighbor.addr,
            mac: (state != NUD_INCOMPLETE).then_some(neighbor.mac),
            state,
            router: self.routes.routers(now).any(|router| router.addr == neighbor.addr),
        }
    }

    /// The neighbors, in no order.
    pub fn neighbors(&self, now: u64) -> impl Iterator<Item = Listed> + '_ {
        self.neighbors.iter().map(move |neighbor| self.listed(neighbor, now))
    }

    /// The one of them that is `addr`.
    pub fn neighbor(&self, addr: &Addr, now: u64) -> Option<Listed> {
        self.neighbors.get(addr).map(|neighbor| self.listed(neighbor, now))
    }

    /// Set a neighbor by hand, for good or until it is found to have changed.
    pub fn set_neighbor(&mut self, addr: &Addr, mac: [u8; 6], state: u16, mode: Mode, now: u64) -> Result<(), i32> {
        let Some(interface) = self.interface else { return Err(ENETDOWN) };
        if self.bare {
            return Err(EOPNOTSUPP);
        }
        if ipv6::is_multicast(addr) || *addr == UNSPECIFIED || self.own.find(addr).is_some() || mac == [0; 6] {
            return Err(EINVAL);
        }
        match self.neighbors.get(addr) {
            Some(_) if mode.exclusive || !mode.replace => return Err(EEXIST),
            None if !mode.create => return Err(ENOENT),
            _ => {}
        }
        let state = match state {
            NUD_PERMANENT if self.neighbors.permanent_beside(addr) >= MAX_PERMANENT => {
                return Err(ENOBUFS);
            }
            NUD_PERMANENT => State::Permanent,
            NUD_REACHABLE => State::Reachable { until: now + interface.reachable_ms },
            NUD_STALE | NUD_DELAY | NUD_PROBE => State::Stale,
            _ => return Err(EOPNOTSUPP),
        };
        let gateway = |addr: &Addr| self.routes.leads_by(addr, now);
        let neighbor = self.neighbors.entry(addr, Some(mac), true, now, gateway).ok_or(ENOBUFS)?;
        neighbor.move_to(mac);
        neighbor.state = state;
        Ok(())
    }

    /// `mac` is the hardware address of `addr`, as a message of its own said.
    fn learn(&mut self, addr: &Addr, mac: [u8; 6], now: u64) {
        self.neighbors.learn(addr, mac, now, |addr| self.routes.leads_by(addr, now));
    }

    /// Forget a neighbor. Returns whether it was known.
    pub fn remove_neighbor(&mut self, addr: &Addr) -> bool {
        self.neighbors.remove(addr)
    }

    /// Send `packets` from `src` to the unicast address `dst`, for a socket
    /// (`asked`) or as this host's answer. It may set a deadline (`next_due`)
    /// even when they go now.
    pub fn send(&mut self, src: &Addr, dst: &Addr, packets: Packets, asked: bool, now: u64) -> Sent {
        if self.own.usable(src) { self.pass_on(dst, packets, asked, now) } else { Sent::Refused }
    }

    /// `send`, for packets that need not be from this host.
    pub fn pass_on(&mut self, dst: &Addr, packets: Packets, asked: bool, now: u64) -> Sent {
        let Some(hop) = self.next_hop(dst, now) else {
            return Sent::Refused;
        };
        if self.bare {
            return Sent::Now([0; 6], packets);
        }
        let gateway = |addr: &Addr| self.routes.leads_by(addr, now);
        match self.neighbors.send(&hop, packets, asked, now, gateway) {
            neighbors::Sent::Now(mac, packets) => Sent::Now(mac, packets),
            // An older one for the same neighbor is lost, as on a wire.
            neighbors::Sent::Held(_, gone) => Sent::Held(gone),
            neighbors::Sent::Refused(packets, lack) => Sent::Full(packets, lack),
        }
    }

    /// The hardware address to send a socket's packet from `src` to `dst` now.
    /// None when it is not known, or `src` may not be used: `send` says which,
    /// and starts to find it out.
    pub fn known(&mut self, src: &Addr, dst: &Addr, now: u64) -> Option<[u8; 6]> {
        if self.own.usable(src) { self.known_to(dst, true, now) } else { None }
    }

    /// `known`, for a packet that need not be from this host, nor a socket's (`asked`).
    pub fn known_to(&mut self, dst: &Addr, asked: bool, now: u64) -> Option<[u8; 6]> {
        let hop = self.next_hop(dst, now)?;
        if self.bare {
            return Some([0; 6]);
        }
        self.neighbors.lookup(&hop, asked, now).map(|(mac, _)| mac)
    }

    /// Packets to `dst` seem to get lost: ask the neighbor that they go to now.
    pub fn doubt(&mut self, dst: &Addr, now: u64) {
        if let Some(hop) = self.next_hop(dst, now) {
            self.neighbors.doubt(&hop, now);
        }
    }

    /// Handle `message`, a router's advertisement in `ip`. `random` makes the
    /// probes of new addresses.
    pub fn router_advertised(&mut self, ip: &Ipv6Packet, message: &[u8], now: u64, random: [u64; 2]) {
        if !self.settled() || !self.follows() {
            return;
        }
        let Some(said) = self.routes.advertised(ip, message, now) else {
            return;
        };
        if let Some(mac) = said.mac {
            self.learn(&ip.src, mac, now);
        }
        let Some(interface) = self.interface.as_mut() else { return };
        let within = |ms: u32, (low, high): (u64, u64)| u64::from(ms).clamp(low, high);
        if let Some(ms) = said.retrans_ms {
            interface.retrans_ms = within(ms, RETRANS_RANGE_MS);
        }
        if let Some(base) = said.reachable_ms.map(|ms| within(ms, REACHABLE_RANGE_MS)) {
            if interface.base_ms != base {
                (interface.base_ms, interface.reachable_ms) = (base, spread(base, random[1] >> 32));
            }
        }
        // Every host on the link got the message, so the probes are spread.
        let due = now + random[1] % MAX_SOLICITATION_DELAY_MS;
        for (at, (prefix, lifetimes)) in said.made_under().filter(|_| self.trust.autoconf).enumerate() {
            let [_, _, nonce @ ..] = random[0].wrapping_add(at as u64).to_be_bytes();
            self.own.renew(&prefix, lifetimes, &interface.maker, now, due, nonce);
        }
        self.dhcp.told_to(said.managed, said.other, now);
    }

    /// Handle `message`, a redirect in `ip`.
    pub fn redirected(&mut self, ip: &Ipv6Packet, message: &[u8], now: u64) {
        if self.router {
            return;
        }
        let next_hop = |routes: &Routes, dst: &Addr| {
            routes.next_hop(dst, now, self.own.connected(dst), |addr| Self::knows(&self.neighbors, addr))
        };
        if let Some((hop, Some(mac))) = self.routes.redirected(ip, message, now, next_hop) {
            self.learn(&hop, mac, now);
        }
    }

    /// Handle `message`, a solicitation in `ip`, and give the advertisement it
    /// asks for (sections 7.1.1, 7.2.3, and 7.2.4).
    ///
    /// One for an address that this host does not have is answered too, when it `answers`
    /// for who has it: as one whose answer goes before this (section 7.2.8).
    pub fn solicited(
        &mut self,
        ip: &Ipv6Packet,
        message: &[u8],
        now: u64,
        answers: impl FnOnce(&Addr) -> bool,
    ) -> Option<Action> {
        let (target, options) = parse(ip, message, SOURCE_LINK_ADDRESS)?;
        let maker = self.interface.as_ref()?.maker;
        let probing = ip.src == UNSPECIFIED;
        let Some(own) = self.own.find(&target) else {
            // Who probes for the address is the one that has it.
            if probing || self.own.find(&ip.src).is_some() || !answers(&target) {
                return None;
            }
            let to = self.asker(ip, &options, now)?;
            let option = (TARGET_LINK_ADDRESS, maker.mac);
            let flags = if self.router { ROUTER } else { 0 } | SOLICITED;
            let from = self.own.link_local().filter(|own| own.status == Status::Valid)?.addr;
            let message = Message::new((NEIGHBOR_ADVERTISEMENT, flags), &from, &ip.src, Some(&target), option);
            return Some(Action::Discover { to, message, probe: None });
        };
        if probing && (ip.dst != ipv6::solicited_node(&target) || options.link_address.is_some()) {
            return None;
        }
        match own.status {
            // RFC 4862 section 5.4.3: another node probing for the address
            // has it as much as we do. Our own solicitation can come back.
            Status::Tentative if probing && options.nonce != Some(own.nonce) => {
                self.duplicate(&target, &maker, now);
                return None;
            }
            Status::Tentative | Status::Duplicate => return None,
            Status::Valid => {}
        }
        if probing {
            return Some(self.tell_all(&target, &maker));
        }
        if self.own.find(&ip.src).is_some() {
            return None;
        }
        let to = self.asker(ip, &options, now);
        let message = self.advertise(&target, &maker, SOLICITED, &ip.src);
        to.map(|to| Action::Discover { to, message, probe: None })
    }

    /// The hardware address of who sent the solicitation `ip`, which it may tell.
    fn asker(&mut self, ip: &Ipv6Packet, options: &Options, now: u64) -> Option<[u8; 6]> {
        if let Some(mac) = options.link_address {
            self.learn(&ip.src, mac, now);
        }
        // A unicast solicitation may leave its sender's address out; without
        // one in the cache the answer has no destination, and the sender asks
        // again by multicast, which has to carry it (section 4.3).
        options.link_address.or_else(|| {
            self.neighbors
                .get(&ip.src)
                .filter(|neighbor| !neighbor.is_incomplete())
                .map(|neighbor| neighbor.mac)
        })
    }

    /// The advertisement to `dst` that the address `own` is here.
    fn advertise(&self, own: &Addr, maker: &Maker, solicited: u8, dst: &Addr) -> Message {
        let flags = if self.router { ROUTER } else { 0 } | solicited | OVERRIDE;
        Message::new((NEIGHBOR_ADVERTISEMENT, flags), own, dst, Some(own), (TARGET_LINK_ADDRESS, maker.mac))
    }

    fn tell_all(&self, own: &Addr, maker: &Maker) -> Action {
        let message = self.advertise(own, maker, 0, &ipv6::ALL_NODES);
        Action::Discover { to: ipv6::group_mac(&ipv6::ALL_NODES), message, probe: None }
    }

    /// The link leads to its nodes by another way now: tell its routers of each group again,
    /// and give the advertisement that nobody asked for of the `nth` address, if that is
    /// in use (section 7.2.6).
    pub fn moved(&mut self, nth: usize, now: u64) -> Option<Action> {
        if nth == 0 {
            self.groups.restate(now);
        }
        let maker = self.interface.as_ref().filter(|_| !self.bare)?.maker;
        let own = self.own.iter().nth(nth).filter(|own| own.status == Status::Valid)?;
        Some(self.tell_all(&own.addr, &maker))
    }

    /// Handle `message`, an advertisement in `ip` (sections 7.1.2 and 7.2.5).
    pub fn advertised(&mut self, ip: &Ipv6Packet, message: &[u8], now: u64) {
        let Some((target, options)) = parse(ip, message, TARGET_LINK_ADDRESS) else {
            return;
        };
        let flags = message[4];
        let solicited = flags & SOLICITED != 0;
        if solicited && ipv6::is_multicast(&ip.dst) {
            return;
        }
        let Some(interface) = self.interface else {
            return;
        };
        if let Some(own) = self.own.find(&target) {
            if own.status == Status::Tentative {
                self.duplicate(&target, &interface.maker, now);
            }
            return;
        }
        // From another node with this host's address, which speaks for that
        // address alone.
        if self.own.find(&ip.src).is_some() {
            return;
        }
        let until = now + interface.reachable_ms;
        // An advertisement nobody asked for makes no entry.
        let Some(neighbor) = self.neighbors.find(&target) else {
            return;
        };
        let incomplete = neighbor.is_incomplete();
        if neighbor.state == State::Permanent {
            return;
        }
        if incomplete && options.link_address.is_none() {
            return;
        }
        let changed = options.link_address.filter(|mac| incomplete || *mac != neighbor.mac);
        if changed.is_some() && !incomplete && flags & OVERRIDE == 0 {
            if matches!(neighbor.state, State::Reachable { .. }) {
                neighbor.state = State::Stale;
            }
            return;
        }
        let gateway = |addr: &Addr| self.routes.leads_by(addr, now);
        let Some(neighbor) = self.neighbors.entry(&target, changed, false, now, gateway) else {
            return;
        };
        if let Some(mac) = changed {
            neighbor.move_to(mac);
        }
        if solicited {
            neighbor.confirm(now, until);
            self.routes.reachable(&target);
        }
        // A router that became a host says so here alone.
        if flags & ROUTER == 0 {
            self.routes.not_a_router(&target);
        }
    }

    /// The next thing due at `now`. Call it until it has no more; each call
    /// moves a deadline on or gives a waiting packet away.
    pub fn poll(&mut self, now: u64) -> Option<Action> {
        let Interface { maker, retrans_ms, spread, .. } = self.interface?;
        let from = self.own.link_local()?.addr;
        self.own.expire(now);
        let settled = self.settled();
        self.groups.follow(self.own.iter().map(|own| (ipv6::solicited_node(&own.addr), own.starts())), now);
        if self.bare {
            return None;
        }
        if let Some(message) = self.groups.poll(if settled { &from } else { &UNSPECIFIED }, now) {
            return Some(Action::Groups(message));
        }
        for own in self.own.iter_mut().filter(|own| own.status == Status::Tentative) {
            match own.probe {
                Probe::Due(at) if now >= at => {
                    own.probe = Probe::Sending;
                    let group = ipv6::solicited_node(&own.addr);
                    let (kind, option) = ((NEIGHBOR_SOLICITATION, 0), (NONCE, own.nonce));
                    let message = Message::new(kind, &UNSPECIFIED, &group, Some(&own.addr), option);
                    return Some(Action::Discover { to: ipv6::group_mac(&group), message, probe: Some(own.nonce) });
                }
                Probe::Sent(until) if now >= until => own.status = Status::Valid,
                _ => {}
            }
        }
        // Under a prefix whose first address has just passed its check, too.
        if self.temporary != Temporary::Off {
            self.own.make_temporary(&maker, now);
        }
        if !settled && self.settled() {
            self.ask_routers(now, spread);
            self.groups.restate(now);
        }
        if self.routes.soliciting().is_some_and(|at| now >= at) {
            self.routes.solicited(now);
            let (group, option) = (&ipv6::ALL_ROUTERS, (SOURCE_LINK_ADDRESS, maker.mac));
            let message = Message::new((ROUTER_SOLICITATION, 0), &from, group, None, option);
            return Some(Action::Discover { to: ipv6::group_mac(group), message, probe: None });
        }
        if let Some(message) = self.dhcp.poll(now) {
            self.follow_lease(now);
            return Some(Action::Dhcp { src: from, message });
        }
        let (addr, step) = self.neighbors.poll(now, retrans_ms)?;
        // From the link-local address, which each neighbor can answer.
        let solicit = |dst: &Addr| {
            let option = (SOURCE_LINK_ADDRESS, maker.mac);
            Message::new((NEIGHBOR_SOLICITATION, 0), &from, dst, Some(&addr), option)
        };
        Some(match step {
            Step::Give(to, packets) => Action::Forward { to, packets },
            Step::AskAll => {
                let group = ipv6::solicited_node(&addr);
                Action::Discover { to: ipv6::group_mac(&group), message: solicit(&group), probe: None }
            }
            Step::Ask(to) => Action::Discover { to, message: solicit(&addr), probe: None },
            Step::Gone(packets) => {
                self.routes.unreachable(&addr);
                Action::Unreachable(packets)
            }
        })
    }

    /// Whether the device took the duplicate address probe with `nonce`, which
    /// may be from before a restart.
    pub fn probe_done(&mut self, nonce: [u8; 6], sent: bool, now: u64) {
        let Some(interface) = &self.interface else { return };
        let next = now + interface.retrans_ms;
        if let Some(own) = self.own.iter_mut().find(|own| own.nonce == nonce) {
            own.probed(sent, next);
        }
    }

    /// When the next of what is listed reads otherwise by the time alone, which
    /// `poll` has nothing to do for.
    pub fn next_change(&self, now: u64) -> Option<u64> {
        let neighbors = self.neighbors.iter().filter_map(|neighbor| match neighbor.state {
            State::Reachable { until } => Some(until),
            _ => None,
        });
        let deprecated = self.own.iter().map(|own| own.preferred_until);
        neighbors.chain(deprecated).chain(self.routes.ends()).filter(|at| *at > now && *at != FOREVER).min()
    }

    /// When `poll` next has something to do.
    pub fn next_due(&self) -> Option<u64> {
        self.interface.as_ref()?;
        if self.bare {
            return self.own.next_due();
        }
        let neighbors = self.neighbors.next_due().into_iter();
        neighbors.chain(self.own.next_due()).chain(self.routes.soliciting()).chain(self.dhcp.next_due()).chain(self.groups.next_due()).min()
    }
}
