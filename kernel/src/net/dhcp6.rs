//! `eth0`'s DHCPv6 client (RFC 8415), beside `dhcp.rs`'s for IPv4: it leases
//! addresses when a router says that this network's come from a server, and asks
//! for the name servers alone when only those do (RFC 4861 section 4.2's M and
//! O flags).
//!
//! Pure state, with the time passed in as monotonic milliseconds. `ndisc.rs`
//! holds it, gives the leased addresses to `own6.rs`, and has the messages sent.

use super::domain::{self, Domain};
use super::ipv6::{self, Addr};
use super::own6::FOREVER;
use super::router6::is_host;
use crate::random::blake2s::Blake2s;

pub const CLIENT_PORT: u16 = 546;
pub const SERVER_PORT: u16 = 547;
/// All_DHCP_Relay_Agents_and_Servers (section 7.1).
pub const SERVERS_GROUP: Addr = [0xff, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 2];

// Section 7.3's messages.
const SOLICIT: u8 = 1;
const ADVERTISE: u8 = 2;
const REQUEST: u8 = 3;
const RENEW: u8 = 5;
const REBIND: u8 = 6;
const REPLY: u8 = 7;
const RELEASE: u8 = 8;
const DECLINE: u8 = 9;
const INFORMATION_REQUEST: u8 = 11;

// Section 21's options, and those of RFC 3646.
const CLIENT_ID: u16 = 1;
const SERVER_ID: u16 = 2;
const IA_NA: u16 = 3;
const IA_ADDRESS: u16 = 5;
const OPTION_REQUEST: u16 = 6;
const PREFERENCE: u16 = 7;
const ELAPSED_TIME: u16 = 8;
const STATUS_CODE: u16 = 13;
const RAPID_COMMIT: u16 = 14;
const DNS_SERVERS: u16 = 23;
const DOMAIN_LIST: u16 = 24;
const INFORMATION_REFRESH_TIME: u16 = 32;
const SOLICIT_MAX_RT: u16 = 82;
const INFORMATION_MAX_RT: u16 = 83;

// Section 21.13's status codes.
const SUCCESS: u16 = 0;
const NO_BINDING: u16 = 3;
const NOT_ON_LINK: u16 = 4;

/// How a message is sent again (section 15), as section 7.6 has it: the first
/// wait, the longest one, and how often at most, with 0 for no end.
struct Pace {
    first_ms: u64,
    most_ms: u64,
    times: u8,
}

const HOUR_MS: u64 = 3_600_000;
const MAX_RT_MS: u64 = HOUR_MS;
/// The range of what a server may make of that last one, in seconds (section
/// 21.24).
const MAX_RT_RANGE: core::ops::RangeInclusive<u32> = 60..=86_400;

/// The most a first message waits, so that hosts started together do not send
/// at the same time (sections 18.2.1 and 18.2.6).
const MAX_DELAY_MS: u64 = 1_000;
/// How long a new search for a server waits after one that led nowhere, which
/// keeps a server that offers and refuses from being asked without a pause.
const RESTART_MS: u64 = 10_000;
/// What a server told lasts without a time of its own (section 21.23).
const REFRESH_MS: u64 = 24 * HOUR_MS;
const MIN_REFRESH_MS: u64 = 600_000;

/// How many addresses one lease has at most.
pub const ADDRESSES: usize = 4;
/// How many name servers and domains of a server are kept.
pub const SERVERS: usize = 3;
pub const DOMAINS: usize = 4;

/// Section 11.1: a type and up to 128 bytes.
const ID_MAX: usize = 130;
/// An option before its value, an identity association's value before its
/// options, and an address's before its.
const OPTION: usize = 4;
const IA: usize = 12;
const ADDRESS: usize = 24;
/// The hardware address as an identifier (section 11.4).
const OWN_ID: usize = 10;
/// The largest message sent here, which has a server's identifier and all
/// addresses.
const LONGEST: usize = 4 // the type and the transaction
    + (OPTION + OWN_ID) + (OPTION + ID_MAX)
    + (OPTION + 2) // the time that passed
    + (OPTION + 2 * ASKED_FOR.len())
    + OPTION // rapid commit
    + (OPTION + IA) + ADDRESSES * (OPTION + ADDRESS);
