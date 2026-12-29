//! Signal-related system calls
//!
//! This module implements the signal syscalls:
//! - kill(pid, sig) - Send signal to a process or process group
//! - sigaction(sig, act, oldact, sigsetsize) - Set signal handler
//! - sigprocmask(how, set, oldset, sigsetsize) - Block/unblock signals
//! - sigreturn() - Return from signal handler
//! - sigaltstack(ss, old_ss) - Set/get alternate signal stack

use super::errno::{EAGAIN, EINVAL, EPERM, ESRCH};
use super::userptr::{copy_from_user, copy_to_user};
use super::SyscallResult;
use crate::process::{manager, ProcessId};
use crate::signal::constants::*;
use crate::process::credentials::ProcessCredentials;
use crate::process::user_ns::{holds_over, Holder, Over, UserNs};
use crate::fs::attrs::Kuid;
use crate::signal::origin::Origin;
use crate::signal::types::{Again, SigInfo, SignalAction, StackT};
use crate::task::thread::current_pid_ns;
use crate::socket::owner::Target;

/// Userspace address limit - addresses must be below this to be valid userspace (x86_64)
#[cfg(target_arch = "x86_64")]
const USER_SPACE_END: u64 = 0x0000_8000_0000_0000;

/// kill(pid, sig) - Send signal to a process or process group
///
/// # Arguments
/// * `pid` - Target process ID or special values:
///   * pid > 0: Send to process with that PID
///   * pid == 0: Send to all processes in caller's process group
///   * pid == -1: Send to all processes caller can signal (except the designated init, if any)
///   * pid < -1: Send to all processes in process group abs(pid)
/// * `sig` - Signal number to send (1-64), or 0 to check if target exists
///
/// # Returns
/// * 0 on success
/// * -EINVAL (22) for invalid signal number
/// * -ESRCH (3) if no such process or process group
/// * -EPERM (1) if the caller may signal none of its targets (`Sender::may_signal`)
pub fn sys_kill(pid: i64, sig: i32) -> SyscallResult {
    let sig = sig as u32;
    if sig != 0 && !is_valid_signal(sig) {
        return SyscallResult::Err(EINVAL as u64);
    }
    let sender = current_sender();
    let info = sender.info(SI_USER);
    if pid > 0 {
        send_signal_to_process(current_pid_ns().process(pid as u64), sig, &sender, info)
    } else if pid == 0 {
        send_signal_to_caller_process_group(sig, &sender, info)
    } else if pid == -1 {
        // Neither init, when there is one, nor the caller.
        send_signal_to_all_processes(sig, &sender, info)
    } else {
        send_signal_to_process_group(current_pid_ns().process(pid.unsigned_abs()), sig, &sender, info)
    }
}

/// Send `sig` from the caller, as kill(2) sends it, to each process whose
/// rows hold login-session tag `tag`, once each however many threads it has
/// (`process::login_tag::kill` checks the caller and the arguments).
///
/// The processes are visited in thread-group ID order, as kill(-pgid) visits
/// its group's, and IDs only increase: a process a holder forks before the
/// walk reaches its thread group ID is found by the walk. A holder that is
/// inside fork, clone, or spawn when SIGKILL finds it is marked as exiting
/// (`claim_kill_locked` sets `group_end_status`), and each of those refuses to
/// publish a child for a parent so marked. So one SIGKILL leaves no holder
/// alive that was forked from a holder it found.
/// claim-lint:ok: userspace/programs/src/suite_sched_needs.rs (login-tag-chain)
pub(crate) fn send_signal_to_login_tag(tag: u64, sig: u32) -> SyscallResult {
    let sender = current_sender();
    let info = sender.info(SI_USER);
    send_signal_to_each(|p| p.login_tag == tag, sig, &sender, info)
}

/// rt_sigqueueinfo(pid, sig, info) - sigqueue: send `sig` to process `pid`
/// with the caller's siginfo, whose si_errno and si_value its SA_SIGINFO
/// handler is given. A thread may give a si_code of SI_USER or above, or
/// SI_TKILL, only when it is the thread that leads process `pid`: Linux
/// compares the caller's thread ID with `pid`, which only that thread's
/// equals. sigqueue's si_code is SI_QUEUE. Realtime signals are queued up to
/// RLIMIT_SIGPENDING, beyond which this fails with EAGAIN.
pub fn sys_rt_sigqueueinfo(pid: i64, sig: i32, info_ptr: u64) -> SyscallResult {
    let given: crate::signal::LinuxSigInfo =
        match copy_from_user(info_ptr as *const crate::signal::LinuxSigInfo) {
            Ok(info) => info,
            Err(e) => return SyscallResult::Err(e),
        };
    let sig = sig as u32;
    if sig != 0 && !is_valid_signal(sig) {
        return SyscallResult::Err(EINVAL as u64);
    }
    if pid <= 0 {
        return SyscallResult::Err(ESRCH as u64);
    }
    let code = given.0[1] as u32 as i32;
    let sender = current_sender();
    let target = current_pid_ns().process(pid as u64);
    if (code >= 0 || code == SI_TKILL) && sender.row() != Some(target.as_u64()) {
        return SyscallResult::Err(EPERM as u64);
    }
    let errno = (given.0[0] >> 32) as u32 as i32;
    let info = SigInfo { code, errno, fields: [given.0[2], given.0[3]], ..SigInfo::kernel() };
    send_signal_to_process(target, sig, &sender, info.into())
}

/// pidfd_send_signal(pidfd, sig, info, flags): send `sig` to what pidfd
/// names. `flags` picks the scope (`pidfd_rules::signal_scope`): the thread,
/// the thread group, or the process group the target leads; with 0, a
/// PIDFD_THREAD descriptor's thread or another's process. With no siginfo it
/// is sent as kill(2) sends it; with one, whose si_signo must be `sig`, as
/// rt_sigqueueinfo(2) sends it, a si_code of SI_USER or above, or SI_TKILL,
/// only to the caller's own process.
pub fn sys_pidfd_send_signal(pidfd: i32, sig: i32, info_ptr: u64, flags: u32) -> SyscallResult {
    let sig = sig as u32;
    if sig != 0 && !is_valid_signal(sig) {
        return SyscallResult::Err(EINVAL as u64);
    }
    let target = match super::pidfd::target(pidfd) {
        Ok(target) => target,
        Err(e) => return SyscallResult::Err(e),
    };
    let scope = match super::pidfd_rules::signal_scope(flags, target.thread) {
        Ok(scope) => scope,
        Err(errno) => return SyscallResult::Err(errno as u64),
    };
    let pid = target.pid;
    // "The PID namespace of the target process is not the same as, or a descendant of,"
    // the caller's.
    if current_pid_ns().shows(pid).is_none() {
        return SyscallResult::Err(EINVAL as u64);
    }
    let sender = current_sender();
    let send = |sender: &Sender, info: Origin| match scope {
        super::pidfd_rules::Scope::Thread => send_signal(pid, sig, sender, info, Recipient::Thread),
        super::pidfd_rules::Scope::Process => send_signal_to_process(pid, sig, sender, info),
        // The group whose ID is the target's own: a thread that leads no
        // thread group leads no process group either, so ESRCH, as on Linux.
        super::pidfd_rules::Scope::ProcessGroup => send_signal_to_process_group(pid, sig, sender, info),
    };
    if info_ptr == 0 {
        let info = sender.info(SI_USER);
        return send(&sender, info);
    }
    let given: crate::signal::LinuxSigInfo =
        match copy_from_user(info_ptr as *const crate::signal::LinuxSigInfo) {
            Ok(info) => info,
            Err(e) => return SyscallResult::Err(e),
        };
    let signo = given.0[0] as u32 as i32;
    let code = given.0[1] as u32 as i32;
    let to_self = matches!(sender, Sender::Process { tgid, .. } if Some(tgid) == thread_group_of(pid));
    if let Err(errno) = super::pidfd_rules::send_info(sig, signo, code, to_self) {
        return SyscallResult::Err(errno as u64);
    }
    let errno = (given.0[0] >> 32) as u32 as i32;
    let info = SigInfo { code, errno, fields: [given.0[2], given.0[3]], ..SigInfo::kernel() };
    send(&sender, info.into())
}

/// The thread group of row `pid`, while it has a row.
fn thread_group_of(pid: ProcessId) -> Option<u64> {
    manager().as_ref().and_then(|m| m.thread_group_of(pid))
}

/// tgkill(tgid, tid, sig) - pthread_kill: send `sig` to thread `tid` of
/// process `tgid`, delivered to that thread (si_code SI_TKILL).
pub fn sys_tgkill(tgid: i64, tid: i64, sig: i32) -> SyscallResult {
    if tgid <= 0 {
        return SyscallResult::Err(EINVAL as u64);
    }
    send_signal_to_thread(Some(current_pid_ns().process(tgid as u64).as_u64()), tid, sig)
}

/// tkill(tid, sig) - send `sig` to thread `tid`, of whichever process.
pub fn sys_tkill(tid: i64, sig: i32) -> SyscallResult {
    send_signal_to_thread(None, tid, sig)
}

fn send_signal_to_thread(tgid: Option<u64>, tid: i64, sig: i32) -> SyscallResult {
    let sig = sig as u32;
    if tid <= 0 || (sig != 0 && !is_valid_signal(sig)) {
        return SyscallResult::Err(EINVAL as u64);
    }
    // x86_64: the thread's row from the thread index, without
    // PROCESS_MANAGER (#1650), when its identity names the thread group and
    // its number is still its ID (`Thread::number`).
    #[cfg(target_arch = "x86_64")]
    if sig != 0 && current_pid_ns().is_first() {
        if let Some((row, signals)) = crate::task::scheduler::thread_signals(tid as u64) {
            let group = signals.mirror.identity().map(|identity| identity.tgid as u64);
            if group.is_some() && row == tid as u64 && tgid.map_or(true, |tgid| Some(tgid) == group) {
                let sender = current_sender();
                if let Some(result) =
                    send_signal_lockless(ProcessId::new(row), sig, &sender, &sender.info(SI_TKILL), Recipient::Thread)
                {
                    return result;
                }
            }
        }
    }
    let row = {
        let manager_guard = manager();
        let Some(ref manager) = *manager_guard else {
            return SyscallResult::Err(ESRCH as u64);
        };
        match manager.find_thread_numbered(current_pid_ns().process(tid as u64)) {
            Some((_, p)) if !p.is_terminated() && tgid.map_or(true, |tgid| tgid == p.thread_group().as_u64()) =>
            {
                p.id
            }
            _ => return SyscallResult::Err(ESRCH as u64),
        }
    };
    let sender = current_sender();
    send_signal(row, sig, &sender, sender.info(SI_TKILL), Recipient::Thread)
}

/// Generate SIGPIPE for the calling thread's own process after a write to a
/// pipe, FIFO or stream socket with no reader (POSIX write(), EPIPE). The
/// writer is running, so nothing needs waking: the signal is acted on when
/// this syscall returns. An ignored SIGPIPE is discarded and the caller sees
/// only EPIPE. Must be called with no pipe or socket lock held.
pub(crate) fn raise_sigpipe() {
    let Some(thread_id) = crate::task::scheduler::current_thread_id() else {
        return;
    };
    // Linux gives it as one that the process sent itself with kill(2).
    let info = current_sender().info(SI_USER);
    let mut manager_guard = manager();
    if let Some(ref mut manager) = *manager_guard {
        if let Some((_, process)) = manager.find_process_by_thread_mut(thread_id) {
            let info = info.read_by(process);
            process.signals.set_pending_info(SIGPIPE, info);
        }
    }
}

/// Terminate `victim` at once with `exit_code`: its threads stop being
/// scheduled, a CPU running one is told to switch away, and the row exits.
/// SIGKILL's delivery, also used when a thread group dies with one of its
/// members. Must be called with no process-manager lock held, from a thread
/// that is not one of the victim's.
///
/// A victim thread inside a kill-custody section, which every syscall is, owns
/// what its kernel stack holds and may hold, or be queued for, a lock that
/// dying would leave held for every other thread (#1025). Then the kill is
/// left pending as SIGKILL instead and the victim's waits are woken: the
/// thread finishes its syscall, and its return to user mode ends the process.
///
/// `claimed` is what `claim_kill_locked` returned when the caller published
/// and claimed under its own process-manager hold; `None` does both here.
pub(crate) fn kill_process_now(victim: ProcessId, exit_code: i32, claimed: Option<bool>) {
    let claimed = claimed.unwrap_or_else(|| {
        crate::process::with_process_manager(|manager| {
            claim_kill_locked(manager, victim, exit_code)
        })
        .unwrap_or(true)
    });
    if !claimed {
        // Deferred: wake. A thread that has blocked is woken here, and one
        // about to block refuses to (`Thread::mark_kill_pending`), so its
        // signal check runs and finds SIGKILL.
        crate::task::scheduler::wake_process_threads_for_kill(victim.as_u64());
        return;
    }
    crate::trace_count!(crate::tracing::providers::teardown::TEARDOWN_ENTRY_SIGNAL);
    // x86_64: each thread under the lock of the CPU that owns it (#1649).
    #[cfg(target_arch = "x86_64")]
    let quarantined = crate::task::scheduler::terminate_process_threads(victim.as_u64());
    #[cfg(not(target_arch = "x86_64"))]
    let quarantined = false;
    if !quarantined {
        crate::task::scheduler::with_scheduler(|scheduler| {
            scheduler.terminate_process_threads(victim.as_u64());
        });
    }

    let batch = crate::task::scheduler::GroupBatchId::for_single_victim(victim.as_u64());
    crate::task::scheduler::Scheduler::send_exit_expedite_sgi(victim.as_u64(), batch);
    super::thread_end::settle_ended(victim);
    let _ = crate::process::exit_process_and_retire(victim, exit_code);
    crate::task::scheduler::set_resched_wanted();
}

