//! A message queue's messages, the per-user charge for queues, and the checks
//! on names, attributes and timeouts: the parts of POSIX message queues that
//! need no process, lock or user memory. Allocations here are fallible and
//! reported as ENOMEM.

use crate::syscall::errno::{EACCES, EINVAL, EMFILE, EMSGSIZE, ENAMETOOLONG, ENOENT, ENOMEM, ENOSPC};
use crate::fs::attrs::Kuid;
use alloc::collections::{BinaryHeap, VecDeque};
use alloc::vec::Vec;
use core::cmp::Ordering;

/// Priorities run from 0 to MQ_PRIO_MAX - 1 (Linux's value).
pub const MQ_PRIO_MAX: u32 = 32768;
/// The attributes of a queue created with no `mq_attr`, and the most a
/// caller without privilege may ask for (Linux's msg_default and
/// msgsize_default, msg_max and msgsize_max).
pub const DFLT_MAXMSG: i64 = 10;
pub const DFLT_MSGSIZE: i64 = 8192;
/// The most a privileged caller may ask for (Linux's HARD_MSGMAX and
/// HARD_MSGSIZEMAX).
pub const HARD_MAXMSG: i64 = 65536;
pub const HARD_MSGSIZE: i64 = 16 * 1024 * 1024;
/// The longest queue name, without its leading slash.
pub const NAME_MAX: usize = 255;
/// The longest string read as a name (PATH_MAX, terminator included): a
/// longer one is ENAMETOOLONG before the name is checked.
pub const PATH_MAX: usize = 4096;
/// The only flag mq_setattr may change.
pub const O_NONBLOCK: i64 = 0o4000;
/// How many queues may exist at once for callers without privilege
/// (Linux's queues_max default).
pub const QUEUES_MAX: usize = 256;
/// RLIMIT_MSGQUEUE's default, in bytes (Linux's MQ_BYTES_MAX).
pub const DEFAULT_MSGQUEUE_BYTES: u64 = 819_200;
/// struct mq_attr as the Linux ABI lays it out on both architectures.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MqAttr {
    pub mq_flags: i64,
    pub mq_maxmsg: i64,
    pub mq_msgsize: i64,
    pub mq_curmsgs: i64,
    pub reserved: [i64; 4],
}

const _: () = assert!(core::mem::size_of::<MqAttr>() == 64);

/// Check a queue name as the kernel receives it, without the leading slash
/// the C library strips. Names are byte strings.
pub fn check_name(name: &[u8]) -> Result<(), u64> {
    check_scanned(name, name.len(), name.contains(&b'/'))
}

/// `check_name` for a name read from user memory: `stored` is its first
/// bytes, `len` its whole length and `slash` whether it holds a `/`
/// anywhere. Empty is ENOENT, `.`, `..` or one with a slash EACCES, and one
/// longer than NAME_MAX ENAMETOOLONG, checked in that order (Linux).
pub fn check_scanned(stored: &[u8], len: usize, slash: bool) -> Result<(), u64> {
    if len == 0 {
        return Err(ENOENT as u64);
    }
    if slash || (len == stored.len() && (stored == b"." || stored == b"..")) {
        return Err(EACCES as u64);
    }
    if len > NAME_MAX {
        return Err(ENAMETOOLONG as u64);
    }
    Ok(())
}

/// The (maxmsg, msgsize) a new queue gets from `attr`: the defaults when no
/// attributes are given; EINVAL for a value of 0 or less, or above the caller's cap.
pub fn check_attr(attr: Option<&MqAttr>, privileged: bool) -> Result<(usize, usize), u64> {
    let Some(attr) = attr else {
        return Ok((DFLT_MAXMSG as usize, DFLT_MSGSIZE as usize));
    };
    let (max_msgs, max_size) = if privileged {
        (HARD_MAXMSG, HARD_MSGSIZE)
    } else {
        (DFLT_MAXMSG, DFLT_MSGSIZE)
    };
    if !(1..=max_msgs).contains(&attr.mq_maxmsg) || !(1..=max_size).contains(&attr.mq_msgsize) {
        return Err(EINVAL as u64);
    }
    Ok((attr.mq_maxmsg as usize, attr.mq_msgsize as usize))
}