const ASKED_FOR: [u16; 5] = [DNS_SERVERS, DOMAIN_LIST, SOLICIT_MAX_RT, INFORMATION_MAX_RT, INFORMATION_REFRESH_TIME];

/// A message to the servers.
#[derive(Clone, Copy)]
pub struct Message {
    bytes: [u8; LONGEST],
    len: usize,
}

impl core::fmt::Debug for Message {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        self.bytes().fmt(f)
    }
}

impl Message {
    fn new(kind: u8, transaction: [u8; 3]) -> Self {
        let mut message = Self { bytes: [0; LONGEST], len: 0 };
        message.push(&[kind]);
        message.push(&transaction);
        message
    }

    /// `LONGEST` has room for each message made here.
    fn push(&mut self, part: &[u8]) {
        self.bytes[self.len..self.len + part.len()].copy_from_slice(part);
        self.len += part.len();
    }

    fn option(&mut self, code: u16, len: usize) {
        self.push(&code.to_be_bytes());
        self.push(&(len as u16).to_be_bytes());
    }

    pub fn bytes(&self) -> &[u8] {
        &self.bytes[..self.len]
    }
}

/// An address and how long the server lets it be used.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Leased {
    pub addr: Addr,
    pub preferred_until: u64,
    pub valid_until: u64,
}

/// A server's identifier, which says nothing to a client.
#[derive(Clone, Copy)]
struct ServerId {
    bytes: [u8; ID_MAX],
    len: u8,
}

impl ServerId {
    fn of(value: &[u8]) -> Option<Self> {
        let mut id = Self { bytes: [0; ID_MAX], len: value.len() as u8 };
        id.bytes.get_mut(..value.len())?.copy_from_slice(value);
        // A type, and at least one byte.
        (value.len() > 2).then_some(id)
    }

    fn bytes(&self) -> &[u8] {
        &self.bytes[..usize::from(self.len)]
    }
}

/// The addresses in a server's message (section 21.4).
#[derive(Clone, Copy)]
struct Association<'a> {
    status: u16,
    /// In seconds.
    renew: u32,
    rebind: u32,
    /// Its options, each of them whole.
    options: &'a [u8],
}

impl<'a> Association<'a> {
    /// The caller checked that `value` is this client's.
    fn of(value: &'a [u8]) -> Option<Self> {
        let mut found = Self { status: SUCCESS, renew: word(value, 4)?, rebind: word(value, 8)?, options: &value[IA..] };
        // A server that has them the wrong way round is not to be believed.
        if found.renew > found.rebind && found.rebind != 0 {
            return None;
        }
        for option in options(found.options) {
            match option? {
                (STATUS_CODE, value) => found.status = half(value)?,
                (IA_ADDRESS, value) => _ = address(value)?,
                _ => {}
            }
        }
        Some(found)
    }

    /// Those that a host may have, in the server's order, each with its
    /// preferred and its valid lifetime in seconds.
    fn addresses(&self) -> impl Iterator<Item = (Addr, u32, u32)> + 'a {
        options(self.options).flatten().filter_map(|(code, value)| match code {
            IA_ADDRESS => address(value)?,
            _ => None,
        })
    }
}

/// An address of an association with its two lifetimes, unless a host cannot
/// have it. None without the inner option when it is cut off.
fn address(value: &[u8]) -> Option<Option<(Addr, u32, u32)>> {
    let addr: Addr = *value.first_chunk()?;
    let (preferred, valid) = (word(value, 16)?, word(value, 20)?);
    let mut status = SUCCESS;
    for option in options(&value[ADDRESS..]) {
        if let (STATUS_CODE, value) = option? {
            status = half(value)?;
        }
    }
    let sound = preferred <= valid && status == SUCCESS && is_host(&addr) && !ipv6::is_link_local(&addr);
    Some(sound.then_some((addr, preferred, valid)))
}

