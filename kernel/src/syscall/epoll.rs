//! epoll: epoll_create1, epoll_ctl and epoll_wait/epoll_pwait.
//!
//! An epoll instance is shared by every descriptor for it (dup, fork) and
//! goes with the last one. As on Linux it watches open file descriptions: an
//! interest is the descriptor number it was added under and the description
//! that number referred to then. Closing that number while another
//! descriptor for the description stays open keeps the interest; a new file
//! opened under the same number is a different file. The interest goes when
//! the description is closed everywhere.

use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use spin::Mutex;

use super::errno;
use super::multiplex::{now, step, with_mask, WaitSet};
use super::SyscallResult;
use crate::ipc::fd::{flags, FdKind, FileDescriptor, OpenFileDescription, WatchedFile};
use crate::ipc::poll::poll_fd;
use crate::task::waitqueue::WaitQueue;

// =============================================================================
// epoll constants (matching Linux ABI)
// =============================================================================

/// epoll_ctl operations
const EPOLL_CTL_ADD: i32 = 1;
const EPOLL_CTL_DEL: i32 = 2;
const EPOLL_CTL_MOD: i32 = 3;

/// epoll_create1's only flag, O_CLOEXEC's value.
const EPOLL_CLOEXEC: u32 = 0o2000000;

/// epoll event flags
const EPOLLIN: u32 = 0x001;
const EPOLLPRI: u32 = 0x002;
const EPOLLOUT: u32 = 0x004;
const EPOLLERR: u32 = 0x008;
const EPOLLHUP: u32 = 0x010;
const EPOLLRDHUP: u32 = 0x2000;
/// The events a change of a file's receive side can bring.
const READ_EVENTS: u32 = EPOLLIN | EPOLLPRI | EPOLLRDHUP;
/// epoll_ctl(2): of the epoll instances that watch one socket with this, a
/// change wakes one, not all.
const EPOLLEXCLUSIVE: u32 = 1 << 28;
const EPOLLWAKEUP: u32 = 1 << 29;
const EPOLLONESHOT: u32 = 1 << 30;
const EPOLLET: u32 = 1 << 31;

/// A change count an interest has never seen.
const NEVER_SEEN: u64 = u64::MAX;

/// The longest chain of epoll instances that watch one another: epoll_ctl(2)
/// gives ELOOP past a nesting depth of 5.
pub(super) const MAX_NESTING: usize = 5;

// =============================================================================
// Data structures
// =============================================================================

/// epoll_event structure matching Linux ABI (packed on x86_64)
#[repr(C)]
#[cfg_attr(target_arch = "x86_64", repr(packed))]
#[derive(Clone, Copy)]
pub struct EpollEvent {
    pub events: u32,
    pub data: u64,
}
const _: () = assert!(size_of::<EpollEvent>() == if cfg!(target_arch = "x86_64") { 12 } else { 16 });

/// One watched file.
#[derive(Clone)]
struct Interest {
    fd: i32,
    file: WatchedFile,
    events: u32,
    data: u64,
    /// EPOLLET: the file's receive-side and send-side change counts when this
    /// interest was last reported.
    last_rx: u64,
    last_tx: u64,
    /// EPOLLONESHOT: reported, and waiting for EPOLL_CTL_MOD.
    disabled: bool,
    /// Changed by EPOLL_CTL_MOD.
    gen: u64,
    /// For a signalfd, the process that added it: "epoll_wait(2) returns events
    /// only for signals sent to that process" (signalfd(2)).
    reader: Option<u64>,
}

impl Interest {
    /// The events asked for, as poll(2)'s, whose bits epoll's share.
    fn wanted(&self) -> i16 {
        self.events as u16 as i16
    }

