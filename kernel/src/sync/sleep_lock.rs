//! The sleeping lock types: `SleepLock<T>` and `SleepRwLock<T>` (E2.6a,
//! docs/plans/e2-sleepable-contexts.md §4.1).
//!
//! A contender parks through `park::wait` instead of spinning, and holding
//! one changes no preemption depth, so its holder may block (filesystem
//! state, and from E2.8 the address-space mapping lock). Our own design, from
//! the E2 plan and Lampson and Redell's monitor semantics (CACM 23(2), 1980):
//! a wake is a hint, and the woken contender tries the lock again.
//!
//! The mechanism is the one BreenFS's `MountLock` used since E24 ledger 309
//! (C1), moved here so that `MountLock` becomes an instance (§8, E2.6a):
//!
//! * a contender announces itself in `waiters`, then parks with "the lock can
//!   be taken" as the condition, which the queue evaluates atomically with
//!   publishing the wait;
//! * a release stores the free state, then wakes only if a contender is
//!   announced. The release's store-then-load and the contender's
//!   increment-then-recheck are the store-buffering shape, so both sides go
//!   through `park::announce` and `park::should_wake`, which carry the full
//!   barrier (§3.4);
//! * a contender of an exclusive lock looks at it for a while before it parks,
//!   for most are held for a few microseconds, less than a park and a wake
//!   cost; a release wakes the contender that waits longest, and only when no
//!   other is at hand to take the lock, or one has waited long
//!   ([`Parker::hand_on`]). Few threads then pass a busy lock around while the
//!   rest sleep (Dice, "Malthusian Locks", EuroSys 2017);
//! * a new contender may take an exclusive lock that a release has just freed
//!   before the woken one gets to it. That happens to a woken contender once: it
//!   then waits in a line, and the next release gives the lock to the oldest
//!   there without freeing it ([`SleepLock::wait_to_be_given`]);
//! * a release that may admit several, and a progress sequence, wake each
//!   waiter;
//! * blocking entry points reject hard IRQ before trying the lock; other
//!   contexts that `park::context` refuses keep the spin fallback.
//!
//! Host builds (`cfg(test)`, in `tools/breenfs-host-tests` and
//! `tools/sync-host-tests`) park on a condition variable instead.

use super::{line::{Line, Place}, lock_core::{Class, NotSend}};
use core::{
    cell::UnsafeCell,
    marker::PhantomData,
    ops::{Deref, DerefMut},
    panic::Location,
    sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
};

/// How long a contender of an exclusive lock looks at it before it parks:
/// about what the park and its wake cost.
const LOOK_NS: u64 = 20_000;
/// How many look at once.
const LOOKERS: u32 = 2;
/// How long a parked contender may wait for a wake while others are at hand.
const TURN_NS: u64 = 500_000;
#[cfg(not(test))]
type LineLock = super::SpinLock<Line<u64>>;
#[cfg(test)]
type LineLock = std::sync::Mutex<Line<u64>>;

fn clock_ns() -> u64 {
    #[cfg(not(test))]
    {
        let (seconds, nanos) = crate::time::get_monotonic_time_ns();
        seconds * 1_000_000_000 + nanos
    }
    #[cfg(test)]
    {
        static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
        START.get_or_init(std::time::Instant::now).elapsed().as_nanos() as u64
    }
}

/// An interruptible acquisition gave up: a kill must unwind the caller.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Interrupted;

/// How a contender's park ended.
struct Parked {
    /// False when an interruptible acquisition must unwind for a kill.
    go_on: bool,
    /// A release woke it.
    woken: bool,
}

/// The contenders' side of a sleeping lock: the announced count and the
/// queue they park on.
struct Parker {
    waiters: AtomicU32,
    /// A contender of an exclusive lock was woken and has not tried it yet.
    handed: AtomicBool,
    /// The contenders of an exclusive lock that look at it now.
    lookers: AtomicU32,
    /// From when on a release wakes a contender though others are at hand.
    turn_ns: AtomicU64,
    #[cfg(not(test))]
    queue: crate::task::waitqueue::WaitQueue,
    #[cfg(test)]
    host: HostPark,
}

impl Parker {
    const fn new() -> Self {
        Self {
            waiters: AtomicU32::new(0),
            handed: AtomicBool::new(false),
            lookers: AtomicU32::new(0),
            turn_ns: AtomicU64::new(0),
            #[cfg(not(test))]
            queue: crate::task::waitqueue::WaitQueue::new(),
            #[cfg(test)]
            host: HostPark::new(),
        }
    }