/// What a server tells beside addresses.
#[derive(Clone, Copy)]
struct Told {
    servers: [Option<Addr>; SERVERS],
    domains: [Option<Domain>; DOMAINS],
}

impl Told {
    const NOTHING: Self = Self { servers: [None; SERVERS], domains: [None; DOMAINS] };
}

/// A server's message, as far as it is read here.
struct Received<'a> {
    kind: u8,
    transaction: [u8; 3],
    client: bool,
    server: Option<ServerId>,
    preference: u8,
    status: u16,
    rapid: bool,
    association: Option<Association<'a>>,
    told: Told,
    refresh: Option<u32>,
    solicit_most: Option<u32>,
    information_most: Option<u32>,
}

/// The options in `area`, each with its code. Without its last one, None, when
/// that is cut off.
fn options(mut area: &[u8]) -> impl Iterator<Item = Option<(u16, &[u8])>> {
    core::iter::from_fn(move || {
        if area.is_empty() {
            return None;
        }
        let next = area.split_first_chunk::<OPTION>().and_then(|(head, rest)| {
            let len = usize::from(u16::from_be_bytes([head[2], head[3]]));
            let (value, rest) = rest.split_at_checked(len)?;
            Some((u16::from_be_bytes([head[0], head[1]]), value, rest))
        });
        area = next.map_or(&[], |(.., rest)| rest);
        Some(next.map(|(code, value, _)| (code, value)))
    })
}

fn word(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(*bytes.get(at..)?.first_chunk()?))
}

fn half(bytes: &[u8]) -> Option<u16> {
    Some(u16::from_be_bytes(*bytes.first_chunk()?))
}

/// A server's message to the client `own`, whose association is `id`. None for
/// what is not one or is cut off (section 16).
fn parse<'a>(message: &'a [u8], own: &[u8; OWN_ID], id: [u8; 4]) -> Option<Received<'a>> {
    let &[kind, a, b, c] = message.first_chunk()?;
    let mut received = Received {
        kind,
        transaction: [a, b, c],
        client: false,
        server: None,
        preference: 0,
        status: SUCCESS,
        rapid: false,
        association: None,
        told: Told::NOTHING,
        refresh: None,
        solicit_most: None,
        information_most: None,
    };
    let most = |value: &[u8]| word(value, 0).filter(|seconds| MAX_RT_RANGE.contains(seconds));
    for option in options(&message[4..]) {
        match option? {
            (CLIENT_ID, value) => received.client = value == own,
            (SERVER_ID, value) => received.server = Some(ServerId::of(value)?),
            (IA_NA, value) if value.starts_with(&id) => received.association = Association::of(value),
            (PREFERENCE, value) => received.preference = *value.first()?,
            (STATUS_CODE, value) => received.status = half(value)?,
            (RAPID_COMMIT, _) => received.rapid = true,
            (DNS_SERVERS, value) => {
                let servers = value.as_chunks::<16>().0.iter().filter(|addr| is_host(addr));
                received.told.servers.iter_mut().zip(servers).for_each(|(slot, addr)| *slot = Some(*addr));
            }
            (DOMAIN_LIST, value) => {
                let domains = domain::list(value);
                received.told.domains.iter_mut().zip(domains).for_each(|(slot, domain)| *slot = Some(domain));
            }
            (INFORMATION_REFRESH_TIME, value) => received.refresh = word(value, 0),
            (SOLICIT_MAX_RT, value) => received.solicit_most = most(value),
            (INFORMATION_MAX_RT, value) => received.information_most = most(value),
            _ => {}
        }
    }
    (received.client && received.server.is_some()).then_some(received)
}

