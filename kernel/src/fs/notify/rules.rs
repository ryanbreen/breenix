//! inotify(7)'s masks, its records, and the queue of an instance. No lock and no
//! user memory, so a host test drives it.
use crate::syscall::errno::EINVAL;
use alloc::{collections::VecDeque, vec::Vec};

pub const IN_ACCESS: u32 = 0x1;
pub const IN_MODIFY: u32 = 0x2;
pub const IN_ATTRIB: u32 = 0x4;
pub const IN_CLOSE_WRITE: u32 = 0x8;
pub const IN_CLOSE_NOWRITE: u32 = 0x10;
pub const IN_OPEN: u32 = 0x20;
pub const IN_MOVED_FROM: u32 = 0x40;
pub const IN_MOVED_TO: u32 = 0x80;
pub const IN_CREATE: u32 = 0x100;
pub const IN_DELETE: u32 = 0x200;
pub const IN_DELETE_SELF: u32 = 0x400;
pub const IN_MOVE_SELF: u32 = 0x800;
/// The events that a mask can ask for.
pub const EVENTS: u32 = 0xfff;
/// Told whether or not a mask asks for them.
pub const IN_UNMOUNT: u32 = 0x2000;
pub const IN_Q_OVERFLOW: u32 = 0x4000;
pub const IN_IGNORED: u32 = 0x8000;
/// How a watch is made and what it leaves out.
pub const IN_ONLYDIR: u32 = 1 << 24;
pub const IN_DONT_FOLLOW: u32 = 1 << 25;
pub const IN_EXCL_UNLINK: u32 = 1 << 26;
pub const IN_MASK_CREATE: u32 = 1 << 28;
pub const IN_MASK_ADD: u32 = 1 << 29;
/// The subject of the event is a directory.
pub const IN_ISDIR: u32 = 1 << 30;
pub const IN_ONESHOT: u32 = 1 << 31;
/// inotify_init1(2): O_CLOEXEC and O_NONBLOCK.
pub const IN_CLOEXEC: u32 = 0o2000000;
pub const IN_NONBLOCK: u32 = 0o4000;

const TAKEN: u32 = EVENTS | IN_UNMOUNT | IN_Q_OVERFLOW | IN_IGNORED | IN_ONLYDIR | IN_DONT_FOLLOW | IN_EXCL_UNLINK
    | IN_MASK_CREATE | IN_MASK_ADD | IN_ISDIR | IN_ONESHOT;
/// What a watch keeps of its mask.
pub const KEPT: u32 = EVENTS | IN_EXCL_UNLINK | IN_ONESHOT;

/// Whether inotify_add_watch(2) takes `mask`: EINVAL for one with no bit it
/// knows, with one it does not know, or with both ways to treat a watch that is there.
pub fn check(mask: u32) -> Result<(), i32> {
    let both = IN_MASK_ADD | IN_MASK_CREATE;
    if mask & TAKEN == 0 || mask & !TAKEN != 0 || mask & both == both { Err(EINVAL) } else { Ok(()) }
}

/// struct inotify_event without its name: wd, mask, cookie, and len.
pub const HEADER: usize = 16;

/// The bytes of a name in a record: it ends in at least one NUL, and in as many
/// more as align the next record.
const fn padded(name: usize) -> usize {
    if name == 0 { 0 } else { (name / HEADER + 1) * HEADER }
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Event {
    pub wd: i32,
    pub mask: u32,
    pub cookie: u32,
    pub name: Vec<u8>,
}

impl Event {
    pub fn plain(wd: i32, mask: u32) -> Self {
        Self { wd, mask, cookie: 0, name: Vec::new() }
    }

    /// The bytes that a read gives for it.
    pub fn size(&self) -> usize {
        HEADER + padded(self.name.len())
    }

    pub fn header(&self) -> [u8; HEADER] {
        let mut bytes = [0; HEADER];
        let words = [self.wd as u32, self.mask, self.cookie, padded(self.name.len()) as u32];
        for (at, word) in words.into_iter().enumerate() {
            bytes[at * 4..][..4].copy_from_slice(&word.to_ne_bytes());
        }
        bytes
    }
}

/// The events of an instance that no read has taken.
pub struct Queue {
    events: VecDeque<Event>,
    bytes: usize,
    /// /proc/sys/fs/inotify/max_queued_events when the instance was made.
    limit: usize,
    /// It holds an IN_Q_OVERFLOW.
    overflowed: bool,
    /// How many events it took, for edge-triggered epoll.
    taken: u64,
}

impl Queue {
    pub fn new(limit: usize) -> Self {
        Self { events: VecDeque::new(), bytes: 0, limit, overflowed: false, taken: 0 }
    }

    /// Whether `event` was news. "If successive output inotify events produced on
    /// the inotify file descriptor are identical ..., then they are coalesced into
    /// a single event". Beyond the limit, or without memory, it is lost, and one
    /// IN_Q_OVERFLOW says so.
    pub fn push(&mut self, event: Event) -> bool {
        if self.events.back() == Some(&event) {
            return false;
        }
        let room = self.events.try_reserve(1).is_ok();
        let event = match room && self.events.len() < self.limit {
            true => event,
            false if self.overflowed => return false,
            false => Event::plain(-1, IN_Q_OVERFLOW),
        };
        if self.events.len() == self.events.capacity() {
            return false;
        }
        self.overflowed |= event.mask == IN_Q_OVERFLOW;
        self.bytes += event.size();
        self.events.push_back(event);
        self.taken += 1;
        true
    }

    /// The first event, when a buffer of `room` bytes holds it; EINVAL when none does.
    pub fn pop(&mut self, room: usize) -> Result<Option<Event>, i32> {
        let Some(first) = self.events.front() else { return Ok(None) };
        if first.size() > room {
            return Err(EINVAL);
        }
        self.bytes -= first.size();
        self.overflowed &= first.mask != IN_Q_OVERFLOW;
        Ok(self.events.pop_front())
    }

    pub fn is_empty(&self) -> bool {
        self.events.is_empty()
    }

    /// The bytes to read (FIONREAD).
    pub fn bytes(&self) -> usize {
        self.bytes
    }

    pub fn taken(&self) -> u64 {
        self.taken
    }
}