    /// What the interest's file has to report: None when nothing is ready, the
    /// file is closed, the interest is spent (EPOLLONESHOT), or by EPOLLET
    /// nothing has changed since it was last reported. The file is held for the
    /// look alone, so letting go of it can be what closes it.
    fn look(&self, walk: Walk) -> Option<Found> {
        if self.disabled {
            return None;
        }
        let file = self.file.view()?;
        if self.reader.is_some() && self.reader != super::signalfd::reader() {
            return None;
        }
        // Read before the readiness, so that a change between the two is
        // still news to the next look.
        let changes = if self.events & EPOLLET != 0 { change_counts(&file, walk) } else { None };
        let ready = match &file.kind {
            FdKind::Epoll(inner) if self.events & EPOLLIN == 0 || !inner.has_events_during(walk.below()?) => 0,
            FdKind::Epoll(_) => EPOLLIN,
            _ => u32::from(poll_fd(&file, self.wanted()) as u16),
        };
        if ready == 0 {
            return None;
        }
        if let Some((rx, tx)) = changes {
            let ended = ready & (EPOLLERR | EPOLLHUP) != 0;
            let reads = ended || self.events & READ_EVENTS != 0;
            let writes = ended || self.events & EPOLLOUT != 0;
            if !(reads && rx != self.last_rx || writes && tx != self.last_tx) {
                return None;
            }
        }
        Some(Found { ready, changes })
    }
}

/// epoll_ctl(2), EINVAL: "EPOLLEXCLUSIVE was specified in op.events and the
/// target file descriptor fd refers to an epoll instance", an event that may
/// not go with it, or it in an EPOLL_CTL_MOD.
fn exclusive_allowed(op: i32, events: u32, nested: bool) -> bool {
    const WITH: u32 = EPOLLIN | EPOLLOUT | EPOLLERR | EPOLLHUP | EPOLLWAKEUP | EPOLLET | EPOLLEXCLUSIVE;
    events & EPOLLEXCLUSIVE == 0 || op == EPOLL_CTL_ADD && !nested && events & !WITH == 0
}

/// What a look at an interest found: the ready events, and for EPOLLET the
/// change counts they were read after, if the file keeps any.
struct Found {
    ready: u32,
    changes: Option<(u64, u64)>,
}

/// The receive-side and send-side change counts EPOLLET compares. A file that
/// keeps none is reported whenever it is ready: more often than it changes,
/// but no change is missed. A procfs file holds what its open rendered, so
/// nothing new ever comes to it.
fn change_counts(file: &FileDescriptor, walk: Walk) -> Option<(u64, u64)> {
    match &file.kind {
        FdKind::PipeRead(pipe)
        | FdKind::PipeWrite(pipe)
        | FdKind::FifoRead(_, pipe, _)
        | FdKind::FifoWrite(_, pipe, _)
        | FdKind::FifoReadWrite(_, pipe, _) => Some(pipe.lock().edges()),
        FdKind::Socket(socket) => Some(socket.edges()),
        FdKind::Ipc(object) => object.changes(),
        FdKind::ProcfsFile(_) => Some((0, 0)),
        FdKind::Epoll(inner) => inner.changes_during(walk.below()?).map(|changes| (changes, 0)),
        _ => None,
    }
}

struct Interests {
    /// In the order of their generations, which ADD and MOD give out.
    entries: Vec<Interest>,
    next_gen: u64,
    /// The generation the last call that left some ready reported last: the
    /// next one starts after it.
    reported: u64,
}

impl Interests {
    fn next_gen(&mut self) -> u64 {
        self.next_gen += 1;
        self.next_gen
    }

    /// Forget interests whose file is closed everywhere.
    fn prune(&mut self) {
        self.entries.retain(|entry| !entry.file.is_closed());
    }

    fn find(&self, fd: i32, file: &FileDescriptor) -> Option<usize> {
        self.entries
            .iter()
            .position(|entry| entry.fd == fd && file.refers_to(entry.file.description()))
    }

    /// The interest of generation `gen`, which names one interest: ADD and MOD each
    /// take a new one.
    fn named(&mut self, gen: u64) -> Option<&mut Interest> {
        let at = self.entries.binary_search_by_key(&gen, |entry| entry.gen).ok()?;
        self.entries.get_mut(at)
    }

