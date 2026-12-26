//! The order to try a name's addresses in (RFC 6724 section 6), with the tables
//! of gai.conf(5). Pure code: the caller finds out what this host would send
//! from.

use core::cmp::Reverse;
use core::net::{IpAddr, Ipv6Addr};

const LINK: u8 = 0x2;
const SITE: u8 = 0x5;
const GLOBAL: u8 = 0xe;

/// One of this host's IPv6 addresses, from /proc/net/if_inet6.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Own {
    pub addr: Ipv6Addr,
    /// The number of its interface.
    pub index: u32,
    /// It is past its preferred lifetime (RFC 4862 section 5.5.4).
    pub deprecated: bool,
    /// It may be used: the check for a duplicate is over, and found none.
    pub usable: bool,
}

impl Own {
    /// One that is no address, to fill a list with.
    pub const NONE: Self = Self { addr: Ipv6Addr::UNSPECIFIED, index: 0, deprecated: false, usable: false };

    pub fn parse(line: &[u8]) -> Option<Self> {
        let mut words = core::str::from_utf8(line).ok()?.split_ascii_whitespace();
        let addr = u128::from_str_radix(words.next().filter(|word| word.len() == 32)?, 16).ok()?;
        let index = u32::from_str_radix(words.next()?, 16).ok()?;
        let flags = u32::from_str_radix(words.nth(2)?, 16).ok()?;
        const DEPRECATED: u32 = 0x20;
        const TENTATIVE: u32 = 0x40;
        Some(Self { addr: addr.into(), index, deprecated: flags & DEPRECATED != 0, usable: flags & TENTATIVE == 0 })
    }

    /// Whether it can reach a host that is not on this link, which is what a
    /// name server's addresses are for.
    pub fn reaches_out(&self) -> bool {
        self.usable && scope(&self.addr) > LINK
    }
}

/// An address the way RFC 6724 compares both kinds: IPv4's are mapped.
fn wide(addr: &IpAddr) -> Ipv6Addr {
    match addr {
        IpAddr::V4(addr) => addr.to_ipv6_mapped(),
        IpAddr::V6(addr) => *addr,
    }
}

/// Section 3.1's scope of an address that is not a mapped one.
fn scope(addr: &Ipv6Addr) -> u8 {
    let [first, second, ..] = addr.octets();
    if first == 0xff {
        second & 0xf
    } else if addr.is_loopback() || (first, second & 0xc0) == (0xfe, 0x80) {
        LINK
    } else if (first, second & 0xc0) == (0xfe, 0xc0) {
        SITE
    } else {
        GLOBAL
    }
}

const ROWS: usize = 16;

/// Prefixes, each with a value. The longest one that fits an address counts.
#[derive(Clone, Copy)]
struct Table {
    rows: [(u128, u32, u32); ROWS],
    len: usize,
    /// These are gai.conf's, which replace the ones built in.
    own: bool,
}

impl Table {
    const fn new<const N: usize>(from: [(u128, u32, u32); N]) -> Self {
        let mut rows = [(0, 0, 0); ROWS];
        let mut at = 0;
        while at < N {
            rows[at] = from[at];
            at += 1;
        }
        Self { rows, len: N, own: false }
    }

    fn set(&mut self, prefix: u128, len: u32, value: u32) {
        if !self.own {
            (self.own, self.len) = (true, 0);
        }
        if let Some(row) = self.rows.get_mut(self.len) {
            *row = (prefix, len, value);
            self.len += 1;
        }
    }

    fn of(&self, addr: &Ipv6Addr) -> Option<u32> {
        let fits = |row: &&(u128, u32, u32)| (row.0 ^ addr.to_bits()).leading_zeros() >= row.1;
        self.rows[..self.len].iter().filter(fits).max_by_key(|row| row.1).map(|row| row.2)
    }
}

const fn v6(first: u128, second: u128) -> u128 {
    first << 112 | second << 96
}

const fn mapped(a: u8, b: u8, c: u8, d: u8) -> u128 {
    0xffff << 32 | u32::from_be_bytes([a, b, c, d]) as u128
}

/// RFC 6724 section 2.1's table, and section 3.2's scopes of IPv4 addresses.
#[derive(Clone, Copy)]
pub struct Policy {
    labels: Table,
    precedences: Table,
    scopes4: Table,
}

