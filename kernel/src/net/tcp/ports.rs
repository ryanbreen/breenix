//! Who holds the local ports, counted by what can keep another socket from one, so
//! that a bind asks a few counts however many connections there are on the port.

use super::super::ip::{Bound, Ip};
use super::super::tcp_ident::PortSet;
use super::buckets::{Buckets, Room};
use super::Claim;
use crate::fs::attrs::Kuid;

/// The holders of a port that are counted together.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Scope {
    /// Those at this one address.
    Here(Ip),
    /// Those at a wildcard that covers IPv4, or IPv6.
    Any4,
    Any6,
    /// All that hold the port for IPv4, or for IPv6.
    All4,
    All6,
}

/// Where a holder at `at` counts.
fn counted(at: Bound) -> [Option<Scope>; 4] {
    let (here, any4, any6) = parts(at);
    let all4 = (any4 || here.is_some_and(|ip| ip.is_v4())).then_some(Scope::All4);
    let all6 = (any6 || here.is_some_and(|ip| !ip.is_v4())).then_some(Scope::All6);
    match here {
        Some(ip) => [Some(Scope::Here(ip)), all4, all6, None],
        None => [any4.then_some(Scope::Any4), any6.then_some(Scope::Any6), all4, all6],
    }
}

/// The holders whose address overlaps with `at` (`Bound::overlaps`).
fn overlapping(at: Bound) -> [Option<Scope>; 2] {
    match parts(at) {
        (Some(ip), ..) => [Some(Scope::Here(ip)), Some(if ip.is_v4() { Scope::Any4 } else { Scope::Any6 })],
        (None, any4, any6) => [any4.then_some(Scope::All4), any6.then_some(Scope::All6)],
    }
}

/// The one address of `at`, or which versions its wildcard covers.
fn parts(at: Bound) -> (Option<Ip>, bool, bool) {
    if !at.addr.is_any() {
        return (Some(at.addr), false, false);
    }
    let v6 = at.addr == Ip::ANY_V6;
    (None, !(v6 && at.v6only), v6)
}

/// What holds a port.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Holder {
    /// A socket that has bound it.
    Bound,
    Listener,
    /// A connection, one in TIME_WAIT too.
    Connection,
}

#[derive(Clone, Copy, Default)]
struct Count {
    all: u32,
    /// Those with SO_REUSEADDR, which a listener shares with nobody.
    reusing: u32,
    listening: u32,
    bound: u32,
}

/// The holders of `port` in `scope`: all, or those of one SO_REUSEPORT group.
struct Holders {
    port: u16,
    scope: Scope,
    group: Option<Kuid>,
    count: Count,
}

type Name = (u16, Scope, Option<Kuid>);

fn key((port, scope, group): Name) -> [u8; 24] {
    let mut key = [0; 24];
    let kind = match scope {
        Scope::Here(ip) => {
            key[..16].copy_from_slice(&ip.as_v6());
            0
        }
        Scope::Any4 => 1,
        Scope::Any6 => 2,
        Scope::All4 => 3,
        Scope::All6 => 4,
    };
    key[16..18].copy_from_slice(&port.to_be_bytes());
    key[18] = kind;
    if let Some(group) = group {
        key[19] = 1;
        key[20..].copy_from_slice(&group.number().to_be_bytes());
    }
    key
}

/// The keys of the counts that a holder without a group is in.
#[cfg(test)]
pub(super) fn keys_at(addr: Ip, port: u16) -> Vec<[u8; 24]> {
    names(addr.into(), port, &Claim::default()).map(key).collect()
}

pub(super) struct Ports {
    holders: Buckets<Holders>,
    /// The ports that anything holds.
    used: PortSet,
}

/// Where a holder at `at` counts: among all, and among those of its group.
fn names(at: Bound, port: u16, claim: &Claim) -> impl Iterator<Item = Name> {
    let groups = [Some(None), claim.group.map(Some)];
    let scopes = counted(at).into_iter().flatten();
    scopes.flat_map(move |scope| groups.into_iter().flatten().map(move |group| (port, scope, group)))
}

impl Ports {
    pub const fn new() -> Self {
        Self { holders: Buckets::new(), used: PortSet::new() }
    }

    fn position(&self, name: Name) -> Option<usize> {
        self.holders.position(&key(name), |holders| {
            #[cfg(test)]
            super::lookup_probe::visit(super::lookup_probe::Index::Bind);
            (holders.port, holders.scope, holders.group) == name
        })
    }

    fn count(&self, name: Name) -> Count {
        self.position(name).map_or(Count::default(), |at| self.holders.get(at).count)
    }

    /// Room for one more holder.
    pub fn try_reserve(&mut self, at: Bound, claim: &Claim) -> Result<(), i32> {
        #[cfg(test)]
        super::lookup_probe::reserve(super::lookup_probe::Index::Bind)?;
        self.holders.try_reserve(names(at, 0, claim).count())
    }

    /// Count a holder there is room for.
    pub fn take(&mut self, at: Bound, port: u16, claim: &Claim, holder: Holder) {
        self.used.insert(port);
        for name in names(at, port, claim) {
            let index = self.position(name).unwrap_or_else(|| {
                let (port, scope, group) = name;
                self.holders.push_reserved(&key(name), Holders { port, scope, group, count: Count::default() });
                self.holders.len() - 1
            });
            let count = &mut self.holders.get_mut(index).count;
            count.all += 1;
            count.reusing += u32::from(claim.reuse && holder != Holder::Listener);
            count.listening += u32::from(holder == Holder::Listener);
            count.bound += u32::from(holder == Holder::Bound);
        }
    }