/// Publish SIGKILL on `victim`, claim its threads, and withdraw the
/// publication when the claim succeeds, all under the caller's one
/// process-manager hold (#1413). Returns whether the threads were claimed.
///
/// Publishing before checking custody means a thread that leaves its section
/// while the claim is refused finds SIGKILL at its syscall return, whose
/// lock-free check reads the publication's hint. A claimed thread must never
/// act on SIGKILL itself: ARM64's interrupt return ends the row in place,
/// without the retirement receipt and report the kill's exit makes, and on
/// both architectures the thread leaves its CPU before the kill sends its
/// kick. That return needs this lock (`try_manager`), so it cannot see the
/// publication before the withdrawal. A claimed victim dies only in
/// `kill_process_now`, so the withdrawal loses no earlier SIGKILL. A caller
/// that publishes SIGKILL must therefore claim in the same hold (#1414):
/// released in between, the publication is the victim's to act on.
pub(crate) fn claim_kill_locked(
    manager: &mut crate::process::ProcessManager,
    victim: ProcessId,
    exit_code: i32,
) -> bool {
    if let Some(process) = manager.get_process_mut(victim) {
        // A deferred kill reports this status, not SIGKILL's own.
        process.group_end_status.get_or_insert(exit_code);
        process.signals.set_pending(SIGKILL);
        if process.exec_owner_pending {
            return false;
        }
    }
    let claimed = crate::task::scheduler::claim_process_threads_for_kill(victim.as_u64());
    if claimed {
        if let Some(process) = manager.get_process_mut(victim) {
            process.signals.clear_pending(SIGKILL);
        }
    }
    claimed
}

/// Send SIGHUP and then SIGCONT to every member of `pgid`, a process group an
/// exit has just orphaned while one of its members is stopped (POSIX _exit).
/// Must be called with no process-manager lock held.
pub(crate) fn signal_orphaned_group(pgid: ProcessId) {
    let _ = send_signal_to_process_group(pgid, SIGHUP, &Sender::Kernel, SigInfo::kernel().into());
    let _ = send_signal_to_process_group(pgid, SIGCONT, &Sender::Kernel, SigInfo::kernel().into());
}

/// Send the signals an exit owes those it left behind
/// (`ProcessManager::settle_exit_children`). Must be called with no process-manager
/// lock held.
///
/// A SIGKILL sent here ends its process on this stack, and that exit calls this
/// again. The call inside returns at once, and the loop outside sends what that exit
/// owes, so a chain of processes that each die with their parent takes the stack of one
/// exit inside another, however long it is.
pub(crate) fn signal_survivors() {
    match crate::arch_without_interrupts(crate::task::thread::share_current_thread_signals) {
        Some(thread) => send_while_asked(&thread.survivor_asks),
        // A CPU without a thread, such as ARM64's idle loop, sends too, and stays in it
        // for as long: a switch would not come back to what it left.
        None => {
            crate::per_cpu::preemption_hold();
            send_while_asked(&THREADLESS_ASKS[crate::task::scheduler::current_cpu()]);
            crate::per_cpu::preemption_release();
        }
    }
}

/// `ThreadSignals::survivor_asks` for each CPU while it runs no thread.
static THREADLESS_ASKS: [core::sync::atomic::AtomicU32; crate::task::scheduler::MAX_CPUS] =
    [const { core::sync::atomic::AtomicU32::new(0) }; crate::task::scheduler::MAX_CPUS];

/// Send what is owed, or leave it to the call that this one interrupts or is made from.
/// `asks` counts the calls since that one began, and it ends only once it has looked
/// after the last of them: an interrupt can end a process after the look that found
/// nothing. Only one thread, or one CPU without a thread, uses `asks`.
fn send_while_asked(asks: &core::sync::atomic::AtomicU32) {
    use core::sync::atomic::Ordering::Relaxed;
    if asks.fetch_add(1, Relaxed) != 0 {
        return;
    }
    let mut answered = 1;
    loop {
        send_to_survivors();
        match asks.compare_exchange(answered, 0, Relaxed, Relaxed) {
            Ok(_) => return,
            Err(now) => answered = now,
        }
    }
}

fn send_to_survivors() {
    loop {
        signal_orphaned_groups();
        // Children with something to report when they got a new parent.
        while let Some((child, told)) =
            crate::process::with_process_manager(|manager| manager.take_adopted()).flatten()
        {
            crate::task::process_task::wake_group_parent(told, child);
        }
        // The end of a PID namespace's first process ends the others, and it is waited for
        // once they have been reaped.
        while let Some(pids) = crate::process::with_process_manager(|manager| manager.take_namespace_end()).flatten() {
            let member = |p: &crate::process::Process| !p.is_terminated() && p.pid_ns.is_within(&pids);
            let _ = send_signal_to_each(member, SIGKILL, &Sender::Kernel, SigInfo::kernel().into());
        }
        while let Some((first, told)) =
            crate::process::with_process_manager(|manager| manager.take_namespace_ended()).flatten()
        {
            crate::task::process_task::wake_group_parent(told, first);
        }
        // One that a tracer kept may have been the last of a namespace.
        if super::ptrace::release_one() {
            continue;
        }
        // PR_SET_PDEATHSIG(2const): si_pid is the parent that ended.
        let Some((pid, (sig, process, user))) =
            crate::process::with_process_manager(|manager| manager.take_parent_death()).flatten()
        else {
            break;
        };
        let _ = send_signal_to_process(pid, sig, &Sender::Kernel, Origin::From { code: SI_USER, process, user, word: 0 });
    }
}

/// Send SIGHUP and SIGCONT to each process group an exit marked as orphaned
/// (`ProcessManager::mark_groups_orphaned_by_exit`), one group per
/// PROCESS_MANAGER hold, with no list built (E1-13b). A group another exit
/// marked meanwhile is signalled here too, and that exit's own pass finds it
/// taken; each marked group is signalled once. Must be called with no
/// process-manager lock held.
fn signal_orphaned_groups() {
    while let Some(pgid) = crate::process::with_process_manager(|manager| manager.take_orphaned_group()).flatten() {
        signal_orphaned_group(pgid);
    }
}

/// Send `sig` from the kernel to every member of process group `pgid`, as a
/// terminal does for its job-control and hangup signals: no permission check,
/// and SI_KERNEL in the siginfo. A stop signal is discarded for an orphaned
/// group, as kill() takes it. Must be called with no process-manager lock held.
pub(crate) fn signal_pgrp_from_kernel(pgid: ProcessId, sig: u32) {
    let _ = send_signal_to_process_group(pgid, sig, &Sender::Kernel, SigInfo::kernel().into());
}

/// Send `sig` from the kernel to process `pid`, with no permission check and
/// SI_KERNEL in the siginfo. Must be called with no process-manager lock held.
pub(crate) fn signal_process_from_kernel(pid: ProcessId, sig: u32) {
    let _ = send_signal_to_process(pid, sig, &Sender::Kernel, SigInfo::kernel().into());
}

/// The user whose permission a signal needs: a sender's, or, for each signal to a socket's
/// owner, that of whoever set the owner, as it was then (POSIX fcntl).
#[derive(Clone)]
pub struct Setter {
    uid: Kuid,
    euid: Kuid,
    /// Its capabilities, and the user namespace that they count in.
    effective: u64,
    user_ns: UserNs,
}

impl Setter {
    fn of(cred: &ProcessCredentials) -> Self {
        let effective = cred.capabilities.effective();
        Self { uid: cred.uid, euid: cred.euid, effective, user_ns: cred.user_ns.clone() }
    }

    /// The kernel's own user, for a thread without a process.
    fn root() -> Self {
        let effective = crate::process::capability::Capabilities::ROOT.effective();
        Self { uid: Kuid::ROOT, euid: Kuid::ROOT, effective, user_ns: UserNs::FIRST }
    }

    /// POSIX kill's rule about a target with real user ID `uid` and saved
    /// set-user-ID `suid`, in the user namespace `user_ns`.
    fn may_signal(&self, uid: Kuid, suid: Kuid, user_ns: &UserNs) -> bool {
        let holder = Holder { ns: &self.user_ns, euid: self.euid, effective: self.effective };
        holds_over(holder, crate::process::capability::KILL, Over::Owner(user_ns))
            || [self.uid, self.euid].iter().any(|&id| id == uid || id == suid)
    }

    /// The calling thread's process. PROCESS_MANAGER is not held.
    pub(crate) fn current() -> Setter {
        match current_sender() {
            Sender::Process { user, .. } => user,
            _ => Setter::root(),
        }
    }
}

fn send_signal_to_owner(target: Target, sig: u32, sender: &Sender) -> SyscallResult {
    match target {
        Target::Process(id) => send_signal_to_process(id, sig, sender, SigInfo::kernel().into()),
        Target::Group(id) => send_signal_to_process_group(id, sig, sender, SigInfo::kernel().into()),
    }
}

/// ESRCH when no process or process group has the ID in `target`. Must be
/// called with no process-manager lock held.
pub(crate) fn owner_exists(target: Target) -> Result<(), i32> {
    match send_signal_to_owner(target, 0, &Sender::Kernel) {
        SyscallResult::Ok(_) => Ok(()),
        SyscallResult::Err(_) => Err(ESRCH),
    }
}

/// Send `sig` to a socket's owner, as far as `setter` may signal it. Must be
/// called with no process-manager lock held.
pub(crate) fn signal_owner(target: Target, setter: Setter, sig: u32) {
    let _ = send_signal_to_owner(target, sig, &Sender::OwnerSetter(setter));
}

/// Who sends a signal: a process, whose permission to signal each target is
/// checked and whose identity the siginfo reports, or the kernel.
enum Sender {
    /// `row` is the calling thread's own row, `tgid` its process.
    Process { row: u64, tgid: u64, user: Setter, sid: ProcessId },
    Kernel,
    /// The kernel, for the program image `exec_id` names: a target that has
    /// exec'd since is not signalled. The check runs under PROCESS_MANAGER,
    /// which exec holds while it changes the image.
    KernelToImage(u64),
    /// The kernel, with the permission of whoever set a socket's owner.
    OwnerSetter(Setter),
}

impl Sender {
    fn row(&self) -> Option<u64> {
        match *self {
            Sender::Process { row, .. } => Some(row),
            Sender::Kernel | Sender::KernelToImage(_) | Sender::OwnerSetter(_) => None,
        }
    }

    /// Whether this sender may send `sig` to `target` (POSIX kill): a
    /// sender with CAP_KILL may signal any process; another needs its real or
    /// effective user ID to match the target's real or saved set-user-ID,
    /// except that SIGCONT may go to any process in its session. Signal 0
    /// checks the same permission.
    fn may_signal(&self, target: &crate::process::Process, sig: u32) -> bool {
        let may = |user: &Setter| user.may_signal(target.cred.uid, target.cred.suid, &target.cred.user_ns);
        match self {
            Sender::Kernel => true,
            Sender::KernelToImage(exec_id) => target.exec_id == *exec_id,
            Sender::Process { user, sid, .. } => may(user) || (sig == SIGCONT && *sid == target.sid),
            Sender::OwnerSetter(user) => may(user),
        }
    }

    /// The siginfo of a signal this sender sends with `code`: its PID and
    /// real user ID, or SI_KERNEL from the kernel.
    fn info(&self, code: i32) -> Origin {
        match self {
            Sender::Process { tgid, user, .. } => {
                Origin::From { code, process: ProcessId::new(*tgid), user: user.uid, word: 0 }
            }
            Sender::Kernel | Sender::KernelToImage(_) | Sender::OwnerSetter(_) => SigInfo::kernel().into(),
        }
    }
}

/// The calling thread's process as a signal sender.
fn current_sender() -> Sender {
    #[cfg(target_arch = "x86_64")]
    if let Some(sender) = current_sender_lockless() {
        return sender;
    }
    let Some(tid) = crate::task::scheduler::current_thread_id() else {
        return Sender::Kernel;
    };
    let manager_guard = manager();
    manager_guard
        .as_ref()
        .and_then(|manager| manager.find_process_by_thread(tid))
        .map(|(pid, process)| Sender::Process {
            row: pid.as_u64(),
            tgid: process.thread_group_id.unwrap_or(pid.as_u64()),
            user: Setter::of(&process.cred),
            sid: process.sid,
        })
        .unwrap_or(Sender::Kernel)
}

/// x86_64: the calling thread's process as a signal sender, from the identity
/// its row publishes (`Process::publish_identity`), without PROCESS_MANAGER
/// (#1650). None while it is unpublished.
#[cfg(target_arch = "x86_64")]
fn current_sender_lockless() -> Option<Sender> {
    let thread = crate::per_cpu::current_thread()?;
    let row = thread.owner_pid?;
    let identity = thread.signals.mirror.identity()?;
    Some(Sender::Process {
        row,
        tgid: identity.tgid as u64,
        user: Setter {
            uid: Kuid::stored(identity.uid),
            euid: Kuid::stored(identity.euid),
            effective: identity.capabilities,
            user_ns: UserNs::FIRST,
        },
        sid: ProcessId::new(identity.sid as u64),
    })
}

