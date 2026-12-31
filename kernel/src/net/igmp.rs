//! The IPv4 groups this host's sockets are in, by interface, and what the
//! routers and switches at each port of a network card are told of its groups: IGMP
//! version 3 (RFC 3376), and version 2 (RFC 2236) or 1 (RFC 1112) while a querier on
//! the link speaks only that. `mld.rs` is IPv6's.
//!
//! A socket here takes a group from any source, so a report has a group whole
//! or not at all. A query about some sources of a group is answered for all of
//! it, which includes them.
//!
//! `HOST` is held only to read or change the list. `kndiscd` sends what is due
//! (`inet6::run_due`). Lock order: a socket's list, then this one.

use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write;
use core::sync::atomic::{AtomicUsize, Ordering};

use super::interface::{Link, Names, MAX_PORTS};
use super::ip_options::Options;
use super::ipv4::{internet_checksum, Fields, Ipv4Packet};
use super::{config_rows, nd_timer, pmtu};
use crate::sync::IrqSpinLock;
use crate::syscall::errno::{ENOBUFS, ENOMEM};

pub const PROTOCOL_IGMP: u8 = 2;

type Address = [u8; 4];

/// Each host of a link is in it, always, and says so to nobody.
const ALL_HOSTS: Address = [224, 0, 0, 1];
const ALL_ROUTERS: Address = [224, 0, 0, 2];
/// The routers that speak version 3 (RFC 3376 section 4.2.14).
const V3_ROUTERS: Address = [224, 0, 0, 22];

// The messages (RFC 3376 section 4), and its records' types (section 4.2.12).
const QUERY: u8 = 0x11;
const REPORT_V1: u8 = 0x12;
const REPORT_V2: u8 = 0x16;
const LEAVE_V2: u8 = 0x17;
const REPORT_V3: u8 = 0x22;
const IS_EXCLUDE: u8 = 2;
const TO_INCLUDE: u8 = 3;
const TO_EXCLUDE: u8 = 4;

/// The groups of all sockets, and the records of one report.
const GROUPS: usize = 256;
const RECORDS: usize = 64;

// RFC 3376 section 8, in milliseconds.
const ROBUSTNESS: u8 = 2;
const UNSOLICITED_MS: u64 = 1_000;
const OLD_QUERIER_MS: u64 = 2 * 125_000 + 10_000;
const NEVER: u64 = u64::MAX;

struct Group {
    link: Link,
    addr: Address,
    sockets: u32,
    /// The reports of its coming or going still to be sent, and when the next
    /// one is.
    left: u8,
    change_at: u64,
    /// When a query is answered.
    answer_at: u64,
}

impl Group {
    fn due(&self) -> u64 {
        self.change_at.min(self.answer_at)
    }
}

struct Host {
    groups: Vec<Group>,
    /// The version of a querier at each port that speaks no newer one, and until
    /// when it counts.
    old: [Option<(u8, u64)>; MAX_PORTS],
}

static HOST: IrqSpinLock<Host> = IrqSpinLock::new(Host { groups: Vec::new(), old: [None; MAX_PORTS] });
/// How many groups sockets are in on each port, whose device then has to pass
/// frames to groups.
static ON_PORT: [AtomicUsize; MAX_PORTS] = [const { AtomicUsize::new(0) }; MAX_PORTS];

/// A message to send.
struct Message {
    link: Link,
    to: Address,
    bytes: Vec<u8>,
}

/// The Ethernet address of a group (RFC 1112 section 6.4).
pub fn group_mac([_, b, c, d]: Address) -> [u8; 6] {
    [0x01, 0x00, 0x5e, b & 0x7f, c, d]
}

/// Whether a socket is in a group on the port `link`.
pub fn on(link: Link) -> bool {
    link.port().and_then(|port| ON_PORT.get(port)).is_some_and(|count| count.load(Ordering::Acquire) != 0)
}

/// Whether the port `link` takes frames to `mac` for a group.
pub fn listens(link: Link, mac: &[u8; 6]) -> bool {
    *mac == group_mac(ALL_HOSTS)
        || on(link)
            && mac[..3] == [0x01, 0x00, 0x5e]
            && HOST.lock().groups.iter().any(|group| {
                group.link == link && group.sockets != 0 && group_mac(group.addr) == *mac
            })
}

/// Whether this host is in the group `addr` on `link`.
pub fn joined(link: Link, addr: Address) -> bool {
    addr == ALL_HOSTS
        || HOST.lock().groups.iter().any(|group| (group.link, group.addr) == (link, addr) && group.sockets != 0)
}

fn now_ms() -> u64 {
    super::monotonic_ns() / 1_000_000
}

/// A delay from 1 up to `most`.
fn delay(most: u64) -> u64 {
    1 + crate::random::next_u64() % most.max(1)
}

