//! The groups one Ethernet interface receives, and what its routers and switches
//! are told of them: Multicast Listener Discovery version 2 (RFC 3810), and
//! version 1 (RFC 2710) while a querier on the link speaks only that.
//!
//! A socket here takes a group from any source, so of RFC 3810's filters a
//! group has the one that leaves nobody out, or none at all. A query about
//! some sources of a group is answered with those, which are all wanted.
//!
//! Pure state, with the time passed in as monotonic milliseconds. `ndisc.rs`
//! holds it and has the reports sent.

use super::icmpv6;
use super::ipv6::{self, Addr, Ipv6Packet, HEADER_SIZE, ICMPV6, UNSPECIFIED};
use super::own6::{self, FOREVER};
use crate::syscall::errno::ENOBUFS;

// The messages (RFC 2710 section 3, RFC 3810 section 5).
pub const QUERY: u8 = 130;
pub const REPORT: u8 = 131;
const DONE: u8 = 132;
const REPORT_V2: u8 = 143;

/// `ff02::16`, the routers that speak version 2 (RFC 3810 section 11).
const V2_ROUTERS: Addr = [0xff, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x16];

// The records of a version 2 report (RFC 3810 section 5.2.12).
const IS_INCLUDE: u8 = 1;
const IS_EXCLUDE: u8 = 2;
const TO_INCLUDE: u8 = 3;
const TO_EXCLUDE: u8 = 4;

/// The groups the host's sockets are in at a time.
pub const SOCKET_GROUPS: usize = 32;
/// Those, and the group of each of the interface's addresses.
pub const GROUPS: usize = SOCKET_GROUPS + own6::ADDRESSES;

/// A version 1 message, and a version 2 query before its sources.
const V1: usize = icmpv6::MESSAGE_HEADER + 16;
const V2_QUERY: usize = V1 + 4;
/// A record without sources, and the most of them one report has here. More
/// groups go in more reports.
const RECORD: usize = 20;
const RECORDS: usize = 16;
/// The sources that fit in one record of a report of that size, and how many
/// that a router asked about are kept: more than one query has.
const SOURCES: usize = (RECORDS - 1) * RECORD / 16;
const ASKED: usize = 96;
/// The Hop-by-Hop Options header with RFC 2711's Router Alert, which has each
/// router look at the message, and two bytes of padding.
const ALERT: [u8; 8] = [ICMPV6, 0, ipv6::ROUTER_ALERT, 2, 0, 0, 1, 0];

// RFC 3810 section 9 and RFC 2710 section 7, in milliseconds.
const ROBUSTNESS: u8 = 2;
const QUERY_INTERVAL_MS: u64 = 125_000;
const UNSOLICITED_MS: u64 = 1_000;
const UNSOLICITED_V1_MS: u64 = 10_000;

/// A report or a Done message, IPv6 header included.
#[derive(Clone, Copy)]
pub struct Message {
    pub to: Addr,
    bytes: [u8; Self::LONGEST],
    len: usize,
}

impl core::fmt::Debug for Message {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        self.bytes().fmt(f)
    }
}

impl Message {
    const START: usize = HEADER_SIZE + ALERT.len();
    const LONGEST: usize = Self::START + icmpv6::MESSAGE_HEADER + RECORDS * RECORD;

    fn new(kind: u8, to: Addr) -> Self {
        let mut message = Self { to, bytes: [0; Self::LONGEST], len: Self::START + icmpv6::MESSAGE_HEADER };
        message.bytes[HEADER_SIZE..Self::START].copy_from_slice(&ALERT);
        message.bytes[Self::START] = kind;
        message
    }

    fn put(&mut self, bytes: &[u8]) {
        self.bytes[self.len..self.len + bytes.len()].copy_from_slice(bytes);
        self.len += bytes.len();
    }

    /// Fill in the header and the checksum, from `src`.
    fn seal(mut self, src: &Addr) -> Self {
        icmpv6::seal(src, &self.to, &mut self.bytes[Self::START..self.len]);
        let payload = (self.len - HEADER_SIZE) as u16;
        if let Some(header) = self.bytes.first_chunk_mut() {
            // It stays on the link, with a hop limit of 1.
            ipv6::write_header(header, src, &self.to, ipv6::HOP_BY_HOP, 1.into(), payload);
        }
        self
    }