/// Numbers that nobody else can tell, from a key.
struct Random {
    key: [u8; 16],
    drawn: u64,
}

impl Random {
    fn draw(&mut self) -> [u8; 8] {
        self.drawn += 1;
        let mut hash = Blake2s::new(8, &self.key);
        hash.update(b"dhcpv6");
        hash.update(&self.drawn.to_be_bytes());
        let mut out = [0; 8];
        hash.finalize(&mut out);
        out
    }

    /// `ms` and up to a tenth of it more or less (section 15's RAND).
    fn about(&mut self, ms: u64) -> u64 {
        let tenth = ms / 10;
        ms - tenth + u64::from_be_bytes(self.draw()) % (2 * tenth + 1)
    }
}

/// What the routers have a host ask a server for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Wanted {
    Nothing,
    /// Name servers and the like.
    Settings,
    Addresses,
}

/// A message that is sent until it is answered.
#[derive(Clone, Copy)]
struct Exchange {
    kind: u8,
    transaction: [u8; 3],
    /// When it was first sent.
    began: Option<u64>,
    sent: u8,
    /// The wait after the last time it was sent, and when that is over.
    wait: u64,
    due: u64,
}

/// What the client does, for its state's text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Shown {
    pub state: &'static str,
    /// Both `FOREVER` while they do not come, or without a lease.
    pub renew_at: u64,
    pub rebind_at: u64,
}

pub struct Client {
    mac: [u8; 6],
    random: Random,
    wanted: Wanted,
    /// Somebody gave the lease back, and wants no other yet.
    held: bool,
    exchange: Option<Exchange>,
    /// The best offer so far, with its preference and its addresses.
    offer: Option<(ServerId, u8, [Option<Addr>; ADDRESSES])>,
    /// Whose the lease is.
    server: Option<ServerId>,
    leased: [Option<Leased>; ADDRESSES],
    /// The addresses to ask for, or those a release or a decline gives up.
    named: [Option<Addr>; ADDRESSES],
    renew_at: u64,
    rebind_at: u64,
    told: Told,
    /// When what was told without a lease is asked for again.
    refresh_at: u64,
    solicit_most_ms: u64,
    information_most_ms: u64,
}

impl Client {
    pub const fn new() -> Self {
        Self {
            mac: [0; 6],
            random: Random { key: [0; 16], drawn: 0 },
            wanted: Wanted::Nothing,
            held: false,
            exchange: None,
            offer: None,
            server: None,
            leased: [None; ADDRESSES],
            named: [None; ADDRESSES],
            renew_at: FOREVER,
            rebind_at: FOREVER,
            told: Told::NOTHING,
            refresh_at: FOREVER,
            solicit_most_ms: MAX_RT_MS,
            information_most_ms: MAX_RT_MS,
        }
    }

    /// The interface has a link, on which nothing is known of servers yet. The
    /// lease of the last one may not be this one's.
    pub fn start(&mut self, mac: [u8; 6], key: [u8; 16]) {
        self.stop();
        (self.mac, self.random) = (mac, Random { key, drawn: 0 });
    }

    /// The link is gone.
    pub fn stop(&mut self) {
        *self = Self { held: self.held, ..Self::new() };
    }

    pub fn leased(&self) -> &[Option<Leased>; ADDRESSES] {
        &self.leased
    }

    /// The name servers a server told of.
    pub fn servers(&self) -> impl Iterator<Item = &Addr> + Clone {
        self.told.servers.iter().flatten()
    }

    /// The domains it has names looked for in.
    pub fn domains(&self) -> impl Iterator<Item = &Domain> + Clone {
        self.told.domains.iter().flatten()
    }

    /// Whether a router has this host ask a server for anything.
    pub fn wanted(&self) -> bool {
        self.wanted != Wanted::Nothing
    }