/// One more socket is in `addr` on `link`, or one less. The socket's list is held
/// meanwhile, and `tell` has the device and the routers know of it afterward.
pub fn join(link: Link, addr: Address) -> Result<(), i32> {
    let mut host = HOST.lock();
    let at = host.groups.iter().position(|group| (group.link, group.addr) == (link, addr));
    let at = match at {
        Some(at) => at,
        None if host.groups.len() >= GROUPS => return Err(ENOBUFS),
        None => {
            host.groups.try_reserve(1).map_err(|_| ENOBUFS)?;
            host.groups.push(Group { link, addr, sockets: 0, left: 0, change_at: NEVER, answer_at: NEVER });
            host.groups.len() - 1
        }
    };
    let group = &mut host.groups[at];
    group.sockets += 1;
    if group.sockets == 1 {
        group.changed();
    }
    host.count();
    Ok(())
}

pub fn leave(link: Link, addr: Address) {
    let mut host = HOST.lock();
    let found = host.groups.iter_mut().find(|group| (group.link, group.addr) == (link, addr));
    let Some(group) = found.filter(|group| group.sockets != 0) else { return };
    group.sockets -= 1;
    if group.sockets == 0 {
        group.changed();
    }
    host.drop_gone();
    host.count();
}

/// The port `link` runs again: tell its routers of each group once more.
pub fn restate(link: Link) {
    let mut host = HOST.lock();
    host.groups.iter_mut().filter(|group| group.link == link && group.sockets != 0).for_each(Group::changed);
    drop(host);
    nd_timer::note(run_due());
}

/// The groups changed. In thread context, as sending is.
pub fn tell() {
    super::apply_multicast_filter();
    nd_timer::note(run_due());
}

impl Group {
    /// Report from now on that it came or went. No router is at `lo`.
    fn changed(&mut self) {
        if self.link.is_port() && self.addr != ALL_HOSTS {
            (self.left, self.change_at, self.answer_at) = (ROBUSTNESS, now_ms(), NEVER);
        }
    }
}

impl Host {
    fn drop_gone(&mut self) {
        self.groups.retain(|group| group.sockets != 0 || group.left != 0);
    }

    fn count(&self) {
        for (port, count) in ON_PORT.iter().enumerate() {
            let here = |group: &&Group| group.link.port() == Some(port) && group.sockets != 0;
            count.store(self.groups.iter().filter(here).count(), Ordering::Release);
        }
    }

    /// The version to speak on `link` at `now`.
    fn version(&mut self, link: Link, now: u64) -> u8 {
        let Some(old) = link.port().and_then(|port| self.old.get_mut(port)) else { return 3 };
        *old = old.filter(|(_, until)| now < *until);
        old.map_or(3, |(version, _)| version)
    }

    /// The next message that is due, if there is memory for it. A report lost
    /// for want of that is made up for by the next one.
    fn poll(&mut self, now: u64) -> Option<Message> {
        while let Some(link) = self.groups.iter().find(|group| group.due() <= now).map(|group| group.link) {
            let message = match self.version(link, now) {
                3 => self.report_v3(link, now),
                version => self.report_one(link, now, version),
            };
            self.drop_gone();
            if message.is_some() {
                return message;
            }
        }
        None
    }

    fn report_v3(&mut self, link: Link, now: u64) -> Option<Message> {
        let mut bytes = Vec::new();
        let room = bytes.try_reserve_exact(8 + 8 * RECORDS).is_ok();
        let mut put = |part: &[u8]| {
            if room {
                bytes.extend_from_slice(part);
            }
        };
        put(&[REPORT_V3, 0, 0, 0, 0, 0, 0, 0]);
        let mut count = 0;
        let due = self.groups.iter_mut().filter(|group| group.link == link && group.due() <= now);
        for group in due.take(RECORDS) {
            let kind = match (group.change_at <= now, group.sockets != 0) {
                (false, _) => IS_EXCLUDE,
                (true, true) => TO_EXCLUDE,
                (true, false) => TO_INCLUDE,
            };
            group.sent(now);
            put(&[kind, 0, 0, 0]);
            put(&group.addr);
            count += 1;
        }
        *bytes.get_mut(7)? = count;
        Some(Message { link, to: V3_ROUTERS, bytes })
    }

    fn report_one(&mut self, link: Link, now: u64, version: u8) -> Option<Message> {
        let group = self.groups.iter_mut().find(|group| group.link == link && group.due() <= now)?;
        let joined = group.sockets != 0;
        group.sent(now);
        if !joined {
            // It leaves once, and version 1 has no message for that.
            group.left = 0;
        }
        let (kind, to) = match (version, joined) {
            (1, true) => (REPORT_V1, group.addr),
            (1, false) => return None,
            (_, true) => (REPORT_V2, group.addr),
            (_, false) => (LEAVE_V2, ALL_ROUTERS),
        };
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(8).ok()?;
        bytes.extend_from_slice(&[kind, 0, 0, 0]);
        bytes.extend_from_slice(&group.addr);
        Some(Message { link, to, bytes })
    }

