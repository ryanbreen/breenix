// Test control op 7 `STALL_EXEC`'s slot (docs/gui/breengel.md section 21):
// one process, armed by its process ID, is held inside its next exec's image
// population (`file_map::ExecImage::populate`) until a kill or a release, and
// the slot reports how the hold ended. Atomics only, with the wait supplied by
// the caller, so the host tests run this file unchanged (`include!`, which is
// why it has no inner doc comment).

use core::sync::atomic::{AtomicU64, Ordering};

/// The states `STATE` reports, `gpu_abi::test_control::stall_exec`'s values.
pub const IDLE: u32 = 0;
pub const ARMED: u32 = 1;
pub const STALLED: u32 = 2;
pub const KILLED: u32 = 3;
pub const RELEASED: u32 = 4;
pub const UNHELD: u32 = 5;

/// The bits of the slot word that hold the state; the process ID is above them.
const STATE_BITS: u32 = 3;
/// The largest process ID the slot holds.
pub const MAX_PID: u64 = u64::MAX >> STATE_BITS;

/// How the caller's wait for a held process ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wait {
    /// The hold was released: `held()` was false when the wait returned.
    Released,
    /// The process was killed while held.
    Killed,
    /// The process could not park here.
    Unheld,
}

/// The held process was killed: its exec ends with EINTR.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Killed;

/// The slot was not armed: a process is held, so it cannot be re-armed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Busy;

/// The process ID the slot names and its state, in one word so that every
/// change is a single compare-and-swap.
pub struct ExecStall(AtomicU64);

const fn word(pid: u64, state: u32) -> u64 {
    pid << STATE_BITS | state as u64
}

const fn parts(word: u64) -> (u64, u32) {
    (word >> STATE_BITS, (word & ((1 << STATE_BITS) - 1)) as u32)
}

impl ExecStall {
    pub const fn new() -> Self {
        Self(AtomicU64::new(word(0, IDLE)))
    }

    /// Arm for `pid` (1 to `MAX_PID`, checked by the caller): its next exec
    /// population stalls. It replaces an armed process that has not stalled
    /// and the report of a hold that ended; a held process is `Busy`.
    pub fn arm(&self, pid: u64) -> Result<(), Busy> {
        let mut current = self.0.load(Ordering::Acquire);
        loop {
            if parts(current).1 == STALLED {
                return Err(Busy);
            }
            match self.0.compare_exchange(current, word(pid, ARMED), Ordering::AcqRel, Ordering::Acquire) {
                Ok(_) => return Ok(()),
                Err(now) => current = now,
            }
        }
    }

    /// `pid`'s state: `IDLE` unless the slot names it.
    pub fn state(&self, pid: u64) -> u32 {
        let (named, state) = parts(self.0.load(Ordering::Acquire));
        if named == pid && pid != 0 { state } else { IDLE }
    }

    /// Release a held process, or disarm an armed one. True when a process
    /// was held, which the caller then wakes.
    pub fn release(&self) -> bool {
        let mut current = self.0.load(Ordering::Acquire);
        loop {
            let (pid, state) = parts(current);
            let next = match state {
                STALLED => word(pid, RELEASED),
                ARMED => word(0, IDLE),
                _ => return false,
            };
            match self.0.compare_exchange(current, next, Ordering::AcqRel, Ordering::Acquire) {
                Ok(_) => return state == STALLED,
                Err(now) => current = now,
            }
        }
    }

    /// The point, in the exec of process `pid`. Armed for `pid`, it marks the
    /// process held and calls `wait`, which parks until `held()` is false or
    /// a kill arrives. Any other process passes at once.
    pub fn hold(&self, pid: u64, wait: impl FnOnce(&dyn Fn() -> bool) -> Wait) -> Result<(), Killed> {
        let stalled = word(pid, STALLED);
        if pid == 0
            || self
                .0
                .compare_exchange(word(pid, ARMED), stalled, Ordering::AcqRel, Ordering::Acquire)
                .is_err()
        {
            return Ok(());
        }
        let end = wait(&|| self.0.load(Ordering::Acquire) == stalled);
        let (outcome, state) = match end {
            Wait::Released => return Ok(()),
            Wait::Killed => (Err(Killed), KILLED),
            Wait::Unheld => (Ok(()), UNHELD),
        };
        // A release that came first keeps its report: then the hold did not
        // end by this kill.
        let _ = self.0.compare_exchange(stalled, word(pid, state), Ordering::AcqRel, Ordering::Acquire);
        outcome
    }
}
