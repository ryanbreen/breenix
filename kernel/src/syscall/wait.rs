//! wait4 and waitid: wait for a child to exit, stop, or continue (POSIX.1-2024
//! wait, waitpid, and waitid; wait(2)).
//!
//! `scan` looks for a child with a change to report, `wait_for_child` blocks
//! until there is one, and `complete_wait` reaps a child that has exited. Any
//! thread of the process may do so: when another reaps the child first, the
//! wait looks again, for another child or for none (ECHILD). The thread that
//! reaps wakes the others that wait, for the same reason.

use super::errno::{ECHILD, EFAULT, EINVAL, ESRCH};
use super::pidfd_rules;
use super::userptr;
use super::SyscallResult;
use crate::process::manager::TraceEnd;
use crate::process::process::{Adopted, JobReport, Process};
use crate::process::{ProcessId, ProcessManager};
use crate::signal::constants::{CLD_CONTINUED, CLD_STOPPED, CLD_TRAPPED};
use crate::task::thread::current_pid_ns;
use core::sync::atomic::Ordering;

/// Ensure TTBR0 is set to the current thread's process page tables.
///
/// After a syscall blocks and resumes (e.g., waitpid blocking until child exits),
/// TTBR0 may have been changed by context switches to other processes. Before
/// accessing user memory, we must restore TTBR0 to the current thread's page tables.
#[cfg(target_arch = "aarch64")]
fn ensure_current_address_space() {
    let thread_id = match crate::task::scheduler::current_thread_id() {
        Some(id) => id,
        None => return,
    };

    let manager_guard = crate::process::manager();
    if let Some(ref manager) = *manager_guard {
        if let Some((_pid, process)) = manager.find_process_by_thread(thread_id) {
            // The table of the address space the thread runs on (E2.8).
            let ttbr0_value = process.cr3_value();
            if let Some(ttbr0_value) = ttbr0_value {
                crate::arch_impl::aarch64::ttbr0::restore_process_ttbr0(ttbr0_value);
            }
        }
    }
}

#[cfg(not(target_arch = "aarch64"))]
fn ensure_current_address_space() {
    // On x86_64, CR3 handling is done differently
}

/// Return at once if no child has a state change to report.
pub const WNOHANG: u32 = 1;
/// wait4: report stopped children. waitid's WSTOPPED has the same value.
pub const WUNTRACED: u32 = 2;
/// waitid: report children that have exited (wait4 always does).
pub const WEXITED: u32 = 4;
/// Report children continued by SIGCONT.
pub const WCONTINUED: u32 = 8;
/// waitid: leave the reported child waitable.
pub const WNOWAIT: u32 = 0x0100_0000;
const WNOTHREAD: u32 = 0x2000_0000;
const WALL: u32 = 0x4000_0000;
const WCLONE: u32 = 0x8000_0000;

/// The option bits wait4 accepts; any other is EINVAL.
const WAIT4_OPTIONS: u32 = WNOHANG | WUNTRACED | WCONTINUED | WNOTHREAD | WALL | WCLONE;
/// The option bits waitid accepts; any other is EINVAL.
const WAITID_OPTIONS: u32 =
    WNOHANG | WUNTRACED | WEXITED | WCONTINUED | WNOWAIT | WNOTHREAD | WALL | WCLONE;

/// waitid idtypes.
const P_ALL: u32 = 0;
const P_PID: u32 = 1;
const P_PGID: u32 = 2;

/// Which children a wait considers.
#[derive(Clone, Copy)]
enum Selector {
    /// The child with this PID.
    Pid(ProcessId),
    /// Children in this process group.
    Group(ProcessId),
    /// Children in the caller's process group, as it was when the wait
    /// began.
    CallerGroup,
    /// Any child.
    Any,
}

/// A state change a wait reports.
#[derive(Clone, Copy)]
enum Event {
    /// The child exited with this status (negative: killed by signal -status).
    Exited(i32),
    /// The child was stopped by this signal.
    Stopped(u32),
    /// The child was continued.
    Continued,
    /// A thread that the caller traces is in a stop for its tracer: the high
    /// half of its wait status (ptrace(2)).
    Traced(u32),
}

