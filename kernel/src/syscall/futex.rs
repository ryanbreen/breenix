//! Futex (fast userspace mutex) syscall implementation
//!
//! FUTEX_WAIT, FUTEX_WAKE, FUTEX_WAIT_BITSET, FUTEX_WAKE_BITSET, FUTEX_REQUEUE
//! and FUTEX_CMP_REQUEUE, private and shared (#1311). Used by pthread_join,
//! mutexes, condition variables, and similar primitives.
//!
//! FUTEX_LOCK_PI, FUTEX_TRYLOCK_PI and FUTEX_UNLOCK_PI are the
//! priority-inheritance futexes behind PTHREAD_PRIO_INHERIT mutexes. The word
//! holds its owner's thread ID, with FUTEX_WAITERS set while threads are
//! blocked on it in the kernel and FUTEX_OWNER_DIED once an owner ended
//! holding it. While threads are blocked, the owner runs at the highest of
//! their ranks, and so on along a chain of owners each blocked on the next;
//! unlocking hands the futex to the highest-ranked waiter and drops what the
//! unlocker had inherited through it.

use super::{errno::ENOMEM, staging::push_reserved, SyscallResult};
use alloc::{collections::VecDeque, vec::Vec};
use crate::memory::kmem::push_back_reserved;
use spin::Mutex;

use crate::task::thread::ThreadState;

#[cfg(not(target_arch = "x86_64"))]
use crate::memory::arch_stub::{Page, Size4KiB, VirtAddr};
#[cfg(target_arch = "x86_64")]
use x86_64::{structures::paging::{Page, Size4KiB}, VirtAddr};

/// Futex operation codes.
const FUTEX_WAIT: u32 = 0;
const FUTEX_WAKE: u32 = 1;
const FUTEX_REQUEUE: u32 = 3;
const FUTEX_CMP_REQUEUE: u32 = 4;
const FUTEX_LOCK_PI: u32 = 6;
const FUTEX_UNLOCK_PI: u32 = 7;
const FUTEX_TRYLOCK_PI: u32 = 8;
const FUTEX_WAIT_BITSET: u32 = 9;
const FUTEX_WAKE_BITSET: u32 = 10;
/// A priority-inheritance futex word: threads are blocked on it in the kernel,
/// so its owner unlocks through FUTEX_UNLOCK_PI.
const FUTEX_WAITERS: u32 = 0x8000_0000;
/// A priority-inheritance futex word: an owner ended holding it.
const FUTEX_OWNER_DIED: u32 = 0x4000_0000;
/// The owner in a priority-inheritance futex word, by the number that gettid(2)
/// gives it (`Thread::number`). The table has the scheduler's thread IDs.
const FUTEX_TID_MASK: u32 = 0x3fff_ffff;
/// The most owners followed along a chain of threads, each blocked on a futex
/// the next one owns. A FUTEX_LOCK_PI that finds a longer chain fails with
/// EDEADLK, as for a cycle (futex(2)). The futex table's spin lock is held for
/// the walk, and no address space may make it unbounded for the others. A
/// chain this long takes as many threads, each holding one lock while it waits
/// for the next: far past how deep programs nest their locks, and room for one
/// that hands its threads along a list lock by lock.
const PI_CHAIN_MAX: usize = 256;
/// The futex is private to the calling process: no other process maps it.
const FUTEX_PRIVATE_FLAG: u32 = 128;
/// FUTEX_WAIT_BITSET's absolute timeout is on CLOCK_REALTIME, not
/// CLOCK_MONOTONIC.
const FUTEX_CLOCK_REALTIME: u32 = 256;
/// Mask to extract the operation from the flags.
const FUTEX_CMD_MASK: u32 = !(FUTEX_PRIVATE_FLAG | FUTEX_CLOCK_REALTIME);
/// The bitset FUTEX_WAIT and FUTEX_WAKE use: every waiter matches.
const FUTEX_BITSET_MATCH_ANY: u32 = u32::MAX;

/// Key for futex wait queues. A private futex, and any futex outside a shared
/// mapping, is (address_space_id, virtual address): threads sharing an address
/// space (CLONE_VM) share the address-space id independently of thread groups. A futex in a shared mapping is
/// (`SHARED_FUTEX`, physical address), which every process mapping the page
/// reaches.
type FutexKey = (u64, u64);
const SHARED_FUTEX: u64 = u64::MAX;

/// A thread waiting on a futex, with the bitset its wait matches.
struct Waiter {
    tid: u64,
    bitset: u32,
}

/// A priority-inheritance futex that threads are blocked on.
struct PiState {
    /// The thread that owns it; 0 once its owner ended holding it, until a
    /// waiter takes it.
    owner: u64,
    /// The threads blocked in FUTEX_LOCK_PI on it, in arrival order.
    waiters: alloc::vec::Vec<u64>,
}

/// An ordered index with capacity reserved before a futex state change.
struct OrderedIndex<K, V>(Vec<(K, V)>);

impl<K: Copy + Ord, V> OrderedIndex<K, V> {
    const fn new() -> Self {
        Self(Vec::new())
    }

    fn position(&self, key: &K) -> Result<usize, usize> {
        self.0.binary_search_by_key(key, |&(key, _)| key)
    }

    fn get(&self, key: &K) -> Option<&V> {
        self.position(key).ok().map(|index| &self.0[index].1)
    }

    fn get_mut(&mut self, key: &K) -> Option<&mut V> {
        self.position(key).ok().map(|index| &mut self.0[index].1)
    }

    fn prepare(&mut self, key: &K) -> Result<(), u64> {
        if self.position(key).is_err() {
            self.0.try_reserve(1).map_err(|_| ENOMEM as u64)?;
        }
        Ok(())
    }

    fn publish(&mut self, key: K, value: V) {
        match self.position(&key) {
            Ok(index) => self.0[index].1 = value,
            Err(index) => {
                push_reserved(&mut self.0, (key, value));
                self.0[index..].rotate_right(1);
            }
        }
    }

    fn remove(&mut self, key: &K) -> Option<V> {
        self.position(key).ok().map(|index| self.0.remove(index).1)
    }
}

/// Every futex wait queue, and the queue each waiting thread is on (a requeue
/// moves a waiter from one to another); and every priority-inheritance futex
/// with blocked threads, which one each blocked thread waits on, which ones
/// each owner holds, and the waiters an unlock has handed one to that have not
/// yet run.
struct FutexTable {
    queues: OrderedIndex<FutexKey, VecDeque<Waiter>>,
    queued_on: OrderedIndex<u64, FutexKey>,
    pi: OrderedIndex<FutexKey, PiState>,
    pi_waiting: OrderedIndex<u64, FutexKey>,
    pi_owned: OrderedIndex<(u64, FutexKey), ()>,
    pi_granted: OrderedIndex<u64, ()>,
}

/// Thread `tid`'s scheduling rank, 0 when it is gone.
fn rank_of(tid: u64) -> u8 {
    crate::task::scheduler::sched_policy(tid).map_or(0, |sched| sched.rank())
}

/// What has become of a priority-inheritance futex's owner.
#[derive(Clone, Copy, PartialEq, Eq)]
enum OwnerState {
    Live,
    /// Killed, but still current on a CPU: until that CPU switches away it
    /// may still be running its critical section in user mode.
    Dying,
    /// It will never run user code again: gone, ended and off every CPU, or
    /// left its futexes on its own way out (`pi_thread_exit`).
    Gone,
}

/// How long a thread blocked on a futex whose owner is `Dying` waits before
/// it looks again.
const PI_DYING_RECHECK_NS: u64 = 1_000_000;

fn owner_state(tid: u64) -> OwnerState {
    match crate::task::scheduler::thread_fate(tid) {
        None => OwnerState::Gone,
        Some((true, _, _)) => OwnerState::Gone,
        Some((false, true, true)) => OwnerState::Dying,
        Some((false, true, false)) => OwnerState::Gone,
        Some((false, false, _)) => OwnerState::Live,
    }
}

/// The highest-ranked of `waiters`, the earliest of those sharing that rank.
fn top_waiter(waiters: &[u64]) -> Option<u64> {
    let mut best: Option<(u8, u64)> = None;
    for &tid in waiters {
        let rank = rank_of(tid);
        if best.map_or(true, |(best_rank, _)| rank > best_rank) {
            best = Some((rank, tid));
        }
    }
    best.map(|(_, tid)| tid)
}

/// Compare-and-exchange the futex word: Ok(true) when it held `expected` and
/// now holds `new`, Ok(false) when another store came between. The caller tries
/// again only once it has let go of the table: a program that keeps storing
/// into the word would otherwise hold every processor's futex calls.
use crate::syscall::userptr::cmpxchg_user_u32 as exchange_word;

