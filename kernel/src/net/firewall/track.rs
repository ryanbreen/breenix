//! The connections that packets belong to, for rules that ask.
//!
//! A connection is known by its protocol, and by the address and the port, or
//! what serves as one, of its two ends. It gets into the table once its first
//! packet has passed all rules. The table never grows. It is in parts with a
//! lock each, and a part that is full forgets the oldest connection of which
//! nobody has seen an answer, then the oldest that is not established. One that
//! is established leaves only when its time is over, whatever else comes: with a
//! part full of those, the first packet of a new connection is dropped.
//!
//! Anybody can put any address into a packet that comes in. So a connection is
//! known also by whether it goes over `lo`, and on a wire by which of its ends is
//! this host: a packet that does not go the way of its end is not of the
//! connection. No packets from outside alone can make one established. Of one
//! that this host forwards both ends are outside, so that is never as well known
//! as this host's own, and makes room for them.
//!
//! A connection that is translated has a row for each of its ways, since the
//! packets of its answers are not the first one's turned around: the first way's
//! has all there is to know, and the answers' leads there. Both are put in place at
//! once, or neither is, and one of the two that is without the other later is as good
//! as none. Only that takes the locks of two parts, the lower one's first.
//!
//! One that is masqueraded has the address that this host had then, and ends when the
//! host has it no longer, or its interface goes (iptables-extensions(8), "MASQUERADE").
//!
//! What the states mean is of nft(8), "CONNTRACK EXPRESSIONS", and how long a
//! silent connection stays is of the kernel documentation of Linux, "Netfilter
//! Conntrack Sysfs variables", as are its answers to each kind of packet by
//! experiment (tools/firewall-suite).

use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use super::nat::{End, Turn};
use super::run::{transport, Device, Packet};
use super::track_tcp::{Fits, Segment, Stage, Tcp};
use crate::random::siphash;
use crate::sync::IrqSpinLock;
use crate::syscall::errno::ENOMEM;

// The bits of `ct state`.
pub const INVALID: u32 = 1;
pub const ESTABLISHED: u32 = 2;
pub const RELATED: u32 = 4;
pub const NEW: u32 = 8;
pub const UNTRACKED: u32 = 64;

// The bits of `ct status`.
const REPLIED: u32 = 2;
const ASSURED: u32 = 4;
const CONFIRMED: u32 = 8;
const SOURCE_NAT: u32 = 16;
const DESTINATION_NAT: u32 = 32;
/// That there was a time to translate each, whether that was done or not.
const SOURCE_DONE: u32 = 128;
const DESTINATION_DONE: u32 = 256;

const TCP: u8 = 6;
const UDP: u8 = 17;
const ICMP: u8 = 1;
const ICMP6: u8 = 58;

const PARTS: usize = 64;
/// The connections of a part, 16384 in all.
const PLACES: usize = 256;
const CHAINS: usize = 128;
const NONE: u16 = u16::MAX;

/// What rules are told of a packet's connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Seen {
    pub state: u32,
    /// Whether the packet is one of its answers, and its status.
    pub entry: Option<(bool, u32)>,
}

impl Seen {
    const fn of(state: u32) -> Self {
        Self { state, entry: None }
    }

    /// Nobody asked.
    pub const NOTHING: Self = Self::of(INVALID);
}

/// A connection as the packets of one of its ways have it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Way {
    /// Both ends of an ICMP question have its identifier.
    pub from: End,
    pub to: End,
    pub protocol: u8,
    v6: bool,
    /// Of ICMP: the type of the question, and whether this way has the answers.
    asks: Option<(u8, bool)>,
    /// It goes over `lo`.
    looped: bool,
}

impl Way {
    /// The other way, of packets that are not translated.
    fn back(&self) -> Self {
        let asks = self.asks.map(|(kind, answers)| (kind, !answers));
        Self { from: self.to, to: self.from, asks, ..*self }
    }

    /// The key of the connection, and whether its second end sends this way.
    fn key(&self) -> (Key, bool) {
        let swapped = self.from > self.to;
        let ends = if swapped { [self.to, self.from] } else { [self.from, self.to] };
        let mut kind = self.v6.into();
        if let Some((question, answers)) = self.asks {
            // A host that asks itself has one end.
            let second = self.from != self.to && swapped != answers;
            kind |= u8::from(second) << 1 | question << 2;
        }
        (Key { ends, protocol: self.protocol, kind, looped: self.looped, only: 0 }, swapped)
    }

    /// The key of this way alone, for a connection that is translated.
    fn alone(&self) -> Key {
        let (key, swapped) = self.key();
        Key { only: 1 + u8::from(swapped), ..key }
    }

    /// Whether its ends have ports, or an identifier.
    fn has_ports(&self) -> bool {
        matches!(self.protocol, TCP | UDP) || self.asks.is_some()
    }
}

