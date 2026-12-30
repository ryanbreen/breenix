//! The packet filter, which programs set with nftables' messages (nft(8)).
//!
//! Every IP packet to this host passes `admits4` or `admits6` before anything
//! takes it, and every one from it `lets_out4` or `lets_out6` before it is on its
//! way, whoever made it. docs/networking.md names what does not. Without rules
//! that is one look at `ACTIVE`.
//!
//! `nfnetlink.rs` reads the messages, `ruleset.rs`, `expr.rs`, and `set.rs` check
//! what they say and hold it, `run.rs` runs it for a packet, and `track.rs` knows
//! the connections. None of those know the rest of the kernel. A new ruleset is
//! put in place whole (`snapshot.rs`), and packets take no lock for it.

mod expr;
mod log;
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
use super::TxError;
use crate::process::privilege::{require, Operation};
use crate::sync::SleepLock;
use crate::syscall::errno::ENOMEM;
use crate::task::scheduler::{on_this_cpu, MAX_CPUS};
use expr::Log;
use nfnetlink::Asker;
use ruleset::{Hook, Ruleset};
use run::{Around, Device, Outcome, Packet, To};

/// What packets must stop for. 0 without rules.
static ACTIVE: AtomicU32 = AtomicU32::new(0);
/// Rules see what comes in, and what goes out.
const INPUT: u32 = 1;
const OUTPUT: u32 = 2;
/// They ask for what `Expr::asks` tells of.
const ASKS: u32 = 4;
/// The bits above are how many bytes of a TCP segment's packet they read at most.
const READS: u32 = 8;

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
}

impl Pass {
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
}