/// x86_64: `send_signal` without PROCESS_MANAGER (#1650), for a standard
/// signal a process sends to a live process or thread with kill or tgkill's
/// siginfo, other than SIGKILL, SIGCONT and the stop signals, which act on
/// the whole process. The target's identity and the recipients' masks and
/// dispositions are read from what their rows publish, and the signal is
/// generated into the recipient's `ThreadSignals::sent`, which its next
/// signal check folds into its row. None when the process-manager path is
/// needed: another kind of signal or sender, a target the thread index does
/// not hold live, an identity or a disposition not readable without the lock.
#[cfg(target_arch = "x86_64")]
fn send_signal_lockless(target: ProcessId, sig: u32, sender: &Sender, info: &Origin, to: Recipient) -> Option<SyscallResult> {
    use core::sync::atomic::Ordering;
    let Sender::Process { user, .. } = sender else {
        return None;
    };
    // From one process of the first namespaces to another, whose numbers are the
    // kernel's: another's row publishes no identity.
    let Origin::From { code, process, user: from, word: 0 } = *info else {
        return None;
    };
    let bit = sig_mask(sig);
    if sig == 0
        || !is_valid_signal(sig)
        || crate::signal::types::is_realtime(sig)
        || sig == SIGKILL
        || sig == SIGCONT
        || bit & STOP_SIGNALS != 0
        || (code != SI_USER && code != SI_TKILL)
        || !user.user_ns.is_first()
        || !current_pid_ns().is_first()
    {
        return None;
    }
    let tid = crate::task::scheduler::row_thread(target.as_u64())?;
    let (_, signals) = crate::task::scheduler::thread_signals(tid)?;
    let identity = signals.mirror.identity()?;
    // `Sender::may_signal`; SIGCONT, the session exception, takes the other path.
    if !user.may_signal(Kuid::stored(identity.uid), Kuid::stored(identity.suid), &UserNs::FIRST) {
        return Some(SyscallResult::Err(EPERM as u64));
    }
    let accepts = |signals: &crate::signal::ThreadSignals| signals.accepts() & bit != 0;
    // A thread that waits to be told of the signal is woken besides the one that
    // takes it, which the process-manager path does.
    let told = || {
        to == Recipient::Process
            && crate::signal::types::any_waits_to_be_told()
            && crate::task::scheduler::find_group_signals(tid, |_, member| member.told() & bit != 0).is_some()
    };
    let (recipient, signals, fallback) = match to {
        Recipient::Thread => (tid, signals, false),
        Recipient::Process => crate::task::scheduler::find_group_signals(tid, |_, member| accepts(member))
            .map_or((tid, signals, true), |(member, signals)| (member, signals, false)),
    };
    if to == Recipient::Process && signals.exec_victim.load(Ordering::Acquire) {
        return None;
    }
    // One that another row keeps for the process may stand for this one, too.
    if told() || to == Recipient::Process && !siblings_hold_none_of(recipient, bit) {
        return None;
    }
    // Read before the dispositions: an unchanged count after the post shows
    // that no ignore was installed, and the signal discarded, meanwhile.
    let generation = signals.mirror.generation()?;
    // Discarded at generation when ignored, unless it is blocked
    // (`SignalState::discards`).
    if signals.mirror.ignored() & bit != 0 && signals.blocked.load(Ordering::Relaxed) & bit == 0 {
        return Some(SyscallResult::Ok(0));
    }
    // One is pending already. The row knows whether it was sent to the same of the
    // thread and the process, and so stands for this one.
    if !signals.post_sent(sig, process.as_u64() as u32, from.number(), to == Recipient::Thread) {
        return None;
    }
    // What the choice and the discard check read may have changed before the
    // post was visible: a sibling's sigaction installed ignore, whose discard
    // missed this signal, or, when no thread accepted it, another thread
    // registered a wait for it and found nothing pending (`sys_sigtimedwait`,
    // and `ThreadSignals::wait_to_be_told`, whose registration is ordered against
    // this post by the same kind of fence). Then the signal is taken back, if it is still there, and the
    // process-manager path, which serializes with both, generates it.
    core::sync::atomic::fence(Ordering::SeqCst);
    if to == Recipient::Process && signals.exec_victim.load(Ordering::Acquire) {
        // If exec already drained our post it preserved the signal. Otherwise
        // withdraw it and let PM select the survivor, even if it blocks sig.
        if signals.take_sent(sig).is_some() {
            return None;
        }
        return Some(SyscallResult::Ok(0));
    }
    if (signals.mirror.generation() != Some(generation)
        || told()
        || (fallback
            && crate::task::scheduler::find_group_signals(tid, |member, other| {
                member != recipient && accepts(other)
            })
            .is_some()))
        && signals.take_sent(sig).is_some()
    {
        return None;
    }
    // A stopped process runs nothing until SIGCONT; otherwise the recipient
    // is woken when the signal interrupts it or it waits for it.
    if !signals.mirror.job_stopped()
        && (signals.mirror.interrupting(&signals)
            || (signals.wait_set.load(Ordering::Acquire) | signals.told()) & bit != 0)
    {
        crate::task::scheduler::wake_for_signal(recipient, true);
    }
    Some(SyscallResult::Ok(0))
}

/// Which thread of its target's thread group a signal is for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Recipient {
    /// The process: any of its threads that accepts the signal.
    Process,
    /// The target row's own thread (tkill, tgkill).
    Thread,
}

/// Send a signal to a specific process
/// What RLIMIT_SIGPENDING bounds for real user `uid`: the realtime signal
/// instances queued for its processes, and the POSIX timers they hold, each
/// of which stands for the one signal it may have pending, as Linux charges a
/// timer's preallocated signal to its creator. Every row is counted, exited
/// ones included, and a thread group's timers once, at its leader.
pub(crate) fn sigpending_charged(manager: &crate::process::ProcessManager, uid: Kuid) -> u64 {
    manager
        .iter_processes()
        .filter(|(_, p)| p.cred.uid == uid)
        .map(|(pid, p)| {
            let leader = p.thread_group_id.map_or(true, |group| group == pid.as_u64());
            let timers = if leader { p.itimers.posix.count() } else { 0 };
            (p.signals.queued_count() + timers) as u64
        })
        .sum()
}

fn send_signal_to_process(target_pid: ProcessId, sig: u32, sender: &Sender, info: Origin) -> SyscallResult {
    send_signal(target_pid, sig, sender, info, Recipient::Process)
}

/// Send `sig` with `info` from the kernel to process `pid`, if it still runs
/// the program image `exec_id` names (`Process::exec_id`): no permission
/// check, as for any signal the kernel raises, and EPERM for a process that
/// has exec'd since. Takes PROCESS_MANAGER and the scheduler, so the caller
/// holds neither and no IPC lock.
pub(crate) fn send_kernel_signal(pid: ProcessId, sig: u32, info: Origin, exec_id: u64) -> Result<(), u64> {
    match send_signal(pid, sig, &Sender::KernelToImage(exec_id), info, Recipient::Process) {
        SyscallResult::Ok(_) => Ok(()),
        SyscallResult::Err(e) => Err(e),
    }
}

/// Send `sig` with `info` to the process `target` is a row of, or to that
/// row's thread. Signal 0 only checks that the target exists and that the
/// sender may signal it.
fn send_signal(target: ProcessId, sig: u32, sender: &Sender, info: Origin, to: Recipient) -> SyscallResult {
    #[cfg(target_arch = "x86_64")]
    if let Some(result) = send_signal_lockless(target, sig, sender, &info, to) {
        return result;
    }
    let caller_tid = crate::task::scheduler::current_thread_id();
    let mut manager_guard = manager();

    if let Some(ref mut manager) = *manager_guard {
        let (group, target) = match manager.get_process(target) {
            None => return SyscallResult::Err(ESRCH as u64),
            Some(process) if !sender.may_signal(process, sig) => {
                return SyscallResult::Err(EPERM as u64)
            }
            Some(process) => {
                let group = process.thread_group_id.unwrap_or(target.as_u64());
                // A process whose first thread has exited runs on while
                // another of its threads does: the signal is for one of them.
                let live = if !process.is_terminated() {
                    Some(target)
                } else if to == Recipient::Process {
                    manager.group_rows(group).next().map(|row| row.id)
                } else {
                    None
                };
                match live {
                    // A zombie is still a process until it is reaped: the
                    // signal is accepted and has no effect.
                    None => return SyscallResult::Ok(0),
                    Some(_) if sig == 0 => return SyscallResult::Ok(0),
                    Some(live) => (group, live),
                }
            }
        };

        // pid_namespaces(7): the first process of a namespace has no handler for these two,
        // so they have an effect on it only from a namespace above.
        if matches!(sig, SIGKILL | SIGSTOP) && matches!(sender, Sender::Process { .. }) {
            let guarded = manager.get_process(target).is_some_and(|row| {
                !row.pid_ns.is_first()
                    && row.pid_ns.init() == Some(ProcessId::new(group))
                    && current_pid_ns().is_within(&row.pid_ns)
            });
            if guarded {
                return SyscallResult::Ok(0);
            }
        }

        // Process signals belong to the surviving row once exec has marked
        // its peers, even while the old leader remains inside a syscall.
        let target = if to == Recipient::Process || sig == SIGKILL {
            match manager.get_process(target) {
                Some(row) if row.killed_by_exec => manager
                    .group_rows(group)
                    .find(|row| !row.killed_by_exec)
                    .map_or(target, |row| row.id),
                _ => target,
            }
        } else {
            target
        };

        // SIGKILL cannot be caught or blocked, and ends every thread of the
        // process, whichever of them its sender named. The target is claimed
        // here, in the acquisition that checked it (for
        // `Sender::KernelToImage`, its program image), before the lock is
        // released for the kill. A claimed target enters no syscall, so no
        // exec can commit before it dies; a target the claim is refused for,
        // inside a syscall that may be an exec, keeps SIGKILL pending, as a
        // signal generated before an exec stays pending across it. Publishing
        // here and claiming only after the release let the target take
        // SIGKILL itself at an interrupt return in between (#1414).
        if sig == SIGKILL {
            let claimed = claim_kill_locked(manager, target, -(SIGKILL as i32));
            drop(manager_guard);
            crate::signal::delivery::terminate_thread_group_peers(target, -(SIGKILL as i32));
            kill_process_now(target, -(SIGKILL as i32), Some(claimed));
            return SyscallResult::Ok(0);
        }

        if sig == SIGCONT {
            // SIGCONT continues a stopped process even when it is ignored or
            // blocked; it is then queued when caught, and discarded otherwise.
            crate::signal::delivery::continue_thread_group_locked(manager, target);
        } else if sig_mask(sig) & STOP_SIGNALS != 0
            && crate::signal::delivery::generate_stop_locked(manager, target, sig, caller_tid)
        {
            // The stop was taken, or discarded for an orphaned process group.
            return SyscallResult::Ok(0);
        }

        let recipient = match to {
            Recipient::Thread => target,
            Recipient::Process => manager.signal_recipient(target, sig),
        };
        let told = if to == Recipient::Process {
            manager.gather_process_signal(recipient, sig);
            manager.signal_told(target, sig)
        } else {
            None
        };

        let Some(process) = manager.get_process(recipient) else {
            return SyscallResult::Err(ESRCH as u64);
        };
        // Realtime instances are charged to the real user of the process
        // they are queued for, against its RLIMIT_SIGPENDING. Every row is
        // counted, exited ones included, so no queue escapes the bound. An
        // ignored signal is discarded at generation, before the limit
        // applies; the wakeups below still run for what is already pending.
        let at_limit = crate::signal::types::is_realtime(sig)
            && !process.signals.discards(sig)
            && {
            let limit = process.limits.get(crate::process::limits::SIGPENDING).soft;
            sigpending_charged(manager, process.cred.uid) >= limit
        };

        if let Some(process) = manager.get_process_mut(recipient) {
            // What was sent before this without the lock is pending before it.
            process.signals.collect_sent_signals();
            let info = info.read_by(process);
            let process_directed = to == Recipient::Process;
            if at_limit || !process.signals.try_generate(sig, info, process_directed) {
                // sigqueue(3), rt_sigqueueinfo(2), and tgkill(2) fail with
                // EAGAIN. kill has no such error, and getrlimit(2) says it can
                // queue one instance of a signal whatever the limit is. The
                // kernel has nobody to tell. The signal of either becomes
                // pending without an instance of its own.
                if sender.row().is_some() && info.code != SI_USER {
                    return SyscallResult::Err(EAGAIN as u64);
                }
                process.signals.pend_unqueued(sig, info, process_directed);
            }

            // A stopped process runs nothing until SIGCONT; what is pending
            // waits for it. Every other wakeup below requires a pending,
            // unblocked, non-ignored disposition.
            let waits_for = process.signals.thread.wait_set.load(core::sync::atomic::Ordering::Acquire)
                | process.signals.thread.told();
            let recipient_wakes =
                process.signals.has_deliverable_signals() || waits_for & process.signals.pending() & sig_mask(sig) != 0;
            if process.held_by_stop() || !recipient_wakes && told.is_none() {
                return SyscallResult::Ok(0);
            }
            log::debug!(
                "Signal {} ({}) queued for process {}",
                sig,
                signal_name(sig),
                target.as_u64()
            );

            // Wake up process if blocked (so it can receive the signal)
            if recipient_wakes && matches!(process.state, crate::process::ProcessState::Blocked) {
                process.set_ready();
                crate::task::scheduler::set_resched_wanted();
            }

            // Also wake up the thread if it's blocked on a signal (pause() syscall),
            // and the one that is to be told of it. We need the thread ID from the
            // process's main thread.
            let taker = process.main_thread.as_ref().filter(|_| recipient_wakes).map(|thread| thread.id);
            // Release the manager lock before acquiring the scheduler lock
            // to avoid deadlock
            drop(manager_guard);
            for thread_id in taker.into_iter().chain(told.filter(|&told| Some(told) != taker)) {
                crate::task::scheduler::wake_for_signal(thread_id, true);
            }
            SyscallResult::Ok(0)
        } else {
            SyscallResult::Err(3) // ESRCH - No such process
        }
    } else {
        log::error!("sys_kill: process manager not initialized");
        SyscallResult::Err(3) // ESRCH
    }
}

