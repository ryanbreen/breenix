//! POSIX message queues: the queue object, the table of queue names, the
//! operations on them and the system calls (`calls.rs`), which
//! `syscall/mqueue.rs` routes by number.
//!
//! A queue lives while its name is in its IPC namespace's names or a
//! descriptor refers to it: mq_unlink removes the name, and the last reference
//! frees the queue and its charge in `MQ_USAGE`. The initial namespace's names
//! are `MQ_NAMES`; `ipc::namespace` finds the caller's.
//!
//! Locks: a table of names, then a queue's `inner`, then `MQ_USAGE`, then a wait
//! queue's lock, then the scheduler. No queue lock is held while user memory
//! is copied, a thread is woken, a signal is sent or PROCESS_MANAGER is
//! taken, and no two queues' `inner` locks are held at once. The locks taken
//! under PROCESS_MANAGER are a queue's `inner`, by `on_close`, and
//! `MQ_USAGE`, when a queue is freed. The scheduler lock, which ranks above
//! PROCESS_MANAGER, is never taken under `inner`: what a queue asks of a waiting
//! thread (`Caller`) needs `scheduler::with_ranks_held` alone.

mod calls;
pub mod dev;
pub mod store;

pub use self::calls::{
    sys_mq_getsetattr, sys_mq_notify, sys_mq_open, sys_mq_timedreceive, sys_mq_timedsend, sys_mq_unlink,
};

use self::store::{MessageStore, MqAttr, NameTable, Refused, Sender, Usage, Waiter};
use super::fd::{status_flags, FdKind, FileDescriptor};
use super::object::IpcFile;
use super::wait::{wait_on, IpcDeadline, Moment, WaitEnd};
use crate::fs::permissions::Credentials;
use crate::irq_safe_mutex::IrqSafeMutex;
use crate::process::ProcessId;
use crate::syscall::errno::{EACCES, EAGAIN, EBUSY, EEXIST, EINVAL, ENOENT, ENOMEM, EPERM, ETIMEDOUT, RESTART_CALL};
use crate::task::waitqueue::WaitQueue;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, AtomicUsize, Ordering};

/// Queue names, without their leading slash, and the queues they name: those
/// of the initial IPC namespace.
pub static MQ_NAMES: IrqSafeMutex<QueueNames> = IrqSafeMutex::new(NameTable::new());

/// The names of one IPC namespace.
pub type QueueNames = NameTable<Arc<MessageQueue>>;

/// The queues that exist and each real user's RLIMIT_MSGQUEUE charge.
static MQ_USAGE: IrqSafeMutex<Usage> = IrqSafeMutex::new(Usage::new());

static NEXT_INO: AtomicU64 = AtomicU64::new(1);

const O_ACCMODE: u32 = 0o3;
const O_RDONLY: u32 = 0o0;
const O_WRONLY: u32 = 0o1;
const O_RDWR: u32 = 0o2;
const O_CREAT: u32 = 0o100;
const O_EXCL: u32 = 0o200;

/// What fstat reports as a queue's size: Linux's fixed size for the text
/// a queue's file in its mqueue filesystem reads as (`MqFile::read`).
const QUEUE_FILE_SIZE: usize = 80;

/// The length of a SIGEV_THREAD cookie.
pub const COOKIE_LEN: usize = 32;

/// How a registration asks to be told (sigev_notify).
#[derive(Debug)]
pub enum Method {
    /// SIGEV_NONE.
    Nothing,
    /// SIGEV_SIGNAL, with sigev_signo.
    Signal(u32),
    /// SIGEV_THREAD.
    Thread(Delivery),
}

/// What a SIGEV_THREAD registration sends: one message to the C library's
/// notification queue, whose thread runs the caller's function. The message
/// and its place in that queue are allocated at registration, so sending it
/// cannot fail.
pub struct Delivery {
    queue: Arc<MessageQueue>,
    /// The cookie; `send` takes it.
    message: Option<Vec<u8>>,
}