/// The two ends of a connection, the lesser first.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Key {
    ends: [End; 2],
    protocol: u8,
    /// Its IP version, and of an ICMP question its type and which end asks.
    kind: u8,
    /// It goes over `lo`.
    looped: bool,
    /// Only the packets that the first end sends, with 1, or the second, with 2.
    only: u8,
}

impl Key {
    /// The end that sends, of a key of one way, and the other.
    fn from_to(&self) -> (End, End) {
        let [first, second] = self.ends;
        if self.only == 2 { (second, first) } else { (first, second) }
    }

    fn hash(&self, key: &[u8; 16]) -> usize {
        let mut bytes = [0; 40];
        for ((address, port), out) in self.ends.iter().zip(bytes.chunks_exact_mut(18)) {
            out[..16].copy_from_slice(address);
            out[16..].copy_from_slice(&port.to_ne_bytes());
        }
        bytes[36..].copy_from_slice(&[self.protocol, self.kind, self.looped.into(), self.only]);
        siphash::hash(key, &bytes) as usize
    }
}

/// What a packet does in its connection.
#[derive(Clone, Copy, Debug)]
enum Part {
    Tcp(Segment),
    /// A question, or an answer to one.
    Icmp { answers: bool },
    Other,
}

/// A packet by its connection.
enum Belongs {
    To(Way, Part),
    /// It tells of a packet that went this way.
    About(Way),
    /// It is never of a connection.
    None,
    Invalid,
}

/// The source and the destination in the network header that `load` reads.
fn ends(v6: bool, load: &dyn Fn(usize, &mut [u8]) -> bool) -> Option<([u8; 16], [u8; 16])> {
    let (mut from, mut to) = ([0; 16], [0; 16]);
    let (at, len) = if v6 { (8, 16) } else { (12, 4) };
    (load(at, &mut from[..len]) && load(at + len, &mut to[..len])).then_some((from, to))
}

/// A question's type, for a type of ICMP that asks or answers one.
pub fn question(v6: bool, kind: u8) -> Option<(u8, bool)> {
    Some(match (v6, kind) {
        // Echo, time stamp, information, and address mask (RFC 792 and 950).
        (false, 8 | 13 | 15 | 17) => (kind, false),
        (false, 0) => (8, true),
        (false, 14 | 16 | 18) => (kind - 1, true),
        // Echo (RFC 4443), and node information (RFC 4620).
        (true, 128 | 139) => (kind, false),
        (true, 129 | 140) => (kind - 1, true),
        _ => return None,
    })
}

/// The way that `packet` goes. One over `lo` has `looped`.
fn belongs(packet: &Packet, looped: bool) -> Belongs {
    let load = |at: usize, out: &mut [u8]| packet.load(at, out);
    let (Some((protocol, at)), Some((from, to))) = (packet.transport, ends(packet.v6, &load)) else {
        return Belongs::Invalid;
    };
    let way = Way { from: (from, 0), to: (to, 0), protocol, v6: packet.v6, asks: None, looped };
    let len = (packet.len as usize).saturating_sub(at);
    let port = |place: usize| packet.bytes(at + place).map(u16::from_be_bytes);
    let to_ports = |part: Part| {
        let (Some(source), Some(target)) = (port(0), port(2)) else { return Belongs::Invalid };
        Belongs::To(Way { from: (from, source), to: (to, target), ..way }, part)
    };
    match protocol {
        TCP => {
            let mut header = [0; 60];
            let Some([offset]) = packet.bytes(at + 12) else { return Belongs::Invalid };
            let size = usize::from(offset >> 4) * 4;
            if size < 20 || size > len || !packet.load(at, &mut header[..size]) {
                return Belongs::Invalid;
            }
            let segment = Segment::of(&header[..size], (len - size) as u32);
            if segment.is_real() { to_ports(Part::Tcp(segment)) } else { Belongs::Invalid }
        }
        UDP => match port(4) {
            Some(size) if (8..=len).contains(&size.into()) => to_ports(Part::Other),
            _ => Belongs::Invalid,
        },
        ICMP | ICMP6 if (protocol == ICMP6) == packet.v6 => {
            let Some([kind, _, _, _, high, low, _, _]) = packet.bytes(at) else { return Belongs::Invalid };
            if let Some(asks) = question(packet.v6, kind) {
                let ident = u16::from_be_bytes([high, low]);
                let way = Way { from: (from, ident), to: (to, ident), asks: Some(asks), ..way };
                return Belongs::To(way, Part::Icmp { answers: asks.1 });
            }
            match (packet.v6, kind) {
                // Unreachable, source quench, redirect, time exceeded, and
                // parameter problem, and IPv6's four errors.
                (false, 3 | 4 | 5 | 11 | 12) | (true, 1..=4) => {
                    quoted(packet, at + 8, to, looped).map_or(Belongs::Invalid, Belongs::About)
                }
                // Groups, and neighbor discovery.
                (true, 130..=136 | 143 | 151) => Belongs::None,
                _ => Belongs::Invalid,
            }
        }
        _ => Belongs::To(way, Part::Other),
    }
}

