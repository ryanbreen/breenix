//! A port's own IPv6 addresses: how one is made from a router's prefix, to last
//! (RFC 7217) or for a while (RFC 8981), leased (RFC 8415), or set by hand, its
//! check for a duplicate (RFC 4862 section 5.4), how long it lives (section 5.5), and which
//! one a packet is sent from (RFC 6724).
//!
//! Pure state, with the time passed in as monotonic milliseconds. `ndisc.rs`
//! holds it and sends the probes.

use super::dhcp6::{self, Leased};
use super::ipv6::{self, Addr, LOOPBACK};
use crate::random::blake2s::Blake2s;
use crate::syscall::errno::{EADDRNOTAVAIL, EEXIST, EINVAL, ENOBUFS, ENOENT, EOPNOTSUPP};

/// Addresses kept: the link-local one, those of a lease, and 8 of each other
/// origin.
pub const ADDRESSES: usize = 1 + dhcp6::ADDRESSES + 3 * EACH;
const EACH: usize = 8;
/// The prefix length of an address made here: Ethernet's interface identifier
/// has the other 64 bits (RFC 2464 section 4).
pub const PREFIX: u8 = 64;
/// A time that does not come.
pub const FOREVER: u64 = u64::MAX;

const HOUR_MS: u64 = 3_600_000;
/// RFC 7217 section 6: how often a duplicate is replaced by another address.
const IDGEN_RETRIES: u8 = 3;
const IDGEN_DELAY_MS: u64 = 1_000;

// RFC 8981 section 3.8: how long a temporary address may be used, and how long
// for new connections, less a part that no other host knows.
const TEMPORARY_VALID_MS: u64 = 48 * HOUR_MS;
const TEMPORARY_PREFERRED_MS: u64 = 24 * HOUR_MS;
const TEMPORARY_SPREAD_MS: u64 = TEMPORARY_PREFERRED_MS / 10 * 4;
/// How long before the end of one the next is made, so that it is checked by
/// then: 2 seconds and one for each try.
const REGENERATE_MS: u64 = 5_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    /// Being checked for a duplicate, and not to be used yet.
    Tentative,
    Valid,
    /// Another node has the address.
    Duplicate,
}

/// The duplicate address probe of a tentative address.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Probe {
    /// To be sent at this time.
    Due(u64),
    /// With the caller, which says when the device has it (`Own::probed`).
    Sending,
    /// Sent: the address is ours if no other node has answered by this time.
    Sent(u64),
}

/// Where an address comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    LinkLocal,
    /// Made under a router's prefix, and the same each time (RFC 7217).
    Stable,
    /// Made under one at random (RFC 8981). It is not used past these times,
    /// however long the prefix is, and is followed by another at `next`.
    Temporary { preferred_most: u64, valid_most: u64, next: u64 },
    /// A server's (RFC 8415). Who else is on the link is the routers' to say,
    /// so its prefix is the address itself.
    Leased,
    /// Set by hand.
    Manual,
}

/// One address.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Own {
    pub addr: Addr,
    pub origin: Origin,
    /// How many of its first bits its neighbors share.
    pub prefix: u8,
    /// The other end of its link, whose neighbors `prefix` tells of then.
    pub peer: Option<Addr>,
    /// Whether it makes the addresses under its prefix neighbors. Under a
    /// router's prefix they are only if the router says so.
    pub connects: bool,
    pub status: Status,
    /// Whether it is checked for a duplicate on each link it comes to.
    pub checked: bool,
    pub probe: Probe,
    /// Tells its probes from another node's (RFC 7527).
    pub nonce: [u8; 6],
    /// Past the first it is deprecated, and past the second it is gone
    /// (RFC 4862 section 5.5.4).
    pub preferred_until: u64,
    pub valid_until: u64,
    /// How many addresses of this prefix were duplicates before it.
    conflicts: u8,
}

impl Own {
    /// `addr`, to be probed at `due`.
    fn new(addr: Addr, origin: Origin, due: u64, nonce: [u8; 6]) -> Self {
        Self {
            addr,
            origin,
            prefix: PREFIX,
            peer: None,
            connects: false,
            status: Status::Tentative,
            checked: true,
            probe: Probe::Due(due),
            nonce,
            preferred_until: FOREVER,
            valid_until: FOREVER,
            conflicts: 0,
        }
    }