/// What a scan found.
struct Found {
    /// The waiting process, the reaper an exit's reap claim records. For a
    /// thread that it traces and that is no child of its own, `complete_wait`
    /// takes the trace instead.
    reaper: ProcessId,
    pid: ProcessId,
    /// The child's number and real user as the caller reads them.
    shown: (u64, u32),
    event: Event,
}

/// Look once for a child of thread `thread_id`'s process that `selector`
/// names and that has a change `options` asks for. Ok(None) when such children
/// exist and none has one, and ECHILD when there is no such child. A stop or
/// a continue is reported once, so it is taken here unless WNOWAIT leaves it;
/// an exit is left for `complete_wait` to claim.
///
/// `Selector::CallerGroup` becomes the group the caller is in now, which the
/// first scan of a wait thereby fixes for the rest of it. `mutations` is set
/// to the count (`process::process_manager_mutations`) that says, while it
/// stands, that the children are as this scan saw them.
fn scan(
    thread_id: u64,
    selector: &mut Selector,
    options: u32,
    mutations: &mut u64,
) -> Result<Option<Found>, u64> {
    const NO_CHILD: u64 = ECHILD as u64;
    // The threads that the caller traces are waited for whatever their end
    // sends.
    let (wall, wclone) = (options & WALL != 0, options & WCLONE != 0);
    let mut guard = crate::process::manager();
    let manager = guard.as_ref().ok_or(NO_CHILD)?;
    let (reaper, caller) = manager.find_process_by_thread(thread_id).ok_or(NO_CHILD)?;
    if let Selector::CallerGroup = selector {
        *selector = Selector::Group(caller.pgid);
    }
    let shown = |child: &Process| (caller.pid_ns.number(child.id), caller.cred.user_ns.uid(child.cred.uid));
    let mut no_child = true;
    let mut found = None;
    let selected = |child: &Process| match *selector {
        Selector::Pid(wanted) => child.id == wanted,
        Selector::Group(pgid) => child.pgid == pgid,
        Selector::CallerGroup | Selector::Any => true,
    };
    for child in manager.tracees(reaper, options & WNOTHREAD != 0).filter(|child| selected(child)) {
        no_child = false;
        if let Some(event) = traced_event(manager, child, options) {
            found = Some(Found { reaper, pid: child.id, shown: shown(child), event });
            break;
        }
    }
    let children = manager.wait_children(reaper, options & WNOTHREAD != 0)?;
    for pid in children.take_while(|_| found.is_none()) {
        let Some(child) = manager.get_process(pid) else {
            continue;
        };
        // The caller's process declined this zombie as it adopted it.
        if child.adopted == Adopted::Declined {
            continue;
        }
        if !selected(child) || !super::clone_rules::waited_for(child.exit_signal, wall, wclone) {
            continue;
        }
        no_child = false;
        let event = reportable(manager, child, options).filter(|event| match event {
            Event::Exited(_) => !manager.held_for_tracer(pid),
            // The caller traces the child, and hears of its stops from it.
            Event::Stopped(_) => !manager.traces(reaper, pid),
            Event::Continued | Event::Traced(_) => true,
        });
        if let Some(event) = event {
            found = Some(Found { reaper, pid, shown: shown(child), event });
            break;
        }
    }
    // Read with the lock held: whoever changes a child next counts up after.
    *mutations = crate::process::process_manager_mutations();
    let Some(found) = found else {
        return if no_child { Err(NO_CHILD) } else { Ok(None) };
    };
    if options & WNOWAIT == 0 && !matches!(found.event, Event::Exited(_)) {
        if let Some(child) = guard.as_mut().and_then(|manager| manager.get_process_mut(found.pid)) {
            match (&found.event, child.trace.as_mut()) {
                (Event::Traced(_), Some(trace)) => {
                    let _ = trace.report(false);
                }
                _ => child.job.report = None,
            }
        }
    }
    Ok(Some(found))
}

/// What a wait of its tracer reports of `child`: its end, or the stop it is in,
/// which no option has to ask for.
fn traced_event(manager: &ProcessManager, child: &Process, options: u32) -> Option<Event> {
    if child.is_terminated() {
        let ended = options & WEXITED != 0 && !manager.leader_waits_for_group(child.id);
        return ended.then(|| Event::Exited(child.exit_code.unwrap_or(0)));
    }
    child.trace.as_ref()?.reportable().map(Event::Traced)
}

