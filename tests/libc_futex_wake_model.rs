//! Exhaustive interleaving models of two of libc's futex wake protocols:
//! the allocator's central lock (`Guard` in
//! libs/libbreenix-libc/src/stdlib/alloc_cache.rs) and the rwlock release
//! (`pthread_rwlock_unlock` and `rw_take` in libs/libbreenix-libc/src/pthread.rs).
//!
//! Each model enumerates the reachable interleavings of a few threads' steps, with each
//! step one atomic action of the code: a sequentially consistent load, store
//! or read-modify-write, a futex wait's compare-and-enqueue, or a futex wake;
//! for the rwlock, a whole section under its gate. Futex wakes pick any queued
//! thread. A state where no thread can step while one sits in a futex queue is
//! a lost wakeup. The protocol as written must reach no such state, and each planted bug
//! (a plausible miscoding of the same protocol) must be caught.
//! Compile directly with rustc --edition=2021 --test; no kernel or libc build.
use std::collections::HashSet;
use std::fmt::Debug;
use std::hash::Hash;

trait Model {
    type State: Clone + Eq + Hash + Debug;
    fn initial(&self) -> Self::State;
    fn successors(&self, state: &Self::State) -> Vec<Self::State>;
    fn finished(&self, state: &Self::State) -> bool;
    fn invariant(&self, state: &Self::State) -> Result<(), String>;
}

/// Visit each reachable state. Returns how many there were, or the first
/// lost wakeup or invariant failure.
fn explore<M: Model>(model: &M) -> Result<usize, String> {
    let mut seen = HashSet::new();
    let mut stack = vec![model.initial()];
    while let Some(state) = stack.pop() {
        if !seen.insert(state.clone()) {
            continue;
        }
        model.invariant(&state)?;
        let next = model.successors(&state);
        if next.is_empty() && !model.finished(&state) {
            return Err(format!("lost wakeup: no thread can step in {state:?}"));
        }
        stack.extend(next);
    }
    Ok(seen.len())
}

