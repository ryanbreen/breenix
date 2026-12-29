//! What a thread leaves in its memory as it ends, or executes a program, for
//! the others that run on that memory or map it: the robust futexes it held
//! (`robust`), and the word of CLONE_CHILD_CLEARTID and set_tid_address(2).
//!
//! A thread that ends itself does it in its own exit. One that another ends has
//! no exit of its own, so whoever ends it does it, once the thread has left its
//! CPU and before its memory goes.

use super::errno::{EFAULT, EINVAL, EPERM, ESRCH};
use super::futex::wake_in;
use super::robust::{let_go, Memory, HEAD_SIZE};
use super::userptr::{cmpxchg_user_u32, copy_from_user, copy_to_user, read_user_u32};
use super::SyscallResult;
use crate::memory::address_space::AddressSpace;
use crate::memory::foreign;
use crate::process::process::Process;
use crate::process::ProcessId;
use alloc::sync::Arc;

/// What a row leaves.
pub(crate) struct Left {
    /// The number that its lock words hold: gettid(2)'s.
    tid: u32,
    robust_list: Option<u64>,
    tid_word: Option<u64>,
}

impl Left {
    /// What `row` leaves, taken from it, so that it is done once. Its word is
    /// cleared for others that run on the memory. PROCESS_MANAGER held.
    pub(crate) fn take(row: &mut Process) -> Option<Self> {
        let robust_list = row.robust_list.take();
        let tid_word = row.clear_child_tid.take();
        if robust_list.is_none() && tid_word.is_none() {
            return None;
        }
        let others = row.address_space.as_ref().is_some_and(|space| space.rows() > 1);
        let tid = row.pid_ns.number(row.id) as u32;
        Some(Self { tid, robust_list, tid_word: tid_word.filter(|_| others) })
    }

    /// The calling thread, whose row left this, ends or changes its memory.
    pub(crate) fn settle(self) {
        let Some(space) = crate::memory::address_space::current() else {
            return;
        };
        if let Some(head) = self.robust_list {
            let_go(&Own(&space), head, self.tid);
        }
        if let Some(word) = self.tid_word {
            let _ = copy_to_user(word as *mut u32, &0u32);
            wake_in(&space, word, u32::MAX);
        }
    }
}

/// `pid`'s thread was ended by another, and will not run again: settle what it
/// leaves. The caller holds no lock and may wait.
pub(crate) fn settle_ended(pid: ProcessId) {
    if !crate::arch_interrupts_enabled() {
        return;
    }
    let left = crate::process::with_process_manager(|manager| {
        let row = manager.get_process_mut(pid)?;
        let space = row.address_space.clone()?;
        let thread = row.main_thread.as_ref()?.id;
        let mut left = Left::take(row)?;
        // The threads of a process that is ending have nobody to tell.
        left.tid_word = left.tid_word.filter(|_| space.is_lent());
        (left.robust_list.is_some() || left.tid_word.is_some()).then_some((left, space, thread))
    })
    .flatten();
    let Some((left, space, thread)) = left else {
        return;
    };
    // It may be in user mode until its CPU, which was told, switches away. That
    // takes microseconds; the list is walked all the same if it does not come.
    const LIMIT_NS: u64 = 100_000_000;
    let now = || {
        let (seconds, nanoseconds) = crate::time::get_monotonic_time_ns();
        seconds.saturating_mul(1_000_000_000).saturating_add(nanoseconds)
    };
    let start = now();
    while crate::task::scheduler::with_scheduler(|scheduler| scheduler.is_current_on_any_cpu(thread)).unwrap_or(false)
        && now().saturating_sub(start) < LIMIT_NS
    {
        core::hint::spin_loop();
    }
    if let Some(head) = left.robust_list {
        let_go(&Ended(&space), head, left.tid);
    }
    if let Some(word) = left.tid_word {
        if foreign::write(&space, word, &0u32.to_ne_bytes()) {
            wake_in(&space, word, u32::MAX);
        }
    }
}

