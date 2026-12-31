//! The neighbors of one link and their hardware addresses, for ARP (`arp.rs`) and for
//! neighbor discovery (`ndisc.rs`) alike: the states of RFC 4861 section 7.3, and the
//! packets that wait for an address (section 7.2.2).
//!
//! Pure state, with the time passed in as monotonic milliseconds: the caller holds the
//! lock, and sends what this asks for once it has let go of it. Only a timer asks. However
//! many packets, connections, and timeouts want one address, a question about it goes out
//! once in a while (RFC 1122 section 2.3.2.1 has once a second as the most).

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
    pending: [Option<P>; PENDING],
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
    Gone([Option<P>; PENDING]),
}

/// What became of a packet given to `send`.
pub enum Sent<P> {
    /// It goes to this hardware address now.
    Now([u8; 6], P),
    /// It waits for the answer, in place of the older one here if there were enough.
    Held(Option<P>),
    /// Too many others are asked for already.
    Refused(P),
}

impl<A, P> Neighbor<A, P> {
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

    /// The next waiting packet, oldest first.
    fn take_pending(&mut self) -> Option<P> {
        let packet = self.pending[0].take();
        self.pending.rotate_left(1);
        packet
    }

    /// Have `packet` wait. Gives back the oldest where that made room for it.
    fn hold(&mut self, packet: P) -> Option<P> {
        if let Some(free) = self.pending.iter_mut().find(|slot| slot.is_none()) {
            *free = Some(packet);
            return None;
        }
        let oldest = self.take_pending();
        self.pending[PENDING - 1] = Some(packet);
        oldest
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
            return Some(Step::Gone(core::mem::take(&mut self.pending)));
        }
        self.asked_ms = Some(now);
        let (sent, due) = (sent + 1, now + ask_ms);
        if self.is_incomplete() {
            self.state = State::Incomplete { sent, due };
            return Some(Step::AskAll);
        }
        self.state = State::Probe { sent, due };
        Some(Step::Ask(self.mac))
    }
}

/// A link's neighbors, at most `N`. One more takes the place of the one least recently
/// sent to.
pub struct Neighbors<A, P, const N: usize> {
    slots: [Option<Neighbor<A, P>>; N],
    /// Packets sent so far, which orders the neighbors' uses: many can fall in
    /// one millisecond.
    sends: u64,
}

impl<A: Copy + PartialEq, P, const N: usize> Neighbors<A, P, N> {
    pub const fn new() -> Self {
        Self { slots: [const { None }; N], sends: 0 }
    }

    pub fn iter(&self) -> impl Iterator<Item = &Neighbor<A, P>> {
        self.slots.iter().flatten()
    }

    pub fn get(&self, addr: &A) -> Option<&Neighbor<A, P>> {
        self.iter().find(|neighbor| neighbor.addr == *addr)
    }

    pub fn find(&mut self, addr: &A) -> Option<&mut Neighbor<A, P>> {
        self.slots.iter_mut().flatten().find(|neighbor| neighbor.addr == *addr)
    }

    /// How many beside `addr` are set to stay.
    pub fn permanent_beside(&self, addr: &A) -> usize {
        self.iter().filter(|neighbor| neighbor.state == State::Permanent && neighbor.addr != *addr).count()
    }

    /// The entry for `addr`, made `Stale` with no use yet if it is new.
    pub fn entry(&mut self, addr: &A, mac: [u8; 6]) -> &mut Neighbor<A, P> {
        let is_it = |slot: &Option<Neighbor<A, P>>| slot.as_ref().is_some_and(|neighbor| neighbor.addr == *addr);
        let at = self.slots.iter().position(is_it).or_else(|| self.slots.iter().position(Option::is_none));
        // One that is asked for stays while there is another, or the next packet to it would
        // ask again at once. Of the others, one that no socket sent to goes first, so a
        // flood of those does not displace one that a socket uses, and then the least
        // recently used.
        let at = at.or_else(|| {
            (0..N).min_by_key(|&at| {
                self.slots[at].as_ref().map(|neighbor| {
                    let stays = neighbor.state == State::Permanent;
                    (stays, neighbor.is_incomplete(), neighbor.by_socket, neighbor.used)
                })
            })
        });
        let slot = &mut self.slots[at.unwrap_or(0)];
        if !is_it(slot) {
            *slot = None;
        }
        slot.get_or_insert_with(|| Neighbor {
            addr: *addr,
            mac,
            state: State::Stale,
            by_socket: false,
            used: 0,
            asked_ms: None,
            answered_ms: None,
            pending: [const { None }; PENDING],
        })
    }

    /// `mac` is the hardware address of `addr`, as a message of its own said. Returns
    /// whether that is news.
    pub fn learn(&mut self, addr: &A, mac: [u8; 6]) -> bool {
        let new = self.get(addr).is_none();
        let neighbor = self.entry(addr, mac);
        if neighbor.state == State::Permanent {
            return false;
        }
        let moved = neighbor.mac != mac || neighbor.is_incomplete();
        if moved {
            neighbor.move_to(mac);
        }
        new || moved
    }

    /// Whether one more may be asked for. Half of the places are for those that answered,
    /// and another quarter is for what sockets send, whatever strangers have this host
    /// answer or forward.
    fn may_ask(&self, by_socket: bool) -> bool {
        let asked = self.iter().filter(|neighbor| neighbor.is_incomplete());
        let (sockets, others) = asked.fold((0, 0), |(sockets, others), neighbor| {
            if neighbor.by_socket { (sockets + 1, others) } else { (sockets, others + 1) }
        });
        sockets + others < N / 2 && (by_socket || others < N / 4)
    }

    /// Send `packet` to `addr`, for a socket (`by_socket`) or as this host's answer, or
    /// another's. It may set a deadline (`next_due`) even when it goes now.
    pub fn send(&mut self, addr: &A, packet: P, by_socket: bool, now: u64) -> Sent<P> {
        self.sends += 1;
        let sends = self.sends;
        if self.get(addr).is_none() {
            if !self.may_ask(by_socket) {
                return Sent::Refused(packet);
            }
            self.entry(addr, [0; 6]).state = State::Incomplete { sent: 0, due: now };
        }
        let neighbor = self.entry(addr, [0; 6]);
        neighbor.by_socket |= by_socket;
        match neighbor.used_at(now, sends) {
            Some(mac) => Sent::Now(mac, packet),
            None => Sent::Held(neighbor.hold(packet)),
        }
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
        self.find(addr)?.take_pending()
    }

    /// The next thing due at `now`, with two questions `ask_ms` apart. Call it until it has
    /// no more.
    pub fn poll(&mut self, now: u64, ask_ms: u64) -> Option<(A, Step<P>)> {
        self.slots.iter_mut().find_map(|slot| {
            let neighbor = slot.as_mut()?;
            let (addr, step) = (neighbor.addr, neighbor.step(now, ask_ms)?);
            if let Step::Gone(_) = step {
                // The entry goes with its packets, so a later one starts over.
                *slot = None;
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
        let slot = self.slots.iter_mut().find(|slot| slot.as_ref().is_some_and(|neighbor| neighbor.addr == *addr));
        slot.is_some_and(|slot| slot.take().is_some())
    }

    /// Forget all but those that were set to stay, and what waits.
    pub fn forget_learned(&mut self) {
        for slot in &mut self.slots {
            match slot {
                Some(neighbor) if neighbor.state == State::Permanent => neighbor.pending = [const { None }; PENDING],
                _ => *slot = None,
            }
        }
    }
}
