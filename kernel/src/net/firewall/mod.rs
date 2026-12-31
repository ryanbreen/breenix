//! The packet filter, which programs set with nftables' messages (nft(8)).
//!
//! Every IP packet that comes passes `arrives`, and one to this host then
//! `admits4` or `admits6` before anything takes it. One to another host passes
//! `crosses`, and one from this host `lets_out4` or `lets_out6` before it is on
//! its way, whoever made it. docs/networking.md names what does not. Without
//! rules that is one look at `ACTIVE`.
//!
//! A packet that is translated changes on the way, in a copy. Its destination
//! does before its way is chosen, and its source at the end. What leaves this
//! host is not changed under those who send it: `lets_out4` says that the packet
//! may be translated, and it goes by `departs` and `leaves`, whole.
//!
//! `nfnetlink.rs` reads the messages, `ruleset.rs`, `expr.rs`, and `set.rs` check
//! what they say and hold it, `run.rs` runs it for a packet, `track.rs` knows
//! the connections, and `nat.rs` rewrites packets. None of those know the rest of
//! the kernel. A new ruleset is put in place whole (`snapshot.rs`), and packets
//! take no lock for it.

mod expr;
mod log;
mod nat;
mod nfnetlink;
mod reject;
mod ruleset;
mod run;
mod set;
mod snapshot;
mod track;
mod track_tcp;
mod wire;

use alloc::sync::Arc;
use alloc::vec::Vec;
use core::cell::RefCell;
use core::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

pub use nfnetlink::{Dump, Reply};
pub use track::{Seen, MOST as CONNECTIONS};

use super::interface::Link;
use super::ipv4::{self, Ipv4Packet};
use super::ipv6::{self, Ipv6Packet};
use super::netlink::Options;
use crate::process::privilege::{require, Operation};
use crate::sync::{IrqSpinLock, SleepLock};
use crate::syscall::errno::ENOMEM;
use crate::task::scheduler::{on_this_cpu, MAX_CPUS};
use expr::{Log, Translates, NAT_ANY_PORT, NAT_PERSISTENT};
use nat::Side;
use nfnetlink::Asker;
use ruleset::{Hook, Ruleset};
use run::{Around, Choice, Device, Outcome, Packet, To};
use track::{Birth, Ports, Trip};

/// What packets must stop for. 0 without rules.
static ACTIVE: AtomicU32 = AtomicU32::new(0);
/// Rules see what comes at all, what is for this host, what is for another one,
/// what this host sends, and what leaves at all.
const PREROUTING: u32 = 1;
const INPUT: u32 = 2;
const FORWARD: u32 = 4;
const OUTPUT: u32 = 8;
const POSTROUTING: u32 = 16;
const HOOKS: u32 = 31;
/// They ask for what `Expr::asks` tells of.
const ASKS: u32 = 32;
/// They ask for a packet's connection, so that it is to be whole.
const TRACKS: u32 = 64;
/// They translate.
const TRANSLATES: u32 = 128;
/// This host forwards IPv4, or IPv6. That is not of the rules.
const FORWARDS4: u32 = 256;
const FORWARDS6: u32 = 512;
/// The bits above are how many bytes of a TCP segment's packet they read at most.
const READS: u32 = 10;

static CURRENT: snapshot::Snapshot<Active, MAX_CPUS> = snapshot::Snapshot::new();

/// The sockets that are told of changes.
static LISTENERS: AtomicUsize = AtomicUsize::new(0);

struct Active {
    rules: Arc<Ruleset>,
    /// The connections, when a rule asks for them.
    table: Option<Arc<track::Table>>,
}

/// The rules as programs see them.
struct Model {
    rules: RefCell<Arc<Ruleset>>,
    /// Kept once there is one, so that a ruleset that is loaded again still knows
    /// the connections.
    table: RefCell<Option<Arc<track::Table>>>,
}

fn model() -> &'static SleepLock<Option<Model>> {
    static MODEL: spin::Once<SleepLock<Option<Model>>> = spin::Once::new();
    MODEL.call_once(|| SleepLock::new(None))
}