/// Check a send before its message is copied in: a priority of MQ_PRIO_MAX
/// or more is EINVAL, a message longer than the queue's `msgsize` EMSGSIZE.
pub fn check_send(len: usize, prio: u32, msgsize: usize) -> Result<(), u64> {
    if prio >= MQ_PRIO_MAX {
        return Err(EINVAL as u64);
    }
    if len > msgsize {
        return Err(EMSGSIZE as u64);
    }
    Ok(())
}

/// Check a receive's buffer: shorter than the queue's `msgsize` is
/// EMSGSIZE, whatever the length of the message at the head.
pub fn check_receive(len: usize, msgsize: usize) -> Result<(), u64> {
    if len < msgsize {
        return Err(EMSGSIZE as u64);
    }
    Ok(())
}

/// An absolute timeout's nanoseconds since the epoch. A negative tv_sec, or
/// a tv_nsec outside 0..1000000000, is EINVAL whether or not the call would
/// wait (Linux checks the timespec before the queue). Later dates saturate.
pub fn check_timeout(sec: i64, nsec: i64) -> Result<u64, u64> {
    if sec < 0 || !(0..1_000_000_000).contains(&nsec) {
        return Err(EINVAL as u64);
    }
    Ok((sec as u64).saturating_mul(1_000_000_000).saturating_add(nsec as u64))
}

/// mq_setattr's new flags: only O_NONBLOCK may be set; any other bit is
/// EINVAL (Linux). mq_maxmsg, mq_msgsize and mq_curmsgs are ignored.
pub fn check_setattr(attr: &MqAttr) -> Result<bool, u64> {
    if attr.mq_flags & !O_NONBLOCK != 0 {
        return Err(EINVAL as u64);
    }
    Ok(attr.mq_flags & O_NONBLOCK != 0)
}

/// Why a message was not queued.
#[derive(Debug, PartialEq, Eq)]
pub enum Refused {
    /// The queue holds `maxmsg` messages; the message is handed back.
    Full(Vec<u8>),
    /// No memory for the message's place in the queue.
    NoMemory(Vec<u8>),
}

/// A queued message: ordered by priority, then by arrival, older first.
#[derive(Debug)]
struct Stored {
    prio: u32,
    seq: u64,
    msg: Vec<u8>,
}