    /// After a release: wake the announced contenders, if any.
    fn released(&self) {
        #[cfg(not(test))]
        let announced = crate::task::park::should_wake(&self.waiters);
        #[cfg(test)]
        let announced = self.waiters.load(Ordering::SeqCst) != 0;
        if announced {
            self.wake();
        }
    }

    /// Call `take` until it succeeds, for `LOOK_NS` at most.
    fn look(&self, take: impl Fn() -> bool) -> bool {
        #[cfg(test)]
        if host_park::installed() {
            return false;
        }
        let mut taken = false;
        if self.lookers.fetch_add(1, Ordering::SeqCst) < LOOKERS {
            let end = clock_ns() + LOOK_NS;
            while !taken && clock_ns() < end {
                (0..8).for_each(|_| core::hint::spin_loop());
                taken = take();
            }
        }
        self.lookers.fetch_sub(1, Ordering::SeqCst);
        taken
    }

    /// After a release of an exclusive lock: wake the contender that waits
    /// longest, unless another is at hand: one that was woken before and is
    /// still on its way, or, until the longest wait has lasted `TURN_NS`, one
    /// that looks at the lock.
    ///
    /// Each of them stops being at hand (`handed` false, `lookers` one less)
    /// before it looks at the lock for the last time, and a release frees the
    /// lock before it asks who is at hand. So either that contender finds the
    /// lock free, or the release sees that it has gone and wakes one. Whoever
    /// takes the lock hands it on in turn, and one that gives up does so at
    /// once.
    fn hand_on(&self) {
        #[cfg(not(test))]
        let announced = crate::task::park::should_wake(&self.waiters);
        #[cfg(test)]
        let announced = self.waiters.load(Ordering::SeqCst) != 0;
        if !announced || self.handed.load(Ordering::SeqCst) {
            return;
        }
        let now = clock_ns();
        if self.lookers.load(Ordering::SeqCst) != 0 && now < self.turn_ns.load(Ordering::Relaxed) {
            return;
        }
        if !self.handed.swap(true, Ordering::SeqCst) {
            self.turn_ns.store(now + TURN_NS, Ordering::Relaxed);
            if !self.wake_one() {
                // Announced and not in the queue yet: it looks at the lock there.
                self.handed.store(false, Ordering::SeqCst);
            }
        }
    }

    /// `park` for one turn at an exclusive lock (`hand_on`).
    fn park_for_turn(&self, free: impl Fn() -> bool, interruptible: bool) -> Parked {
        let parked = self.park(free, interruptible);
        self.handed.store(false, Ordering::SeqCst);
        parked
    }

    /// Wake the contender that waits longest, if one is announced.
    fn released_to_one(&self) {
        #[cfg(not(test))]
        let announced = crate::task::park::should_wake(&self.waiters);
        #[cfg(test)]
        let announced = self.waiters.load(Ordering::SeqCst) != 0;
        if announced {
            self.wake_one();
        }
    }

    /// After a release under a lock the scheduler path takes
    /// (PROCESS_MANAGER): wake the announced contenders through the
    /// lock-free wake inbox, not the scheduler lock.
    fn released_deferred(&self) {
        #[cfg(not(test))]
        if crate::task::park::should_wake(&self.waiters) {
            self.queue.notify_all_deferred();
        }
        #[cfg(test)]
        if self.waiters.load(Ordering::SeqCst) != 0 {
            self.host.deferred_wakes.fetch_add(1, Ordering::SeqCst);
            let _sleep = self.host.sleep.lock().unwrap();
            self.host.wake.notify_all();
        }
    }

    /// Park until a release or, for an interruptible acquisition, a kill; the
    /// caller tries again, unless that acquisition must unwind for a kill.
    ///
    /// There is no deadline. Each release stores first and then calls
    /// `released` or `released_deferred`, whose barrier pairs with `announce`'s:
    /// either the releaser reads this thread's count and wakes the queue, or
    /// `free`, checked under the queue's lock, reads the release.
    #[cfg(not(test))]
    fn park(&self, free: impl Fn() -> bool, interruptible: bool) -> Parked {
        use crate::task::{
            park::{self, WaitEnd, WaitMode},
            thread::{current_wait_must_unwind, KillCustody},
        };
        // An acquisition that no kill ends sleeps through a pending one.
        let _custody = if interruptible { None } else { KillCustody::try_enter() };
        park::announce(&self.waiters);
        let end = park::wait(&self.queue, free, None, WaitMode::Uninterruptible);
        park::withdraw(&self.waiters);
        match end {
            // A context that may not park: the receipt is written; spin.
            Err(_) => core::hint::spin_loop(),
            Ok(WaitEnd::Killed | WaitEnd::NoMemory) => {
                if !interruptible || !current_wait_must_unwind() {
                    park::retry_pause();
                }
            }
            Ok(_) => {}
        }
        Parked { go_on: !interruptible || !current_wait_must_unwind(), woken: matches!(end, Ok(WaitEnd::Woken)) }
    }

