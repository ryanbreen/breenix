//! sched_setscheduler, sched_getscheduler, sched_setparam, sched_getparam,
//! sched_get_priority_max, sched_get_priority_min and sched_rr_get_interval
//! (#1320), and sched_setattr and sched_getattr (K53; the structure and its
//! checks are `syscall::sched_attr`).
//!
//! A policy belongs to a thread: `pid` names a thread ID, 0 the caller, as on
//! Linux. The scheduler honours it (`SchedPolicy`). A caller may change
//! another thread's policy when it is root or its effective user ID is that
//! thread's real or effective user ID; an unprivileged caller may take
//! SCHED_FIFO or SCHED_RR only up to that thread's RLIMIT_RTPRIO, and may always
//! lower a priority or return to a normal policy. SCHED_RESET_ON_FORK stays with the
//! policy: a thread or process its holder creates starts with SCHED_OTHER in
//! place of a real-time policy, and an unprivileged caller cannot clear it.

use super::errno::{E2BIG, EFAULT, EINVAL, EPERM, ESRCH};
use super::sched_attr;
use super::userptr::{copy_from_user, copy_to_user, read_user_bytes, write_user_bytes};
use super::SyscallResult;
use crate::process::user_ns::Over;
use crate::task::thread::SchedPolicy;

/// SCHED_RESET_ON_FORK, which sched_setscheduler accepts ORed into a policy.
const SCHED_RESET_ON_FORK: u64 = 0x4000_0000;
/// The real-time priorities.
const RT_PRIORITY_MIN: i32 = 1;
const RT_PRIORITY_MAX: i32 = 99;
/// The quantum a SCHED_RR thread runs for: the scheduler's, ten timer ticks
/// (1000 Hz on ARM64, 200 Hz on x86-64).
#[cfg(target_arch = "aarch64")]
pub(crate) const RR_INTERVAL_NS: i64 = 10_000_000;
#[cfg(target_arch = "x86_64")]
pub(crate) const RR_INTERVAL_NS: i64 = 50_000_000;

fn result(r: Result<u64, u64>) -> SyscallResult {
    match r {
        Ok(v) => SyscallResult::Ok(v),
        Err(e) => SyscallResult::Err(e),
    }
}

/// A policy number sched_setscheduler accepts.
fn valid_policy(policy: u64) -> Option<u8> {
    match policy as u32 {
        p @ (0 | 1 | 2 | 3 | 5) => Some(p as u8),
        _ => None,
    }
}

/// The thread `pid` names (0 for the caller), and whether the caller is
/// allowed to change its policy, with the caller's RLIMIT_RTPRIO soft limit
/// (None for a privileged caller).
fn target(pid: u64) -> Result<(u64, bool, Option<u64>), u64> {
    let me = crate::task::scheduler::current_thread_id().ok_or(ESRCH as u64)?;
    let pid = thread_arg(pid)?;
    let guard = crate::process::manager();
    let manager = guard.as_ref().ok_or(ESRCH as u64)?;
    let (row, caller) = manager.find_process_by_thread(me).ok_or(ESRCH as u64)?;
    let named = if pid == 0 { row } else { caller.pid_ns.process(pid) };
    let (tid, target) = manager.find_thread_numbered(named).ok_or(ESRCH as u64)?;
    if target.is_terminated() {
        return Err(ESRCH as u64);
    }
    // Real-time scheduling is taken from the whole machine, a thread's policy from its own
    // user namespace.
    let privileged = caller.cred.has(crate::process::capability::SYS_NICE, Over::First);
    let may = caller.cred.may_renice(&target.cred);
    let rtprio = (!privileged).then(|| target.limits.get(crate::process::limits::RTPRIO).soft);
    Ok((tid, may, rtprio))
}

/// Serializes every change of a thread's policy. The process row's copy of
/// the thread, which fork and clone inherit, and the scheduler's, which it
/// runs by, change together, and each change starts from the policy the one
/// before it left: two setters cannot leave contradictory copies, and
/// sched_setparam never acts on a stale policy.
static POLICY_CHANGE: spin::Mutex<()> = spin::Mutex::new(());

