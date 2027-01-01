//! Whole-file lock policy, independent of the scheduler and fcntl record locks.

use alloc::sync::Weak;
use alloc::vec::Vec;

use super::lock_rows::{in_parts, Numbered};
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

/// Both lists are in the order of their numbers, for `listing`.
pub(crate) struct LockTable<T> {
    holders: Vec<Holder<T>>,
    /// Who sleeps until the lock is free, for proc_locks(5) alone.
    sleepers: Vec<Sleeper<T>>,
    /// The number of the next entry of either.
    next: u64,
}

struct Holder<T> {
    number: u64,
    owner: Weak<T>,
    mode: Mode,
    pid: u64,
}

/// A thread, its process, the description, and the lock that it asks for.
struct Sleeper<T> {
    number: u64,
    tid: u64,
    pid: u64,
    owner: Weak<T>,
    mode: Mode,
}

impl<T> Numbered for Holder<T> {
    fn number(&self) -> u64 {
        self.number
    }
}

impl<T> Numbered for Sleeper<T> {
    fn number(&self) -> u64 {
        self.number
    }
}

/// A lock that is held or waited for: its place in the order, the description, the mode,
/// and the process that asked, even after dup or fork (proc_locks(5)).
#[derive(Clone, Copy, Debug)]
pub(crate) struct Listed {
    number: u64,
    owner: usize,
    pub(crate) mode: Mode,
    pub(crate) pid: u64,
}

/// The locks that are held, and those that somebody sleeps for and that still have one
/// of these in their way. `locked` shows the table under its lock, which only copies.
pub(crate) fn listing<T>(
    mut locked: impl FnMut(&mut dyn FnMut(&LockTable<T>)),
) -> Result<(Vec<Listed>, Vec<Listed>), i32> {
    let listed = |number, owner: &Weak<T>, mode, pid| {
        (owner.strong_count() != 0).then(|| Listed { number, owner: owner.as_ptr().addr(), mode, pid })
    };
    let mut asleep = in_parts(
        |part| locked(&mut |table| part(&table.sleepers, table.next)),
        |one: &Sleeper<T>| listed(one.number, &one.owner, one.mode, one.pid),
    )?;
    let mut held = in_parts(
        |part| locked(&mut |table| part(&table.holders, table.next)),
        |one: &Holder<T>| listed(one.number, &one.owner, one.mode, one.pid),
    )?;
    if !asleep.is_empty() {
        // As `should_wait` has it. An exclusive lock is the only one.
        let shared = held.first().is_some_and(|one| one.mode == Mode::Shared);
        held.sort_unstable_by_key(|one| one.owner);
        asleep.retain(|one| {
            !held.is_empty()
                && !(shared && one.mode == Mode::Shared)
                && held.binary_search_by_key(&one.owner, |holder| holder.owner).is_err()
        });
        held.sort_unstable_by_key(|one| one.number);
    }
    Ok((held, asleep))
}

impl<T> LockTable<T> {
    pub(crate) const fn new() -> Self {
        Self { holders: Vec::new(), sleepers: Vec::new(), next: 0 }
    }

    fn number(&mut self) -> u64 {
        self.next += 1;
        self.next - 1
    }

    /// Thread `tid` of `pid` goes to sleep, and says `woke` after it. Without memory it
    /// does so unlisted.
    pub(crate) fn sleeps(&mut self, tid: u64, pid: u64, owner: &Weak<T>, mode: Mode) {
        if self.sleepers.try_reserve(1).is_ok() {
            let number = self.number();
            self.sleepers.push(Sleeper { number, tid, pid, owner: owner.clone(), mode });
        }
    }

    pub(crate) fn woke(&mut self, tid: u64) {
        self.sleepers.retain(|one| one.tid != tid);
    }

    pub(crate) fn unlock(&mut self, owner: *const T) -> bool {
        let Some(index) = self.holders.iter().position(|held| held.owner.as_ptr() == owner) else {
            return false;
        };
        self.holders.remove(index);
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
        self.holders.retain(|held| held.owner.strong_count() != 0);
        if let Some(index) = self.holders.iter().position(|held| held.owner.ptr_eq(owner)) {
            if self.holders[index].mode == mode {
                return Ok(Attempt::Acquired);
            }
            self.holders.remove(index);
            return Ok(Attempt::Released);
        }
        if self.should_wait(owner, mode) {
            return if nonblocking { Err(EWOULDBLOCK) } else { Ok(Attempt::Blocked) };
        }
        self.holders.try_reserve(1).map_err(|_| ENOLCK)?;
        let number = self.number();
        self.holders.push(Holder { number, owner: owner.clone(), mode, pid });
        Ok(Attempt::Acquired)
    }

    /// Recheck before sleeping. A closed description or one that already holds
    /// a lock can make progress without sleeping (including by converting).
    pub(crate) fn should_wait(&self, owner: &Weak<T>, mode: Mode) -> bool {
        owner.strong_count() != 0
            && !self.holders.iter().any(|held| held.owner.ptr_eq(owner))
            && self.holders.iter().any(|held| {
                held.owner.strong_count() != 0 && (mode == Mode::Exclusive || held.mode == Mode::Exclusive)
            })
    }
}