impl PartialEq for Stored {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for Stored {}

impl PartialOrd for Stored {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Stored {
    fn cmp(&self, other: &Self) -> Ordering {
        self.prio.cmp(&other.prio).then(other.seq.cmp(&self.seq))
    }
}

/// A queue's messages: at most `maxmsg` sent ones, taken highest priority
/// first and oldest first within a priority. The heap grows fallibly and
/// keeps its capacity, so a push into room a pop made needs no memory.
///
/// A place can also be reserved for a message the kernel will deliver later
/// (a SIGEV_THREAD notification, `push_reserved`): the heap always has room
/// for every reserved place, and a reserved message is queued even past
/// `maxmsg`, so delivering one needs no memory and cannot find the queue
/// full.
///
/// `W` stands for a call that waits (`Waiter`).
///
/// A receive that found no message waits for one (`start_waiting`). The next
/// message is handed to the first of the receives that wait (`Line`): it is
/// never in the queue, and only that receive can take it (POSIX mq_receive and
/// mq_notify). `handed` has room for a message for each waiting receive.
///
/// A send that found the queue full waits with its message in the store
/// (`start_sending`). When a place becomes free, the message of the first of
/// the sends that wait is queued at once (`admit`), so no send that comes
/// later can take the place before that one runs (POSIX mq_send).
///
/// A call whose time has run out waits no more, though its thread has yet to
/// run and leave the line: no message and no place goes to it (POSIX
/// mq_timedreceive and mq_timedsend).
#[derive(Debug)]
pub struct MessageStore<W> {
    maxmsg: usize,
    next_seq: u64,
    reserved: usize,
    heap: BinaryHeap<Stored>,
    /// The receives that wait and have been handed nothing.
    receivers: Line<W, ()>,
    /// The sends that wait and whose message is not queued.
    senders: Line<W, Unsent>,
    /// The messages handed over and not yet taken, each with its receive.
    handed: Vec<(Ticket, Stored)>,
    /// How many tickets, and how many messages, have been handed over.
    tickets: u64,
    handovers: u64,
    /// How many messages were queued and how many were taken from the queue,
    /// and how many of the queued ones a waiting send had left.
    queued: u64,
    taken: u64,
    admissions: u64,
}

/// Names one waiting call of a queue (`MessageStore::start_waiting` and
/// `start_sending`). A later call has a higher number.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Ticket(u64);

/// What a queue needs to know of a call that waits.
pub trait Waiter {
    /// The scheduling rank of the call's thread now: the higher goes first.
    fn rank(&self) -> i8;
    /// What one look at the clock gives.
    type Moment;
    fn now() -> Self::Moment;
    /// Whether the time that the call may wait had run out at `now`.
    fn timed_out(&self, now: &Self::Moment) -> bool;
    /// Run `look` while no thread's rank changes.
    fn with_ranks_held<R>(look: impl FnOnce() -> R) -> R;
}

/// The calls that wait at one end of a queue, in the order they came. The
/// first in line is the one whose thread has the highest priority, and among
/// equals the one that has waited longest (POSIX mq_receive and mq_send, with
/// the Priority Scheduling option).
#[derive(Debug)]
struct Line<W, T> {
    calls: VecDeque<Waiting<W, T>>,
}

#[derive(Debug)]
struct Waiting<W, T> {
    ticket: Ticket,
    caller: W,
    /// Its time had run out when a message or a place came (`note_time`). It
    /// stays so though the clock is set back.
    over: bool,
    holds: T,
}

/// The message of a send that waits.
#[derive(Debug)]
struct Unsent {
    prio: u32,
    msg: Vec<u8>,
    from: Sender,
}

/// Who sent a message, for its notification: the process's thread group ID
/// and real user ID.
pub type Sender = (u64, Kuid);

/// What `MessageStore::admit` queued.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Admitted {
    pub from: Sender,
    /// The queue was empty, so the message notifies (mq_notify(3)).
    pub was_empty: bool,
}

impl<W: Waiter, T> Line<W, T> {
    const fn new() -> Self {
        Self { calls: VecDeque::new() }
    }

    /// Add a call, for which the caller reserved room.
    fn enter(&mut self, ticket: Ticket, caller: W, holds: T) {
        self.calls.push_back(Waiting { ticket, caller, over: false, holds });
    }

    /// Mark the calls whose time had run out at `now`. This comes once in each
    /// operation that can take a call, with one `now` for all of it. With a look
    /// at the clock for each, a call could be too late and another, which waits
    /// until the same moment and is not first in line, in time.
    fn note_time(&mut self, now: &W::Moment) {
        for call in &mut self.calls {
            call.over |= call.caller.timed_out(now);
        }
    }

    /// The calls that still wait, each with its position.
    fn waiting(&self) -> impl Iterator<Item = (usize, &Waiting<W, T>)> {
        self.calls.iter().enumerate().filter(|(_, call)| !call.over)
    }

    /// Take the first in line out of it. The ranks compared are those of one
    /// moment, since they can change while the calls wait (sched_setscheduler(2)).
    fn take_first(&mut self) -> Option<Waiting<W, T>> {
        self.waiting().next()?;
        let first = W::with_ranks_held(|| {
            let ranked = self.waiting().map(|(at, call)| (at, call.caller.rank()));
            ranked.reduce(|first, next| if next.1 > first.1 { next } else { first })
        });
        self.calls.remove(first?.0)
    }

    /// Whether the call `ticket` names is in the line, and its time ran out.
    fn is_over(&self, ticket: Ticket) -> bool {
        self.find(ticket).is_some_and(|at| self.calls[at].over)
    }