/// How an attempt to take a priority-inheritance futex ended.
enum PiAttempt {
    /// The caller owns it.
    Acquired,
    /// The caller is queued on it and its blocked state is published.
    Blocked,
    /// Another store into the word came between: nothing changed.
    Contended,
    Failed(u64),
}

impl FutexTable {
    const fn new() -> Self {
        Self {
            queues: OrderedIndex::new(),
            queued_on: OrderedIndex::new(),
            pi: OrderedIndex::new(),
            pi_waiting: OrderedIndex::new(),
            pi_owned: OrderedIndex::new(),
            pi_granted: OrderedIndex::new(),
        }
    }

    /// The rank `owner` inherits: the highest of the threads blocked on the
    /// priority-inheritance futexes it owns.
    fn inherited_rank(&self, owner: u64) -> u8 {
        let start = self.pi_owned.0.partition_point(|&((tid, _), ())| tid < owner);
        self.pi_owned.0[start..]
            .iter()
            .take_while(|((tid, _), ())| *tid == owner)
            .filter_map(|((_, key), ())| self.pi.get(key))
            .flat_map(|state| state.waiters.iter())
            .map(|&tid| rank_of(tid))
            .max()
            .unwrap_or(0)
    }

    /// Bring `tid`'s inherited rank up to date, then that of the owner of the
    /// futex it is blocked on, and so on along the chain, stopping where a
    /// rank does not change.
    fn propagate(&self, mut tid: u64) {
        for _ in 0..PI_CHAIN_MAX {
            let inherited = self.inherited_rank(tid);
            let before = rank_of(tid);
            let after = crate::task::scheduler::update_sched_boost(tid, |sched| sched.inherited = inherited)
                .map_or(before, |sched| sched.rank());
            if after == before {
                return;
            }
            let Some(owner) = self
                .pi_waiting
                .get(&tid)
                .and_then(|key| self.pi.get(key))
                .map(|state| state.owner)
                .filter(|&owner| owner != 0)
            else {
                return;
            };
            tid = owner;
        }
    }

    /// Whether following owners from `owner`, each blocked on a futex the
    /// next owns, reaches `me`, or runs past `PI_CHAIN_MAX`.
    fn chain_reaches(&self, mut owner: u64, me: u64) -> bool {
        for _ in 0..PI_CHAIN_MAX {
            if owner == me {
                return true;
            }
            let Some(next) = self
                .pi_waiting
                .get(&owner)
                .and_then(|key| self.pi.get(key))
                .map(|state| state.owner)
                .filter(|&next| next != 0)
            else {
                return false;
            };
            owner = next;
        }
        true
    }

    fn disown(&mut self, owner: u64, key: FutexKey) {
        self.pi_owned.remove(&(owner, key));
    }

    /// Each priority-inheritance futex that `tid` owns has lost its owner: its
    /// highest-ranked waiter tries to take it.
    fn leave_owned(&mut self, tid: u64) {
        let start = self.pi_owned.0.partition_point(|&((owner, _), ())| owner < tid);
        while self.pi_owned.0.get(start).is_some_and(|&((owner, _), ())| owner == tid) {
            let ((_, key), ()) = self.pi_owned.0.remove(start);
            if let Some(state) = self.pi.get_mut(&key) {
                state.owner = 0;
                if let Some(next) = top_waiter(&state.waiters) {
                    crate::task::scheduler::wake_waitqueue_thread(next);
                }
            }
        }
    }

    /// Whether thread `owner`, whose number is `named`, can be the one that
    /// stored that number in the word of `key`. A thread that executes another
    /// program gets the number of its process's first thread, which has ended
    /// (`Thread::number`). What the first thread held is then not the new
    /// program's, which stores only into memory that its address space has
    /// mapped. `object` is the word's (`address_space::shared_object`).
    fn may_hold(&self, owner: u64, named: u64, key: FutexKey, object: u64) -> bool {
        if owner == named {
            return true;
        }
        // The futex's owner is known to have ended, and only a waiter has
        // changed the word since, which would own it.
        if self.pi.get(&key).is_some_and(|state| state.owner == 0) {
            return false;
        }
        // Pairs with `note_shared`'s fence: a mapping that the word was stored
        // through is seen.
        core::sync::atomic::fence(core::sync::atomic::Ordering::Acquire);
        crate::task::scheduler::thread_space(owner, |space| match key.0 {
            SHARED_FUTEX => space.may_have_mapped(object),
            group => space.id() == group,
        })
        .unwrap_or(true)
    }

    /// Take `tid` off the priority-inheritance futex it is blocked on, if
    /// any, and lower its owner's inherited rank to match. A futex left with
    /// no owner passes to the next waiter's attempt.
    fn leave_pi(&mut self, tid: u64) {
        let Some(key) = self.pi_waiting.remove(&tid) else {
            return;
        };
        let Some(state) = self.pi.get_mut(&key) else {
            return;
        };
        state.waiters.retain(|&waiter| waiter != tid);
        let owner = state.owner;
        let next = (owner == 0).then(|| top_waiter(&state.waiters)).flatten();
        if state.waiters.is_empty() {
            self.pi.remove(&key);
            self.disown(owner, key);
        }
        if owner != 0 {
            self.propagate(owner);
        }
        if let Some(next) = next {
            crate::task::scheduler::wake_waitqueue_thread(next);
        }
    }

    /// One attempt by thread `me` to take the priority-inheritance futex
    /// `key` in `object` at `uaddr`: take it if it is free or its owner is
    /// gone, otherwise (unless `trylock`) queue on it and publish the blocked
    /// state to wake at `deadline`.
    fn pi_attempt(
        &mut self,
        (key, object): (FutexKey, u64),
        uaddr: u64,
        me: u64,
        trylock: bool,
        deadline: Deadline,
    ) -> PiAttempt {
        let word = match read_pi_word(uaddr) {
            Ok(word) => word,
            Err(e) => return PiAttempt::Failed(e),
        };
        let named = u64::from(word & FUTEX_TID_MASK);
        // An owner that is gone has no thread, or its number is another's now.
        let owner = if named == 0 { None } else { crate::task::scheduler::thread_numbered(named) }
            .filter(|&owner| self.may_hold(owner, named, key, object))
            .unwrap_or(0);
        if owner == me {
            return PiAttempt::Failed(super::errno::EDEADLK as u64);
        }
        let state = self.pi.get(&key);
        let others = state.is_some_and(|state| state.waiters.iter().any(|&tid| tid != me));
        // A killed owner is current on its CPU until the exit IPI lands;
        // it is not taken over until it has left, or it could still be
        // inside its critical section.
        let owner_state = if owner == 0 { OwnerState::Gone } else { owner_state(owner) };
        let died = if named == 0 {
            Some(word & FUTEX_OWNER_DIED)
        } else if owner_state == OwnerState::Gone {
            Some(FUTEX_OWNER_DIED)
        } else {
            None
        };
        if let Some(died) = died {
            let new = crate::task::scheduler::thread_number(me) as u32 | died | if others { FUTEX_WAITERS } else { 0 };
            match exchange_word(uaddr, word, new) {
                Ok(true) => {}
                Ok(false) => return PiAttempt::Contended,
                Err(e) => return PiAttempt::Failed(e),
            }
            self.pi_waiting.remove(&me);
            let mut previous = None;
            if let Some(state) = self.pi.get_mut(&key) {
                state.waiters.retain(|&tid| tid != me);
                previous = Some(state.owner).filter(|&prev| prev != 0);
                state.owner = me;
                let empty = state.waiters.is_empty();
                if let Some(prev) = previous {
                    self.disown(prev, key);
                }
                if empty {
                    self.pi.remove(&key);
                } else {
                    self.pi_owned.publish((me, key), ());
                }
            }
            if let Some(prev) = previous.filter(|&prev| prev != me) {
                self.propagate(prev);
            }
            self.propagate(me);
            return PiAttempt::Acquired;
        }
        if trylock {
            return PiAttempt::Failed(super::errno::EAGAIN as u64);
        }
        if self.chain_reaches(owner, me) {
            return PiAttempt::Failed(super::errno::EDEADLK as u64);
        }
        if deadline.reached() {
            return PiAttempt::Failed(super::errno::ETIMEDOUT as u64);
        }
        let prepared = (|| {
            self.pi.prepare(&key)?;
            self.pi_waiting.prepare(&me)?;
            if self.pi_waiting.get(&me).is_none() {
                // Any queued waiter can be granted the lock before an
                // earlier grant is consumed.
                self.pi_granted
                    .0
                    .try_reserve(self.pi_waiting.0.len() + 1)
                    .map_err(|_| ENOMEM as u64)?;
            }
            if let Some(state) = self.pi.get_mut(&key) {
                if state.owner != owner {
                    return Err(super::errno::EINVAL as u64);
                }
                if !state.waiters.contains(&me) {
                    state.waiters.try_reserve(1).map_err(|_| ENOMEM as u64)?;
                }
                Ok(None)
            } else {
                // Keep room for one owner per contended key, including
                // keys whose owner has exited and been removed.
                self.pi_owned
                    .0
                    .try_reserve(self.pi.0.len() + 1 - self.pi_owned.0.len())
                    .map_err(|_| ENOMEM as u64)?;
                let mut waiters = Vec::new();
                waiters.try_reserve(1).map_err(|_| ENOMEM as u64)?;
                push_reserved(&mut waiters, me);
                Ok(Some(PiState { owner, waiters }))
            }
        })();
        let pending = match prepared {
            Ok(pending) => pending,
            Err(errno) => return PiAttempt::Failed(errno),
        };
        if word & FUTEX_WAITERS == 0 {
            match exchange_word(uaddr, word, word | FUTEX_WAITERS) {
                Ok(true) => {}
                Ok(false) => return PiAttempt::Contended,
                Err(e) => return PiAttempt::Failed(e),
            }
        }
        if let Some(state) = pending {
            self.pi.publish(key, state);
        } else if let Some(state) = self.pi.get_mut(&key) {
            if !state.waiters.contains(&me) {
                push_reserved(&mut state.waiters, me);
            }
        }
        self.pi_owned.publish((owner, key), ());
        self.pi_waiting.publish(me, key);
        self.propagate(owner);
        let realtime = matches!(deadline, Deadline::Realtime(_));
        // Nothing wakes the waiters when a dying owner leaves its CPU:
        // they look again shortly.
        let published = crate::task::scheduler::with_current(|sched| {
            // Sample under the same lock as clock-change wakeups.
            let wake_ns = if owner_state == OwnerState::Dying {
                let recheck = monotonic_ns().saturating_add(PI_DYING_RECHECK_NS);
                Some(deadline.wake_ns().map_or(recheck, |at| at.min(recheck)))
            } else {
                deadline.wake_ns()
            };
            if let Some(thread) = sched.current_thread_mut() {
                thread.realtime_sleep = realtime;
            }
            sched.block_current_for_io_with_timeout(wake_ns)
        })
        .unwrap_or(false);
        if !published {
            self.leave_pi(me);
            return PiAttempt::Failed(super::errno::ESRCH as u64);
        }
        PiAttempt::Blocked
    }