/// The last byte of a SIGEV_THREAD message: a message arrived.
const NOTIFIED: u8 = 1;
/// The last byte of a SIGEV_THREAD message: the registration was removed.
const REMOVED: u8 = 2;

impl Delivery {
    /// EINVAL for a queue whose messages cannot be as long as the cookie: a
    /// receive needs room for mq_msgsize bytes only (mq_receive(3)).
    fn new(queue: Arc<MessageQueue>, cookie: &[u8; COOKIE_LEN]) -> Result<Self, u64> {
        if queue.msgsize < COOKIE_LEN {
            return Err(EINVAL as u64);
        }
        let mut message = Vec::new();
        message.try_reserve_exact(COOKIE_LEN).map_err(|_| ENOMEM as u64)?;
        message.extend_from_slice(cookie);
        queue.inner.lock().msgs.try_reserve_notification()?;
        Ok(Self { queue, message: Some(message) })
    }

    /// Send the cookie with `event` as its last byte. The caller holds no
    /// queue's `inner`; `deferred` says it holds PROCESS_MANAGER.
    fn send(mut self, event: u8, deferred: bool) {
        let Some(mut message) = self.message.take() else { return };
        message[COOKIE_LEN - 1] = event;
        let mut inner = self.queue.inner.lock();
        inner.msgs.push_reserved(0, message);
        self.queue.changed(&inner);
        drop(inner);
        if deferred {
            self.queue.receivers.notify_all_deferred();
        } else {
            self.queue.receivers.notify_all();
        }
    }
}

impl Drop for Delivery {
    /// A registration that was refused sends nothing: its place goes back.
    fn drop(&mut self) {
        if self.message.is_some() {
            self.queue.inner.lock().msgs.unreserve();
        }
    }
}

impl core::fmt::Debug for Delivery {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "Delivery(ino={})", self.queue.ino)
    }
}

/// An mq_notify registration.
#[derive(Debug)]
pub struct Registration {
    /// The registered process (its thread group ID).
    pub pid: u64,
    /// Its program image at registration (`Process::exec_id`).
    pub exec_id: u64,
    pub value: u64,
    pub method: Method,
}

/// The part of a queue its lock guards.
#[derive(Debug)]
pub struct MqInner {
    pub mode: u32,
    pub uid: crate::fs::attrs::Kuid,
    pub gid: crate::fs::attrs::Kgid,
    pub msgs: MessageStore<Caller>,
    pub notify: Option<Registration>,
}

/// A send or a receive that waits, as the threads that serve the queue see it.
pub struct Caller {
    /// The thread's words, which hold its rank. None for a kernel thread.
    thread: Option<Arc<crate::signal::ThreadSignals>>,
    deadline: IpcDeadline,
}

impl Caller {
    /// The calling thread, which waits until `deadline`.
    fn until(deadline: &IpcDeadline) -> Self {
        Self { thread: crate::task::thread::share_current_thread_signals(), deadline: *deadline }
    }
}

impl Waiter for Caller {
    type Moment = Moment;

    fn rank(&self) -> i8 {
        self.thread.as_ref().map_or(0, |thread| thread.usage.rank())
    }

    fn now() -> Moment {
        Moment::now()
    }

    fn timed_out(&self, now: &Moment) -> bool {
        self.deadline.reached_at(now)
    }

    fn with_ranks_held<R>(look: impl FnOnce() -> R) -> R {
        crate::task::scheduler::with_ranks_held(look)
    }
}

impl core::fmt::Debug for Caller {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "Caller(until={:?})", self.deadline)
    }
}