    pub fn bytes(&self) -> &[u8] {
        &self.bytes[..self.len]
    }

    /// Its ICMPv6 type.
    pub fn kind(&self) -> u8 {
        self.bytes[Self::START]
    }
}

#[derive(Clone, Copy, Debug)]
struct Group {
    addr: Addr,
    /// The sockets in it.
    sockets: u32,
    /// It is the group of one of the interface's addresses.
    own: bool,
    /// The reports of its coming or going still to be sent, and when the next
    /// one is.
    left: u8,
    change_at: u64,
    /// When a query is answered.
    answer_at: u64,
    /// In version 1, whether this host was the last to report it, so far as it
    /// heard.
    last: bool,
}

impl Group {
    fn joined(&self) -> bool {
        self.sockets != 0 || self.own
    }

    fn due(&self) -> u64 {
        self.change_at.min(self.answer_at)
    }

    /// Whether anyone is told of it: not of the group of all nodes, or of one
    /// that stays on this host (RFC 3810 section 6).
    fn told(&self) -> bool {
        self.addr != ipv6::ALL_NODES && ipv6::group_scope(&self.addr) > 1
    }
}

/// A source of a group that a router asked about, and when it is answered,
/// which is one time for all of a group's (RFC 3810 section 6.2).
#[derive(Clone, Copy)]
struct Asked {
    group: Addr,
    source: Addr,
    at: u64,
}

pub struct Listener {
    groups: [Option<Group>; GROUPS],
    asked: [Option<Asked>; ASKED],
    /// The interface runs.
    on: bool,
    /// How often a change is reported (RFC 3810 section 9.1).
    robustness: u8,
    /// A querier of version 1 was heard that counts until then.
    old_until: u64,
    /// What the delays are made from. They only spread the messages, so
    /// nothing is lost if another host works them out.
    seed: u64,
}

/// The longest delay that a version 2 query's code stands for (RFC 3810 section
/// 5.1.3).
fn longest_delay_ms(code: u16) -> u64 {
    let code = u64::from(code);
    if code < 0x8000 { code } else { (code & 0xfff | 0x1000) << ((code >> 12 & 7) + 3) }
}

impl Listener {
    pub const fn new() -> Self {
        Self { groups: [None; GROUPS], asked: [None; ASKED], on: false, robustness: ROBUSTNESS, old_until: 0, seed: 0 }
    }

    pub fn start(&mut self, seed: u64) {
        (self.on, self.seed) = (true, seed);
    }

    /// The link is gone. The sockets stay in their groups.
    pub fn stop(&mut self) {
        (self.on, self.robustness, self.old_until) = (false, ROBUSTNESS, 0);
        self.cancel();
    }

    /// Forget each message that is still to be sent, and the groups that only
    /// waited to be reported gone.
    fn cancel(&mut self) {
        self.asked = [None; ASKED];
        for slot in &mut self.groups {
            *slot = slot.filter(Group::joined).map(|group| Group {
                left: 0,
                change_at: FOREVER,
                answer_at: FOREVER,
                last: false,
                ..group
            });
        }
    }

    /// A delay from 0 up to `most`.
    fn delay(&mut self, most: u64) -> u64 {
        // An odd step visits each value before one comes again, and the
        // product's high half depends on all of its bits.
        self.seed = self.seed.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mixed = u128::from(self.seed) * 0xd134_2543_de82_ef95;
        ((mixed >> 64) as u64 ^ mixed as u64) % (most + 1)
    }

    fn find(&mut self, addr: &Addr) -> Option<&mut Group> {
        self.groups.iter_mut().flatten().find(|group| group.addr == *addr)
    }

    pub fn joined(&self, addr: &Addr) -> bool {
        self.iter().any(|(group, _)| group == addr)
    }