/// reboot(2) in a created PID namespace: its first process ends as if `sig` had killed it.
pub(crate) fn end_namespace(pids: &crate::process::pid_ns::PidNs, sig: u32) {
    let status = -(sig as i32);
    let claimed = {
        let mut guard = manager();
        guard.as_mut().and_then(|manager| {
            let first = pids.init()?;
            let live = manager.group_rows(first.as_u64()).next()?.id;
            Some((live, claim_kill_locked(manager, live, status)))
        })
    };
    if let Some((first, claimed)) = claimed {
        crate::signal::delivery::terminate_thread_group_peers(first, status);
        kill_process_now(first, status, Some(claimed));
    }
}

/// Send a signal to all processes in the caller's process group
///
/// This implements kill(0, sig) - sends the signal to all processes
/// that belong to the same process group as the calling process.
fn send_signal_to_caller_process_group(sig: u32, sender: &Sender, info: Origin) -> SyscallResult {
    // x86_64: the caller's process group from the identity its row publishes,
    // without PROCESS_MANAGER (#1650).
    #[cfg(target_arch = "x86_64")]
    if let Some(identity) = crate::per_cpu::current_thread().and_then(|thread| thread.signals.mirror.identity()) {
        return send_signal_to_process_group(ProcessId::new(identity.pgid as u64), sig, sender, info);
    }
    let Some(current_thread_id) = crate::task::scheduler::current_thread_id() else {
        return SyscallResult::Err(ESRCH as u64);
    };
    let caller_pgid = {
        let manager_guard = manager();
        match manager_guard
            .as_ref()
            .and_then(|manager| manager.find_process_by_thread(current_thread_id))
        {
            Some((_, caller)) => caller.pgid,
            None => return SyscallResult::Err(ESRCH as u64),
        }
    };
    send_signal_to_process_group(caller_pgid, sig, sender, info)
}

/// Send a signal to all processes in a specific process group
///
/// This implements kill(-pgid, sig). A zombie is a member until it is reaped.
///
/// # Returns
/// * 0 if the signal was sent to at least one process
/// * -EPERM (1) if the sender may signal no member
/// * -ESRCH (3) if no process is in the group
fn send_signal_to_process_group(pgid: ProcessId, sig: u32, sender: &Sender, info: Origin) -> SyscallResult {
    #[cfg(target_arch = "x86_64")]
    if let Some(result) = send_signal_to_group_lockless(pgid, sig, sender, info) {
        return result;
    }
    send_signal_to_each(|p| p.pgid == pgid, sig, sender, info)
}

/// x86_64: `send_signal_to_process_group` without PROCESS_MANAGER (#1650):
/// the group's processes from the identities their live rows publish, each
/// sent the signal once, through its leader's row when that is live, and as
/// `send_signal_lockless` sends it, or under the lock where that declines.
/// None, sending nothing, when the signal or the sender needs the
/// process-manager path, or no live process is in the group: zombies are
/// members too, and only the process table knows them.
#[cfg(target_arch = "x86_64")]
fn send_signal_to_group_lockless(pgid: ProcessId, sig: u32, sender: &Sender, info: Origin) -> Option<SyscallResult> {
    let bit = sig_mask(sig);
    if sig == 0
        || !is_valid_signal(sig)
        || crate::signal::types::is_realtime(sig)
        || sig == SIGKILL
        || sig == SIGCONT
        || bit & STOP_SIGNALS != 0
        || !matches!(sender, Sender::Process { .. })
    {
        return None;
    }
    // One row per process: the leader's when it is live, else the lowest.
    let mut targets: alloc::vec::Vec<(u32, u64)> = alloc::vec::Vec::new();
    // A refused list or target sends through the process-manager path, as
    // any other case this path does not settle does (E1-13).
    for (_, row, signals) in crate::task::scheduler::live_signals()? {
        if row == 0 {
            // A kernel thread: no process.
            continue;
        }
        let Some(identity) = signals.mirror.identity() else {
            return None;
        };
        if identity.pgid as u64 != pgid.as_u64() {
            continue;
        }
        match targets.iter_mut().find(|(tgid, _)| *tgid == identity.tgid) {
            Some(target) => {
                if row == identity.tgid as u64 || (target.1 != identity.tgid as u64 && row < target.1) {
                    target.1 = row;
                }
            }
            None => {
                targets.try_reserve(1).ok()?;
                targets.push((identity.tgid, row));
            }
        }
    }
    if targets.is_empty() {
        return None;
    }
    targets.sort_unstable();
    let (mut sent, mut refused) = (false, false);
    for (_, row) in targets {
        let pid = ProcessId::new(row);
        let result = send_signal_lockless(pid, sig, sender, &info, Recipient::Process)
            .unwrap_or_else(|| send_signal_to_process(pid, sig, sender, info));
        match result {
            SyscallResult::Ok(_) => sent = true,
            SyscallResult::Err(e) => refused |= e == EPERM as u64,
        }
    }
    Some(if sent {
        SyscallResult::Ok(0)
    } else if refused {
        SyscallResult::Err(EPERM as u64)
    } else {
        SyscallResult::Err(ESRCH as u64)
    })
}

/// Send a signal to all processes the caller can signal (except the designated init)
///
/// This implements kill(-1, sig): every live process the sender may signal,
/// except the designated init process, if there is one, and the caller's own
/// (kill(2): on Linux it "does not signal the calling process").
fn send_signal_to_all_processes(sig: u32, sender: &Sender, info: Origin) -> SyscallResult {
    let designated_init = match manager().as_ref() {
        Some(manager) => manager.designated_init(),
        None => return SyscallResult::Err(ESRCH as u64),
    };
    // In a PID namespace of its own, those that it shows, but for its first.
    let pids = current_pid_ns();
    let init = if pids.is_first() { designated_init } else { pids.init() };
    let own = match sender {
        Sender::Process { tgid, .. } => Some(ProcessId::new(*tgid)),
        _ => None,
    };
    let sent = send_signal_to_each(
        |p| ![init, own].contains(&Some(p.thread_group())) && !p.is_terminated() && p.pid_ns.is_within(&pids),
        sig,
        sender,
        info,
    );
    match sent {
        // Linux says 0 where there are others and the caller may signal none of them.
        SyscallResult::Err(errno) if errno == EPERM as u64 => SyscallResult::Ok(0),
        sent => sent,
    }
}

/// The process after thread group `after` (in thread-group ID order) with a
/// row `member` selects, as (its thread-group ID, the row to signal): the
/// first such row, or a live one where that row has exited.
fn next_process_after(
    manager: &crate::process::ProcessManager,
    after: Option<u64>,
    member: &impl Fn(&crate::process::Process) -> bool,
) -> Option<(u64, ProcessId)> {
    let mut best: Option<(u64, ProcessId, bool)> = None;
    for (pid, p) in manager.iter_processes() {
        let group = p.thread_group_id.unwrap_or(pid.as_u64());
        if after.is_some_and(|after| group <= after) || !member(p) {
            continue;
        }
        let live = !p.is_terminated();
        let better = match best {
            None => true,
            Some((best_group, _, best_live)) => {
                group < best_group || (group == best_group && live && !best_live)
            }
        };
        if better {
            best = Some((group, pid, live));
        }
    }
    best.map(|(group, pid, _)| (group, pid))
}

/// Send to each process with a row `member` selects, once however many
/// threads it has: success if any was sent the signal, else EPERM if the
/// sender may signal none of them, else ESRCH (POSIX kill).
///
/// The processes are visited in thread-group ID order, each found afresh
/// under the process manager, which is released to signal it: nothing is
/// allocated, so a group signal (a terminal's SIGINT or SIGHUP among them)
/// cannot fail or be dropped for want of memory.
fn send_signal_to_each(
    member: impl Fn(&crate::process::Process) -> bool,
    sig: u32,
    sender: &Sender,
    info: Origin,
) -> SyscallResult {
    let mut sent = false;
    let mut refused = false;
    let mut cursor = None;
    let mut found_again = None;
    loop {
        let next = match manager().as_ref() {
            Some(manager) => next_process_after(manager, cursor, &member),
            None => None,
        };
        let Some((group, pid)) = next else { break };
        match send_signal_to_process(pid, sig, sender, info) {
            SyscallResult::Ok(_) => sent = true,
            // The row left `pid` after it was found: an exec by a thread
            // other than the leader moves its row to the thread group ID
            // (`exec_take_over_group`). Find the group once more, so the
            // process is signalled under its new row.
            SyscallResult::Err(e) if e == ESRCH as u64 && found_again != Some(group) => {
                found_again = Some(group);
                continue;
            }
            SyscallResult::Err(e) => refused |= e == EPERM as u64,
        }
        cursor = Some(group);
    }
    if sent {
        SyscallResult::Ok(0)
    } else if refused {
        SyscallResult::Err(EPERM as u64)
    } else {
        SyscallResult::Err(ESRCH as u64)
    }
}

/// Where a handler without SA_RESTORER returns to: a page of the caller's with
/// `SIGNAL_TRAMPOLINE`, made the first time that one is set. An ARM64 C library
/// names no restorer, and its threads' stacks and its alternate stacks hold no
/// code. The page is the kernel's to give, as a program's first stack is, so
/// RLIMIT_AS and RLIMIT_DATA do not refuse it. ENOMEM without memory for it.
#[cfg(target_arch = "aarch64")]
fn signal_return() -> Result<u64, u64> {
    use crate::signal::trampoline::{SIGNAL_TRAMPOLINE, SIGNAL_TRAMPOLINE_SIZE};
    const OUT_OF_MEMORY: u64 = super::ErrorCode::OutOfMemory as u64;
    let space = crate::memory::address_space::current().ok_or(ESRCH as u64)?;
    let made = space.change_current().mapping.signal_return;
    if made != 0 {
        return Ok(made);
    }
    let frame = super::memory_common::allocate_zeroed_frames(1).and_then(|mut frames| frames.pop()).ok_or(OUT_OF_MEMORY)?;
    let bytes = (crate::memory::physical_memory_offset().as_u64() + frame.start_address().as_u64()) as *mut u8;
    // SAFETY: the direct map of a new frame, which nobody else has.
    unsafe { core::ptr::copy_nonoverlapping(SIGNAL_TRAMPOLINE.as_ptr(), bytes, SIGNAL_TRAMPOLINE_SIZE) };
    crate::memory::anon_map::sync_for_execution([frame]);
    let mapped = map_signal_return(&mut space.change_current(), frame);
    if mapped.is_none_or(|(_, taken)| !taken) {
        crate::memory::frame_allocator::deallocate_frame(frame);
    }
    mapped.map(|(page, _)| page).ok_or(OUT_OF_MEMORY)
}

/// Map `frame` as `space`'s page for `signal_return`: its address, and whether
/// the frame was taken, which it is not when another thread's was first.
#[cfg(target_arch = "aarch64")]
fn map_signal_return(
    space: &mut crate::memory::address_space::SpaceMut<'_>,
    frame: crate::memory::arch_stub::PhysFrame,
) -> Option<(u64, bool)> {
    use super::memory_common::{place_below_hint, release_placement, PAGE_SIZE};
    use crate::memory::arch_stub::{Page, VirtAddr};
    use crate::memory::vma::{MmapFlags, Protection, RangeEnd, Vma};
    if space.mapping.signal_return != 0 {
        return Some((space.mapping.signal_return, false));
    }
    space.mapping.vmas.try_reserve(1).ok()?;
    let start = place_below_hint(space, PAGE_SIZE)?;
    let end = start + PAGE_SIZE;
    // Published below, under the same lock.
    release_placement(space, start, end);
    let prot = Protection::from_bits_truncate(Protection::READ.bits() | Protection::EXEC.bits());
    let flags = MmapFlags::from_bits_truncate(MmapFlags::PRIVATE.bits() | MmapFlags::ANONYMOUS.bits());
    let table = space.tables.table.as_deref_mut()?;
    table.map_page(Page::containing_address(VirtAddr::new(start)), frame, crate::memory::anon_map::page_flags(prot)).ok()?;
    space.push_vma(Vma::new(VirtAddr::new(start), RangeEnd::new(end), prot, flags));
    space.mapping.signal_return = start;
    Some((start, true))
}