    /// Have it checked for a duplicate from `due` on, if it is at all.
    fn check(&mut self, due: u64) {
        if self.checked {
            (self.status, self.probe) = (Status::Tentative, Probe::Due(due));
        }
    }

    /// The addresses it makes neighbors of, if it does.
    fn connected(&self) -> Option<(Addr, u8)> {
        let connects = self.connects && (self.prefix < 128 || self.peer.is_some());
        connects.then(|| (masked(&self.peer.unwrap_or(self.addr), self.prefix), self.prefix))
    }

    /// When it is first probed, or 0 once it was.
    pub fn starts(&self) -> u64 {
        if let Probe::Due(at) = self.probe { at } else { 0 }
    }

    pub fn deprecated(&self, now: u64) -> bool {
        now >= self.preferred_until
    }

    /// The device took the probe, if `sent`: silence after one it did not take
    /// does not mean that the address is free, so that is sent again. `next`
    /// is a retransmission time from now.
    pub fn probed(&mut self, sent: bool, next: u64) {
        if self.probe == Probe::Sending {
            self.probe = if sent { Probe::Sent(next) } else { Probe::Due(next) };
        }
    }

    /// When something is due for it.
    fn due(&self) -> u64 {
        let probe = match self.probe {
            Probe::Due(at) | Probe::Sent(at) if self.status == Status::Tentative => at,
            _ => FOREVER,
        };
        let next = if let Origin::Temporary { next, .. } = self.origin { next } else { FOREVER };
        probe.min(self.valid_until).min(next)
    }

    /// Whether it is of the same prefix as `prefix`, and made under it with
    /// the given origin.
    fn made_under(&self, prefix: &Addr, temporary: bool) -> bool {
        let origin = match self.origin {
            Origin::Stable => !temporary,
            Origin::Temporary { .. } => temporary,
            Origin::LinkLocal | Origin::Leased | Origin::Manual => false,
        };
        origin && self.addr[..8] == prefix[..8]
    }
}

/// An address to set by hand.
#[derive(Clone, Copy, Debug)]
pub struct Manual {
    pub addr: Addr,
    pub prefix: u8,
    /// The other end of its link, if it names one.
    pub peer: Option<Addr>,
    pub connects: bool,
    /// Whether it is checked for a duplicate before it is used.
    pub checked: bool,
    pub lifetimes: Lifetimes,
}

/// What to do about an address or a route that is there, or is not, as
/// netlink(7)'s NLM_F_EXCL, NLM_F_REPLACE, and NLM_F_CREATE say.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mode {
    pub create: bool,
    pub exclusive: bool,
    pub replace: bool,
}

/// What the interface identifiers here come from: a key that stays the same
/// from boot to boot, and the interface's hardware address (RFC 7217 section
/// 5's secret_key and Net_Iface).
#[derive(Clone, Copy)]
pub struct Maker {
    pub key: [u8; 16],
    pub mac: [u8; 6],
    /// What temporary addresses come from (RFC 8981 section 3.3.2's
    /// secret_key): another key, and a new one each time the interface starts.
    pub temporary_key: [u8; 16],
}

impl Maker {
    /// The address under `prefix` that `key` and `salt` make.
    fn make(&self, key: &[u8; 16], prefix: &Addr, salt: &[u8]) -> Addr {
        let mut addr = *prefix;
        // A reserved identifier (RFC 5453) is no address: take the next.
        for turn in 0..=u8::MAX {
            let mut hash = Blake2s::new(8, key);
            hash.update(&prefix[..8]);
            hash.update(&self.mac);
            hash.update(salt);
            hash.update(&[turn]);
            hash.finalize(&mut addr[8..]);
            if !reserved(&addr) {
                break;
            }
        }
        addr
    }

    /// The address under `prefix` after `conflicts` of them were duplicates.
    /// It is the same each time this host sees the prefix, and says nothing of
    /// the host under another one.
    fn address(&self, prefix: &Addr, conflicts: u8) -> Addr {
        self.make(&self.key, prefix, &[conflicts])
    }