    /// The groups, with how many use each.
    pub fn iter(&self) -> impl Iterator<Item = (&Addr, u32)> + '_ {
        let joined = self.groups.iter().flatten().filter(|group| group.joined());
        joined.map(|group| (&group.addr, group.sockets + u32::from(group.own)))
    }

    /// The entry of `addr`, made without a user if it is new. None when the
    /// list is full.
    fn entry(&mut self, addr: &Addr) -> Option<&mut Group> {
        let at = self.groups.iter().position(|slot| slot.is_some_and(|group| group.addr == *addr));
        // Rather than refuse a new group, give up on telling that another is
        // gone: a router finds it out by itself.
        let at = at
            .or_else(|| self.groups.iter().position(Option::is_none))
            .or_else(|| self.groups.iter().position(|slot| slot.is_some_and(|group| !group.joined())))?;
        let slot = &mut self.groups[at];
        *slot = slot.filter(|group| group.addr == *addr);
        Some(slot.get_or_insert(Group {
            addr: *addr,
            sockets: 0,
            own: false,
            left: 0,
            change_at: FOREVER,
            answer_at: FOREVER,
            last: false,
        }))
    }

    /// Change who uses the group `addr`, and have it reported from `now` on if
    /// it came or went by that.
    fn change(&mut self, addr: &Addr, now: u64, f: impl FnOnce(&mut Group)) -> Result<(), i32> {
        let (on, robustness) = (self.on, self.robustness);
        let group = self.entry(addr).ok_or(ENOBUFS)?;
        let before = group.joined();
        f(group);
        let gone = !group.joined();
        if group.joined() != before && on && group.told() {
            // A version 1 host tells once that it left (RFC 2710 section 4).
            (group.left, group.change_at) = (robustness, now);
            group.answer_at = if gone { FOREVER } else { group.answer_at };
        }
        if gone {
            self.forget_asked(addr);
        }
        self.drop_gone();
        Ok(())
    }

    fn drop_gone(&mut self) {
        for slot in &mut self.groups {
            *slot = slot.filter(|group| group.joined() || group.left != 0);
        }
    }

    /// One more socket is in the group `addr`.
    pub fn join(&mut self, addr: &Addr, now: u64) -> Result<(), i32> {
        let others = self.groups.iter().flatten().filter(|group| group.sockets != 0 && group.addr != *addr);
        if others.count() >= SOCKET_GROUPS {
            return Err(ENOBUFS);
        }
        self.change(addr, now, |group| group.sockets += 1)
    }

    pub fn leave(&mut self, addr: &Addr, now: u64) {
        if self.find(addr).is_some_and(|group| group.sockets != 0) {
            let _ = self.change(addr, now, |group| group.sockets -= 1);
        }
    }

    /// Be in the groups of the interface's addresses, `own`, each from the time
    /// that goes with it on. An address's first probe follows the report (RFC
    /// 4862 section 5.4.2).
    pub fn follow(&mut self, own: impl Iterator<Item = (Addr, u64)> + Clone, now: u64) {
        for at in 0..GROUPS {
            if let Some(group) = self.groups[at].filter(|group| group.own) {
                if !own.clone().any(|(addr, _)| addr == group.addr) {
                    let _ = self.change(&group.addr, now, |group| group.own = false);
                }
            }
        }
        for (addr, from) in own {
            if !self.find(&addr).is_some_and(|group| group.own) {
                // There is room for each address.
                let _ = self.change(&addr, from.max(now), |group| group.own = true);
            }
        }
    }

    /// Report each group again: what was said before the link-local address was
    /// there came from no address, and routers pass over it (RFC 3810 section
    /// 5.2.13).
    pub fn restate(&mut self, now: u64) {
        let robustness = self.robustness;
        for group in self.groups.iter_mut().flatten().filter(|group| group.joined() && group.told()) {
            (group.left, group.change_at) = (robustness, now);
        }
    }

    /// Whether the link has a querier of version 1 at `now`. A change of the
    /// version ends what the other one had to send (RFC 3810 section 8.2.1).
    fn speaks_v1(&mut self, now: u64) -> bool {
        if self.old_until != 0 && now >= self.old_until {
            self.old_until = 0;
            self.cancel();
        }
        self.old_until != 0
    }

    /// Handle `message`, a query or a version 1 report in `ip` whose checksum is
    /// right. One that did not come from the link by the rules for it is passed
    /// over (RFC 3810 section 6.2).
    pub fn received(&mut self, ip: &Ipv6Packet, message: &[u8], now: u64) {
        let Some(fixed) = message.first_chunk::<V1>() else { return };
        let from_link = ipv6::is_link_local(&ip.src) || fixed[0] == REPORT && ip.src == UNSPECIFIED;
        if !self.on || !from_link || ip.marks.hop_limit != 1 || !ip.alerts_routers() {
            return;
        }
        let addr: Addr = core::array::from_fn(|n| fixed[icmpv6::MESSAGE_HEADER + n]);
        let code = u16::from_be_bytes([fixed[4], fixed[5]]);
        if fixed[0] == REPORT {
            // Another host spoke for the group (RFC 2710 section 4).
            if self.speaks_v1(now) {
                if let Some(group) = self.find(&addr).filter(|group| group.joined()) {
                    (group.answer_at, group.change_at, group.left, group.last) = (FOREVER, FOREVER, 0, false);
                }
            }
            return;
        }
        let mut sources: &[Addr] = &[];
        let longest = if message.len() == V1 {
            if !self.speaks_v1(now) {
                self.cancel();
            }
            let longest = u64::from(code);
            self.old_until = now + u64::from(ROBUSTNESS) * QUERY_INTERVAL_MS + longest;
            longest
        } else if let Some((fixed, rest)) = message.split_first_chunk::<V2_QUERY>() {
            let named = u16::from_be_bytes([fixed[V1 + 2], fixed[V1 + 3]]);
            let Some(named) = rest.as_chunks().0.get(..usize::from(named)) else { return };
            sources = named;
            // The querier's Robustness Variable, which it leaves out as 0.
            let told = fixed[V1] & 7;
            self.robustness = if told == 0 { ROBUSTNESS } else { told };
            longest_delay_ms(code)
        } else {
            return;
        };
        let general = addr == UNSPECIFIED;
        let one = self.speaks_v1(now);
        let mut at = now + self.delay(longest);
        if !general && !one {
            if !sources.is_empty() {
                return self.ask(&addr, sources, at);
            }
            // The answer for the whole group is also the one for its sources.
            at = self.forget_asked(&addr).min(at);
        }
        for slot in 0..GROUPS {
            let Some(mut group) = self.groups[slot].filter(|group| group.joined() && group.told()) else { continue };
            if general || group.addr == addr {
                // One answer tells of all groups in version 2, and each group
                // has its own in version 1.
                group.answer_at = group.answer_at.min(at);
                self.groups[slot] = Some(group);
                if one {
                    at = now + self.delay(longest);
                }
            }
        }
    }

    /// Answer for `sources` of the group `addr` at `at`, unless an answer for
    /// all of it comes sooner (RFC 3810 section 6.2).
    fn ask(&mut self, addr: &Addr, sources: &[Addr], at: u64) {
        let Some(group) = self.find(addr).filter(|group| group.joined() && group.told()) else { return };
        if group.answer_at <= at {
            return;
        }
        let of_it = |asked: &Asked| asked.group == *addr;
        let at = self.asked.iter().flatten().filter(|asked| of_it(asked)).map(|asked| asked.at).fold(at, u64::min);
        self.asked.iter_mut().flatten().filter(|asked| of_it(asked)).for_each(|asked| asked.at = at);
        for source in sources {
            if self.asked.iter().flatten().any(|asked| of_it(asked) && asked.source == *source) {
                continue;
            }
            if let Some(free) = self.asked.iter_mut().find(|slot| slot.is_none()) {
                *free = Some(Asked { group: *addr, source: *source, at });
                continue;
            }
            // Without room, all of the group.
            self.forget_asked(addr);
            if let Some(group) = self.find(addr) {
                group.answer_at = at;
            }
            return;
        }
    }

    /// Answer for no sources of `addr` by themselves. Returns when that was due.
    fn forget_asked(&mut self, addr: &Addr) -> u64 {
        let of_it = self.asked.iter_mut().filter(|slot| slot.is_some_and(|asked| asked.group == *addr));
        of_it.filter_map(Option::take).map(|asked| asked.at).min().unwrap_or(FOREVER)
    }

    /// The next message due at `now`, from `src`: `::` until the link-local
    /// address is there.
    pub fn poll(&mut self, src: &Addr, now: u64) -> Option<Message> {
        if !self.on {
            return None;
        }
        let one = self.speaks_v1(now);
        if self.groups.iter().flatten().all(|group| group.due() > now) {
            return self.poll_asked(now).map(|message| message.seal(src));
        }
        let again = now + 1 + self.delay(if one { UNSOLICITED_V1_MS } else { UNSOLICITED_MS } - 1);
        let message = if one { self.poll_v1(now, again) } else { self.poll_v2(now, again) };
        self.drop_gone();
        message.map(|message| message.seal(src))
    }

    /// A Report of the first group due, or a Done.
    fn poll_v1(&mut self, now: u64, again: u64) -> Option<Message> {
        let group = self.groups.iter_mut().flatten().find(|group| group.due() <= now)?;
        let joined = group.joined();
        if group.change_at <= now {
            // It leaves once.
            group.left = if joined { group.left - 1 } else { 0 };
            group.change_at = if group.left == 0 { FOREVER } else { again };
        }
        group.answer_at = FOREVER;
        let mut message = if joined { Message::new(REPORT, group.addr) } else { Message::new(DONE, ipv6::ALL_ROUTERS) };
        message.put(&group.addr);
        // Another host that reported the group last is still in it.
        let speaks = joined || group.last;
        group.last = joined;
        speaks.then_some(message)
    }

    /// A report of the groups due, as many as fit.
    fn poll_v2(&mut self, now: u64, again: u64) -> Option<Message> {
        let mut message = Message::new(REPORT_V2, V2_ROUTERS);
        let mut count = 0u16;
        for group in self.groups.iter_mut().flatten().filter(|group| group.due() <= now).take(RECORDS) {
            let kind = match (group.change_at <= now, group.joined()) {
                (false, _) => IS_EXCLUDE,
                (true, true) => TO_EXCLUDE,
                (true, false) => TO_INCLUDE,
            };
            if group.change_at <= now {
                group.left -= 1;
                group.change_at = if group.left == 0 { FOREVER } else { again };
            }
            // A change answers a query too.
            (group.answer_at, group.last) = (FOREVER, true);
            message.put(&[kind, 0, 0, 0]);
            message.put(&group.addr);
            count += 1;
        }
        let at = Message::START + icmpv6::MESSAGE_HEADER - 2;
        message.bytes[at..at + 2].copy_from_slice(&count.to_be_bytes());
        Some(message)
    }

    /// A report of the sources due of one group, as many as fit.
    fn poll_asked(&mut self, now: u64) -> Option<Message> {
        let group = self.asked.iter().flatten().find(|asked| asked.at <= now)?.group;
        let of_it = |slot: &&mut Option<Asked>| slot.is_some_and(|asked| asked.group == group);
        let count = self.asked.iter_mut().filter(of_it).count().min(SOURCES);
        let mut message = Message::new(REPORT_V2, V2_ROUTERS);
        // One record, behind the header.
        message.bytes[Message::START + icmpv6::MESSAGE_HEADER - 1] = 1;
        message.put(&[IS_INCLUDE, 0, 0, count as u8]);
        message.put(&group);
        let sources = self.asked.iter_mut().filter(of_it).take(SOURCES).filter_map(Option::take);
        sources.for_each(|asked| message.put(&asked.source));
        Some(message)
    }

    /// When `poll` next has something to send.
    pub fn next_due(&self) -> Option<u64> {
        let groups = self.groups.iter().flatten().map(Group::due);
        let due = groups.chain(self.asked.iter().flatten().map(|asked| asked.at)).min();
        due.filter(|&at| self.on && at != FOREVER)
    }
}