    pub fn shown(&self) -> Shown {
        let state = match self.exchange.map(|exchange| exchange.kind) {
            _ if self.held => "released",
            Some(SOLICIT) => "SELECTING",
            Some(REQUEST) => "REQUESTING",
            Some(RENEW) => "RENEWING",
            Some(REBIND) => "REBINDING",
            Some(DECLINE) => "DECLINING",
            Some(_) => "INFORMING",
            None if self.has_lease() => "BOUND",
            None if self.refresh_at != FOREVER => "INFORMED",
            None => "off",
        };
        Shown { state, renew_at: self.renew_at, rebind_at: self.rebind_at }
    }

    /// What tells the probes of a new address from another node's.
    pub fn nonce(&mut self) -> [u8; 6] {
        let [_, _, nonce @ ..] = self.random.draw();
        nonce
    }

    fn has_lease(&self) -> bool {
        self.leased.iter().any(Option::is_some)
    }

    fn runs(&self, kind: u8) -> bool {
        self.exchange.is_some_and(|exchange| exchange.kind == kind)
    }

    fn begin(&mut self, kind: u8, due: u64) {
        let [a, b, c, ..] = self.random.draw();
        self.exchange = Some(Exchange { kind, transaction: [a, b, c], began: None, sent: 0, wait: 0, due });
    }

    /// Look for a server from `due` on.
    fn solicit(&mut self, due: u64) {
        self.lose_lease();
        self.offer = None;
        self.begin(SOLICIT, due);
    }

    fn lose_lease(&mut self) {
        (self.server, self.leased) = (None, [None; ADDRESSES]);
        (self.renew_at, self.rebind_at) = (FOREVER, FOREVER);
        self.told = Told::NOTHING;
    }

    /// Start on what the routers want, from `due` on.
    fn pursue(&mut self, due: u64) {
        match self.wanted {
            Wanted::Nothing => {}
            Wanted::Settings => self.begin(INFORMATION_REQUEST, due),
            Wanted::Addresses => self.solicit(due),
        }
    }

    /// A router's advertisement has these flags. One that says less than
    /// another changes nothing: a lease ends by its server.
    pub fn told_to(&mut self, managed: bool, other: bool, now: u64) {
        let wanted = match (managed, other) {
            (true, _) => Wanted::Addresses,
            (_, true) => Wanted::Settings,
            _ => return,
        };
        if wanted <= self.wanted {
            return;
        }
        self.wanted = wanted;
        if !self.held {
            self.told = Told::NOTHING;
            self.refresh_at = FOREVER;
            let delay = u64::from_be_bytes(self.random.draw()) % MAX_DELAY_MS;
            self.pursue(now + delay);
        }
    }

    /// Give the lease back, and take none until `renew` (section 18.2.7). The
    /// addresses are not used from now on.
    pub fn release(&mut self, now: u64) {
        if !self.wanted() {
            return;
        }
        self.held = true;
        self.exchange = None;
        self.refresh_at = FOREVER;
        self.named = self.leased.map(|slot| slot.map(|leased| leased.addr));
        let server = self.server;
        let leased = self.has_lease();
        self.lose_lease();
        if leased {
            self.server = server;
            self.begin(RELEASE, now);
        }
    }

    /// The interface was taken down, so that a release has no effect on the
    /// next link.
    pub fn forget_release(&mut self) {
        self.held = false;
    }

    /// Renew the lease now, or look for one, also after `release`.
    pub fn renew(&mut self, now: u64) {
        self.held = false;
        if self.has_lease() {
            if self.exchange.is_none() {
                self.begin(RENEW, now);
            }
        } else {
            self.pursue(now);
        }
    }

    /// Another node has the leased address `addr` (section 18.2.8).
    pub fn decline(&mut self, addr: &Addr, now: u64) {
        let Some(slot) = self.leased.iter_mut().find(|slot| slot.is_some_and(|leased| leased.addr == *addr)) else {
            return;
        };
        *slot = None;
        if !self.runs(DECLINE) {
            self.named = [None; ADDRESSES];
        }
        if let Some(free) = self.named.iter_mut().find(|slot| slot.is_none()) {
            *free = Some(*addr);
        }
        self.begin(DECLINE, now);
    }