impl From<Stopped> for TxError {
    fn from(_: Stopped) -> Self {
        Self::Filtered
    }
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
        let has = |hook| !next.starts(hook, false).is_empty() || !next.starts(hook, true).is_empty();
        // A connection is known by its packets of both ways.
        let is = |on: bool, bit: u32| if on { bit } else { 0 };
        let mut active = is(has(Hook::Input) || next.tracks, INPUT)
            | is(has(Hook::Output) || next.tracks, OUTPUT)
            | is(next.asks, ASKS);
        let next = Arc::try_new(next).map_err(|_| ENOMEM)?;
        let mut snapshot = None;
        if active & (INPUT | OUTPUT) != 0 {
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
        let before = ACTIVE.load(Ordering::Relaxed);
        let reads = (before >> READS).max(active >> READS) << READS;
        let bits = (before | active) & ((1 << READS) - 1);
        ACTIVE.store(reads | bits, Ordering::SeqCst);
        drop(CURRENT.replace(snapshot, &core::hint::spin_loop));
        ACTIVE.store(active, Ordering::SeqCst);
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

/// Whether rules can read what they need of a TCP segment's packet of `len`
/// bytes when `there` of them are in one piece.
#[cfg(target_arch = "aarch64")]
#[inline]
pub fn reads(there: usize, len: usize) -> bool {
    there >= len || there >= (ACTIVE.load(Ordering::Relaxed) >> READS) as usize
}

/// Whether rules see what goes out.
#[inline]
pub fn sees_output() -> bool {
    ACTIVE.load(Ordering::Relaxed) & OUTPUT != 0
}

/// What the rules say, for the way that a packet goes.
enum Said {
    Accept,
    Drop,
    Reject(expr::Reject),
    Scattered,
}

/// An interface as rules see it, with its name when they ask for that.
fn device(link: Link, names: Option<&super::interface::Names>) -> Device {
    Device {
        index: link.index() as u32,
        name: names.map_or([0; 16], |names| *names.get(link)),
        // Of the libc crate's ARPHRD_*.
        kind: match link {
            Link::Loopback => 772,
            Link::Ethernet => 1,
        },
    }
}

/// A packet of which `head` is there, and what the rules ask about it from
/// outside of it.
fn described<'a>(head: &'a [u8], len: usize, v6: bool, link: Link, hook: Hook) -> Packet<'a> {
    let asks = ACTIVE.load(Ordering::Relaxed) & ASKS != 0;
    let names = asks.then(super::control::names);
    let (here, none) = (device(link, names.as_ref()), Device::default());
    let (input, output) = if hook == Hook::Input { (here, none) } else { (none, here) };
    let mut packet =
        Packet { v6, head, body: &[], transport: None, len: len as u32, input, output, to: To::Host };
    packet.transport = run::transport(v6, &|at, out| packet.load(at, out));
    if asks && hook == Hook::Input {
        packet.to = whom(&packet);
    }
    packet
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

/// Run the rules for `packet`. `seen` is its connection when that is known, and
/// comes back when rules ask for it.
fn judge(hook: Hook, packet: &Packet, seen: Option<Seen>) -> (Said, Option<Seen>) {
    let ask = |cpu: usize, active: &Active| {
        if !is_enough(&active.rules, packet) {
            return (Said::Scattered, None);
        }
        let mut birth = None;
        let seen = match (&active.table, seen) {
            (None, _) => None,
            (Some(_), Some(seen)) => Some(seen),
            (Some(table), None) => {
                let (seen, begins) = table.look(packet, now_ms());
                birth = begins;
                Some(seen)
            }
        };
        let mut around = Around {
            seen: seen.unwrap_or(Seen::NOTHING),
            clock: &super::monotonic_ns,
            cpu: cpu as u32,
            log: &mut write_line,
        };
        let said = match run::run(&active.rules, hook, packet, &mut around) {
            Outcome::Accept => {
                let known = match (&active.table, birth) {
                    (Some(table), Some(birth)) => table.add(birth, now_ms()),
                    _ => true,
                };
                if known { Said::Accept } else { Said::Drop }
            }
            Outcome::Drop => Said::Drop,
            Outcome::Reject(reject) => Said::Reject(reject),
        };
        (said, seen)
    };
    // Whoever replaces the rules waits for this processor, so it goes on. Without
    // any, they were taken away just now.
    on_this_cpu(|cpu| CURRENT.read(cpu, |active| ask(cpu, active))).unwrap_or((Said::Accept, None))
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
pub fn admits4(ip: &Ipv4Packet, pass: &mut Pass) -> bool {
    ACTIVE.load(Ordering::Relaxed) & INPUT == 0 || pass.admitted || arrive4(ip, pass)
}

#[inline(never)]
fn arrive4(ip: &Ipv4Packet, pass: &mut Pass) -> bool {
    let len = usize::from(ip.total_length);
    let link = if pass.over_loopback { Link::Loopback } else { ip.link };
    let (said, seen) = judge(Hook::Input, &described(ip.bytes, len, false, link, Hook::Input), pass.seen);
    pass.admitted = matches!(said, Said::Accept);
    if let Said::Reject(reject) = said {
        reject::answer4(ip, reject, seen);
    }
    pass.admitted
}

/// Whether the rules let `ip` in, a whole packet to this host.
#[inline]
pub fn admits6(ip: &Ipv6Packet, pass: &mut Pass) -> bool {
    ACTIVE.load(Ordering::Relaxed) & INPUT == 0 || pass.admitted || arrive6(ip, pass)
}

#[inline(never)]
fn arrive6(ip: &Ipv6Packet, pass: &mut Pass) -> bool {
    let len = ipv6::HEADER_SIZE + ip.payload_len();
    // `parse_header` leaves the padding of a frame behind it.
    let bytes = &ip.bytes[..ip.bytes.len().min(len)];
    let link = if pass.over_loopback { Link::Loopback } else { ip.link };
    let (said, seen) = judge(Hook::Input, &described(bytes, len, true, link, Hook::Input), pass.seen);
    pass.admitted = matches!(said, Said::Accept);
    if let Said::Reject(reject) = said {
        reject::answer6(&Ipv6Packet { bytes, ..*ip }, reject, seen);
    }
    pass.admitted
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
    let (said, seen) = judge(Hook::Output, &described(head, len, v6, link, Hook::Output), seen);
    match said {
        Said::Accept => return Ok(Pass { seen, ..Pass::default() }),
        Said::Scattered => return Err(Stopped::Scattered),
        Said::Drop => {}
        // Its sender is this host, which gets the answer as another would.
        Said::Reject(reject) if v6 => {
            if let Some(ip) = Ipv6Packet::parse_header(head, Link::Loopback) {
                reject::answer6(&ip, reject, seen);
            }
        }
        Said::Reject(reject) => {
            if let Some(ip) = Ipv4Packet::parse_prefix(head, len) {
                reject::answer4(&Ipv4Packet { link: Link::Loopback, ..ip }, reject, seen);
            }
        }
    }
    Err(Stopped::Filtered)
}