    /// The temporary address under `prefix` made at `now`.
    fn temporary(&self, prefix: &Addr, conflicts: u8, now: u64) -> Addr {
        let mut salt = [conflicts; 9];
        salt[1..].copy_from_slice(&now.to_be_bytes());
        self.make(&self.temporary_key, prefix, &salt)
    }

    /// Bytes nobody else can tell, for the address made as `addr`.
    fn secret(&self, addr: &Addr) -> [u8; 14] {
        let mut hash = Blake2s::new(14, &self.temporary_key);
        hash.update(addr);
        let mut out = [0; 14];
        hash.finalize(&mut out);
        out
    }
}

/// Whether the interface identifier of `addr` is an anycast one (RFC 4291
/// section 2.6.1, RFC 2526).
fn reserved(addr: &Addr) -> bool {
    let id = &addr[8..];
    id == [0; 8] || id[..7] == [0xfd, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff] && id[7] >= 0x80
}

/// The lifetimes a router gives a prefix, in milliseconds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Lifetimes {
    pub preferred: u64,
    pub valid: u64,
}

/// When an address that had until `ends` ends, now that a router gives its
/// prefix until `until`. A forged advertisement does not take one away within
/// two hours (RFC 4862 section 5.5.3(e)).
fn renewed(ends: u64, until: u64, now: u64) -> u64 {
    let soon = now + 2 * HOUR_MS;
    if until > soon || until > ends { until } else { ends.min(soon) }
}

/// The interface's addresses, the link-local one first.
pub struct Addresses([Option<Own>; ADDRESSES]);

impl Addresses {
    pub const fn new() -> Self {
        Self([None; ADDRESSES])
    }

    pub fn clear(&mut self) {
        self.0 = [None; ADDRESSES];
    }

    /// Start with `addr`, a link-local one, and the addresses set by hand,
    /// each of which is probed on the link that is there now.
    pub fn start(&mut self, addr: Addr, due: u64, nonce: [u8; 6]) {
        self.forget_made();
        for (at, own) in self.iter_mut().enumerate() {
            // Another for each, whatever its address is: `probe_done` knows
            // them by it. A duplicate changes the first byte.
            own.nonce = nonce;
            own.nonce[5] ^= at as u8 + 1;
            own.check(due);
        }
        self.0[0] = Some(Own::new(addr, Origin::LinkLocal, due, nonce));
    }

    /// The link is gone, and with it all but the addresses set by hand, which
    /// wait for the next.
    pub fn stop(&mut self) {
        self.0[0] = None;
        self.forget_made();
        self.iter_mut().for_each(|own| own.check(FOREVER));
    }

    /// Forget the addresses made from prefixes. Leased ones follow their lease.
    pub fn forget_made(&mut self) {
        let made = |own: Own| matches!(own.origin, Origin::Stable | Origin::Temporary { .. });
        self.0.iter_mut().filter(|slot| slot.is_some_and(made)).for_each(|slot| *slot = None);
    }

    /// Where another address of the same origin as those that `like` names
    /// goes, if there is room.
    fn free(&mut self, like: impl Fn(&Own) -> bool) -> Option<&mut Option<Own>> {
        if self.iter().filter(|own| like(own)).count() >= EACH {
            return None;
        }
        self.0[1..].iter_mut().find(|slot| slot.is_none())
    }

    pub fn iter(&self) -> impl Iterator<Item = &Own> + Clone {
        self.0.iter().flatten()
    }

    pub fn iter_mut(&mut self) -> impl Iterator<Item = &mut Own> {
        self.0.iter_mut().flatten()
    }

    pub fn link_local(&self) -> Option<&Own> {
        self.0[0].as_ref()
    }

    pub fn find(&self, addr: &Addr) -> Option<&Own> {
        self.iter().find(|own| own.addr == *addr)
    }

    pub fn find_mut(&mut self, addr: &Addr) -> Option<&mut Own> {
        self.iter_mut().find(|own| own.addr == *addr)
    }

    /// Whether a packet may be sent from `addr`.
    pub fn usable(&self, addr: &Addr) -> bool {
        self.find(addr).is_some_and(|own| own.status == Status::Valid)
    }