    /// Where the first interest newer than generation `gen` is, or would be.
    fn after(&self, gen: u64) -> usize {
        self.entries.partition_point(|entry| entry.gen <= gen)
    }
}

/// An epoll instance: what `FdKind::Epoll` refers to.
pub struct EpollInstance {
    interests: Mutex<Interests>,
    /// Threads in epoll_wait; EPOLL_CTL_ADD and MOD wake them.
    waiters: Arc<WaitQueue>,
    walked: Mutex<Walked>,
    /// The instance's place in the chains of `NESTINGS`, under its lock.
    level: AtomicUsize,
}

/// One pass over an instance and those nested in it, as seen from one of them.
///
/// It holds no lock from one instance to the next, so while other threads
/// rearrange the nestings it can go through interests that were never all
/// there at once. The limit `EPOLL_CTL_ADD` keeps is then no limit on it, and
/// each instance takes kernel stack, so it counts its own way down.
#[derive(Clone, Copy)]
struct Walk {
    /// The walk's number, never 0.
    id: u64,
    /// How many more instances deep it may go: always enough for a chain that
    /// `NESTINGS` allows.
    left: usize,
}

impl Walk {
    /// A new walk, at the first instance.
    fn new() -> Self {
        static WALKS: AtomicU64 = AtomicU64::new(1);
        Walk { id: WALKS.fetch_add(1, Ordering::Relaxed), left: MAX_NESTING - 1 }
    }

    /// The walk at an instance nested in this one. None past the limit, where
    /// the way down here is no chain of nested instances, and nothing at its
    /// end is an event of the first.
    fn below(self) -> Option<Self> {
        Some(Walk { left: self.left.checked_sub(1)?, ..self })
    }
}

/// What a walk found in an instance: whether it has events, and its number
/// from `changes_during`; None before the walk has looked. A walk goes through
/// each instance once, however many ways lead there. Another thread's walk may
/// take the place over, which only makes this one look here again.
#[derive(Clone, Copy)]
struct Walked {
    walk: u64,
    events: Option<bool>,
    changes: Option<Option<u64>>,
}

/// An epoll instance that watches another: `watcher` has an interest in the
/// description `file`, under `fd`, of `inner`.
struct Nesting {
    watcher: Weak<EpollInstance>,
    fd: i32,
    file: Weak<OpenFileDescription>,
    inner: Weak<EpollInstance>,
}

/// Every nesting there is. An EPOLL_CTL_ADD of an epoll descriptor holds it
/// from checking the depth to adding the interest, so two such calls cannot
/// close a loop between them. Taken before an instance's interests.
static NESTINGS: Mutex<Vec<Nesting>> = Mutex::new(Vec::new());

/// Whether `watcher` watching `inner` as well would make a loop, or a chain of
/// more than `MAX_NESTING` instances. The instances' levels are pushed down the
/// chains until none changes; a loop pushes them past the limit.
fn nests_too_deep(nestings: &[Nesting], watcher: &Arc<EpollInstance>, inner: &Arc<EpollInstance>) -> bool {
    let pairs = || {
        let known = nestings.iter().filter_map(|n| Some((n.watcher.upgrade()?, n.inner.upgrade()?)));
        known.chain(core::iter::once((watcher.clone(), inner.clone())))
    };
    for (watcher, inner) in pairs() {
        watcher.level.store(1, Ordering::Relaxed);
        inner.level.store(1, Ordering::Relaxed);
    }
    loop {
        let mut settled = true;
        for (watcher, inner) in pairs() {
            let below = watcher.level.load(Ordering::Relaxed) + 1;
            if below > MAX_NESTING {
                return true;
            }
            if inner.level.fetch_max(below, Ordering::Relaxed) < below {
                settled = false;
            }
        }
        if settled {
            return false;
        }
    }
}

