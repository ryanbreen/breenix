//! The address-space object (E2.8, docs/plans/e2-sleepable-contexts.md §5.1).
//!
//! An address space is shared by the rows and threads that run on it (the
//! CLONE_VM siblings), each through an `Arc`. It carries:
//!
//! * the **mapping lock**, a `SleepRwLock` over the VMA set and the mapping
//!   metadata (`brk`, mmap placement, memory locks). Faults take it shared;
//!   mmap, munmap, mprotect, brk, madvise, mlock, the exec teardown and the
//!   fork copy take it exclusive;
//! * the **page-table lock**, a `SpinLock` over installing and changing the
//!   page-table entries, so shared-mode faults on different pages proceed in
//!   parallel and each rechecks its entry under it;
//! * the count of rows that run on it. The last row to leave retires it.
//!
//! Lock order: filesystem locks, the mapping lock, the page-table lock, the
//! VNode table, `MapState`, the frame ledger and allocator. PROCESS_MANAGER
//! is not acquired while the mapping lock is held, nor held while sleeping to
//! acquire it; it may be held while taking the page-table lock, and while
//! spinning on `try_write` (`AddressSpace::retire_tables`). A release wakes
//! its parked contenders through the scheduler, which comes before
//! PROCESS_MANAGER, so `try_write`'s guard releases with a deferred wake.
//!
//! A fault resolves through `resolve_fault` (E2.9, §5.2). One that may park
//! tries the mapping lock once and, when it is held or the page must wait,
//! parks on a progress sequence and restarts; one that may not (an atomic
//! context, a nofault copy) tries a bounded number of times and refaults, as
//! in E2.8. Each holder of the mapping lock, shared or exclusive, runs at a
//! raised preemption depth from acquisition to release: an atomic fault
//! polls for the lock, so its holder may not be switched out on that CPU.
//! Acquiring it may still park (`read`, `write`).
//!
//! A writer that is only waiting has parked and is not running. A user-mode
//! fault stands aside for it (`fault_mapping_or_yield`): its refault returns
//! to user mode, where the CPU can switch to the writer. A kernel-mode fault
//! may run where the CPU cannot switch (a syscall's user copy runs with
//! preemption held), so a waiting writer does not hold it off
//! (`fault_mapping`); only a holder does, and a holder runs until it
//! releases.
//!
//! Host builds compile this file unchanged (`tools/pagetable-host-tests`).

use crate::sync::lock_core::{LockCpu, SpinLock, SpinLockGuard};
use crate::sync::sleep_lock::{Progress, ProgressEnd, SleepReadGuard, SleepRwLock, SleepWriteGuard};
use core::marker::PhantomData;
use core::ops::{Deref, DerefMut};
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

/// How many times a fault tries the mapping lock before it refaults.
pub const FAULT_LOCK_TRIES: u32 = 64;

/// An address space: its mapping metadata `M` under the mapping lock and its
/// page tables `T` under the page-table lock, with `C` the CPU the spinning
/// lock and the depth guards run on.
pub struct AddressSpaceCore<M, T, C: LockCpu> {
    id: u64,
    /// The page-table root, readable without a lock (0 until installed).
    root: AtomicU64,
    rows: AtomicUsize,
    /// Set for good once a second row joins (`add_row`): from then on a CPU
    /// other than the one running the last row may be dispatching a thread
    /// onto this space's root, so its retirement waits for the reclaim
    /// queue's epoch fence.
    shared: AtomicBool,
    /// Set for good once another process runs on it (`lend`).
    lent: AtomicBool,
    mapping: SleepRwLock<M>,
    /// Moves after each exclusive release of the mapping lock: what a fault
    /// that found the lock held, or a page still being installed, waits on.
    changes: Progress,
    tables: SpinLock<T, C>,
}

/// Raise the preemption depth if this CPU has one; returns whether it did.
fn raise<C: LockCpu>() -> bool {
    if C::depth_ready() {
        C::raise();
        true
    } else {
        false
    }
}

/// The mapping lock held shared, at a raised preemption depth.
#[must_use]
pub struct MappingRead<'a, M, C: LockCpu> {
    guard: Option<SleepReadGuard<'a, M>>,
    raised: bool,
    cpu: PhantomData<fn() -> C>,
}