    /// Take in `message`, which came to the client's port. Returns whether the
    /// client runs: the port is another program's while it does not.
    pub fn receive(&mut self, message: &[u8], now: u64) -> bool {
        let Some(exchange) = self.exchange.filter(|exchange| exchange.began.is_some()) else {
            return self.wanted() && !self.held;
        };
        let id = self.own_id();
        let Some(received) = parse(message, &id, self.association_id()) else { return true };
        if received.transaction != exchange.transaction {
            return true;
        }
        if let Some(seconds) = received.solicit_most {
            self.solicit_most_ms = u64::from(seconds) * 1_000;
        }
        if let Some(seconds) = received.information_most {
            self.information_most_ms = u64::from(seconds) * 1_000;
        }
        match (exchange.kind, received.kind) {
            (SOLICIT, ADVERTISE) => self.offered(received, now),
            (SOLICIT, REPLY) if received.rapid => self.bind(received, now),
            (REQUEST, REPLY) if received.status == NOT_ON_LINK || received.association.is_some_and(|found| found.status != SUCCESS) => {
                self.solicit(now + RESTART_MS);
            }
            // A server without the lease makes it when it is asked to.
            (RENEW | REBIND, REPLY) if received.association.is_some_and(|found| found.status == NO_BINDING) => {
                self.named = self.leased.map(|slot| slot.map(|leased| leased.addr));
                self.server = received.server;
                self.begin(REQUEST, now);
            }
            // Without a word on the addresses, or when the server failed, they
            // stay as they are, and the question stands.
            (REQUEST | RENEW | REBIND, REPLY)
                if received.status == SUCCESS && received.association.is_some_and(|found| found.status == SUCCESS) =>
            {
                self.bind(received, now);
            }
            // A server that failed has told nothing, and is asked again (section
            // 18.2.10).
            (INFORMATION_REQUEST, REPLY) if received.status == SUCCESS => {
                self.told = received.told;
                let refresh = match received.refresh {
                    Some(u32::MAX) => FOREVER,
                    Some(seconds) => (u64::from(seconds) * 1_000).max(MIN_REFRESH_MS),
                    None => REFRESH_MS,
                };
                (self.exchange, self.refresh_at) = (None, now.saturating_add(refresh));
            }
            (RELEASE | DECLINE, REPLY) => self.given_up(now),
            _ => {}
        }
        true
    }

    /// Keep the offer with the highest preference. The first second collects
    /// them, unless one is not to be beaten; past that the first is taken
    /// (section 18.2.1).
    fn offered(&mut self, received: Received, now: u64) {
        let association = received.association.filter(|found| received.status == SUCCESS && found.status == SUCCESS);
        let (Some(server), Some(association)) = (received.server, association) else { return };
        let mut addresses = [None; ADDRESSES];
        let offered = association.addresses().filter(|(.., valid)| *valid != 0);
        addresses.iter_mut().zip(offered).for_each(|(slot, (addr, ..))| *slot = Some(addr));
        if addresses[0].is_none() {
            return;
        }
        if self.offer.as_ref().is_none_or(|(_, preference, _)| received.preference > *preference) {
            self.offer = Some((server, received.preference, addresses));
        }
        if let Some(exchange) = self.exchange.as_mut().filter(|e| e.sent > 1 || received.preference == u8::MAX) {
            exchange.due = now;
        }
    }