/// What the rules have already said of a packet on its way through this host.
#[derive(Clone, Copy, Debug, Default)]
pub struct Pass {
    /// Its connection, as it was when it went out.
    seen: Option<Seen>,
    /// It is let in. A packet can be offered to its protocol more than once.
    admitted: bool,
    /// It came by `lo`, though it is to an address of another interface.
    over_loopback: bool,
    /// It has passed `arrives`.
    arrived: bool,
    /// It came in fragments, the longest of which had this many bytes.
    pub joined: Option<u16>,
}

impl Pass {
    /// The packet is put together from fragments.
    pub fn joined(self, longest: usize) -> Self {
        Self { joined: Some(longest as u16), ..self }
    }

    /// What rules are to know of an error about the packet, or of a reset.
    pub fn answer(&self) -> Option<Seen> {
        self.seen.map(reject::answers)
    }

    /// The packet goes by `lo`.
    pub fn looped(self) -> Self {
        Self { over_loopback: true, ..self }
    }
}

/// Why a packet does not go out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stopped {
    /// A rule says so.
    Filtered,
    /// The rules read more of it than is in one piece.
    Scattered,
    /// No rule has seen it, because it may be translated.
    Changes,
}

/// What a packet has with it on its way through this host, besides its `Pass`.
#[derive(Default)]
pub struct Journey<'a> {
    trip: Trip,
    /// The packet as it came, once it is another one.
    came: Option<&'a [u8]>,
}

impl<'a> Journey<'a> {
    /// The packet as it came, when it is `now`.
    pub fn came<'b>(&self, now: &'b [u8]) -> &'b [u8]
    where
        'a: 'b,
    {
        self.came.unwrap_or(now)
    }
}

/// What the rules have a packet do.
#[derive(Debug, PartialEq, Eq)]
pub enum Goes {
    On,
    /// As this one.
    As(Vec<u8>),
    Nowhere,
}

/// The calling thread, which sends by the socket with this port and these options,
/// and is `busy` with a list.
pub fn asker(port: u32, options: Options, busy: bool) -> Asker {
    let row = crate::task::scheduler::current_thread_id().and_then(|tid| {
        let guard = crate::process::manager();
        let (pid, row) = guard.as_ref()?.find_process_by_thread(tid)?;
        Some((row.thread_group_id.unwrap_or(pid.as_u64()) as u32, *row.comm.padded()))
    });
    let (pid, name) = row.unwrap_or_default();
    let may = require(Operation::NetAdmin).is_ok();
    Asker { port, pid, name, cap_ack: options.cap_ack, ext_ack: options.ext_ack, may, busy }
}

/// Carry out the messages in `data`. `tell` gives those who listen what has
/// changed, in the order of the changes. Thread context.
pub fn answer(
    data: &[u8],
    asker: &Asker,
    tell: impl FnOnce(Result<Vec<Vec<u8>>, i32>),
) -> Result<Reply, i32> {
    let mut model = model().lock();
    if model.is_none() {
        let rules = Arc::try_new(Ruleset::default()).map_err(|_| ENOMEM)?;
        *model = Some(Model { rules: RefCell::new(rules), table: RefCell::new(None) });
    }
    let mut reply = nfnetlink::answer(data, asker, model.as_ref().ok_or(ENOMEM)?)?;
    if let Some(told) = reply.told.take() {
        tell(told);
    }
    Ok(reply)
}

/// How many connections are known now. Thread context.
pub fn connections() -> usize {
    let model = model().lock();
    model.as_ref().and_then(|model| model.table.borrow().as_ref().map(|table| table.count(now_ms()))).unwrap_or(0)
}

/// One more socket listens for changes, or one less.
pub fn listen() {
    LISTENERS.fetch_add(1, Ordering::AcqRel);
}

pub fn unlisten() {
    LISTENERS.fetch_sub(1, Ordering::AcqRel);
}

/// The time of elements and connections, in milliseconds.
pub fn now_ms() -> u64 {
    super::monotonic_ns() / 1_000_000
}

