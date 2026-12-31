//! The neighbors of one link and their hardware addresses, for ARP (`arp.rs`) and for
//! neighbor discovery (`ndisc.rs`) alike: the states of RFC 4861 section 7.3, and the
//! packets that wait for an address (section 7.2.2).
//!
//! Pure state, with the time passed in as monotonic milliseconds: the caller holds the
//! lock, and sends what this asks for once it has let go of it. Only a timer asks. However
//! many packets, connections, and timeouts want one address, a question about it goes out
//! once in a while (RFC 1122 section 2.3.2.1 has once a second as the most).
//!
//! Those that are asked for have a room of their own, so that a program that looks for
//! each host of a network, or a stranger whose packets have this host ask, takes no place
//! of the neighbors that answered.
//!
//! A link remembers up to `KNOWN` that answered. The first have their places in the table,
//! which need no heap, and the others are in the order of their addresses, so that a packet
//! finds its neighbor among them in a few steps.

use alloc::boxed::Box;
use alloc::collections::TryReserveError;
use alloc::vec::Vec;
use core::mem::MaybeUninit;
use core::sync::atomic::{AtomicUsize, Ordering};

use super::TxError;

/// RFC 4861 section 10's times, in milliseconds: between two questions, and for how long
/// an answer counts.
pub const ASK_MS: u64 = 1_000;
pub const REACHABLE_MS: u64 = 30_000;
/// How long after its use a stale one is asked, and how often without an answer.
const DELAY_MS: u64 = 5_000;
const ASKS: u8 = 3;
/// An answer younger than this is believed, whatever gets lost behind that neighbor.
const BELIEVED_MS: u64 = 5_000;
/// Packets that wait for one address. RFC 4861 section 7.2.2 asks for at least one, and has
/// a new one replace the oldest.
pub const PENDING: usize = 3;
/// Addresses that a link has room to ask for at once: each one of a network with a prefix of
/// 24 bits, and at most this many of them for others than sockets of this host.
pub const ROOM: usize = 256;
pub const ROOM_FOR_OTHERS: usize = 64;
/// Without room, a new address takes the place of the one that is asked for longest, once
/// that one had this long for its answer.
const ANSWER_MS: u64 = 1_000;

/// Neighbors with a hardware address that a link remembers.
pub const KNOWN: usize = 1024;
/// The most of them that are on the heap, on all links and of IPv4 and IPv6 together: a
/// little more than 1 MiB.
const ON_HEAP: usize = 8192;
/// The most entries of a link: those that answered, and those that are asked for.
pub const MOST: usize = KNOWN + ROOM;
static PLACES: AtomicUsize = AtomicUsize::new(0);

/// One of the `ON_HEAP`, until it is dropped.
struct Place;

impl Place {
    fn take() -> Option<Self> {
        let more = |held: usize| (held < ON_HEAP).then_some(held + 1);
        PLACES.fetch_update(Ordering::Relaxed, Ordering::Relaxed, more).ok().map(|_| Self)
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        PLACES.fetch_sub(1, Ordering::Relaxed);
    }
}

/// The most memory that packets hold while they wait, on all links and of IPv4 and IPv6
/// together. What others than sockets send waits while less than a quarter of it is taken.
pub const WAITING_BYTES: usize = 4 << 20;
static WAITING: AtomicUsize = AtomicUsize::new(0);

/// What can wait for an address.
pub trait Waits {
    /// The bytes of memory that it holds.
    fn bytes(&self) -> usize;
}

/// A part of `WAITING_BYTES`, until it is dropped.
struct Share(usize);

impl Share {
    fn take(bytes: usize, by_socket: bool) -> Option<Self> {
        let most = if by_socket { WAITING_BYTES } else { WAITING_BYTES / 4 };
        let more = |held: usize| held.checked_add(bytes).filter(|&held| held <= most);
        WAITING.fetch_update(Ordering::Relaxed, Ordering::Relaxed, more).ok().map(|_| Self(bytes))
    }
}