    #[cfg(not(test))]
    fn wake(&self) {
        // Each registered contender rechecks: a released reader-writer lock may admit
        // several readers. The wake enters the scheduler, so a release must
        // not run under a lock the scheduler path takes (PROCESS_MANAGER).
        self.queue.notify_all();
    }

    /// The caller, by the name that `wake_thread` takes.
    fn caller() -> u64 {
        #[cfg(not(test))]
        {
            crate::task::scheduler::current_thread_id().unwrap_or(0)
        }
        #[cfg(test)]
        {
            0
        }
    }

    /// Wake the contender `tid`, if it is in the queue.
    fn wake_thread(&self, tid: u64) {
        #[cfg(not(test))]
        self.queue.notify_thread(tid);
        #[cfg(test)]
        {
            let _ = tid;
            self.wake();
        }
    }

    /// Wake the oldest contender. False when none is in the queue.
    #[cfg(not(test))]
    fn wake_one(&self) -> bool {
        self.queue.notify_one() != 0
    }

    #[cfg(test)]
    fn wake_one(&self) -> bool {
        self.host.direct_wakes.fetch_add(1, Ordering::SeqCst);
        let sleep = self.host.sleep.lock().unwrap();
        self.host.wake.notify_one();
        *sleep != 0
    }

    #[cfg(test)]
    fn park(&self, free: impl Fn() -> bool, _interruptible: bool) -> Parked {
        self.waiters.fetch_add(1, Ordering::SeqCst);
        self.host.parks.fetch_add(1, Ordering::SeqCst);
        let mut sleep = self.host.sleep.lock().unwrap();
        let woken = !free();
        if host_park::installed() {
            while !free() {
                // The other thread's turn may release this lock and wake
                // its contenders, which takes `sleep`.
                drop(sleep);
                host_park::run();
                sleep = self.host.sleep.lock().unwrap();
            }
        } else if woken {
            // One wake ends it, as in the kernel, and there is no deadline: a
            // release that wakes nobody hangs the test.
            *sleep += 1;
            sleep = self.host.wake.wait(sleep).unwrap();
            *sleep -= 1;
        }
        drop(sleep);
        self.waiters.fetch_sub(1, Ordering::SeqCst);
        Parked { go_on: true, woken }
    }

    #[cfg(test)]
    fn wake(&self) {
        self.host.direct_wakes.fetch_add(1, Ordering::SeqCst);
        let _sleep = self.host.sleep.lock().unwrap();
        self.host.wake.notify_all();
    }
}

/// Host checks: a simulator that runs its threads in turns (tools/breenfs-sim)
/// parks a contender by giving the other thread its turn instead of
/// sleeping on the condition variable.
#[cfg(test)]
pub mod host_park {
    use core::sync::atomic::{AtomicUsize, Ordering};
    static HOOK: AtomicUsize = AtomicUsize::new(0);
    pub fn set(hook: Option<fn()>) {
        HOOK.store(hook.map_or(0, |hook| hook as usize), Ordering::Release);
    }
    pub(super) fn installed() -> bool {
        HOOK.load(Ordering::Acquire) != 0
    }
    pub(super) fn run() {
        let hook = HOOK.load(Ordering::Acquire);
        if hook != 0 {
            // SAFETY: `set` stored this value from a `fn()`.
            let hook: fn() = unsafe { core::mem::transmute::<usize, fn()>(hook) };
            hook();
        }
    }
}

#[cfg(test)]
struct HostPark {
    parks: core::sync::atomic::AtomicU64,
    /// Wakes made from the release itself; in the kernel these enter the
    /// scheduler.
    direct_wakes: core::sync::atomic::AtomicU64,
    /// Wakes routed through the deferred path (`release_deferred`).
    deferred_wakes: core::sync::atomic::AtomicU64,
    /// How many sleep.
    sleep: std::sync::Mutex<u32>,
    wake: std::sync::Condvar,
}