impl nfnetlink::Holder for Model {
    fn current(&self) -> Arc<Ruleset> {
        self.rules.borrow().clone()
    }

    fn put(&self, next: Ruleset) -> Result<(), i32> {
        let mut table = self.table.borrow_mut();
        if next.tracks && table.is_none() {
            let mut key = [0; 16];
            crate::random::fill(&mut key);
            *table = Some(Arc::try_new(track::Table::new(key)?).map_err(|_| ENOMEM)?);
        }
        let is = |on: bool, bit: u32| if on { bit } else { 0 };
        let has = |hook, tracks: bool, bit| {
            is(tracks || !next.starts(hook, false).is_empty() || !next.starts(hook, true).is_empty(), bit)
        };
        // A connection is known by its packets of both ways, and once they leave.
        let mut active = has(Hook::Prerouting, next.translates, PREROUTING)
            | has(Hook::Input, next.tracks, INPUT)
            | has(Hook::Forward, next.tracks, FORWARD)
            | has(Hook::Output, next.tracks, OUTPUT)
            | has(Hook::Postrouting, next.tracks, POSTROUTING)
            | is(next.asks, ASKS)
            | is(next.tracks, TRACKS)
            | is(next.translates, TRANSLATES);
        let next = Arc::try_new(next).map_err(|_| ENOMEM)?;
        let mut snapshot = None;
        if active & HOOKS != 0 {
            // IPv6's header is the longest that TCP is taken from the device's
            // buffers behind, and TCP's own has 60 bytes at most.
            let reads = next.reach[0].max(ipv6::HEADER_SIZE + next.reach[1].max(60));
            active |= (reads as u32).min(u32::MAX >> READS) << READS;
            let table = table.clone().filter(|_| next.tracks);
            snapshot = Some(Arc::try_new(Active { rules: next.clone(), table }).map_err(|_| ENOMEM)?);
        } else {
            active = 0;
        }
        // Nothing fails from here on. Until the new rules are there, packets stop
        // for what either ones ask.
        let settings = |now: u32| now & (FORWARDS4 | FORWARDS6);
        change(|before| {
            let reads = (before >> READS).max(active >> READS) << READS;
            reads | (before | active) & ((1 << READS) - 1)
        });
        drop(CURRENT.replace(snapshot, &core::hint::spin_loop));
        change(|now| active | settings(now));
        *self.rules.borrow_mut() = next;
        Ok(())
    }

    fn now(&self) -> u64 {
        now_ms()
    }

    fn is_heard(&self) -> bool {
        LISTENERS.load(Ordering::Acquire) != 0
    }
}

fn change(f: impl Fn(u32) -> u32) {
    let _ = ACTIVE.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |now| Some(f(now)));
}

/// This host forwards packets of IPv4, or IPv6 with `v6`, or does not.
pub fn set_forwards(v6: bool, on: bool) {
    let bit = if v6 { FORWARDS6 } else { FORWARDS4 };
    change(|now| if on { now | bit } else { now & !bit });
}

/// Whether a TCP segment's packet of `len` bytes can go to TCP in its pieces:
/// rules have what they need of it in the `there` bytes of the first piece, and
/// it is this host's `own`.
#[cfg(target_arch = "aarch64")]
#[inline]
pub fn reads(there: usize, len: usize, own: impl FnOnce() -> bool) -> bool {
    let active = ACTIVE.load(Ordering::Relaxed);
    active & PREROUTING == 0
        && (there >= len
            || there >= (active >> READS) as usize && (active & (FORWARDS4 | FORWARDS6) == 0 || own()))
}

/// Whether rules see what goes out.
#[inline]
pub fn sees_output() -> bool {
    ACTIVE.load(Ordering::Relaxed) & (OUTPUT | POSTROUTING) != 0
}

/// Whether rules see what comes, before its way is chosen.
#[inline]
pub fn sees_arrivals(pass: &Pass) -> bool {
    ACTIVE.load(Ordering::Relaxed) & PREROUTING != 0 && !pass.arrived
}