    /// Thread `me` unlocks the priority-inheritance futex `key` at `uaddr`:
    /// hand it to the highest-ranked waiter, or leave it free. Ok(false) when
    /// another store into the word came between, with nothing changed.
    fn pi_unlock(&mut self, key: FutexKey, uaddr: u64, me: u64) -> Result<bool, u64> {
        let word = read_pi_word(uaddr)?;
        if u64::from(word & FUTEX_TID_MASK) != crate::task::scheduler::thread_number(me) {
            return Err(super::errno::EPERM as u64);
        }
        let next = if let Some(state) = self.pi.get(&key) {
            if state.owner != 0 && state.owner != me {
                return Err(super::errno::EINVAL as u64);
            }
            top_waiter(&state.waiters).map(|top| (top, state.waiters.len() > 1))
        } else {
            None
        };
        let Some((next, more)) = next else {
            if !exchange_word(uaddr, word, 0)? {
                return Ok(false);
            }
            if self.pi.get(&key).is_some_and(|state| state.waiters.is_empty()) {
                self.pi.remove(&key);
            }
            self.disown(me, key);
            self.propagate(me);
            return Ok(true);
        };
        let new = crate::task::scheduler::thread_number(next) as u32 | if more { FUTEX_WAITERS } else { 0 };
        if !exchange_word(uaddr, word, new)? {
            return Ok(false);
        }
        self.pi_waiting.remove(&next);
        self.pi_granted.publish(next, ());
        self.disown(me, key);
        if let Some(state) = self.pi.get_mut(&key) {
            state.waiters.retain(|&tid| tid != next);
            state.owner = next;
            if state.waiters.is_empty() {
                self.pi.remove(&key);
            } else {
                self.pi_owned.publish((next, key), ());
            }
        }
        self.propagate(me);
        self.propagate(next);
        crate::task::scheduler::wake_waitqueue_thread(next);
        Ok(true)
    }

    fn prepare_queue(&mut self, key: FutexKey, additional: usize) -> Result<(), u64> {
        if let Some(queue) = self.queues.get_mut(&key) {
            queue.try_reserve(additional).map_err(|_| ENOMEM as u64)?;
        } else if additional != 0 {
            self.queues.prepare(&key)?;
            let mut queue = VecDeque::new();
            queue.try_reserve(additional).map_err(|_| ENOMEM as u64)?;
            self.queues.publish(key, queue);
        }
        Ok(())
    }

    fn enqueue(&mut self, key: FutexKey, waiter: Waiter) -> Result<(), u64> {
        self.queued_on.prepare(&waiter.tid)?;
        self.prepare_queue(key, 1)?;
        self.queued_on.publish(waiter.tid, key);
        push_back_reserved(self.queues.get_mut(&key).expect("prepared futex queue"), waiter);
        Ok(())
    }

    /// Take `tid` off whichever queue it is on. Returns whether it was queued.
    fn remove(&mut self, tid: u64) -> bool {
        let Some(key) = self.queued_on.remove(&tid) else {
            return false;
        };
        if let Some(queue) = self.queues.get_mut(&key) {
            queue.retain(|waiter| waiter.tid != tid);
            if queue.is_empty() {
                self.queues.remove(&key);
            }
        }
        true
    }

    /// Take up to `max` waiters on `key` whose bitset meets `bitset` off the
    /// queue, oldest first, and wake each.
    fn wake(&mut self, key: FutexKey, max: u32, bitset: u32) -> u32 {
        let Some(queue) = self.queues.get_mut(&key) else {
            return 0;
        };
        let mut woken = 0;
        let mut index = 0;
        while woken < max && index < queue.len() {
            if queue[index].bitset & bitset == 0 {
                index += 1;
                continue;
            }
            let Some(waiter) = queue.remove(index) else {
                break;
            };
            self.queued_on.remove(&waiter.tid);
            crate::task::scheduler::wake_waitqueue_thread(waiter.tid);
            woken += 1;
        }
        if queue.is_empty() {
            self.queues.remove(&key);
        }
        woken
    }

    /// Move up to `max` waiters from `from` to the end of `to`, oldest first,
    /// without waking them.
    fn requeue(&mut self, from: FutexKey, to: FutexKey, max: u32) -> u32 {
        if from == to {
            return self.queues.get(&from).map_or(0, |queue| queue.len().min(max as usize) as u32);
        }
        let mut moved = 0;
        while moved < max {
            let Some(waiter) = self.queues.get_mut(&from).and_then(|queue| queue.pop_front()) else {
                break;
            };
            self.queued_on.publish(waiter.tid, to);
            push_back_reserved(self.queues.get_mut(&to).expect("prepared requeue destination"), waiter);
            moved += 1;
        }
        if self.queues.get(&from).is_some_and(|queue| queue.is_empty()) {
            self.queues.remove(&from);
        }
        moved
    }

    #[cfg(feature = "boot_tests")]
    fn count(&self, key: &FutexKey) -> usize {
        self.queues.get(key).map_or(0, |queue| queue.len())
    }
}

/// How a wait's check-and-enqueue section under the futex table ended.
#[derive(PartialEq)]
enum Prepared {
    /// The word could not be read (EFAULT).
    Fault,
    /// The word did not hold the expected value.
    Mismatch,
    /// The absolute deadline had already passed.
    Expired,
    /// The wait queue could not be prepared.
    NoMemory,
    /// The waiter was enqueued and its blocked state was published.
    Queued,
    /// The waiter could not be published and was removed again.
    PublishFailed,
}

/// Global futex wait-queue registry, only taken with interrupts masked and
/// never with PROCESS_MANAGER held: the user-word read under it may fault,
/// and resolving the fault can take PROCESS_MANAGER. The scheduler lock is
/// taken under it.
static FUTEX_QUEUES: Mutex<FutexTable> = Mutex::new(FutexTable::new());

/// The futex table, locked with interrupts masked. Every futex operation on
/// every CPU takes this one lock, so the reschedule IPIs of the wakes made
/// under it are sent once it is released: a slow APIC write held every CPU
/// entering a futex call.
fn with_table<R>(f: impl FnOnce(&mut FutexTable) -> R) -> R {
    crate::arch_without_interrupts(|| {
        crate::task::scheduler::with_resched_ipis_deferred(|| f(&mut lock_table()))
    })
}

/// The futex table, waited for. x86_64: a CPU that waits dispatches nothing
/// meanwhile, so past a few microseconds its peers take what is queued on it
/// (`task::scheduler::LockSpin`).
fn lock_table() -> spin::MutexGuard<'static, FutexTable> {
    #[cfg(target_arch = "x86_64")]
    {
        if let Some(table) = FUTEX_QUEUES.try_lock() {
            return table;
        }
        let mut spin = crate::task::scheduler::LockSpin::new();
        loop {
            if let Some(table) = FUTEX_QUEUES.try_lock() {
                return table;
            }
            spin.tick();
            core::hint::spin_loop();
        }
    }
    #[cfg(not(target_arch = "x86_64"))]
    FUTEX_QUEUES.lock()
}