impl Drop for Share {
    fn drop(&mut self) {
        WAITING.fetch_sub(self.0, Ordering::Relaxed);
    }
}

/// The packets that wait for one address, oldest first.
struct Queue<P>([Option<(P, Share)>; PENDING]);

/// Packets that waited, for whoever tells their senders what became of them.
pub type Waited<P> = [Option<P>; PENDING];

impl<P> Queue<P> {
    const fn new() -> Self {
        Self([const { None }; PENDING])
    }

    fn is_empty(&self) -> bool {
        self.0[0].is_none()
    }

    fn take(&mut self) -> Option<P> {
        let packet = self.0[0].take();
        self.0.rotate_left(1);
        packet.map(|(packet, _)| packet)
    }

    fn take_all(&mut self) -> Waited<P> {
        core::array::from_fn(|_| self.take())
    }

    /// Have `packet` wait. Gives back the oldest where that made room for it.
    fn hold(&mut self, packet: P, share: Share) -> Option<P> {
        let oldest = if self.0[PENDING - 1].is_some() { self.take() } else { None };
        if let Some(free) = self.0.iter_mut().find(|slot| slot.is_none()) {
            *free = Some((packet, share));
        }
        oldest
    }
}

/// How well a neighbor's hardware address is known (section 7.3.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// Everybody was asked for it `sent` times; no address yet.
    Incomplete { sent: u8, due: u64 },
    /// It answered. `Stale` after `until`.
    Reachable { until: u64 },
    /// Used as it is. The next packet to it begins the check.
    Stale,
    /// In use, and asked at `due`.
    Delay { due: u64 },
    /// Asked by unicast `sent` times.
    Probe { sent: u8, due: u64 },
    /// Set by hand to stay: neither relearned, asked, nor given up for another.
    Permanent,
}

pub struct Neighbor<A, P> {
    pub addr: A,
    /// Meaningful outside `Incomplete`.
    pub mac: [u8; 6],
    pub state: State,
    /// Whether a socket of this host sent to it, and not only this host's
    /// answers, or others that it forwards for.
    by_socket: bool,
    /// `Neighbors::sends` when a packet last went to it, or 0 before the first.
    used: u64,
    /// When it was last asked for, and when it last answered with this address.
    asked_ms: Option<u64>,
    answered_ms: Option<u64>,
    /// When it was first asked for, while it is.
    since_ms: u64,
    /// None when nothing waits.
    pending: Option<Box<Queue<P>>>,
}

/// Something to do for a neighbor.
pub enum Step<P> {
    /// Send it a packet that waited, to this hardware address.
    Give([u8; 6], P),
    /// Ask everybody for it.
    AskAll,
    /// Ask itself, at this hardware address.
    Ask([u8; 6]),
    /// It did not answer, and is forgotten. These waited for it.
    Gone(Waited<P>),
}

/// What became of a packet given to `send`.
pub enum Sent<P> {
    /// It goes to this hardware address now.
    Now([u8; 6], P),
    /// It waits for the answer: in place of an older one for the same address, and in place
    /// of those that waited for another one, which is asked for no more.
    Held(Option<P>, Waited<P>),
    /// It cannot wait.
    Refused(P, Lack),
}

/// Why a packet cannot wait for an address.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lack {
    /// Too much waits already, so the neighbor cannot be reached now.
    Room,
    /// The heap refused the memory.
    Heap,
}

impl From<Lack> for TxError {
    fn from(lack: Lack) -> Self {
        match lack {
            Lack::Room => TxError::NoHost,
            Lack::Heap => TxError::NoBufs,
        }
    }
}