/// The change of `child` that a wait with `options` reports. A child that has
/// exited has only its exit, whatever it did before. A process whose first
/// thread has ended while others run has not exited.
fn reportable(manager: &ProcessManager, child: &Process, options: u32) -> Option<Event> {
    if child.is_terminated() && !manager.leader_waits_for_group(child.id) {
        return (options & WEXITED != 0).then(|| Event::Exited(child.exit_code.unwrap_or(0)));
    }
    match child.job.report? {
        JobReport::Stopped(sig) => (options & WUNTRACED != 0).then_some(Event::Stopped(sig)),
        JobReport::Continued => (options & WCONTINUED != 0).then_some(Event::Continued),
    }
}

/// Let the calling thread run on after `block_current_for_child_exit`.
fn unblock_self() {
    crate::task::scheduler::with_current(|sched| {
        if let Some(thread) = sched.current_thread_mut() {
            thread.blocked_in_syscall = false;
            thread.set_ready();
        }
    });
}

/// The key a WNOHANG wait is remembered by between calls: its selector and
/// options, or None for a selector too wide to pack. Never zero.
fn quiet_wait_query(selector: Selector, options: u32) -> Option<u64> {
    let (kind, id) = match selector {
        Selector::Any => (1u64, 0),
        Selector::CallerGroup => (2, 0),
        Selector::Pid(pid) => (3, pid.as_u64()),
        Selector::Group(pgid) => (4, pgid.as_u64()),
    };
    (id < 1 << 29).then(|| u64::from(options) << 32 | kind << 29 | id)
}

/// Wait for a state change `options` asks for, blocking unless WNOHANG.
/// Ok(None) only for WNOHANG with nothing to report. A signal interrupts the
/// wait with EINTR, or RESTART_CALL when the call is to run again.
///
/// A parent polling with WNOHANG asks the same question over and over, and
/// each scan holds PROCESS_MANAGER. Every
/// change to the children a scan reads requires mutable access under that lock,
/// so when the last scan of this same wait found nothing and no mutable holder
/// has released it since, the answer is still nothing and is given without taking
/// it. Mutable holders still invalidate the scan, and a rescan can still
/// delay other users of the lock if its vCPU stalls.
///
/// Blocking marks the thread BlockedOnChildExit first and scans again after,
/// so a change landing between the two is seen by the scan or wakes the thread
/// (`unblock_for_child_exit`); the scheduler lock orders the two.
///
/// `selector` keeps what the first scan fixes of it (`scan`), for a wait that
/// has to look again.
fn wait_for_child(selector: &mut Selector, options: u32) -> Result<Option<Found>, u64> {
    let quiet = if options & WNOHANG != 0 {
        quiet_wait_query(*selector, options).zip(crate::task::thread::current_thread_signals())
    } else {
        None
    };
    if let Some((query, signals)) = quiet {
        if signals.quiet_wait_query.load(Ordering::Relaxed) == query
            && signals.quiet_wait_mutations.load(Ordering::Relaxed)
                == crate::process::process_manager_mutations()
        {
            return Ok(None);
        }
    }
    let thread_id = crate::task::scheduler::current_thread_id().ok_or(EINVAL as u64)?;
    let mut mutations = 0;
    if let Some(found) = scan(thread_id, selector, options, &mut mutations)? {
        return Ok(Some(found));
    }
    if options & WNOHANG != 0 {
        if let Some((query, signals)) = quiet {
            signals.quiet_wait_mutations.store(mutations, Ordering::Relaxed);
            signals.quiet_wait_query.store(query, Ordering::Relaxed);
        }
        return Ok(None);
    }
    loop {
        crate::task::scheduler::with_current(|sched| sched.block_current_for_child_exit());
        crate::tracing::providers::process::trace_waitpid_block(thread_id as u16, 0);
        match scan(thread_id, selector, options, &mut mutations) {
            Ok(None) => {}
            done => {
                unblock_self();
                return done;
            }
        }
        if let Some(e) = crate::syscall::check_signals_for_restartable_wait() {
            // A child exit between the scan above and this check commits the
            // exit and queues its SIGCHLD together, so the signal can end a
            // wait whose child is now reportable: wait/interrupted's second
            // waitpid returned EINTR once on x86. Report the child instead;
            // the signal stays pending for the return to user mode.
            let found = scan(thread_id, selector, options, &mut mutations);
            unblock_self();
            return match found {
                Ok(None) => Err(e as u64),
                done => done,
            };
        }
        crate::per_cpu::preemption_release();
        crate::task::scheduler::yield_current();
        crate::arch_halt_while_blocked();
        crate::per_cpu::preemption_hold();
    }
}