/// The way of the packet that an ICMP error to `sender` quotes at `at`. An error
/// goes to who sent the packet. The quoted lengths and TCP's numbers may be
/// anything, as on Linux: nothing here trusts them, and TCP looks at the numbers
/// itself.
fn quoted(packet: &Packet, at: usize, sender: [u8; 16], looped: bool) -> Option<Way> {
    let load = |place: usize, out: &mut [u8]| packet.load(at + place, out);
    let (protocol, header) = transport(packet.v6, &load)?;
    let (from, to) = ends(packet.v6, &load)?;
    let mut start = [0; 8];
    if from != sender || !load(header, &mut start) {
        return None;
    }
    let word = |place: usize| u16::from_be_bytes([start[place], start[place + 1]]);
    let way = Way { from: (from, 0), to: (to, 0), protocol, v6: packet.v6, asks: None, looped };
    Some(match protocol {
        TCP | UDP => Way { from: (from, word(0)), to: (to, word(2)), ..way },
        ICMP | ICMP6 if (protocol == ICMP6) == packet.v6 => {
            let asks = Some(question(packet.v6, start[0])?);
            Way { from: (from, word(4)), to: (to, word(4)), asks, ..way }
        }
        _ => way,
    })
}

/// How well a connection is known. The least goes first when room is needed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Standing {
    Asked,
    Answered,
    Established,
}

/// Where the packets of a connection come from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Made {
    /// The first from outside, and the answers from this host.
    In,
    Out,
    /// All from outside: it is forwarded.
    Through,
}

#[derive(Clone, Copy, Debug)]
struct Entry {
    key: Key,
    /// The second end of the key began it.
    second: bool,
    made: Made,
    status: u32,
    tcp: Option<Tcp>,
    /// The key of the other way of one that is translated, and the number of
    /// both.
    partner: Option<Key>,
    number: u32,
    /// This row is the answers', and leads to the partner.
    answers: bool,
    /// It is from an address of this host that no rule has written.
    masqueraded: bool,
    /// The next in its chain.
    next: u16,
}

impl Entry {
    /// The address that the first way's packets are from when they leave.
    fn outside(&self) -> [u8; 16] {
        match (self.answers, &self.partner) {
            (true, _) => self.key.from_to().1.0,
            (false, Some(answers)) => answers.from_to().1.0,
            (false, None) => self.key.ends[usize::from(self.second)].0,
        }
    }

    fn standing(&self) -> Standing {
        let ends = self.tcp.is_some_and(|tcp| !tcp.is_open());
        match self.status & (REPLIED | ASSURED) {
            _ if self.tcp.is_some_and(|tcp| matches!(tcp.stage, Stage::Reset(_))) => Standing::Asked,
            // Whoever forges a question to UDP can go on after the answer to it,
            // which he never sees.
            both if both == REPLIED | ASSURED
                && !ends
                && self.made != Made::Through
                && (self.tcp.is_some() || self.made == Made::Out || self.key.looped) =>
            {
                Standing::Established
            }
            0 | ASSURED => Standing::Asked,
            _ => Standing::Answered,
        }
    }

    /// Whether a packet that is a `reply` or not, and goes `out` or came in, is
    /// where the end is that sends it.
    fn fits(&self, reply: bool, out: bool) -> bool {
        self.key.looped
            || self.partner.is_some_and(|partner| partner.looped)
            || out == match self.made {
                Made::In => reply,
                Made::Out => !reply,
                Made::Through => false,
            }
    }

    /// The milliseconds that it stays without another packet.
    fn stays(&self) -> u64 {
        let replied = self.status & REPLIED != 0;
        let seconds = match (&self.tcp, self.key.protocol) {
            (Some(tcp), _) => tcp.stays(replied),
            (None, UDP) if self.status & ASSURED != 0 => 120,
            (None, UDP | ICMP | ICMP6) => 30,
            _ => 600,
        };
        seconds * 1000
    }

    fn seen(&self, reply: bool) -> Seen {
        let state = if reply || self.status & REPLIED != 0 { ESTABLISHED } else { NEW };
        Seen { state, entry: Some((reply, self.status)) }
    }
}

/// A connection whose first packet is with the rules.
pub struct Birth {
    entry: Entry,
    way: Way,
    /// The way as the packet has it when it leaves the rules.
    goal: Way,
    /// `Table::sweeps` from before its address was looked up.
    sweeps: u32,
}