#[cfg(test)]
impl HostPark {
    const fn new() -> Self {
        Self {
            parks: core::sync::atomic::AtomicU64::new(0),
            direct_wakes: core::sync::atomic::AtomicU64::new(0),
            deferred_wakes: core::sync::atomic::AtomicU64::new(0),
            sleep: std::sync::Mutex::new(0),
            wake: std::sync::Condvar::new(),
        }
    }
}

/// Whether the caller must unwind for a kill before it tries again.
fn must_unwind() -> bool {
    #[cfg(not(test))]
    {
        crate::task::thread::current_wait_must_unwind()
    }
    #[cfg(test)]
    {
        false
    }
}

#[track_caller]
fn require_blocking_context(class: &Class) {
    let site = Location::caller();
    #[cfg(not(test))]
    let hardirq = super::sleep_in_hardirq(class, site);
    #[cfg(test)]
    let hardirq = HOST_HARDIRQ.with(|check| check.get().is_some_and(|check| check(class, site)));
    assert!(!hardirq, "blocking sleep lock acquisition in hard IRQ");
}

#[cfg(test)]
type HostHardIrqCheck = fn(&Class, &'static Location<'static>) -> bool;

#[cfg(test)]
std::thread_local! {
    static HOST_HARDIRQ: core::cell::Cell<Option<HostHardIrqCheck>> = const { core::cell::Cell::new(None) };
}

#[cfg(test)]
pub fn set_host_hardirq_check(check: HostHardIrqCheck) {
    HOST_HARDIRQ.with(|slot| slot.set(Some(check)));
}

/// The validator's view of a sleeping acquisition and release (testing
/// kernels only; `sync::note_*`).
#[track_caller]
fn note_acquired(class: &Class) {
    #[cfg(not(test))]
    super::note_sleep_acquired(class, core::panic::Location::caller());
    #[cfg(test)]
    let _ = class;
}

fn note_released(class: &Class) {
    #[cfg(not(test))]
    super::note_sleep_released(class);
    #[cfg(test)]
    let _ = class;
}

// ----------------------------------------------------------------- SleepLock

/// A mutual-exclusion lock whose contenders sleep.
pub struct SleepLock<T> {
    held: AtomicBool,
    parker: Parker,
    /// The contenders that wait in `given` after another took the lock that a
    /// release woke them for, and how many they are.
    line: LineLock,
    passed_over: AtomicU32,
    given: Parker,
    class: Class,
    value: UnsafeCell<T>,
}

// The exclusion hands out one guard at a time.
unsafe impl<T: Send> Send for SleepLock<T> {}
unsafe impl<T: Send> Sync for SleepLock<T> {}

impl<T> SleepLock<T> {
    #[track_caller]
    pub const fn new(value: T) -> Self {
        Self {
            held: AtomicBool::new(false),
            parker: Parker::new(),
            line: LineLock::new(Line::new()),
            passed_over: AtomicU32::new(0),
            given: Parker::new(),
            class: Class::here(),
            value: UnsafeCell::new(value),
        }
    }