/// The wait status wait4 reports for `event`.
fn wait_status(event: Event) -> i32 {
    match event {
        Event::Exited(code) if code < 0 => -code & 0x7f,
        Event::Exited(code) => (code & 0xff) << 8,
        Event::Stopped(sig) => ((sig as i32) << 8) | 0x7f,
        Event::Continued => 0xffff,
        Event::Traced(code) => ((code as i32) << 8) | 0x7f,
    }
}

/// The wait status of a process that ended with `code`, for acct(5)'s
/// ac_exitcode.
pub(crate) fn exit_wait_status(code: i32) -> i32 {
    wait_status(Event::Exited(code))
}

/// sys_waitpid - wait4(pid, status, options, rusage): wait for a child to change state
///
/// pid > 0 waits for that child, pid == -1 for any child, pid == 0 for any
/// child in the caller's process group, and pid < -1 for any child in process
/// group -pid. Returns the child's PID, or 0 under WNOHANG when no child has a
/// state change to report.
pub fn sys_waitpid(pid: i64, status_ptr: u64, options: u32, usage_ptr: u64) -> SyscallResult {
    if options & !WAIT4_OPTIONS != 0 {
        return SyscallResult::Err(EINVAL as u64);
    }
    let pid = pid as i32;
    let mut selector = match pid {
        -1 => Selector::Any,
        0 => Selector::CallerGroup,
        i32::MIN => return SyscallResult::Err(ESRCH as u64),
        p if p < 0 => Selector::Group(current_pid_ns().process((-p) as u64)),
        p => Selector::Pid(current_pid_ns().process(p as u64)),
    };
    let (result, usage) = loop {
        let found = match wait_for_child(&mut selector, options | WEXITED) {
            Ok(Some(found)) => found,
            Ok(None) => return SyscallResult::Ok(0),
            Err(e) => return SyscallResult::Err(e),
        };
        // Snapshot before removal, copy only after the winning reap claim.
        let usage = if usage_ptr != 0 {
            let Some(usage) = child_usage(found.pid) else {
                // Another thread has reaped it.
                continue;
            };
            Some(usage)
        } else {
            None
        };
        let Event::Exited(code) = found.event else {
            if status_ptr != 0 {
                ensure_current_address_space();
                if userptr::copy_to_user(status_ptr as *mut i32, &wait_status(found.event)).is_err() {
                    return SyscallResult::Err(EFAULT as u64);
                }
            }
            break (SyscallResult::Ok(found.shown.0), usage);
        };
        match complete_wait(found.pid, code, status_ptr, found.reaper) {
            SyscallResult::Err(e) if e == ECHILD as u64 => {}
            SyscallResult::Ok(_) => break (SyscallResult::Ok(found.shown.0), usage),
            result => break (result, usage),
        }
    };
    if let (SyscallResult::Ok(_), Some(data)) = (&result, usage) {
        ensure_current_address_space();
        if userptr::copy_to_user(usage_ptr as *mut [i64; 18], &data).is_err() {
            return SyscallResult::Err(EFAULT as u64);
        }
    }
    result
}

/// The resource usage wait4 reports for `child`, its own and that of the
/// children it waited for. None once it has been reaped.
fn child_usage(child: ProcessId) -> Option<[i64; 18]> {
    let guard = crate::process::manager();
    let manager = guard.as_ref()?;
    let cpu = &manager.get_process(child)?.cpu;
    let mut usage = crate::task::usage::group(manager, cpu);
    usage.merge(cpu.waited.read());
    let (user, system) = cpu.split_ns();
    let (children_user, children_system) = cpu.children_split_ns();
    Some(usage.abi((user + children_user, system + children_system)))
}