fn monotonic_ns() -> u64 {
    let (secs, nanos) = crate::time::get_monotonic_time_ns();
    secs * 1_000_000_000 + nanos
}

/// When a futex wait times out.
#[derive(Clone, Copy)]
enum Deadline {
    Never,
    /// CLOCK_MONOTONIC nanoseconds.
    Monotonic(u64),
    /// CLOCK_REALTIME nanoseconds: setting the clock moves it.
    Realtime(i128),
}

impl Deadline {
    /// The CLOCK_MONOTONIC time the scheduler wakes the waiter at, read now.
    fn wake_ns(&self) -> Option<u64> {
        match *self {
            Deadline::Never => None,
            Deadline::Monotonic(at) => Some(at),
            Deadline::Realtime(at) => Some(crate::time::wall_sample().wake_ns(at)),
        }
    }

    fn reached(&self) -> bool {
        match *self {
            Deadline::Never => false,
            Deadline::Monotonic(at) => monotonic_ns() >= at,
            Deadline::Realtime(at) => crate::time::wall_sample().realtime() >= at,
        }
    }
}

/// The key the calling thread's `uaddr` names. A word in a shared mapping is
/// keyed by its physical address unless the operation is private; the caller
/// has touched the word, so its page is present.
fn futex_key(uaddr: u64, private: bool) -> Option<FutexKey> {
    futex_place(uaddr, private).map(|(key, _)| key)
}

/// `futex_key`, and for a word in a shared mapping the object mapped there
/// (`address_space::shared_object`), else 0.
fn futex_place(uaddr: u64, private: bool) -> Option<(FutexKey, u64)> {
    // x86_64: a private word's key needs only the group, which the thread
    // caches after its first lookup, so it is keyed without PROCESS_MANAGER: a
    // CPU that stopped while it held that lock held every futex call up
    // (#1650).
    #[cfg(target_arch = "x86_64")]
    if private {
        let cached = crate::per_cpu::current_thread()
            .map_or(0, |thread| thread.futex_group.load(core::sync::atomic::Ordering::Acquire));
        if cached != 0 {
            return Some(((cached - 1, uaddr), 0));
        }
    }
    // The key group is the caller's address space, shared by its CLONE_VM
    // rows (E2.8): no PROCESS_MANAGER.
    let space = crate::memory::address_space::current()?;
    let group = space.id();
    #[cfg(target_arch = "x86_64")]
    if let Some(thread) = crate::per_cpu::current_thread() {
        thread
            .futex_group
            .store(group.wrapping_add(1), core::sync::atomic::Ordering::Release);
    }
    if private {
        return Some(((group, uaddr), 0));
    }
    // An exiting thread's CLONE_CHILD_CLEARTID word can be named anywhere.
    if uaddr >= crate::memory::layout::USER_STACK_REGION_END {
        return None;
    }
    // A shared word's key translates through the caller's tables, under its
    // mapping lock, which a fork copying them holds exclusive, so the lookup
    // skips the copy wait (`leaf_under_mapping_lock`).
    let shared = {
        let mapping = space.read();
        let addr = VirtAddr::new(uaddr);
        let object = mapping
            .vmas
            .iter()
            .find(|vma| vma.contains(addr))
            .and_then(crate::memory::address_space::shared_object);
        object.and_then(|object| {
            let tables = space.tables();
            let page = Page::<Size4KiB>::containing_address(addr);
            let (frame, _) = tables.table.as_ref()?.leaf_under_mapping_lock(page)?;
            Some(((SHARED_FUTEX, frame.start_address().as_u64() + (uaddr & 0xfff)), object))
        })
    };
    Some(shared.unwrap_or(((group, uaddr), 0)))
}

/// Read the futex word through the user-copy routine, faulting its page in.
/// EFAULT if it cannot be read: another thread of the address space may have
/// unmapped or protected the word since it was last touched, so this is also
/// the read taken under the futex table's lock, where a raw load would fault
/// in the kernel with the table held.
fn read_word(uaddr: u64) -> Result<u32, u64> {
    crate::syscall::userptr::copy_from_user::<u32>(uaddr as *const u32)
        .map_err(|_| super::errno::EFAULT as u64)
}

/// Read a priority-inheritance futex word in one access: a byte-wise copy
/// could join two owners' thread IDs into a third.
fn read_pi_word(uaddr: u64) -> Result<u32, u64> {
    crate::syscall::userptr::read_user_u32(uaddr)
}

/// Read a timespec argument, EINVAL if it is not a valid one.
fn read_timespec(ptr: u64) -> Result<crate::syscall::time::Timespec, u64> {
    let timeout = crate::syscall::userptr::copy_from_user::<crate::syscall::time::Timespec>(
        ptr as *const crate::syscall::time::Timespec,
    )
    .map_err(|_| super::errno::EFAULT as u64)?;
    if timeout.tv_nsec < 0 || timeout.tv_nsec >= 1_000_000_000 || timeout.tv_sec < 0 {
        return Err(super::errno::EINVAL as u64);
    }
    Ok(timeout)
}

/// sys_futex - futex system call.
///
/// A word is read under the futex table's lock, where a fault may not wait for
/// swap and gives EFAULT. The word's page is then brought back and the call
/// made again: a read of the word that fails comes before the call's changes,
/// and a relative timeout runs from the first time.
pub(crate) fn sys_futex(
    uaddr: u64,
    op: u32,
    val: u32,
    timeout: u64,
    uaddr2: u64,
    val3: u32,
    #[cfg(all(target_arch = "aarch64", feature = "profile"))]
    attribution: Option<&crate::profile::futex::FutexCall>,
) -> SyscallResult {
    const SWAP_TRIES: u32 = 4;
    let mut began = None;
    let mut tries = 0;
    loop {
        let result = futex(
            &mut began, uaddr, op, val, timeout, uaddr2, val3,
            #[cfg(all(target_arch = "aarch64", feature = "profile"))]
            attribution,
        );
        let fault = matches!(result, SyscallResult::Err(errno) if errno == super::errno::EFAULT as u64);
        if !fault || tries == SWAP_TRIES || !crate::memory::swap::on() {
            return result;
        }
        let words = [uaddr, uaddr2].map(crate::memory::swap::bring_back);
        // Another thread may have brought the page back since: the first
        // EFAULT is tried again whatever is found.
        if words.iter().any(Result::is_err) || (tries != 0 && !words.contains(&Ok(true))) {
            return result;
        }
        tries += 1;
    }
}

/// `began` is the monotonic time the call began at, once it was read.
fn futex(
    began: &mut Option<u64>,
    uaddr: u64,
    op: u32,
    val: u32,
    timeout: u64,
    uaddr2: u64,
    val3: u32,
    #[cfg(all(target_arch = "aarch64", feature = "profile"))]
    attribution: Option<&crate::profile::futex::FutexCall>,
) -> SyscallResult {
    let cmd = op & FUTEX_CMD_MASK;
    let private = op & FUTEX_PRIVATE_FLAG != 0;
    if op & FUTEX_CLOCK_REALTIME != 0 && cmd != FUTEX_WAIT_BITSET {
        return SyscallResult::Err(super::errno::ENOSYS as u64);
    }

    match cmd {
        FUTEX_WAIT => futex_wait(
            began, uaddr, val, timeout, val3, private,
            #[cfg(all(target_arch = "aarch64", feature = "profile"))]
            attribution,
        ),
        FUTEX_WAIT_BITSET => {
            if val3 == 0 {
                return SyscallResult::Err(super::errno::EINVAL as u64);
            }
            let deadline = if timeout == 0 {
                Deadline::Never
            } else {
                match read_timespec(timeout) {
                    Ok(ts) => {
                        let at = i128::from(ts.tv_sec) * 1_000_000_000 + i128::from(ts.tv_nsec);
                        if op & FUTEX_CLOCK_REALTIME != 0 {
                            Deadline::Realtime(at)
                        } else {
                            Deadline::Monotonic(at.min(i128::from(u64::MAX)) as u64)
                        }
                    }
                    Err(e) => return SyscallResult::Err(e),
                }
            };
            futex_wait_until(
                uaddr, val, deadline, val3, private,
                #[cfg(all(target_arch = "aarch64", feature = "profile"))]
                attribution,
            )
        }
        FUTEX_WAKE => futex_wake(uaddr, val, val3, private, FUTEX_BITSET_MATCH_ANY),
        FUTEX_WAKE_BITSET => {
            if val3 == 0 {
                return SyscallResult::Err(super::errno::EINVAL as u64);
            }
            futex_wake(uaddr, val, 0, private, val3)
        }
        // The second count, nr_requeue, travels in the timeout argument.
        FUTEX_REQUEUE => futex_requeue(uaddr, val, timeout as u32, uaddr2, None, private),
        FUTEX_CMP_REQUEUE => futex_requeue(uaddr, val, timeout as u32, uaddr2, Some(val3), private),
        // FUTEX_LOCK_PI's timeout is an absolute CLOCK_REALTIME time.
        FUTEX_LOCK_PI => {
            let deadline = if timeout == 0 {
                Deadline::Never
            } else {
                match read_timespec(timeout) {
                    Ok(ts) => Deadline::Realtime(i128::from(ts.tv_sec) * 1_000_000_000 + i128::from(ts.tv_nsec)),
                    Err(e) => return SyscallResult::Err(e),
                }
            };
            futex_lock_pi(uaddr, false, deadline, private)
        }
        FUTEX_TRYLOCK_PI => futex_lock_pi(uaddr, true, Deadline::Never, private),
        FUTEX_UNLOCK_PI => futex_unlock_pi(uaddr, private),
        _ => SyscallResult::Err(super::errno::ENOSYS as u64),
    }
}

