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
//! connection. No packets from outside alone can make one established.
//!
//! What the states mean is of nft(8), "CONNTRACK EXPRESSIONS", and how long a
//! silent connection stays is of the kernel documentation of Linux, "Netfilter
//! Conntrack Sysfs variables", as are its answers to each kind of packet by
//! experiment (tools/firewall-suite).

use alloc::vec::Vec;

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

/// The two ends of a connection, the lesser first.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Key {
    ends: [([u8; 16], u16); 2],
    protocol: u8,
    /// Its IP version, and of an ICMP question its type and which end asks.
    kind: u8,
    /// It goes over `lo`.
    looped: bool,
}

impl Key {
    /// The key on a wire, and whether `from` is its second end.
    fn new(v6: bool, protocol: u8, from: ([u8; 16], u16), to: ([u8; 16], u16)) -> (Self, bool) {
        let swapped = from > to;
        let ends = if swapped { [to, from] } else { [from, to] };
        (Self { ends, protocol, kind: v6.into(), looped: false }, swapped)
    }

    fn hash(&self, key: &[u8; 16]) -> usize {
        let mut bytes = [0; 39];
        for ((address, port), out) in self.ends.iter().zip(bytes.chunks_exact_mut(18)) {
            out[..16].copy_from_slice(address);
            out[16..].copy_from_slice(&port.to_ne_bytes());
        }
        bytes[36..].copy_from_slice(&[self.protocol, self.kind, self.looped.into()]);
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
    /// Its first end or its second sent it.
    To(Key, bool, Part),
    /// It tells of a packet of this one.
    About(Key, bool),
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
fn question(v6: bool, kind: u8) -> Option<(u8, bool)> {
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

/// The key of a question with this identifier from one address to another, and
/// whether its asker is the second end.
fn asked(v6: bool, kind: u8, ident: u16, asker: [u8; 16], other: [u8; 16]) -> (Key, bool) {
    let (mut key, swapped) = Key::new(v6, if v6 { ICMP6 } else { ICMP }, (asker, ident), (other, ident));
    key.kind = key.kind | u8::from(swapped) << 1 | kind << 2;
    (key, swapped)
}

fn belongs(packet: &Packet) -> Belongs {
    let load = |at: usize, out: &mut [u8]| packet.load(at, out);
    let (Some((protocol, at)), Some((from, to))) = (packet.transport, ends(packet.v6, &load)) else {
        return Belongs::Invalid;
    };
    let len = (packet.len as usize).saturating_sub(at);
    let port = |place: usize| packet.bytes(at + place).map(u16::from_be_bytes);
    let to_ports = |part: Part| {
        let (Some(source), Some(target)) = (port(0), port(2)) else { return Belongs::Invalid };
        let (key, swapped) = Key::new(packet.v6, protocol, (from, source), (to, target));
        Belongs::To(key, swapped, part)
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
            if let Some((kind, answers)) = question(packet.v6, kind) {
                let ident = u16::from_be_bytes([high, low]);
                let (asker, other) = if answers { (to, from) } else { (from, to) };
                let (key, swapped) = asked(packet.v6, kind, ident, asker, other);
                return Belongs::To(key, swapped != answers, Part::Icmp { answers });
            }
            match (packet.v6, kind) {
                // Unreachable, source quench, redirect, time exceeded, and
                // parameter problem, and IPv6's four errors.
                (false, 3 | 4 | 5 | 11 | 12) | (true, 1..=4) => {
                    quoted(packet, at + 8, to).map_or(Belongs::Invalid, |(key, second)| Belongs::About(key, second))
                }
                // Groups, and neighbor discovery.
                (true, 130..=136 | 143 | 151) => Belongs::None,
                _ => Belongs::Invalid,
            }
        }
        _ => {
            let (key, swapped) = Key::new(packet.v6, protocol, (from, 0), (to, 0));
            Belongs::To(key, swapped, Part::Other)
        }
    }
}

/// The connection of the packet that an ICMP error to `sender` quotes at `at`, and
/// whether the second end sent that. An error goes to who sent the packet. The
/// quoted lengths and TCP's numbers may be anything, as on Linux: nothing here
/// trusts them, and TCP looks at the numbers itself.
fn quoted(packet: &Packet, at: usize, sender: [u8; 16]) -> Option<(Key, bool)> {
    let load = |place: usize, out: &mut [u8]| packet.load(at + place, out);
    let (protocol, header) = transport(packet.v6, &load)?;
    let (from, to) = ends(packet.v6, &load)?;
    let mut start = [0; 8];
    if from != sender || !load(header, &mut start) {
        return None;
    }
    let word = |place: usize| u16::from_be_bytes([start[place], start[place + 1]]);
    Some(match protocol {
        TCP | UDP => Key::new(packet.v6, protocol, (from, word(0)), (to, word(2))),
        ICMP | ICMP6 if (protocol == ICMP6) == packet.v6 => {
            let (kind, answers) = question(packet.v6, start[0])?;
            let (asker, other) = if answers { (to, from) } else { (from, to) };
            let (key, swapped) = asked(packet.v6, kind, word(4), asker, other);
            (key, swapped != answers)
        }
        _ => Key::new(packet.v6, protocol, (from, 0), (to, 0)),
    })
}

/// How well a connection is known. The least goes first when room is needed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Standing {
    Asked,
    Answered,
    Established,
}

#[derive(Clone, Copy, Debug)]
struct Entry {
    key: Key,
    /// The second end of the key began it.
    second: bool,
    /// Its first packet went out.
    out: bool,
    status: u32,
    tcp: Option<Tcp>,
    /// The next in its chain.
    next: u16,
}

impl Entry {
    fn standing(&self) -> Standing {
        let ends = self.tcp.is_some_and(|tcp| !tcp.is_open());
        match self.status & (REPLIED | ASSURED) {
            _ if self.tcp.is_some_and(|tcp| matches!(tcp.stage, Stage::Reset(_))) => Standing::Asked,
            // Whoever forges a question to UDP can go on after the answer to it,
            // which he never sees.
            both if both == REPLIED | ASSURED && !ends && (self.tcp.is_some() || self.out || self.key.looped) => {
                Standing::Established
            }
            0 | ASSURED => Standing::Asked,
            _ => Standing::Answered,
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

    /// The place for a new connection: a free one, or one whose time is over, or
    /// the oldest of the least known. None when all are established.
    fn room(&self, now: u64) -> Option<usize> {
        let least = |list: &[u64]| list.iter().enumerate().min_by_key(|(_, value)| **value).map(|(at, value)| (at, *value));
        let (over, end) = least(&self.ends)?;
        if end <= now {
            return Some(over);
        }
        let (oldest, rank) = least(&self.ranks)?;
        (rank >> TIME != Standing::Established as u64 + 1).then_some(oldest)
    }
}

/// All that are known.
pub struct Table {
    key: [u8; 16],
    shelves: Vec<IrqSpinLock<Shelf>>,
}

impl Table {
    /// One whose places are found by a secret key.
    pub fn new(key: [u8; 16]) -> Result<Self, i32> {
        let mut shelves = Vec::new();
        shelves.try_reserve_exact(PARTS).map_err(|_| ENOMEM)?;
        for _ in 0..PARTS {
            shelves.push(IrqSpinLock::new(Shelf::new()?));
        }
        Ok(Self { key, shelves })
    }

    /// The part and the chain of a key.
    fn place(&self, key: &Key) -> (&IrqSpinLock<Shelf>, usize) {
        let hash = key.hash(&self.key);
        (&self.shelves[hash % PARTS], hash / PARTS % CHAINS)
    }

    /// Note a packet at `now`, in milliseconds, and tell what it is. A packet
    /// that begins a connection comes with that, for `add` once it has passed.
    pub fn look(&self, packet: &Packet, now: u64) -> (Seen, Option<Birth>) {
        let out = packet.output.index != 0;
        let looped = (if out { packet.output } else { packet.input }).kind == Device::LOOPBACK;
        let (key, second, part) = match belongs(packet) {
            Belongs::To(key, second, part) => (Key { looped, ..key }, second, part),
            Belongs::About(key, second) => return (self.related(Key { looped, ..key }, second, out, now), None),
            Belongs::None => return (Seen::of(UNTRACKED), None),
            Belongs::Invalid => return (Seen::of(INVALID), None),
        };
        let (shelf, chain) = self.place(&key);
        let mut shelf = shelf.lock();
        if let Some(at) = shelf.find(&key, chain, now) {
            let Some(entry) = &mut shelf.entries[at] else { return (Seen::NOTHING, None) };
            // Between two equal ends every packet after the first is an answer,
            // as on Linux. ICMP's say themselves whether they are.
            let same = key.ends[0] == key.ends[1];
            let reply = match part {
                Part::Icmp { answers } => answers,
                _ => same || second != entry.second,
            };
            if !looped && (entry.out != reply) != out {
                return (Seen::of(INVALID), None);
            }
            let fits = match (&mut entry.tcp, &part) {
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
                    shelf.refresh(at, now);
                    return (seen, None);
                }
                Fits::No => return (Seen::of(INVALID), None),
                Fits::Refused => {
                    entry.status |= if reply { REPLIED } else { 0 };
                    let seen = entry.seen(reply);
                    shelf.remove(at, chain);
                    return (seen, None);
                }
                Fits::Anew => shelf.remove(at, chain),
            }
        }
        drop(shelf);
        let tcp = match part {
            Part::Tcp(segment) if !segment.begins() => return (Seen::of(INVALID), None),
            Part::Icmp { answers: true } => return (Seen::of(INVALID), None),
            Part::Tcp(segment) => Some(Tcp::new(&segment)),
            _ => None,
        };
        let entry = Entry { key, second, out, status: 0, tcp, next: NONE };
        (entry.seen(false), Some(Birth { entry }))
    }

    /// What an ICMP error is, which goes `out` or comes in, about a packet of the
    /// second end or the first.
    fn related(&self, key: Key, second: bool, out: bool, now: u64) -> Seen {
        let known = |key: Key| {
            let (shelf, chain) = self.place(&key);
            let shelf = shelf.lock();
            shelf.find(&key, chain, now).and_then(|at| shelf.entries[at])
        };
        // This host also tells itself, over `lo`, of what it cannot send by a wire.
        let entry = known(key).or_else(|| known(Key { looped: false, ..key }).filter(|_| key.looped));
        // It goes the other way than the packet that it is about, which has been
        // there. Linux takes one about an answer also before there is any.
        let fits = |entry: &Entry| {
            let answer = second != entry.second;
            key.looped || (entry.out != answer) != out && (!answer || entry.status & REPLIED != 0)
        };
        match entry.filter(fits) {
            Some(entry) => Seen { state: RELATED, entry: Some((second == entry.second, entry.status)) },
            None => Seen::of(INVALID),
        }
    }

    /// Add a connection whose first packet has passed. False when there is no
    /// room for it, so that the packet is not to pass.
    pub fn add(&self, birth: Birth, now: u64) -> bool {
        let mut entry = birth.entry;
        let (shelf, chain) = self.place(&entry.key);
        let mut shelf = shelf.lock();
        if shelf.find(&entry.key, chain, now).is_some() {
            // Another packet of it was faster.
            return true;
        }
        let Some(at) = shelf.room(now) else { return false };
        if let Some(gone) = shelf.entries[at].map(|entry| entry.key) {
            shelf.remove(at, self.place(&gone).1);
        }
        entry.status |= CONFIRMED;
        entry.next = shelf.heads[chain];
        shelf.heads[chain] = at as u16;
        shelf.entries[at] = Some(entry);
        shelf.refresh(at, now);
        true
    }

    /// How many connections are known at `now`.
    pub fn count(&self, now: u64) -> usize {
        self.shelves.iter().map(|shelf| shelf.lock().ends.iter().filter(|end| **end > now).count()).sum()
    }
}

/// The most that a table holds.
pub const MOST: usize = PARTS * PLACES;