/// A list of what `copy` finds under its lock. That copies all there is when the list has room
/// for it, and nothing otherwise, and returns how many there are. The memory is taken between
/// two calls, when others can come, so in the end there is room for the `MOST` that can be.
pub fn list<T>(mut copy: impl FnMut(&mut Vec<T>) -> usize) -> Result<Vec<T>, TryReserveError> {
    let (mut list, mut tries) = (Vec::new(), 0);
    loop {
        let count = copy(&mut list);
        if count <= list.capacity() {
            return Ok(list);
        }
        tries += 1;
        list.try_reserve_exact(if tries < 3 { count } else { count.max(MOST) })?;
    }
}

impl<A, P> Neighbor<A, P> {
    /// One that nothing was sent to yet.
    fn new(addr: A) -> Self {
        Self {
            addr,
            mac: [0; 6],
            state: State::Stale,
            by_socket: false,
            used: 0,
            asked_ms: None,
            answered_ms: None,
            since_ms: u64::MAX,
            pending: None,
        }
    }

    /// Whether its address is still asked for.
    pub fn is_incomplete(&self) -> bool {
        matches!(self.state, State::Incomplete { .. })
    }

    /// Its state at `now`.
    pub fn state_at(&self, now: u64) -> State {
        match self.state {
            State::Reachable { until } if now >= until => State::Stale,
            state => state,
        }
    }

    /// It answered this host at `now`, which counts until `until`.
    pub fn confirm(&mut self, now: u64, until: u64) {
        self.state = State::Reachable { until };
        self.answered_ms = Some(now);
    }

    /// Its address is `mac` now, by what nobody asked for.
    pub fn move_to(&mut self, mac: [u8; 6]) {
        (self.mac, self.state, self.answered_ms) = (mac, State::Stale, None);
    }

    /// A packet goes to it, the link's `sends`th: its hardware address, unless
    /// that is still asked for. One that was not confirmed for a while is to be
    /// confirmed (section 7.3.3).
    fn used_at(&mut self, now: u64, sends: u64) -> Option<[u8; 6]> {
        self.used = sends;
        if self.is_incomplete() {
            return None;
        }
        if self.state_at(now) == State::Stale {
            self.state = State::Delay { due: now + DELAY_MS };
        }
        Some(self.mac)
    }

    /// The next packet that waits for it.
    fn take_pending(&mut self) -> Option<P> {
        let queue = self.pending.as_mut()?;
        let packet = queue.take();
        if queue.is_empty() {
            self.pending = None;
        }
        packet
    }

    /// When `step` next has something to do, beside giving it what waits.
    pub fn due(&self) -> Option<u64> {
        match self.state {
            State::Incomplete { due, .. } | State::Delay { due } | State::Probe { due, .. } => Some(due),
            State::Reachable { .. } | State::Stale | State::Permanent => None,
        }
    }

    /// What is to be done for it now. Two questions are `ask_ms` apart, whatever asks.
    fn step(&mut self, now: u64, ask_ms: u64) -> Option<Step<P>> {
        if !self.is_incomplete() {
            if let Some(packet) = self.take_pending() {
                if self.state == State::Stale {
                    self.state = State::Delay { due: now + DELAY_MS };
                }
                return Some(Step::Give(self.mac, packet));
            }
        }
        if self.due().is_none_or(|due| now < due) {
            return None;
        }
        let next = self.asked_ms.map_or(now, |asked| asked + ask_ms);
        if now < next {
            match &mut self.state {
                State::Incomplete { due, .. } | State::Delay { due } | State::Probe { due, .. } => *due = next,
                _ => {}
            }
            return None;
        }
        let sent = match self.state {
            State::Incomplete { sent, .. } | State::Probe { sent, .. } => sent,
            _ => 0,
        };
        if sent >= ASKS {
            return Some(Step::Gone(waited(self.pending.take())));
        }
        self.asked_ms = Some(now);
        let (sent, due) = (sent + 1, now + ask_ms);
        if self.is_incomplete() {
            self.state = State::Incomplete { sent, due };
            self.since_ms = self.since_ms.min(now);
            return Some(Step::AskAll);
        }
        self.state = State::Probe { sent, due };
        Some(Step::Ask(self.mac))
    }
}