    /// A server leased or renewed the addresses in `received` (section
    /// 18.2.10.1).
    fn bind(&mut self, received: Received, now: u64) {
        let Some(found) = received.association else { return };
        let end = |seconds: u32| match seconds {
            u32::MAX => FOREVER,
            seconds => now + u64::from(seconds) * 1_000,
        };
        // What ends makes room for what takes its place, whichever the server
        // names first.
        for (addr, _, valid) in found.addresses() {
            self.leased.iter_mut().filter(|slot| valid == 0 && slot.is_some_and(|leased| leased.addr == addr)).for_each(|slot| *slot = None);
        }
        for (addr, preferred, valid) in found.addresses().filter(|(.., valid)| *valid != 0) {
            let known = self.leased.iter().position(|slot| slot.is_some_and(|leased| leased.addr == addr));
            if let Some(at) = known.or_else(|| self.leased.iter().position(Option::is_none)) {
                self.leased[at] = Some(Leased { addr, preferred_until: end(preferred), valid_until: end(valid) });
            }
        }
        if !self.has_lease() {
            return self.solicit(now + RESTART_MS);
        }
        (self.exchange, self.offer, self.server) = (None, None, received.server);
        self.told = received.told;
        // The server's times hold. The client chooses those it left at 0, by
        // the address that has the least time and by the other one (section
        // 21.4).
        let ends = self.leased.iter().flatten().map(|leased| match leased.preferred_until.saturating_sub(now) {
            0 => leased.valid_until,
            _ => leased.preferred_until,
        });
        let shortest = ends.min().unwrap_or(FOREVER);
        let share = |until: u64, tenths: u64| if until == FOREVER { FOREVER } else { now + (until - now) / 10 * tenths };
        let given = |seconds: u32| (seconds != 0).then(|| end(seconds));
        (self.renew_at, self.rebind_at) = match (given(found.renew), given(found.rebind)) {
            (Some(renew), Some(rebind)) => (renew, rebind),
            (Some(renew), None) if share(shortest, 8) > renew => (renew, share(shortest, 8)),
            (Some(renew), None) => (renew, share(renew, 16)),
            (None, Some(rebind)) => (share(shortest, 5).min(share(rebind, 6)), rebind),
            (None, None) => (share(shortest, 5), share(shortest, 8)),
        };
    }

    /// The addresses named in a release or a decline are the server's again,
    /// whether it answered or not.
    fn given_up(&mut self, now: u64) {
        self.exchange = None;
        self.named = [None; ADDRESSES];
        if self.held {
            self.server = None;
        } else if !self.has_lease() {
            self.solicit(now + RESTART_MS);
        }
    }

    /// The message due at `now`.
    pub fn poll(&mut self, now: u64) -> Option<Message> {
        let had = self.has_lease();
        self.leased.iter_mut().filter(|slot| slot.is_some_and(|leased| now >= leased.valid_until)).for_each(|slot| *slot = None);
        if had && !self.has_lease() && !self.runs(DECLINE) {
            // The server is gone with the lease.
            self.solicit(now);
        }
        if self.has_lease() && !self.runs(DECLINE) && !self.runs(REQUEST) {
            if now >= self.rebind_at && !self.runs(REBIND) {
                self.begin(REBIND, now);
            } else if now >= self.renew_at && self.exchange.is_none() {
                self.begin(RENEW, now);
            }
        }
        if now >= self.refresh_at && self.exchange.is_none() {
            self.refresh_at = FOREVER;
            self.begin(INFORMATION_REQUEST, now);
        }
        // Each turn but the last leaves for another message.
        loop {
            let mut exchange = self.exchange.filter(|exchange| now >= exchange.due)?;
            if exchange.kind == SOLICIT && exchange.sent > 0 {
                if let Some((server, _, addresses)) = self.offer.take() {
                    self.server = Some(server);
                    self.named = addresses;
                    self.begin(REQUEST, now);
                    continue;
                }
            }
            let pace = self.pace(exchange.kind);
            if pace.times != 0 && exchange.sent >= pace.times {
                match exchange.kind {
                    REQUEST => self.solicit(now + RESTART_MS),
                    _ => self.given_up(now),
                }
                continue;
            }
            let began = *exchange.began.get_or_insert(now);
            exchange.wait = match exchange.wait {
                0 => self.random.about(pace.first_ms),
                wait => (wait + self.random.about(wait)).min(self.random.about(pace.most_ms)),
            };
            if exchange.kind == SOLICIT && exchange.sent == 0 {
                // Offers have the whole second to come in.
                exchange.wait = exchange.wait.max(pace.first_ms);
            }
            exchange.sent = exchange.sent.saturating_add(1);
            exchange.due = now + exchange.wait;
            self.exchange = Some(exchange);
            return Some(self.message(&exchange, now - began));
        }
    }