    #[track_caller]
    pub fn lock(&self) -> SleepGuard<'_, T> {
        require_blocking_context(&self.class);
        loop {
            if self.take() || self.parker.look(|| !self.is_locked() && self.take()) {
                return self.taken();
            }
            let parked = self.parker.park_for_turn(|| !self.held.load(Ordering::SeqCst), false);
            if parked.woken && (self.take() || self.wait_to_be_given(false)) {
                return self.taken();
            }
        }
    }

    /// As [`lock`](Self::lock), but gives up when a kill must unwind the
    /// caller. Use it before taking on work that must reacquire this lock to
    /// finish.
    #[track_caller]
    pub fn lock_interruptible(&self) -> Result<SleepGuard<'_, T>, Interrupted> {
        require_blocking_context(&self.class);
        loop {
            if must_unwind() {
                break;
            }
            if self.take() || self.parker.look(|| !self.is_locked() && self.take()) {
                return Ok(self.taken());
            }
            let parked = self.parker.park_for_turn(|| !self.held.load(Ordering::SeqCst), true);
            if !parked.go_on {
                break;
            }
            if parked.woken && (self.take() || self.wait_to_be_given(true)) {
                return Ok(self.taken());
            }
        }
        // A wake may have been for this one: hand it on.
        if self.take() {
            self.release();
        }
        Err(Interrupted)
    }

    #[track_caller]
    pub fn try_lock(&self) -> Option<SleepGuard<'_, T>> {
        if self.take() { Some(self.taken()) } else { None }
    }

    /// The wait of a contender that a release woke, and that found the lock
    /// taken again. From here on a release gives the lock to the oldest that waits
    /// here, by name, and `held` stays set, so no other can take it in between.
    /// False when an interruptible acquisition must unwind for a kill.
    ///
    /// The release that is under way may not have seen this contender. It then
    /// frees the lock, looks here again, and wakes one (`release`).
    fn wait_to_be_given(&self, interruptible: bool) -> bool {
        let place = core::pin::pin!(Place::new(Parker::caller()));
        self.line().join(place.as_ref());
        self.passed_over.fetch_add(1, Ordering::SeqCst);
        let leave = || {
            let waited = self.line().leave(&place);
            if waited {
                self.passed_over.fetch_sub(1, Ordering::SeqCst);
            }
            waited
        };
        let mine = || !place.waits() || !self.is_locked() && self.take() && leave();
        let ready = || !place.waits() || !self.held.load(Ordering::SeqCst);
        loop {
            if mine() || self.given.look(mine) {
                return true;
            }
            if !self.given.park(ready, interruptible).go_on {
                // The lock may be given to this one by now: it hands it on.
                if !leave() {
                    self.release();
                }
                return false;
            }
        }
    }

    fn line(&self) -> impl DerefMut<Target = Line<u64>> + '_ {
        let line = self.line.lock();
        #[cfg(test)]
        let line = line.unwrap();
        line
    }

    /// Give the lock, which stays held, to the oldest that a release woke in
    /// vain. False when there is none.
    fn give(&self) -> bool {
        if self.passed_over.load(Ordering::SeqCst) == 0 {
            return false;
        }
        let Some(tid) = self.line().serve() else { return false };
        self.passed_over.fetch_sub(1, Ordering::SeqCst);
        self.given.wake_thread(tid);
        true
    }

    fn take(&self) -> bool {
        self.held.compare_exchange(false, true, Ordering::SeqCst, Ordering::Relaxed).is_ok()
    }

    /// The guard of an exclusion that `take` gave.
    #[track_caller]
    fn taken(&self) -> SleepGuard<'_, T> {
        note_acquired(&self.class);
        SleepGuard { lock: self, not_send: PhantomData }
    }

    pub fn is_locked(&self) -> bool {
        self.held.load(Ordering::Relaxed)
    }

    pub fn get_mut(&mut self) -> &mut T {
        self.value.get_mut()
    }

    pub fn class(&self) -> &Class {
        &self.class
    }

    /// Host checks: contended acquisitions that parked.
    #[cfg(test)]
    pub fn parks(&self) -> u64 {
        self.parker.host.parks.load(Ordering::SeqCst) + self.given.host.parks.load(Ordering::SeqCst)
    }

    /// Host checks: contenders that sleep now.
    #[cfg(test)]
    pub fn asleep(&self) -> u32 {
        *self.parker.host.sleep.lock().unwrap() + *self.given.host.sleep.lock().unwrap()
    }

    // Release first, then wake: the wake runs with this lock free.
    fn release(&self) {
        if self.give() {
            return;
        }
        self.held.store(false, Ordering::SeqCst);
        if self.passed_over.load(Ordering::SeqCst) != 0 {
            self.given.released_to_one();
        } else {
            self.parker.hand_on();
        }
    }
}

/// Exclusive access, released by the thread that acquired the lock.
#[must_use]
pub struct SleepGuard<'a, T> {
    lock: &'a SleepLock<T>,
    not_send: NotSend,
}

// SAFETY: sharing the guard only exposes &T; the acquiring thread still drops it.
unsafe impl<T: Sync> Sync for SleepGuard<'_, T> {}

impl<T> Deref for SleepGuard<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        // SAFETY: a live guard is the only holder of the exclusion.
        unsafe { &*self.lock.value.get() }
    }
}

impl<T> DerefMut for SleepGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: a live guard is the only holder of the exclusion.
        unsafe { &mut *self.lock.value.get() }
    }
}

impl<T> Drop for SleepGuard<'_, T> {
    fn drop(&mut self) {
        note_released(&self.lock.class);
        self.lock.release();
    }
}

// ------------------------------------------------------------------ Progress

/// How a wait for a [`Progress`] sequence to move ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProgressEnd {
    /// The sequence had moved when the wait registered: it did not sleep.
    Advanced,
    /// Woken after it slept; the caller looks again.
    Woken,
    /// A kill ended the wait.
    Killed,
    /// A signal or a stop ended a wait that those end (`wait_past_unless_signaled`).
    /// What the system call fails with.
    Interrupted(i32),
    /// No memory for the wait's queue entry; it did not publish.
    NoMemory,
    /// The context may not park (a receipt is written); it did not publish.
    NotSleepable,
}