    /// A router said that addresses may be made under `prefix` (RFC 4862
    /// section 5.5.3): make one, to be probed at `due`, or renew the one there
    /// is.
    pub fn renew(&mut self, prefix: &Addr, given: Lifetimes, maker: &Maker, now: u64, due: u64, nonce: [u8; 6]) {
        let preferred_until = now.saturating_add(given.preferred);
        let valid_until = now.saturating_add(given.valid);
        // A temporary address follows its prefix as a lasting one does, and
        // lives no longer than it may (RFC 8981 section 3.4).
        for own in self.iter_mut().filter(|own| own.made_under(prefix, true)) {
            if let Origin::Temporary { preferred_most, valid_most, .. } = own.origin {
                own.preferred_until = preferred_until.min(preferred_most);
                own.valid_until = renewed(own.valid_until, valid_until, now).min(valid_most);
            }
        }
        if let Some(own) = self.iter_mut().find(|own| own.made_under(prefix, false)) {
            own.preferred_until = preferred_until;
            own.valid_until = renewed(own.valid_until, valid_until, now);
            return;
        }
        if given.valid == 0 {
            return;
        }
        let own = Own::new(maker.address(prefix, 0), Origin::Stable, due, nonce);
        if self.find(&own.addr).is_none() {
            if let Some(free) = self.free(|own| own.origin == Origin::Stable) {
                *free = Some(Own { preferred_until, valid_until, ..own });
            }
        }
    }

    /// Make a temporary address under each prefix that has none, or none for
    /// much longer (RFC 8981 sections 3.4 and 3.5).
    pub fn make_temporary(&mut self, maker: &Maker, now: u64) {
        for at in 1..ADDRESSES {
            let Some(stable) = self.0[at].filter(|own| own.origin == Origin::Stable) else { continue };
            let lasts = |own: &Own| own.preferred_until > now.saturating_add(REGENERATE_MS);
            let current = |own: &Own| own.made_under(&stable.addr, true) && lasts(own);
            // The last of a prefix is as good as it gets when the prefix ends.
            if stable.status != Status::Valid || !lasts(&stable) || self.iter().any(current) {
                continue;
            }
            let addr = maker.temporary(&stable.addr, 0, now);
            let [a, b, nonce @ .., c, d, e, f, g, h] = maker.secret(&addr);
            let spread = u64::from_be_bytes([a, b, c, d, e, f, g, h]) % TEMPORARY_SPREAD_MS;
            let preferred_most = now + TEMPORARY_PREFERRED_MS - spread;
            let valid_most = now + TEMPORARY_VALID_MS;
            let preferred_until = preferred_most.min(stable.preferred_until);
            let next = preferred_most - REGENERATE_MS;
            let origin = Origin::Temporary { preferred_most, valid_most, next };
            let valid_until = valid_most.min(stable.valid_until);
            let own = Own { preferred_until, valid_until, ..Own::new(addr, origin, now, nonce) };
            if let Some(free) = self.free(|own| matches!(own.origin, Origin::Temporary { .. })) {
                *free = Some(own);
            }
        }
    }

    /// Have the addresses in `leased`, and no other leased one. A new one is
    /// probed at `due`.
    pub fn lease(&mut self, leased: &[Option<Leased>], due: u64, nonce: [u8; 6]) {
        let gone = |own: Own| own.origin == Origin::Leased && !leased.iter().flatten().any(|new| new.addr == own.addr);
        self.0.iter_mut().filter(|slot| slot.is_some_and(gone)).for_each(|slot| *slot = None);
        for (at, new) in leased.iter().flatten().enumerate() {
            let lifetimes = |own: Own| Own { preferred_until: new.preferred_until, valid_until: new.valid_until, ..own };
            if let Some(own) = self.find_mut(&new.addr) {
                // One set by hand stays as it was set.
                if own.origin == Origin::Leased {
                    *own = lifetimes(*own);
                }
            } else if let Some(free) = self.free(|own| own.origin == Origin::Leased) {
                let mut nonce = nonce;
                nonce[5] ^= at as u8;
                let own = Own { prefix: 128, ..Own::new(new.addr, Origin::Leased, due, nonce) };
                *free = Some(lifetimes(own));
            }
        }
    }