    fn find(&self, ticket: Ticket) -> Option<usize> {
        self.calls.binary_search_by_key(&ticket, |call| call.ticket).ok()
    }

    /// Take the call `ticket` names out of the line, None when it left already.
    fn leave(&mut self, ticket: Ticket) -> Option<T> {
        let at = self.find(ticket)?;
        self.calls.remove(at).map(|call| call.holds)
    }
}

impl<W: Waiter> MessageStore<W> {
    pub const fn new(maxmsg: usize) -> Self {
        Self {
            maxmsg,
            next_seq: 0,
            reserved: 0,
            heap: BinaryHeap::new(),
            receivers: Line::new(),
            senders: Line::new(),
            handed: Vec::new(),
            tickets: 0,
            handovers: 0,
            queued: 0,
            taken: 0,
            admissions: 0,
        }
    }

    /// What a queue of these attributes counts against its creator's
    /// RLIMIT_MSGQUEUE: all that it can come to hold. getrlimit(2) adds to
    /// the messages at their longest the bookkeeping the kernel keeps for
    /// each, so that a queue of the shortest messages is not free. Here that
    /// is a `Stored`. `check_attr` bounds both arguments, so the product fits.
    pub const fn footprint(maxmsg: usize, msgsize: usize) -> u64 {
        maxmsg as u64 * (msgsize + core::mem::size_of::<Stored>()) as u64
    }

    /// Make room in the heap for the queued messages, the reserved places
    /// and `more`.
    fn room(&mut self, more: usize) -> bool {
        let wanted = self.reserved + more;
        self.heap.capacity() - self.heap.len() >= wanted || self.heap.try_reserve(wanted).is_ok()
    }

    /// The messages queued.
    pub fn len(&self) -> usize {
        self.heap.len()
    }

    pub fn is_empty(&self) -> bool {
        self.heap.is_empty()
    }

    pub fn is_full(&self) -> bool {
        self.heap.len() >= self.maxmsg
    }

    /// Whether a receive waits for a message: the next one goes to one that does.
    pub fn is_awaited(&self) -> bool {
        self.receivers.waiting().next().is_some()
    }

    fn next_ticket(&mut self) -> Ticket {
        self.tickets += 1;
        Ticket(self.tickets)
    }

    /// Whether the call `ticket` names was passed over because its time had run
    /// out. It then has to give up.
    pub fn was_too_late(&self, ticket: Ticket) -> bool {
        self.receivers.is_over(ticket) || self.senders.is_over(ticket)
    }

    /// Enter a receive that found no message and is about to wait: ENOMEM with
    /// no memory for its place or for its message's.
    pub fn start_waiting(&mut self, caller: W) -> Result<Ticket, u64> {
        self.receivers.calls.try_reserve(1).map_err(|_| ENOMEM as u64)?;
        self.handed.try_reserve(self.receivers.calls.len() + 1).map_err(|_| ENOMEM as u64)?;
        let ticket = self.next_ticket();
        self.receivers.enter(ticket, caller, ());
        Ok(ticket)
    }

    /// Enter a send that found the queue full and is about to wait, with its
    /// message, which `admit` then sends: ENOMEM with no memory for its place.
    pub fn start_sending(&mut self, caller: W, prio: u32, msg: Vec<u8>, from: Sender) -> Result<Ticket, u64> {
        self.senders.calls.try_reserve(1).map_err(|_| ENOMEM as u64)?;
        let ticket = self.next_ticket();
        self.senders.enter(ticket, caller, Unsent { prio, msg, from });
        Ok(ticket)
    }

    /// Whether the message of the send `ticket` names still waits for a place.
    pub fn is_sending(&self, ticket: Ticket) -> bool {
        self.senders.find(ticket).is_some()
    }

    /// The send `ticket` names, whose message still waits, gives up: its message.
    pub fn stop_sending(&mut self, ticket: Ticket) -> Option<Vec<u8>> {
        self.senders.leave(ticket).map(|unsent| unsent.msg)
    }