/// waitid(idtype, id, infop, options, rusage): wait for a child to change
/// state and describe it in a siginfo.
///
/// idtype P_ALL waits for any child, P_PID for child `id` and P_PGID for any
/// child in process group `id` (0: the caller's). `options` must ask for at
/// least one of WEXITED, WSTOPPED and WCONTINUED. Returns 0; under WNOHANG
/// with nothing to report, the siginfo's si_signo and si_pid are 0.
///
/// P_PIDFD waits for the child pidfd `id` names. On a PIDFD_NONBLOCK
/// descriptor it waits as WNOHANG does, failing with EAGAIN when the child
/// has not changed state, unless the caller gave WNOHANG itself.
pub fn sys_waitid(idtype: u32, id: u64, infop: u64, options: u32) -> SyscallResult {
    if options & !WAITID_OPTIONS != 0 || options & (WEXITED | WUNTRACED | WCONTINUED) == 0 {
        return SyscallResult::Err(EINVAL as u64);
    }
    let id = id as i32;
    let mut options = options;
    let mut eagain = false;
    let mut selector = match idtype {
        P_ALL => Selector::Any,
        P_PID if id > 0 => Selector::Pid(current_pid_ns().process(id as u64)),
        P_PGID if id == 0 => Selector::CallerGroup,
        P_PGID if id > 0 => Selector::Group(current_pid_ns().process(id as u64)),
        pidfd_rules::P_PIDFD => {
            let target = match super::pidfd::target(id) {
                Ok(target) => target,
                Err(e) => return SyscallResult::Err(e),
            };
            (options, eagain) = pidfd_rules::waitid_options(options, target.nonblocking);
            Selector::Pid(target.pid)
        }
        _ => return SyscallResult::Err(EINVAL as u64),
    };
    let found = loop {
        let found = match wait_for_child(&mut selector, options) {
            Ok(found) => found,
            Err(e) => return SyscallResult::Err(e),
        };
        if let Some(Found { reaper, pid, event: Event::Exited(code), .. }) = found {
            if options & WNOWAIT == 0 {
                // The child is reaped as wait4 reaps it; its status goes in
                // the siginfo, not through a status pointer.
                match complete_wait(pid, code, 0, reaper) {
                    SyscallResult::Ok(_) => {}
                    SyscallResult::Err(e) if e == ECHILD as u64 => continue,
                    SyscallResult::Err(e) => return SyscallResult::Err(e),
                }
            }
        }
        break found;
    };
    if found.is_none() {
        if let Err(errno) = pidfd_rules::waitid_nothing(eagain) {
            return SyscallResult::Err(errno as u64);
        }
    }

    let mut info = [0i32; 32];
    if let Some(found) = &found {
        let (code, status) = match found.event {
            Event::Exited(code) => crate::signal::types::child_exit_code_status(code),
            Event::Stopped(sig) => (CLD_STOPPED, sig as i32),
            Event::Continued => (CLD_CONTINUED, crate::signal::constants::SIGCONT as i32),
            Event::Traced(code) => (CLD_TRAPPED, code as i32),
        };
        info[0] = crate::signal::constants::SIGCHLD as i32;
        info[2] = code;
        info[4] = found.shown.0 as i32;
        info[5] = found.shown.1 as i32;
        info[6] = status;
    }

    if infop != 0 {
        ensure_current_address_space();
        if userptr::copy_to_user(infop as *mut [i32; 32], &info).is_err() {
            return SyscallResult::Err(EFAULT as u64);
        }
    }
    SyscallResult::Ok(0)
}

