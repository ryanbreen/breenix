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

use alloc::vec::Vec;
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
    pending: Queue<P>,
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
            pending: Queue::new(),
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

    /// When `step` next has something to do.
    pub fn due(&self) -> Option<u64> {
        match self.state {
            State::Incomplete { due, .. } | State::Delay { due } | State::Probe { due, .. } => Some(due),
            State::Reachable { .. } | State::Stale | State::Permanent => None,
        }
    }

    /// What is to be done for it now. Two questions are `ask_ms` apart, whatever asks.
    fn step(&mut self, now: u64, ask_ms: u64) -> Option<Step<P>> {
        if !self.is_incomplete() {
            if let Some(packet) = self.pending.take() {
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
            return Some(Step::Gone(self.pending.take_all()));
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

/// A link's neighbors, at most `N` with a hardware address. One more takes the place of the
/// one least recently sent to.
pub struct Neighbors<A, P, const N: usize> {
    known: [Option<Neighbor<A, P>>; N],
    /// Those that are `Incomplete`, in no order and at most `ROOM`.
    asked: Vec<Neighbor<A, P>>,
    /// Packets sent so far, which orders the neighbors' uses: many can fall in
    /// one millisecond.
    sends: u64,
}

impl<A: Copy + PartialEq, P: Waits, const N: usize> Neighbors<A, P, N> {
    /// The most that `iter` gives.
    pub const MOST: usize = N + ROOM;

    pub const fn new() -> Self {
        Self { known: [const { None }; N], asked: Vec::new(), sends: 0 }
    }

    pub fn iter(&self) -> impl Iterator<Item = &Neighbor<A, P>> {
        self.known.iter().flatten().chain(&self.asked)
    }

    pub fn get(&self, addr: &A) -> Option<&Neighbor<A, P>> {
        self.iter().find(|neighbor| neighbor.addr == *addr)
    }

    pub fn find(&mut self, addr: &A) -> Option<&mut Neighbor<A, P>> {
        self.known.iter_mut().flatten().chain(&mut self.asked).find(|neighbor| neighbor.addr == *addr)
    }

    /// How many beside `addr` are set to stay.
    pub fn permanent_beside(&self, addr: &A) -> usize {
        self.iter().filter(|neighbor| neighbor.state == State::Permanent && neighbor.addr != *addr).count()
    }

    /// Ask for the one at `at` no more.
    fn take_asked(&mut self, at: usize) -> Neighbor<A, P> {
        let neighbor = self.asked.swap_remove(at);
        if self.asked.is_empty() {
            self.asked = Vec::new();
        }
        neighbor
    }

    /// The entry for `addr`, whose hardware address is `mac` if it had none: `Stale` then,
    /// and with no use yet if it is new. What waits for it can go.
    pub fn entry(&mut self, addr: &A, mac: [u8; 6]) -> &mut Neighbor<A, P> {
        let is_it = |slot: &Option<Neighbor<A, P>>| slot.as_ref().is_some_and(|neighbor| neighbor.addr == *addr);
        let at = self.known.iter().position(is_it).or_else(|| self.known.iter().position(Option::is_none));
        // One whose packets are about to go stays while there is another. Of the others, one
        // that no socket sent to goes first, so a flood of those does not displace one that a
        // socket uses, and then the least recently used.
        let at = at.or_else(|| {
            (0..N).min_by_key(|&at| {
                self.known[at].as_ref().map(|neighbor| {
                    let stays = neighbor.state == State::Permanent;
                    (stays, !neighbor.pending.is_empty(), neighbor.by_socket, neighbor.used)
                })
            })
        });
        let asked = self.asked.iter().position(|neighbor| neighbor.addr == *addr);
        let asked = asked.map(|at| self.take_asked(at));
        let slot = &mut self.known[at.unwrap_or(0)];
        if !is_it(slot) {
            *slot = None;
        }
        slot.get_or_insert_with(|| {
            let mut neighbor = asked.unwrap_or(Neighbor::new(*addr));
            neighbor.move_to(mac);
            neighbor
        })
    }

    /// `mac` is the hardware address of `addr`, as a message of its own said. Returns
    /// whether that is news.
    pub fn learn(&mut self, addr: &A, mac: [u8; 6]) -> bool {
        let new = self.get(addr).is_none_or(Neighbor::is_incomplete);
        let neighbor = self.entry(addr, mac);
        if neighbor.state == State::Permanent {
            return false;
        }
        let moved = neighbor.mac != mac;
        if moved {
            neighbor.move_to(mac);
        }
        new || moved
    }

    /// Make room to ask for one more, and give what waited for the one that had it.
    fn make_room(&mut self, by_socket: bool, now: u64) -> Result<Waited<P>, Lack> {
        let others = self.asked.iter().filter(|neighbor| !neighbor.by_socket).count();
        // Each of the others' has its place, and a new one of theirs takes only one of these.
        let theirs = !by_socket && others >= ROOM_FOR_OTHERS;
        if !theirs && self.asked.len() < ROOM {
            self.asked.try_reserve(1).map_err(|_| Lack::Heap)?;
            return Ok([const { None }; PENDING]);
        }
        let (at, longest) = self
            .asked
            .iter()
            .enumerate()
            .filter(|(_, neighbor)| !(theirs && neighbor.by_socket))
            .min_by_key(|(_, neighbor)| neighbor.since_ms)
            .ok_or(Lack::Room)?;
        if now < longest.since_ms.saturating_add(ANSWER_MS) {
            return Err(Lack::Room);
        }
        Ok(self.asked.swap_remove(at).pending.take_all())
    }

    /// Send `packet` to `addr`, for a socket (`by_socket`) or as this host's answer, or
    /// another's. It may set a deadline (`next_due`) even when it goes now.
    pub fn send(&mut self, addr: &A, packet: P, by_socket: bool, now: u64) -> Sent<P> {
        self.sends += 1;
        let sends = self.sends;
        let known = self.find(addr).map(|neighbor| {
            neighbor.by_socket |= by_socket;
            neighbor.used_at(now, sends)
        });
        if let Some(Some(mac)) = known {
            return Sent::Now(mac, packet);
        }
        let Some(share) = Share::take(packet.bytes(), by_socket) else { return Sent::Refused(packet, Lack::Room) };
        if known.is_some() {
            let older = self.find(addr).and_then(|neighbor| neighbor.pending.hold(packet, share));
            return Sent::Held(older, [const { None }; PENDING]);
        }
        let gone = match self.make_room(by_socket, now) {
            Ok(gone) => gone,
            Err(lack) => return Sent::Refused(packet, lack),
        };
        let mut neighbor = Neighbor::new(*addr);
        (neighbor.state, neighbor.by_socket, neighbor.used) = (State::Incomplete { sent: 0, due: now }, by_socket, sends);
        neighbor.pending.hold(packet, share);
        self.asked.push(neighbor);
        Sent::Held(None, gone)
    }

    /// The hardware address for a packet to `addr` now. None when it is not known.
    pub fn lookup(&mut self, addr: &A, now: u64) -> Option<[u8; 6]> {
        self.sends += 1;
        let sends = self.sends;
        self.find(addr)?.used_at(now, sends)
    }

    /// Packets to `addr` seem to get lost: ask it whether it is still there, unless it has
    /// just said so.
    pub fn doubt(&mut self, addr: &A, now: u64) {
        let Some(neighbor) = self.find(addr) else { return };
        let believed = neighbor.answered_ms.is_some_and(|answered| now < answered + BELIEVED_MS);
        if !believed && matches!(neighbor.state, State::Reachable { .. } | State::Stale | State::Delay { .. }) {
            neighbor.state = State::Probe { sent: 0, due: now };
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
        self.find(addr)?.pending.take()
    }

    /// The next thing due at `now`, with two questions `ask_ms` apart. Call it until it has
    /// no more.
    pub fn poll(&mut self, now: u64, ask_ms: u64) -> Option<(A, Step<P>)> {
        let known = self.known.iter_mut().find_map(|slot| {
            let neighbor = slot.as_mut()?;
            let (addr, step) = (neighbor.addr, neighbor.step(now, ask_ms)?);
            if let Step::Gone(_) = step {
                // The entry goes with its packets, so a later one starts over.
                *slot = None;
            }
            Some((addr, step))
        });
        known.or_else(|| {
            let mut asked = self.asked.iter_mut().enumerate();
            let (at, step) = asked.find_map(|(at, neighbor)| Some((at, neighbor.step(now, ask_ms)?)))?;
            let addr = self.asked[at].addr;
            if let Step::Gone(_) = step {
                self.take_asked(at);
            }
            Some((addr, step))
        })
    }

    /// When `poll` next has something to do.
    pub fn next_due(&self) -> Option<u64> {
        self.iter().filter_map(Neighbor::due).min()
    }

    /// Forget `addr`. Returns whether it was known.
    pub fn remove(&mut self, addr: &A) -> bool {
        if let Some(at) = self.asked.iter().position(|neighbor| neighbor.addr == *addr) {
            self.take_asked(at);
            return true;
        }
        let slot = self.known.iter_mut().find(|slot| slot.as_ref().is_some_and(|neighbor| neighbor.addr == *addr));
        slot.is_some_and(|slot| slot.take().is_some())
    }

    /// Forget all but those that were set to stay, and what waits.
    pub fn forget_learned(&mut self) {
        self.asked = Vec::new();
        for slot in &mut self.known {
            match slot {
                Some(neighbor) if neighbor.state == State::Permanent => neighbor.pending = Queue::new(),
                _ => *slot = None,
            }
        }
    }
}