/// A progress sequence a sleeper waits on (E2.9, docs/plans/e2-sleepable-contexts.md
/// §5.2, "Owned wait target"): a counter that moves each time the object it
/// names changes in a way a waiter should look at again, and the queue its
/// waiters park on. A waiter reads the sequence while it still holds what
/// told it to wait, drops that, then parks until the sequence differs from
/// what it read; the queue checks that atomically with publishing the wait,
/// so a change in between ends the wait at once (`Advanced`).
///
/// The advance's store-then-load and the waiter's announce-then-check are
/// the store-buffering shape, as for a sleeping lock's release (§3.4).
pub struct Progress {
    seq: core::sync::atomic::AtomicU64,
    parker: Parker,
}

impl AsRef<Progress> for Progress {
    fn as_ref(&self) -> &Progress {
        self
    }
}

impl Progress {
    pub const fn new() -> Self {
        Self { seq: core::sync::atomic::AtomicU64::new(0), parker: Parker::new() }
    }

    /// The current sequence number.
    pub fn seq(&self) -> u64 {
        self.seq.load(Ordering::SeqCst)
    }

    /// While `look` says to wait, what to give `wait_past`. The number is read first, so
    /// all that the look reads is as new as it, and a change after the look ends the
    /// wait at once. What was read before this call says nothing here.
    pub fn while_seen(&self, look: impl FnOnce() -> bool) -> Option<u64> {
        let seen = self.seq();
        look().then_some(seen)
    }

    /// Sleep while `look` says to wait (`wait_moved`).
    #[track_caller]
    pub fn wait_while(&self, mut look: impl FnMut() -> bool) {
        while let Some(seen) = self.while_seen(&mut look) {
            self.wait_moved(seen);
        }
    }

    /// The object changed: move the sequence, then wake announced waiters.
    pub fn advance(&self) {
        self.seq.fetch_add(1, Ordering::SeqCst);
        self.parker.released();
    }

    /// `advance` from under a lock the scheduler path takes (PROCESS_MANAGER):
    /// the waiters are woken through the lock-free wake inbox.
    pub fn advance_deferred(&self) {
        self.seq.fetch_add(1, Ordering::SeqCst);
        self.parker.released_deferred();
    }

    /// Make room for `waiters` waits at once, which then need no memory to wait
    /// with.
    #[cfg(not(test))]
    pub fn try_reserve(&self, waiters: usize) -> bool {
        self.parker.queue.try_reserve_waiters(waiters)
    }

    /// Park until the sequence differs from `seen`. Killable, with no
    /// deadline: the object's next change wakes it.
    #[cfg(not(test))]
    #[track_caller]
    pub fn wait_past(&self, seen: u64) -> ProgressEnd {
        self.wait(seen, None, crate::task::park::WaitMode::Killable)
    }

    /// `wait_past`, or until monotonic time `until`, which ends it as `Woken`.
    #[cfg(not(test))]
    #[track_caller]
    pub fn wait_past_by(&self, seen: u64, until: u64) -> ProgressEnd {
        self.wait(seen, Some(until), crate::task::park::WaitMode::Killable)
    }

    /// `wait_past_by` for a system call, which a signal or a stop ends as it does
    /// any other wait of one.
    #[cfg(not(test))]
    #[track_caller]
    pub fn wait_past_unless_signaled(&self, seen: u64, until: u64) -> ProgressEnd {
        self.wait(seen, Some(until), crate::task::park::WaitMode::Interruptible)
    }

    #[cfg(not(test))]
    #[track_caller]
    fn wait(&self, seen: u64, until: Option<u64>, mode: crate::task::park::WaitMode) -> ProgressEnd {
        use crate::task::park::{self, WaitEnd};
        park::announce(&self.parker.waiters);
        let end = park::wait(&self.parker.queue, || self.seq() != seen, until, mode);
        park::withdraw(&self.parker.waiters);
        match end {
            Err(_) => ProgressEnd::NotSleepable,
            Ok(WaitEnd::Condition) => ProgressEnd::Advanced,
            Ok(WaitEnd::Killed) => ProgressEnd::Killed,
            Ok(WaitEnd::NoMemory) => ProgressEnd::NoMemory,
            Ok(WaitEnd::Interrupted(error)) => ProgressEnd::Interrupted(error),
            // It ends otherwise by a wake or at its deadline.
            Ok(WaitEnd::Woken | WaitEnd::Timeout) => ProgressEnd::Woken,
        }
    }