/// Whether this host sends packets of IPv4 on, or of IPv6 with `v6`.
pub fn forwards(v6: bool) -> bool {
    ACTIVE.load(Ordering::Relaxed) & if v6 { FORWARDS6 } else { FORWARDS4 } != 0
}

/// Whether rules see what is forwarded.
pub fn sees_crossings() -> bool {
    ACTIVE.load(Ordering::Relaxed) & (FORWARD | POSTROUTING) != 0
}

/// Whether rules ask for connections, so that a packet's fragments are put
/// together before they see it.
pub fn joins() -> bool {
    ACTIVE.load(Ordering::Relaxed) & TRACKS != 0
}

/// What the rules say, for the way that a packet goes.
enum Said {
    Accept,
    Drop,
    Reject(expr::Reject),
    Scattered,
    Changes,
}

/// A packet that may get a copy to be changed in.
enum Bytes<'a> {
    Here(&'a [u8]),
    Own(Vec<u8>),
}

impl Bytes<'_> {
    fn get(&self) -> &[u8] {
        match self {
            Self::Here(bytes) => bytes,
            Self::Own(bytes) => bytes,
        }
    }

    fn goes(self) -> Goes {
        match self {
            Self::Here(_) => Goes::On,
            Self::Own(new) => Goes::As(new),
        }
    }

    /// The copy. None without memory for it.
    fn own(&mut self) -> Option<&mut [u8]> {
        if let Self::Here(bytes) = self {
            let mut copy = Vec::new();
            copy.try_reserve_exact(bytes.len()).ok()?;
            copy.extend_from_slice(bytes);
            *self = Self::Own(copy);
        }
        match self {
            Self::Own(bytes) => Some(bytes),
            Self::Here(_) => None,
        }
    }
}

/// Where a packet is on its way.
#[derive(Clone, Copy)]
struct Stage {
    hook: Hook,
    v6: bool,
    input: Option<Link>,
    output: Option<Link>,
}
/// An interface as rules see it, with its name when they ask for that.
fn device(link: Link, names: Option<&super::interface::Names>) -> Device {
    Device {
        index: link.index() as u32,
        name: names.map_or([0; 16], |names| *names.get(link)),
        kind: match link {
            Link::Loopback => Device::LOOPBACK,
            Link::Ethernet(_) => Device::ETHERNET,
            Link::Tunnel(_) if super::link_mac(link).is_some() => Device::ETHERNET,
            Link::Tunnel(_) => super::link_layer::ARPHRD_NONE,
        },
    }
}

fn whom(packet: &Packet) -> To {
    let group = match (packet.v6, packet.bytes::<4>(16)) {
        (true, _) => packet.bytes(24) == Some([0xff]),
        (false, Some(to)) if super::is_broadcast_addr(to) => return To::Broadcast,
        (false, to) => to.is_some_and(ipv4::is_multicast),
    };
    if group { To::Multicast } else { To::Host }
}

/// Whether all that `rules` can ask of `packet` is there. TCP's header is
/// needed whole.
fn is_enough(rules: &Ruleset, packet: &Packet) -> bool {
    let there = packet.there();
    there >= packet.len as usize
        || packet.transport.is_some_and(|(_, at)| {
            let header = packet.bytes(at + 12).map_or(usize::MAX - at, |[words]: [u8; 1]| usize::from(words >> 4) * 4);
            there >= rules.reach[0].max(at + rules.reach[1].max(header))
        })
}