    fn pace(&self, kind: u8) -> Pace {
        let (first_ms, most_ms, times) = match kind {
            SOLICIT => (1_000, self.solicit_most_ms, 0),
            REQUEST => (1_000, 30_000, 10),
            RENEW | REBIND => (10_000, 600_000, 0),
            INFORMATION_REQUEST => (1_000, self.information_most_ms, 0),
            // Four are over long before a wait has a limit.
            _ => (1_000, MAX_RT_MS, 4),
        };
        Pace { first_ms, most_ms, times }
    }

    fn message(&self, exchange: &Exchange, elapsed_ms: u64) -> Message {
        let kind = exchange.kind;
        let mut message = Message::new(kind, exchange.transaction);
        message.option(CLIENT_ID, OWN_ID);
        message.push(&self.own_id());
        if let Some(server) = self.server.as_ref().filter(|_| !matches!(kind, SOLICIT | REBIND | INFORMATION_REQUEST)) {
            message.option(SERVER_ID, server.bytes().len());
            message.push(server.bytes());
        }
        // In hundredths of a second.
        message.option(ELAPSED_TIME, 2);
        message.push(&u16::try_from(elapsed_ms / 10).unwrap_or(u16::MAX).to_be_bytes());
        if !matches!(kind, RELEASE | DECLINE) {
            message.option(OPTION_REQUEST, 2 * ASKED_FOR.len());
            ASKED_FOR.iter().for_each(|code| message.push(&code.to_be_bytes()));
        }
        if kind == SOLICIT {
            message.option(RAPID_COMMIT, 0);
        }
        if kind == INFORMATION_REQUEST {
            return message;
        }
        let renews = matches!(kind, RENEW | REBIND);
        let addresses = if renews { self.leased.map(|slot| slot.map(|leased| leased.addr)) } else { self.named };
        let addresses = addresses.iter().flatten().filter(|_| kind != SOLICIT);
        message.option(IA_NA, IA + addresses.clone().count() * (OPTION + ADDRESS));
        message.push(&self.association_id());
        // The times are the server's to choose (section 21.4).
        message.push(&[0; IA - 4]);
        for addr in addresses {
            message.option(IA_ADDRESS, ADDRESS);
            message.push(addr);
            message.push(&[0; ADDRESS - 16]);
        }
        message
    }

    /// A DUID-LL: Ethernet's type and the hardware address.
    fn own_id(&self) -> [u8; OWN_ID] {
        let [a, b, c, d, e, f] = self.mac;
        [0, 3, 0, 1, a, b, c, d, e, f]
    }

    /// The interface's one association, which stays the same from boot to boot
    /// (section 12).
    fn association_id(&self) -> [u8; 4] {
        let [.., c, d, e, f] = self.mac;
        [c, d, e, f]
    }

    /// When `poll` next has something to do.
    pub fn next_due(&self) -> Option<u64> {
        let ends = self.leased.iter().flatten().map(|leased| leased.valid_until);
        let kind = self.exchange.map(|exchange| exchange.kind);
        let renew = if kind.is_none() { self.renew_at } else { FOREVER };
        let rebind = if matches!(kind, None | Some(RENEW)) { self.rebind_at } else { FOREVER };
        let refresh = if kind.is_none() { self.refresh_at } else { FOREVER };
        let sends = self.exchange.map(|exchange| exchange.due);
        ends.chain([renew, rebind, refresh]).chain(sends).filter(|due| *due != FOREVER).min()
    }
}