impl EpollInstance {
    fn new() -> Result<Arc<Self>, i32> {
        let waiters = Arc::try_new(WaitQueue::new()).map_err(|_| errno::ENOMEM)?;
        Arc::try_new(EpollInstance {
            interests: Mutex::new(Interests {
                entries: Vec::new(),
                next_gen: 0,
                reported: 0,
            }),
            waiters,
            walked: Mutex::new(Walked { walk: 0, events: None, changes: None }),
            level: AtomicUsize::new(0),
        })
        .map_err(|_| errno::ENOMEM)
    }

    fn ctl(&self, op: i32, fd: i32, file: &FileDescriptor, events: u32, data: u64) -> Result<(), i32> {
        let reader = match &file.kind {
            FdKind::Ipc(object) if object.as_any().is::<super::signalfd::SignalFd>() => super::signalfd::reader(),
            _ => None,
        };
        let mut interests = self.interests.lock();
        match op {
            EPOLL_CTL_ADD => {
                if interests.find(fd, file).is_some() {
                    return Err(errno::EEXIST);
                }
                if interests.entries.len() == interests.entries.capacity()
                    && !interests.entries.iter().any(|entry| entry.file.is_closed())
                {
                    interests.entries.try_reserve(1).map_err(|_| errno::ENOMEM)?;
                }
                interests.prune();
                let gen = interests.next_gen();
                super::staging::push_reserved(&mut interests.entries, Interest {
                    reader,
                    fd,
                    file: file.watched(),
                    events,
                    data,
                    last_rx: NEVER_SEEN,
                    last_tx: NEVER_SEEN,
                    disabled: false,
                    gen,
                });
            }
            EPOLL_CTL_MOD => {
                interests.prune();
                let gen = interests.next_gen();
                let at = interests.find(fd, file).ok_or(errno::ENOENT)?;
                if interests.entries[at].events & EPOLLEXCLUSIVE != 0 {
                    return Err(errno::EINVAL);
                }
                let entry = interests.entries.remove(at);
                // Modifying an interest re-arms it, one-shot or edge-triggered.
                super::staging::push_reserved(&mut interests.entries, Interest {
                    events,
                    data,
                    last_rx: NEVER_SEEN,
                    last_tx: NEVER_SEEN,
                    disabled: false,
                    gen,
                    ..entry
                });
            }
            EPOLL_CTL_DEL => {
                interests.prune();
                let at = interests.find(fd, file).ok_or(errno::ENOENT)?;
                interests.entries.remove(at);
            }
            _ => return Err(errno::EINVAL),
        }
        Ok(())
    }

    /// `ctl` for an epoll descriptor, `file` of `inner`: EINVAL for the
    /// instance itself, and ELOOP for an ADD that would make a loop or nest too
    /// deep (epoll_ctl(2)).
    fn ctl_nested(
        self: &Arc<Self>, op: i32, fd: i32, file: &FileDescriptor, inner: &Arc<Self>, events: u32, data: u64,
    ) -> Result<(), i32> {
        if Arc::ptr_eq(self, inner) {
            return Err(errno::EINVAL);
        }
        let mut nestings = NESTINGS.lock();
        nestings.retain(|n| n.watcher.strong_count() != 0 && n.file.strong_count() != 0);
        if op == EPOLL_CTL_ADD {
            nestings.try_reserve(1).map_err(|_| errno::ENOMEM)?;
            if nests_too_deep(&nestings, self, inner) {
                return Err(errno::ELOOP);
            }
        }
        self.ctl(op, fd, file, events, data)?;
        match op {
            EPOLL_CTL_ADD => super::staging::push_reserved(&mut nestings, Nesting {
                watcher: Arc::downgrade(self),
                fd,
                file: file.description_ref(),
                inner: Arc::downgrade(inner),
            }),
            EPOLL_CTL_DEL => nestings.retain(|n| {
                !(n.fd == fd && file.refers_to(&n.file) && core::ptr::eq(n.watcher.as_ptr(), Arc::as_ptr(self)))
            }),
            _ => {}
        }
        Ok(())
    }