/// The mapping lock held exclusive, at a raised preemption depth.
#[must_use]
pub struct MappingWrite<'a, M, C: LockCpu> {
    guard: Option<SleepWriteGuard<'a, M>>,
    raised: bool,
    /// Release with a deferred wake (`try_write`, taken under PROCESS_MANAGER).
    deferred: bool,
    /// The space's change sequence, moved after the release.
    changes: &'a Progress,
    cpu: PhantomData<fn() -> C>,
}

impl<M, C: LockCpu> Deref for MappingRead<'_, M, C> {
    type Target = M;
    fn deref(&self) -> &M {
        self.guard.as_ref().expect("held until drop")
    }
}

impl<M, C: LockCpu> Drop for MappingRead<'_, M, C> {
    fn drop(&mut self) {
        // Release the lock, then the depth: the holder stays on this CPU
        // until no fault here can be waiting for it.
        drop(self.guard.take());
        if self.raised {
            C::lower();
        }
    }
}

impl<M, C: LockCpu> Deref for MappingWrite<'_, M, C> {
    type Target = M;
    fn deref(&self) -> &M {
        self.guard.as_ref().expect("held until drop")
    }
}

impl<M, C: LockCpu> DerefMut for MappingWrite<'_, M, C> {
    fn deref_mut(&mut self) -> &mut M {
        self.guard.as_mut().expect("held until drop")
    }
}

impl<M, C: LockCpu> Drop for MappingWrite<'_, M, C> {
    fn drop(&mut self) {
        // Release first, then move the change sequence: a fault that read
        // the sequence before finding the lock held then finds it moved, or
        // is woken by the move, with the lock already free.
        if let Some(guard) = self.guard.take() {
            if self.deferred {
                guard.release_deferred();
                self.changes.advance_deferred();
            } else {
                drop(guard);
                self.changes.advance();
            }
        }
        if self.raised {
            C::lower();
        }
    }
}

impl<M, T, C: LockCpu> AddressSpaceCore<M, T, C> {
    /// A new address space with one row, identified by `id`.
    #[track_caller]
    pub fn new(id: u64, mapping: M, tables: T) -> Self {
        Self {
            id,
            root: AtomicU64::new(0),
            rows: AtomicUsize::new(1),
            shared: AtomicBool::new(false),
            lent: AtomicBool::new(false),
            mapping: SleepRwLock::new(mapping),
            changes: Progress::new(),
            tables: SpinLock::new(tables),
        }
    }

    /// The sequence that moves after each exclusive release of the mapping
    /// lock.
    pub fn mapping_progress(&self) -> &Progress {
        &self.changes
    }

    /// The space's identity, not reused by a later space.
    pub fn id(&self) -> u64 {
        self.id
    }

    /// The page-table root, 0 before one is installed.
    pub fn root(&self) -> u64 {
        self.root.load(Ordering::Acquire)
    }

    /// Record the page-table root, once the table is installed.
    pub fn set_root(&self, root: u64) {
        self.root.store(root, Ordering::Release);
    }

    /// Another row (a CLONE_VM sibling) runs on this space.
    pub fn add_row(&self) {
        self.shared.store(true, Ordering::Release);
        self.rows.fetch_add(1, Ordering::AcqRel);
    }

    /// The row about to join is another process's, not a thread's.
    pub fn lend(&self) {
        self.lent.store(true, Ordering::Release);
    }

    /// Whether another process has ever run on this space.
    pub fn is_lent(&self) -> bool {
        self.lent.load(Ordering::Acquire)
    }

    /// Whether a second row has ever run on this space, even one that has
    /// left it since.
    pub fn ever_shared(&self) -> bool {
        self.shared.load(Ordering::Acquire)
    }

    /// A row stops running on this space. Returns true for the last row,
    /// which retires the space's tables.
    pub fn leave_row(&self) -> bool {
        let before = self.rows.fetch_sub(1, Ordering::AcqRel);
        assert!(before > 0, "a row left an address space it never joined");
        before == 1
    }

    /// The rows that run on this space.
    pub fn rows(&self) -> usize {
        self.rows.load(Ordering::Acquire)
    }