impl Stage {
    /// The packet of `len` bytes of which `head` is there, with what the rules ask
    /// about it from outside of it.
    fn described<'a>(&self, head: &'a [u8], len: usize) -> Packet<'a> {
        let asks = ACTIVE.load(Ordering::Relaxed) & ASKS != 0;
        let names = asks.then(super::control::names);
        let at = |link: Option<Link>| link.map_or(Device::default(), |link| device(link, names.as_ref()));
        let (input, output) = (at(self.input), at(self.output));
        let v6 = self.v6;
        let mut packet =
            Packet { v6, head, body: &[], transport: None, len: len as u32, input, output, to: To::Host };
        packet.transport = run::transport(v6, &|at, out| packet.load(at, out));
        if asks && self.input.is_some() {
            packet.to = whom(&packet);
        }
        packet
    }

    /// Run all that is at the hook for a packet of `len` bytes. With `turns` it is
    /// whole, and is translated. Without, one of this host's that may be stops here.
    fn go(&self, active: &Active, cpu: usize, bytes: &mut Bytes, len: usize, turns: bool, pass: &mut Pass, trip: &mut Trip) -> Said {
        let Active { rules, table } = active;
        let starts = rules.starts(self.hook, self.v6);
        let packet = self.described(bytes.get(), len);
        if !is_enough(rules, &packet) {
            return Said::Scattered;
        }
        // Whether this is the time to translate, and which end.
        let side = match self.hook {
            Hook::Prerouting | Hook::Output => Side::To,
            _ => Side::From,
        };
        let translates = rules.translates && self.hook != Hook::Forward && whom(&packet) == To::Host;
        if let Some(table) = table.as_ref().filter(|_| self.hook == Hook::Output && translates && !turns && pass.seen.is_none()) {
            if table.may_turn(&packet, now_ms()) {
                return Said::Changes;
            }
        }
        let ask = |starts: &[u32], packet: &Packet, seen: Option<Seen>, choice: &mut Option<Choice>| {
            let seen = seen.unwrap_or(Seen::NOTHING);
            let mut around =
                Around { seen, clock: &super::monotonic_ns, cpu: cpu as u32, log: &mut write_line, choice: None };
            let outcome = run::run(rules, self.hook, starts, packet, &mut around);
            *choice = around.choice;
            match outcome {
                Outcome::Accept => Ok(()),
                Outcome::Drop => Err(Said::Drop),
                Outcome::Reject(reject) => Err(Said::Reject(reject)),
            }
        };
        if let Err(said) = ask(starts.raw(), &packet, None, &mut None) {
            return said;
        }
        if let Some(table) = table.as_ref().filter(|_| pass.seen.is_none()) {
            let (seen, found) = table.look(&packet, now_ms());
            (pass.seen, *trip) = (Some(seen), found);
        }
        if let Err(said) = ask(starts.before(), &packet, pass.seen, &mut None) {
            return said;
        }
        let mut turn = None;
        if let Some(table) = table.as_ref().filter(|_| translates && turns) {
            if trip.birth.is_some() {
                let mut choice = None;
                if let Err(said) = ask(starts.nat(), &packet, pass.seen, &mut choice) {
                    return said;
                }
                let Some(birth) = &mut trip.birth else { return Said::Drop };
                if !self.translate(table, birth, side, choice) {
                    return Said::Drop;
                }
                (pass.seen, trip.turn) = (Some(birth.seen()), Some(birth.turn()));
            }
            turn = trip.turn.filter(|turn| turn.end(side).is_some());
        }
        let last = match turn {
            Some(turn) => {
                if bytes.own().and_then(|bytes| nat::rewrite(bytes, self.v6, side, &turn)).is_none() {
                    return Said::Drop;
                }
                ask(starts.after(), &self.described(bytes.get(), len), pass.seen, &mut None)
            }
            None => ask(starts.after(), &packet, pass.seen, &mut None),
        };
        if let Err(said) = last {
            return said;
        }
        // The connection is one now.
        if let (Hook::Input | Hook::Postrouting, Some(table)) = (self.hook, table) {
            if let Some(mut birth) = trip.birth.take() {
                if self.hook == Hook::Postrouting && self.input.is_some() {
                    birth.passes();
                }
                if !table.add(birth, now_ms()) {
                    return Said::Drop;
                }
            }
        }
        Said::Accept
    }

    /// Settle one end of what a new connection is translated to. False when that
    /// cannot be.
    fn translate(&self, table: &track::Table, birth: &mut Birth, side: Side, choice: Option<Choice>) -> bool {
        let random = &crate::random::next_u64;
        let addrs = choice.and_then(|choice| choice.addrs);
        let chosen = |birth: &Birth| {
            let persistent = choice.is_some_and(|choice| choice.flags & NAT_PERSISTENT != 0);
            addrs.map(|addrs| table.choose(birth, !self.v6, addrs, persistent))
        };
        let anew = choice.is_some_and(|choice| choice.flags & NAT_ANY_PORT != 0);
        if side == Side::To {
            let Some(choice) = choice else { return true };
            let (mut addr, mut port) = birth.way().to;
            if choice.what == Translates::Redirect {
                let Some(own) = self.own_address(addr, birth.way().from.0) else { return false };
                addr = own;
            }
            addr = chosen(birth).unwrap_or(addr);
            if let Some((first, last)) = choice.ports {
                if anew || !(first..=last).contains(&port) {
                    let count = u32::from(last - first) + 1;
                    port = first + (random() as u32 % count) as u16;
                }
            }
            birth.redirect((addr, port));
            return true;
        }
        let by_loopback = self.output == Some(Link::Loopback);
        if self.hook == Hook::Postrouting {
            birth.leaves(by_loopback);
        }
        match choice {
            Some(Choice { what: Translates::Masquerade, .. }) if !by_loopback => {
                let sweeps = table.sweeps();
                let Some(addr) = outside_address(self.v6, birth.to()) else { return false };
                birth.masquerade(addr, sweeps);
            }
            _ => {
                if let Some(addr) = chosen(birth) {
                    birth.disguise(addr);
                }
            }
        }
        let ports = Ports { range: choice.and_then(|choice| choice.ports), random: anew };
        table.settle(birth, ports, random, now_ms())
    }

    /// The address of this host that a packet is redirected to, which was from
    /// `from` and to `to`.
    fn own_address(&self, to: [u8; 16], from: [u8; 16]) -> Option<[u8; 16]> {
        match (self.hook, self.v6) {
            (Hook::Output, true) => Some(ipv6::LOOPBACK),
            (Hook::Output, false) => Some(v4([127, 0, 0, 1])),
            (_, true) if super::inet6::is_own(&to) => Some(to),
            (_, true) => super::inet6::source_to(&from, None),
            (_, false) => {
                let config = super::config();
                let addr = self.input.map_or(config.ip_addr, |input| config.address_on(input));
                Some(addr).filter(|addr| *addr != [0; 4]).map(v4)
            }
        }
    }
}