    /// Whether epoll_wait would report an event now, which is what makes an
    /// epoll descriptor readable (epoll(7)). Takes no event, and allocates
    /// nothing.
    pub(crate) fn has_events(&self) -> bool {
        self.has_events_during(Walk::new())
    }

    /// What `walk` has found here so far.
    fn walked(&self, walk: Walk) -> Walked {
        let mut walked = self.walked.lock();
        if walked.walk != walk.id {
            *walked = Walked { walk: walk.id, events: None, changes: None };
        }
        *walked
    }

    fn has_events_during(&self, walk: Walk) -> bool {
        if let Some(events) = self.walked(walk).events {
            return events;
        }
        let events = self.any_interest(|interest| interest.look(walk).is_some());
        let changes = self.walked(walk).changes;
        *self.walked.lock() = Walked { walk: walk.id, events: Some(events), changes };
        events
    }

    /// A number that differs from an earlier one once a file watched here has
    /// changed, or an interest has, for an EPOLLET interest in this instance.
    /// None when a file that is ready keeps no count of its changes. One that is
    /// not ready has nothing to report, so it does not hide that the others are
    /// as they were.
    fn changes_during(&self, walk: Walk) -> Option<u64> {
        if let Some(changes) = self.walked(walk).changes {
            return changes;
        }
        let mut mixed = 0u64;
        let uncounted = self.any_interest(|interest| {
            let Some(file) = interest.file.view().filter(|_| !interest.disabled) else { return false };
            let Some((rx, tx)) = change_counts(&file, walk) else { return interest.look(walk).is_some() };
            for count in [interest.gen, rx, tx] {
                // An odd multiplier (2^64 over the golden ratio) spreads each
                // count over the whole word before the next is mixed in.
                mixed = (mixed.rotate_left(5) ^ count).wrapping_mul(0x9e37_79b9_7f4a_7c15);
            }
            false
        });
        let changes = (!uncounted).then_some(mixed);
        let events = self.walked(walk).events;
        *self.walked.lock() = Walked { walk: walk.id, events, changes: Some(changes) };
        changes
    }

    /// Whether `test` accepts one of the interests. The lock is held only to
    /// copy each, not while its file is looked at or let go.
    fn any_interest(&self, mut test: impl FnMut(&Interest) -> bool) -> bool {
        let mut gen = 0;
        loop {
            let next = {
                let interests = self.interests.lock();
                interests.entries.get(interests.after(gen)).cloned()
            };
            let Some(interest) = next else { return false };
            gen = interest.gen;
            if test(&interest) {
                return true;
            }
        }
    }

    /// A copy of the interests, to look at with no lock held, and the newest
    /// generation, which an ADD, a MOD, or `give_back` changes. It starts after
    /// the interest `report` left off at.
    fn copy_interests(&self) -> Result<(Vec<Interest>, u64), i32> {
        let mut interests = self.interests.lock();
        interests.prune();
        let mut copy = Vec::new();
        copy.try_reserve_exact(interests.entries.len()).map_err(|_| errno::ENOMEM)?;
        let (first, last) = interests.entries.split_at(interests.after(interests.reported));
        for interest in last.iter().chain(first) {
            super::staging::push_reserved(&mut copy, interest.clone());
        }
        Ok((copy, interests.next_gen))
    }

    /// Settle what `found` reports and append it to `out`, which has room. An
    /// interest modified or removed since it was copied leaves `found`, and so
    /// does one that another epoll_wait has reported meanwhile and that reports
    /// once (EPOLLET, EPOLLONESHOT). With `more` ready than reported, the next
    /// call starts after the last one here, so that successive calls go round
    /// all of them (epoll_wait(2)).
    fn report(&self, found: &mut Vec<(&Interest, Found)>, more: bool, out: &mut Vec<u8>) {
        let mut interests = self.interests.lock();
        let mut last = None;
        found.retain(|(copy, found)| {
            let Some(entry) = interests.named(copy.gen) else { return false };
            if entry.disabled || (entry.last_rx, entry.last_tx) != (copy.last_rx, copy.last_tx) {
                return false;
            }
            if let Some((rx, tx)) = found.changes {
                (entry.last_rx, entry.last_tx) = (rx, tx);
            }
            entry.disabled = entry.events & EPOLLONESHOT != 0;
            super::staging::append_bytes(out, &EpollEvent { events: found.ready, data: entry.data }.to_bytes());
            last = Some(copy.gen);
            true
        });
        if let (true, Some(gen)) = (more, last) {
            interests.reported = gen;
        }
    }

