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
use spin::Mutex;

use super::errno;
use super::multiplex::with_mask;
use super::SyscallResult;
use crate::ipc::fd::{flags, FdKind, FileDescriptor, OpenFileDescription};
use crate::task::waitqueue::WaitQueueHead;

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
const EPOLLONESHOT: u32 = 1 << 30;
const EPOLLET: u32 = 1 << 31;

/// A change count an interest has never seen.
const NEVER_SEEN: u64 = u64::MAX;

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

/// One watched file.
#[derive(Clone)]
struct Interest {
    fd: i32,
    file: Weak<OpenFileDescription>,
    events: u32,
    data: u64,
    /// EPOLLET: the file's receive-side and send-side change counts when this
    /// interest last looked (sockets, pipes and FIFOs keep them).
    last_rx: u64,
    last_tx: u64,
    /// EPOLLONESHOT: reported, and waiting for EPOLL_CTL_MOD.
    disabled: bool,
    /// Changed by EPOLL_CTL_MOD.
    gen: u64,
}

struct Interests {
    entries: Vec<Interest>,
    next_gen: u64,
}

impl Interests {
    fn next_gen(&mut self) -> u64 {
        self.next_gen += 1;
        self.next_gen
    }

    /// Forget interests whose file is closed everywhere.
    fn prune(&mut self) {
        self.entries.retain(|entry| entry.file.strong_count() != 0);
    }

    fn find(&mut self, fd: i32, file: &FileDescriptor) -> Option<&mut Interest> {
        self.entries
            .iter_mut()
            .find(|entry| entry.fd == fd && file.refers_to(&entry.file))
    }
}

/// An epoll instance: what `FdKind::Epoll` refers to.
pub struct EpollInstance {
    interests: Mutex<Interests>,
    /// Threads in epoll_wait; EPOLL_CTL_ADD and MOD wake them.
    waiters: Arc<WaitQueueHead>,
}

impl EpollInstance {
    fn new() -> Result<Arc<Self>, i32> {
        let waiters = Arc::try_new(WaitQueueHead::new()).map_err(|_| errno::ENOMEM)?;
        Arc::try_new(EpollInstance {
            interests: Mutex::new(Interests {
                entries: Vec::new(),
                next_gen: 0,
            }),
            waiters,
        })
        .map_err(|_| errno::ENOMEM)
    }

    fn ctl(&self, op: i32, fd: i32, file: &FileDescriptor, events: u32, data: u64) -> Result<(), i32> {
        let mut interests = self.interests.lock();
        match op {
            EPOLL_CTL_ADD => {
                if interests.find(fd, file).is_some() {
                    return Err(errno::EEXIST);
                }
                if interests.entries.len() == interests.entries.capacity()
                    && !interests.entries.iter().any(|entry| entry.file.strong_count() == 0)
                {
                    interests.entries.try_reserve(1).map_err(|_| errno::ENOMEM)?;
                }
                interests.prune();
                let gen = interests.next_gen();
                super::staging::push_reserved(&mut interests.entries, Interest {
                    fd,
                    file: file.description_ref(),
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
                let entry = interests.find(fd, file).ok_or(errno::ENOENT)?;
                // Modifying an interest re-arms it, one-shot or edge-triggered.
                entry.events = events;
                entry.data = data;
                entry.last_rx = NEVER_SEEN;
                entry.last_tx = NEVER_SEEN;
                entry.disabled = false;
                entry.gen = gen;
            }
            EPOLL_CTL_DEL => {
                interests.prune();
                let before = interests.entries.len();
                interests
                    .entries
                    .retain(|entry| !(entry.fd == fd && file.refers_to(&entry.file)));
                if interests.entries.len() == before {
                    return Err(errno::ENOENT);
                }
            }
            _ => return Err(errno::EINVAL),
        }
        Ok(())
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
        if let FdKind::Epoll(target) = &file.kind {
            if Arc::ptr_eq(target, &epoll) {
                return Err(errno::EINVAL);
            }
        }
        // The event is read with PM released: a fault here may need it.
        let (events, data) = if op != EPOLL_CTL_DEL {
            let event: EpollEvent = super::userptr::copy_from_user(event_ptr as *const EpollEvent)
                .map_err(|e| e as i32)?;
            (event.events, event.data)
        } else {
            (0, 0)
        };
        epoll.ctl(op, fd, &file, events, data)?;
        drop(file);
        if op != EPOLL_CTL_DEL {
            // A waiter re-reads the interests, and reports one already ready.
            epoll.waiters.wake_up();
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
        wait(epfd, events_ptr, maxevents, timeout).map_err(|errno| errno as u64)
    });
    match result {
        Ok(count) => SyscallResult::Ok(count),
        Err(errno) => SyscallResult::Err(errno),
    }
}

fn wait(epfd: i32, events_ptr: u64, maxevents: i32, timeout: i32) -> Result<u64, i32> {
    todo!()
}