/// A message queue.
pub struct MessageQueue {
    ino: u64,
    maxmsg: usize,
    msgsize: usize,
    /// The real user charged for the queue, and the bytes charged.
    charge: (crate::fs::attrs::Kuid, u64),
    /// Cleared by mq_unlink: fstat then reports no links.
    linked: AtomicBool,
    /// The number of messages queued, stored under `inner` after each
    /// change, for poll.
    depth: AtomicUsize,
    /// How many messages have been handed to waiting receives, and how many
    /// of waiting sends have been queued, stored under `inner` after each one.
    handovers: AtomicU64,
    admissions: AtomicU64,
    /// How many times messages were queued, and how many times they were taken
    /// from the queue, for edge-triggered epoll.
    arrivals: AtomicU64,
    departures: AtomicU64,
    /// The last send or receive, in CLOCK_REALTIME nanoseconds: fstat's
    /// st_atime, st_mtime and st_ctime.
    changed_ns: AtomicI64,
    inner: IrqSafeMutex<MqInner>,
    /// Threads waiting for room, and threads waiting for a message. A wait
    /// rechecks `admissions` or `handovers`, which its waker stores before it
    /// wakes. Which of them the change was for is in `inner`, so all of them
    /// are woken to look.
    senders: WaitQueue,
    receivers: WaitQueue,
    /// Who polls a descriptor of it.
    pollers: Arc<WaitQueue>,
}

fn realtime_ns() -> i64 {
    let (sec, nsec) = crate::time::get_real_time_ns();
    sec.saturating_mul(1_000_000_000).saturating_add(nsec)
}

impl MessageQueue {
    fn new(
        maxmsg: usize, msgsize: usize, mode: u32, uid: crate::fs::attrs::Kuid, gid: crate::fs::attrs::Kgid, charge: (crate::fs::attrs::Kuid, u64), pollers: Arc<WaitQueue>,
    ) -> Self {
        Self {
            ino: NEXT_INO.fetch_add(1, Ordering::Relaxed),
            maxmsg,
            msgsize,
            charge,
            linked: AtomicBool::new(true),
            depth: AtomicUsize::new(0),
            handovers: AtomicU64::new(0),
            admissions: AtomicU64::new(0),
            arrivals: AtomicU64::new(0),
            departures: AtomicU64::new(0),
            changed_ns: AtomicI64::new(realtime_ns()),
            inner: IrqSafeMutex::new(MqInner {
                mode,
                uid,
                gid,
                msgs: MessageStore::new(maxmsg),
                notify: None,
            }),
            senders: WaitQueue::new(),
            receivers: WaitQueue::new(),
            pollers,
        }
    }

    pub fn ino(&self) -> u64 {
        self.ino
    }

    pub fn msgsize(&self) -> usize {
        self.msgsize
    }

    fn attr(&self, inner: &MqInner, nonblock: bool) -> MqAttr {
        MqAttr {
            mq_flags: if nonblock { store::O_NONBLOCK } else { 0 },
            mq_maxmsg: self.maxmsg as i64,
            mq_msgsize: self.msgsize as i64,
            mq_curmsgs: inner.msgs.len() as i64,
            reserved: [0; 4],
        }
    }

    /// mq_getsetattr on descriptor `fd`: the attributes, with its O_NONBLOCK
    /// as mq_flags, and with `nonblock` the descriptor's O_NONBLOCK set from
    /// it. The flag is read and set in one atomic step on the description
    /// word that F_SETFL also changes, which leaves the word's other flags
    /// alone, so neither call can undo the other; the queue's lock makes the
    /// reported attributes and that step one snapshot.
    pub fn getsetattr(&self, fd: &FileDescriptor, nonblock: Option<bool>) -> MqAttr {
        let inner = self.inner.lock();
        let flags = match nonblock {
            Some(nonblock) => fd.update_status_flags(
                status_flags::O_NONBLOCK,
                if nonblock { status_flags::O_NONBLOCK } else { 0 },
            ),
            None => fd.status_flags(),
        };
        self.attr(&inner, flags & status_flags::O_NONBLOCK != 0)
    }

    /// Record that `inner`'s messages changed, and tell the polls.
    fn changed(&self, inner: &MqInner) {
        // The depth first (`IpcFile::changes`).
        self.depth.store(inner.msgs.len(), Ordering::Release);
        // Both can have moved: a place that a receive made can have gone to a
        // waiting send at once.
        let (queued, taken) = inner.msgs.passed();
        for (count, now) in [(&self.arrivals, queued), (&self.departures, taken)] {
            let new = now - count.load(Ordering::Relaxed);
            if new != 0 {
                count.fetch_add(new, Ordering::Release);
            }
        }
        self.handovers.store(inner.msgs.handovers(), Ordering::Release);
        self.admissions.store(inner.msgs.admissions(), Ordering::Release);
        self.changed_ns.store(realtime_ns(), Ordering::Relaxed);
        self.pollers.notify_all_deferred();
    }