/// Set thread `pid`'s policy (`None`: keep it) and priority, checking both and
/// the caller's permission as Linux does. `reset_on_fork` is
/// SCHED_RESET_ON_FORK as sched_setscheduler gives it; sched_setparam keeps
/// the thread's.
fn set(pid: u64, policy: Option<u8>, reset_on_fork: Option<bool>, param: u64) -> Result<u64, u64> {
    if param == 0 {
        return Err(EINVAL as u64);
    }
    let priority: i32 = copy_from_user(param as *const i32).map_err(|_| EFAULT as u64)?;
    apply(pid, policy, reset_on_fork, priority, None)
}

/// Give thread `pid` `policy` and `reset_on_fork` (each kept when not
/// given), `priority`, and its row `nice` when that is given
/// (sched_setattr(2)), after checking each and the caller's permission. An
/// unprivileged caller may lower the nice value only as far as the process's
/// RLIMIT_NICE lets it (EPERM, sched_setattr(2); setpriority(2) refuses the same with EACCES).
fn apply(
    pid: u64,
    policy: Option<u8>,
    reset_on_fork: Option<bool>,
    priority: i32,
    nice: Option<i8>,
) -> Result<u64, u64> {
    // The limit is read under the lock: one that an administrator lowers while this call waits
    // for it counts.
    let _serial = POLICY_CHANGE.lock();
    let (tid, may, rtprio) = target(pid)?;
    let old = crate::task::scheduler::sched_policy(tid).ok_or(ESRCH as u64)?;
    let policy = policy.unwrap_or(old.policy);
    let reset_on_fork = reset_on_fork.unwrap_or(old.reset_on_fork);
    let realtime = matches!(policy, SchedPolicy::FIFO | SchedPolicy::RR);
    let valid = if realtime {
        (RT_PRIORITY_MIN..=RT_PRIORITY_MAX).contains(&priority)
    } else {
        priority == 0
    };
    if !valid {
        return Err(EINVAL as u64);
    }
    if !may {
        return Err(EPERM as u64);
    }
    if let Some(limit) = rtprio {
        // Unprivileged: a real-time priority up to RLIMIT_RTPRIO, or no
        // higher than the thread already has.
        let within = (priority as u64) <= limit
            || (old.is_realtime() && priority <= i32::from(old.priority));
        // Nor may it clear SCHED_RESET_ON_FORK.
        if (realtime && !within) || (old.reset_on_fork && !reset_on_fork) {
            return Err(EPERM as u64);
        }
    }
    let sched = SchedPolicy {
        policy,
        priority: priority as u8,
        reset_on_fork,
        ..SchedPolicy::DEFAULT
    };
    // The process row's copy of the thread is what fork and clone inherit.
    // An unprivileged caller's nice value is checked under the same hold
    // that stores it, so a setpriority between the two cannot be undone.
    {
        let mut guard = crate::process::manager();
        if let Some((_, process)) = guard.as_mut().and_then(|m| m.find_process_by_thread_mut(tid)) {
            let limit = process.limits.get(crate::process::limits::NICE).soft;
            if rtprio.is_some() && nice.is_some_and(|nice| !sched_attr::may_nice(process.nice, nice, limit)) {
                return Err(EPERM as u64);
            }
            if let Some(thread) = process.main_thread.as_mut().filter(|t| t.id == tid) {
                thread.sched = sched;
            }
            if let Some(nice) = nice {
                process.nice = nice;
                process.signals.thread.usage.set_nice(nice);
                crate::task::scheduler::note_nice(nice);
            }
        }
    }
    if !crate::task::scheduler::set_sched_policy(tid, sched) {
        return Err(ESRCH as u64);
    }
    drop(_serial);
    // A thread blocked on a priority-inheritance futex passes its new
    // priority on to the owner.
    super::futex::pi_priority_changed(tid);
    Ok(0)
}