    /// After a `pop`, queue the message of the first send in line if there is
    /// a place for it now. It needs no memory: the pop left room for it.
    pub fn admit(&mut self) -> Option<Admitted> {
        if self.is_full() || self.senders.calls.is_empty() {
            return None;
        }
        let now = W::now();
        self.senders.note_time(&now);
        self.receivers.note_time(&now);
        let Unsent { prio, msg, from } = self.senders.take_first()?.holds;
        let was_empty = self.place(prio, msg);
        self.admissions += 1;
        Some(Admitted { from, was_empty })
    }

    /// How many messages of waiting sends have ever been queued.
    pub fn admissions(&self) -> u64 {
        self.admissions
    }

    /// How many messages have ever been queued, and how many have been taken
    /// from the queue. One handed to a waiting receive was in neither.
    pub fn passed(&self) -> (u64, u64) {
        (self.queued, self.taken)
    }

    /// How many messages have ever been handed to waiting receives.
    pub fn handovers(&self) -> u64 {
        self.handovers
    }

    /// Take the message handed to the receive `ticket` names, which then waits
    /// no more. None leaves it waiting.
    pub fn take_handed(&mut self, ticket: Ticket) -> Option<(Vec<u8>, u32)> {
        let at = self.handed.iter().position(|(to, _)| *to == ticket)?;
        let (_, taken) = self.handed.swap_remove(at);
        Some((taken.msg, taken.prio))
    }

    /// The receive `ticket` names, which `take_handed` had nothing for, gives up.
    pub fn stop_waiting(&mut self, ticket: Ticket) {
        self.receivers.leave(ticket);
    }

    /// Hand `msg` to a waiting receive, or queue it at `prio` behind any of the
    /// same priority. True when it was queued and the queue was empty, so that
    /// it notifies: one that a waiting receive takes does not (mq_notify(3)).
    pub fn push(&mut self, prio: u32, msg: Vec<u8>) -> Result<bool, Refused> {
        self.note_receivers();
        if self.is_awaited() {
            return Ok(self.place(prio, msg));
        }
        if self.is_full() {
            return Err(Refused::Full(msg));
        }
        if !self.room(1) {
            return Err(Refused::NoMemory(msg));
        }
        Ok(self.place(prio, msg))
    }

    /// Mark the receives that a message comes too late for.
    fn note_receivers(&mut self) {
        if !self.receivers.calls.is_empty() {
            self.receivers.note_time(&W::now());
        }
    }

    /// Hand over or queue `msg`, for which there is room, after `note_time`.
    /// True when it was queued and the queue was empty.
    fn place(&mut self, prio: u32, msg: Vec<u8>) -> bool {
        let message = Stored { prio, seq: self.next_seq, msg };
        self.next_seq += 1;
        match self.receivers.take_first() {
            Some(receive) => {
                self.handovers += 1;
                self.handed.push((receive.ticket, message));
                false
            }
            None => {
                let first = self.heap.is_empty();
                self.queued += 1;
                self.heap.push(message);
                first
            }
        }
    }

    /// Reserve a place for a message `push_reserved` queues later: ENOMEM
    /// with no memory for it.
    pub fn try_reserve_notification(&mut self) -> Result<(), u64> {
        if !self.room(1) {
            return Err(ENOMEM as u64);
        }
        self.reserved += 1;
        Ok(())
    }

    /// Give back a place `try_reserve_notification` took and no message used.
    pub fn unreserve(&mut self) {
        self.reserved = self.reserved.saturating_sub(1);
    }

    /// Hand `msg` to a waiting receive, or queue it at `prio` in a place
    /// `try_reserve_notification` took: no memory is allocated, and `maxmsg`
    /// does not apply.
    pub fn push_reserved(&mut self, prio: u32, msg: Vec<u8>) {
        self.unreserve();
        self.note_receivers();
        self.place(prio, msg);
    }

    /// The bytes of the messages queued.
    pub fn bytes(&self) -> usize {
        self.heap.iter().map(|s| s.msg.len()).sum()
    }

    /// The places reserved and not yet used.
    pub fn reserved(&self) -> usize {
        self.reserved
    }