/// rt_sigaction(sig, act, oldact, sigsetsize) - Set signal handler
///
/// # Arguments
/// * `sig` - Signal number (1-64, cannot be SIGKILL or SIGSTOP)
/// * `new_act` - Pointer to new SignalAction, or 0 to query current
/// * `old_act` - Pointer to store old SignalAction, or 0 to not store
/// * `sigsetsize` - Size of signal set (must be 8)
///
/// # Returns
/// * 0 on success
/// * -EINVAL (22) for invalid arguments
/// * -ESRCH (3) if current process not found
pub fn sys_sigaction(sig: i32, new_act: u64, old_act: u64, sigsetsize: u64) -> SyscallResult {
    let sig = sig as u32;

    // Validate signal number
    // SIGKILL's and SIGSTOP's action can be queried (SIG_DFL) but not changed
    if !is_valid_signal(sig) || (new_act != 0 && !is_catchable(sig)) {
        return SyscallResult::Err(22); // EINVAL
    }

    // sigsetsize must be 8 (size of u64 bitmask)
    if sigsetsize != 8 {
        log::warn!(
            "sys_sigaction: invalid sigsetsize {} (expected 8)",
            sigsetsize
        );
        return SyscallResult::Err(22); // EINVAL
    }

    // Get current process
    let current_thread_id = match crate::task::scheduler::current_thread_id() {
        Some(id) => id,
        None => {
            log::error!("sys_sigaction: no current thread");
            return SyscallResult::Err(3); // ESRCH
        }
    };

    let sanitized_action = if new_act != 0 {
        let ptr = new_act as *const SignalAction;
        let new_action = match copy_from_user(ptr) {
            Ok(action) => action,
            Err(errno) => return SyscallResult::Err(errno),
        };

        Some(SignalAction {
            handler: new_action.handler,
            flags: new_action.flags,
            restorer: match new_action.handler {
                #[cfg(target_arch = "aarch64")]
                2.. if new_action.flags & SA_RESTORER == 0 => match signal_return() {
                    Ok(page) => page,
                    Err(errno) => return SyscallResult::Err(errno),
                },
                _ => new_action.restorer,
            },
            mask: new_action.mask & !UNCATCHABLE_SIGNALS,
        })
    } else {
        None
    };

    if old_act != 0 {
        let old_action = {
            let manager_guard = manager();
            let manager = match manager_guard.as_ref() {
                Some(m) => m,
                None => {
                    log::error!("sys_sigaction: process manager not initialized");
                    return SyscallResult::Err(3); // ESRCH
                }
            };

            let (_, process) = match manager.find_process_by_thread(current_thread_id) {
                Some(p) => p,
                None => {
                    log::error!(
                        "sys_sigaction: process not found for thread {}",
                        current_thread_id
                    );
                    return SyscallResult::Err(3); // ESRCH
                }
            };

            *process.signals.get_handler(sig)
        };

        let ptr = old_act as *mut SignalAction;
        if let Err(errno) = copy_to_user(ptr, &old_action) {
            return SyscallResult::Err(errno);
        }
    }

    if let Some(sanitized_action) = sanitized_action {
        let mut manager_guard = manager();
        let manager = match manager_guard.as_mut() {
            Some(m) => m,
            None => {
                log::error!("sys_sigaction: process manager not initialized");
                return SyscallResult::Err(3); // ESRCH
            }
        };

        let pid = match manager.find_process_by_thread(current_thread_id) {
            Some((pid, _)) => pid,
            None => {
                log::error!(
                    "sys_sigaction: process not found for thread {}",
                    current_thread_id
                );
                return SyscallResult::Err(3); // ESRCH
            }
        };

        // Dispositions belong to the process, so every thread of the group
        // sees the change (each thread is its own row here), and so does a
        // process that shares them.
        manager.for_each_handler_row_mut(pid, |process| {
            process.signals.set_handler(sig, sanitized_action);
        });
        log::debug!(
            "Signal {} ({}) handler set to {:#x} for process {} (thread {})",
            sig,
            signal_name(sig),
            sanitized_action.handler,
            pid.as_u64(),
            current_thread_id
        );
    }

    SyscallResult::Ok(0)
}

/// rt_sigprocmask(how, set, oldset, sigsetsize) - Block/unblock signals
///
/// # Arguments
/// * `how` - SIG_BLOCK (0), SIG_UNBLOCK (1), or SIG_SETMASK (2)
/// * `new_set` - Pointer to u64 signal mask, or 0 to not change
/// * `old_set` - Pointer to store old mask, or 0 to not store
/// * `sigsetsize` - Size of signal set (must be 8)
///
/// # Returns
/// * 0 on success
/// * -EINVAL (22) for invalid arguments
/// * -ESRCH (3) if current process not found
pub fn sys_sigprocmask(how: i32, new_set: u64, old_set: u64, sigsetsize: u64) -> SyscallResult {
    // sigsetsize must be 8
    if sigsetsize != 8 {
        log::warn!(
            "sys_sigprocmask: invalid sigsetsize {} (expected 8)",
            sigsetsize
        );
        return SyscallResult::Err(22); // EINVAL
    }

    // Validate 'how' parameter
    if new_set != 0 && how != SIG_BLOCK && how != SIG_UNBLOCK && how != SIG_SETMASK {
        log::warn!("sys_sigprocmask: invalid 'how' value {}", how);
        return SyscallResult::Err(22); // EINVAL
    }

    // Get current process
    let current_thread_id = match crate::task::scheduler::current_thread_id() {
        Some(id) => id,
        None => {
            log::error!("sys_sigprocmask: no current thread");
            return SyscallResult::Err(3); // ESRCH
        }
    };

    let new_mask = if new_set != 0 {
        let ptr = new_set as *const u64;
        Some(match copy_from_user(ptr) {
            Ok(mask) => mask,
            Err(errno) => return SyscallResult::Err(errno),
        })
    } else {
        None
    };

    if old_set != 0 {
        let old_mask = {
            let manager_guard = manager();
            let manager = match manager_guard.as_ref() {
                Some(m) => m,
                None => {
                    log::error!("sys_sigprocmask: process manager not initialized");
                    return SyscallResult::Err(3); // ESRCH
                }
            };

            let (_, process) = match manager.find_process_by_thread(current_thread_id) {
                Some(p) => p,
                None => {
                    log::error!(
                        "sys_sigprocmask: process not found for thread {}",
                        current_thread_id
                    );
                    return SyscallResult::Err(3); // ESRCH
                }
            };

            process.signals.blocked()
        };

        let ptr = old_set as *mut u64;
        if let Err(errno) = copy_to_user(ptr, &old_mask) {
            return SyscallResult::Err(errno);
        }
    }

    if let Some(set) = new_mask {
        let mut manager_guard = manager();
        let manager = match manager_guard.as_mut() {
            Some(m) => m,
            None => {
                log::error!("sys_sigprocmask: process manager not initialized");
                return SyscallResult::Err(3); // ESRCH
            }
        };

        let (_, process) = match manager.find_process_by_thread_mut(current_thread_id) {
            Some(p) => p,
            None => {
                log::error!(
                    "sys_sigprocmask: process not found for thread {}",
                    current_thread_id
                );
                return SyscallResult::Err(3); // ESRCH
            }
        };

        match how {
            SIG_BLOCK => {
                process.signals.block_signals(set);
                log::debug!("Blocked signals: {:#x}", set);
            }
            SIG_UNBLOCK => {
                process.signals.unblock_signals(set);
                log::debug!("Unblocked signals: {:#x}", set);
            }
            SIG_SETMASK => {
                process.signals.set_blocked(set);
                log::debug!("Set signal mask to: {:#x}", set);
            }
            _ => unreachable!(), // Already validated above
        }
        manager.route_pending_signals_to(current_thread_id);
    }

    SyscallResult::Ok(0)
}

/// rt_sigpending() - Get pending signals
///
/// This syscall returns the set of signals that are pending for the calling thread
/// (signals that have been raised but are currently blocked).
///
/// # Arguments
/// * `set` - Pointer to sigset_t to store pending signals
/// * `sigsetsize` - Size of sigset_t (must be 8)
///
/// # Returns
/// * 0 on success
/// * -EFAULT if set pointer is invalid
/// * -EINVAL if sigsetsize is not 8
pub fn sys_sigpending(set: u64, sigsetsize: u64) -> SyscallResult {
    // Validate sigsetsize
    if sigsetsize != 8 {
        log::warn!("sigpending: invalid sigsetsize {} (expected 8)", sigsetsize);
        return SyscallResult::Err(22); // EINVAL
    }

    // Validate pointer
    if set == 0 {
        return SyscallResult::Err(14); // EFAULT
    }

    // Get current process
    let pending = {
        let thread_id = match crate::task::scheduler::current_thread_id() {
            Some(tid) => tid,
            None => {
                log::error!("sigpending: no current thread");
                return SyscallResult::Err(3); // ESRCH
            }
        };

        let manager_guard = crate::process::manager();
        if let Some(ref manager) = *manager_guard {
            if let Some((_, process)) = manager.find_process_by_thread(thread_id) {
                // Return all pending signals
                let group = process.thread_group_id.unwrap_or(process.id.as_u64());
                let group_pending = manager.group_rows(group)
                    .fold(0, |pending, p| pending | p.signals.process_pending);
                (process.signals.pending_set() | group_pending) & process.signals.blocked()
            } else {
                log::error!("sigpending: process not found for thread {}", thread_id);
                return SyscallResult::Err(3); // ESRCH
            }
        } else {
            log::error!("sigpending: process manager not initialized");
            return SyscallResult::Err(3); // ESRCH
        }
    };

    // Write pending signal set to userspace
    if let Err(errno) = copy_to_user(set as *mut u64, &pending) {
        return SyscallResult::Err(errno);
    }

    log::debug!("sigpending: pending signals = {:#x}", pending);
    SyscallResult::Ok(0)
}

/// rt_sigreturn() - Return from signal handler (legacy - use sys_sigreturn_with_frame)
#[allow(dead_code)]
pub fn sys_sigreturn() -> SyscallResult {
    log::warn!("sys_sigreturn called without frame access - use sys_sigreturn_with_frame");
    SyscallResult::Err(38) // ENOSYS
}

/// Publish before checking pending, with preemption disabled until both are
/// complete. Wakes may be stale or spurious; only signal eligibility ends a wait.
/// Resume the syscall's kernel frame, then deliver on its normal user return.
fn wait_for_signal(thread_id: u64) {
    loop {
        if super::check_signals_for_wait().is_some() {
            break;
        }
        crate::task::scheduler::with_current(|sched| {
            sched.block_current_for_signal();
        });
        let eligible = super::check_signals_for_wait().is_some();
        if eligible {
            break;
        }
        crate::per_cpu::preemption_release();
        crate::task::scheduler::yield_current();
        crate::arch_halt_while_blocked();
        crate::per_cpu::preemption_hold();
    }
    finish_signal_wait(thread_id);
}

fn finish_signal_wait(thread_id: u64) {
    // The calling thread: under the lock of the CPU that owns it, this one on
    // x86_64 (#1649).
    crate::task::scheduler::with_thread_mut(thread_id, |thread| {
        thread.blocked_in_syscall = false;
        thread.saved_userspace_context = None;
        thread.wake_time_ns = None;
        thread
            .signals
            .wait_set
            .store(0, core::sync::atomic::Ordering::Release);
        thread.set_running();
    });
}

#[cfg(target_arch = "x86_64")]
pub fn sys_pause_with_frame(_frame: &super::handler::SyscallFrame) -> SyscallResult {
    let Some(tid) = crate::task::scheduler::current_thread_id() else {
        return SyscallResult::Err(3);
    };
    wait_for_signal(tid);
    SyscallResult::Err(super::interrupted(Again::NoHandler, None))
}

#[cfg(target_arch = "x86_64")]
const USER_RFLAGS_MASK: u64 = 0x0000_0CD5;

/// RFLAGS bits that must always be set (IF = interrupts enabled) (x86_64)
#[cfg(target_arch = "x86_64")]
const REQUIRED_RFLAGS: u64 = 0x0000_0200;

/// `rflags` as user mode may have them.
#[cfg(target_arch = "x86_64")]
pub fn user_rflags(rflags: u64) -> u64 {
    rflags & USER_RFLAGS_MASK | REQUIRED_RFLAGS
}