/// What waited in `queue`.
fn waited<P>(queue: Option<Box<Queue<P>>>) -> Waited<P> {
    queue.map_or([const { None }; PENDING], |mut queue| queue.take_all())
}

/// A neighbor on the heap.
struct Placed<A, P> {
    neighbor: Neighbor<A, P>,
    _place: Place,
}

/// Where a neighbor is.
#[derive(Clone, Copy)]
enum At {
    First(usize),
    More(usize),
    Asked(usize),
}

/// A place for one more, with its memory.
enum Free<A, P> {
    First(usize),
    More(usize, Place, Box<MaybeUninit<Placed<A, P>>>),
}

/// A link's neighbors: up to `KNOWN` with a hardware address, `N` of them without the heap.
pub struct Neighbors<A, P, const N: usize> {
    first: [Option<Neighbor<A, P>>; N],
    /// Those that `first` had no place for, by their addresses.
    more: Vec<(A, Box<Placed<A, P>>)>,
    /// Those that are asked for, in no order and at most `ROOM`. One that answered stays here
    /// while there is no place for it.
    asked: Vec<Neighbor<A, P>>,
    /// Packets sent so far, which orders the neighbors' uses: many can fall in
    /// one millisecond.
    sends: u64,
    /// `poll` has nothing to do before.
    soonest: u64,
}

impl<A: Copy + Ord, P: Waits, const N: usize> Neighbors<A, P, N> {
    pub const fn new() -> Self {
        Self { first: [const { None }; N], more: Vec::new(), asked: Vec::new(), sends: 0, soonest: u64::MAX }
    }

    pub fn iter(&self) -> impl Iterator<Item = &Neighbor<A, P>> {
        self.first.iter().flatten().chain(self.more.iter().map(|(_, placed)| &placed.neighbor)).chain(&self.asked)
    }

    fn position(&self, addr: &A) -> Option<At> {
        let first = self.first.iter().position(|slot| slot.as_ref().is_some_and(|neighbor| neighbor.addr == *addr));
        first
            .map(At::First)
            .or_else(|| self.more.binary_search_by(|(other, _)| other.cmp(addr)).ok().map(At::More))
            .or_else(|| self.asked.iter().position(|neighbor| neighbor.addr == *addr).map(At::Asked))
    }

    pub fn get(&self, addr: &A) -> Option<&Neighbor<A, P>> {
        match self.position(addr)? {
            At::First(at) => self.first[at].as_ref(),
            At::More(at) => Some(&self.more[at].1.neighbor),
            At::Asked(at) => Some(&self.asked[at]),
        }
    }

    pub fn find(&mut self, addr: &A) -> Option<&mut Neighbor<A, P>> {
        let at = self.position(addr)?;
        self.at(at)
    }

    fn at(&mut self, at: At) -> Option<&mut Neighbor<A, P>> {
        match at {
            At::First(at) => self.first[at].as_mut(),
            At::More(at) => Some(&mut self.more[at].1.neighbor),
            At::Asked(at) => Some(&mut self.asked[at]),
        }
    }

    /// How many beside `addr` are set to stay.
    pub fn permanent_beside(&self, addr: &A) -> usize {
        self.iter().filter(|neighbor| neighbor.state == State::Permanent && neighbor.addr != *addr).count()
    }

    /// Forget the one at `at`.
    fn take(&mut self, at: At) -> Option<Neighbor<A, P>> {
        match at {
            At::First(at) => self.first[at].take(),
            At::More(at) => {
                let (_, placed) = self.more.remove(at);
                if self.more.is_empty() {
                    self.more = Vec::new();
                }
                Some(placed.neighbor)
            }
            At::Asked(at) => {
                let neighbor = self.asked.swap_remove(at);
                if self.asked.is_empty() {
                    self.asked = Vec::new();
                }
                Some(neighbor)
            }
        }
    }