/// An address of IPv4 as `nat::End` has it.
fn v4(addr: [u8; 4]) -> [u8; 16] {
    let mut whole = [0; 16];
    whole[..4].copy_from_slice(&addr);
    whole
}

/// This host's address on the way to `to`.
fn outside_address(v6: bool, to: [u8; 16]) -> Option<[u8; 16]> {
    if v6 {
        return super::inet6::source_to(&to, None);
    }
    let [a, b, c, d, ..] = to;
    let config = super::config();
    config.route([a, b, c, d]).map(|hop| v4(hop.source)).filter(|addr| *addr != [0; 16])
}

/// This host's addresses may be others now, or an interface may be down: end the
/// connections that are masqueraded with an address that is not there any more.
/// Thread or softirq context, with no lock of `net` held.
pub fn readdressed() {
    type Own = ([Option<[u8; 4]>; super::interface::MAX_ADDRESSES], [Option<ipv6::Addr>; 2 * super::own6::ADDRESSES]);
    /// Those of the last time, for a rule that translates.
    static KNOWN: IrqSpinLock<Option<Own>> = IrqSpinLock::new(None);
    let now = {
        let mut known = KNOWN.lock();
        if ACTIVE.load(Ordering::Relaxed) & TRANSLATES == 0 {
            *known = None;
            return;
        }
        let mut now: Own = ([None; _], [None; _]);
        let config = super::config();
        now.0.iter_mut().zip(config.own_up()).for_each(|(slot, addr)| *slot = Some(addr));
        super::inet6::usable(&mut now.1);
        if *known == Some(now) {
            return;
        }
        *known = Some(now);
        now
    };
    let table = on_this_cpu(|cpu| CURRENT.read(cpu, |active| active.table.clone())).flatten();
    if let Some(table) = table {
        table.sweep(|is_v6, addr| {
            if is_v6 { now.1.contains(&Some(*addr)) } else { now.0.iter().flatten().any(|own| v4(*own) == *addr) }
        });
    }
}