    /// Park until the sequence differs from `seen`, through a kill and a
    /// refused queue entry: for a caller that cannot leave before the change,
    /// such as one that lent its memory to the thread that makes it.
    #[cfg(not(test))]
    #[track_caller]
    pub fn wait_moved(&self, seen: u64) {
        use crate::task::park::{self, WaitEnd, WaitMode};
        // The caller cannot leave, so a pending kill must not keep it awake.
        let _custody = crate::task::thread::KillCustody::try_enter();
        while self.seq() == seen {
            park::announce(&self.parker.waiters);
            let end = park::wait(&self.parker.queue, || self.seq() != seen, None, WaitMode::Uninterruptible);
            park::withdraw(&self.parker.waiters);
            match end {
                // A context that may not park: the receipt is written; spin.
                Err(_) => core::hint::spin_loop(),
                Ok(WaitEnd::Killed | WaitEnd::NoMemory) => park::retry_pause(),
                Ok(_) => {}
            }
        }
    }

    #[cfg(test)]
    pub fn wait_moved(&self, seen: u64) {
        while self.wait_past(seen) != ProgressEnd::Advanced {}
    }

    /// Host builds: park on the condition variable until the sequence moves.
    #[cfg(test)]
    pub fn wait_past(&self, seen: u64) -> ProgressEnd {
        if self.seq() != seen {
            return ProgressEnd::Advanced;
        }
        self.parker.park(|| self.seq() != seen, false);
        ProgressEnd::Woken
    }

    /// Host checks: waits that parked.
    #[cfg(test)]
    pub fn parks(&self) -> u64 {
        self.parker.host.parks.load(Ordering::SeqCst)
    }
}

impl Default for Progress {
    fn default() -> Self {
        Self::new()
    }
}

// --------------------------------------------------------------- SleepRwLock

/// The writer bit of [`SleepRwLock`]'s state; the low bits count readers.
const WRITER: u32 = 1 << 31;

/// A reader-writer lock whose contenders sleep. A waiting writer holds off
/// new readers, so readers cannot starve it; a reader therefore must not
/// take the same lock for reading again while it holds it. The one
/// exception is `try_read_ahead_of_waiters`, for a reader that cannot yield
/// to the waiting writer.
pub struct SleepRwLock<T> {
    state: AtomicU32,
    writers_waiting: AtomicU32,
    parker: Parker,
    class: Class,
    value: UnsafeCell<T>,
}

unsafe impl<T: Send> Send for SleepRwLock<T> {}
unsafe impl<T: Send + Sync> Sync for SleepRwLock<T> {}

impl<T> SleepRwLock<T> {
    #[track_caller]
    pub fn new(value: T) -> Self {
        Self {
            state: AtomicU32::new(0),
            writers_waiting: AtomicU32::new(0),
            parker: Parker::new(),
            class: Class::here(),
            value: UnsafeCell::new(value),
        }
    }

    fn read_free(&self) -> bool {
        self.state.load(Ordering::SeqCst) & WRITER == 0 && self.writers_waiting.load(Ordering::SeqCst) == 0
    }

    fn write_free(&self) -> bool {
        self.state.load(Ordering::SeqCst) == 0
    }