    /// A free place for `addr`, which has none. None when there is none, or no memory for it.
    fn free(&mut self, addr: &A) -> Option<Free<A, P>> {
        if let Some(at) = self.first.iter().position(Option::is_none) {
            return Some(Free::First(at));
        }
        if self.more.len() >= KNOWN - N {
            return None;
        }
        self.more.try_reserve(1).ok()?;
        let at = self.more.binary_search_by(|(other, _)| other.cmp(addr)).err()?;
        Some(Free::More(at, Place::take()?, Box::try_new_uninit().ok()?))
    }

    /// Which neighbor gives its place to another when there is no free one: neither one that
    /// was set to stay nor one that `keeps` names. One whose packets are about to go stays
    /// while there is another. Of the others, one that no socket sent to goes first, so a flood
    /// of those does not displace one that a socket uses, and then the least recently used.
    /// Unless the place is for a neighbor that is `wanted` here, one of a socket gives it only
    /// when it was not confirmed for a while, and so is not in use.
    #[cold]
    fn spare(&self, wanted: bool, now: u64, keeps: impl Fn(&A) -> bool) -> Option<At> {
        let first = self.first.iter().enumerate().filter_map(|(at, slot)| Some((At::First(at), slot.as_ref()?)));
        let more = self.more.iter().enumerate().map(|(at, (_, placed))| (At::More(at), &placed.neighbor));
        first
            .chain(more)
            .filter(|(_, other)| other.state != State::Permanent)
            .filter(|(_, other)| wanted || !other.by_socket || other.state_at(now) == State::Stale)
            .filter(|(_, other)| !keeps(&other.addr))
            .min_by_key(|(_, other)| (other.pending.is_some(), other.by_socket, other.used))
            .map(|(at, _)| at)
    }

    /// The entry for `addr`, whose hardware address is `mac` if it had none: `Stale` then,
    /// and with no use yet if it is new. What waits for it can go. None without any hardware
    /// address for it, or when there is no place for it, which one that is set by hand
    /// (`by_hand`), was asked for by a socket, or is named by `keeps`, as the gateways are,
    /// takes from another one. One that was asked for does without a place, unless it is set
    /// by hand: those that are asked for come and go.
    pub fn entry(
        &mut self,
        addr: &A,
        mac: Option<[u8; 6]>,
        by_hand: bool,
        now: u64,
        keeps: impl Fn(&A) -> bool,
    ) -> Option<&mut Neighbor<A, P>> {
        let at = self.position(addr);
        if let Some(at @ (At::First(_) | At::More(_))) = at {
            return self.at(at);
        }
        let asked = at.and_then(|at| self.at(at));
        let wanted = by_hand || keeps(addr) || asked.as_ref().is_some_and(|asked| asked.by_socket);
        // One that answered has its address, and keeps it.
        let mac = if asked.is_some_and(|asked| !asked.is_incomplete()) { None } else { Some(mac?) };
        let free = self.free(addr).or_else(|| {
            let spare = self.spare(wanted, now, keeps)?;
            self.take(spare);
            self.free(addr)
        });
        let Some(free) = free else {
            // One that was asked for, and answered, stays among those.
            let at = at.filter(|_| !by_hand)?;
            if let Some(mac) = mac {
                self.at(at)?.move_to(mac);
                self.soonest = 0;
            }
            return self.at(at);
        };
        let mut neighbor = at.and_then(|at| self.take(at)).unwrap_or(Neighbor::new(*addr));
        if neighbor.pending.is_some() {
            self.soonest = 0;
        }
        if let Some(mac) = mac {
            neighbor.move_to(mac);
        }
        match free {
            Free::First(at) => Some(self.first[at].insert(neighbor)),
            Free::More(at, place, room) => {
                self.more.insert(at, (*addr, Box::write(room, Placed { neighbor, _place: place })));
                Some(&mut self.more[at].1.neighbor)
            }
        }
    }

