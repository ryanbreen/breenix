//! Clock queries outside the precision syscall path.
use super::{time::Timespec, userptr, ErrorCode, SyscallResult};
use crate::process::privilege::{require, Operation};
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// CLOCK_THREAD_CPUTIME_ID (3) and CLOCK_PROCESS_CPUTIME_ID (2): the user
/// and system nanoseconds kept at kernel entry and exit, the counters the
/// CPU-time POSIX timers expire on, so a timer and its clock agree. The
/// process clock charges every running thread of the process first, the
/// caller included.
pub fn cpu_time(clock: u32) -> Result<Timespec, ErrorCode> {
    let ns = if clock == 3 {
        let (user, system) = crate::task::thread::current_thread_cpu_split_ns().unwrap_or((0, 0));
        user.saturating_add(system)
    } else {
        // CLONE_THREAD rows have distinct owner PIDs but share this account.
        // Charge the account's running members, including non-leader rows.
        crate::task::scheduler::process_cpu_ns().ok_or(ErrorCode::InvalidArgument)?
    };
    Ok(Timespec {
        tv_sec: (ns / 1_000_000_000) as i64,
        tv_nsec: (ns % 1_000_000_000) as i64,
    })
}

/// The clocks few ask for (clock_gettime(2)): CLOCK_REALTIME_ALARM (8) and
/// CLOCK_BOOTTIME_ALARM (9) read as the clocks they are named for, on a machine
/// that never suspends, and CLOCK_TAI (11) is ahead of CLOCK_REALTIME by the
/// seconds that adjtimex(2) ADJ_TAI set.
#[cold]
pub fn less_used(clock: u32) -> Result<Timespec, ErrorCode> {
    match clock {
        8 => super::time::clock_gettime(0),
        9 => super::time::clock_gettime(1),
        11 => {
            let (tv_sec, tv_nsec) = crate::time::get_tai_ns();
            Ok(Timespec { tv_sec, tv_nsec })
        }
        _ => {
            let (account, user_alone) = process_clock(clock).ok_or(ErrorCode::InvalidArgument)?;
            crate::task::scheduler::charge_account_cpu(&account);
            let (user, system) = account.split_ns();
            let ns = if user_alone { user } else { user.saturating_add(system) };
            Ok(Timespec { tv_sec: (ns / 1_000_000_000) as i64, tv_nsec: (ns % 1_000_000_000) as i64 })
        }
    }
}

/// The clock of a process's processor time (clock_getcpuclockid(3)): its number is the
/// PID, in the caller's namespace, with all bits turned over, before three bits. The last two say
/// what is counted: 0 and 2 all of it, and 1 the time in user mode. 3 is a clock of a
/// device, and the third bit a thread's, and there are none of these here. Anyone may
/// read it, as they may /proc/PID/stat.
fn process_clock(clock: u32) -> Option<(alloc::sync::Arc<crate::task::thread::CpuAccount>, bool)> {
    let clock = clock as i32;
    if clock >= 0 || clock & 7 > 2 {
        return None;
    }
    let number = u64::from((!(clock >> 3)) as u32);
    // This system call can be preempted (`super::class`), and its thread move to another CPU.
    crate::arch_without_interrupts(|| {
        let guard = crate::process::manager();
        let manager = guard.as_ref()?;
        let pid = match number {
            0 => {
                let caller = manager.find_process_by_thread(crate::task::scheduler::current_thread_id()?)?.0;
                crate::process::ProcessId::new(manager.thread_group_of(caller)?)
            }
            number => crate::task::thread::current_pid_ns().process(number),
        };
        let process = manager.get_process(pid)?;
        let leads = process.thread_group_id.is_none_or(|group| group == pid.as_u64());
        leads.then(|| (process.cpu.clone(), clock & 7 == 1))
    })
}

pub fn sys_clock_getres(clock: u32, ptr: u64) -> SyscallResult {
    let nanos = match clock {
        0 | 1 | 4 | 7 | 8 | 9 | 11 => {
            let hz = crate::time::tsc::frequency_hz();
            if hz == 0 {
                crate::time::timer::MS_PER_TICK * 1_000_000
            } else {
                1_000_000_000u64.div_ceil(hz).max(1)
            }
        }
        // The CPU-time counters advance in microseconds.
        2 | 3 => 1_000,
        5 | 6 => crate::time::timer::MS_PER_TICK * 1_000_000,
        _ if process_clock(clock).is_some() => 1_000,
        _ => return SyscallResult::Err(22),
    };
    if ptr != 0 {
        let ts = Timespec {
            tv_sec: (nanos / 1_000_000_000) as i64,
            tv_nsec: (nanos % 1_000_000_000) as i64,
        };
        if let Err(e) = userptr::copy_to_user(ptr as *mut Timespec, &ts) {
            return SyscallResult::Err(e);
        }
    }
    SyscallResult::Ok(0)
}