    /// Answer the query `message`, which came by the port `link` (RFC 3376 sections
    /// 4.1 and 5.2).
    fn asked(&mut self, link: Link, message: &[u8], now: u64) {
        let Some(old) = link.port().and_then(|port| self.old.get_mut(port)) else { return };
        let (code, about) = (u64::from(message[1]), &message[4..8]);
        let longest = if message.len() >= 12 {
            // A long time is a mantissa and an exponent.
            100 * if code < 0x80 { code } else { (code & 0xf | 0x10) << ((code >> 4 & 7) + 3) }
        } else {
            let version = if code == 0 { 1 } else { 2 };
            let version = old.map_or(version, |(old, _)| version.min(old));
            *old = Some((version, now + OLD_QUERIER_MS));
            if code == 0 { 10_000 } else { 100 * code }
        };
        let all = about == [0; 4];
        let told = self.groups.iter_mut().filter(|group| {
            group.link == link && group.sockets != 0 && group.addr != ALL_HOSTS
        });
        let at = now + delay(longest);
        for group in told.filter(|group| all || group.addr == about) {
            group.answer_at = group.answer_at.min(at);
        }
    }
}

impl Group {
    fn sent(&mut self, now: u64) {
        if self.change_at <= now {
            self.left -= 1;
            self.change_at = if self.left == 0 { NEVER } else { now + delay(UNSOLICITED_MS) };
        }
        // A change answers a query too.
        self.answer_at = NEVER;
    }
}

/// Take `ip`, an IGMP message.
pub fn received(ip: &Ipv4Packet) {
    let message = ip.payload;
    if !ip.link.is_port() || message.len() < 8 || internet_checksum(message) != 0 || message[0] != QUERY {
        return;
    }
    let due = {
        let mut host = HOST.lock();
        host.asked(ip.link, message, now_ms());
        host.groups.iter().map(Group::due).min()
    };
    nd_timer::note(due.filter(|&due| due != NEVER));
}

/// Send what is due. Returns when there is more.
pub fn run_due() -> Option<u64> {
    loop {
        let next = {
            let mut host = HOST.lock();
            match host.poll(now_ms()) {
                Some(message) => Ok(message),
                None => Err(host.groups.iter().map(Group::due).min().filter(|&due| due != NEVER)),
            }
        };
        let Message { link, to, mut bytes } = match next {
            Ok(message) => message,
            Err(due) => return due,
        };
        let checksum = internet_checksum(&bytes);
        bytes[2..4].copy_from_slice(&checksum.to_be_bytes());
        // To the link alone, for each router on it to look at (RFC 2113), with
        // the precedence of network control.
        let alert = Options::ROUTER_ALERT;
        let fields =
            Fields { ttl: 1, tos: 0xc0, options: &alert, wish: link.into(), loops: false, seen: None, foreign: false };
        // It is not from another port's address: RFC 3376 section 4.2.13 has 0.0.0.0 for
        // a port without one, before its lease too. Without a way out it is lost, as on a
        // wire.
        let from = super::config().address_on(link).unwrap_or_default();
        let _ = super::ip_output_as(from, to, PROTOCOL_IGMP, fields, &bytes, pmtu::PROBE);
    }
}

/// Give `each` the groups with how many sockets are in each, the newest first
/// and behind them the one of all hosts.
pub fn groups(link: Link) -> Result<Vec<(Address, u32)>, i32> {
    let mut list = Vec::new();
    // The lock masks interrupts, so memory for the list comes first.
    list.try_reserve_exact(GROUPS + 1).map_err(|_| ENOMEM)?;
    let host = HOST.lock();
    let here = host.groups.iter().rev().filter(|group| group.link == link && group.sockets != 0);
    list.extend(here.map(|group| (group.addr, group.sockets)));
    if !list.iter().any(|(addr, _)| *addr == ALL_HOSTS) {
        list.push((ALL_HOSTS, 1));
    }
    Ok(list)
}

/// /proc/net/igmp, with the links in `links` that are up.
pub fn proc_net_igmp(names: &Names, links: impl Iterator<Item = Link>) -> Result<String, i32> {
    let mut text = String::new();
    text.try_reserve(config_rows::IGMP.len()).map_err(|_| ENOMEM)?;
    text.push_str(config_rows::IGMP);
    for link in links {
        let groups = groups(link)?;
        text.try_reserve(64 + 48 * groups.len()).map_err(|_| ENOMEM)?;
        let version = HOST.lock().version(link, now_ms());
        let _ = writeln!(text, "{}\t{:<10}: {:5}      V{version}", link.index(), names.text(link), groups.len());
        for (addr, users) in groups {
            let _ = writeln!(text, "\t\t\t\t{:08X} {users:5} 0:00000000\t\t0", u32::from_le_bytes(addr));
        }
    }
    Ok(text)
}