/// Take a packet through some hooks.
fn travel(stages: &[Stage], bytes: &mut Bytes, len: usize, turns: bool, pass: &mut Pass, trip: &mut Trip) -> Said {
    let mut go = |cpu: usize, active: &Active| {
        for stage in stages {
            match stage.go(active, cpu, bytes, len, turns, pass, trip) {
                Said::Accept => {}
                said => return said,
            }
        }
        Said::Accept
    };
    // Whoever replaces the rules waits for this processor, so it goes on. Without
    // any, they were taken away just now.
    on_this_cpu(|cpu| CURRENT.read(cpu, |active| go(cpu, active))).unwrap_or(Said::Accept)
}

/// Tell the sender of `packet`, of `len` bytes, that it is rejected.
fn refuse(packet: &[u8], len: usize, v6: bool, link: Link, reject: expr::Reject, seen: Option<Seen>) {
    if v6 {
        if let Some(ip) = Ipv6Packet::parse_header(packet, link) {
            reject::answer6(&ip, reject, seen);
        }
    } else if let Some(ip) = Ipv4Packet::parse_prefix(packet, len) {
        reject::answer4(&Ipv4Packet { link, ..ip }, reject, seen);
    }
}

/// Write a line to the kernel's log. It is written later, by a thread, and with
/// too many at once the next ones are lost.
fn write_line(log: &Log, packet: &Packet, _hook: Hook) {
    use crate::log_notice::Record;
    static LINES: [Record; 16] = [const { Record::new() }; 16];
    LINES.iter().any(|line| line.post_again(format_args!("{}", log::Line { log, packet })));
}

/// Whether the rules let `ip` in, a whole packet to this host.
#[inline]
pub fn admits4(ip: &Ipv4Packet, pass: &mut Pass, journey: &mut Journey) -> Goes {
    if ACTIVE.load(Ordering::Relaxed) & INPUT == 0 || pass.admitted {
        return Goes::On;
    }
    enter(Hook::Input, ip.bytes, ip.total_length.into(), false, ip.link, pass, journey)
}

/// Whether the rules let `ip` in, a whole packet to this host.
#[inline]
pub fn admits6(ip: &Ipv6Packet, pass: &mut Pass, journey: &mut Journey) -> Goes {
    if ACTIVE.load(Ordering::Relaxed) & INPUT == 0 || pass.admitted {
        return Goes::On;
    }
    let len = ipv6::HEADER_SIZE + ip.payload_len();
    // `parse_header` leaves the padding of a frame behind it.
    enter(Hook::Input, &ip.bytes[..ip.bytes.len().min(len)], len, true, ip.link, pass, journey)
}

/// What the rules have a packet do that came by `link`, before anything is known
/// of its way. It is whole, or a fragment.
pub fn arrives<'a>(packet: &'a [u8], v6: bool, link: Link, pass: &mut Pass, journey: &mut Journey<'a>) -> Goes {
    pass.arrived = true;
    let goes = enter(Hook::Prerouting, packet, packet.len(), v6, link, pass, journey);
    if let Goes::As(_) = goes {
        journey.came = Some(packet);
    }
    goes
}

#[inline(never)]
fn enter(hook: Hook, packet: &[u8], len: usize, v6: bool, link: Link, pass: &mut Pass, journey: &mut Journey) -> Goes {
    let input = Some(if pass.over_loopback { Link::Loopback } else { link });
    let mut bytes = Bytes::Here(packet);
    // What came by `lo` was translated when it left.
    let turns = input != Some(Link::Loopback);
    match travel(&[Stage { hook, v6, input, output: None }], &mut bytes, len, turns, pass, &mut journey.trip) {
        Said::Accept => {
            pass.admitted = hook == Hook::Input;
            bytes.goes()
        }
        Said::Reject(reject) => {
            refuse(journey.came(packet), len, v6, link, reject, pass.seen);
            Goes::Nowhere
        }
        _ => Goes::Nowhere,
    }
}

