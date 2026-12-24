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
//! `MQ_USAGE`, when a queue is freed.

mod calls;
pub mod dev;
pub mod store;

pub use self::calls::{
    sys_mq_getsetattr, sys_mq_notify, sys_mq_open, sys_mq_timedreceive, sys_mq_timedsend, sys_mq_unlink,
};

use self::store::{MessageStore, MqAttr, NameTable, Usage};
use super::fd::{status_flags, FdKind, FileDescriptor};
use super::object::IpcFile;
use super::wait::IpcDeadline;
use crate::fs::permissions::Credentials;
use crate::irq_safe_mutex::IrqSafeMutex;
use crate::process::ProcessId;
use crate::syscall::errno::{EACCES, EEXIST, EINVAL, ENOENT, ENOMEM, EPERM};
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

/// What a SIGEV_THREAD registration sends.
#[derive(Debug)]
pub struct Delivery;

impl Delivery {
    fn new(queue: Arc<MessageQueue>, cookie: &[u8; COOKIE_LEN]) -> Result<Self, u64> {
        todo!()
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
    pub uid: u32,
    pub gid: u32,
    pub msgs: MessageStore,
    pub notify: Option<Registration>,
}

/// A message queue.
pub struct MessageQueue {
    ino: u64,
    maxmsg: usize,
    msgsize: usize,
    /// The real user charged for the queue, and the bytes charged.
    charge: (u32, u64),
    /// Cleared by mq_unlink: fstat then reports no links.
    linked: AtomicBool,
    /// The number of messages queued, stored under `inner` after each
    /// change, for poll.
    depth: AtomicUsize,
    /// The last send or receive, in CLOCK_REALTIME nanoseconds: fstat's
    /// st_atime, st_mtime and st_ctime.
    changed_ns: AtomicI64,
    inner: IrqSafeMutex<MqInner>,
}

fn realtime_ns() -> i64 {
    let (sec, nsec) = crate::time::get_real_time_ns();
    sec.saturating_mul(1_000_000_000).saturating_add(nsec)
}

impl MessageQueue {
    fn new(maxmsg: usize, msgsize: usize, mode: u32, uid: u32, gid: u32, charge: (u32, u64)) -> Self {
        Self {
            ino: NEXT_INO.fetch_add(1, Ordering::Relaxed),
            maxmsg,
            msgsize,
            charge,
            linked: AtomicBool::new(true),
            depth: AtomicUsize::new(0),
            changed_ns: AtomicI64::new(realtime_ns()),
            inner: IrqSafeMutex::new(MqInner {
                mode,
                uid,
                gid,
                msgs: MessageStore::new(maxmsg),
                notify: None,
            }),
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

    /// `sender` is the calling process's thread group ID and real user ID, and
    /// `me` the calling thread.
    pub fn send(
        &self,
        msg: Vec<u8>,
        prio: u32,
        nonblock: bool,
        deadline: &IpcDeadline,
        sender: (u64, u32),
        me: u64,
    ) -> Result<(), u64> {
        todo!()
    }

    pub fn receive(&self, nonblock: bool, deadline: &IpcDeadline, me: u64) -> Result<(Vec<u8>, u32), u64> {
        todo!()
    }

    /// mq_notify from process `pid`.
    pub fn set_notify(&self, pid: u64, request: Option<Registration>) -> Result<(), u64> {
        todo!()
    }
}

/// `deferred` says the caller holds PROCESS_MANAGER.
fn removed_without_notifying(n: Registration, deferred: bool) {
    todo!()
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
    pub uid: u32,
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
        if !cred.may(crate::fs::attrs::InodeAttrs::new(mode, uid, gid), wanted) {
            return Err(EACCES as u64);
        }
        return descriptor(queue.clone());
    }
    if oflag & O_CREAT == 0 {
        return Err(ENOENT as u64);
    }
    let privileged = cred.euid == 0;
    let (maxmsg, msgsize) = store::check_attr(attr.as_ref(), privileged)?;
    let charge = (creator.uid, store::queue_bytes(maxmsg, msgsize));
    MQ_USAGE.lock().charge(charge.0, charge.1, creator.limit, privileged)?;
    // From here a failure drops the queue, whose Drop releases the charge.
    let queue = MessageQueue::new(maxmsg, msgsize, mode & 0o777 & !cred.umask, cred.euid, cred.egid, charge);
    let queue = Arc::try_new(queue).map_err(|_| ENOMEM as u64)?;
    let entry = descriptor(queue.clone())?;
    names.insert(name, queue).map_err(|(errno, _)| errno)?;
    Ok(entry)
}

/// mq_unlink of `name` as `cred`: only the queue's owner or root may remove
/// it. The queue directory is sticky on Linux, so another user's unlink is
/// EPERM there, which this follows.
pub(crate) fn unlink(name: &[u8], cred: &Credentials) -> Result<(), u64> {
    let ipc = crate::ipc::namespace::current();
    let mut names = ipc.queues().lock();
    let queue = names.get(name).ok_or(ENOENT as u64)?;
    let owner = queue.inner.lock().uid;
    if cred.euid != 0 && cred.euid != owner {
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