    /// Queue `msg`, waiting for room (POSIX mq_send, mq_timedsend). The
    /// deadline counts only when the call would wait. `sender` is the calling
    /// process's thread group ID and real user ID.
    pub fn send(
        &self,
        msg: Vec<u8>,
        prio: u32,
        nonblock: bool,
        deadline: &IpcDeadline,
        sender: Sender,
    ) -> Result<(), u64> {
        let mut inner = self.inner.lock();
        let msg = match inner.msgs.push(prio, msg) {
            Ok(notifies) => {
                self.changed(&inner);
                let notify = if notifies { inner.notify.take() } else { None };
                drop(inner);
                self.receivers.notify_all();
                if let Some(n) = notify {
                    notify_arrival(n, sender);
                }
                return Ok(());
            }
            Err(Refused::NoMemory(_)) => return Err(ENOMEM as u64),
            Err(Refused::Full(back)) => back,
        };
        if nonblock {
            return Err(EAGAIN as u64);
        }
        // From here the receive that makes room queues the message when this
        // send is first in line and still has time (`MessageStore::admit`). A
        // wait that timed out or was interrupted looks whether that happened
        // before it gives up, though the thread may run long after. POSIX
        // mq_timedsend: the wait "shall be terminated when the specified timeout
        // expires", so room made later is for others.
        let ticket = inner.msgs.start_sending(Caller::until(deadline), prio, msg, sender)?;
        let mut seen = inner.msgs.admissions();
        drop(inner);
        loop {
            let end = wait_on(&self.senders, deadline, || self.admissions.load(Ordering::Acquire) == seen);
            let mut inner = self.inner.lock();
            if !inner.msgs.is_sending(ticket) {
                return Ok(());
            }
            if let Some(errno) = gave_up(end, inner.msgs.was_too_late(ticket), deadline) {
                let unsent = inner.msgs.stop_sending(ticket);
                drop(inner);
                drop(unsent);
                return Err(errno);
            }
            seen = inner.msgs.admissions();
        }
    }

    /// Take the oldest message of the highest priority, waiting for one
    /// (POSIX mq_receive, mq_timedreceive).
    pub fn receive(&self, nonblock: bool, deadline: &IpcDeadline) -> Result<(Vec<u8>, u32), u64> {
        let mut inner = self.inner.lock();
        if let Some(message) = inner.msgs.pop() {
            let admitted = inner.msgs.admit();
            self.changed(&inner);
            let notify = match admitted {
                Some(admitted) if admitted.was_empty => inner.notify.take().map(|n| (n, admitted.from)),
                _ => None,
            };
            drop(inner);
            if admitted.is_some() {
                self.senders.notify_all();
            }
            if let Some((n, from)) = notify {
                notify_arrival(n, from);
            }
            return Ok(message);
        }
        if nonblock {
            return Err(EAGAIN as u64);
        }
        // From here a message that arrives is handed to the first receive in
        // line (`MessageStore`), so this one leaves only with its own message
        // or, when it has none, with its wait's error.
        let ticket = inner.msgs.start_waiting(Caller::until(deadline))?;
        let mut seen = inner.msgs.handovers();
        drop(inner);
        loop {
            let end = wait_on(&self.receivers, deadline, || self.handovers.load(Ordering::Acquire) == seen);
            let mut inner = self.inner.lock();
            if let Some(message) = inner.msgs.take_handed(ticket) {
                self.changed(&inner);
                return Ok(message);
            }
            if let Some(errno) = gave_up(end, inner.msgs.was_too_late(ticket), deadline) {
                inner.msgs.stop_waiting(ticket);
                return Err(errno);
            }
            seen = inner.msgs.handovers();
        }
    }