    /// The mapping lock shared, for a fault that may not be able to yield its
    /// CPU (a kernel-mode access): tried at most `FAULT_LOCK_TRIES` times and
    /// not parked, and held off only by a writer that holds the lock, not by
    /// one that waits. No guard means the fault refaults (or, for a nofault
    /// copy, takes its fixup).
    pub fn fault_mapping(&self) -> Option<MappingRead<'_, M, C>> {
        self.fault_try(true)
    }

    /// The mapping lock shared, for a user-mode fault: tried at most
    /// `FAULT_LOCK_TRIES` times and not parked, and held off by a waiting
    /// writer as well, which the refault lets this CPU run.
    pub fn fault_mapping_or_yield(&self) -> Option<MappingRead<'_, M, C>> {
        self.fault_try(false)
    }

    fn fault_try(&self, ahead_of_waiters: bool) -> Option<MappingRead<'_, M, C>> {
        let raised = raise::<C>();
        for _ in 0..FAULT_LOCK_TRIES {
            let guard = if ahead_of_waiters {
                self.mapping.try_read_ahead_of_waiters()
            } else {
                self.mapping.try_read()
            };
            if let Some(guard) = guard {
                return Some(MappingRead { guard: Some(guard), raised, cpu: PhantomData });
            }
            core::hint::spin_loop();
        }
        if raised {
            C::lower();
        }
        None
    }

    /// The mapping lock shared, for a reader that may park (/proc).
    #[track_caller]
    pub fn read(&self) -> MappingRead<'_, M, C> {
        let guard = self.mapping.read();
        let raised = raise::<C>();
        MappingRead { guard: Some(guard), raised, cpu: PhantomData }
    }

    /// The mapping lock exclusive, for a mapping change. May park to acquire;
    /// the section it guards does not sleep.
    #[track_caller]
    pub fn write(&self) -> MappingWrite<'_, M, C> {
        let guard = self.mapping.write();
        let raised = raise::<C>();
        MappingWrite { guard: Some(guard), raised, deferred: false, changes: &self.changes, cpu: PhantomData }
    }

    /// The mapping lock exclusive if it is free now, for a holder of
    /// PROCESS_MANAGER, which may not sleep for it. Its release wakes parked
    /// contenders through the lock-free wake inbox, not the scheduler lock.
    #[track_caller]
    pub fn try_write(&self) -> Option<MappingWrite<'_, M, C>> {
        let raised = raise::<C>();
        match self.mapping.try_write() {
            Some(guard) => Some(MappingWrite { guard: Some(guard), raised, deferred: true, changes: &self.changes, cpu: PhantomData }),
            None => {
                if raised {
                    C::lower();
                }
                None
            }
        }
    }

    /// The page-table lock.
    #[track_caller]
    pub fn tables(&self) -> SpinLockGuard<'_, T, C> {
        self.tables.lock()
    }

    /// The mapping metadata of a space no other thread can reach yet (one
    /// being built by exec or fork, before it is published).
    pub fn mapping_mut(&mut self) -> &mut M {
        self.mapping.get_mut()
    }

    /// The page tables of a space no other thread can reach yet.
    pub fn tables_mut(&mut self) -> &mut T {
        self.tables.get_mut()
    }

    /// Host checks: contended mapping acquisitions that parked.
    #[cfg(test)]
    pub fn mapping_parks(&self) -> u64 {
        self.mapping.parks()
    }

    /// Host checks: mapping-lock releases that woke contenders directly.
    #[cfg(test)]
    pub fn mapping_direct_wakes(&self) -> u64 {
        self.mapping.direct_wakes()
    }

    /// Host checks: mapping-lock releases that woke contenders deferred.
    #[cfg(test)]
    pub fn mapping_deferred_wakes(&self) -> u64 {
        self.mapping.deferred_wakes()
    }
}

// ------------------------------------------------------------ resolve_fault

/// Whether a fault may park (design §5.2): its context is `Sleepable`
/// (`park::context`) and it is not a copy that may not wait
/// (`write_user_bytes_nofault`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FaultMode {
    Sleepable,
    Atomic,
}

/// What a fault's lookup found, with the mapping lock held shared.
#[derive(Debug, PartialEq, Eq)]
pub enum Lookup<W> {
    /// Not this lookup's to resolve: the caller's next path, or its failure.
    Unhandled,
    /// The page is installed, by this fault or another: the access re-executes.
    Resolved,
    /// The access cannot complete: SIGSEGV or SIGBUS for a user access,
    /// the uaccess fixup and EFAULT for a kernel copy.
    Signal(u32),
    /// No frame could back the page.
    NoMemory,
    /// The page waits for `W` to make progress first; the number is `W`'s
    /// progress sequence as the lookup read it, under the mapping lock.
    Wait(W, u64),
    /// The page waits for the space's own mapping to change first (an mmap
    /// still installing it): the next exclusive release of the mapping lock.
    WaitMapping,
    /// Another CPU holds what the lookup needs, for a moment: look again.
    Again,
}