/// The calling thread's own memory.
struct Own<'a>(&'a Arc<AddressSpace>);

impl Memory for Own<'_> {
    fn word(&self, at: u64) -> Option<u64> {
        copy_from_user(at as *const u64).ok()
    }
    fn lock(&self, at: u64) -> Option<u32> {
        read_user_u32(at).ok()
    }
    fn exchange(&self, at: u64, old: u32, new: u32) -> Option<bool> {
        cmpxchg_user_u32(at, old, new).ok()
    }
    fn wake(&self, at: u64) {
        wake_in(self.0, at, 1);
    }
}

/// The memory of a thread that another has ended.
struct Ended<'a>(&'a Arc<AddressSpace>);

impl Memory for Ended<'_> {
    fn word(&self, at: u64) -> Option<u64> {
        // A list can put a link anywhere, so also across two pages.
        let mut bytes = [0; 8];
        let first = (foreign::PAGE - at as usize % foreign::PAGE).min(bytes.len());
        let (head, tail) = bytes.split_at_mut(first);
        let read = foreign::read(self.0, at, head)
            && (tail.is_empty() || foreign::read(self.0, at.wrapping_add(first as u64), tail));
        read.then(|| u64::from_ne_bytes(bytes))
    }
    fn lock(&self, at: u64) -> Option<u32> {
        let mut bytes = [0; 4];
        foreign::read(self.0, at, &mut bytes).then(|| u32::from_ne_bytes(bytes))
    }
    fn exchange(&self, at: u64, old: u32, new: u32) -> Option<bool> {
        foreign::exchange_u32(self.0, at, old, new)
    }
    fn wake(&self, at: u64) {
        wake_in(self.0, at, 1);
    }
}

/// set_robust_list(head, size). The list is read when the thread ends, and
/// never before.
pub fn sys_set_robust_list(head: u64, size: u64) -> SyscallResult {
    if size != HEAD_SIZE {
        return SyscallResult::Err(EINVAL as u64);
    }
    let Some(tid) = crate::task::scheduler::current_thread_id() else {
        return SyscallResult::Err(ESRCH as u64);
    };
    crate::process::with_process_manager(|manager| {
        if let Some((_, row)) = manager.find_process_by_thread_mut(tid) {
            row.robust_list = (head != 0).then_some(head);
        }
    });
    SyscallResult::Ok(0)
}

/// get_robust_list(pid, head_ptr, size_ptr): the head that thread `pid` set, 0
/// for the caller; EPERM for one that the caller may not trace.
pub fn sys_get_robust_list(pid: i32, head_ptr: u64, size_ptr: u64) -> SyscallResult {
    let Some(tid) = crate::task::scheduler::current_thread_id() else {
        return SyscallResult::Err(ESRCH as u64);
    };
    let head = crate::process::with_process_manager(|manager| {
        let named = if pid == 0 {
            manager.find_process_by_thread(tid).map(|(own, _)| own)
        } else {
            u64::try_from(pid).ok().map(|pid| crate::task::thread::current_pid_ns().process(pid))
        };
        let named = named.filter(|&named| manager.get_process(named).is_some_and(|row| !row.is_terminated()));
        let named = named.ok_or(ESRCH)?;
        if pid != 0 && !crate::process::privilege::may_look(manager, named) {
            return Err(EPERM);
        }
        Ok(manager.get_process(named).and_then(|row| row.robust_list).unwrap_or(0))
    })
    .unwrap_or(Err(ESRCH));
    let stored = head.and_then(|head| {
        copy_to_user(size_ptr as *mut u64, &HEAD_SIZE)
            .and_then(|()| copy_to_user(head_ptr as *mut u64, &head))
            .map_err(|_| EFAULT)
    });
    match stored {
        Ok(()) => SyscallResult::Ok(0),
        Err(errno) => SyscallResult::Err(errno as u64),
    }
}