    /// `mac` is the hardware address of `addr`, as a message of its own said. Returns
    /// whether that is news. A stranger without a place is not remembered (`entry`).
    pub fn learn(&mut self, addr: &A, mac: [u8; 6], now: u64, keeps: impl Fn(&A) -> bool) -> bool {
        let new = self.get(addr).is_none_or(Neighbor::is_incomplete);
        let Some(neighbor) = self.entry(addr, Some(mac), false, now, keeps) else { return false };
        if neighbor.state == State::Permanent {
            return false;
        }
        let moved = neighbor.mac != mac;
        if moved {
            neighbor.move_to(mac);
        }
        new || moved
    }

    /// Make room to ask for one more, and give what waited for the one that had it, which is
    /// none that `keeps` names.
    fn make_room(&mut self, by_socket: bool, now: u64, keeps: impl Fn(&A) -> bool) -> Result<Waited<P>, Lack> {
        let others = self.asked.iter().filter(|neighbor| !neighbor.by_socket).count();
        // Each of the others' has its place, and a new one of theirs takes only one of these.
        let theirs = !by_socket && others >= ROOM_FOR_OTHERS;
        if !theirs && self.asked.len() < ROOM {
            self.asked.try_reserve(1).map_err(|_| Lack::Heap)?;
            return Ok([const { None }; PENDING]);
        }
        let (at, _) = self
            .asked
            .iter()
            .enumerate()
            .filter(|(_, neighbor)| now >= neighbor.since_ms.saturating_add(ANSWER_MS))
            .filter(|(_, neighbor)| !(theirs && neighbor.by_socket) && !keeps(&neighbor.addr))
            .min_by_key(|(_, neighbor)| neighbor.since_ms)
            .ok_or(Lack::Room)?;
        Ok(waited(self.asked.swap_remove(at).pending))
    }

    /// Send `packet` to `addr`, for a socket (`by_socket`) or as this host's answer, or
    /// another's. It may set a deadline (`next_due`) even when it goes now. One that `keeps`
    /// names is not given up to ask for `addr`.
    pub fn send(
        &mut self,
        addr: &A,
        packet: P,
        by_socket: bool,
        now: u64,
        keeps: impl Fn(&A) -> bool,
    ) -> Sent<P> {
        self.sends += 1;
        let sends = self.sends;
        let at = self.position(addr);
        if let Some(neighbor) = at.and_then(|at| self.at(at)) {
            neighbor.by_socket |= by_socket;
            if let Some(mac) = neighbor.used_at(now, sends) {
                let due = neighbor.due();
                self.note(due);
                return Sent::Now(mac, packet);
            }
        }
        let Some(share) = Share::take(packet.bytes(), by_socket) else { return Sent::Refused(packet, Lack::Room) };
        if let Some(neighbor) = at.and_then(|at| self.at(at)) {
            if neighbor.pending.is_none() {
                neighbor.pending = Box::try_new(Queue::new()).ok();
            }
            let Some(queue) = &mut neighbor.pending else { return Sent::Refused(packet, Lack::Heap) };
            return Sent::Held(queue.hold(packet, share), [const { None }; PENDING]);
        }
        let Ok(mut queue) = Box::try_new(Queue::new()) else { return Sent::Refused(packet, Lack::Heap) };
        let gone = match self.make_room(by_socket, now, keeps) {
            Ok(gone) => gone,
            Err(lack) => return Sent::Refused(packet, lack),
        };
        queue.hold(packet, share);
        let mut neighbor = Neighbor::new(*addr);
        (neighbor.state, neighbor.by_socket, neighbor.used) = (State::Incomplete { sent: 0, due: now }, by_socket, sends);
        neighbor.pending = Some(queue);
        self.asked.push(neighbor);
        self.note(Some(now));
        Sent::Held(None, gone)
    }