    /// Set an address by hand, to be probed at `due`.
    pub fn set(&mut self, new: &Manual, mode: Mode, now: u64, due: u64, nonce: [u8; 6]) -> Result<(), i32> {
        let host = !ipv6::is_multicast(&new.addr)
            && !ipv6::is_v4_mapped(&new.addr)
            && new.addr != LOOPBACK
            && new.addr != ipv6::UNSPECIFIED;
        let Lifetimes { preferred, valid } = new.lifetimes;
        if !host || new.prefix > 128 {
            return Err(EADDRNOTAVAIL);
        }
        if valid == 0 || preferred > valid {
            return Err(EINVAL);
        }
        let set = |own: Own| Own {
            origin: Origin::Manual,
            peer: new.peer,
            connects: new.connects,
            status: if new.checked { own.status } else { Status::Valid },
            checked: new.checked,
            preferred_until: now.saturating_add(preferred),
            valid_until: now.saturating_add(valid),
            ..own
        };
        if let Some(own) = self.find_mut(&new.addr) {
            if mode.exclusive || !mode.replace {
                return Err(EEXIST);
            }
            if own.origin == Origin::LinkLocal {
                return Err(EOPNOTSUPP);
            }
            // As Linux does, keep the length of its prefix.
            *own = set(*own);
            return Ok(());
        }
        if !mode.create {
            return Err(ENOENT);
        }
        let own = set(Own { prefix: new.prefix, ..Own::new(new.addr, Origin::Manual, due, nonce) });
        *self.free(|own| own.origin == Origin::Manual).ok_or(ENOBUFS)? = Some(own);
        Ok(())
    }

    /// Take an address away, and with one made under a prefix the temporary
    /// ones there. The link-local one stays: neighbor discovery speaks from
    /// it.
    pub fn remove(&mut self, addr: &Addr, prefix: u8) -> Result<(), i32> {
        let own = *self.find(addr).filter(|own| own.prefix == prefix).ok_or(EADDRNOTAVAIL)?;
        if own.origin == Origin::LinkLocal {
            return Err(EOPNOTSUPP);
        }
        let with = |other: Own| own.origin == Origin::Stable && other.made_under(&own.addr, true);
        self.0.iter_mut().filter(|slot| slot.is_some_and(|other| other.addr == *addr || with(other))).for_each(|slot| *slot = None);
        Ok(())
    }

    /// The length of the longest prefix of an address set by hand that `dst`
    /// is under, which makes it a neighbor.
    pub fn connected(&self, dst: &Addr) -> Option<u8> {
        self.connecting().filter(|(prefix, len)| under(dst, prefix, *len)).map(|(_, len)| len).max()
    }