/// rt_sigreturn() - Return from signal handler with frame access (x86_64)
///
/// This syscall is called by the restorer after a signal handler returns. It
/// restores the interrupted context from the `ucontext_t` of the signal frame
/// delivery pushed (`SignalFrame`, Linux's rt_sigframe), including any
/// changes the handler made to it: the general registers, RIP, RSP and the
/// arithmetic flags, the signal mask, and the FP/vector state from the
/// legacy or Intel standard image at `uc_mcontext.fpstate`. A null pointer
/// requests architectural defaults.
///
/// The handler's `ret` popped the frame's return address, so the frame
/// starts 8 bytes below the current RSP.
///
/// # Security
/// The restored context cannot leave user mode: RIP and RSP must be user
/// addresses, RFLAGS keeps only the bits user code may change, CS and SS are
/// not taken from the frame, and MXCSR bits the CPU does not implement are
/// cleared. A frame that cannot be read or fails these checks raises SIGSEGV,
/// as on Linux.
#[cfg(target_arch = "x86_64")]
pub fn sys_sigreturn_with_frame(frame: &mut super::handler::SyscallFrame) -> SyscallResult {
    use crate::arch_impl::x86_64::fpu;
    use crate::signal::types::SignalFrame;

    let current_thread_id = match crate::task::scheduler::current_thread_id() {
        Some(id) => id,
        None => {
            log::error!("sys_sigreturn: no current thread");
            return SyscallResult::Err(3); // ESRCH
        }
    };

    let handler_sp = frame.rsp;
    let signal_frame_ptr = frame.rsp.wrapping_sub(8) as *const SignalFrame;
    let restored = copy_from_user(signal_frame_ptr).ok().and_then(|signal_frame| {
        let ctx = signal_frame.uc.uc_mcontext;
        if ctx.rip >= USER_SPACE_END || ctx.rsp >= USER_SPACE_END {
            return None;
        }
        let flags = signal_frame.uc.uc_flags;
        if !fpu::import_signal(
            current_thread_id, ctx.fpstate, flags & UC_BREENIX_XSTATE_V1 != 0,
        ) {
            return None;
        }
        Some((ctx, signal_frame.uc.uc_sigmask, signal_frame.uc.uc_stack))
    });
    let Some((ctx, sigmask, uc_stack)) = restored else {
        log::error!("sys_sigreturn: bad signal frame at {:#x}", frame.rsp);
        force_sigreturn_segv(current_thread_id);
        return SyscallResult::Err(14); // EFAULT
    };

    log::debug!(
        "sigreturn: restoring context from frame at {:#x}, rip={:#x}",
        frame.rsp,
        ctx.rip
    );

    note_handler_return();
    // Restore the original execution context by modifying the syscall frame
    // When the syscall returns, IRETQ will use these values
    frame.rip = ctx.rip;
    frame.rsp = ctx.rsp;

    // SECURITY: Sanitize RFLAGS - only allow user-modifiable bits
    // Must keep IF (interrupt flag) set, IOPL=0, VM=0, etc.
    // This prevents userspace from disabling interrupts or escalating privilege
    frame.rflags = user_rflags(ctx.eflags);

    // Restore general-purpose registers
    frame.rax = ctx.rax;
    frame.rbx = ctx.rbx;
    frame.rcx = ctx.rcx;
    frame.rdx = ctx.rdx;
    frame.rdi = ctx.rdi;
    frame.rsi = ctx.rsi;
    frame.rbp = ctx.rbp;
    frame.r8 = ctx.r8;
    frame.r9 = ctx.r9;
    frame.r10 = ctx.r10;
    frame.r11 = ctx.r11;
    frame.r12 = ctx.r12;
    frame.r13 = ctx.r13;
    frame.r14 = ctx.r14;
    frame.r15 = ctx.r15;

    {
        // This is a userspace syscall with no PM guard held. Contention must
        // wait: skipping restoration would leave the handler's mask installed.
        let mut manager_guard = crate::process::manager();
        if let Some(ref mut manager) = *manager_guard {
            if let Some((_, process)) = manager.find_process_by_thread_mut(current_thread_id) {
                process.signals.set_blocked(sigmask);
                apply_frame_alt_stack(process, &uc_stack, handler_sp);
            }
            manager.route_pending_signals_to(current_thread_id);
        }
    }

    log::debug!(
        "sigreturn: restored context, returning to RIP={:#x} RSP={:#x}",
        ctx.rip,
        ctx.rsp
    );

    // Return value is ignored - the original RAX was restored above
    // But return 0 to indicate success in case anything checks
    SyscallResult::Ok(0)
}

/// The calling thread returns from a handler (`ThreadSignals::place`).
fn note_handler_return() {
    if let Some(signals) = crate::task::thread::current_thread_signals() {
        signals.end_handler();
    }
}

/// rt_sigreturn found no usable signal frame: the thread gets SIGSEGV, as
/// on Linux, which its return to user mode acts on.
fn force_sigreturn_segv(thread_id: u64) {
    let mut manager_guard = crate::process::manager();
    if let Some(ref mut manager) = *manager_guard {
        if let Some((_, process)) = manager.find_process_by_thread_mut(thread_id) {
            process.signals.raise_unavoidable(SIGSEGV, SigInfo::kernel());
        }
    }
}

/// sigaltstack(ss, old_ss) - Set/get alternate signal stack
///
/// This syscall allows a process to define an alternate stack for signal handlers.
/// This is particularly important for handling signals like SIGSEGV that might
/// occur due to stack overflow - without an alternate stack, the signal handler
/// itself would cause another stack overflow.
///
/// # Arguments
/// * `ss` - Pointer to new stack_t, or 0 to only query current
/// * `old_ss` - Pointer to store current stack_t, or 0 to not store
/// * `user_sp` - The caller's user stack pointer, which says whether it is
///   running on the alternate stack
///
/// # Returns
/// * 0 on success
/// * -EINVAL (22) for an undefined ss_flags value or a null ss_sp
/// * -ENOMEM (12) for a stack smaller than MINSIGSTKSZ
/// * -EFAULT (14) for invalid pointers
/// * -EPERM (1) if trying to change while executing on the alternate stack
/// * -ESRCH (3) if current process not found
///
/// # Behavior
/// - If `old_ss` is non-NULL, copies current alt stack info to it, with
///   SS_ONSTACK when the caller is running on it
/// - If `ss` is non-NULL:
///   - If SS_DISABLE flag is set, disables the alternate stack
///   - Otherwise, validates and sets the new alternate stack
///   - Size must be >= MINSIGSTKSZ
/// - Cannot change the alternate stack while executing on it
pub fn sys_sigaltstack(ss: u64, old_ss: u64, user_sp: u64) -> SyscallResult {
    // Get current thread/process
    let current_thread_id = match crate::task::scheduler::current_thread_id() {
        Some(id) => id,
        None => {
            log::error!("sys_sigaltstack: no current thread");
            return SyscallResult::Err(3); // ESRCH
        }
    };

    let new_stack = if ss != 0 {
        let ptr = ss as *const StackT;
        Some(match copy_from_user(ptr) {
            Ok(s) => s,
            Err(errno) => return SyscallResult::Err(errno),
        })
    } else {
        None
    };

    let (current_stack, on_alt_stack) = {
        let manager_guard = manager();
        let manager_ref = match manager_guard.as_ref() {
            Some(m) => m,
            None => {
                log::error!("sys_sigaltstack: process manager not initialized");
                return SyscallResult::Err(3); // ESRCH
            }
        };

        let (_, process) = match manager_ref.find_process_by_thread(current_thread_id) {
            Some(p) => p,
            None => {
                log::error!(
                    "sys_sigaltstack: process not found for thread {}",
                    current_thread_id
                );
                return SyscallResult::Err(3); // ESRCH
            }
        };

        let alt = process.signals.alt_stack();
        (alt.stack_t(user_sp), alt.contains_sp(user_sp))
    };

    if old_ss != 0 {
        let ptr = old_ss as *mut StackT;
        if let Err(errno) = copy_to_user(ptr, &current_stack) {
            return SyscallResult::Err(errno);
        }
    }

    if let Some(new_stack) = new_stack {
        if on_alt_stack {
            log::warn!("sys_sigaltstack: cannot change while on alternate stack");
            return SyscallResult::Err(1); // EPERM
        }

        let next_alt_stack = match alt_stack_from(&new_stack) {
            Ok(alt) => alt,
            Err(errno) => return SyscallResult::Err(errno),
        };
        log::debug!(
            "sigaltstack: thread {}: base={:#x}, size={}, flags={:#x}",
            current_thread_id,
            next_alt_stack.base,
            next_alt_stack.size,
            next_alt_stack.flags
        );

        let mut manager_guard = manager();
        let manager_ref = match manager_guard.as_mut() {
            Some(m) => m,
            None => {
                log::error!("sys_sigaltstack: process manager not initialized");
                return SyscallResult::Err(3); // ESRCH
            }
        };

        let (_, process) = match manager_ref.find_process_by_thread_mut(current_thread_id) {
            Some(p) => p,
            None => {
                log::error!(
                    "sys_sigaltstack: process not found for thread {}",
                    current_thread_id
                );
                return SyscallResult::Err(3); // ESRCH
            }
        };

        process.signals.set_alt_stack(next_alt_stack);
    }

    SyscallResult::Ok(0)
}

/// The alternate stack `new_stack` asks for, or the errno sigaltstack
/// refuses it with.
fn alt_stack_from(new_stack: &StackT) -> Result<crate::signal::types::AltStack, u64> {
    // POSIX: EINVAL for any flag but SS_DISABLE. SS_ONSTACK is accepted
    // and ignored, as Linux does. Linux's SS_AUTODISARM is not
    // implemented, and is refused as kernels before it refused it.
    let mode = new_stack.ss_flags as u32;
    if mode != 0 && mode != SS_DISABLE && mode != SS_ONSTACK {
        log::warn!("sys_sigaltstack: invalid ss_flags {:#x}", mode);
        return Err(22); // EINVAL
    }

    if mode == SS_DISABLE {
        return Ok(crate::signal::types::AltStack::default());
    }

    // POSIX: ENOMEM for a stack smaller than MINSIGSTKSZ
    let minimum = crate::signal::minimum_alt_stack();
    if new_stack.ss_size < minimum {
        log::warn!(
            "sys_sigaltstack: ss_size {} < MINSIGSTKSZ {}",
            new_stack.ss_size,
            minimum
        );
        return Err(12); // ENOMEM
    }

    // ss_sp must not be NULL
    if new_stack.ss_sp == 0 {
        log::warn!("sys_sigaltstack: ss_sp is NULL");
        return Err(22); // EINVAL
    }

    // The entire stack range must be in userspace
    let stack_end = new_stack.ss_sp.saturating_add(new_stack.ss_size as u64);
    if new_stack.ss_sp >= USER_SPACE_END || stack_end > USER_SPACE_END {
        log::warn!(
            "sys_sigaltstack: stack range {:#x}..{:#x} is not in userspace",
            new_stack.ss_sp,
            stack_end
        );
        return Err(14); // EFAULT
    }

    Ok(crate::signal::types::AltStack {
        base: new_stack.ss_sp,
        size: new_stack.ss_size,
        flags: 0, // Enabled (not SS_DISABLE)
    })
}

/// rt_sigreturn, with the stack pointer at `sp`, puts back the alternate stack
/// the frame saved in `uc_stack` (sigreturn(2)), as sigaltstack would set it:
/// not while the thread runs on the current one, and not to a stack
/// sigaltstack refuses. A handler may have changed either, and sigreturn has
/// no error for it, so the current stack then stays. PROCESS_MANAGER held.
fn apply_frame_alt_stack(process: &mut crate::process::Process, uc_stack: &StackT, sp: u64) {
    let current = *process.signals.alt_stack();
    if current.contains_sp(sp) {
        return;
    }
    if let Ok(saved) = alt_stack_from(uc_stack) {
        if saved != current {
            process.signals.set_alt_stack(saved);
        }
    }
}

/// rt_sigsuspend(mask, sigsetsize) - Atomically set signal mask and wait for signal (x86_64)
///
/// sigsuspend() temporarily replaces the signal mask of the calling process with
/// the mask given and then suspends the process until delivery of a signal whose
/// action is to invoke a signal handler or to terminate the process.
///
/// The key property of sigsuspend is ATOMICITY: the mask change and the suspension
/// happen as a single atomic operation. This prevents race conditions like:
///   1. Process unblocks a signal
///   2. Signal arrives (but we haven't called pause yet!)
///   3. Process calls pause()
///   4. Process waits forever (signal was already delivered)
///
/// With sigsuspend, the unblock and wait are atomic, so the signal cannot sneak
/// through between them.
///
/// # Arguments
/// * `mask_ptr` - Pointer to the new signal mask (u64 bitmask)
/// * `sigsetsize` - Size of the signal set (must be 8)
/// * `frame` - Syscall frame for saving userspace context
///
/// # Returns
/// * Always returns -EINTR (4) - sigsuspend always "fails" by being interrupted
///
/// # POSIX Behavior
/// When sigsuspend returns, the original signal mask is restored. The mask provided
/// to sigsuspend is only in effect while the process is suspended.
#[cfg(target_arch = "x86_64")]
pub fn sys_sigsuspend_with_frame(
    mask_ptr: u64,
    sigsetsize: u64,
    _frame: &super::handler::SyscallFrame,
) -> SyscallResult {
    sigsuspend(mask_ptr, sigsetsize)
}

fn sigsuspend(mask_ptr: u64, sigsetsize: u64) -> SyscallResult {
    if sigsetsize != 8 {
        return SyscallResult::Err(22);
    }
    let mask: u64 = match copy_from_user(mask_ptr as *const u64) {
        Ok(mask) => mask,
        Err(e) => return SyscallResult::Err(e),
    };
    let Some(tid) = crate::task::scheduler::current_thread_id() else {
        return SyscallResult::Err(3);
    };
    {
        let mut guard = manager();
        let Some(m) = guard.as_mut() else {
            return SyscallResult::Err(3);
        };
        let Some((_, p)) = m.find_process_by_thread_mut(tid) else {
            return SyscallResult::Err(3);
        };
        p.signals.thread.save_wait_mask(p.signals.blocked());
        p.signals.set_blocked(mask);
        m.route_pending_signals_to(tid);
    }
    wait_for_signal(tid);
    SyscallResult::Err(super::interrupted(Again::NoHandler, None))
}