// ---------------------------------------------------------------------------
// The allocator's central lock.

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum OwnerBug {
    None,
    /// The contender unregisters when it sees the lock free, before its
    /// compare-exchange, and loops unregistered if another thread wins.
    UnregisterBeforeCas,
    /// The release reads SLEEPERS before it clears the owner word.
    ReadSleepersBeforeRelease,
    /// A woken contender unregisters at once and loops unregistered.
    UnregisterOnWake,
    /// The release wakes only when more than one contender is registered.
    WakeAboveOne,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum OwnerPc {
    Start,
    Spin,
    Register,
    Load,
    Cas,
    Wait(u32),
    Queued,
    Unregister,
    Critical,
    Release,
    /// ReadSleepersBeforeRelease: the release with its early reading.
    ReleaseAfterRead(bool),
    Wake(bool),
    Done,
}

#[derive(Clone, PartialEq, Eq, Hash, Debug)]
struct OwnerState {
    owner: u32,
    sleepers: u32,
    pc: Vec<OwnerPc>,
    registered: Vec<bool>,
    rounds: Vec<u8>,
}

struct OwnerLock {
    threads: usize,
    rounds: u8,
    bug: OwnerBug,
}

impl OwnerLock {
    fn id(thread: usize) -> u32 {
        thread as u32 + 1
    }

    fn wake_one(&self, state: &OwnerState, next: OwnerState, out: &mut Vec<OwnerState>) {
        let queued: Vec<usize> =
            (0..self.threads).filter(|&t| state.pc[t] == OwnerPc::Queued).collect();
        if queued.is_empty() {
            return out.push(next);
        }
        for t in queued {
            let mut woken = next.clone();
            woken.pc[t] = OwnerPc::Load;
            if self.bug == OwnerBug::UnregisterOnWake && woken.registered[t] {
                woken.registered[t] = false;
                woken.sleepers -= 1;
            }
            out.push(woken);
        }
    }

    fn step(&self, state: &OwnerState, t: usize, out: &mut Vec<OwnerState>) {
        let id = Self::id(t);
        let mut s = state.clone();
        match state.pc[t] {
            OwnerPc::Start | OwnerPc::Spin => {
                if s.owner == 0 {
                    s.owner = id;
                    s.pc[t] = OwnerPc::Critical;
                } else if state.pc[t] == OwnerPc::Start {
                    s.pc[t] = OwnerPc::Spin;
                } else {
                    s.pc[t] = OwnerPc::Register;
                }
            }
            OwnerPc::Register => {
                s.sleepers += 1;
                s.registered[t] = true;
                s.pc[t] = OwnerPc::Load;
            }
            OwnerPc::Load => {
                let observed = s.owner;
                if observed != 0 {
                    s.pc[t] = OwnerPc::Wait(observed);
                } else {
                    if self.bug == OwnerBug::UnregisterBeforeCas && s.registered[t] {
                        s.sleepers -= 1;
                        s.registered[t] = false;
                    }
                    s.pc[t] = OwnerPc::Cas;
                }
            }
            OwnerPc::Cas => {
                if s.owner == 0 {
                    s.owner = id;
                    s.pc[t] = OwnerPc::Unregister;
                } else {
                    s.pc[t] = OwnerPc::Load;
                }
            }
            OwnerPc::Wait(observed) => {
                s.pc[t] = if s.owner == observed { OwnerPc::Queued } else { OwnerPc::Load };
            }
            OwnerPc::Queued | OwnerPc::Done => return,
            OwnerPc::Unregister => {
                if s.registered[t] {
                    s.sleepers -= 1;
                    s.registered[t] = false;
                }
                s.pc[t] = OwnerPc::Critical;
            }
            OwnerPc::Critical => {
                s.pc[t] = OwnerPc::Release;
            }
            OwnerPc::Release => {
                if self.bug == OwnerBug::ReadSleepersBeforeRelease {
                    s.pc[t] = OwnerPc::ReleaseAfterRead(s.sleepers != 0);
                } else {
                    s.owner = 0;
                    s.pc[t] = OwnerPc::Wake(false);
                }
            }
            OwnerPc::ReleaseAfterRead(any) => {
                s.owner = 0;
                s.pc[t] = OwnerPc::Wake(any);
            }
            OwnerPc::Wake(early) => {
                let wake = match self.bug {
                    OwnerBug::ReadSleepersBeforeRelease => early,
                    OwnerBug::WakeAboveOne => s.sleepers > 1,
                    _ => s.sleepers != 0,
                };
                s.rounds[t] += 1;
                s.pc[t] = if s.rounds[t] == self.rounds { OwnerPc::Done } else { OwnerPc::Start };
                if wake {
                    return self.wake_one(state, s, out);
                }
            }
        }
        out.push(s);
    }
}

impl Model for OwnerLock {
    type State = OwnerState;

    fn initial(&self) -> OwnerState {
        OwnerState {
            owner: 0,
            sleepers: 0,
            pc: vec![OwnerPc::Start; self.threads],
            registered: vec![false; self.threads],
            rounds: vec![0; self.threads],
        }
    }

    fn successors(&self, state: &OwnerState) -> Vec<OwnerState> {
        let mut out = Vec::new();
        for t in 0..self.threads {
            self.step(state, t, &mut out);
        }
        out
    }

    fn finished(&self, state: &OwnerState) -> bool {
        state.pc.iter().all(|&pc| pc == OwnerPc::Done)
    }

    fn invariant(&self, state: &OwnerState) -> Result<(), String> {
        let holding = (0..self.threads)
            .filter(|&t| matches!(state.pc[t], OwnerPc::Critical | OwnerPc::Release))
            .collect::<Vec<_>>();
        if holding.len() > 1 || holding.iter().any(|&t| state.owner != Self::id(t)) {
            return Err(format!("mutual exclusion broken in {state:?}"));
        }
        let registered = state.registered.iter().filter(|&&r| r).count() as u32;
        if self.bug == OwnerBug::None && state.sleepers != registered {
            return Err(format!("SLEEPERS {} with {registered} registered in {state:?}", state.sleepers));
        }
        Ok(())
    }
}

fn owner_lock(bug: OwnerBug) -> Result<usize, String> {
    let mut states = 0;
    for (threads, rounds) in [(2, 2), (3, 1), (3, 2)] {
        states += explore(&OwnerLock { threads, rounds, bug })?;
    }
    Ok(states)
}

#[test]
fn allocator_lock_wakes_every_registered_sleeper() {
    let states = owner_lock(OwnerBug::None).unwrap();
    assert!(states > 1000, "{states} states explored");
}

#[test]
fn allocator_lock_model_catches_each_planted_bug() {
    for bug in [
        OwnerBug::UnregisterBeforeCas,
        OwnerBug::ReadSleepersBeforeRelease,
        OwnerBug::UnregisterOnWake,
        OwnerBug::WakeAboveOne,
    ] {
        let error = owner_lock(bug).expect_err(&format!("{bug:?} was not caught"));
        assert!(error.starts_with("lost wakeup"), "{bug:?}: {error}");
    }
}

#[test]
fn an_uncontended_allocator_lock_makes_no_futex_call() {
    // A thread alone does not register, so its release reads SLEEPERS at 0.
    let model = OwnerLock { threads: 1, rounds: 3, bug: OwnerBug::None };
    let mut state = model.initial();
    while !model.finished(&state) {
        assert_eq!(state.sleepers, 0);
        assert!(!matches!(state.pc[0], OwnerPc::Register | OwnerPc::Wait(_) | OwnerPc::Queued));
        let next = model.successors(&state);
        assert_eq!(next.len(), 1);
        state = next.into_iter().next().unwrap();
    }
}

// ---------------------------------------------------------------------------
// The rwlock.

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum RwBug {
    None,
    /// Only writers count themselves in `waiting`.
    ReadersUnregistered,
    /// The unlock reads `waiting` in an earlier gate section than the one
    /// that releases and moves the sequence.
    StaleWaiting,
    /// A writer whose timed wait expires moves the sequence but wakes no one.
    NoWakeOnTimeout,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Role {
    Reader,
    Writer,
    /// A writer using pthread_rwlock_timedwrlock, whose wait may expire.
    TimedWriter,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum RwPc {
    Start,
    Wait(u8),
    Queued,
    Retake,
    TimedOut,
    WakeAll(bool),
    Critical,
    /// StaleWaiting: the unlock with its early reading of `waiting`.
    Unlock(Option<bool>),
    Done,
}

#[derive(Clone, PartialEq, Eq, Hash, Debug)]
struct RwState {
    writer: u8,
    readers: u8,
    writers_waiting: u8,
    waiting: u8,
    sequence: u8,
    pc: Vec<RwPc>,
}

struct Rwlock {
    roles: Vec<Role>,
    bug: RwBug,
}

impl Rwlock {
    fn writes(&self, t: usize) -> bool {
        self.roles[t] != Role::Reader
    }

    fn counts(&self, t: usize) -> bool {
        self.writes(t) || self.bug != RwBug::ReadersUnregistered
    }

    /// The gate section of rw_take after the waiter registration, as one
    /// atomic step: take the lock if it is available, else register and wait.
    fn try_take(&self, s: &mut RwState, t: usize) {
        let available = if self.writes(t) {
            s.writer == 0 && s.readers == 0
        } else {
            s.writer == 0 && s.writers_waiting == 0
        };
        if available {
            if self.writes(t) {
                s.writer = t as u8 + 1;
                s.writers_waiting -= 1;
            } else {
                s.readers += 1;
            }
            s.pc[t] = RwPc::Critical;
        } else {
            if self.counts(t) {
                s.waiting += 1;
            }
            s.pc[t] = RwPc::Wait(s.sequence);
        }
    }

    fn wake_all(&self, mut s: RwState) -> RwState {
        for pc in &mut s.pc {
            if *pc == RwPc::Queued {
                *pc = RwPc::Retake;
            }
        }
        s
    }

    fn step(&self, state: &RwState, t: usize, out: &mut Vec<RwState>) {
        let mut s = state.clone();
        match state.pc[t] {
            RwPc::Start => {
                if self.writes(t) {
                    s.writers_waiting += 1;
                }
                self.try_take(&mut s, t);
            }
            RwPc::Wait(seen) => {
                s.pc[t] = if s.sequence == seen { RwPc::Queued } else { RwPc::Retake };
            }
            RwPc::Queued => return,
            RwPc::Retake => {
                if self.counts(t) {
                    s.waiting -= 1;
                }
                self.try_take(&mut s, t);
            }
            RwPc::TimedOut => {
                s.waiting -= 1;
                let others = s.waiting != 0 && self.bug != RwBug::NoWakeOnTimeout;
                s.writers_waiting -= 1;
                s.sequence = s.sequence.wrapping_add(1);
                s.pc[t] = RwPc::WakeAll(others);
            }
            RwPc::WakeAll(wake) => {
                s.pc[t] = RwPc::Done;
                if wake {
                    s = self.wake_all(s);
                }
            }
            RwPc::Critical => {
                s.pc[t] = if self.bug == RwBug::StaleWaiting {
                    RwPc::Unlock(Some(s.waiting != 0))
                } else {
                    RwPc::Unlock(None)
                };
            }
            RwPc::Unlock(early) => {
                if self.writes(t) {
                    s.writer = 0;
                } else {
                    s.readers -= 1;
                }
                s.sequence = s.sequence.wrapping_add(1);
                s.pc[t] = RwPc::WakeAll(early.unwrap_or(s.waiting != 0));
            }
            RwPc::Done => return,
        }
        out.push(s);
        // A timed wait may expire whether or not the waiter reached the queue.
        if self.roles[t] == Role::TimedWriter && matches!(state.pc[t], RwPc::Wait(_) | RwPc::Queued) {
            let mut expired = state.clone();
            expired.pc[t] = RwPc::TimedOut;
            out.push(expired);
        }
    }
}

impl Model for Rwlock {
    type State = RwState;

    fn initial(&self) -> RwState {
        RwState {
            writer: 0,
            readers: 0,
            writers_waiting: 0,
            waiting: 0,
            sequence: 0,
            pc: vec![RwPc::Start; self.roles.len()],
        }
    }

    fn successors(&self, state: &RwState) -> Vec<RwState> {
        let mut out = Vec::new();
        for t in 0..self.roles.len() {
            if state.pc[t] == RwPc::Queued {
                // Only an expiring timed wait leaves the queue unwoken.
                if self.roles[t] == Role::TimedWriter {
                    let mut expired = state.clone();
                    expired.pc[t] = RwPc::TimedOut;
                    out.push(expired);
                }
                continue;
            }
            self.step(state, t, &mut out);
        }
        out
    }

    fn finished(&self, state: &RwState) -> bool {
        state.pc.iter().all(|&pc| pc == RwPc::Done)
    }

    fn invariant(&self, state: &RwState) -> Result<(), String> {
        let writing = (0..self.roles.len())
            .filter(|&t| self.writes(t) && matches!(state.pc[t], RwPc::Critical | RwPc::Unlock(_)))
            .count();
        let reading = (0..self.roles.len())
            .filter(|&t| !self.writes(t) && matches!(state.pc[t], RwPc::Critical | RwPc::Unlock(_)))
            .count();
        if writing > 1 || (writing == 1 && reading > 0) {
            return Err(format!("exclusion broken in {state:?}"));
        }
        Ok(())
    }
}

fn rwlock(bug: RwBug) -> Result<usize, String> {
    use Role::*;
    let mut states = 0;
    for roles in [
        vec![Writer, Reader],
        vec![Writer, Reader, Reader],
        vec![Reader, Writer, Reader],
        vec![Reader, TimedWriter, Reader],
        vec![Writer, TimedWriter, Reader],
    ] {
        states += explore(&Rwlock { roles, bug })?;
    }
    Ok(states)
}

#[test]
fn rwlock_unlock_wakes_every_registered_waiter() {
    let states = rwlock(RwBug::None).unwrap();
    assert!(states > 100, "{states} states explored");
}

#[test]
fn rwlock_model_catches_each_planted_bug() {
    for bug in [RwBug::ReadersUnregistered, RwBug::StaleWaiting, RwBug::NoWakeOnTimeout] {
        let error = rwlock(bug).expect_err(&format!("{bug:?} was not caught"));
        assert!(error.starts_with("lost wakeup"), "{bug:?}: {error}");
    }
}
