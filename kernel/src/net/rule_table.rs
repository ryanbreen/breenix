//! The rules in the interface table (ip-rule(8)): which tables an IPv4 packet's way is
//! sought in, and in which order. Before them all is the table of this host's own
//! addresses, which none of them goes ahead of. While there are only the rules from the
//! start and nothing is in the table `default`, a look-up is one in the main table, as it
//! would be without any rule.
//!
//! A rule looks at where a packet is from and to, at the interface that it came by or that
//! its sender wants it to leave by, and at the mark of the socket that it is from. What a
//! socket sends before it has an address is from none, and a rule `from` one does not take
//! that.

use super::{leads, Came, List, Link, Name, NetConfig, Hop, Table, Wish, ANY};
use crate::syscall::errno::{EEXIST, EINVAL, ENOENT, EOPNOTSUPP};

/// The two rules from the start, and ten more.
pub const MAX_RULES: usize = 12;

/// The tables that the rules from the start name.
pub const MAIN: u32 = 254;
const DEFAULT: u32 = 253;
/// The one of this host's own addresses.
pub const LOCAL: u32 = 255;

/// Addresses whose first so many bits are these.
pub type Net = ([u8; 4], u8);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rule {
    /// The lowest goes first.
    pub priority: u32,
    /// It takes the packets that the rest of it does not name.
    pub not: bool,
    pub from: Net,
    pub to: Net,
    /// The interface that the packet came by: `lo` for one of this host's.
    pub came: Option<Name>,
    /// The one that its socket is bound to.
    pub leaves: Option<Name>,
    /// The packet's mark, in the bits of `mask`.
    pub mark: u32,
    pub mask: u32,
    /// The table to look in, or none to refuse the packet.
    pub table: Option<u32>,
    /// A route with a prefix of at most this length does not count.
    pub suppress: Option<u32>,
    /// Who made it (rtnetlink(7)'s rtm_protocol).
    pub protocol: u8,
}

impl Rule {
    /// It takes every packet.
    pub const ALL: Rule = Rule {
        priority: 0,
        not: false,
        from: (ANY, 0),
        to: (ANY, 0),
        came: None,
        leaves: None,
        mark: 0,
        mask: 0,
        table: Some(MAIN),
        suppress: None,
        protocol: 0,
    };
    pub(super) const START: [Rule; 2] = [
        Rule { priority: 32766, protocol: super::BY_KERNEL, ..Rule::ALL },
        Rule { priority: 32767, table: Some(DEFAULT), protocol: super::BY_KERNEL, ..Rule::ALL },
    ];
}

/// What a rule to delete is like: what it leaves out may be anything.
#[derive(Clone, Copy, Debug, Default)]
pub struct WhichRule {
    pub priority: Option<u32>,
    pub not: bool,
    pub from: Option<Net>,
    pub to: Option<Net>,
    pub came: Option<Name>,
    pub leaves: Option<Name>,
    pub mark: Option<u32>,
    pub mask: Option<u32>,
    /// A table, or a refusal.
    pub table: Option<Option<u32>>,
    pub suppress: Option<u32>,
    pub protocol: u8,
}

impl WhichRule {
    fn is(&self, rule: &Rule) -> bool {
        fn fits<T: PartialEq>(wanted: Option<T>, has: T) -> bool {
            wanted.is_none_or(|wanted| wanted == has)
        }
        fits(self.priority, rule.priority)
            && (!self.not || rule.not)
            && fits(self.from, rule.from)
            && fits(self.to, rule.to)
            && (self.came.is_none() || self.came == rule.came)
            && (self.leaves.is_none() || self.leaves == rule.leaves)
            && fits(self.mark, rule.mark)
            && fits(self.mask, rule.mask)
            && fits(self.table, rule.table)
            && (self.suppress.is_none() || self.suppress == rule.suppress)
            && (self.protocol == 0 || self.protocol == rule.protocol)
    }
}

/// What a rule asks of an interface.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Device {
    Any,
    This(Link),
    /// One that is not there now.
    Gone,
}

/// A rule as a look-up uses it.
#[derive(Clone, Copy, Debug)]
pub(super) struct RuleNow {
    not: bool,
    from: Net,
    to: Net,
    came: Device,
    leaves: Device,
    mark: u32,
    mask: u32,
    suppress: Option<u8>,
    /// Where the routes of its table are, unless it refuses the packet.
    hops: Option<(u8, u8)>,
}

impl RuleNow {
    pub(super) const NONE: RuleNow = RuleNow {
        not: false,
        from: (ANY, 0),
        to: (ANY, 0),
        came: Device::Any,
        leaves: Device::Any,
        mark: 0,
        mask: 0,
        suppress: None,
        hops: None,
    };

    fn takes(&self, src: [u8; 4], dst: [u8; 4], wish: &Wish, came: Option<Came>) -> bool {
        // What this host sends came by `lo`.
        let (came, src) = came.unwrap_or((Link::Loopback, src));
        let is = |device: Device, link: Option<Link>| match device {
            Device::Any => true,
            Device::This(wanted) => link == Some(wanted),
            Device::Gone => false,
        };
        let named = leads(self.from, src)
            && leads(self.to, dst)
            && is(self.came, Some(came))
            && is(self.leaves, wish.by)
            && (wish.mark ^ self.mark) & self.mask == 0;
        named != self.not
    }
}