impl Birth {
    pub fn way(&self) -> &Way {
        &self.way
    }

    /// Where its packets go.
    pub fn to(&self) -> [u8; 16] {
        self.goal.to.0
    }

    /// What its first packet is translated to.
    pub fn turn(&self) -> Turn {
        let new = |new: End, old: End| Some(new).filter(|new| *new != old);
        let (from, to) = (new(self.goal.from, self.way.from), new(self.goal.to, self.way.to));
        Turn { from, to, about: false }
    }

    /// Have its packets go to `to`.
    pub fn redirect(&mut self, (addr, port): End) {
        // The identifier stays with who asks.
        let port = if matches!(self.way.protocol, TCP | UDP) { port } else { self.goal.to.1 };
        self.goal.to = (addr, port);
        self.entry.status |= DESTINATION_DONE | if self.goal.to != self.way.to { DESTINATION_NAT } else { 0 };
    }

    /// Have its packets be from `addr`.
    pub fn disguise(&mut self, addr: [u8; 16]) {
        self.goal.from.0 = addr;
        self.mark();
    }

    /// The same, with this host's own address, which was looked up after
    /// `Table::sweeps` was `sweeps`.
    pub fn masquerade(&mut self, addr: [u8; 16], sweeps: u32) {
        (self.entry.masqueraded, self.sweeps) = (true, sweeps);
        self.disguise(addr);
    }

    fn mark(&mut self) {
        self.entry.status |= SOURCE_DONE | if self.goal.from != self.way.from { SOURCE_NAT } else { 0 };
    }

    /// What rules are told of it.
    pub fn seen(&self) -> Seen {
        self.entry.seen(false)
    }

    /// Its packets are forwarded.
    pub fn passes(&mut self) {
        self.entry.made = Made::Through;
    }

    /// Its packets leave by `lo`, or not.
    pub fn leaves(&mut self, looped: bool) {
        self.goal.looped = looped;
    }
}

/// How a connection's port is chosen, for its answers to find back.
#[derive(Clone, Copy, Debug, Default)]
pub struct Ports {
    /// The first and the last of those that a rule names.
    pub range: Option<(u16, u16)>,
    /// Another one than its own, though that is free.
    pub random: bool,
}

/// What a packet does to its connection.
enum Taken {
    Known(Seen),
    /// It is no part of it.
    Not,
    /// It was the last.
    Over(Seen),
    /// It begins another one, and this one is gone.
    Anew,
}

/// Some of the connections, in places that stay theirs.
struct Shelf {
    heads: [u16; CHAINS],
    entries: Vec<Option<Entry>>,
    /// When each is over, and since when it is as well known as it is, which
    /// comes after that in the number. Both are 0 for a free place.
    ends: Vec<u64>,
    ranks: Vec<u64>,
}

/// The bits of a rank that are a time.
const TIME: u32 = 60;

impl Shelf {
    fn new() -> Result<Self, i32> {
        let mut shelf = Self { heads: [NONE; CHAINS], entries: Vec::new(), ends: Vec::new(), ranks: Vec::new() };
        shelf.entries.try_reserve_exact(PLACES).map_err(|_| ENOMEM)?;
        shelf.ends.try_reserve_exact(PLACES).map_err(|_| ENOMEM)?;
        shelf.ranks.try_reserve_exact(PLACES).map_err(|_| ENOMEM)?;
        shelf.entries.resize(PLACES, None);
        shelf.ends.resize(PLACES, 0);
        shelf.ranks.resize(PLACES, 0);
        Ok(shelf)
    }

    fn find(&self, key: &Key, chain: usize, now: u64) -> Option<usize> {
        let mut at = self.heads[chain];
        while let Some(entry) = self.entries.get(usize::from(at))?.as_ref() {
            if entry.key == *key {
                return (self.ends[usize::from(at)] > now).then_some(at.into());
            }
            at = entry.next;
        }
        None
    }

    /// Free a place, whose key's hash is `hash(key)`.
    fn remove(&mut self, at: usize, chain: usize) {
        let Some(gone) = self.entries[at].take() else { return };
        (self.ends[at], self.ranks[at]) = (0, 0);
        let mut before = self.heads[chain];
        if usize::from(before) == at {
            self.heads[chain] = gone.next;
            return;
        }
        while let Some(Some(entry)) = self.entries.get_mut(usize::from(before)) {
            if usize::from(entry.next) == at {
                entry.next = gone.next;
                return;
            }
            before = entry.next;
        }
    }

    /// Note a packet of the connection at a place.
    fn refresh(&mut self, at: usize, now: u64) {
        let Some(entry) = &self.entries[at] else { return };
        let standing = entry.standing() as u64 + 1;
        self.ends[at] = now + entry.stays();
        self.ranks[at] = standing << TIME | (now & ((1 << TIME) - 1));
    }