    /// Forget a holder. The connections and listeners of the fixtures take over a
    /// binding that nobody made: then there is none to forget.
    pub fn release(&mut self, at: Bound, port: u16, claim: &Claim, holder: Holder) {
        if holder == Holder::Bound && names(at, port, claim).any(|name| self.count(name).bound == 0) {
            return;
        }
        for name in names(at, port, claim) {
            let index = self.position(name).expect("a holder is counted until it goes");
            let count = &mut self.holders.get_mut(index).count;
            count.all -= 1;
            count.reusing -= u32::from(claim.reuse && holder != Holder::Listener);
            count.listening -= u32::from(holder == Holder::Listener);
            count.bound -= u32::from(holder == Holder::Bound);
            if count.all == 0 {
                self.holders.remove(index);
            }
        }
        if [Scope::All4, Scope::All6].into_iter().all(|scope| self.count((port, scope, None)).all == 0) {
            self.used.remove(port);
        }
    }

    /// A connection's SO_REUSEADDR is now `reuse`.
    pub fn set_reuse(&mut self, at: Bound, port: u16, claim: &Claim, reuse: bool) {
        for name in names(at, port, claim) {
            if let Some(index) = self.position(name) {
                let count = &mut self.holders.get_mut(index).count;
                count.reusing = if reuse { count.reusing + 1 } else { count.reusing - 1 };
            }
        }
    }

    /// Whether a holder keeps a socket with `claim` from `at` and `port`: one at an
    /// overlapping address, unless both set SO_REUSEADDR and it does not listen, or
    /// both are of one SO_REUSEPORT group.
    pub fn conflict(&self, at: Bound, port: u16, claim: &Claim) -> bool {
        self.any_outside(at, port, claim, |count| if claim.reuse { count.all - count.reusing } else { count.all })
    }

    /// Whether a listener does.
    pub fn listener_conflict(&self, at: Bound, port: u16, claim: &Claim) -> bool {
        self.any_outside(at, port, claim, |count| count.listening)
    }

    fn any_outside(&self, at: Bound, port: u16, claim: &Claim, of: impl Fn(Count) -> u32) -> bool {
        overlapping(at).into_iter().flatten().any(|scope| {
            let count = |group| of(self.count((port, scope, group)));
            count(None) != claim.group.map_or(0, |group| count(Some(group)))
        })
    }

    /// The first ephemeral port from `start` on, and then from the first, that
    /// nothing holds at any address.
    pub fn unused(&self, start: u16) -> Option<u16> {
        self.used.first_free(start)
    }

    pub fn wants_room(&self) -> Option<usize> {
        self.holders.wants_room()
    }

    pub fn move_into(&mut self, room: &mut PortRoom) {
        self.holders.move_into(&mut room.0);
    }

    #[cfg(test)]
    pub fn capacity(&self) -> usize {
        self.holders.capacity()
    }
}

/// Memory for another number of holders.
pub(super) struct PortRoom(Room<Holders>);

impl PortRoom {
    pub fn new(size: usize) -> Result<Self, i32> {
        Room::new(size).map(Self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The counts answer what a walk over all that hold a port would.
    #[test]
    fn a_few_counts_say_what_a_walk_over_the_holders_would() {
        let v4 = |last| Ip::from([10, 0, 0, last]);
        let mut places: Vec<Bound> = [v4(1), v4(2), Ip::ANY_V4, Ip::ANY_V6, Ip::from([1; 16])].map(Bound::from).to_vec();
        places.push(Bound { addr: Ip::ANY_V6, v6only: true });
        let mut ports = Ports::new();
        let mut held: Vec<(Bound, u16, Claim, Holder)> = Vec::new();
        let mut state = 0x9e37_79b9_7f4a_7c15_u64;
        let mut draw = |most: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 20) as usize % most
        };
        for turn in 0..60_000 {
            // Many, then few, so that the table grows and shrinks.
            let most = if turn / 6_000 % 2 == 0 { 400 } else { 5 };
            let (at, port) = (places[draw(places.len())], 40_000 + draw(120) as u16);
            let group = [None, None, Some(Kuid::stored(1)), Some(Kuid::stored(2))][draw(4)];
            let claim = Claim { reuse: draw(2) == 0, group, device: None };
            let kept = |count_reuse: bool, listening: bool| held.iter().any(|(there, other, its, holder)| {
                let reuses = count_reuse && claim.reuse && its.reuse && *holder != Holder::Listener;
                *other == port && there.overlaps(&at) && !reuses && !(group.is_some() && its.group == group)
                    && (!listening || *holder == Holder::Listener)
            });
            assert_eq!(ports.conflict(at, port, &claim), kept(true, false), "turn {turn}");
            assert_eq!(ports.listener_conflict(at, port, &claim), kept(false, true), "turn {turn}");
            let free = (0..120).map(|n| 40_000 + n).find(|port| held.iter().all(|(_, other, ..)| other != port));
            assert_eq!(ports.unused(40_000), Some(free.unwrap_or(40_120)));
            if held.len() < most && draw(3) != 0 {
                let holder = [Holder::Bound, Holder::Listener, Holder::Connection][draw(3)];
                ports.try_reserve(at, &claim).unwrap();
                ports.take(at, port, &claim, holder);
                held.push((at, port, claim, holder));
            } else if !held.is_empty() {
                let at = draw(held.len());
                if held[at].3 == Holder::Connection && draw(4) == 0 {
                    let (place, port, claim, _) = held[at];
                    ports.set_reuse(place, port, &claim, !claim.reuse);
                    held[at].2.reuse = !claim.reuse;
                } else {
                    let (place, port, claim, holder) = held.swap_remove(at);
                    ports.release(place, port, &claim, holder);
                }
            }
            if let Some(size) = ports.wants_room().filter(|_| draw(8) == 0) {
                ports.move_into(&mut PortRoom::new(size).unwrap());
            }
        }
    }
}
