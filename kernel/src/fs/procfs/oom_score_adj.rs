//! /proc/PID/oom_score_adj (proc_pid_oom_score_adj(5)): a value from -1000
//! to 1000 that the out-of-memory killer adds to a process's badness.
//! Breenix has no out-of-memory killer, so the value is stored and
//! reported. These are its parsing and permission rules, apart from kernel
//! state so host tests can check them.
//!
//! As observed on Linux: a privileged write sets the value and also the
//! lowest value an unprivileged write may set afterwards, and fork(2)
//! copies both. The floor starts at 0, the starting value.
use crate::syscall::errno::{EACCES, EINVAL};

/// The range proc_pid_oom_score_adj(5) gives.
pub const OOM_SCORE_ADJ_MIN: i16 = -1000;
pub const OOM_SCORE_ADJ_MAX: i16 = 1000;

/// A process's value and the lowest value it may set without privilege.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Adj {
    pub value: i16,
    pub floor: i16,
}

/// One decimal integer, optionally signed, with surrounding whitespace; the
/// text ends at the first NUL. EINVAL for anything else or a value outside
/// the range.
pub fn parse(bytes: &[u8]) -> Result<i16, i32> {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    let text = core::str::from_utf8(&bytes[..end]).map_err(|_| EINVAL)?.trim_ascii();
    let value: i32 = text.parse().map_err(|_| EINVAL)?;
    if !(i32::from(OOM_SCORE_ADJ_MIN)..=i32::from(OOM_SCORE_ADJ_MAX)).contains(&value) {
        return Err(EINVAL);
    }
    Ok(value as i16)
}

/// Set `value` on `current`: a privileged writer sets the floor too; any
/// other may not go below it (EACCES).
pub fn apply(current: Adj, value: i16, privileged: bool) -> Result<Adj, i32> {
    if privileged {
        Ok(Adj { value, floor: value })
    } else if value < current.floor {
        Err(EACCES)
    } else {
        Ok(Adj { value, floor: current.floor })
    }
}