    /// Take a packet that belongs to the connection at `at`, whose key is in
    /// `chain`.
    fn take(&mut self, at: usize, chain: usize, reply: bool, part: &Part, now: u64) -> Taken {
        let Some(entry) = &mut self.entries[at] else { return Taken::Not };
        let fits = match (&mut entry.tcp, part) {
            (Some(tcp), Part::Tcp(segment)) => tcp.take(reply.into(), segment),
            _ => Fits::Yes,
        };
        match fits {
            Fits::Yes => {
                // A connection of TCP is there once it is open, and any other
                // when it goes on after an answer.
                let goes_on = entry.status & REPLIED != 0;
                let assured = match &entry.tcp {
                    Some(tcp) => tcp.is_open() && (goes_on || reply),
                    None => entry.key.protocol == UDP && goes_on && !reply,
                };
                entry.status |= if reply { REPLIED } else { 0 } | if assured { ASSURED } else { 0 };
                let seen = entry.seen(reply);
                self.refresh(at, now);
                Taken::Known(seen)
            }
            Fits::No => Taken::Not,
            Fits::Refused => {
                entry.status |= if reply { REPLIED } else { 0 };
                let seen = entry.seen(reply);
                self.remove(at, chain);
                Taken::Over(seen)
            }
            Fits::Anew => {
                self.remove(at, chain);
                Taken::Anew
            }
        }
    }

    /// Put a connection that is not there in a place that `room` found.
    fn put(&mut self, at: usize, mut entry: Entry, chain: usize, now: u64, chain_of: impl Fn(&Key) -> usize) {
        if let Some(gone) = self.entries[at].map(|entry| entry.key) {
            self.remove(at, chain_of(&gone));
        }
        entry.next = self.heads[chain];
        self.heads[chain] = at as u16;
        self.entries[at] = Some(entry);
        self.refresh(at, now);
    }

    /// The place for a new connection: a free one, or one whose time is over, or
    /// the oldest of the least known. None when all are established. Place `but` is
    /// given to another one.
    fn room(&self, now: u64, but: Option<usize>) -> Option<usize> {
        let least = |list: &[u64]| {
            let others = list.iter().enumerate().filter(|(at, _)| Some(*at) != but);
            others.min_by_key(|(_, value)| **value).map(|(at, value)| (at, *value))
        };
        let (over, end) = least(&self.ends)?;
        if end <= now {
            return Some(over);
        }
        let (oldest, rank) = least(&self.ranks)?;
        (rank >> TIME != Standing::Established as u64 + 1).then_some(oldest)
    }
}

/// What a packet has with it from one hook to the next, besides what rules are
/// told.
#[derive(Default)]
pub struct Trip {
    pub birth: Option<Birth>,
    pub turn: Option<Turn>,
}

impl Trip {
    const NONE: Self = Self { birth: None, turn: None };
}

/// What a packet of `way` is translated to, when the other way's key is `other`.
/// An error about another keeps an address that is not its connection's.
fn turned(way: &Way, other: &Key, about: bool) -> Turn {
    let (from, to) = other.from_to();
    // The other way's sender is who gets this one.
    let new = |new: End, old: End| Some(new).filter(|new| *new != old);
    Turn { from: new(to, way.from), to: new(from, way.to), about }
}

/// All that are known.
pub struct Table {
    key: [u8; 16],
    shelves: Vec<IrqSpinLock<Shelf>>,
    /// Whether any connection was ever translated.
    turned: AtomicBool,
    numbers: AtomicU32,
    /// How often connections were ended because an address went.
    sweeps: AtomicU32,
}

/// The most ports that are tried for a connection.
const TRIES: u32 = 128;

impl Table {
    /// One whose places are found by a secret key.
    pub fn new(key: [u8; 16]) -> Result<Self, i32> {
        let mut shelves = Vec::new();
        shelves.try_reserve_exact(PARTS).map_err(|_| ENOMEM)?;
        for _ in 0..PARTS {
            shelves.push(IrqSpinLock::new(Shelf::new()?));
        }
        Ok(Self { key, shelves, turned: AtomicBool::new(false), numbers: AtomicU32::new(0), sweeps: AtomicU32::new(0) })
    }

    /// The number of the part, and the chain, of a key.
    fn spot(&self, key: &Key) -> (usize, usize) {
        let hash = key.hash(&self.key);
        (hash % PARTS, hash / PARTS % CHAINS)
    }

    fn place(&self, key: &Key) -> (&IrqSpinLock<Shelf>, usize) {
        let (shelf, chain) = self.spot(key);
        (&self.shelves[shelf], chain)
    }