/// A wait target with no instances, for a caller whose lookups wait only on
/// the space itself.
#[derive(Debug, PartialEq, Eq)]
pub enum NoTarget {}

impl AsRef<Progress> for NoTarget {
    fn as_ref(&self) -> &Progress {
        match *self {}
    }
}

/// How `resolve_fault` ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Resolution {
    /// No lookup claimed the address.
    Unhandled,
    /// The access re-executes.
    Resolved,
    /// A permanent failure with this signal.
    Signal(u32),
    /// No frame, no reclaim that makes progress for it, and no process that
    /// could be ended for one.
    OutOfMemory,
    /// The fault would have had to wait and may not, or could not reserve
    /// the queue entry for a wait on the space or a target: a user access
    /// refaults, a nofault copy takes its fixup.
    Busy,
    /// Another thread has to go on first, perhaps on this CPU, and the fault
    /// may not wait. Refaulting in the kernel would keep the CPU from it, so
    /// a kernel copy takes its fixup. A user access refaults, and is preempted.
    Held,
    /// A kill ended the fault's wait, or was pending when the wait ended. No
    /// entry is installed: a user access returns to the kill at the exit, a
    /// kernel copy takes its fixup.
    Killed,
}

/// What `resolve_fault` needs from the CPU and the scheduler.
pub trait FaultEnv {
    /// Park until `target`'s progress moves past `seen` (Killable, no deadline), and
    /// give the target up. A kill ends the wait and leaves nothing of it behind: neither
    /// a reference that the target holds, nor the wait's place in the queue.
    fn park<W: AsRef<Progress>>(&self, target: W, seen: u64) -> ProgressEnd;
    /// `park`, for want of memory and not for another thread's step.
    fn park_for_memory(&self, target: &Progress, seen: u64) -> ProgressEnd {
        self.park(target, seen)
    }
    /// Reclaim's progress to wait on for an allocation that failed, with the
    /// sequence to wait past, or no target when reclaim reports it cannot make
    /// progress for this request.
    fn reclaim(&self) -> Option<(&Progress, u64)>;
    /// The fault restarts after a wait, for the `restarts`th time.
    fn restarted(&self, restarts: u32);
    /// Whether a kill is pending for the faulting thread, as a Killable wait
    /// checks it: read after a wait that ended by a wake or an advance, which
    /// can win the park word ahead of the kill.
    fn kill_pending(&self) -> bool;
    /// How many processes that were ended for their memory have given it back.
    fn endings(&self) -> u64;
    /// How often there was no process to end when one had to.
    fn nobody_left(&self) -> u64;
    /// Reclaim has not helped: ask for a process to be ended for its memory.
    /// The progress moves once it has given that up, or when memory came free
    /// without that. The process can be the faulting one, which then has a kill
    /// pending. `insist` is for a fault that has asked so often that memory which
    /// comes free goes to others, or is less than it needs: `endings` from before
    /// its last lookup, as one that ended since can be enough, and how often it has
    /// insisted since that. None when nobody can end one.
    fn end_a_process(&self, insist: Option<(u64, u32)>) -> Option<(&Progress, u64)>;
    /// Give others the CPU for a moment, without memory for a wait. A kill that comes
    /// meanwhile is pending after it.
    fn pause(&self);
    /// Whether the system ends with the faulting process, as it does with the
    /// first one.
    fn is_vital(&self) -> bool;
}

/// How often a fault that may park looks again (`Lookup::Again`) each time before
/// it gives its CPU up for a moment.
pub const FAULT_LOOKS: u32 = 1024;
/// How many times a fault waits for reclaim before it has a process ended.
pub const FAULT_MEMORY_WAITS: u32 = 4;
/// How often it does that before it can fail as out of memory. A user access ends
/// its process with that, so it goes on and insists while there are others to end,
/// or memory to try with (`FaultEnv::nobody_left`), and one of a vital process
/// (`FaultEnv::is_vital`) always.
pub const FAULT_ENDS: u32 = 16;
/// How many of these times, the last ones, it insists.
pub const FAULT_INSISTS: u32 = 4;