impl NetConfig {
    /// The way of such a packet by the rules, when there are some of somebody's.
    pub(super) fn ruled_hop(&self, src: [u8; 4], dst: [u8; 4], wish: &Wish, came: Option<Came>) -> Option<&Hop> {
        for rule in self.rules.as_slice().iter().filter(|rule| rule.takes(src, dst, wish, came)) {
            let (from, to) = rule.hops?;
            let hop = self.hop_among(&self.hops.as_slice()[usize::from(from)..usize::from(to)], src, dst, wish);
            if let Some(hop) = hop.filter(|hop| rule.suppress.is_none_or(|most| hop.bits > most)) {
                return Some(hop);
            }
        }
        None
    }
}

impl Table {
    /// The rules after the first, which is of this host's own addresses, in their order.
    pub fn rule_list(&self) -> List<Rule, MAX_RULES> {
        self.rules
    }

    /// Whether somebody named this table, by a route or a rule.
    pub fn has_table(&self, table: u32) -> bool {
        table == MAIN
            || self.tables.as_slice().contains(&table)
            || self.rules.as_slice().iter().any(|rule| rule.table == Some(table))
    }

    /// `table` is there from now on, and when there are too many, the empty ones are not.
    pub(super) fn keep_table(&mut self, table: u32) {
        if table == MAIN || self.tables.as_slice().contains(&table) {
            return;
        }
        if self.tables.len() == super::MAX_ROUTES {
            let routes = self.routes;
            self.tables.retain(|old| routes.as_slice().iter().any(|route| route.table == *old));
        }
        let _ = self.tables.place(self.tables.len(), table);
    }

    /// Whether a change of a route or a rule can make the longest packet of some way
    /// another one.
    pub fn narrows(&self) -> bool {
        self.config.ruled || self.routes().iter().any(|route| route.mtu != 0)
    }

    /// Add `rule`, behind those with the same priority: without one (`None`) ahead of the
    /// others there are, as Linux does. EEXIST for one that is there, if `once`.
    pub fn add_rule(&mut self, rule: &Rule, priority: Option<u32>, once: bool) -> Result<(), i32> {
        let ahead = self.rules.as_slice().first().map_or(0, |first| first.priority.saturating_sub(1));
        let rule = Rule { priority: priority.unwrap_or(ahead), ..*rule };
        if rule.from.1 > 32 || rule.to.1 > 32 {
            return Err(EINVAL);
        }
        let same = |old: &Rule| Rule { protocol: rule.protocol, ..*old } == rule;
        if once && self.rules.as_slice().iter().any(same) {
            return Err(EEXIST);
        }
        let at = self.rules.as_slice().iter().position(|old| old.priority > rule.priority);
        self.rules.place(at.unwrap_or(self.rules.len()), rule)?;
        self.refresh();
        Ok(())
    }

    /// Delete the first rule like `which`. ENOENT without one, and EOPNOTSUPP for that of
    /// this host's own addresses, which stays.
    pub fn delete_rule(&mut self, which: &WhichRule) -> Result<(), i32> {
        const OWN: Rule = Rule { table: Some(LOCAL), protocol: super::BY_KERNEL, ..Rule::ALL };
        if which.is(&OWN) {
            return Err(EOPNOTSUPP);
        }
        let at = self.rules.as_slice().iter().position(|rule| which.is(rule)).ok_or(ENOENT)?;
        self.rules.remove(at);
        self.refresh();
        Ok(())
    }

    /// The rules as look-ups use them, given the hops that `config` has of `tables`, in
    /// that order. None are kept while they say no more than the main table does.
    pub(super) fn set_rules(&self, config: &mut NetConfig, tables: &List<(u32, u8, u8), { super::MAX_ROUTES }>) {
        let hops = |table: u32| {
            let of = tables.as_slice().iter().find(|(of, ..)| *of == table);
            of.map_or((0, 0), |(_, from, to)| (*from, *to))
        };
        config.main_hops = hops(MAIN).1;
        let plain = |rule: &Rule| Rule { priority: 0, protocol: 0, ..*rule } == Rule::ALL;
        // A table without routes sends no packet anywhere, and none away.
        let told = |rule: &&Rule| rule.table.is_none_or(|table| hops(table) != (0, 0));
        let mut counted = self.rules.as_slice().iter().filter(told);
        config.ruled = !match counted.next() {
            Some(first) => plain(first) && counted.next().is_none(),
            None => hops(MAIN) == (0, 0),
        };
        if !config.ruled {
            return;
        }
        let device = |name: Option<Name>| match name.map(|name| self.names.exactly(&name)) {
            None => Device::Any,
            Some(Ok(link)) => Device::This(link),
            Some(Err(_)) => Device::Gone,
        };
        for rule in self.rules.as_slice().iter().filter(told) {
            let _ = config.rules.place(
                config.rules.len(),
                RuleNow {
                    not: rule.not,
                    from: rule.from,
                    to: rule.to,
                    came: device(rule.came),
                    leaves: device(rule.leaves),
                    mark: rule.mark,
                    mask: rule.mask,
                    suppress: rule.suppress.map(|most| most.min(32) as u8),
                    hops: rule.table.map(hops),
                },
            );
        }
    }
}