    /// mq_notify from process `pid`: register it, EBUSY when a process is
    /// already registered, or with no `request` remove its registration, if
    /// it has one.
    pub fn set_notify(&self, pid: u64, request: Option<Registration>) -> Result<(), u64> {
        let mut inner = self.inner.lock();
        let Some(request) = request else {
            let removed = inner.notify.take_if(|n| n.pid == pid);
            drop(inner);
            if let Some(n) = removed {
                removed_without_notifying(n, false);
            }
            return Ok(());
        };
        if inner.notify.is_some() {
            // Dropping the refused request locks its notification queue.
            drop(inner);
            drop(request);
            return Err(EBUSY as u64);
        }
        inner.notify = Some(request);
        Ok(())
    }
}

/// The errno of a call whose wait ended without a wake, or that was `too_late`
/// for what woke it (`MessageStore::was_too_late`).
///
/// A signal can make the thread repeat the call (signal(7), SA_RESTART), and a
/// call that comes with its deadline behind it still takes what is there (POSIX
/// mq_timedreceive and mq_timedsend). So a call whose time has run out is not
/// repeated: it would take a message or a place that came too late for it.
fn gave_up(end: WaitEnd, too_late: bool, deadline: &IpcDeadline) -> Option<u64> {
    match end {
        WaitEnd::Woken => too_late.then_some(ETIMEDOUT as u64),
        WaitEnd::TimedOut => Some(ETIMEDOUT as u64),
        WaitEnd::Interrupted(errno) if errno == RESTART_CALL as u64 && (too_late || deadline.reached()) => {
            Some(ETIMEDOUT as u64)
        }
        WaitEnd::Interrupted(errno) => Some(errno),
    }
}

/// Tell the registered process that a message arrived on the empty queue.
/// `sender` is the process that sent it, which the signal's siginfo names
/// (mq_notify(3)). The registration is spent, whatever became of the process.
fn notify_arrival(n: Registration, sender: Sender) {
    match n.method {
        Method::Nothing => {}
        Method::Signal(signo) => {
            let from = crate::signal::origin::Origin::From {
                code: crate::signal::constants::SI_MESGQ,
                process: ProcessId::new(sender.0),
                user: sender.1,
                word: n.value,
            };
            // An error means the process has exited or run another program.
            let _ = crate::syscall::signal::send_kernel_signal(ProcessId::new(n.pid), signo, from, n.exec_id);
        }
        Method::Thread(delivery) => delivery.send(NOTIFIED, false),
    }
}

/// End a registration that notified nobody. The C library's thread is told,
/// so that it can forget the caller's function; the other methods have
/// nothing to undo. `deferred` says the caller holds PROCESS_MANAGER.
fn removed_without_notifying(n: Registration, deferred: bool) {
    if let Method::Thread(delivery) = n.method {
        delivery.send(REMOVED, deferred);
    }
}

impl Drop for MessageQueue {
    fn drop(&mut self) {
        MQ_USAGE.lock().release(self.charge.0, self.charge.1);
    }
}

/// The permission bits mq_open's access mode needs: EINVAL for O_ACCMODE.
fn wanted_access(oflag: u32) -> Result<u32, u64> {
    match oflag & O_ACCMODE {
        O_RDONLY => Ok(4),
        O_WRONLY => Ok(2),
        O_RDWR => Ok(6),
        _ => Err(EINVAL as u64),
    }
}

/// Who creates a queue: the real user charged for it and their
/// RLIMIT_MSGQUEUE.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Creator {
    pub uid: crate::fs::attrs::Kuid,
    pub limit: u64,
}