/// The waits of one resolution. Its lookups, and the work they leave
/// (`resolve_fault_then`), share them, so `FAULT_MEMORY_WAITS` bounds the whole.
#[derive(Default)]
struct FaultWaits {
    restarts: u32,
    looks: u32,
    memory: u32,
    ends: u32,
    /// `FaultEnv::endings` from before the last lookup.
    endings: u64,
    /// What it last insisted with.
    insisted: Option<(u64, u32)>,
    /// `FaultEnv::nobody_left` from before it last asked.
    nobody_left: u64,
}

impl FaultWaits {
    /// Wait for memory after none was found, with no lock held: for reclaim,
    /// and when that does not help, for a process to end. None when the fault
    /// is to look again, and otherwise its end.
    fn for_memory<E: FaultEnv>(&mut self, env: &E, from_user: bool, mode: FaultMode) -> Option<Resolution> {
        if mode == FaultMode::Atomic {
            return Some(Resolution::OutOfMemory);
        }
        if self.memory < FAULT_MEMORY_WAITS {
            if let Some((reclaim, seen)) = env.reclaim() {
                self.memory += 1;
                match env.park_for_memory(reclaim, seen) {
                    // There is no memory to wait with either.
                    ProgressEnd::NoMemory => {}
                    end => return self.ended(env, end),
                }
            }
        }
        // A wait that found no place in the queue did not look for a kill. No
        // other process ends for a fault that is over.
        if env.kill_pending() {
            return Some(Resolution::Killed);
        }
        // A kernel copy fails without ending its process, and its system call can
        // hold what another one needs in order to exit.
        let nobody_left = env.nobody_left();
        let goes_on = from_user && (nobody_left == self.nobody_left || env.is_vital());
        if self.ends == FAULT_ENDS && !goes_on {
            return Some(Resolution::OutOfMemory);
        }
        self.nobody_left = nobody_left;
        self.ends = FAULT_ENDS.min(self.ends + 1);
        self.memory = 0;
        if self.ends > FAULT_ENDS - FAULT_INSISTS {
            let before = self.insisted.filter(|(endings, _)| *endings == self.endings);
            self.insisted = Some((self.endings, before.map_or(0, |(_, times)| times.saturating_add(1))));
        }
        let Some((turn, seen)) = env.end_a_process(self.insisted) else {
            return Some(Resolution::OutOfMemory);
        };
        let end = loop {
            match env.park_for_memory(turn, seen) {
                // The turn goes on, whether or not this fault has a place in
                // the queue for its end.
                ProgressEnd::NoMemory if env.kill_pending() => break ProgressEnd::Killed,
                ProgressEnd::NoMemory => env.pause(),
                end => break end,
            }
        };
        self.ended(env, end)
    }

    /// Before another look at what another CPU has for a moment, with no lock
    /// held. The end when a kill is pending.
    fn before_look<E: FaultEnv>(&mut self, env: &E) -> Option<Resolution> {
        if env.kill_pending() {
            return Some(Resolution::Killed);
        }
        self.looks = self.looks.wrapping_add(1);
        if self.looks % FAULT_LOOKS == 0 {
            env.pause();
            if env.kill_pending() {
                return Some(Resolution::Killed);
            }
        } else {
            core::hint::spin_loop();
        }
        None
    }

    /// What a park that ended leaves to do. None when the fault is to look
    /// again, and otherwise its end.
    fn ended<E: FaultEnv>(&mut self, env: &E, end: ProgressEnd) -> Option<Resolution> {
        match end {
            // A wake can win the park word ahead of a kill; the kill
            // still ends the fault before it looks again.
            ProgressEnd::Advanced | ProgressEnd::Woken if env.kill_pending() => Some(Resolution::Killed),
            ProgressEnd::Advanced | ProgressEnd::Woken => {
                self.restarts += 1;
                env.restarted(self.restarts);
                self.endings = env.endings();
                None
            }
            ProgressEnd::Killed => Some(Resolution::Killed),
            // The space, or the target, makes its progress without a
            // frame: refault, as before E2.9, rather than kill a process
            // for the wait's queue entry. It may need this CPU for that.
            ProgressEnd::NoMemory => {
                env.pause();
                Some(if env.kill_pending() { Resolution::Killed } else { Resolution::Busy })
            }
            ProgressEnd::NotSleepable | ProgressEnd::Interrupted(_) => Some(Resolution::Busy),
        }
    }
}