    /// Take the oldest message of the highest priority, with its priority.
    pub fn pop(&mut self) -> Option<(Vec<u8>, u32)> {
        let first = self.heap.pop()?;
        self.taken += 1;
        Some((first.msg, first.prio))
    }
}

/// The queues that exist and what each real user is charged for them.
#[derive(Debug, Default)]
pub struct Usage {
    queues: usize,
    by_user: Vec<(Kuid, u64)>,
}

impl Usage {
    pub const fn new() -> Self {
        Self { queues: 0, by_user: Vec::new() }
    }

    /// The queues that exist.
    pub fn queues(&self) -> usize {
        self.queues
    }

    /// What real user `uid` is charged.
    pub fn charged(&self, uid: Kuid) -> u64 {
        self.by_user.iter().find(|e| e.0 == uid).map_or(0, |e| e.1)
    }

    /// Charge a new queue of `bytes` to real user `uid` (Linux's order):
    /// ENOSPC when QUEUES_MAX queues exist and the caller is not
    /// `privileged`, EMFILE when the user's charge would pass `limit`
    /// (RLIMIT_MSGQUEUE, which privilege does not lift), ENOMEM with no
    /// memory for the user's entry.
    pub fn charge(&mut self, uid: Kuid, bytes: u64, limit: u64, privileged: bool) -> Result<(), u64> {
        if self.queues >= QUEUES_MAX && !privileged {
            return Err(ENOSPC as u64);
        }
        let at = self.by_user.iter().position(|e| e.0 == uid);
        let now = at.map_or(0, |i| self.by_user[i].1);
        match now.checked_add(bytes) {
            Some(total) if total <= limit => {}
            _ => return Err(EMFILE as u64),
        }
        match at {
            Some(i) => self.by_user[i].1 += bytes,
            None => {
                self.by_user.try_reserve(1).map_err(|_| ENOMEM as u64)?;
                self.by_user.push((uid, bytes));
            }
        }
        self.queues += 1;
        Ok(())
    }

    /// Release a queue `charge` placed.
    pub fn release(&mut self, uid: Kuid, bytes: u64) {
        self.queues = self.queues.saturating_sub(1);
        if let Some(i) = self.by_user.iter().position(|e| e.0 == uid) {
            self.by_user[i].1 = self.by_user[i].1.saturating_sub(bytes);
            if self.by_user[i].1 == 0 {
                self.by_user.swap_remove(i);
            }
        }
    }
}

/// The queue names: byte strings without the leading slash, kept sorted so
/// a lookup is a binary search. Insertion is fallible.
#[derive(Debug)]
pub struct NameTable<T> {
    entries: Vec<(Vec<u8>, T)>,
}

impl<T> NameTable<T> {
    pub const fn new() -> Self {
        Self { entries: Vec::new() }
    }

    fn find(&self, name: &[u8]) -> Result<usize, usize> {
        self.entries.binary_search_by(|e| e.0.as_slice().cmp(name))
    }

    pub fn get(&self, name: &[u8]) -> Option<&T> {
        self.find(name).ok().map(|i| &self.entries[i].1)
    }

    /// Insert `value` under a name not yet present; ENOMEM with no memory
    /// for the name or its entry, which gives `value` back.
    pub fn insert(&mut self, name: &[u8], value: T) -> Result<(), (u64, T)> {
        let Err(at) = self.find(name) else {
            return Err((EINVAL as u64, value));
        };
        let mut key = Vec::new();
        if key.try_reserve_exact(name.len()).is_err() || self.entries.try_reserve(1).is_err() {
            return Err((ENOMEM as u64, value));
        }
        key.extend_from_slice(name);
        self.entries.insert(at, (key, value));
        Ok(())
    }

    pub fn remove(&mut self, name: &[u8]) -> Option<T> {
        self.find(name).ok().map(|i| self.entries.remove(i).1)
    }

    /// The names and their values, in name order.
    pub fn iter(&self) -> impl Iterator<Item = (&[u8], &T)> {
        self.entries.iter().map(|(name, value)| (name.as_slice(), value))
    }
}
