//! System V IPC (XSI): message queues, semaphore sets and shared memory
//! segments, named by keys and identifiers.
//!
//! Each class keeps an IPC namespace's objects in one table behind an
//! `IrqSafeMutex`: `msg::SYSV_MSG`, `sem::SYSV_SEM`, and `shm::SYSV_SHM` for
//! the initial namespace, and `ipc::namespace::Tables` for another. A caller
//! names its own namespace's (`Caller`). A table is a leaf: no
//! code holding one takes PROCESS_MANAGER, the scheduler or user memory, so
//! callers read their credentials and copy user data in before locking, copy
//! out after unlocking, and wake sleepers after unlocking. A sleeper waits on
//! its object's `Waiters`, which outlives the object's removal. Two paths
//! take the SEM table inside PROCESS_MANAGER: clone with CLONE_SYSVSEM, and
//! a fatal signal's default action that ends the row under the lock (always
//! on ARM64, on x86-64 when the deferred-exit queue is full). The second
//! applies the row's SEM_UNDO adjustments there but wakes no one, since a
//! wake can take the scheduler lock, which ranks above PROCESS_MANAGER: it
//! lists the sets' sleepers (`OWED`), and `wake_deferred` wakes them from the
//! exit hooks that run with no lock held, or from the next semaphore call.

pub mod msg;
pub mod sem;
pub mod shm;
pub mod state;

use crate::fs::permissions::Credentials;
use crate::ipc::namespace::Ipc;
use crate::ipc::wait::{IpcDeadline, WaitEnd};
use crate::irq_safe_mutex::IrqSafeMutex;
use crate::process::capability as cap;
use crate::process::process::Process;
use crate::process::user_ns::{Over, UserNs};
use crate::process::ProcessId;
use crate::signal::constants::{NSIG, SIG_DFL};
use crate::syscall::errno::{EINTR, ENOMEM, ESRCH, RESTART_CALL};
use crate::task::waitqueue::WaitQueue;
use alloc::sync::Arc;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

pub use state::IpcPerm;

/// Whether `me` has the `wanted` access (mode bits) to an object. Takes no
/// lock, so a caller may hold a table.
pub(crate) fn access_granted(perm: &IpcPerm, me: &Caller, wanted: u32) -> bool {
    perm.permits(me.cred.euid, me.has(cap::IPC_OWNER), |gid| me.cred.in_group(gid), wanted)
}

/// Whether `me` gets the existing object of `perm` from an xxxget with
/// `flags`. Takes no lock.
pub(crate) fn get_granted(perm: &IpcPerm, me: &Caller, flags: u32) -> bool {
    perm.permits_get(me.cred.euid, me.has(cap::IPC_OWNER), |gid| me.cred.in_group(gid), flags)
}

/// Whether `me` may change or remove an object (IPC_SET and IPC_RMID): its owner
/// or creator, or CAP_SYS_ADMIN. Takes no lock.
pub(crate) fn control_granted(perm: &IpcPerm, me: &Caller) -> bool {
    perm.owned_by(me.cred.euid) || me.has(cap::SYS_ADMIN)
}

/// The calling process's real user ID, which SHM_LOCK charges, and its
/// RLIMIT_MEMLOCK. Takes PROCESS_MANAGER, so it is called with no table
/// locked.
pub(crate) fn lock_allowance() -> Result<(crate::fs::attrs::Kuid, u64), u64> {
    let tid = crate::task::scheduler::current_thread_id().ok_or(ESRCH as u64)?;
    crate::process::with_process_manager(|manager| {
        let (_, process) = manager.find_process_by_thread(tid)?;
        Some((process.cred.uid, process.limits.get(crate::process::limits::MEMLOCK).soft))
    })
    .flatten()
    .ok_or(ESRCH as u64)
}

/// The calling process, read before any table is locked: credentials and
/// the row come from PROCESS_MANAGER.
pub(crate) struct Caller {
    pub cred: Credentials,
    /// The process ID (thread group ID) of the first PID namespace.
    pub pid: i32,
    /// The calling task's row, which SEM_UNDO lists are kept by.
    pub row: u64,
    /// The IPC namespace its calls name objects in.
    ipc: Ipc,
    /// The user namespace that owns it.
    ipc_owner: UserNs,
}

impl Caller {
    /// Whether it holds `capability` over the IPC namespace.
    fn has(&self, capability: u32) -> bool {
        self.cred.has(capability, Over::Owner(&self.ipc_owner))
    }