/// FUTEX_LOCK_PI and FUTEX_TRYLOCK_PI: take the priority-inheritance futex
/// at `uaddr`. While it is held, block (unless `trylock`) with the owner
/// running at least at the caller's rank, until it is handed over, its owner
/// is gone, a signal (EINTR), or `deadline` (ETIMEDOUT).
fn futex_lock_pi(uaddr: u64, trylock: bool, deadline: Deadline, private: bool) -> SyscallResult {
    if uaddr == 0 || uaddr % 4 != 0 {
        return SyscallResult::Err(super::errno::EINVAL as u64);
    }
    if let Err(e) = read_pi_word(uaddr) {
        return SyscallResult::Err(e);
    }
    let Some(me) = crate::task::scheduler::current_thread_id() else {
        return SyscallResult::Err(super::errno::ESRCH as u64);
    };
    let Some(place) = futex_place(uaddr, private) else {
        return SyscallResult::Err(super::errno::ESRCH as u64);
    };
    match pi_take(place, uaddr, me, trylock, deadline, false) {
        Ok(true) => return SyscallResult::Ok(0),
        Ok(false) => {}
        Err(e) => {
            finish_wait(me);
            return SyscallResult::Err(e);
        }
    }
    // Preemption stays disabled from each time the blocked state is published
    // until the signal check below has run (#1230): see
    // `blocking_io::wait_prepared`.
    let result = loop {
        if crate::syscall::check_signals_for_eintr().is_some() {
            break with_table(|table| {
                if table.pi_granted.remove(&me).is_some() {
                    SyscallResult::Ok(0)
                } else {
                    table.leave_pi(me);
                    SyscallResult::Err(super::errno::EINTR as u64)
                }
            });
        }
        let still_waiting = crate::task::scheduler::with_current(|sched| {
            sched.wake_expired_timers();
            sched
                .current_thread_mut()
                .is_some_and(|thread| thread.state == ThreadState::BlockedOnIO)
        })
        .unwrap_or(false);
        if !still_waiting {
            // Woken: handed the futex by its owner's unlock, by the deadline,
            // by CLOCK_REALTIME being set, or because the owner is gone.
            match pi_take(place, uaddr, me, trylock, deadline, true) {
                Ok(true) => break SyscallResult::Ok(0),
                // Blocked again: a signal may have come before that.
                Ok(false) => continue,
                Err(e) => break SyscallResult::Err(e),
            }
        }
        crate::per_cpu::preemption_release();
        crate::task::scheduler::yield_current();
        crate::arch_halt_while_blocked();
        crate::per_cpu::preemption_hold();
    };
    finish_wait(me);
    result
}

/// Try to take the priority-inheritance futex until no other store into the word
/// comes between: whether thread `me` now owns it, else its blocked state is
/// published. On an error it is off the futex's queue. `woken` says that it
/// waited before, so an unlock may have handed it the futex, also between two
/// tries, and its deadline may be what woke it. The deadline ends no later try
/// that finds the futex free. A signal ends the tries as it ends the wait, but a
/// `trylock`, which does not wait, has no answer for one: only a kill ends it.
fn pi_take(
    place: (FutexKey, u64),
    uaddr: u64,
    me: u64,
    trylock: bool,
    deadline: Deadline,
    mut woken: bool,
) -> Result<bool, u64> {
    loop {
        let taken = with_table(|table| {
            if table.pi_granted.remove(&me).is_some() {
                return Some(Ok(true));
            }
            let failed = if core::mem::take(&mut woken) && deadline.reached() {
                super::errno::ETIMEDOUT as u64
            } else {
                match table.pi_attempt(place, uaddr, me, trylock, deadline) {
                    PiAttempt::Acquired => return Some(Ok(true)),
                    PiAttempt::Blocked => return Some(Ok(false)),
                    PiAttempt::Contended
                        if crate::task::park::kill_pending()
                            || !trylock && crate::syscall::check_signals_for_eintr().is_some() =>
                    {
                        super::errno::EINTR as u64
                    }
                    PiAttempt::Contended => return None,
                    PiAttempt::Failed(e) => e,
                }
            };
            table.leave_pi(me);
            Some(Err(failed))
        });
        if let Some(taken) = taken {
            return taken;
        }
        let_others_run();
    }
}

/// Give way, between two tries, to the threads whose stores into the word come
/// between.
fn let_others_run() {
    crate::per_cpu::preemption_release();
    crate::task::scheduler::yield_current();
    crate::per_cpu::preemption_hold();
}

/// FUTEX_UNLOCK_PI: the caller, which the word at `uaddr` names as owner,
/// hands the futex to its highest-ranked waiter or leaves it free (EPERM if
/// the caller does not own it).
fn futex_unlock_pi(uaddr: u64, private: bool) -> SyscallResult {
    if uaddr == 0 || uaddr % 4 != 0 {
        return SyscallResult::Err(super::errno::EINVAL as u64);
    }
    if let Err(e) = read_pi_word(uaddr) {
        return SyscallResult::Err(e);
    }
    let Some(me) = crate::task::scheduler::current_thread_id() else {
        return SyscallResult::Err(super::errno::ESRCH as u64);
    };
    let Some(key) = futex_key(uaddr, private) else {
        return SyscallResult::Err(super::errno::ESRCH as u64);
    };
    loop {
        match with_table(|table| table.pi_unlock(key, uaddr, me)) {
            Ok(true) => return SyscallResult::Ok(0),
            Ok(false) => {}
            Err(e) => return SyscallResult::Err(e),
        }
        // Only a kill ends it early: the caller would go on with the futex held.
        if crate::task::park::kill_pending() {
            return SyscallResult::Err(super::errno::EINTR as u64);
        }
        let_others_run();
    }
}

/// Thread `tid` is exiting: it leaves the priority-inheritance futex it is
/// blocked on, and each one it owns passes to its highest-ranked waiter with
/// FUTEX_OWNER_DIED set. When `tid` is the caller, on its own way out, a
/// futex whose word still names it is taken over from now on. A thread ended
/// from elsewhere (a kill) may still be running in user mode on its CPU, so
/// its futexes are taken over only once it has left that CPU.
pub fn pi_thread_exit(tid: u64) {
    let own_exit = crate::task::scheduler::current_thread_id() == Some(tid);
    with_table(|table| {
        table.pi_granted.remove(&tid);
        table.leave_pi(tid);
        crate::task::scheduler::update_sched_boost(tid, |sched| {
            sched.pi_exited |= own_exit;
            sched.inherited = 0;
        });
        table.leave_owned(tid);
    });
}

/// Thread `tid`, the caller, has executed another program. If it had its
/// number from its process's first thread, no thread has the number under
/// which it owned a futex before, and a thread that queued on one of the first
/// thread's meanwhile took it for the owner: their waiters try again.
pub fn pi_thread_exec(tid: u64) {
    if crate::task::scheduler::thread_number(tid) == tid {
        return;
    }
    with_table(|table| {
        crate::task::scheduler::update_sched_boost(tid, |sched| sched.inherited = 0);
        table.leave_owned(tid);
    });
}

/// Thread `tid`'s own priority changed: if it is blocked on a
/// priority-inheritance futex, the owners along the chain from it rank anew.
pub fn pi_priority_changed(tid: u64) {
    with_table(|table| {
        if let Some(owner) = table
            .pi_waiting
            .get(&tid)
            .and_then(|key| table.pi.get(key))
            .map(|state| state.owner)
            .filter(|&owner| owner != 0)
        {
            table.propagate(owner);
        }
    });
}