impl Policy {
    pub const DEFAULT: Self = Self {
        labels: Table::new([
            (1, 128, 0),
            (0, 0, 1),
            (v6(0x2002, 0), 16, 2),
            (0, 96, 3),
            (mapped(0, 0, 0, 0), 96, 4),
            (v6(0x2001, 0), 32, 5),
            (v6(0xfec0, 0), 10, 11),
            (v6(0x3ffe, 0), 16, 12),
            (v6(0xfc00, 0), 7, 13),
        ]),
        precedences: Table::new([
            (1, 128, 50),
            (0, 0, 40),
            (mapped(0, 0, 0, 0), 96, 35),
            (v6(0x2002, 0), 16, 30),
            (v6(0x2001, 0), 32, 5),
            (v6(0xfc00, 0), 7, 3),
            (0, 96, 1),
            (v6(0xfec0, 0), 10, 1),
            (v6(0x3ffe, 0), 16, 1),
        ]),
        scopes4: Table::new([
            (mapped(169, 254, 0, 0), 112, LINK as u32),
            (mapped(127, 0, 0, 0), 104, LINK as u32),
            (mapped(0, 0, 0, 0), 96, GLOBAL as u32),
        ]),
    };

    /// Take in the words of a line of gai.conf(5). A program reads the file at
    /// each lookup, so `reload` has nothing to add.
    pub fn line<'a>(&mut self, mut words: impl Iterator<Item = &'a [u8]>) {
        let Some(table) = (match words.next() {
            Some(b"label") => Some(&mut self.labels),
            Some(b"precedence") => Some(&mut self.precedences),
            Some(b"scopev4") => Some(&mut self.scopes4),
            _ => None,
        }) else {
            return;
        };
        let mut text = || core::str::from_utf8(words.next()?).ok();
        let row = (|| {
            let (prefix, value) = (text()?, text()?.parse().ok()?);
            let (addr, len) = prefix.split_once('/').map_or((prefix, None), |(addr, len)| (addr, Some(len)));
            let addr: IpAddr = addr.parse().ok()?;
            let bits = if addr.is_ipv4() { 32 } else { 128 };
            let len = len.map_or(Some(bits), |len| len.parse().ok()).filter(|len| *len <= bits)?;
            Some((wide(&addr).to_bits(), 128 - bits + len, value))
        })();
        if let Some((prefix, len, value)) = row {
            table.set(prefix, len, value);
        }
    }

    fn scope(&self, addr: &IpAddr) -> u8 {
        match addr {
            IpAddr::V4(_) => self.scopes4.of(&wide(addr)).unwrap_or(GLOBAL.into()) as u8,
            IpAddr::V6(addr) => scope(addr),
        }
    }

    fn label(&self, addr: &IpAddr) -> Option<u32> {
        self.labels.of(&wide(addr))
    }
}

/// Where a destination goes: the least one is tried first. Its parts are the
/// rules of section 6, in their order, and the last one keeps the name server's
/// order. Rule 4 is for mobile hosts and rule 7 for tunnels, which this one does
/// not have.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Rank {
    unusable: bool,
    other_scope: bool,
    deprecated: bool,
    other_label: bool,
    precedence: Reverse<u32>,
    scope: u8,
    shared: Reverse<u32>,
    at: usize,
}