    /// Note a packet at `now`, in milliseconds, and tell what it is, and what it
    /// is translated to. A packet that begins a connection comes with that, for
    /// `add` once it has passed.
    pub fn look(&self, packet: &Packet, now: u64) -> (Seen, Trip) {
        // What is forwarded has come in too.
        let out = packet.input.index == 0;
        let looped = (if out { packet.output } else { packet.input }).kind == Device::LOOPBACK;
        let (way, part) = match belongs(packet, looped) {
            Belongs::To(way, part) => (way, part),
            Belongs::About(way) => {
                let (seen, turn) = self.related(&way, out, now);
                return (seen, Trip { birth: None, turn });
            }
            Belongs::None => return (Seen::of(UNTRACKED), Trip::NONE),
            Belongs::Invalid => return (Seen::of(INVALID), Trip::NONE),
        };
        if self.turned.load(Ordering::Acquire) {
            if let Some((seen, turn)) = self.look_turned(&way, &part, out, now) {
                return (seen, Trip { birth: None, turn });
            }
        }
        let (key, second) = way.key();
        let (shelf, chain) = self.place(&key);
        let mut shelf = shelf.lock();
        if let Some(at) = shelf.find(&key, chain, now) {
            let Some(entry) = &shelf.entries[at] else { return (Seen::NOTHING, Trip::NONE) };
            // Between two equal ends every packet after the first is an answer,
            // as on Linux. ICMP's say themselves whether they are.
            let same = key.ends[0] == key.ends[1];
            let reply = match part {
                Part::Icmp { answers } => answers,
                _ => same || second != entry.second,
            };
            if !entry.fits(reply, out) {
                return (Seen::of(INVALID), Trip::NONE);
            }
            match shelf.take(at, chain, reply, &part, now) {
                Taken::Known(seen) | Taken::Over(seen) => return (seen, Trip::NONE),
                Taken::Not => return (Seen::of(INVALID), Trip::NONE),
                Taken::Anew => {}
            }
        }
        drop(shelf);
        let tcp = match part {
            Part::Tcp(segment) if !segment.begins() => return (Seen::of(INVALID), Trip::NONE),
            Part::Icmp { answers: true } => return (Seen::of(INVALID), Trip::NONE),
            Part::Tcp(segment) => Some(Tcp::new(&segment)),
            _ => None,
        };
        let made = if out { Made::Out } else { Made::In };
        let entry = Entry {
            key,
            second,
            made,
            status: 0,
            tcp,
            partner: None,
            number: 0,
            answers: false,
            masqueraded: false,
            next: NONE,
        };
        (entry.seen(false), Trip { birth: Some(Birth { entry, way, goal: way, sweeps: 0 }), turn: None })
    }

    /// The row of a key at `now`.
    fn row(&self, key: &Key, now: u64) -> Option<Entry> {
        let (shelf, chain) = self.place(key);
        let shelf = shelf.lock();
        shelf.find(key, chain, now).and_then(|at| shelf.entries[at])
    }

    /// Take away the row of a key, when it has this number.
    fn forget(&self, key: &Key, number: u32, now: u64) {
        let (shelf, chain) = self.place(key);
        let mut shelf = shelf.lock();
        if let Some(at) = shelf.find(key, chain, now) {
            if shelf.entries[at].is_some_and(|entry| entry.number == number) {
                shelf.remove(at, chain);
            }
        }
    }

    /// The first way's row of a translated connection, by either way's key, and
    /// whether that was the answers'.
    fn turned_row(&self, key: &Key, now: u64) -> Option<(Entry, bool)> {
        let row = self.row(key, now)?;
        let partner = row.partner?;
        match self.row(&partner, now).filter(|other| other.number == row.number) {
            Some(other) if row.answers => Some((other, true)),
            Some(_) => Some((row, false)),
            None => {
                self.forget(key, row.number, now);
                None
            }
        }
    }

    /// `look`, for a packet that is of a translated connection.
    fn look_turned(&self, way: &Way, part: &Part, out: bool, now: u64) -> Option<(Seen, Option<Turn>)> {
        let (first, reply) = self.turned_row(&way.alone(), now)?;
        let partner = first.partner?;
        if !first.fits(reply, out) {
            return Some((Seen::of(INVALID), None));
        }
        let turn = Some(turned(way, &if reply { first.key } else { partner }, false));
        let (shelf, chain) = self.place(&first.key);
        let mut shelf = shelf.lock();
        let at = shelf.find(&first.key, chain, now)?;
        if shelf.entries[at].is_none_or(|entry| entry.number != first.number) {
            return None;
        }
        let taken = shelf.take(at, chain, reply, part, now);
        let (end, rank) = (shelf.ends[at], shelf.ranks[at]);
        drop(shelf);
        match taken {
            Taken::Known(seen) => {
                // The other row stays as long.
                let (shelf, chain) = self.place(&partner);
                let mut shelf = shelf.lock();
                if let Some(at) = shelf.find(&partner, chain, now) {
                    (shelf.ends[at], shelf.ranks[at]) = (end, rank);
                }
                Some((seen, turn))
            }
            // Its rules are the connection's, whatever is wrong with it: no
            // address inside is told outside.
            Taken::Not => Some((Seen::of(INVALID), turn)),
            Taken::Over(seen) => {
                self.forget(&partner, first.number, now);
                Some((seen, turn))
            }
            Taken::Anew => {
                self.forget(&partner, first.number, now);
                None
            }
        }
    }