    /// The queue that EPOLL_CTL_ADD and MOD wake.
    pub(super) fn waiters(&self) -> Arc<WaitQueue> {
        self.waiters.clone()
    }

    /// A number that EPOLL_CTL_ADD and MOD change.
    pub(super) fn generation(&self) -> u64 {
        self.interests.lock().next_gen
    }

    /// Have `waits`, of a wait on this instance's descriptor, sleep on the files
    /// watched here.
    pub(super) fn watch_files(&self, waits: &mut WaitSet) -> Result<(), u64> {
        let mut result = Ok(());
        self.any_interest(|interest| {
            if let Some(file) = interest.file.view().filter(|_| !interest.disabled) {
                result = waits.watch(&file, interest.wanted(), None);
            }
            result.is_err()
        });
        result
    }

    /// Whether the interest of generation `gen` is still here.
    fn has(&self, gen: u64) -> bool {
        self.interests.lock().named(gen).is_some()
    }

    /// Take back `report`'s settling of `found`, whose events could not be stored
    /// for the caller, so that the next epoll_wait reports them. One whose file
    /// has changed and been reported since stays settled by that later report.
    fn give_back(&self, found: &[(&Interest, Found)]) {
        let mut interests = self.interests.lock();
        for (copy, found) in found {
            let Some(entry) = interests.named(copy.gen) else { continue };
            if found.changes.is_none_or(|changes| changes == (entry.last_rx, entry.last_tx)) {
                (entry.last_rx, entry.last_tx) = (copy.last_rx, copy.last_tx);
                entry.disabled = false;
            }
        }
        // Another thread's wait may have found them settled and gone to sleep. A
        // new generation has it copy the interests again.
        interests.next_gen();
        drop(interests);
        self.waiters.notify_all();
    }
}

impl EpollEvent {
    /// The structure as user memory holds it, its padding zero.
    fn to_bytes(self) -> [u8; size_of::<Self>()] {
        const DATA: usize = core::mem::offset_of!(EpollEvent, data);
        let mut bytes = [0; size_of::<Self>()];
        bytes[..4].copy_from_slice(&{ self.events }.to_ne_bytes());
        bytes[DATA..DATA + 8].copy_from_slice(&{ self.data }.to_ne_bytes());
        bytes
    }
}

// =============================================================================
// Syscall implementations
// =============================================================================

fn current_entry(fd: i32) -> Result<FileDescriptor, i32> {
    let tid = crate::task::scheduler::current_thread_id().ok_or(errno::ESRCH)?;
    let guard = crate::process::manager();
    let manager = guard.as_ref().ok_or(errno::ESRCH)?;
    let (_, process) = manager.find_process_by_thread(tid).ok_or(errno::ESRCH)?;
    process.fd_table.get_io(fd).ok_or(errno::EBADF)?.try_snapshot()
}

/// The epoll instance `epfd` refers to: EBADF for no descriptor, EINVAL for
/// one that is not an epoll instance.
fn instance(epfd: i32) -> Result<Arc<EpollInstance>, i32> {
    match current_entry(epfd)?.kind {
        FdKind::Epoll(instance) => Ok(instance),
        _ => Err(errno::EINVAL),
    }
}

fn to_result(result: Result<u64, i32>) -> SyscallResult {
    match result {
        Ok(value) => SyscallResult::Ok(value),
        Err(errno) => SyscallResult::Err(errno as u64),
    }
}