    /// The hardware address for a packet to `addr` now, of a socket or not (`by_socket`), and
    /// when `poll` has something to do for that neighbor. None when it is not known.
    pub fn lookup(&mut self, addr: &A, by_socket: bool, now: u64) -> Option<([u8; 6], Option<u64>)> {
        self.sends += 1;
        let sends = self.sends;
        let neighbor = self.find(addr)?;
        if by_socket && !neighbor.by_socket {
            neighbor.by_socket = true;
        }
        let (mac, due) = (neighbor.used_at(now, sends)?, neighbor.due());
        self.note(due);
        Some((mac, due))
    }

    /// `poll` has something to do at `due`.
    fn note(&mut self, due: Option<u64>) {
        self.soonest = self.soonest.min(due.unwrap_or(u64::MAX));
    }

    /// Packets to `addr` seem to get lost: ask it whether it is still there, unless it has
    /// just said so.
    pub fn doubt(&mut self, addr: &A, now: u64) {
        let Some(neighbor) = self.find(addr) else { return };
        let believed = neighbor.answered_ms.is_some_and(|answered| now < answered + BELIEVED_MS);
        if !believed && matches!(neighbor.state, State::Reachable { .. } | State::Stale | State::Delay { .. }) {
            neighbor.state = State::Probe { sent: 0, due: now };
            self.note(Some(now));
        }
    }

    /// Whether everybody is to be asked for `addr` for the first time, which need not wait
    /// for `poll`.
    pub fn first_question(&mut self, addr: &A, now: u64) -> bool {
        let new = self.find(addr).filter(|neighbor| matches!(neighbor.state, State::Incomplete { sent: 0, .. }));
        new.is_some_and(|neighbor| neighbor.step(now, ASK_MS).is_some())
    }

    /// The next packet that waits for `addr`.
    pub fn take_pending(&mut self, addr: &A) -> Option<P> {
        self.find(addr)?.take_pending()
    }

    /// The next thing due at `now`, with two questions `ask_ms` apart. Call it until it has
    /// no more.
    pub fn poll(&mut self, now: u64, ask_ms: u64) -> Option<(A, Step<P>)> {
        if now < self.soonest {
            return None;
        }
        let first = self.first.iter_mut().enumerate().filter_map(|(at, slot)| Some((At::First(at), slot.as_mut()?)));
        let more = self.more.iter_mut().enumerate().map(|(at, (_, placed))| (At::More(at), &mut placed.neighbor));
        let asked = self.asked.iter_mut().enumerate().map(|(at, neighbor)| (At::Asked(at), neighbor));
        let mut soonest = u64::MAX;
        let found = first.chain(more).chain(asked).find_map(|(at, neighbor)| {
            let step = neighbor.step(now, ask_ms);
            soonest = soonest.min(neighbor.due().unwrap_or(u64::MAX));
            Some((at, neighbor.addr, step?))
        });
        let Some((at, addr, step)) = found else {
            self.soonest = soonest;
            return None;
        };
        if let Step::Gone(_) = step {
            // The entry goes with its packets, so a later one starts over.
            self.take(at);
        }
        Some((addr, step))
    }

    /// When `poll` next has something to do, or a time before that. Once `poll` had nothing it
    /// is that time itself.
    pub fn next_due(&self) -> Option<u64> {
        (self.soonest != u64::MAX).then_some(self.soonest)
    }

    /// Forget `addr`. Returns whether it was known.
    pub fn remove(&mut self, addr: &A) -> bool {
        self.position(addr).and_then(|at| self.take(at)).is_some()
    }

    /// Forget all but those that were set to stay, and what waits.
    pub fn forget_learned(&mut self) {
        let stays = |neighbor: &mut Neighbor<A, P>| {
            neighbor.pending = None;
            neighbor.state == State::Permanent
        };
        self.asked = Vec::new();
        for slot in &mut self.first {
            if !slot.as_mut().is_some_and(stays) {
                *slot = None;
            }
        }
        self.more.retain_mut(|(_, placed)| stays(&mut placed.neighbor));
        if self.more.is_empty() {
            self.more = Vec::new();
        }
        self.soonest = u64::MAX;
    }
}