/// What the rules have a packet do that is forwarded to `output`. `now` is the
/// packet as it is to leave, but for its source, and `came` as it came.
pub fn crosses(
    now: &[u8],
    came: &[u8],
    v6: bool,
    (input, output): (Link, Link),
    pass: &mut Pass,
    journey: &mut Journey,
) -> Goes {
    let mut bytes = Bytes::Here(now);
    let stage = |hook| Stage { hook, v6, input: Some(input), output: Some(output) };
    let stages = [stage(Hook::Forward), stage(Hook::Postrouting)];
    match travel(&stages, &mut bytes, now.len(), true, pass, &mut journey.trip) {
        Said::Accept => bytes.goes(),
        Said::Reject(reject) => {
            refuse(came, came.len(), v6, input, reject, pass.seen);
            Goes::Nowhere
        }
        _ => Goes::Nowhere,
    }
}

/// Whether the rules let out a packet by `link`, of `len` bytes, that begins
/// with `head`. `seen` is its connection if its maker knows that.
#[inline]
pub fn lets_out4(head: &[u8], len: usize, link: Link, seen: Option<Seen>) -> Result<Pass, Stopped> {
    if sees_output() { leave(head, len, false, link, seen) } else { Ok(Pass::default()) }
}

#[inline]
pub fn lets_out6(head: &[u8], len: usize, link: Link, seen: Option<Seen>) -> Result<Pass, Stopped> {
    if sees_output() { leave(head, len, true, link, seen) } else { Ok(Pass::default()) }
}

#[inline(never)]
fn leave(head: &[u8], len: usize, v6: bool, link: Link, seen: Option<Seen>) -> Result<Pass, Stopped> {
    let mut pass = Pass { seen, ..Pass::default() };
    let stage = |hook| Stage { hook, v6, input: None, output: Some(link) };
    let stages = [stage(Hook::Output), stage(Hook::Postrouting)];
    match travel(&stages, &mut Bytes::Here(head), len, false, &mut pass, &mut Trip::default()) {
        Said::Accept => return Ok(pass),
        Said::Scattered => return Err(Stopped::Scattered),
        Said::Changes => return Err(Stopped::Changes),
        Said::Drop => {}
        // Its sender is this host, which gets the answer as another would.
        Said::Reject(reject) => refuse(head, len, v6, Link::Loopback, reject, pass.seen),
    }
    Err(Stopped::Filtered)
}

/// What the rules at the output have a whole packet of this host do, which may be
/// translated. It was to leave by `link`.
pub fn departs<'a>(packet: &'a [u8], v6: bool, link: Link, pass: &mut Pass, journey: &mut Journey<'a>) -> Goes {
    away(Hook::Output, packet, packet, v6, link, pass, journey)
}

/// The same of those behind that, once the packet's way is chosen: `now` is it as
/// it is then, and `came` as this host sent it.
pub fn leaves(now: &[u8], came: &[u8], v6: bool, link: Link, pass: &mut Pass, journey: &mut Journey) -> Goes {
    away(Hook::Postrouting, now, came, v6, link, pass, journey)
}

fn away(hook: Hook, now: &[u8], came: &[u8], v6: bool, link: Link, pass: &mut Pass, journey: &mut Journey) -> Goes {
    let mut bytes = Bytes::Here(now);
    let stage = Stage { hook, v6, input: None, output: Some(link) };
    match travel(&[stage], &mut bytes, now.len(), true, pass, &mut journey.trip) {
        Said::Accept => bytes.goes(),
        Said::Reject(reject) => {
            refuse(came, came.len(), v6, Link::Loopback, reject, pass.seen);
            Goes::Nowhere
        }
        _ => Goes::Nowhere,
    }
}