    /// `read` with who the structures of a xxxctl are for.
    fn reading<T>(&self, read: impl FnOnce(&state::Reader<'_>) -> T) -> T {
        read(&state::Reader { own: &self.cred.user_ns, pid: &shown_pid })
    }

    pub fn msg(&self) -> &IrqSafeMutex<msg::Queues> {
        self.ipc.msg()
    }

    pub fn sem(&self) -> &IrqSafeMutex<sem::SemTable> {
        self.ipc.sem()
    }

    pub fn shm(&self) -> &IrqSafeMutex<shm::Segments> {
        self.ipc.shm()
    }
}

pub(crate) fn caller() -> Result<Caller, u64> {
    let cred = Credentials::current(false)?;
    let pid = crate::syscall::leaf::account_pid().unwrap_or(0) as i32;
    let (row, ipc, ipc_owner) = crate::task::scheduler::current_thread_id()
        .and_then(|tid| {
            crate::process::with_process_manager(|manager| {
                manager.find_process_by_thread(tid).map(|(row, p)| (row.as_u64(), p.namespaces.ipc(), p.namespaces.ipc_owner()))
            })
            .flatten()
        })
        .unwrap_or((0, Ipc::INITIAL, UserNs::FIRST));
    Ok(Caller { cred, pid, row, ipc, ipc_owner })
}

/// Process `pid` as the caller's PID namespace numbers it, 0 being none.
pub(crate) fn shown_pid(pid: i32) -> i32 {
    crate::task::thread::current_pid_ns().number(ProcessId::new(pid as u64)) as i32
}

/// The time the structures report, in seconds since the epoch.
pub(crate) fn now() -> i64 {
    crate::time::current_unix_time()
}

/// What a process sleeping on an object waits for: any change to the
/// object, or its removal.
pub(crate) struct Waiters {
    queue: WaitQueue,
    changes: AtomicU64,
    removed: AtomicBool,
    /// A change made under PROCESS_MANAGER that these sleepers have not
    /// been woken for yet: they are on `OWED`.
    wake_owed: AtomicBool,
    /// The next on `OWED`.
    next_owed: IrqSafeMutex<Option<Arc<Waiters>>>,
}

/// The sleepers owed a wake (`Waiters::owe_wake`), of any namespace: the
/// first, and each holds the next, so owing one allocates nothing. Taken
/// inside PROCESS_MANAGER, and before a `next_owed`.
static OWED: IrqSafeMutex<Option<Arc<Waiters>>> = IrqSafeMutex::new(None);

/// Whether `OWED` may hold any.
static WAKES_OWED: AtomicBool = AtomicBool::new(false);

impl Waiters {
    /// A new object's sleepers, or ENOMEM.
    pub fn new() -> Result<Arc<Waiters>, i32> {
        Arc::try_new(Waiters {
            queue: WaitQueue::new(),
            changes: AtomicU64::new(0),
            removed: AtomicBool::new(false),
            wake_owed: AtomicBool::new(false),
            next_owed: IrqSafeMutex::new(None),
        })
            .map_err(|_| ENOMEM)
    }

    /// The count of changes so far, read under the table lock by a caller
    /// that is about to sleep.
    pub fn seen(&self) -> u64 {
        self.changes.load(Ordering::SeqCst)
    }

    /// Note a change, under the table lock; `wake` it once the lock is gone.
    pub fn note_change(&self) {
        self.changes.fetch_add(1, Ordering::SeqCst);
    }

    /// Note the object's removal, under the table lock.
    pub fn note_removed(&self) {
        self.removed.store(true, Ordering::SeqCst);
        self.note_change();
    }

    pub fn is_removed(&self) -> bool {
        self.removed.load(Ordering::SeqCst)
    }

    /// Whether a call that slept on `slept` must fail with EIDRM on finding
    /// `found` by the same identifier: the object it slept on was removed,
    /// or the identifier now names another object, which it does once the
    /// sequence numbers wrap. Linux checks the object it slept on in the
    /// same way, not the identifier.
    pub fn gone(slept: &Option<Arc<Waiters>>, found: Option<&Arc<Waiters>>) -> bool {
        slept.as_ref().is_some_and(|w| w.is_removed() || found.is_none_or(|f| !Arc::ptr_eq(w, f)))
    }