/// Prepare the descriptor for `name` (checked, without its slash). A new
/// queue is linked only after the descriptor and the queue are ready.
fn open(
    name: &[u8],
    oflag: u32,
    mode: u32,
    attr: Option<MqAttr>,
    cred: &Credentials,
    creator: Creator,
    fd_oflag: u32,
) -> Result<FileDescriptor, u64> {
    let wanted = wanted_access(oflag)?;
    let descriptor = |queue| {
        let file: Arc<dyn IpcFile> =
            Arc::try_new(MqFile::new(queue)).map_err(|_| ENOMEM as u64)?;
        FileDescriptor::try_opened(FdKind::Ipc(file), fd_oflag)
    };
    let ipc = crate::ipc::namespace::current();
    let mut names = ipc.queues().lock();
    if let Some(queue) = names.get(name) {
        if oflag & (O_CREAT | O_EXCL) == O_CREAT | O_EXCL {
            return Err(EEXIST as u64);
        }
        let (uid, gid, mode) = {
            let inner = queue.inner.lock();
            (inner.uid, inner.gid, inner.mode)
        };
        if !cred.may(crate::fs::attrs::InodeAttrs::of(mode, uid, gid), wanted) {
            return Err(EACCES as u64);
        }
        return descriptor(queue.clone());
    }
    if oflag & O_CREAT == 0 {
        return Err(ENOENT as u64);
    }
    let privileged = cred.has(crate::process::capability::SYS_RESOURCE, crate::process::user_ns::Over::First);
    let (maxmsg, msgsize) = store::check_attr(attr.as_ref(), privileged)?;
    let charge = (creator.uid, MessageStore::<Caller>::footprint(maxmsg, msgsize));
    let pollers = Arc::try_new(WaitQueue::new()).map_err(|_| ENOMEM as u64)?;
    MQ_USAGE.lock().charge(charge.0, charge.1, creator.limit, privileged)?;
    // From here a failure drops the queue, whose Drop releases the charge.
    let queue = MessageQueue::new(maxmsg, msgsize, mode & 0o777 & !cred.umask, cred.euid, cred.egid, charge, pollers);
    let queue = Arc::try_new(queue).map_err(|_| ENOMEM as u64)?;
    let entry = descriptor(queue.clone())?;
    names.insert(name, queue).map_err(|(errno, _)| errno)?;
    Ok(entry)
}

/// mq_unlink of `name` as `cred`: only the queue's owner or CAP_FOWNER may remove
/// it. The queue directory is sticky on Linux, so another user's unlink is
/// EPERM there, which this follows.
pub(crate) fn unlink(name: &[u8], cred: &Credentials) -> Result<(), u64> {
    let ipc = crate::ipc::namespace::current();
    let mut names = ipc.queues().lock();
    let queue = names.get(name).ok_or(ENOENT as u64)?;
    let attrs = {
        let inner = queue.inner.lock();
        crate::fs::attrs::InodeAttrs::of(inner.mode, inner.uid, inner.gid)
    };
    if !cred.owns(attrs) {
        return Err(EPERM as u64);
    }
    let removed = names.remove(name);
    drop(names);
    if let Some(queue) = removed {
        queue.linked.store(false, Ordering::Release);
    }
    Ok(())
}

/// An open file description's reference to a queue, and its read position
/// in the queue's status text.
pub struct MqFile(pub Arc<MessageQueue>, AtomicU64);

impl MqFile {
    pub fn new(queue: Arc<MessageQueue>) -> Self {
        Self(queue, AtomicU64::new(0))
    }
}

impl core::fmt::Debug for MqFile {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "MqFile(ino={})", self.0.ino)
    }
}

/// A queue's status text, as a read of its file in Linux's mqueue
/// filesystem gives it.
struct StatusText {
    bytes: [u8; QUEUE_FILE_SIZE],
    len: usize,
}

impl core::fmt::Write for StatusText {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        let end = self.len.checked_add(s.len()).filter(|&end| end <= self.bytes.len()).ok_or(core::fmt::Error)?;
        self.bytes[self.len..end].copy_from_slice(s.as_bytes());
        self.len = end;
        Ok(())
    }
}

