//! `eth0`'s own IPv6 addresses: how one is made from a router's prefix (RFC
//! 7217), its check for a duplicate (RFC 4862 section 5.4), how long it lives
//! (section 5.5), and which one a packet is sent from (RFC 6724).
//!
//! Pure state, with the time passed in as monotonic milliseconds. `ndisc.rs`
//! holds it and sends the probes.

use super::ipv6::{self, Addr, LOOPBACK};
use crate::random::blake2s::Blake2s;

/// Addresses kept: the link-local one, and one for each of 8 prefixes.
pub const ADDRESSES: usize = 9;
/// The prefix length of every address here: Ethernet's interface identifier
/// has the other 64 bits (RFC 2464 section 4).
pub const PREFIX: u8 = 64;
/// A time that does not come.
pub const FOREVER: u64 = u64::MAX;

const HOUR_MS: u64 = 3_600_000;
/// RFC 7217 section 6: how often a duplicate is replaced by another address.
const IDGEN_RETRIES: u8 = 3;
const IDGEN_DELAY_MS: u64 = 1_000;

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

/// One address.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Own {
    pub addr: Addr,
    pub status: Status,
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
    fn new(addr: Addr, due: u64, nonce: [u8; 6]) -> Self {
        Self {
            addr,
            status: Status::Tentative,
            probe: Probe::Due(due),
            nonce,
            preferred_until: FOREVER,
            valid_until: FOREVER,
            conflicts: 0,
        }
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
        probe.min(self.valid_until)
    }
}

/// What the interface identifiers here come from: a key that stays the same
/// from boot to boot, and the interface's hardware address (RFC 7217 section
/// 5's secret_key and Net_Iface).
#[derive(Clone, Copy)]
pub struct Maker {
    pub key: [u8; 16],
    pub mac: [u8; 6],
}

impl Maker {
    /// The address under `prefix` after `conflicts` of them were duplicates.
    /// It is the same each time this host sees the prefix, and says nothing of
    /// the host under another one.
    fn address(&self, prefix: &Addr, conflicts: u8) -> Addr {
        let mut addr = *prefix;
        // A reserved identifier (RFC 5453) is no address: take the next.
        for turn in 0..=u8::MAX {
            let mut hash = Blake2s::new(8, &self.key);
            hash.update(&prefix[..8]);
            hash.update(&self.mac);
            hash.update(&[conflicts, turn]);
            hash.finalize(&mut addr[8..]);
            if !reserved(&addr) {
                break;
            }
        }
        addr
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

/// The interface's addresses, the link-local one first.
pub struct Addresses([Option<Own>; ADDRESSES]);

impl Addresses {
    pub const fn new() -> Self {
        Self([None; ADDRESSES])
    }

    pub fn clear(&mut self) {
        self.0 = [None; ADDRESSES];
    }

    /// Start with `addr`, a link-local one, alone.
    pub fn start(&mut self, addr: Addr, due: u64, nonce: [u8; 6]) {
        self.clear();
        self.0[0] = Some(Own::new(addr, due, nonce));
    }

    /// Forget the addresses made from prefixes.
    pub fn forget_made(&mut self) {
        self.0[1..].fill(None);
    }

    pub fn iter(&self) -> impl Iterator<Item = &Own> {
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
        let known = self.0[1..].iter_mut().flatten().find(|own| own.addr[..8] == prefix[..8]);
        if let Some(own) = known {
            own.preferred_until = preferred_until;
            // Section 5.5.3(e): a forged advertisement does not take an
            // address away within two hours.
            let soon = now + 2 * HOUR_MS;
            if valid_until > soon || valid_until > own.valid_until {
                own.valid_until = valid_until;
            } else if own.valid_until > soon {
                own.valid_until = soon;
            }
            return;
        }
        if given.valid == 0 {
            return;
        }
        if let Some(free) = self.0.iter_mut().skip(1).find(|slot| slot.is_none()) {
            *free = Some(Own {
                preferred_until,
                valid_until,
                ..Own::new(maker.address(prefix, 0), due, nonce)
            });
        }
    }

    /// Another node has the tentative address `addr`. One made from a prefix
    /// is replaced by the next (RFC 7217 section 6).
    pub fn duplicate(&mut self, addr: &Addr, maker: &Maker, now: u64) {
        let made = self.0[1..].iter().flatten().any(|own| own.addr == *addr);
        let Some(own) = self.find_mut(addr) else { return };
        own.status = Status::Duplicate;
        if made && own.conflicts < IDGEN_RETRIES {
            own.conflicts += 1;
            own.addr = maker.address(addr, own.conflicts);
            own.status = Status::Tentative;
            own.probe = Probe::Due(now + IDGEN_DELAY_MS);
            own.nonce[0] = own.nonce[0].wrapping_add(1);
        }
    }

    /// Drop the addresses whose time is over.
    pub fn expire(&mut self, now: u64) {
        for slot in &mut self.0[1..] {
            if slot.as_ref().is_some_and(|own| now >= own.valid_until) {
                *slot = None;
            }
        }
    }

    /// When something is next due for one of them.
    pub fn next_due(&self) -> Option<u64> {
        self.iter().map(Own::due).filter(|due| *due != FOREVER).min()
    }

    /// The address to send from to `dst` (RFC 6724 section 5). Its rules for
    /// mobility, more interfaces, and temporary addresses find nothing to
    /// choose here.
    pub fn source_to(&self, dst: &Addr, now: u64) -> Option<Addr> {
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
                // Rule 8.
                common_prefix(&own.addr, dst).min(u32::from(PREFIX)),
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