/// The resolution steps of one fault's handler, in its order (copy-on-write,
/// stack growth, the mapping), each a `resolve_fault` with a lookup of its
/// own. Each step goes through [`FaultSteps::step`]. A kill ends the fault:
/// once a step ends `Killed`, each later step ends `Killed` without running,
/// so a killed kernel copy takes its fixup instead of a later step backing
/// the page and retrying the copy.
#[derive(Default)]
pub struct FaultSteps {
    killed: core::cell::Cell<bool>,
}

impl FaultSteps {
    pub fn new() -> Self {
        Self::default()
    }

    /// Run one step, unless an earlier step ended `Killed`.
    pub fn step(&self, resolve: impl FnOnce() -> Resolution) -> Resolution {
        if self.killed.get() {
            return Resolution::Killed;
        }
        let end = resolve();
        self.killed.set(end == Resolution::Killed);
        end
    }

    /// Run a step that takes locks and waits for a disk with no VM lock held:
    /// the fill of a file's page, or a read from swap. `section` opens the kill
    /// custody it runs in, and gives none for a thread that a kill has claimed.
    ///
    /// A fault in user mode has no syscall's section around it. A kill could
    /// then take the thread while it slept with a mount's lock or a disk's
    /// queue held, and nobody would release that. In a section the kill stays
    /// pending instead. The step ends `Killed` when one is pending at its end,
    /// whatever it returned, so the handler carries the kill out and raises no
    /// signal for a read that the kill ended.
    pub fn held_step<S>(
        &self,
        section: impl FnOnce() -> Option<S>,
        kill_pending: impl FnOnce() -> bool,
        resolve: impl FnOnce() -> Resolution,
    ) -> Resolution {
        self.step(|| {
            let Some(section) = section() else { return Resolution::Killed };
            let end = resolve();
            drop(section);
            if kill_pending() { Resolution::Killed } else { end }
        })
    }

    /// Whether a step ended `Killed`.
    pub fn killed(&self) -> bool {
        self.killed.get()
    }
}

impl<M, T, C: LockCpu> AddressSpaceCore<M, T, C> {
    /// Resolve a fault on this space (design §5.2): take the mapping lock
    /// shared, run `lookup` under it, and act on what it found.
    ///
    /// `from_user` names a user-mode access, which stands aside for a waiting
    /// writer; `mode` says whether the fault may park. This is the step both
    /// architectures' fault handlers call.
    ///
    /// * `Atomic`: the bounded try (E2.8); a busy lock is `Busy`, a refault or
    ///   a nofault copy's fixup: its holder keeps its CPU. A wait is `Held`: who
    ///   is waited for may need this CPU. It does not park.
    /// * `Sleepable`: one try, standing aside for a waiting writer. A busy
    ///   lock, or a lookup that must wait, parks on the progress sequence it
    ///   read while it still held what told it to wait (the space's change
    ///   sequence, read before the try or under the lock; a wait target's,
    ///   read by the lookup under the lock), with the mapping lock dropped.
    ///   A wait that ends by the target moving, or by a wake, restarts the
    ///   fault from the top: no result of the earlier lookup is kept, so the
    ///   VMA, its protection, its identity and the entry are looked up
    ///   again, unless a kill is pending by then (`FaultEnv::kill_pending`).
    ///   A kill ends it before it installs an entry. A park that could not
    ///   reserve its queue entry is `Busy`, a refault, when it waited on the
    ///   space or a target, which make progress without a frame. A refused
    ///   park is `Busy`. A lookup that finds no memory waits on reclaim's
    ///   progress at most `FAULT_MEMORY_WAITS` times, and not at all when
    ///   reclaim reports it cannot make progress, or when there is no memory
    ///   for the queue entry. Then, unless a kill is pending, it has a process
    ///   ended for its memory (`FaultEnv::end_a_process`) and starts again, at
    ///   most `FAULT_ENDS` times. A user access goes on after that until nobody is
    ///   left to end, and one of a vital process without an end.
    pub fn resolve_fault<E: FaultEnv, W: AsRef<Progress>>(
        &self,
        env: &E,
        from_user: bool,
        mode: FaultMode,
        lookup: impl FnMut(&M) -> Lookup<W>,
    ) -> Resolution {
        self.resolve_within(env, from_user, mode, &mut FaultWaits::default(), lookup)
    }