    /// What an ICMP error is, which goes `out` or comes in, about a packet that
    /// went this way.
    fn related(&self, quoted: &Way, out: bool, now: u64) -> (Seen, Option<Turn>) {
        // It goes the other way than the packet that it is about, which has been
        // there. Linux takes one about an answer also before there is any. Of
        // what it forwards, this host tells either end too.
        let fits = |entry: &Entry, reply: bool| {
            (entry.fits(reply, out) || entry.made == Made::Through) && (reply || entry.status & REPLIED != 0)
        };
        let seen = |entry: &Entry, reply| Seen { state: RELATED, entry: Some((reply, entry.status)) };
        // This host also tells itself, over `lo`, of what it cannot send by a wire.
        let there = [quoted.looped, false];
        let ways = there.iter().take(1 + usize::from(quoted.looped)).map(|&looped| Way { looped, ..*quoted });
        if self.turned.load(Ordering::Acquire) {
            if let Some((entry, reply)) = ways.clone().find_map(|way| self.turned_row(&way.back().alone(), now)) {
                let Some(partner) = entry.partner.filter(|_| quoted.looped || fits(&entry, reply)) else {
                    return (Seen::of(INVALID), None);
                };
                let turn = turned(&quoted.back(), &if reply { entry.key } else { partner }, true);
                return (seen(&entry, reply), Some(turn));
            }
        }
        for way in ways {
            let (key, second) = way.key();
            let Some(entry) = self.row(&key, now) else { continue };
            let reply = second == entry.second;
            if quoted.looped || fits(&entry, reply) {
                return (seen(&entry, reply), None);
            }
            break;
        }
        (Seen::of(INVALID), None)
    }

    /// Whether the rules need the whole of a packet that goes out, because it
    /// may be translated: it is of no connection yet, or of one that is.
    pub fn may_turn(&self, packet: &Packet, now: u64) -> bool {
        let turned = |way: &Way| {
            self.turned.load(Ordering::Acquire) && self.row(&way.alone(), now).is_some()
        };
        match belongs(packet, packet.output.kind == Device::LOOPBACK) {
            Belongs::To(way, _) => turned(&way) || self.row(&way.key().0, now).is_none(),
            Belongs::About(way) => turned(&way.back()) || way.looped && turned(&Way { looped: false, ..way }.back()),
            Belongs::None | Belongs::Invalid => false,
        }
    }

    /// Whether the answers to what goes `goal`'s way are another connection's.
    fn is_taken(&self, birth: &Birth, now: u64) -> bool {
        let back = birth.goal.back();
        let turned = || self.turned.load(Ordering::Acquire) && self.turned_row(&back.alone(), now).is_some();
        turned() || birth.goal != birth.way && self.row(&back.key().0, now).is_some()
    }

    /// Choose the port that the packets of `birth` are from, so that the
    /// answers are of no other connection. False when none is free. `random`
    /// is asked for a number.
    pub fn settle(&self, birth: &mut Birth, ports: Ports, random: &dyn Fn() -> u64, now: u64) -> bool {
        let is_question = birth.way.asks.is_some();
        let range = ports.range.filter(|_| !is_question);
        let port = birth.goal.from.1;
        let keeps = range.is_none_or(|(first, last)| (first..=last).contains(&port)) && !ports.random;
        if (keeps || !birth.way.has_ports()) && !self.is_taken(birth, now) {
            birth.mark();
            return true;
        }
        if !birth.way.has_ports() {
            return false;
        }
        // One that only a privileged program had stays one.
        let (first, last) = range.unwrap_or(match port {
            _ if is_question => (0, u16::MAX),
            0..=511 => (1, 511),
            512..=1023 => (600, 1023),
            _ => (1024, u16::MAX),
        });
        let count = u32::from(last.saturating_sub(first)) + 1;
        // All of a few, and of many as many here and there.
        let (start, step) = (random() as u32 % count, if count <= TRIES { 1 } else { 7919 });
        for at in 0..count.min(TRIES) {
            let port = first + ((start + at * step) % count) as u16;
            birth.goal.from.1 = port;
            if is_question {
                birth.goal.to.1 = port;
            }
            if !self.is_taken(birth, now) {
                birth.mark();
                return true;
            }
        }
        false
    }