/// Breenix's priority-protect call, behind PTHREAD_PRIO_PROTECT mutexes:
/// the calling thread runs at no less than SCHED_FIFO priority `ceiling`
/// while it holds mutexes with that ceiling, and at its own priority again
/// with `ceiling` 0. With `check` nonzero, a SCHED_FIFO or SCHED_RR caller
/// whose own priority is above `check` gets EINVAL and nothing changes: a
/// mutex with ceiling `check` may not be locked by it.
///
/// Running at a ceiling is running at a real-time priority, so it takes
/// sched_setscheduler's permission: an unprivileged caller may rise only to
/// its RLIMIT_RTPRIO, or no higher than its own real-time priority or the
/// ceiling it already runs at, and gets EPERM otherwise. Lowering is always
/// allowed.
pub fn sys_breenix_prio_ceiling(ceiling: u64, check: u64) -> SyscallResult {
    if ceiling > RT_PRIORITY_MAX as u64 || check > RT_PRIORITY_MAX as u64 {
        return SyscallResult::Err(EINVAL as u64);
    }
    let (me, _, rtprio) = match target(0) {
        Ok(found) => found,
        Err(e) => return SyscallResult::Err(e),
    };
    let mut refused = None;
    let rank = if ceiling == 0 { 0 } else { 1 + ceiling as u8 };
    crate::task::scheduler::update_sched_boost(me, |sched| {
        let permitted = rtprio.map_or(true, |limit| {
            ceiling <= limit
                || rank <= sched.ceiling
                || (sched.is_realtime() && ceiling <= u64::from(sched.priority))
        });
        refused = if check != 0 && sched.is_realtime() && u64::from(sched.priority) > check {
            Some(EINVAL)
        } else if !permitted {
            Some(EPERM)
        } else {
            None
        };
        if refused.is_none() {
            sched.ceiling = rank;
        }
    });
    match refused {
        Some(e) => SyscallResult::Err(e as u64),
        None => SyscallResult::Ok(0),
    }
}

/// sched_setscheduler(pid, policy, param). SCHED_RESET_ON_FORK may be ORed
/// into the policy.
pub fn sys_sched_setscheduler(pid: u64, policy: u64, param: u64) -> SyscallResult {
    let Some(policy_number) = valid_policy(policy & !SCHED_RESET_ON_FORK) else {
        return SyscallResult::Err(EINVAL as u64);
    };
    let reset_on_fork = policy & SCHED_RESET_ON_FORK != 0;
    result(set(pid, Some(policy_number), Some(reset_on_fork), param))
}

/// sched_setparam(pid, param): the priority, under the thread's policy.
pub fn sys_sched_setparam(pid: u64, param: u64) -> SyscallResult {
    result(set(pid, None, None, param))
}

/// sched_getscheduler(pid): the policy, with SCHED_RESET_ON_FORK ORed in
/// when the thread has it.
pub fn sys_sched_getscheduler(pid: u64) -> SyscallResult {
    result(target(pid).and_then(|(tid, _, _)| {
        crate::task::scheduler::sched_policy(tid)
            .map(|sched| {
                let reset = if sched.reset_on_fork { SCHED_RESET_ON_FORK } else { 0 };
                u64::from(sched.policy) | reset
            })
            .ok_or(ESRCH as u64)
    }))
}

/// sched_getparam(pid, param).
pub fn sys_sched_getparam(pid: u64, param: u64) -> SyscallResult {
    if param == 0 {
        return SyscallResult::Err(EINVAL as u64);
    }
    result(target(pid).and_then(|(tid, _, _)| {
        let sched = crate::task::scheduler::sched_policy(tid).ok_or(ESRCH as u64)?;
        let priority = i32::from(sched.priority);
        copy_to_user(param as *mut i32, &priority).map_err(|_| EFAULT as u64)?;
        Ok(0)
    }))
}

/// sched_get_priority_max(policy).
pub fn sys_sched_get_priority_max(policy: u64) -> SyscallResult {
    match valid_policy(policy) {
        Some(SchedPolicy::FIFO | SchedPolicy::RR) => SyscallResult::Ok(RT_PRIORITY_MAX as u64),
        Some(_) => SyscallResult::Ok(0),
        None => SyscallResult::Err(EINVAL as u64),
    }
}

/// sched_get_priority_min(policy).
pub fn sys_sched_get_priority_min(policy: u64) -> SyscallResult {
    match valid_policy(policy) {
        Some(SchedPolicy::FIFO | SchedPolicy::RR) => SyscallResult::Ok(RT_PRIORITY_MIN as u64),
        Some(_) => SyscallResult::Ok(0),
        None => SyscallResult::Err(EINVAL as u64),
    }
}

