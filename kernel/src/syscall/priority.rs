//! getpriority and setpriority: nice values by process, process group or user.
//!
//! A nice value is stored per process, inherited across fork and kept across
//! exec. It sets the quantum a CPU gives a SCHED_OTHER or SCHED_BATCH thread,
//! and so its share of a processor it shares (`task::nice_quantum`).

use super::errno::{EACCES, EINVAL, EPERM, ESRCH};
use super::SyscallResult;
use crate::fs::attrs::Kuid;
use crate::process::credentials::ProcessCredentials;
use crate::process::pid_ns::PidNs;
use crate::process::user_ns::Over;
use crate::process::{Process, ProcessId};

const PRIO_PROCESS: u32 = 0;
const PRIO_PGRP: u32 = 1;
const PRIO_USER: u32 = 2;

/// The nice values a process may hold.
const NICE_MIN: i32 = -20;
const NICE_MAX: i32 = 19;

/// The processes a `which`/`who` pair names.
enum Selector {
    Process(ProcessId),
    /// Its members outside the caller's PID namespace too, as on Linux
    /// (`userspace/programs/src/pid_ns_cases.rs`, `pid-reach`).
    Group(ProcessId),
    /// Those of a user that the caller's PID namespace shows. None for a number that is
    /// no user in the caller's user namespace.
    User(Option<Kuid>, PidNs),
    Nothing,
}

impl Selector {
    /// `who` 0 names the caller, its process group, or its real user ID.
    fn new(which: u64, who: u64, caller_pid: ProcessId, caller: &Process) -> Result<Self, u64> {
        let id = who as u32;
        let pid = |own: ProcessId| match id as i32 {
            0 => Selector::Process(own),
            n if n < 0 => Selector::Nothing,
            n => Selector::Process(caller.pid_ns.process(n as u64)),
        };
        match which as u32 {
            PRIO_PROCESS => Ok(pid(caller_pid)),
            PRIO_PGRP => Ok(match pid(caller.pgid) {
                Selector::Process(group) => Selector::Group(group),
                other => other,
            }),
            PRIO_USER => {
                let user = if id == 0 { Some(caller.cred.uid) } else { caller.cred.user_ns.user(id) };
                Ok(Selector::User(user, caller.pid_ns.clone()))
            }
            _ => Err(EINVAL as u64),
        }
    }

    fn matches(&self, pid: ProcessId, process: &Process) -> bool {
        match self {
            Selector::Process(target) => pid == *target,
            Selector::Group(group) => process.pgid == *group,
            Selector::User(uid, pids) => Some(process.cred.uid) == *uid && process.pid_ns.is_within(pids),
            Selector::Nothing => false,
        }
    }
}

/// The caller's PID and credentials, then `f` with the manager.
fn with_caller<R>(
    f: impl FnOnce(&mut crate::process::ProcessManager, ProcessId, ProcessCredentials) -> Result<R, u64>,
) -> Result<R, u64> {
    crate::arch_without_interrupts(|| {
        let tid = crate::task::scheduler::current_thread_id().ok_or(ESRCH as u64)?;
        let mut guard = crate::process::manager();
        let manager = guard.as_mut().ok_or(ESRCH as u64)?;
        let (pid, cred) = manager
            .find_process_by_thread(tid)
            .map(|(pid, process)| (pid, process.cred.clone()))
            .ok_or(ESRCH as u64)?;
        f(manager, pid, cred)
    })
}

/// getpriority: 20 minus the lowest nice value among the processes named, as
/// the system call reports it (a C library turns it back into a nice value).
pub fn sys_getpriority(which: u64, who: u64) -> SyscallResult {
    let result = with_caller(|manager, caller_pid, _| {
        let caller = manager.get_process(caller_pid).ok_or(ESRCH as u64)?;
        let selector = Selector::new(which, who, caller_pid, caller)?;
        manager
            .iter_processes()
            .filter(|(pid, process)| selector.matches(*pid, process))
            .map(|(_, process)| process.nice)
            .min()
            .map(|nice| (20 - nice as i64) as u64)
            .ok_or(ESRCH as u64)
    });
    match result {
        Ok(value) => SyscallResult::Ok(value),
        Err(errno) => SyscallResult::Err(errno),
    }
}

/// setpriority: give every process named `nice`, clamped to -20..=19.
///
/// As Linux does: ESRCH when nothing matches; for each match, EPERM unless the
/// caller is privileged or its effective user ID is the target's real or
/// effective user ID, and EACCES for lowering a nice value unprivileged further than
/// the target's RLIMIT_NICE lets it. The call reports the last such refusal, or
/// success when every match changed.
pub fn sys_setpriority(which: u64, who: u64, nice: u64) -> SyscallResult {
    let nice = (nice as i32).clamp(NICE_MIN, NICE_MAX) as i8;
    let result = with_caller(|manager, caller_pid, cred| {
        let caller = manager.get_process(caller_pid).ok_or(ESRCH as u64)?;
        let selector = Selector::new(which, who, caller_pid, caller)?;
        let mut outcome = Err(ESRCH as u64);
        for (pid, process) in manager.iter_processes_mut() {
            if !selector.matches(pid, process) {
                continue;
            }
            if !cred.may_renice(&process.cred) {
                outcome = Err(EPERM as u64);
            } else if !cred.has(crate::process::capability::SYS_NICE, Over::First)
                && !super::sched_attr::may_nice(process.nice, nice, process.limits.get(crate::process::limits::NICE).soft)
            {
                outcome = Err(EACCES as u64);
            } else {
                process.nice = nice;
                process.signals.thread.usage.set_nice(nice);
                crate::task::scheduler::note_nice(nice);
                if outcome == Err(ESRCH as u64) {
                    outcome = Ok(0);
                }
            }
        }
        outcome
    });
    match result {
        Ok(value) => SyscallResult::Ok(value),
        Err(errno) => SyscallResult::Err(errno),
    }
}