/// FUTEX_WAIT_BITSET: wait on `uaddr` while it holds `expected_val`, until a
/// wake whose bitset meets `bitset`, a signal, or the absolute `deadline`.
fn futex_wait_until(
    uaddr: u64,
    expected_val: u32,
    deadline: Deadline,
    bitset: u32,
    private: bool,
    #[cfg(all(target_arch = "aarch64", feature = "profile"))]
    attribution: Option<&crate::profile::futex::FutexCall>,
) -> SyscallResult {
    if uaddr == 0 || uaddr % 4 != 0 {
        return SyscallResult::Err(super::errno::EINVAL as u64);
    }
    if let Err(e) = read_word(uaddr) {
        return SyscallResult::Err(e);
    }
    let Some(thread_id) = crate::task::scheduler::current_thread_id() else {
        return SyscallResult::Err(super::errno::ESRCH as u64);
    };
    let Some(key) = futex_key(uaddr, private) else {
        return SyscallResult::Err(super::errno::ESRCH as u64);
    };
    let realtime = matches!(deadline, Deadline::Realtime(_));

    let prepared = with_table(|table| {
        let Ok(current) = read_word(uaddr) else {
            return Prepared::Fault;
        };
        if current != expected_val {
            return Prepared::Mismatch;
        }
        if deadline.reached() {
            return Prepared::Expired;
        }
        if table.enqueue(key, Waiter { tid: thread_id, bitset }).is_err() {
            return Prepared::NoMemory;
        }
        let published = crate::task::scheduler::with_current(|sched| {
            if let Some(thread) = sched.current_thread_mut() {
                thread.realtime_sleep = realtime;
            }
            sched.block_current_for_io_with_timeout(deadline.wake_ns())
        })
        .unwrap_or(false);
        if published {
            Prepared::Queued
        } else {
            table.remove(thread_id);
            Prepared::PublishFailed
        }
    });
    match prepared {
        Prepared::NoMemory => return SyscallResult::Err(ENOMEM as u64),
        Prepared::Fault => return SyscallResult::Err(super::errno::EFAULT as u64),
        Prepared::Mismatch => return SyscallResult::Err(super::errno::EAGAIN as u64),
        Prepared::Expired => return SyscallResult::Err(super::errno::ETIMEDOUT as u64),
        Prepared::PublishFailed => {
            finish_wait(thread_id);
            return SyscallResult::Err(super::errno::ESRCH as u64);
        }
        Prepared::Queued => {}
    }
    #[cfg(all(target_arch = "aarch64", feature = "profile"))]
    if let Some(call) = attribution {
        call.queued();
    }

    // Preemption stays disabled until the signal check below has run (#1230):
    // see `blocking_io::wait_prepared`.
    let result = loop {
        if crate::syscall::check_signals_for_eintr().is_some() {
            break if with_table(|table| table.remove(thread_id)) {
                SyscallResult::Err(super::errno::EINTR as u64)
            } else {
                SyscallResult::Ok(0)
            };
        }
        let still_waiting = crate::task::scheduler::with_current(|sched| {
            sched.wake_expired_timers();
            sched
                .current_thread_mut()
                .is_some_and(|thread| thread.state == ThreadState::BlockedOnIO)
        })
        .unwrap_or(false);
        if !still_waiting {
            // Woken: by a waker, which took this thread off its queue, by the
            // deadline, or by CLOCK_REALTIME being set.
            let outcome = with_table(|table| {
                if table.queued_on.get(&thread_id).is_none() {
                    return Some(SyscallResult::Ok(0));
                }
                if deadline.reached() {
                    table.remove(thread_id);
                    return Some(SyscallResult::Err(super::errno::ETIMEDOUT as u64));
                }
                // Not yet: wait again, to the deadline as it now stands.
                let published = crate::task::scheduler::with_current(|sched| {
                    sched.block_current_for_io_with_timeout(deadline.wake_ns())
                })
                .unwrap_or(false);
                if published {
                    None
                } else {
                    table.remove(thread_id);
                    Some(SyscallResult::Err(super::errno::EINTR as u64))
                }
            });
            if let Some(result) = outcome {
                break result;
            }
        }
        crate::per_cpu::preemption_release();
        crate::task::scheduler::yield_current();
        crate::arch_halt_while_blocked();
        crate::per_cpu::preemption_hold();
    };
    finish_wait(thread_id);
    result
}

/// Leave a futex wait: the thread runs on in its syscall.
fn finish_wait(thread_id: u64) {
    crate::task::scheduler::with_thread_mut(thread_id, |thread| {
        if thread.state == ThreadState::BlockedOnIO {
            thread.set_ready();
        }
        thread.wake_time_ns = None;
        thread.realtime_sleep = false;
        thread.blocked_in_syscall = false;
    });
    #[cfg(target_arch = "aarch64")]
    ensure_current_address_space();
}

/// FUTEX_REQUEUE and FUTEX_CMP_REQUEUE: wake up to `nr_wake` waiters on
/// `uaddr` and move up to `nr_requeue` of the rest to `uaddr2`. With
/// `expected`, only while `uaddr` holds it (EAGAIN otherwise). Returns how
/// many were woken or moved.
fn futex_requeue(
    uaddr: u64,
    nr_wake: u32,
    nr_requeue: u32,
    uaddr2: u64,
    expected: Option<u32>,
    private: bool,
) -> SyscallResult {
    if uaddr == 0 || uaddr % 4 != 0 || uaddr2 == 0 || uaddr2 % 4 != 0 {
        return SyscallResult::Err(super::errno::EINVAL as u64);
    }
    if (nr_wake as i32) < 0 || (nr_requeue as i32) < 0 {
        return SyscallResult::Err(super::errno::EINVAL as u64);
    }
    if let Err(e) = read_word(uaddr).and_then(|_| read_word(uaddr2)) {
        return SyscallResult::Err(e);
    }
    let (Some(from), Some(to)) = (futex_key(uaddr, private), futex_key(uaddr2, private)) else {
        return SyscallResult::Err(super::errno::ESRCH as u64);
    };
    with_table(|table| {
        if let Some(expected) = expected {
            match read_word(uaddr) {
                Ok(current) if current == expected => {}
                Ok(_) => return SyscallResult::Err(super::errno::EAGAIN as u64),
                Err(e) => return SyscallResult::Err(e),
            }
        }
        if from != to {
            let remaining = table.queues.get(&from).map_or(0, VecDeque::len)
                .saturating_sub(nr_wake as usize);
            if let Err(errno) = table.prepare_queue(to, remaining.min(nr_requeue as usize)) {
                return SyscallResult::Err(errno);
            }
        }
        let woken = table.wake(from, nr_wake, FUTEX_BITSET_MATCH_ANY);
        let moved = table.requeue(from, to, nr_requeue);
        SyscallResult::Ok(u64::from(woken) + u64::from(moved))
    })
}

