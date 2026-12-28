//! getrusage and times: the CPU time of the caller and of the children it has
//! waited for.
//!
//! User and system time come from the same nanosecond counters as the
//! CPU-time clocks and interval timers. getrusage reports microseconds;
//! times converts their sum to USER_HZ ticks at its output boundary. A
//! child's time counts when its parent reaps it, not before.

use super::errno::{EINVAL, ESRCH};
use super::SyscallResult;

/// getrusage(2) selectors from the libc crate.
const RUSAGE_SELF: i64 = 0;
const RUSAGE_CHILDREN: i64 = -1;
const RUSAGE_THREAD: i64 = 1;

/// Clock ticks per second in `struct tms` and times()'s return: Linux's
/// USER_HZ, which is what sysconf(_SC_CLK_TCK) reports.
const CLK_TCK: u64 = 100;

/// User and system nanoseconds.
type Split = (u64, u64);

/// The CPU time of the calling thread, of its process and of the process's
/// waited-for children, with every running thread of the process charged up
/// to now first.
fn cpu_split() -> Result<(Split, Split, Split), u64> {
    let account = crate::arch_without_interrupts(|| -> Result<_, u64> {
        let tid = crate::task::scheduler::current_thread_id().ok_or(ESRCH as u64)?;
        let guard = crate::process::manager();
        let (_, process) = guard
            .as_ref()
            .and_then(|manager| manager.find_process_by_thread(tid))
            .ok_or(ESRCH as u64)?;
        Ok(process.cpu.clone())
    })?;
    crate::task::scheduler::charge_account_cpu(&account);
    let thread = crate::task::thread::current_thread_cpu_split_ns().ok_or(ESRCH as u64)?;
    Ok((
        thread,
        account.split_ns(),
        account.children_split_ns(),
    ))
}

/// getrusage(2). Sample the address space outside the process manager.
fn resources(who: i64) -> Result<crate::task::accounting::Usage, u64> {
    let tid = crate::task::scheduler::current_thread_id().ok_or(ESRCH as u64)?;
    let (mut usage, space) = {
        let guard = crate::process::manager();
        let m = guard.as_ref().ok_or(ESRCH as u64)?;
        let (_, p) = m.find_process_by_thread(tid).ok_or(ESRCH as u64)?;
        let result = match who {
            // The peak is the process's.
            RUSAGE_THREAD => crate::task::accounting::Usage {
                maxrss: p.cpu.finished.read().maxrss,
                ..crate::task::usage::thread(&p.signals.thread)
            },
            RUSAGE_SELF => crate::task::usage::group(m, &p.cpu),
            RUSAGE_CHILDREN => return Ok(p.cpu.waited.read()),
            _ => return Err(EINVAL as u64),
        };
        (result, p.address_space.clone())
    };
    if let Some(space) = space {
        if let Some(table) = space.tables().table.as_ref() {
            usage.maxrss = usage.maxrss.max(table.resident.peak * 4);
        }
    }
    Ok(usage)
}

pub fn sys_getrusage(who: u64, usage_ptr: u64) -> SyscallResult {
    // An int, so RUSAGE_CHILDREN may arrive as 0xffff_ffff.
    let who = i64::from(who as i32);
    let (thread, own, children) = match cpu_split() {
        Ok(split) => split,
        Err(errno) => return SyscallResult::Err(errno),
    };
    let (user, system) = match who {
        RUSAGE_SELF => own,
        RUSAGE_CHILDREN => children,
        RUSAGE_THREAD => thread,
        _ => return SyscallResult::Err(EINVAL as u64),
    };
    let usage = match resources(who) {
        Ok(u) => u.abi((user, system)),
        Err(errno) => return SyscallResult::Err(errno),
    };
    match super::userptr::copy_to_user(usage_ptr as *mut [i64; 18], &usage) {
        Ok(()) => SyscallResult::Ok(0),
        Err(errno) => SyscallResult::Err(errno),
    }
}

/// times: fill struct tms (if `buf` is not null) with the caller's and its
/// waited-for children's user and system time, and return the elapsed time
/// since boot, all in `CLK_TCK` ticks.
pub fn sys_times(buf: u64) -> SyscallResult {
    let (_, (user, system), (c_user, c_system)) = match cpu_split() {
        Ok(split) => split,
        Err(errno) => return SyscallResult::Err(errno),
    };
    // User time in whole ticks, and system time as what is left of the
    // total in whole ticks: truncating each on its own could make the two
    // add up to almost two ticks less than the CPU time getrusage reports.
    let clock = |user: u64, system: u64| {
        let tick = 1_000_000_000 / CLK_TCK;
        let user_ticks = user / tick;
        [user_ticks as i64, (user.saturating_add(system) / tick - user_ticks) as i64]
    };
    if buf != 0 {
        let (own, children) = (clock(user, system), clock(c_user, c_system));
        let tms = [own[0], own[1], children[0], children[1]];
        if let Err(errno) = super::userptr::copy_to_user(buf as *mut [i64; 4], &tms) {
            return SyscallResult::Err(errno);
        }
    }
    SyscallResult::Ok((crate::time::get_monotonic_time() * CLK_TCK / 1000) as u64)
}
