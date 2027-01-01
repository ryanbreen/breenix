//! Whole-file lock policy, independent of the scheduler and fcntl record locks.

use alloc::sync::Weak;
use alloc::vec::Vec;

use crate::syscall::errno::{EAGAIN as EWOULDBLOCK, ENOLCK};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    Shared,
    Exclusive,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Attempt {
    Acquired,
    /// A conversion dropped the old lock. Wake waiters before trying again.
    Released,
    Blocked,
}

pub(crate) struct LockTable<T> {
    holders: Vec<(Weak<T>, Mode, u64)>,
    /// Who sleeps until the lock is free, for proc_locks(5) alone: the thread, its
    /// process, the description, and the lock that it asks for.
    sleepers: Vec<Sleeper<T>>,
}

pub(crate) struct Sleeper<T> {
    pub(crate) tid: u64,
    pub(crate) pid: u64,
    owner: Weak<T>,
    pub(crate) mode: Mode,
}

impl<T> LockTable<T> {
    pub(crate) const fn new() -> Self {
        Self { holders: Vec::new(), sleepers: Vec::new() }
    }

    /// Thread `tid` of `pid` goes to sleep. Without memory it does so unlisted.
    pub(crate) fn sleeps(&mut self, tid: u64, pid: u64, owner: &Weak<T>, mode: Mode) {
        // One that was killed in its sleep did not come back to say so.
        self.sleepers.retain(|one| one.tid != tid && one.owner.strong_count() != 0);
        if self.sleepers.try_reserve(1).is_ok() {
            self.sleepers.push(Sleeper { tid, pid, owner: owner.clone(), mode });
        }
    }

    pub(crate) fn woke(&mut self, tid: u64) {
        self.sleepers.retain(|one| one.tid != tid);
    }

    /// Those that still have something to wait for.
    pub(crate) fn sleepers(&self) -> impl Iterator<Item = &Sleeper<T>> + '_ {
        self.sleepers.iter().filter(|one| self.should_wait(&one.owner, one.mode))
    }

    /// Report the acquiring process, even after dup or fork (proc_locks(5)).
    pub(crate) fn holders(&self) -> impl Iterator<Item = (Mode, u64)> + '_ {
        self.holders.iter().filter(|(owner, _, _)| owner.strong_count() != 0)
            .map(|(_, mode, pid)| (*mode, *pid))
    }

    pub(crate) fn unlock(&mut self, owner: *const T) -> bool {
        let Some(index) = self.holders.iter().position(|(held, _, _)| held.as_ptr() == owner) else {
            return false;
        };
        self.holders.swap_remove(index);
        true
    }

    pub(crate) fn try_lock(
        &mut self,
        owner: &Weak<T>,
        mode: Mode,
        nonblocking: bool,
        pid: u64,
    ) -> Result<Attempt, i32> {
        // A final drop can be on its way to the table. Its lock is no longer live.
        self.holders.retain(|(held, _, _)| held.strong_count() != 0);
        if let Some(index) = self.holders.iter().position(|(held, _, _)| held.ptr_eq(owner)) {
            if self.holders[index].1 == mode {
                return Ok(Attempt::Acquired);
            }
            self.holders.swap_remove(index);
            return Ok(Attempt::Released);
        }
        if self.should_wait(owner, mode) {
            return if nonblocking { Err(EWOULDBLOCK) } else { Ok(Attempt::Blocked) };
        }
        self.holders.try_reserve(1).map_err(|_| ENOLCK)?;
        self.holders.push((owner.clone(), mode, pid));
        Ok(Attempt::Acquired)
    }

    /// Recheck before sleeping. A closed description or one that already holds
    /// a lock can make progress without sleeping (including by converting).
    pub(crate) fn should_wait(&self, owner: &Weak<T>, mode: Mode) -> bool {
        owner.strong_count() != 0
            && !self.holders.iter().any(|(held, _, _)| held.ptr_eq(owner))
            && self.holders.iter().any(|(held, held_mode, _)| {
                held.strong_count() != 0 && (mode == Mode::Exclusive || *held_mode == Mode::Exclusive)
            })
    }
}