    /// Wake every sleeper. Called with no table locked.
    pub fn wake(&self) {
        self.queue.notify_all();
    }

    /// Owe the sleepers a wake, for a caller that holds PROCESS_MANAGER and
    /// so may not wake them: `wake_deferred` does, later.
    fn owe_wake(self: Arc<Self>) {
        let mut first = OWED.lock();
        if !self.wake_owed.swap(true, Ordering::SeqCst) {
            *self.next_owed.lock() = first.take();
            *first = Some(self);
        }
        WAKES_OWED.store(true, Ordering::SeqCst);
    }

    fn take_owed_wake() -> Option<Arc<Self>> {
        let mut first = OWED.lock();
        let owed = first.take()?;
        *first = owed.next_owed.lock().take();
        owed.wake_owed.store(false, Ordering::SeqCst);
        Some(owed)
    }

    /// Room on the queue for `sleepers` registrations at once, so that a
    /// sleeper the object already counts registers without allocating. Takes
    /// the queue's lock, so it is called with no table locked. False when the
    /// queue cannot grow.
    pub fn try_reserve(&self, sleepers: usize) -> bool {
        self.queue.try_reserve_waiters(sleepers)
    }

    /// Sleep until a change after `seen`, the object's removal, `deadline`
    /// or a signal.
    pub fn wait(&self, seen: u64, deadline: &IpcDeadline) -> WaitEnd {
        crate::ipc::wait::wait_on(&self.queue, deadline, || self.seen() == seen && !self.is_removed())
    }
}

/// The errno of msgsnd and msgrcv when their wait ends with `error`: ENOMEM
/// when the wait could not reserve its place on the queue; otherwise EINTR
/// when a pending signal will run a handler or kill the process, whatever
/// SA_RESTART says, and RESTART_CALL for anything else, which the return path
/// turns into the call made again (after a job-control stop, once the process
/// continues). The answer rests on the pending signals, not on the stop state,
/// which a SIGCONT's default action can clear before this runs.
pub(crate) fn interrupted_unless_handled(error: u64) -> i32 {
    if error == ENOMEM as u64 {
        return ENOMEM;
    }
    let handled = crate::task::scheduler::current_thread_id().is_some_and(|tid| {
        crate::process::with_process_manager(|manager| {
            manager.find_process_by_thread(tid).is_some_and(|(_, p)| {
                let deliverable = p.signals.pending_set() & !p.signals.blocked();
                (1..=NSIG).filter(|&sig| deliverable & (1u64 << (sig - 1)) != 0).any(|sig| {
                    let action = p.signals.get_handler(sig);
                    action.is_handler()
                        || (action.handler == SIG_DFL && crate::signal::delivery::fatal_exit_code(sig).is_some())
                })
            })
        })
        .unwrap_or(false)
    });
    if handled {
        EINTR
    } else {
        RESTART_CALL
    }
}

/// Wake the sleepers of each semaphore set whose undo adjustments were
/// applied under PROCESS_MANAGER. Called with no lock held; allocates
/// nothing.
pub(crate) fn wake_deferred() {
    if !WAKES_OWED.swap(false, Ordering::SeqCst) {
        return;
    }
    while let Some(owed) = Waiters::take_owed_wake() {
        owed.wake();
    }
}

/// Task `row`, of process `pid`, drops its SEM_UNDO list in `ipc`; when it held the
/// last reference, the list's adjustments are applied, held to the
/// semaphores' range, and the processes waiting on those sets are woken.
/// `under_pm` when the caller holds PROCESS_MANAGER, which the SEM table
/// nests inside: nothing holding the SEM table takes PROCESS_MANAGER, and
/// the wakes are then owed rather than made.
fn task_exit(ipc: &Ipc, row: u64, pid: i32, under_pm: bool) {
    let Some(list) = ipc.sem().lock().undo.leave(row) else { return };
    // One set at a time, waking its sleepers with the table unlocked, so
    // that exit allocates nothing.
    loop {
        let t = now();
        let woken = {
            let mut guard = ipc.sem().lock();
            let sem::SemTable { ids, undo } = &mut *guard;
            let Some((semid, adj)) = undo.take(list) else { return };
            ids.get_mut(semid).map(|entry| {
                entry.obj.set.apply_undo(&adj, pid, t);
                entry.obj.waiters.note_change();
                entry.obj.waiters.clone()
            })
        };
        if let Some(w) = woken {
            if under_pm {
                w.owe_wake();
            } else {
                w.wake();
            }
        }
    }
}

/// A row's task, its process, and its IPC namespace's objects, read under
/// PROCESS_MANAGER.
fn task_of(row: ProcessId, process: &Process) -> (Ipc, u64, i32) {
    let task = row.as_u64();
    (process.namespaces.ipc(), task, process.thread_group_id.unwrap_or(task) as i32)
}

/// Row `pid` is about to become a zombie: its task leaves its SEM_UNDO list,
/// and the last task to leave one has the list's adjustments applied
/// (semop(2), and POSIX exit). Called with no lock held, before a parent can
/// see the exit, so that what the parent then reads of the semaphores is
/// final.
pub fn row_exit(pid: ProcessId) {
    wake_deferred();
    let task = crate::process::with_process_manager(|manager| manager.get_process(pid).map(|p| task_of(pid, p)));
    if let Some((ipc, row, tgid)) = task.flatten() {
        task_exit(&ipc, row, tgid, false);
    }
}

/// The calling task moves to another IPC namespace (unshare(2), setns(2)), or
/// gives up its share of a SEM_UNDO list (CLONE_SYSVSEM): it leaves the list,
/// as it does on exit. Called with no lock held.
pub fn leave_undo() -> Result<(), u64> {
    let me = caller()?;
    task_exit(&me.ipc, me.row, me.pid, false);
    Ok(())
}

/// Row `pid` has ended: a SEM_UNDO list its task joined after `row_exit` ran
/// (a task killed from outside can still be inside a semop when its exit
/// begins) is left now. Called with no lock held.
pub fn row_exited(pid: ProcessId) {
    row_exit(pid);
}

/// Thread `thread_id` is about to exit: its row's task leaves its SEM_UNDO
/// list, as `row_exit`. The row may already be marked terminated, as a fatal
/// signal on ARM64 leaves it. Called with no lock held.
pub fn thread_exit(thread_id: u64) {
    wake_deferred();
    let task = crate::process::with_process_manager(|manager| {
        manager.find_process_by_thread(thread_id).map(|(row, p)| task_of(row, p))
    });
    if let Some((ipc, row, tgid)) = task.flatten() {
        task_exit(&ipc, row, tgid, false);
    }
}

/// A fatal signal is about to mark `process` terminated, with
/// PROCESS_MANAGER held, which makes the row a zombie its parent can reap
/// as soon as the lock goes: its task leaves its SEM_UNDO list first. The
/// sets' sleepers are woken once the lock is gone, by the exit hook the
/// deferred-exit drain runs for this row.
pub fn row_dying_locked(process: &Process) {
    let (ipc, row, tgid) = task_of(process.id, process);
    task_exit(&ipc, row, tgid, true);
}

/// A semop with SEM_UNDO by `me` has finished: if the row ended while the
/// call ran, after its exit hooks, the list it rejoined is left now.
pub(crate) fn semop_finished(me: &Caller) {
    let ended = crate::process::with_process_manager(|manager| {
        manager.get_process(ProcessId::new(me.row)).is_none_or(|p| p.is_terminated())
    })
    .unwrap_or(true);
    if ended {
        task_exit(&me.ipc, me.row, me.pid, false);
    }
}

/// clone with CLONE_SYSVSEM, with PROCESS_MANAGER held and before `child`
/// is published: the new task shares its creator's SEM_UNDO list, in the
/// creator's IPC namespace, `ipc`, which it stays in. ENOMEM.
pub fn share_undo(ipc: &Ipc, parent: ProcessId, child: ProcessId) -> Result<(), i32> {
    ipc.sem().lock().undo.share(parent.as_u64(), child.as_u64())
}

/// An exec moved task `old`'s row to process ID `new`
/// (`ProcessManager::exec_take_over_group`), with PROCESS_MANAGER held: the
/// task keeps its SEM_UNDO list in `ipc` under its new ID.
pub fn rename_undo(ipc: &Ipc, old: ProcessId, new: ProcessId) {
    ipc.sem().lock().undo.rename(old.as_u64(), new.as_u64());
}

/// Undo `share_undo` for a clone that failed before publishing `child`; the
/// creator still refers to the list, so nothing is applied.
pub fn unshare_undo(ipc: &Ipc, child: ProcessId) {
    let _ = ipc.sem().lock().undo.leave(child.as_u64());
}