/// epoll_create1(flags) -> fd. EPOLL_CLOEXEC sets FD_CLOEXEC; any other flag
/// is EINVAL.
pub fn sys_epoll_create1(epoll_flags: u32) -> SyscallResult {
    to_result((|| {
        if epoll_flags & !EPOLL_CLOEXEC != 0 {
            return Err(errno::EINVAL);
        }
        let fd_flags = if epoll_flags & EPOLL_CLOEXEC != 0 {
            flags::FD_CLOEXEC
        } else {
            0
        };
        let entry = FileDescriptor::try_with_flags(FdKind::Epoll(EpollInstance::new()?), fd_flags, 0)?;
        let tid = crate::task::scheduler::current_thread_id().ok_or(errno::ESRCH)?;
        let mut guard = crate::process::manager();
        let manager = guard.as_mut().ok_or(errno::ESRCH)?;
        let (_, process) = manager.find_process_by_thread_mut(tid).ok_or(errno::ESRCH)?;
        Ok(process.fd_table.alloc_with_entry(entry)? as u64)
    })())
}

/// epoll_ctl(epfd, op, fd, event_ptr) -> 0 or -errno
///
/// Control interface for an epoll instance. Adds, modifies, or removes
/// entries in the interest list of the epoll instance referred to by epfd.
pub fn sys_epoll_ctl(epfd: i32, op: i32, fd: i32, event_ptr: u64) -> SyscallResult {
    to_result((|| {
        let epoll = instance(epfd)?;
        let file = current_entry(fd)?;
        // The event is read with PM released: a fault here may need it.
        let (events, data) = if op != EPOLL_CTL_DEL {
            let event: EpollEvent = super::userptr::copy_from_user(event_ptr as *const EpollEvent)
                .map_err(|e| e as i32)?;
            (event.events, event.data)
        } else {
            (0, 0)
        };
        if !exclusive_allowed(op, events, matches!(file.kind, FdKind::Epoll(_))) {
            return Err(errno::EINVAL);
        }
        match &file.kind {
            FdKind::Epoll(inner) => epoll.ctl_nested(op, fd, &file, inner, events, data)?,
            _ => epoll.ctl(op, fd, &file, events, data)?,
        }
        drop(file);
        if op != EPOLL_CTL_DEL {
            // A waiter re-reads the interests, and reports one already ready.
            epoll.waiters.notify_all();
        }
        Ok(0)
    })())
}

/// epoll_pwait(epfd, events_ptr, maxevents, timeout, sigmask_ptr,
/// sigsetsize). A signal mask is in force for the wait, as ppoll's is.
pub fn sys_epoll_pwait(
    epfd: i32,
    events_ptr: u64,
    maxevents: i32,
    timeout: i32,
    sigmask_ptr: u64,
    sigsetsize: u64,
) -> SyscallResult {
    let result = with_mask(sigmask_ptr, sigsetsize, || {
        let time = u64::try_from(timeout).ok().map(|ms| ms * 1_000_000);
        wait(epfd, events_ptr, maxevents, time).map_err(|errno| errno as u64)
    });
    match result {
        Ok(count) => SyscallResult::Ok(count),
        Err(errno) => SyscallResult::Err(errno),
    }
}

/// epoll_pwait2(2): epoll_pwait(2) with the time as a timespec at `time`, or without end
/// for a null pointer.
pub fn sys_epoll_pwait2(epfd: i32, events: u64, max: i32, time: u64, mask: u64, size: u64) -> SyscallResult {
    let result = super::multiplex::duration(time, 1_000_000_000).and_then(|time| {
        with_mask(mask, size, || wait(epfd, events, max, time).map_err(|errno| errno as u64))
    });
    match result {
        Ok(count) => SyscallResult::Ok(count),
        Err(errno) => SyscallResult::Err(errno),
    }
}