pub fn sys_gettimeofday(tv: u64, tz: u64) -> SyscallResult {
    let (secs, nanos) = crate::time::get_real_time_ns();
    if tv != 0 {
        if let Err(e) = userptr::copy_to_user(tv as *mut [i64; 2], &[secs, nanos / 1000]) {
            return SyscallResult::Err(e);
        }
    }
    if tz != 0 {
        let zone = ZONE.load(Ordering::Relaxed);
        if let Err(e) = userptr::copy_to_user(tz as *mut [i32; 2], &[zone as i32, (zone >> 32) as i32]) {
            return SyscallResult::Err(e);
        }
    }
    SyscallResult::Ok(0)
}

pub fn sys_time(ptr: u64) -> SyscallResult {
    let secs = crate::time::get_real_time_ns().0;
    if ptr != 0 {
        if let Err(e) = userptr::copy_to_user(ptr as *mut i64, &secs) {
            return SyscallResult::Err(e);
        }
    }
    SyscallResult::Ok(secs as u64)
}

/// The time zone that settimeofday(2) was given: the minutes west of Greenwich, and in the
/// high half tz_dsttime. The kernel does nothing with it but give it back.
static ZONE: AtomicU64 = AtomicU64::new(0);
static ZONE_GIVEN: AtomicBool = AtomicBool::new(false);

/// settimeofday(2), with the peculiar case in its notes: the first time zone of a start that
/// comes without a time, and is not 0 minutes, says that the hardware clock has the local
/// time, and the system's, which was read from it, moves by as much.
pub fn sys_settimeofday(tv: u64, tz: u64) -> SyscallResult {
    let set = || {
        let time = if tv == 0 { None } else { Some(userptr::copy_from_user(tv as *const [i64; 2])?) };
        let zone = if tz == 0 { None } else { Some(userptr::copy_from_user(tz as *const [i32; 2])?) };
        if time.is_some_and(|[secs, micros]| {
            !(0..=i64::MAX / 1_000_000_000).contains(&secs) || !(0..1_000_000).contains(&micros)
        }) {
            return Err(ErrorCode::InvalidArgument as u64);
        }
        require(Operation::Clock)?;
        if let Some([west, summer]) = zone {
            if !(-15 * 60..=15 * 60).contains(&west) {
                return Err(ErrorCode::InvalidArgument as u64);
            }
            ZONE.store(u64::from(west as u32) | u64::from(summer as u32) << 32, Ordering::Relaxed);
            if !ZONE_GIVEN.swap(true, Ordering::AcqRel) && time.is_none() && west != 0 {
                let (secs, nanos) = crate::time::get_real_time_ns();
                crate::time::set_real_time_ns(secs + i64::from(west) * 60, nanos);
                super::sleep::realtime_changed();
            }
        }
        if let Some([secs, micros]) = time {
            crate::time::set_real_time_ns(secs, micros * 1000);
            super::sleep::realtime_changed();
        }
        Ok(())
    };
    match set() {
        Ok(()) => SyscallResult::Ok(0),
        Err(errno) => SyscallResult::Err(errno),
    }
}

/// clock_adjtime(2): adjtimex(2) for one clock, of which only CLOCK_REALTIME is steered.
pub fn sys_clock_adjtime(clock: i32, ptr: u64) -> SyscallResult {
    if clock == 0 {
        return sys_adjtimex(ptr);
    }
    if let Err(errno) = userptr::copy_from_user(ptr as *const [i64; 26]) {
        return SyscallResult::Err(errno);
    }
    SyscallResult::Err(match clock {
        1..=9 | 11 => super::errno::EOPNOTSUPP as u64,
        _ => super::errno::EINVAL as u64,
    })
}

/// Native 64-bit timex ABI (rust-lang libc linux/gnu/b64).
pub fn sys_adjtimex(ptr: u64) -> SyscallResult {
    let mut tx: [i64; 26] = match userptr::copy_from_user(ptr as *const [i64; 26]) {
        Ok(tx) => tx, Err(e) => return SyscallResult::Err(e),
    };
    let root = require(Operation::Clock).is_ok();
    let changes = crate::time::adjtimex_changes(&tx);
    let state = match crate::time::adjtimex(&mut tx, root) {
        Ok(state) => state,
        Err(errno) => return SyscallResult::Err(errno),
    };
    if changes {
        super::sleep::realtime_changed();
    }
    match userptr::copy_to_user(ptr as *mut [i64; 26], &tx) {
        Ok(()) => SyscallResult::Ok(state as u64), Err(e) => SyscallResult::Err(e),
    }
}