    /// The prefixes that addresses set by hand make neighbors of, each once.
    pub fn connecting(&self) -> impl Iterator<Item = (Addr, u8)> + '_ {
        let of = |slot: &Option<Own>| slot.as_ref().and_then(Own::connected);
        let new = move |at: usize| of(&self.0[at]).filter(|own| !self.0[..at].iter().any(|slot| of(slot) == Some(*own)));
        (0..ADDRESSES).filter_map(new)
    }

    /// The neighbors under `prefix` are not any more, though the addresses
    /// that made them so stay. Returns whether there was one.
    pub fn disconnect(&mut self, prefix: &Addr, len: u8) -> bool {
        let mut found = false;
        for own in self.iter_mut().filter(|own| own.connected() == Some((masked(prefix, len), len))) {
            own.connects = false;
            found = true;
        }
        found
    }

    /// Another node has the tentative address `addr`. One made from a prefix
    /// is replaced by the next (RFC 7217 section 6, RFC 8981 section 3.4).
    pub fn duplicate(&mut self, addr: &Addr, maker: &Maker, now: u64) {
        let Some(own) = self.find_mut(addr) else { return };
        own.status = Status::Duplicate;
        let made = matches!(own.origin, Origin::Stable | Origin::Temporary { .. });
        if made && own.conflicts < IDGEN_RETRIES {
            own.conflicts += 1;
            own.addr = match own.origin {
                Origin::Temporary { .. } => maker.temporary(addr, own.conflicts, now),
                _ => maker.address(addr, own.conflicts),
            };
            own.status = Status::Tentative;
            own.probe = Probe::Due(now + IDGEN_DELAY_MS);
            own.nonce[0] = own.nonce[0].wrapping_add(1);
        }
    }

    /// Drop the addresses whose time is over. `make_temporary` has followed
    /// the temporary ones that were due for it.
    pub fn expire(&mut self, now: u64) {
        for slot in &mut self.0[1..] {
            let Some(own) = slot else { continue };
            if now >= own.valid_until {
                *slot = None;
            } else if let Origin::Temporary { next, .. } = &mut own.origin {
                *next = if now >= *next { FOREVER } else { *next };
            }
        }
    }

    /// When something is next due for one of them.
    pub fn next_due(&self) -> Option<u64> {
        self.iter().map(Own::due).filter(|due| *due != FOREVER).min()
    }

    /// The address to send from to `dst` (RFC 6724 section 5), with a temporary
    /// one before another like it or after. The rules for mobility and more
    /// interfaces find nothing to choose here.
    pub fn source_to(&self, dst: &Addr, temporary: bool, now: u64) -> Option<Addr> {
        let usable = self.iter().filter(|own| own.status == Status::Valid);
        let best = usable.enumerate().max_by_key(|(at, own)| {
            let (reach, wanted) = (scope(&own.addr), scope(dst));
            (
                // Rule 1: the same address.
                own.addr == *dst,
                // Rule 2: the smallest scope that reaches the destination, or
                // else the largest.
                reach >= wanted,
                if reach >= wanted { -i16::from(reach) } else { i16::from(reach) },
                // Rule 3.
                !own.deprecated(now),
                // Rule 6.
                label(&own.addr) == label(dst),
                // Rule 7.
                matches!(own.origin, Origin::Temporary { .. }) == temporary,
                // Rule 8.
                common_prefix(&own.addr, dst).min(u32::from(own.prefix)),
                // The first of what is left.
                core::cmp::Reverse(*at),
            )
        });
        best.map(|(_, own)| own.addr)
    }
}

const SCOPE_LINK: u8 = 0x2;
const SCOPE_SITE: u8 = 0x5;
const SCOPE_GLOBAL: u8 = 0xe;

/// RFC 6724 section 3.1. A unicast address's scope is written as a group's.
pub fn scope(addr: &Addr) -> u8 {
    if ipv6::is_multicast(addr) {
        ipv6::group_scope(addr)
    } else if ipv6::is_link_local(addr) || *addr == LOOPBACK {
        SCOPE_LINK
    } else if is_site_local(addr) {
        SCOPE_SITE
    } else {
        SCOPE_GLOBAL
    }
}

/// `fec0::/10`, which RFC 3879 deprecated.
pub fn is_site_local(addr: &Addr) -> bool {
    addr[0] == 0xfe && addr[1] & 0xc0 == 0xc0
}

/// How many bits `a` and `b` start with alike.
fn common_prefix(a: &Addr, b: &Addr) -> u32 {
    (u128::from_be_bytes(*a) ^ u128::from_be_bytes(*b)).leading_zeros()
}

/// Whether `addr` is under the first `len` bits of `prefix`.
pub fn under(addr: &Addr, prefix: &Addr, len: u8) -> bool {
    common_prefix(addr, prefix) >= u32::from(len)
}

/// The first `len` bits of `addr`.
pub fn masked(addr: &Addr, len: u8) -> Addr {
    let mask = u128::MAX.checked_shl(128 - u32::from(len.min(128))).unwrap_or(0);
    (u128::from_be_bytes(*addr) & mask).to_be_bytes()
}

/// RFC 6724 section 2.1's labels: the prefix, its length, and the label.
const LABELS: [(Addr, u32, u8); 8] = [
    (LOOPBACK, 128, 0),
    ([0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xff, 0xff, 0, 0, 0, 0], 96, 4),
    ([0; 16], 96, 3),
    ([0x20, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0], 32, 5),
    ([0x20, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0], 16, 2),
    ([0x3f, 0xfe, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0], 16, 12),
    ([0xfe, 0xc0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0], 10, 11),
    ([0xfc, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0], 7, 13),
];

/// The label of `addr`: that of its longest prefix, which the table has first.
fn label(addr: &Addr) -> u8 {
    let row = LABELS.iter().find(|(prefix, len, _)| common_prefix(addr, prefix) >= *len);
    row.map_or(1, |(_, _, label)| *label)
}