/// epoll_wait(2): store up to `maxevents` events at `events_ptr`, waiting
/// `time` nanoseconds for the first, or without end when it is None;
/// returns how many there are, 0 once the time has passed.
///
/// The wait holds none of its files open from one look to the next, so a file
/// closed meanwhile, by this process or another, is closed at once: its peer is
/// told, and its interest goes (epoll(7)).
fn wait(epfd: i32, events_ptr: u64, maxevents: i32, time: Option<u64>) -> Result<u64, i32> {
    let max = usize::try_from(maxevents).ok().filter(|&max| max != 0).ok_or(errno::EINVAL)?;
    let bytes = max * size_of::<EpollEvent>();
    if !crate::memory::layout::is_valid_user_range(events_ptr, bytes) {
        return Err(errno::EFAULT);
    }
    let epoll = instance(epfd)?;
    let deadline = time.map_or(u64::MAX, |time| now().saturating_add(time));
    let tid = crate::task::scheduler::current_thread_id().ok_or(errno::ESRCH)?;
    let mut waits = WaitSet::new(tid);
    let result = wait_on(&epoll, events_ptr, max, deadline, &mut waits).map_err(|errno| errno as i32);
    // One that fails, as when a signal ends it, may not have looked again.
    waits.pass_on(|interest| result.is_ok() && epoll.has(interest));
    result
}

/// `wait` until `deadline`. `waits` comes back with the wakes that were for this
/// thread alone since the last sleep. A look at the files settles such a wake,
/// but for an interest that another thread removed (EPOLL_CTL_DEL) while this
/// one slept: another wait on that file has to have it.
fn wait_on(
    epoll: &EpollInstance, events_ptr: u64, max: usize, deadline: u64, waits: &mut WaitSet,
) -> Result<u64, u64> {
    let ended = || errno::EINTR as u64;
    loop {
        crate::net::drain_loopback_queue();
        let (interests, newest) = step(ended, || epoll.copy_interests().map_err(|errno| errno as u64))?;
        // One more than fits tells `report` that some are left over.
        let limit = max.saturating_add(1).min(interests.len());
        let mut found = step(ended, || room(limit))?;
        let walk = Walk::new();
        let looked = interests.iter().filter_map(|interest| Some((interest, interest.look(walk)?)));
        for ready in looked.take(limit) {
            super::staging::push_reserved(&mut found, ready);
        }
        let more = found.len() > max;
        found.truncate(max);
        if !found.is_empty() {
            let mut out = step(ended, || room(found.len() * size_of::<EpollEvent>()))?;
            epoll.report(&mut found, more, &mut out);
            if !out.is_empty() {
                super::userptr::write_user_bytes(events_ptr, out.as_ptr(), out.len())
                    .inspect_err(|_| epoll.give_back(&found))?;
                return Ok((out.len() / size_of::<EpollEvent>()) as u64);
            }
            // Other calls reported all of these, or changed them, meanwhile.
            // What they left ready may not have fitted here, so look again.
            continue;
        }
        waits.pass_on(|interest| epoll.has(interest));
        if now() >= deadline {
            return Ok(0);
        }
        if let Some(errno) = super::check_signals_for_wait() {
            return Err(errno as u64);
        }

        // Without memory it has not slept yet, and begins with an empty set again.
        step(ended, || {
            waits.pass_on(|interest| epoll.has(interest));
            waits.watch_queue(epoll.waiters.clone())?;
            for interest in interests.iter().filter(|interest| !interest.disabled) {
                if let Some(file) = interest.file.view() {
                    let exclusive = (interest.events & EPOLLEXCLUSIVE != 0).then_some(interest.gen);
                    waits.watch(&file, interest.wanted(), exclusive)?;
                }
            }
            waits.park(deadline, || {
                let walk = Walk::new();
                epoll.interests.lock().next_gen != newest
                    || interests.iter().any(|interest| interest.look(walk).is_some())
            })
        })?;
    }
}

/// An empty vector with room for `count`.
fn room<T>(count: usize) -> Result<Vec<T>, u64> {
    let mut made = Vec::new();
    made.try_reserve_exact(count).map_err(|_| errno::ENOMEM as u64)?;
    Ok(made)
}

crate::syscall::plain_data::plain_data! {
    EpollEvent { events, data }
}