    /// One of the addresses from `first` to `last`, IPv4's with `v4`: the same
    /// for `birth`'s sender each time, and with `persistent` whomever that
    /// speaks to.
    pub fn choose(&self, birth: &Birth, v4: bool, (first, last): ([u8; 16], [u8; 16]), persistent: bool) -> [u8; 16] {
        let shift = if v4 { 96 } else { 0 };
        let number = |addr: [u8; 16]| u128::from_be_bytes(addr) >> shift;
        let (first, last) = (number(first), number(last).max(number(first)));
        let mut bytes = [0; 32];
        bytes[..16].copy_from_slice(&birth.way.from.0);
        if !persistent {
            bytes[16..].copy_from_slice(&birth.way.to.0);
        }
        let hash = u128::from(siphash::hash(&self.key, &bytes));
        let at = (last - first).checked_add(1).map_or(hash, |count| hash % count);
        ((first + at) << shift).to_be_bytes()
    }

    /// Add a connection whose first packet has passed. False when there is no
    /// room for it, so that the packet is not to pass.
    pub fn add(&self, birth: Birth, now: u64) -> bool {
        let mut entry = Entry { status: birth.entry.status | CONFIRMED, ..birth.entry };
        let chain_of = |key: &Key| self.spot(key).1;
        // Its address was looked up before one went, and `sweep` may have been here
        // already. Its sender sends it again, as whenever this is false.
        let late = || birth.entry.masqueraded && self.sweeps() != birth.sweeps;
        if birth.goal == birth.way {
            let (shelf, chain) = self.place(&entry.key);
            let mut shelf = shelf.lock();
            if late() {
                return false;
            }
            // Another packet of it was faster.
            if shelf.find(&entry.key, chain, now).is_some() {
                return true;
            }
            let Some(at) = shelf.room(now, None) else { return false };
            shelf.put(at, entry, chain, now, chain_of);
            return true;
        }
        let key = birth.goal.back().alone();
        entry.key = birth.way.alone();
        entry.number = self.numbers.fetch_add(1, Ordering::Relaxed);
        entry.partner = Some(key);
        let answers = Entry { key, partner: Some(entry.key), answers: true, ..entry };
        self.turned.store(true, Ordering::Release);
        let ((first, chain), (second, other)) = (self.spot(&entry.key), self.spot(&key));
        // The lower one is taken first, and left last.
        let mut low = self.shelves[first.min(second)].lock();
        let mut high = (first != second).then(|| self.shelves[first.max(second)].lock());
        if late() {
            return false;
        }
        match &mut high {
            None => {
                // Another packet of it was faster, and that one may have got
                // another port.
                if low.find(&entry.key, chain, now).or(low.find(&key, other, now)).is_some() {
                    return false;
                }
                let Some(at) = low.room(now, None) else { return false };
                let Some(next) = low.room(now, Some(at)) else { return false };
                low.put(at, entry, chain, now, chain_of);
                low.put(next, answers, other, now, chain_of);
            }
            Some(high) => {
                let (mine, theirs) = if first < second { (&mut low, high) } else { (high, &mut low) };
                if mine.find(&entry.key, chain, now).or(theirs.find(&key, other, now)).is_some() {
                    return false;
                }
                let (Some(at), Some(next)) = (mine.room(now, None), theirs.room(now, None)) else { return false };
                mine.put(at, entry, chain, now, chain_of);
                theirs.put(next, answers, other, now, chain_of);
            }
        }
        true
    }

    /// How often `sweep` was called.
    pub fn sweeps(&self) -> u32 {
        self.sweeps.load(Ordering::Acquire)
    }

    /// End the masqueraded connections, of IPv6 with true, from an address that is
    /// not there any more.
    pub fn sweep(&self, is_there: impl Fn(bool, &[u8; 16]) -> bool) {
        // `add` either sees this, or was before this comes to its part.
        self.sweeps.fetch_add(1, Ordering::AcqRel);
        for shelf in &self.shelves {
            let mut shelf = shelf.lock();
            for at in 0..PLACES {
                let gone = |entry: &Entry| entry.masqueraded && !is_there(entry.key.kind & 1 != 0, &entry.outside());
                if let Some(entry) = shelf.entries[at].filter(gone) {
                    shelf.remove(at, self.spot(&entry.key).1);
                }
            }
        }
    }

    /// How many connections are known at `now`.
    pub fn count(&self, now: u64) -> usize {
        let on = |shelf: &Shelf| {
            let rows = shelf.entries.iter().zip(&shelf.ends);
            rows.filter(|(row, end)| **end > now && row.is_some_and(|row| !row.answers)).count()
        };
        self.shelves.iter().map(|shelf| on(&shelf.lock())).sum()
    }
}

/// The most that a table holds.
pub const MOST: usize = PARTS * PLACES;
