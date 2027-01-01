//! What a thread or a process used, and how long it waited, for `net::taskstats`.

use super::ProcessId;
use crate::memory::address_space::MemorySnapshot;
use crate::net::taskstats::{Record, Thread, Times, Whom};
use crate::syscall::errno::ESRCH;
use crate::task::{accounting::Usage, usage};

fn times(used: &Usage, (user, system): (u64, u64), elapsed_ms: u64) -> Times {
    Times {
        delays: used.delays.map(|[count, ticks]| [count, usage::nanos(ticks)]),
        user,
        system,
        elapsed: elapsed_ms * 1_000_000,
        switches: [used.voluntary, used.forced],
    }
}

/// Give `f` the record of `whom`, a number as the caller knows it. ESRCH when it is none's.
pub(crate) fn with_record<R>(whom: Whom, f: impl FnOnce(&Record) -> R) -> Result<R, i32> {
    let (Whom::Thread(number) | Whom::Process(number)) = whom;
    let pids = crate::task::thread::current_pid_ns();
    let pid = pids.find(number.into()).ok_or(ESRCH)?;
    crate::task::scheduler::charge_process_cpu(pid.as_u64());
    // Under its own locks, before the process manager's.
    let memory = MemorySnapshot::of_process(pid.as_u64());
    let reader = super::namespaces::user_ns();
    let now_ms = crate::time::uptime_ms();
    let epoch = {
        let (real, nanos) = crate::time::get_real_time_ns();
        let (up, frac) = crate::time::get_monotonic_time_ns();
        real - up as i64 - i64::from(nanos < frac as i64)
    };
    let guard = super::manager();
    let manager = guard.as_ref().ok_or(ESRCH)?;
    let row = manager.get_process(pid).ok_or(ESRCH)?;
    let since = |start_ms: u64| now_ms.saturating_sub(start_ms);
    let first = row.thread_group_id.map(ProcessId::new);
    let began = first.and_then(|first| manager.get_process(first)).unwrap_or(row).start_ms;
    let (times, thread) = match whom {
        Whom::Process(_) => (times(&usage::group(manager, &row.cpu), row.cpu.split_ns(), since(began)), None),
        Whom::Thread(_) => {
            let signals = &row.signals.thread;
            let used = usage::thread(signals);
            let parent = row.parent.and_then(|parent| manager.thread_group_of(parent).map(ProcessId::new).or(Some(parent)));
            let policy = row.main_thread.as_ref().map(|thread| thread.sched.policy);
            let thread = Thread {
                name: &[],
                exit_code: row.exit_code.filter(|_| row.is_terminated()).map_or(0, crate::syscall::wait::exit_wait_status),
                nice: row.nice,
                policy: policy.filter(|&policy| policy != crate::task::thread::SchedPolicy::KERNEL).map_or(0, |policy| u32::from(policy) as u8),
                user: reader.uid(row.cred.uid),
                group: reader.gid(row.cred.gid),
                thread: number,
                process: first.map_or(number, |first| pids.number(first) as u32),
                parent: parent.map_or(0, |parent| pids.number(parent) as u32),
                began: (epoch + (row.start_ms / 1000) as i64).max(0) as u64,
                process_elapsed: since(began) * 1_000_000,
                faults: [used.minor, used.major],
                peaks: [memory.peak_pages * 4, memory.peak_bytes.max(memory.mapped) / 1024],
                io: used.io,
            };
            (times(&used, signals.cpu_split_ns(), since(row.start_ms)), Some((thread, row.comm)))
        }
    };
    drop(guard);
    let record = |thread| Record { times, thread };
    Ok(match &thread {
        Some((thread, name)) => f(&record(Some(Thread { name: name.as_bytes(), ..*thread }))),
        None => f(&record(None)),
    })
}