    #[track_caller]
    pub fn try_read(&self) -> Option<SleepReadGuard<'_, T>> {
        self.try_read_admitting(false)
    }

    /// Shared access unless a writer holds the lock now, admitted ahead of
    /// writers that are only waiting. For a reader that polls where it cannot
    /// yield its CPU (a kernel-mode page fault with preemption held): a
    /// waiting writer is parked and may be queued on that CPU, where it
    /// cannot run while the reader polls, while a holding writer runs until
    /// it releases.
    #[track_caller]
    pub fn try_read_ahead_of_waiters(&self) -> Option<SleepReadGuard<'_, T>> {
        self.try_read_admitting(true)
    }

    #[track_caller]
    fn try_read_admitting(&self, ahead_of_waiters: bool) -> Option<SleepReadGuard<'_, T>> {
        let mut state = self.state.load(Ordering::SeqCst);
        loop {
            let held_off = !ahead_of_waiters && self.writers_waiting.load(Ordering::SeqCst) != 0;
            if state & WRITER != 0 || held_off || state + 1 == WRITER {
                return None;
            }
            match self.state.compare_exchange_weak(state, state + 1, Ordering::SeqCst, Ordering::Relaxed) {
                Ok(_) => break,
                Err(now) => state = now,
            }
        }
        note_acquired(&self.class);
        Some(SleepReadGuard { lock: self, not_send: PhantomData })
    }

    #[track_caller]
    pub fn try_write(&self) -> Option<SleepWriteGuard<'_, T>> {
        self.state.compare_exchange(0, WRITER, Ordering::SeqCst, Ordering::Relaxed).ok()?;
        note_acquired(&self.class);
        Some(SleepWriteGuard { lock: self, not_send: PhantomData })
    }

    #[track_caller]
    pub fn read(&self) -> SleepReadGuard<'_, T> {
        require_blocking_context(&self.class);
        loop {
            if let Some(guard) = self.try_read() {
                return guard;
            }
            self.parker.park(|| self.read_free(), false);
        }
    }

    #[track_caller]
    pub fn write(&self) -> SleepWriteGuard<'_, T> {
        require_blocking_context(&self.class);
        if let Some(guard) = self.try_write() {
            return guard;
        }
        self.writers_waiting.fetch_add(1, Ordering::SeqCst);
        let guard = loop {
            if let Some(guard) = self.try_write() {
                break guard;
            }
            self.parker.park(|| self.write_free(), false);
        };
        // Readers held off by this writer recheck once it holds the lock;
        // they find it taken and wait again for its release.
        self.writers_waiting.fetch_sub(1, Ordering::SeqCst);
        guard
    }

    pub fn get_mut(&mut self) -> &mut T {
        self.value.get_mut()
    }

    pub fn class(&self) -> &Class {
        &self.class
    }

    /// Host checks: contended acquisitions that parked.
    #[cfg(test)]
    pub fn parks(&self) -> u64 {
        self.parker.host.parks.load(Ordering::SeqCst)
    }

    /// Host checks: releases that woke contenders directly.
    #[cfg(test)]
    pub fn direct_wakes(&self) -> u64 {
        self.parker.host.direct_wakes.load(Ordering::SeqCst)
    }

    /// Host checks: releases that woke contenders through the deferred path.
    #[cfg(test)]
    pub fn deferred_wakes(&self) -> u64 {
        self.parker.host.deferred_wakes.load(Ordering::SeqCst)
    }
}

/// Shared access, released by the thread that acquired the lock.
#[must_use]
pub struct SleepReadGuard<'a, T> {
    lock: &'a SleepRwLock<T>,
    not_send: NotSend,
}

// SAFETY: sharing the guard only exposes &T; the acquiring thread still drops it.
unsafe impl<T: Sync> Sync for SleepReadGuard<'_, T> {}

impl<T> Deref for SleepReadGuard<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        // SAFETY: readers share the value; no writer holds the lock.
        unsafe { &*self.lock.value.get() }
    }
}

impl<T> Drop for SleepReadGuard<'_, T> {
    fn drop(&mut self) {
        note_released(&self.lock.class);
        self.lock.state.fetch_sub(1, Ordering::SeqCst);
        self.lock.parker.released();
    }
}

/// Exclusive access, released by the thread that acquired the lock.
#[must_use]
pub struct SleepWriteGuard<'a, T> {
    lock: &'a SleepRwLock<T>,
    not_send: NotSend,
}

// SAFETY: sharing the guard only exposes &T; the acquiring thread still drops it.
unsafe impl<T: Sync> Sync for SleepWriteGuard<'_, T> {}

impl<T> Deref for SleepWriteGuard<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        // SAFETY: the writer is the only holder.
        unsafe { &*self.lock.value.get() }
    }
}

impl<T> DerefMut for SleepWriteGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: the writer is the only holder.
        unsafe { &mut *self.lock.value.get() }
    }
}

impl<T> SleepWriteGuard<'_, T> {
    /// Release from under a lock the scheduler path takes (PROCESS_MANAGER):
    /// the contenders are woken through the lock-free wake inbox.
    pub fn release_deferred(self) {
        let lock = self.lock;
        core::mem::forget(self);
        note_released(&lock.class);
        lock.state.fetch_and(!WRITER, Ordering::SeqCst);
        lock.parker.released_deferred();
    }
}

impl<T> Drop for SleepWriteGuard<'_, T> {
    fn drop(&mut self) {
        note_released(&self.lock.class);
        self.lock.state.fetch_and(!WRITER, Ordering::SeqCst);
        self.lock.parker.released();
    }
}