/// The rank of the `at`th destination, `to`, which this host sends to from
/// `from`, if it has a way there. `own` are its IPv6 addresses.
pub fn rank(policy: &Policy, at: usize, to: &IpAddr, from: Option<&IpAddr>, own: &[Own]) -> Rank {
    let scope = policy.scope(to);
    let deprecated = |from: &IpAddr| own.iter().any(|own| own.deprecated && IpAddr::V6(own.addr) == *from);
    // Rule 9 is for IPv6 alone: it would send all of a network's hosts to the
    // same one of a name's IPv4 addresses, and those say nothing of where a
    // host is. Past 64 bits an IPv6 address does not either.
    let shared = match (to, from) {
        (IpAddr::V6(to), Some(IpAddr::V6(from))) => (to.to_bits() ^ from.to_bits()).leading_zeros().min(64),
        _ => 0,
    };
    Rank {
        unusable: from.is_none(),
        other_scope: from.is_some_and(|from| policy.scope(from) != scope),
        deprecated: from.is_some_and(deprecated),
        other_label: from.is_some_and(|from| policy.label(from) != policy.label(to)),
        precedence: Reverse(policy.precedences.of(&wide(to)).unwrap_or(0)),
        scope,
        shared: Reverse(shared),
        at,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `list` in the order to try, each with the address it is sent to from.
    fn sorted(policy: &Policy, own: &[Own], list: &[(&'static str, Option<&str>)]) -> Vec<&'static str> {
        let mut ranked: Vec<_> = list.iter().enumerate().map(|(at, (to, from))| {
            let from = from.map(|from| from.parse().unwrap());
            (rank(policy, at, &to.parse().unwrap(), from.as_ref(), own), *to)
        }).collect();
        ranked.sort_unstable_by_key(|(rank, _)| *rank);
        ranked.into_iter().map(|(_, to)| to).collect()
    }

    #[test]
    fn rfc_6724s_examples_of_destinations() {
        let order = |list: &[(&'static str, Option<&str>)]| sorted(&Policy::DEFAULT, &[], list);
        // Section 10.2, but for its mobile and tunnel examples.
        assert_eq!(order(&[("198.51.100.121", Some("198.51.100.117")), ("2001:db8:1::1", Some("2001:db8:1::2"))]),
            ["2001:db8:1::1", "198.51.100.121"]);
        assert_eq!(order(&[("2001:db8:1::1", Some("fe80::1")), ("198.51.100.121", Some("198.51.100.117"))]),
            ["198.51.100.121", "2001:db8:1::1"]);
        assert_eq!(order(&[("10.1.2.3", Some("10.1.2.4")), ("2001:db8:1::1", Some("2001:db8:1::2"))]),
            ["2001:db8:1::1", "10.1.2.3"]);
        assert_eq!(order(&[("2001:db8:1::1", Some("2001:db8:1::2")), ("fe80::1", Some("fe80::2"))]),
            ["fe80::1", "2001:db8:1::1"]);
        assert_eq!(order(&[("2002:c633:6401::1", Some("2002:c633:6401::2")), ("2001:db8:1::1", Some("2002:c633:6401::2"))]),
            ["2002:c633:6401::1", "2001:db8:1::1"]);
        // The prefix that is alike for longer, and no order among IPv4's.
        assert_eq!(order(&[("2001:db8:3ffe::1", Some("2001:db8:1::2")), ("2001:db8:1::9", Some("2001:db8:1::2"))]),
            ["2001:db8:1::9", "2001:db8:3ffe::1"]);
        assert_eq!(order(&[("192.0.2.200", Some("192.0.2.1")), ("192.0.2.2", Some("192.0.2.1"))]),
            ["192.0.2.200", "192.0.2.2"]);
        // One with no way there is last, whatever else it is.
        assert_eq!(order(&[("2001:db8::1", None), ("192.0.2.2", Some("192.0.2.1"))]), ["192.0.2.2", "2001:db8::1"]);
        // A host whose addresses do not leave the site.
        assert_eq!(order(&[("2001:db8::1", Some("fd00::2")), ("192.0.2.2", Some("10.0.0.1"))]),
            ["192.0.2.2", "2001:db8::1"]);
    }

    #[test]
    fn a_deprecated_source_and_gai_conf_change_the_order() {
        let own = Own::parse(b"20010db8000000000000000000000002 02 40 00 20     eth0").unwrap();
        assert!(own.index == 2 && own.deprecated && own.usable && own.reaches_out());
        assert!(!Own::parse(b"fe800000000000000000000000000002 02 40 20 80     eth0").unwrap().reaches_out());
        assert!(!Own::parse(b"20010db8000000000000000000000002 02 40 00 40     eth0").unwrap().usable);
        assert_eq!(Own::parse(b"2001 02 40 00 20 eth0"), None);
        assert_eq!(Own::parse(b""), None);
        let list = [("2001:db8::1", Some("2001:db8::2")), ("192.0.2.2", Some("192.0.2.1"))];
        assert_eq!(sorted(&Policy::DEFAULT, &[own], &list), ["192.0.2.2", "2001:db8::1"]);
        assert_eq!(sorted(&Policy::DEFAULT, &[], &list), ["2001:db8::1", "192.0.2.2"]);

        let mut policy = Policy::DEFAULT;
        for line in [
            "precedence ::ffff:0:0/96  100", "precedence ::/0 40", "label 2001:db8::/200 1", "precedence x 1", "reload yes",
            "scopev4 ::ffff:169.254.0.0/112 2",
        ] {
            policy.line(line.split_ascii_whitespace().map(str::as_bytes));
        }
        assert_eq!(sorted(&policy, &[], &list), ["192.0.2.2", "2001:db8::1"]);
        assert_eq!(policy.scope(&"169.254.1.1".parse().unwrap()), LINK);
        for n in 0..40 {
            policy.line([&b"label"[..], b"::/0", n.to_string().as_bytes()].into_iter());
        }
        assert_eq!(policy.labels.len, ROWS);
    }
}