/// FUTEX_WAIT: atomically check *uaddr == expected_val and enqueue the
/// current thread if it matches.
fn futex_wait(
    began: &mut Option<u64>,
    uaddr: u64,
    expected_val: u32,
    timeout_ptr: u64,
    _val3: u32,
    private: bool,
    #[cfg(all(target_arch = "aarch64", feature = "profile"))]
    attribution: Option<&crate::profile::futex::FutexCall>,
) -> SyscallResult {
    // Arming handshake for the #584 oracle driver. This arm is compiled in only
    // where the oracle seam itself is; a production kernel ignores val3, honours
    // the probe's timeout and returns ETIMEDOUT, which is how the driver learns
    // the seam is absent and skips instead of blocking init forever.
    #[cfg(feature = "boot_tests")]
    if crate::syscall::futex_oracle::is_probe(_val3) {
        return SyscallResult::Ok(crate::syscall::futex_oracle::PROBE_ACK);
    }

    if uaddr == 0 || uaddr % 4 != 0 {
        return SyscallResult::Err(super::errno::EINVAL as u64);
    }

    if crate::syscall::userptr::validate_user_ptr_read::<u32>(uaddr as *const u32).is_err() {
        return SyscallResult::Err(super::errno::EFAULT as u64);
    }

    // #627: the oracle's stage3_elapsed_ok bit must be anchored to the same
    // clock read the deadline below is computed from, not to a later read
    // taken after process-manager lookups. Captured here, unconditionally,
    // so the boot_tests build can hand it to the oracle as its measurement
    // origin (see the record_arm call site below).
    #[cfg(feature = "boot_tests")]
    let mut deadline_base_ns: Option<u64> = None;

    let (user_wake_time_ns, zero_timeout) = if timeout_ptr != 0 {
        let timeout = match crate::syscall::userptr::copy_from_user::<crate::syscall::time::Timespec>(
            timeout_ptr as *const crate::syscall::time::Timespec,
        ) {
            Ok(timeout) => timeout,
            Err(_) => return SyscallResult::Err(super::errno::EFAULT as u64),
        };

        if timeout.tv_nsec < 0 || timeout.tv_nsec >= 1_000_000_000 || timeout.tv_sec < 0 {
            return SyscallResult::Err(super::errno::EINVAL as u64);
        }

        let now_ns = *began.get_or_insert_with(|| {
            let (cur_secs, cur_nanos) = crate::time::get_monotonic_time_ns();
            cur_secs as u64 * 1_000_000_000 + cur_nanos as u64
        });
        #[cfg(feature = "boot_tests")]
        {
            deadline_base_ns = Some(now_ns);
        }
        let relative_ns = timeout.tv_sec as u64 * 1_000_000_000 + timeout.tv_nsec as u64;
        (Some(now_ns.saturating_add(relative_ns)), relative_ns == 0)
    } else {
        (None, false)
    };

    // Pre-touch the word before taking any lock. The in-lock read below is
    // intentionally a single volatile read; this tree has no user-copy fault
    // fixup table to recover if the mapping disappears after this touch.
    if crate::syscall::userptr::copy_from_user::<u32>(uaddr as *const u32).is_err() {
        return SyscallResult::Err(super::errno::EFAULT as u64);
    }

    let thread_id = match crate::task::scheduler::current_thread_id() {
        Some(id) => id,
        None => return SyscallResult::Err(super::errno::ESRCH as u64),
    };

    // Resolve the process-manager state before taking FUTEX_QUEUES. The
    // manager guard is fully released by futex_key's return.
    let key = match futex_key(uaddr, private) {
        Some(key) => key,
        None => return SyscallResult::Err(super::errno::ESRCH as u64),
    };
    #[cfg(feature = "boot_tests")]
    let tg_id = key.0;

    #[cfg(feature = "boot_tests")]
    let oracle_stage = crate::syscall::futex_oracle::arm_from_val3(_val3);
    #[cfg(feature = "boot_tests")]
    let oracle_deadline = oracle_stage.map(|stage| {
        // Anchor the oracle's elapsed measurement to deadline_base_ns (the
        // same read the deadline above used), not to a fresh read taken here
        // -- that later origin was #627 (this call site sat strictly after
        // the process-manager lookup above, understating elapsed by exactly
        // that lookup's cost). No timeout means no deadline to anchor to, so
        // record_arm falls back to reading the clock itself -- the pre-#627
        // fallback shape, kept only for that untimed case.
        // claim-lint:ok: #627 -- the fallback path is unreachable for every
        // oracle stage on this branch (stage1/2/3 all pass a nonzero timeout
        // in userspace/programs/src/futex_handoff_oracle.rs), kept only as a
        // defensive default; see validate_futex_oracle_record_arm_anchor in
        // tests/teardown_structure.rs.
        let base_ns = deadline_base_ns.unwrap_or_else(|| {
            let (seconds, nanos) = crate::time::get_monotonic_time_ns();
            seconds as u64 * 1_000_000_000 + nanos as u64
        });
        crate::syscall::futex_oracle::record_arm(stage, tg_id, uaddr, base_ns)
    });

    let effective_wake_time_ns = {
        #[cfg(feature = "boot_tests")]
        {
            match (user_wake_time_ns, oracle_deadline) {
                (Some(user_deadline), Some(oracle_deadline)) => {
                    Some(core::cmp::min(user_deadline, oracle_deadline))
                }
                (Some(user_deadline), None) => Some(user_deadline),
                (None, Some(oracle_deadline)) => Some(oracle_deadline),
                (None, None) => None,
            }
        }
        #[cfg(not(feature = "boot_tests"))]
        {
            user_wake_time_ns
        }
    };

    crate::proof_cover!(FutexSection);

    #[cfg(not(feature = "coreproof_mut_futex_section"))]
    let mut value_matches = false;

    // CORE-PROOF MUTATION LEG `coreproof_mut_futex_section` (#584, fixed by PR
    // #604): the value check runs in its OWN critical section, which is then
    // dropped before the section below re-takes the map lock to enqueue and
    // publish the waiter. A wake landing in that gap is lost. PR #604 made
    // check, enqueue and publication one section, which is the unmutated form
    // immediately below. Test profiles only.
    #[cfg(feature = "coreproof_mut_futex_section")]
    let value_matches = {
        let _queues = FUTEX_QUEUES.lock();
        read_word(uaddr).is_ok_and(|current_val| current_val == expected_val)
    };
    #[cfg(feature = "coreproof_mut_futex_section")]
    let split_precheck = value_matches && !zero_timeout;

    // STAGE 1's seam. It must remain immediately before the section that
    // ENQUEUES and PUBLISHES the waiter, with the map lock free, so the wake it
    // drives is one a correct implementation cannot lose: #584 is lost exactly
    // when a wake lands after the value check and before the publication.
    //
    // In a correct build there is nothing between the seam and the check — they
    // are one section — so the drive changes the value, the in-lock check sees
    // the change, and the wait returns EAGAIN having never enqueued. Split that
    // section and the same seam lands INSIDE the split: the check has already
    // decided on a stale value, the wake finds nothing queued, and the waiter
    // publishes itself into a queue no wake will visit again. The oracle then
    // reports the loss through its own backstop as `stage1_ret=RESCUED`,
    // `stage1_parked=1` and `rescues=1`.
    //
    // The seam moved here from above the value check in round 3 of the
    // core-proof pilot. In a build without the split the two positions are the
    // same position — only a `let` binding and compiled-out code sit between
    // them — so this is a no-op for every shipping profile and a real race for
    // the one that reopens the window.
    #[cfg(feature = "boot_tests")]
    if oracle_stage == Some(crate::syscall::futex_oracle::Stage::S1) {
        crate::syscall::futex_oracle::stage1_drive(tg_id, uaddr, expected_val);
    }

    let prepare_outcome = with_table(|table| {
        let proceed = {
            #[cfg(feature = "coreproof_mut_futex_section")]
            {
                split_precheck
            }
            #[cfg(not(feature = "coreproof_mut_futex_section"))]
            {
                // A word unmapped or protected since the touch above is
                // EFAULT, not a kernel fault with the table held.
                let Ok(current_val) = read_word(uaddr) else {
                    return Prepared::Fault;
                };
                value_matches = current_val == expected_val;
                value_matches && !zero_timeout
            }
        };
        if !proceed {
            return Prepared::Mismatch;
        }
        if table.enqueue(
            key,
            Waiter {
                tid: thread_id,
                bitset: FUTEX_BITSET_MATCH_ANY,
            },
        ).is_err() {
            return Prepared::NoMemory;
        }
        let published = crate::task::scheduler::with_current(|sched| {
            sched.block_current_for_io_with_timeout(effective_wake_time_ns)
        })
        .unwrap_or(false);
        if published {
            Prepared::Queued
        } else {
            table.remove(thread_id);
            Prepared::PublishFailed
        }
    });

    match prepare_outcome {
        Prepared::NoMemory => SyscallResult::Err(ENOMEM as u64),
        // Not produced here: FUTEX_WAIT's deadline is relative, and a zero
        // timeout is a Mismatch with the value matching.
        Prepared::Expired => SyscallResult::Err(super::errno::ETIMEDOUT as u64),
        Prepared::Fault => {
            #[cfg(feature = "boot_tests")]
            oracle_finish(
                oracle_stage,
                false,
                crate::syscall::futex_oracle::OracleRet::Other,
            );
            SyscallResult::Err(super::errno::EFAULT as u64)
        }
        Prepared::Mismatch => {
            #[cfg(feature = "boot_tests")]
            oracle_finish(
                oracle_stage,
                false,
                if zero_timeout && value_matches {
                    crate::syscall::futex_oracle::OracleRet::Etimedout
                } else {
                    crate::syscall::futex_oracle::OracleRet::Eagain
                },
            );
            if zero_timeout && value_matches {
                SyscallResult::Err(super::errno::ETIMEDOUT as u64)
            } else {
                SyscallResult::Err(super::errno::EAGAIN as u64)
            }
        }
        Prepared::PublishFailed => {
            #[cfg(feature = "boot_tests")]
            oracle_finish(
                oracle_stage,
                false,
                crate::syscall::futex_oracle::OracleRet::Esrch,
            );
            SyscallResult::Err(super::errno::ESRCH as u64)
        }
        Prepared::Queued => {
            #[cfg(all(target_arch = "aarch64", feature = "profile"))]
            if let Some(call) = attribution {
                call.queued();
            }
            #[cfg(feature = "boot_tests")]
            {
                if let Some(stage) = oracle_stage {
                    crate::syscall::futex_oracle::record_enqueued(stage);
                }
            }

            #[cfg(feature = "boot_tests")]
            if oracle_stage == Some(crate::syscall::futex_oracle::Stage::S2) {
                // First point after the critical section at which a waker can
                // observe the waiter. The map lock is dropped above.
                crate::syscall::futex_oracle::stage2_drive(tg_id, uaddr);
            }

            // Preemption stays disabled until the signal check below has run (#1230):
            // see `blocking_io::wait_prepared`.

            #[cfg(feature = "boot_tests")]
            let mut oracle_parked = false;
            let mut signal_pending = false;
            // What the timer heap's pops of this wait saw, carried out of the
            // loop for the record below (#608 F4). It is a plain field read
            // taken inside the scheduler access this loop already performs.
            let mut timer_pop: Option<crate::task::thread::TimerPopRecord> = None;
            loop {
                if crate::syscall::check_signals_for_eintr().is_some() {
                    signal_pending = true;
                    break;
                }

                let (still_waiting, pop_observation) =
                    crate::task::scheduler::with_current(|sched| {
                        sched.wake_expired_timers();
                        sched
                            .current_thread_mut()
                            .map(|thread| {
                                (
                                    thread.state == ThreadState::BlockedOnIO,
                                    thread.timer_pop,
                                )
                            })
                            .unwrap_or((false, None))
                    })
                    .unwrap_or((false, None));

                if pop_observation.is_some() {
                    timer_pop = pop_observation;
                }

                if !still_waiting {
                    break;
                }

                #[cfg(feature = "boot_tests")]
                if let Some(deadline) = oracle_deadline {
                    if crate::syscall::futex_oracle::deadline_passed(deadline) {
                        crate::syscall::futex_oracle::record_parked(
                            oracle_stage.expect("oracle deadline requires an armed stage"),
                        );
                        oracle_parked = true;
                        break;
                    }
                }

                crate::per_cpu::preemption_release();
                crate::task::scheduler::yield_current();
                crate::arch_halt_while_blocked();
                crate::per_cpu::preemption_hold();
            }

            let removed_by_me = with_table(|table| table.remove(thread_id));
            finish_wait(thread_id);

            #[cfg(feature = "boot_tests")]
            if removed_by_me && !oracle_parked {
                if let (Some(stage), Some(deadline)) = (oracle_stage, oracle_deadline) {
                    let user_timeout_expired = user_wake_time_ns.is_some_and(|deadline| {
                        let (seconds, nanos) = crate::time::get_monotonic_time_ns();
                        let now_ns = seconds as u64 * 1_000_000_000 + nanos as u64;
                        now_ns >= deadline
                    });

                    if crate::syscall::futex_oracle::deadline_passed(deadline)
                        && !user_timeout_expired
                    {
                        crate::syscall::futex_oracle::record_parked(stage);
                        oracle_parked = true;
                    }
                }
            }

            // One clock read, taken once and used by both the arbitration and
            // the record, so the record reports the value the decision was
            // actually made on rather than a second, later sample.
            let arbitration_now_ns = user_wake_time_ns.map(|_| {
                let (seconds, nanos) = crate::time::get_monotonic_time_ns();
                seconds as u64 * 1_000_000_000 + nanos as u64
            });
            let deadline_reached = match (user_wake_time_ns, arbitration_now_ns) {
                (Some(deadline), Some(now_ns)) => now_ns >= deadline,
                _ => false,
            };

            let result = if removed_by_me {
                if signal_pending {
                    SyscallResult::Err(super::errno::EINTR as u64)
                } else if deadline_reached {
                    SyscallResult::Err(super::errno::ETIMEDOUT as u64)
                } else {
                    SyscallResult::Ok(0)
                }
            } else {
                // The waker won the queue arbitration, even if the deadline
                // or a signal became observable at the same time.
                SyscallResult::Ok(0)
            };

            // The failure arbitration of a timed wait: the caller asked for a
            // deadline and is about to be told something other than
            // ETIMEDOUT, having either come out of the wait with nobody
            // dequeuing it or come out after its deadline had already passed.
            // A wait a real waker satisfied before its deadline is the one
            // shape excluded here, because that is the shape that is correct.
            if let (Some(deadline), Some(now_ns)) = (user_wake_time_ns, arbitration_now_ns) {
                let timed_out = matches!(
                    result,
                    SyscallResult::Err(errno) if errno == super::errno::ETIMEDOUT as u64
                );
                if !timed_out && (removed_by_me || deadline_reached) {
                    crate::syscall::futex_timeout_record::record(
                        &crate::syscall::futex_timeout_record::TimedWaitRecord {
                            thread_id,
                            removed_by_me,
                            signal_pending,
                            user_deadline_ns: deadline,
                            now_ns,
                            timer_pop,
                            errno: match result {
                                SyscallResult::Err(errno) => errno,
                                SyscallResult::Ok(_) => 0,
                            },
                        },
                    );
                }
            }

            #[cfg(feature = "boot_tests")]
            oracle_finish(
                oracle_stage,
                true,
                if oracle_parked {
                    crate::syscall::futex_oracle::OracleRet::Rescued
                } else {
                    match result {
                        SyscallResult::Ok(_) => crate::syscall::futex_oracle::OracleRet::Zero,
                        SyscallResult::Err(errno) if errno == super::errno::EINTR as u64 => {
                            crate::syscall::futex_oracle::OracleRet::Eintr
                        }
                        SyscallResult::Err(errno) if errno == super::errno::ETIMEDOUT as u64 => {
                            crate::syscall::futex_oracle::OracleRet::Etimedout
                        }
                        _ => crate::syscall::futex_oracle::OracleRet::Other,
                    }
                },
            );

            result
        }
    }
}