/// alarm(seconds) - Schedule a SIGALRM signal to be delivered after the specified time
///
/// Schedules a SIGALRM signal to be delivered to the calling process after the
/// specified number of seconds. If seconds is 0, any pending alarm is canceled.
///
/// # Arguments
/// * `seconds` - Number of seconds until SIGALRM is delivered, or 0 to cancel
///
/// # Returns
/// * Number of seconds remaining from any previously scheduled alarm, or 0 if none
///
/// # Notes
/// - Only one alarm can be pending per process; a new alarm() call replaces any existing one
/// - SIGALRM's default action is to terminate the process
/// - The alarm is delivered asynchronously via the signal delivery mechanism
pub fn sys_alarm(seconds: u64) -> SyscallResult {
    let seconds = u64::from(seconds as u32);
    let Some((timers, cpu)) = caller_timers() else {
        return SyscallResult::Err(3);
    };
    let value = crate::signal::Itimerval {
        it_interval: crate::signal::Timeval::zero(),
        it_value: crate::signal::Timeval::from_micros(seconds.saturating_mul(1_000_000)),
    };
    let old = crate::task::scheduler::change_signal_timers(&timers, &cpu, seconds != 0, || {
        timers.real.set_value(&value, crate::signal::monotonic_micros())
    });
    match old {
        Ok(old) => SyscallResult::Ok(old.it_value.to_micros().div_ceil(1_000_000)),
        Err(errno) => SyscallResult::Err(errno),
    }
}

/// The calling process's interval timers and the CPU account they count.
/// x86_64: from the calling thread, which holds both, without the process
/// manager (#1650); elsewhere from its row, under it.
fn caller_timers() -> Option<(
    alloc::sync::Arc<crate::signal::IntervalTimers>,
    alloc::sync::Arc<crate::task::thread::CpuAccount>,
)> {
    #[cfg(target_arch = "x86_64")]
    if let Some(found) = crate::task::scheduler::current_signal_timers() {
        return Some(found);
    }
    let tid = crate::task::scheduler::current_thread_id()?;
    let guard = manager();
    let (_, process) = guard.as_ref()?.find_process_by_thread(tid)?;
    Some((process.itimers.clone(), process.cpu.clone()))
}

fn timer_clock(cpu: &crate::task::thread::CpuAccount, which: i32) -> u64 {
    use core::sync::atomic::Ordering;
    if which == crate::signal::itimer::ITIMER_REAL {
        return crate::signal::monotonic_micros();
    }
    // getitimer and setitimer charged the process's running threads first
    // (`charge_current_process_cpu`).
    let user = cpu.user_ns.load(Ordering::Relaxed);
    let system = if which == crate::signal::itimer::ITIMER_PROF {
        cpu.system_ns.load(Ordering::Relaxed)
    } else {
        0
    };
    user.saturating_add(system) / 1000
}

/// getitimer(which, curr_value) - Get the current value of an interval timer
///
/// # Arguments
/// * `which` - Timer type: ITIMER_REAL (0), ITIMER_VIRTUAL (1), or ITIMER_PROF (2)
/// * `curr_value` - Pointer to itimerval structure to receive current timer value
///
/// # Returns
/// * 0 on success
/// * -EINVAL if which is invalid
/// * -EFAULT if curr_value is invalid
/// * -ESRCH if process not found
pub fn sys_getitimer(which: i32, curr_value: u64) -> SyscallResult {
    use crate::signal::types::{itimer::*, Itimerval};

    // Validate timer type
    if which != ITIMER_REAL && which != ITIMER_VIRTUAL && which != ITIMER_PROF {
        log::warn!("sys_getitimer: invalid timer type {}", which);
        return SyscallResult::Err(22); // EINVAL
    }

    // Get current process
    let current_thread_id = match crate::task::scheduler::current_thread_id() {
        Some(id) => id,
        None => {
            log::error!("sys_getitimer: no current thread");
            return SyscallResult::Err(3); // ESRCH
        }
    };

    // A CPU-time timer reads the process's account: charge its running
    // threads, this one's time in this call included.
    if which != ITIMER_REAL {
        crate::task::scheduler::charge_current_process_cpu();
    }

    let Some((timers, cpu)) = caller_timers() else {
        log::error!("sys_getitimer: process not found for thread {}", current_thread_id);
        return SyscallResult::Err(3); // ESRCH
    };
    let value = timers.timer(which).get_value(timer_clock(&cpu, which));

    // Write to userspace
    if curr_value != 0 {
        let ptr = curr_value as *mut Itimerval;
        if let Err(errno) = copy_to_user(ptr, &value) {
            return SyscallResult::Err(errno);
        }
    }

    SyscallResult::Ok(0)
}

/// setitimer(which, new_value, old_value) - Set an interval timer
///
/// Sets the specified interval timer to fire after the time specified in new_value.
/// When the timer expires, the appropriate signal is delivered (SIGALRM for ITIMER_REAL).
/// If it_interval is non-zero, the timer automatically rearms.
///
/// # Arguments
/// * `which` - Timer type: ITIMER_REAL (0), ITIMER_VIRTUAL (1), or ITIMER_PROF (2)
/// * `new_value` - Pointer to itimerval with new timer value (NULL to just query)
/// * `old_value` - Pointer to itimerval to receive old value (NULL to skip)
///
/// # Returns
/// * 0 on success
/// * -EINVAL if which is invalid or timer values are invalid
/// * -EFAULT if pointers are invalid
/// * -ESRCH if process not found
pub fn sys_setitimer(which: i32, new_value: u64, old_value: u64) -> SyscallResult {
    use crate::signal::types::{itimer::*, Itimerval};

    // Validate timer type
    if which != ITIMER_REAL && which != ITIMER_VIRTUAL && which != ITIMER_PROF {
        log::warn!("sys_setitimer: invalid timer type {}", which);
        return SyscallResult::Err(22); // EINVAL
    }

    // Get current process
    let current_thread_id = match crate::task::scheduler::current_thread_id() {
        Some(id) => id,
        None => {
            log::error!("sys_setitimer: no current thread");
            return SyscallResult::Err(3); // ESRCH
        }
    };

    let new_itimerval = if new_value != 0 {
        let ptr = new_value as *const Itimerval;
        match copy_from_user(ptr) {
            Ok(val) => Some(val),
            Err(errno) => return SyscallResult::Err(errno),
        }
    } else {
        None
    };

    if let Some(ref val) = new_itimerval {
        // tv_usec must be < 1,000,000
        if val.it_value.tv_usec >= 1_000_000 || val.it_value.tv_usec < 0 {
            log::warn!(
                "sys_setitimer: invalid it_value.tv_usec: {}",
                val.it_value.tv_usec
            );
            return SyscallResult::Err(22); // EINVAL
        }
        if val.it_interval.tv_usec >= 1_000_000 || val.it_interval.tv_usec < 0 {
            log::warn!(
                "sys_setitimer: invalid it_interval.tv_usec: {}",
                val.it_interval.tv_usec
            );
            return SyscallResult::Err(22); // EINVAL
        }
        // tv_sec must be non-negative
        if val.it_value.tv_sec < 0 || val.it_interval.tv_sec < 0 {
            log::warn!("sys_setitimer: negative seconds not allowed");
            return SyscallResult::Err(22); // EINVAL
        }
    }

    // Arming a CPU-time timer measures its deadline from the process's
    // account, so every running thread of the process is charged first: an
    // interval a thread on another CPU had not yet charged would otherwise
    // count against the new deadline.
    if which != ITIMER_REAL {
        crate::task::scheduler::charge_current_process_cpu();
    }

    let Some((timers, cpu)) = caller_timers() else {
        log::error!("sys_setitimer: process not found for thread {}", current_thread_id);
        return SyscallResult::Err(3); // ESRCH
    };
    let now = timer_clock(&cpu, which);
    let timer = timers.timer(which);
    let old_itimerval = if let Some(new_val) = new_itimerval {
        let arms = !new_val.is_disabled();
        match crate::task::scheduler::change_signal_timers(&timers, &cpu, arms, || timer.set_value(&new_val, now)) {
            Ok(old) => old,
            Err(errno) => return SyscallResult::Err(errno),
        }
    } else {
        timer.get_value(now)
    };

    // Write old value to userspace (if requested)
    if old_value != 0 {
        let ptr = old_value as *mut Itimerval;
        if let Err(errno) = copy_to_user(ptr, &old_itimerval) {
            return SyscallResult::Err(errno);
        }
    }

    SyscallResult::Ok(0)
}

// =============================================================================
// ARM64 Signal Syscalls
// =============================================================================

/// Userspace address range end - addresses at or above this are kernel addresses
#[cfg(target_arch = "aarch64")]
const USER_SPACE_END: u64 = crate::memory::layout::USER_STACK_REGION_END;

/// PSTATE bits user code may set: NZCV, DIT and SSBS.
#[cfg(target_arch = "aarch64")]
pub const USER_PSTATE_MASK: u64 = 0xf000_0000 | (1 << 24) | (1 << 12);

#[cfg(target_arch = "aarch64")]
pub fn sys_pause_with_frame_aarch64(
    _frame: &mut crate::arch_impl::aarch64::exception_frame::Aarch64ExceptionFrame,
) -> SyscallResult {
    let Some(tid) = crate::task::scheduler::current_thread_id() else {
        return SyscallResult::Err(3);
    };
    wait_for_signal(tid);
    SyscallResult::Err(super::interrupted(Again::NoHandler, None))
}

/// rt_sigreturn() - Return from signal handler with frame access (ARM64)
///
/// This syscall is called by the restorer after a signal handler returns. It
/// restores the interrupted context from the `ucontext_t` of the signal frame
/// at SP (`SignalFrame`, Linux's rt_sigframe), including any changes the
/// handler made to it: x0-x30, SP, PC and the condition flags, the signal
/// mask, and v0-v31 with FPSR and FPCR from the frame's FP/SIMD record.
///
/// # Security
/// The restored context cannot leave EL0: PSTATE keeps only the NZCV, DIT and
/// SSBS bits, so the return is to EL0t with interrupts unmasked. PC and SP are
/// what a jump or a move at EL0 could make them, and give the same fault there:
/// SIGBUS for a misaligned one, in the kernel's half too. The one PC refused
/// here, with SIGSEGV, is one that every return to EL0 refuses. A frame that
/// cannot be read, or whose FP/SIMD record is missing, raises SIGSEGV, as on
/// Linux.
#[cfg(target_arch = "aarch64")]
pub fn sys_sigreturn_with_frame_aarch64(
    frame: &mut crate::arch_impl::aarch64::exception_frame::Aarch64ExceptionFrame,
) -> SyscallResult {
    use crate::signal::types::{FpsimdContext, SignalFrame};


    let current_thread_id = match crate::task::scheduler::current_thread_id() {
        Some(id) => id,
        None => {
            log::error!("sys_sigreturn_aarch64: no current thread");
            return SyscallResult::Err(3); // ESRCH
        }
    };

    // On ARM64, signal frame is at current SP_EL0
    // The signal handler returns via RET to the restorer, which calls
    // sigreturn with SP where delivery set it.
    let sp = crate::arch_impl::aarch64::context::read_sp_el0();
    let restored = copy_from_user(sp as *const SignalFrame).ok().and_then(|signal_frame| {
        let ctx = signal_frame.uc.uc_mcontext;
        if !crate::arch_impl::aarch64::context_switch::resume_pc_is_user_dispatchable(ctx.pc) {
            return None;
        }
        // SAFETY: the reserved area is 16-byte aligned and holds a record
        // header's worth of bytes; the header is checked before the record
        // is trusted.
        let fpsimd = unsafe {
            core::ptr::read(ctx.reserved.0.as_ptr() as *const FpsimdContext)
        };
        if fpsimd.magic != FpsimdContext::MAGIC || fpsimd.size != FpsimdContext::SIZE {
            return None;
        }
        Some((ctx, signal_frame.uc.uc_sigmask, signal_frame.uc.uc_stack, fpsimd))
    });
    let Some((ctx, sigmask, uc_stack, fpsimd)) = restored else {
        log::error!("sys_sigreturn_aarch64: bad signal frame at {:#x}", sp);
        force_sigreturn_segv(current_thread_id);
        return SyscallResult::Err(14); // EFAULT
    };

    log::debug!(
        "sigreturn_aarch64: restoring context from frame at {:#x}, pc={:#x}",
        sp,
        ctx.pc
    );

    note_handler_return();
    // Restore the original execution context
    frame.elr = ctx.pc;

    // Restore SP_EL0
    unsafe {
        crate::arch_impl::aarch64::context::write_sp_el0(ctx.sp);
    }

    // EL0t (M = 0) with D, A, I and F clear, and only the flags user code owns.
    frame.spsr = ctx.pstate & USER_PSTATE_MASK;

    // Restore general-purpose registers (X0-X30)
    frame.x0 = ctx.regs[0];
    frame.x1 = ctx.regs[1];
    frame.x2 = ctx.regs[2];
    frame.x3 = ctx.regs[3];
    frame.x4 = ctx.regs[4];
    frame.x5 = ctx.regs[5];
    frame.x6 = ctx.regs[6];
    frame.x7 = ctx.regs[7];
    frame.x8 = ctx.regs[8];
    frame.x9 = ctx.regs[9];
    frame.x10 = ctx.regs[10];
    frame.x11 = ctx.regs[11];
    frame.x12 = ctx.regs[12];
    frame.x13 = ctx.regs[13];
    frame.x14 = ctx.regs[14];
    frame.x15 = ctx.regs[15];
    frame.x16 = ctx.regs[16];
    frame.x17 = ctx.regs[17];
    frame.x18 = ctx.regs[18];
    frame.x19 = ctx.regs[19];
    frame.x20 = ctx.regs[20];
    frame.x21 = ctx.regs[21];
    frame.x22 = ctx.regs[22];
    frame.x23 = ctx.regs[23];
    frame.x24 = ctx.regs[24];
    frame.x25 = ctx.regs[25];
    frame.x26 = ctx.regs[26];
    frame.x27 = ctx.regs[27];
    frame.x28 = ctx.regs[28];
    frame.x29 = ctx.regs[29];
    frame.x30 = ctx.regs[30];

    // This thread is running here and the kernel uses no FP/SIMD register,
    // so the restored state reaches EL0 unchanged.
    crate::arch_impl::aarch64::fpsimd::restore(&fpsimd);

    {
        // This is a userspace syscall with no PM guard held. Contention must
        // wait: skipping restoration would leave the handler's mask installed.
        let mut manager_guard = crate::process::manager();
        if let Some(ref mut manager) = *manager_guard {
            if let Some((_, process)) = manager.find_process_by_thread_mut(current_thread_id) {
                process.signals.set_blocked(sigmask);
                apply_frame_alt_stack(process, &uc_stack, sp);
            }
            manager.route_pending_signals_to(current_thread_id);
        }
    }

    log::debug!(
        "sigreturn_aarch64: restored context, returning to PC={:#x} SP={:#x}",
        ctx.pc,
        ctx.sp
    );

    // Return value is ignored - original X0 was restored above
    SyscallResult::Ok(0)
}

