//! ioprio_set(2) and ioprio_get(2). Each process-table row owns one
//! thread's value. The block layer does not weight requests yet.
use super::errno::{EINVAL, EPERM, ESRCH};
use super::SyscallResult;
use crate::fs::attrs::Kuid;
use crate::process::pid_ns::PidNs;
use crate::process::user_ns::Over;
use crate::process::{Process, ProcessId};

const IOPRIO_WHO_PROCESS: u32 = 1; // tools/bcapture/ioprio.txt, -p child
const IOPRIO_WHO_PGRP: u32 = 2; // tools/bcapture/ioprio.txt, -P group
const IOPRIO_WHO_USER: u32 = 3; // tools/bcapture/ioprio.txt, -u uid
const IOPRIO_CLASS_SHIFT: u32 = 13; // tools/bcapture/ioprio.txt, -c 2 -n 1 gives 16385

// ioprio_set(2), NOTES: reset, scheduling classes and permitted data.
const NONE: u16 = 0;
const RT: u16 = 1;
const BE: u16 = 2;
const IDLE: u16 = 3;

/// A value has 16 bits: Linux 6.12 looks at no others.
fn validate(raw: u32) -> Result<u16, u64> {
    let value = raw as u16;
    match (value >> IOPRIO_CLASS_SHIFT, value & 7) {
        // tools/bcapture/ioprio.txt: levels 0..7 describe scheduling,
        // while get preserves the raw class data (including BE+8 and BE+16).
        // No class has no level, and Linux 6.12 takes its other data too.
        (NONE, 0) | (RT | BE | IDLE, _) => Ok(value),
        _ => Err(EINVAL as u64),
    }
}

enum Target {
    Thread(ProcessId),
    /// Its members outside the caller's PID namespace too, as on Linux
    /// (`userspace/programs/src/pid_ns_cases.rs`, `pid-reach`).
    Group(ProcessId),
    /// Those of a user that the caller's PID namespace shows. None for a number that is
    /// no user in the caller's user namespace.
    User(Option<Kuid>, PidNs),
}

impl Target {
    fn matches(&self, id: ProcessId, row: &Process) -> bool {
        if row.is_unpublished() {
            return false;
        }
        match self {
            Self::Thread(pid) => *pid == id,
            Self::Group(group) => *group == row.pgid,
            Self::User(uid, pids) => *uid == Some(row.cred.uid) && row.pid_ns.is_within(pids),
        }
    }

    fn priority(&self, row: &Process) -> u16 {
        // A single-thread query reports the raw value, also without a class. Group and user
        // queries compare effective priorities (tools/bcapture/ioprio.txt).
        // A zombie has released its I/O context (tools/bcapture/ioprio.txt).
        let raw = if row.is_terminated() {
            NONE
        } else {
            row.ioprio
        };
        if raw >> IOPRIO_CLASS_SHIFT == NONE && !matches!(self, Self::Thread(_)) {
            (BE << IOPRIO_CLASS_SHIFT) | ((row.nice + 20) as u16 / 5)
        } else {
            raw
        }
    }
}

fn apply(which: u32, who: u32, set: Option<u16>) -> Result<u64, u64> {
    let tid = crate::task::scheduler::current_thread_id().ok_or(ESRCH as u64)?;
    let mut guard = crate::process::manager();
    let manager = guard.as_mut().ok_or(ESRCH as u64)?;
    let (me, caller) = manager.find_process_by_thread(tid).ok_or(ESRCH as u64)?;
    // The RT privilege check precedes target lookup, even for a missing
    // PID (tools/bcapture/ioprio.txt). Ownership still applies per row.
    // Linux 6.12 takes either of the two capabilities.
    use crate::process::capability::{SYS_ADMIN, SYS_NICE};
    let cred = &caller.cred;
    if set.is_some_and(|value| value >> IOPRIO_CLASS_SHIFT == RT)
        && !cred.has(SYS_ADMIN, Over::First) && !cred.has(SYS_NICE, Over::First)
    {
        return Err(EPERM as u64);
    }
    let target = match which {
        IOPRIO_WHO_PROCESS => Target::Thread(if who == 0 { me } else { caller.pid_ns.process(who.into()) }),
        IOPRIO_WHO_PGRP => Target::Group(if who == 0 {
            caller.pgid
        } else {
            caller.pid_ns.process(who.into())
        }),
        IOPRIO_WHO_USER => {
            // 0 is the caller's own user. A change by 0 also needs a user 0 in the
            // caller's namespace on Linux, and a question does not (`pid-reach`).
            let named = cred.user_ns.user(who);
            let user = if who == 0 && (set.is_none() || named.is_some()) { Some(cred.uid) } else { named };
            Target::User(user, caller.pid_ns.clone())
        }
        _ => return Err(EINVAL as u64),
    };

    // ioprio_set(2) restricts changes only: another user's process takes
    // CAP_SYS_NICE.
    let mut best = None;
    for (id, row) in manager.iter_processes() {
        if !target.matches(id, row) {
            continue;
        }
        if set.is_some()
            && !cred.has(SYS_NICE, Over::Owner(&row.cred.user_ns))
            && row.cred.uid != cred.uid
            && row.cred.uid != cred.euid
        {
            return Err(EPERM as u64);
        }
        let priority = target.priority(row);
        best = Some(best.map_or(priority, |old: u16| old.min(priority)));
    }
    let best = best.ok_or(ESRCH as u64)?;
    let Some(value) = set else {
        return Ok(best.into());
    };
    // Check the entire selection before mutating any member. Holding the
    // manager across both passes pins membership and credentials.
    for (id, row) in manager.iter_processes_mut() {
        if target.matches(id, row) && !row.is_terminated() {
            row.ioprio = value;
        }
    }
    Ok(0)
}

pub fn sys_ioprio_set(which: u64, who: u64, raw: u64) -> SyscallResult {
    match validate(raw as u32).and_then(|value| apply(which as u32, who as u32, Some(value))) {
        Ok(n) => SyscallResult::Ok(n),
        Err(e) => SyscallResult::Err(e),
    }
}

pub fn sys_ioprio_get(which: u64, who: u64) -> SyscallResult {
    match apply(which as u32, who as u32, None) {
        Ok(n) => SyscallResult::Ok(n),
        Err(e) => SyscallResult::Err(e),
    }
}
