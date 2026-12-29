//! Path MTU discovery's per-destination estimates (RFC 1191, and RFC 8201 for
//! IPv6), and the IP_MTU_DISCOVER modes that use them
//! (IP_MTU_DISCOVER(2const)), which are IPV6_MTU_DISCOVER's too (ipv6(7)).
//!
//! An estimate is learned from a Datagram Too Big report (ICMP destination
//! unreachable, code 4) that quotes a datagram one of this host's sockets
//! sent. RFC 1191 section 6.1: a report does not raise the estimate, and the
//! estimate does not fall below 68 octets, RFC 791's minimum; section 5 and Table
//! 7-1: a report without a next-hop MTU (an older router's) is read as the
//! largest plateau below the quoted datagram's length; section 6.3: an
//! estimate is forgotten after ten minutes, so a path that grew is found again.
//!
//! IPv6's report always names the next hop's MTU, and an estimate does not
//! fall below IPv6's minimum (RFC 8201 section 4).
//!
//! Pure state; `net/mod.rs` holds one table behind a lock.

use super::ip::Ip;
use super::ipv6;

/// IP_MTU_DISCOVER's values (the libc crate's IP_PMTUDISC_*).
pub const DONT: u8 = 0;
pub const WANT: u8 = 1;
pub const DO: u8 = 2;
pub const PROBE: u8 = 3;

/// RFC 791: each internet module forwards a datagram of 68 octets whole.
pub const MIN_MTU: u16 = 68;

/// The least estimate of a path to `dst`.
fn least(dst: Ip) -> u16 {
    if dst.is_v4() { MIN_MTU } else { ipv6::MIN_MTU as u16 }
}

/// RFC 1191 section 6.3's suggested lifetime of an estimate, in nanoseconds.
pub const LIFETIME_NS: u64 = 10 * 60 * 1_000_000_000;

/// RFC 1191 Table 7-1's plateaus, largest first.
const PLATEAUS: [u16; 11] = [65535, 32000, 17914, 8166, 4352, 2002, 1492, 1006, 508, 296, 68];

/// Destinations the table remembers; a new one replaces the oldest.
pub const ENTRIES: usize = 16;

/// What a send in `mode` may do with a datagram of `total` bytes (header
/// included) over an interface of `link_mtu` bytes, whose path to the
/// destination is estimated at `path_mtu`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Send {
    /// One packet; `df` says whether it carries Don't Fragment.
    Whole { df: bool },
    /// Fragments of at most this many bytes, without Don't Fragment.
    Fragments(u16),
    /// EMSGSIZE, reported with this MTU.
    TooBig(u16),
}

/// The modes, as IP_MTU_DISCOVER(2const) gives them:
/// - DONT leaves DF clear, and fragments to the interface's MTU;
/// - WANT sets DF on a datagram the path takes whole, and fragments one it
///   does not to the path MTU;
/// - DO sets DF and refuses a datagram over the path MTU;
/// - PROBE sets DF and ignores the path MTU: only the interface's binds.
pub fn plan(mode: u8, total: usize, link_mtu: u16, path_mtu: u16) -> Send {
    let path = path_mtu.min(link_mtu);
    let fits = |mtu: u16| total <= usize::from(mtu);
    match mode {
        DONT if fits(link_mtu) => Send::Whole { df: false },
        DONT => Send::Fragments(link_mtu),
        WANT if fits(path) => Send::Whole { df: true },
        WANT => Send::Fragments(path),
        DO if fits(path) => Send::Whole { df: true },
        DO => Send::TooBig(path),
        _ if fits(link_mtu) => Send::Whole { df: true },
        _ => Send::TooBig(link_mtu),
    }
}

#[derive(Clone, Copy, Debug)]
struct Entry {
    dst: Ip,
    mtu: u16,
    /// Monotonic nanoseconds; 0 for a free slot.
    learned_at: u64,
}

/// The estimates.
pub struct Table {
    entries: [Entry; ENTRIES],
}

impl Default for Table {
    fn default() -> Self {
        Self::new()
    }
}

impl Table {
    pub const fn new() -> Self {
        Self { entries: [Entry { dst: Ip::ANY_V4, mtu: 0, learned_at: 0 }; ENTRIES] }
    }

    fn live(&self, dst: Ip, now: u64) -> Option<usize> {
        self.entries.iter().position(|entry| {
            entry.learned_at != 0
                && entry.dst == dst
                && now.saturating_sub(entry.learned_at) < LIFETIME_NS
        })
    }

    /// Forget IPv4's estimates, and keep IPv6's.
    pub fn forget_v4(&mut self) {
        for entry in self.entries.iter_mut().filter(|entry| entry.dst.is_v4()) {
            entry.learned_at = 0;
        }
    }

    /// The estimate for `dst`, if a live one is known.
    pub fn get(&self, dst: Ip, now: u64) -> Option<u16> {
        self.live(dst, now).map(|at| self.entries[at].mtu)
    }

    /// Learn from a report that a datagram of `quoted_len` bytes to `dst` met
    /// a next hop of `next_hop_mtu` (0 from an older router). Returns the new
    /// estimate when it fell, which is when sockets are told of it; None when
    /// the report is ignored: it would raise the estimate, does not shrink the
    /// datagram it quotes, or names an MTU below `least`. claim-lint:ok: tools/net-host-tests/src/link_needs_checks.rs
    /// checks each refusal.
    pub fn learn(&mut self, dst: Ip, quoted_len: u16, next_hop_mtu: u16, now: u64) -> Option<u16> {
        let mtu = if next_hop_mtu == 0 && dst.is_v4() {
            PLATEAUS.into_iter().find(|&plateau| plateau < quoted_len)?
        } else {
            next_hop_mtu
        };
        if mtu >= quoted_len {
            return None;
        }
        self.lower(dst, mtu, now)
    }

    /// Lower the estimate for `dst` to `mtu`, a size a caller already took
    /// from a report it checked: a TCP connection that accepted a reduction
    /// sizes for at least 552 bytes, which may equal the length of the
    /// segment the report quotes. Returns the new estimate when it fell. An
    /// `mtu` that would raise the estimate or is below `least` leaves it as it
    /// was.
    pub fn lower(&mut self, dst: Ip, mtu: u16, now: u64) -> Option<u16> {
        if mtu < least(dst) {
            return None;
        }
        let now = now.max(1);
        match self.live(dst, now) {
            Some(at) if self.entries[at].mtu <= mtu => None,
            Some(at) => {
                self.entries[at] = Entry { dst, mtu, learned_at: now };
                Some(mtu)
            }
            None => {
                let at = self
                    .entries
                    .iter()
                    .enumerate()
                    .min_by_key(|(_, entry)| {
                        let expired = now.saturating_sub(entry.learned_at) >= LIFETIME_NS;
                        // Free and expired slots go first, then the oldest.
                        (entry.learned_at != 0 && !expired, entry.learned_at)
                    })
                    .map_or(0, |(at, _)| at);
                self.entries[at] = Entry { dst, mtu, learned_at: now };
                Some(mtu)
            }
        }
    }
}