impl MessageQueue {
    /// The status text: the bytes of the messages queued, and the
    /// registration's notification method (sigev_notify), signal and
    /// process, each 0 with no registration (Linux's format).
    fn status_text(&self) -> StatusText {
        use crate::signal::timers::{SIGEV_NONE, SIGEV_SIGNAL, SIGEV_THREAD};
        let inner = self.inner.lock();
        let bytes = inner.msgs.bytes();
        let (notify, signo, pid) = match &inner.notify {
            None => (0, 0, 0),
            Some(n) => match n.method {
                Method::Nothing => (SIGEV_NONE, 0, n.pid),
                Method::Signal(signo) => (SIGEV_SIGNAL, signo, n.pid),
                Method::Thread(_) => (SIGEV_THREAD, 0, n.pid),
            },
        };
        drop(inner);
        let mut text = StatusText { bytes: [0; QUEUE_FILE_SIZE], len: 0 };
        let _ = core::fmt::Write::write_fmt(
            &mut text,
            format_args!("QSIZE:{bytes:<10} NOTIFY:{notify:<5} SIGNO:{signo:<5} NOTIFY_PID:{pid:<6}\n"),
        );
        text
    }
}

impl IpcFile for MqFile {
    fn as_any(&self) -> &dyn core::any::Any {
        self
    }

    fn fill_stat(&self, st: &mut crate::syscall::fs::Stat) {
        let inner = self.0.inner.lock();
        st.st_ino = self.0.ino;
        st.st_mode = 0o100000 | inner.mode;
        st.st_nlink = self.0.linked.load(Ordering::Acquire).into();
        st.st_uid = inner.uid;
        st.st_gid = inner.gid;
        st.st_size = QUEUE_FILE_SIZE as i64;
        st.st_blksize = 4096;
        let changed = self.0.changed_ns.load(Ordering::Relaxed);
        let (sec, nsec) = (changed.div_euclid(1_000_000_000), changed.rem_euclid(1_000_000_000));
        st.st_atime = sec;
        st.st_atime_nsec = nsec;
        st.st_mtime = sec;
        st.st_mtime_nsec = nsec;
        st.st_ctime = sec;
        st.st_ctime_nsec = nsec;
    }

    /// Linux's MQUEUE_MAGIC, the filesystem its queues live in.
    fn statfs_magic(&self) -> u64 {
        0x19800202
    }

    /// read(2) gives the queue's status text from this description's
    /// position, which the read advances.
    fn read(&self, buf: u64, count: usize) -> Result<u64, u64> {
        let text = self.0.status_text();
        let at = (self.1.load(Ordering::Acquire) as usize).min(text.len);
        let n = count.min(text.len - at);
        crate::syscall::userptr::write_user_bytes(buf, text.bytes[at..].as_ptr(), n)?;
        self.1.fetch_add(n as u64, Ordering::AcqRel);
        Ok(n as u64)
    }

    fn poll_events(&self) -> i16 {
        const POLLIN: i16 = 0x1;
        const POLLOUT: i16 = 0x4;
        const POLLRDNORM: i16 = 0x40;
        const POLLWRNORM: i16 = 0x100;
        let depth = self.0.depth.load(Ordering::Acquire);
        let mut events = 0;
        if depth != 0 {
            events |= POLLIN | POLLRDNORM;
        }
        if depth < self.0.maxmsg {
            events |= POLLOUT | POLLWRNORM;
        }
        events
    }

    fn poll_queue(&self) -> Option<Arc<WaitQueue>> {
        Some(self.0.pollers.clone())
    }

    fn changes(&self) -> Option<(u64, u64)> {
        Some((self.0.arrivals.load(Ordering::Acquire), self.0.departures.load(Ordering::Acquire)))
    }

    /// Any close by the registered process removes its registration
    /// (POSIX), including the closes of exit and exec. `pid` is the closing
    /// process's thread group ID (`ipc::object::close_owner`), whichever of
    /// its threads closed. This runs under PROCESS_MANAGER.
    fn on_close(&self, pid: ProcessId) {
        let removed = self.0.inner.lock().notify.take_if(|n| n.pid == pid.as_u64());
        if let Some(n) = removed {
            removed_without_notifying(n, true);
        }
    }
}