/// Helper function to complete a wait operation
///
/// `reaper` is the process calling `waitpid`; it is the identity recorded in the
/// row's reap claim (P6a's reap arm). ECHILD, and only then, when another
/// thread reaped the child first: the caller looks for another.
fn complete_wait(
    child_pid: crate::process::ProcessId,
    exit_code: i32,
    status_ptr: u64,
    reaper: crate::process::ProcessId,
) -> SyscallResult {
    let wstatus = wait_status(Event::Exited(exit_code));

    // P6a reap arm. Condition C3: the claim is taken under PM *before* any
    // status reaches userspace. Two concurrent waiters can both pass the scan
    // that produced `exit_code`; only the one that installs the claim may report
    // it, and the loser returns ECHILD having copied nothing.
    let mut claim_refused = false;
    if crate::task::scheduler::current_thread_id().is_some() {
        let mut evicted = None;
        let mut ended = None;
        let mut told = None;
        // A reap changes what the process's other threads wait for: with the
        // child gone, a wait for it alone, or for any child when it was the
        // last, fails with ECHILD. They are named in the hold of the reap.
        let mut waiters = None;
        // The end of the first process of a PID namespace is told once the
        // last of the others has been reaped, which this may be.
        let mut closing = false;
        {
            let mut manager_guard = crate::process::manager();
            if let Some(ref mut manager) = *manager_guard {
                closing = manager.get_process(child_pid).is_some_and(|child| !child.pid_ns.is_open());
                // A tracer that is not the parent has its trace to claim, and
                // leaves the child to its parent, or a thread to nobody. When
                // another thread has claimed that, or the child itself is
                // still held for its tracer, there is nothing here.
                let own = manager.is_child_of(child_pid, reaper);
                if !own && manager.traces(reaper, child_pid) {
                    ended = manager.end_trace(child_pid, TraceEnd::LetGo(0, (0, 0)));
                } else if !own || manager.held_for_tracer(child_pid) {
                    claim_refused = true;
                } else {
                    ended = manager.end_trace(child_pid, TraceEnd::Reaped);
                    // Its end was published, and this comes before the word of it.
                    if manager.get_process(child_pid).is_some_and(|child| child.adopted == Adopted::Untold) {
                        told = Some(manager.report_exit(child_pid));
                    }
                    let owner = manager.get_process(child_pid).and_then(|child| child.parent);
                    if let Some(parent) = owner.and_then(|owner| manager.get_process_mut(owner)) {
                        parent.children.retain(|&id| id != child_pid);
                    }
                    match manager.reap_row(child_pid, reaper, exit_code) {
                        crate::process::manager::ReapOutcome::Claimed(row) => {
                            crate::memory::oom::note_changed();
                            evicted = row;
                            waiters = manager.child_waiters_beside(reaper);
                        }
                        crate::process::manager::ReapOutcome::Refused => claim_refused = true,
                    }
                }
            }
        }
        // Condition C8: the row destructor runs after the guard is released, so
        // no `Process` drop happens inside the DAIF-masked PM window.
        drop(evicted);
        if let Some(ended) = ended {
            ended.settle();
        }
        if let Some(told) = told {
            crate::task::process_task::wake_group_parent(told, child_pid);
        }
        crate::task::process_task::wake_child_waiters(waiters, child_pid);
        if closing {
            super::signal::signal_survivors();
        }
        log::debug!(
            "complete_wait: reap arm for child {} ({})",
            child_pid.as_u64(),
            if claim_refused { "refused" } else { "claimed" }
        );
    }
    if claim_refused {
        return SyscallResult::Err(ECHILD as u64);
    }
    // Disclosed consequence of C3's ordering, and it is forced: the claim
    // commits the reap before the status is copied, so a `copy_to_user` that
    // faults now loses that status instead of leaving the child reapable. It
    // cannot be avoided while the claim is the arbiter — a row claimed by this
    // caller is a tombstone whether or not the copy lands, and re-opening it on
    // a fault would hand the same status to a second waiter, which is exactly
    // the defect C3 exists to close. Linux has the same wart on the same path.

    if status_ptr != 0 {
        // CRITICAL: Restore TTBR0 to current process's page tables before accessing user memory.
        // After blocking in waitpid and resuming, TTBR0 may have been changed by context
        // switches to other processes. Without this, we'd fault trying to access the
        // parent's user stack through the wrong page tables.
        ensure_current_address_space();

        let user_ptr = status_ptr as *mut i32;
        if userptr::copy_to_user(user_ptr, &wstatus).is_err() {
            log::error!("complete_wait: Failed to write status");
            return SyscallResult::Err(EFAULT as u64);
        }
    }

    SyscallResult::Ok(0)
}