/// sched_rr_get_interval(pid, interval): the SCHED_RR quantum, and 0 for a
/// SCHED_FIFO thread, which has none.
pub fn sys_sched_rr_get_interval(pid: u64, interval: u64) -> SyscallResult {
    result(target(pid).and_then(|(tid, _, _)| {
        let sched = crate::task::scheduler::sched_policy(tid).ok_or(ESRCH as u64)?;
        let ns = if sched.policy == SchedPolicy::FIFO { 0 } else { RR_INTERVAL_NS };
        let ts = super::time::Timespec {
            tv_sec: ns / 1_000_000_000,
            tv_nsec: ns % 1_000_000_000,
        };
        copy_to_user(interval as *mut super::time::Timespec, &ts).map_err(|_| EFAULT as u64)?;
        Ok(0)
    }))
}

/// sched_setattr(2) E2BIG: tell the caller the size of Breenix's structure.
fn refuse_size(attr: u64) -> Result<u64, u64> {
    copy_to_user(attr as *mut u32, &sched_attr::SIZE).map_err(|_| EFAULT as u64)?;
    Err(E2BIG as u64)
}

/// The thread argument of the sched_ calls, a pid_t: its low 32 bits as a
/// signed int (the libc crate's `pid_t` is `i32`). A negative ID is EINVAL.
fn thread_arg(pid: u64) -> Result<u64, u64> {
    let pid = pid as u32 as i32;
    if pid < 0 {
        return Err(EINVAL as u64);
    }
    Ok(pid as u64)
}

/// sched_setattr(pid, attr, flags): the policy, priority, flags, and nice
/// value of thread `pid` (0: the caller) from a struct sched_attr of the
/// size its first field gives. Fields a shorter structure lacks read as 0;
/// bytes a longer one has past Breenix's 56 must be 0, or the call fails
/// with E2BIG and writes 56 into `attr.size`.
pub fn sys_sched_setattr(pid: u64, attr: u64, flags: u64) -> SyscallResult {
    result((|| {
        let pid = thread_arg(pid)?;
        if attr == 0 || flags as u32 != 0 {
            return Err(EINVAL as u64);
        }
        let size: u32 = copy_from_user(attr as *const u32).map_err(|_| EFAULT as u64)?;
        let size = match sched_attr::set_size(size) {
            Ok(size) => size as usize,
            Err(e) if e == E2BIG => return refuse_size(attr),
            Err(e) => return Err(e as u64),
        };
        let mut bytes = [0u8; sched_attr::SIZE as usize];
        let known = size.min(bytes.len());
        read_user_bytes(bytes.as_mut_ptr(), attr, known)?;
        let mut at = known;
        while at < size {
            let mut extra = [0u8; 64];
            let n = (size - at).min(extra.len());
            let from = attr.checked_add(at as u64).ok_or(EFAULT as u64)?;
            read_user_bytes(extra.as_mut_ptr(), from, n)?;
            if extra[..n].iter().any(|&b| b != 0) {
                return refuse_size(attr);
            }
            at += n;
        }
        let request = sched_attr::request(&sched_attr::SchedAttr::from_bytes(&bytes)).map_err(|e| e as u64)?;
        apply(pid, Some(request.policy), Some(request.reset_on_fork), request.priority, request.nice)
    })())
}

/// sched_getattr(pid, attr, size, flags): thread `pid`'s policy and
/// attributes, at most `size` bytes of them (sched_attr::get_size).
pub fn sys_sched_getattr(pid: u64, attr: u64, size: u64, flags: u64) -> SyscallResult {
    result((|| {
        let pid = thread_arg(pid)?;
        if attr == 0 || flags as u32 != 0 {
            return Err(EINVAL as u64);
        }
        let len = sched_attr::get_size(size as u32).map_err(|e| e as u64)?;
        let (tid, _, _) = target(pid)?;
        // Policy and nice value from one setattr's result, not two.
        let (sched, nice) = {
            let _serial = POLICY_CHANGE.lock();
            let sched = crate::task::scheduler::sched_policy(tid).ok_or(ESRCH as u64)?;
            let guard = crate::process::manager();
            let nice = guard.as_ref().and_then(|m| m.find_process_by_thread(tid)).map(|(_, p)| p.nice).ok_or(ESRCH as u64)?;
            (sched, nice)
        };
        let bytes = sched_attr::report(sched.policy, sched.priority, sched.reset_on_fork, nice).to_bytes();
        write_user_bytes(attr, bytes.as_ptr(), len)?;
        Ok(0)
    })())
}