/// rt_sigsuspend(mask, sigsetsize) - Atomically set signal mask and wait for signal (ARM64)
#[cfg(target_arch = "aarch64")]
pub fn sys_sigsuspend_with_frame_aarch64(
    mask_ptr: u64,
    sigsetsize: u64,
    _frame: &mut crate::arch_impl::aarch64::exception_frame::Aarch64ExceptionFrame,
) -> SyscallResult {
    sigsuspend(mask_ptr, sigsetsize)
}

/// What rt_sigtimedwait found without PROCESS_MANAGER.
#[cfg(target_arch = "x86_64")]
enum Due {
    /// The signal, taken.
    Taken(u32, SigInfo),
    /// A POSIX timer's signal, taken off its timer once the siginfo was copied
    /// out (`accept_posix_lockless`).
    Posix(u32),
}

/// x86_64: whether no other thread of `tid`'s process holds a signal in
/// `set`, read without PROCESS_MANAGER: then `tid`'s own state has all that wait
/// for it (`ProcessManager::take_signal`).
#[cfg(target_arch = "x86_64")]
fn siblings_hold_none_of(tid: u64, set: u64) -> bool {
    use core::sync::atomic::Ordering;
    crate::task::scheduler::find_group_signals(tid, |member, signals| {
        !(member == tid
            || (signals.mirror.pending()
                | signals.sent.load(Ordering::Acquire)
                | signals.timer_pending.load(Ordering::Acquire)
                | signals.posix_pending.load(Ordering::Acquire))
                & set
                == 0)
    })
    .is_none()
}

/// x86_64: rt_sigtimedwait's acceptance of a POSIX timer's signal of `set`
/// due for the calling thread, without PROCESS_MANAGER: claimed from the
/// process's timer table, its siginfo written to `info_ptr` with a copy that
/// refuses rather than resolves a fault, as the table is held meanwhile, and
/// the claim committed only once the copy succeeded. None when the table is
/// busy, the due signal is not in `set` or the copy would fault: the
/// process-manager path decides, the signal still due.
#[cfg(target_arch = "x86_64")]
fn accept_posix_lockless(signals: &crate::signal::ThreadSignals, set: u64, info_ptr: u64) -> Option<u32> {
    let (timers, _) = crate::task::scheduler::current_signal_timers()?;
    let claim = timers.posix.try_claim_due(signals, set)?;
    let sig = claim.sig();
    if sig_mask(sig) & set == 0 {
        return None;
    }
    if info_ptr != 0 {
        let info = claim.info().to_linux(sig);
        let bytes = core::mem::size_of::<crate::signal::LinuxSigInfo>();
        super::userptr::write_user_bytes_nofault(info_ptr, &info as *const _ as *const u8, bytes).ok()?;
    }
    claim.commit();
    Some(sig)
}

/// x86_64: rt_sigtimedwait's acceptance from the thread's own state, without
/// PROCESS_MANAGER: the signal of `set` that an interval timer, a POSIX timer
/// or a lock-free kill made pending here, taken with its siginfo; a POSIX
/// timer's is only named here (`Due::Posix`) and claimed from its table by
/// `accept_posix_lockless`. Some(None) when none of `set` is pending; None when
/// this row or another holds one of them, several are due, a POSIX timer's signal
/// and another instance of the same signal are, or one is ignored, which the
/// process-manager path decides (`ProcessManager::take_signal`).
#[cfg(target_arch = "x86_64")]
fn accept_lockless(signals: &crate::signal::ThreadSignals, tid: u64, set: u64) -> Option<Option<Due>> {
    use core::sync::atomic::Ordering;
    if signals.mirror.pending() & set != 0
        || signals.posix_retry.load(Ordering::Acquire)
        || !siblings_hold_none_of(tid, set)
    {
        return None;
    }
    let posix = signals.posix_pending.load(Ordering::Acquire) & set;
    let timers = signals.timer_pending.load(Ordering::Acquire) & set;
    let sent = signals.sent.load(Ordering::Acquire) & set;
    let due = posix | timers | sent;
    if due == 0 {
        return Some(None);
    }
    if due & signals.mirror.ignored() != 0 || due.count_ones() != 1 {
        return None;
    }
    let sig = due.trailing_zeros() + 1;
    if posix != 0 {
        return (timers | sent == 0).then_some(Some(Due::Posix(sig)));
    }
    // The timer's and a kill's instance of one standard signal coalesce into
    // the first, when the kill was sent to the process as the timer's was. A
    // kill does not post a signal a timer already has due
    // (`ThreadSignals::post_sent`), so when both are here the kill's came
    // first, as `collect_timer_signals` also takes it.
    if sent != 0 {
        let (info, process) = signals.take_sent(sig)?;
        if process {
            signals.timer_pending.fetch_and(!due, Ordering::AcqRel);
        }
        return Some(Some(Due::Taken(sig, info)));
    }
    if signals.timer_pending.fetch_and(!due, Ordering::AcqRel) & due == 0 {
        return None;
    }
    Some(Some(Due::Taken(sig, SigInfo::kernel())))
}

/// Linux rt_sigtimedwait: accept one signal without invoking its handler.
/// Register the set before publishing the sleep so generation wakes it even
/// though the signal remains blocked for asynchronous delivery.
pub fn sys_sigtimedwait(set_ptr: u64, info_ptr: u64, timeout_ptr: u64, size: u64) -> SyscallResult {
    use core::sync::atomic::Ordering;
    if size != 8 {
        return SyscallResult::Err(22);
    }
    let set: u64 = match copy_from_user(set_ptr as *const u64) {
        Ok(mask) => mask & !UNCATCHABLE_SIGNALS,
        Err(e) => return SyscallResult::Err(e),
    };
    let deadline = if timeout_ptr == 0 {
        None
    } else {
        let ts: super::time::Timespec =
            match copy_from_user(timeout_ptr as *const super::time::Timespec) {
                Ok(ts) => ts,
                Err(e) => return SyscallResult::Err(e),
            };
        if ts.tv_sec < 0 || ts.tv_nsec < 0 || ts.tv_nsec >= 1_000_000_000 {
            return SyscallResult::Err(22);
        }
        Some(
            crate::signal::monotonic_nanos()
                .saturating_add((ts.tv_sec as u64).saturating_mul(1_000_000_000))
                .saturating_add(ts.tv_nsec as u64),
        )
    };
    let Some(tid) = crate::task::scheduler::current_thread_id() else {
        return SyscallResult::Err(3);
    };
    // x86_64: the acceptance takes the signal from the thread's own state
    // without PROCESS_MANAGER when it is a timer signal or one kill sent
    // without that lock (#1650); a signal on the row, or one another thread of
    // the process holds, takes the lock.
    #[cfg(target_arch = "x86_64")]
    let own = crate::per_cpu::current_thread()
        .filter(|thread| thread.id == tid)
        .map(|thread| thread.signals.clone());
    // Take one, and copy it out. As on Linux, one whose siginfo cannot be copied
    // is lost.
    let accept = || -> Option<SyscallResult> {
        #[cfg(target_arch = "x86_64")]
        let quick = match own.as_ref().and_then(|signals| accept_lockless(signals, tid, set)) {
            Some(Some(Due::Taken(sig, info))) => Some((sig, info)),
            // A POSIX timer's signal is claimed from the process's timer table,
            // which holds it until the siginfo is written out, as the lock-free
            // delivery does (`PosixTimers::try_claim_due`).
            Some(Some(Due::Posix(sig))) => {
                match own.as_ref().and_then(|signals| accept_posix_lockless(signals, sig_mask(sig), info_ptr)) {
                    Some(sig) => return Some(SyscallResult::Ok(sig as u64)),
                    None => None,
                }
            }
            Some(None) => return None,
            None => None,
        };
        #[cfg(not(target_arch = "x86_64"))]
        let quick = None;
        let (sig, info) =
            quick.or_else(|| crate::process::with_process_manager(|manager| manager.take_signal(tid, set)).flatten())?;
        if info_ptr != 0 {
            if let Err(e) = copy_to_user(info_ptr as *mut crate::signal::LinuxSigInfo, &info.to_linux(sig)) {
                return Some(SyscallResult::Err(e));
            }
        }
        Some(SyscallResult::Ok(sig as u64))
    };
    let Some(signals) = crate::task::thread::current_thread_signals() else {
        return SyscallResult::Err(3);
    };
    signals.wait_set.store(set, Ordering::Release);
    // Ordered against a lock-free kill's post and its second look at the
    // threads' wait sets (`send_signal_lockless`): either the kill sees this wait
    // and takes the process-manager path, or `accept` sees the signal it posted
    // on another thread.
    core::sync::atomic::fence(Ordering::SeqCst);
    let result = loop {
        // Stops resume this wait rather than returning a spurious EINTR.
        let interrupted = super::check_signals_for_wait().is_some();
        crate::task::scheduler::with_current(|sched| {
            if let Some(deadline) = deadline {
                sched.block_current_for_timer(deadline);
            } else {
                sched.block_current_for_signal();
            }
        });
        if let Some(accepted) = accept() {
            break accepted;
        }
        if interrupted || super::check_signals_for_wait().is_some() {
            break SyscallResult::Err(4);
        }
        if deadline.is_some_and(|end| crate::signal::monotonic_nanos() >= end)
        {
            break SyscallResult::Err(11);
        }
        crate::per_cpu::preemption_release();
        crate::task::scheduler::yield_current();
        crate::arch_halt_while_blocked();
        crate::per_cpu::preemption_hold();
    };
    finish_signal_wait(tid);
    // One may have been given to this wait after its last look.
    match result {
        SyscallResult::Err(4 | 11) => accept().unwrap_or(result),
        _ => result,
    }
}

crate::syscall::plain_data::plain_data! {
    crate::signal::LinuxSigInfo { 0 }
    SignalAction { handler, flags, restorer, mask }
    crate::signal::types::StackT { ss_sp, ss_flags, _pad, ss_size }
    crate::signal::types::Timeval { tv_sec, tv_usec }
    crate::signal::types::Itimerval { it_interval, it_value }
}
#[cfg(target_arch = "x86_64")]
crate::syscall::plain_data::plain_data! {
    crate::signal::types::SignalFrame { return_address, uc, info }
    crate::signal::types::UContext { uc_flags, uc_link, uc_stack, uc_mcontext, uc_sigmask }
    crate::signal::types::SigContext {
        r8, r9, r10, r11, r12, r13, r14, r15, rdi, rsi, rbp, rbx, rdx, rax, rcx, rsp, rip, eflags, cs, gs, fs, ss, err,
        trapno, oldmask, cr2, fpstate, reserved,
    }
}
#[cfg(target_arch = "aarch64")]
crate::syscall::plain_data::plain_data! {
    crate::signal::types::SignalFrame { info, uc, frame_record }
    crate::signal::types::UContext { uc_flags, uc_link, uc_stack, uc_sigmask, unused, _pad, uc_mcontext }
    crate::signal::types::SigContext { fault_address, regs, sp, pc, pstate, _pad, reserved }
    crate::signal::types::SigContextReserved { 0 }
}