    /// `resolve_fault` for a lookup that can leave work for the time after
    /// the mapping lock, by a value in its `Option`: the read of a page. A
    /// lookup that leaves some ends `Resolved`.
    ///
    /// `then` does the work with no lock held. When it finds no memory, the
    /// fault waits for reclaim as a lookup without a frame does, and starts
    /// again with a new lookup, because the mapping can have changed. The
    /// lookups' waits and these share one bound, and `then` gets the count, to
    /// add its own waits to. `steps` holds the kill of either.
    pub fn resolve_fault_then<E: FaultEnv, W: AsRef<Progress>, D>(
        &self,
        env: &E,
        steps: &FaultSteps,
        from_user: bool,
        mode: FaultMode,
        mut lookup: impl FnMut(&M, &mut Option<D>) -> Lookup<W>,
        mut then: impl FnMut(D, &mut u32) -> Resolution,
    ) -> Resolution {
        let mut waits = FaultWaits::default();
        loop {
            let mut left = None;
            let found = steps.step(|| {
                self.resolve_within(env, from_user, mode, &mut waits, |mapping| {
                    // A restarted lookup decides afresh.
                    left = None;
                    lookup(mapping, &mut left)
                })
            });
            let Some(work) = left.filter(|_| found == Resolution::Resolved) else { return found };
            let end = then(work, &mut waits.memory);
            if end != Resolution::OutOfMemory {
                return end;
            }
            let waited = steps.step(|| waits.for_memory(env, from_user, mode).unwrap_or(Resolution::Resolved));
            if waited != Resolution::Resolved {
                return waited;
            }
        }
    }

    fn resolve_within<E: FaultEnv, W: AsRef<Progress>>(
        &self,
        env: &E,
        from_user: bool,
        mode: FaultMode,
        waits: &mut FaultWaits,
        mut lookup: impl FnMut(&M) -> Lookup<W>,
    ) -> Resolution {
        loop {
            // Read before the try: a writer that releases after a failed try
            // moves it past this value.
            let seen = self.changes.seq();
            let mapping = match mode {
                FaultMode::Atomic => self.fault_try(!from_user),
                FaultMode::Sleepable => self.fault_try_once(),
            };
            let end = match mapping {
                None if mode == FaultMode::Atomic => return Resolution::Busy,
                None => env.park(&self.changes, seen),
                Some(mapping) => match lookup(&mapping) {
                    Lookup::Unhandled => return Resolution::Unhandled,
                    Lookup::Resolved => return Resolution::Resolved,
                    Lookup::Signal(signal) => return Resolution::Signal(signal),
                    Lookup::NoMemory => {
                        drop(mapping);
                        match waits.for_memory(env, from_user, mode) {
                            Some(end) => return end,
                            None => continue,
                        }
                    }
                    Lookup::Again if mode == FaultMode::Atomic => return Resolution::Busy,
                    Lookup::Wait(..) | Lookup::WaitMapping if mode == FaultMode::Atomic => {
                        return Resolution::Held;
                    }
                    Lookup::Again => {
                        drop(mapping);
                        match waits.before_look(env) {
                            Some(end) => return end,
                            None => continue,
                        }
                    }
                    Lookup::Wait(target, seen) => {
                        // The target's reference outlives the lock.
                        drop(mapping);
                        env.park(target, seen)
                    }
                    Lookup::WaitMapping => {
                        // Under the lock shared, no writer holds it: the next
                        // exclusive release moves the sequence past this.
                        let seen = self.changes.seq();
                        drop(mapping);
                        env.park(&self.changes, seen)
                    }
                },
            };
            if let Some(end) = waits.ended(env, end) {
                return end;
            }
        }
    }

    /// One try of the mapping lock shared, standing aside for a waiting
    /// writer, for a fault that parks when it fails.
    fn fault_try_once(&self) -> Option<MappingRead<'_, M, C>> {
        let raised = raise::<C>();
        match self.mapping.try_read() {
            Some(guard) => Some(MappingRead { guard: Some(guard), raised, cpu: PhantomData }),
            None => {
                if raised {
                    C::lower();
                }
                None
            }
        }
    }
}

/// A fault's install into a page table, defined with the zero-fill that runs
/// it (`fault_ahead`), which the host test drives.
pub use super::fault_ahead::{install_absent, Installed, PageInstall};