/// FUTEX_WAKE and FUTEX_WAKE_BITSET: wake up to `max_wake` threads waiting on
/// the futex at `uaddr` whose wait's bitset meets `bitset`.
fn futex_wake(uaddr: u64, max_wake: u32, _val3: u32, private: bool, bitset: u32) -> SyscallResult {
    #[cfg(feature = "boot_tests")]
    if bitset == FUTEX_BITSET_MATCH_ANY && crate::syscall::futex_oracle::is_report(_val3) {
        crate::syscall::futex_oracle::report();
        return SyscallResult::Ok(0);
    }

    if uaddr == 0 || uaddr % 4 != 0 {
        return SyscallResult::Err(super::errno::EINVAL as u64);
    }
    // A shared futex is keyed by its page, which must be present.
    if !private {
        if let Err(e) = read_word(uaddr) {
            return SyscallResult::Err(e);
        }
    }
    let Some(key) = futex_key(uaddr, private) else {
        return SyscallResult::Err(super::errno::ESRCH as u64);
    };
    SyscallResult::Ok(u64::from(with_table(|table| table.wake(key, max_wake, bitset))))
}

/// Perform a FUTEX_WAKE on a specific address for a specific thread group.
pub fn futex_wake_for_thread_group(tg_id: u64, uaddr: u64, max_wake: u32) -> u32 {
    with_table(|table| table.wake((tg_id, uaddr), max_wake, FUTEX_BITSET_MATCH_ANY))
}

/// The calling thread is exiting and has cleared its CLONE_CHILD_CLEARTID word
/// at `uaddr`: wake every waiter on it, as a FUTEX_WAKE that is not private
/// would (a word in a shared mapping is keyed by its page). `tg_id` keys the
/// word if it cannot be resolved.
pub fn futex_wake_cleared_tid(tg_id: u64, uaddr: u64) {
    let key = futex_key(uaddr, false).unwrap_or((tg_id, uaddr));
    with_table(|table| table.wake(key, u32::MAX, FUTEX_BITSET_MATCH_ANY));
}

#[cfg(target_arch = "aarch64")]
/// Duplicate of time.rs's private helper because time.rs is prohibited from
/// modification.
fn ensure_current_address_space() {
    let thread_id = match crate::task::scheduler::current_thread_id() {
        Some(id) => id,
        None => return,
    };

    let manager_guard = crate::process::manager();
    if let Some(ref manager) = *manager_guard {
        if let Some((_pid, process)) = manager.find_process_by_thread(thread_id) {
            // A thread's own table, or the one its CLONE_VM group shares.
            let ttbr0_value = process.cr3_value();
            if let Some(ttbr0_value) = ttbr0_value {
                crate::arch_impl::aarch64::ttbr0::restore_process_ttbr0(ttbr0_value);
            }
        }
    }
}

#[cfg(feature = "boot_tests")]
pub(crate) fn oracle_queue_residual(keys: [FutexKey; 3]) -> u64 {
    with_table(|table| keys.iter().map(|key| table.count(key) as u64).sum())
}

#[cfg(feature = "boot_tests")]
fn oracle_finish(
    stage: Option<crate::syscall::futex_oracle::Stage>,
    enqueued: bool,
    ret: crate::syscall::futex_oracle::OracleRet,
) {
    if let Some(stage) = stage {
        crate::syscall::futex_oracle::record_return(
            stage,
            ret,
            crate::syscall::futex_oracle::elapsed_since_arm(stage),
        );
        if enqueued {
            crate::syscall::futex_oracle::record_left(stage);
        }
    }
}
