//! Ruling S26: deferred reclamation progresses while a spinning thread holds
//! each CPU.
//!
//! # The leg
//!
//! A CLONE_VM-only child's receipt names no page-table root of its own (the
//! child runs on its parent's root, `inherited_cr3`), so once its row is gone
//! only the receipt's two-epoch retirement fence stands between it and
//! `record_reclaim`. The fence is still open when the exit's own drain runs,
//! so the receipt waits for a later drain. Before the reclaim daemon, the
//! later drains ran only when a CPU went idle or a process was created,
//! exec'd or exited; #1923's one-vCPU SIGKILL teardown wait did not end because
//! a spinning sibling kept the CPU from idling.
//!
//! This leg builds that receipt while each CPU is busy and requires the daemon
//! to retire it within `BOUND_MS`:
//!
//! * One CPU-bound kernel thread is pinned to each online CPU and spins
//!   without yielding for the whole window, so no CPU's run queue empties and
//!   no idle thread is selected. The one exception is a CPU the caller holds
//!   with preemption disabled: on aarch64 the boot thread keeps CPU 0 pinned
//!   until init runs and waits for the coordinator in `kthread_join`'s halt
//!   loop, so that CPU runs no other thread, no idle housekeeping and no drain
//!   for the whole leg. The marker reports it as `held_cpus`.
//! * While the window is open, drains other than the daemon's refuse their
//!   passes (`boot_set_reclaim_daemon_only`). That stands in for the absence of
//!   process lifecycle events deterministically: with it, a kernel without
//!   the daemon leaves the receipt queued until the backstop, whatever the
//!   placement does.
//! * The leader and its CLONE_VM-only member are real process rows, and the
//!   member is retired through the exit path's own calls
//!   (`defer_process_resources`, `release_process_resources`, the row's
//!   removal and `enqueue_process_reclaim`).
//! * The drain's retire arm records whether the daemon or another drain
//!   retired the watched pid; the verdict requires the daemon.
//!
//! # The timing estimate
//!
//! A receipt queued while both reclaim queues are empty wakes the daemon, which
//! makes its first pass `RECLAIM_DAEMON_IDLE_NS` (100 ms) later, and one each
//! `RECLAIM_DAEMON_RETRY_NS` (10 ms) while a receipt waits. `mechanism_ms` adds those sleeps and two dispatch estimates of one
//! quantum plus a tick. Timer wakes are promoted only when promotion is open;
//! otherwise runnable peers ahead of the daemon can add dispatch delay. This
//! estimate is not a worst-case bound. `BOUND_MS` is the measured gate limit,
//! including dispatch delay and late timer delivery under emulation.
//!
//! # Not claimed
//!
//! * The window has no user-mode spinner: the spinners are kernel threads,
//!   which hold a CPU the same way for the scheduler.
//! * It does not measure throughput of a large backlog, only that one receipt
//!   is retired within the bound.

use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use crate::serial_println;
use crate::task::kthread::{
    kthread_join, kthread_park, kthread_run, kthread_run_on_cpu, kthread_unpark,
};
use crate::task::process_task::{self, BootReclaimWatch};

// Declared here rather than in `task/mod.rs`: a line added there moves the
// panic locations below it, which default kernels carry in their loaded bytes.
#[path = "reclaim_busy_window.rs"]
mod reclaim_busy_window;
use crate::task::scheduler;
use crate::{arch_disable_interrupts, arch_enable_interrupts, arch_halt_with_interrupts};

/// Architecture tag on the marker, so one architecture's gate cannot be
/// satisfied by the other's line.
const ARCH_TAG: &str = if cfg!(target_arch = "x86_64") {
    "x86"
} else {
    "aarch64"
};

/// Dispatch estimate behind one spinner; queued peers can add delay.
const DISPATCH_MS: u64 =
    crate::task::timer_wake_oracle::QUANTUM_MS + crate::time::timer::MS_PER_TICK;
/// The daemon's sleeps, in milliseconds.
const DAEMON_IDLE_MS: u64 = process_task::RECLAIM_DAEMON_IDLE_NS / 1_000_000;
const DAEMON_RETRY_MS: u64 = process_task::RECLAIM_DAEMON_RETRY_NS / 1_000_000;
/// Timing estimate: the idle sleep and a dispatch, then a retry and a dispatch.
const MECHANISM_MS: u64 = DAEMON_IDLE_MS + DISPATCH_MS + DAEMON_RETRY_MS + DISPATCH_MS;
/// Measured gate limit, including scheduling delay and emulation jitter.
const BOUND_MS: u64 = 1_000;

/// Backstops: "the boot is broken" budgets. Each that fires is counted on the
/// marker. Together they end the leg well inside a strict-gate boot's window,
/// so a failing run still prints its verdict and the detail line.
const START_BACKSTOP_MS: u64 = 5_000;
const RETIRE_BACKSTOP_MS: u64 = 5 * BOUND_MS;
const CLEANUP_BACKSTOP_MS: u64 = 5_000;
const SPIN_BACKSTOP_MS: u64 = 30_000;

static OPEN: AtomicBool = AtomicBool::new(false);
static RUN: AtomicBool = AtomicBool::new(false);
static STARTED: AtomicU32 = AtomicU32::new(0);
static SPINNING: AtomicU32 = AtomicU32::new(0);
static EXITED: AtomicU32 = AtomicU32::new(0);
/// The CPU `run`'s caller holds with preemption disabled, or `u64::MAX`.
static HELD_CPU: AtomicU64 = AtomicU64::new(u64::MAX);
static BACKSTOPS: AtomicU32 = AtomicU32::new(0);
/// The last step the coordinator reached, for the detail line.
static STAGE: AtomicU32 = AtomicU32::new(0);
static SPINS: [AtomicU64; scheduler::MAX_CPUS] = [const { AtomicU64::new(0) }; scheduler::MAX_CPUS];

fn now_ns() -> u64 {
    let (seconds, nanos) = crate::time::get_monotonic_time_ns();
    seconds.saturating_mul(1_000_000_000).saturating_add(nanos)
}

/// Halt until `ready()` or the budget ends; a halt keeps the caller runnable,
/// so it neither blocks nor drains. False, counted as a backstop, if the
/// budget ended the wait.
fn wait_until<F: Fn() -> bool>(ready: F, budget_ms: u64) -> bool {
    let deadline = now_ns().saturating_add(budget_ms.saturating_mul(1_000_000));
    loop {
        if ready() {
            return true;
        }
        if now_ns() >= deadline {
            BACKSTOPS.fetch_add(1, Ordering::Relaxed);
            return false;
        }
        arch_halt_with_interrupts();
    }
}

/// A CPU-bound thread pinned to `cpu`: parked until the window opens, then
/// spinning without yielding until it closes.
fn spinner_body(cpu: usize) {
    unsafe { arch_enable_interrupts() };
    STARTED.fetch_add(1, Ordering::AcqRel);
    while !OPEN.load(Ordering::Acquire) {
        kthread_park();
    }
    SPINNING.fetch_add(1, Ordering::AcqRel);
    let backstop = now_ns().saturating_add(SPIN_BACKSTOP_MS * 1_000_000);
    while RUN.load(Ordering::Acquire) {
        if now_ns() >= backstop {
            BACKSTOPS.fetch_add(1, Ordering::Relaxed);
            break;
        }
        SPINS[cpu].fetch_add(1, Ordering::Relaxed);
        for _ in 0..256 {
            core::hint::spin_loop();
        }
    }
    EXITED.fetch_add(1, Ordering::AcqRel);
}

/// Retire `pid`'s row the way an exit's defer arm does and queue its receipt.
/// Also E2.9's user-space probes' (`arch_impl::aarch64::user_space_probe`).
pub(crate) fn retire_through_exit_path(pid: crate::process::ProcessId) -> Result<(), &'static str> {
    // Removed rows are dropped after the process-manager guard.
    let mut removed = Vec::new();
    let reclaim = {
        let mut manager_guard = crate::process::manager();
        let manager = manager_guard.as_mut().ok_or("no process manager")?;
        let process = manager.get_process_mut(pid).ok_or("row missing")?;
        let reclaim = process_task::defer_process_resources(process);
        process_task::release_process_resources(process);
        manager.remove_from_ready_queue(pid);
        removed.push(manager.remove_process(pid));
        reclaim
    };
    removed.clear();
    if !process_task::enqueue_process_reclaim(reclaim) {
        return Err("receipt enqueue failed");
    }
    Ok(())
}

/// The leader's root and address space (E2.8).
fn address_space_of(
    pid: crate::process::ProcessId,
) -> Option<(
    u64,
    alloc::sync::Arc<crate::memory::address_space::AddressSpace>,
)> {
    let manager_guard = crate::process::manager();
    let row = manager_guard.as_ref()?.get_process(pid)?;
    Some((row.cr3_value()?, row.address_space.clone()?))
}

/// A CLONE_VM-only child of the leader, as `clone` builds one without
/// CLONE_THREAD: on the leader's root, sharing its lifetime, in no thread group.
fn insert_clone_vm_member(
    leader_root: u64,
    space: &alloc::sync::Arc<crate::memory::address_space::AddressSpace>,
) -> Option<crate::process::ProcessId> {
    #[cfg(not(target_arch = "x86_64"))]
    use crate::memory::arch_stub::VirtAddr;
    #[cfg(target_arch = "x86_64")]
    use x86_64::VirtAddr;

    fn member_entry() {}

    let mut manager_guard = crate::process::manager();
    let manager = manager_guard.as_mut()?;
    let pid = manager.allocate_pid();
    let name = "reclaim_busy_member";
    let mut process = crate::process::Process::new(
        pid,
        alloc::string::String::from(name),
        VirtAddr::new(0x0040_0000),
    );
    let thread = crate::task::thread::Thread::new(
        alloc::string::String::from(name),
        member_entry,
        VirtAddr::new(0x0080_0000),
        VirtAddr::new(0x007f_0000),
        VirtAddr::new(0x0001_0000),
        crate::task::thread::ThreadPrivilege::Kernel,
    );
    let mut thread = thread.ok()?;
    thread.owner_pid = Some(pid.as_u64());
    // On the leader's address space, one more row on it, as `clone` joins it.
    debug_assert_eq!(space.root(), leader_root);
    process.address_space = Some(space.clone());
    space.add_row();
    process.set_main_thread(thread);
    manager.insert_test_process(pid, process);
    Some(pid)
}

struct Verdict {
    cpus: u32,
    held: u32,
    spawned: usize,
    progressed: u32,
    retired_by: BootReclaimWatch,
    latency_ms: u64,
    daemon_passes: u64,
    enqueued: u8,
    completed: u8,
    cleaned: bool,
    reason: &'static str,
}

/// What the window saw besides the verdict: printed only when the leg fails,
/// so a red run says where it stopped and what held the receipt.
#[derive(Default)]
struct Detail {
    queues_before: (usize, usize),
    queues_after: (usize, usize),
    nested_refused: u64,
    context_violations: u64,
    blocked_epoch: u64,
    blocked_cached: u64,
    blocked_live_row: u64,
    parked: u64,
    admitted: u64,
    exited: u32,
}

fn emit(verdict: &Verdict, detail: &Detail) {
    let started = STARTED.load(Ordering::Acquire);
    let spinning = SPINNING.load(Ordering::Acquire);
    let backstops = BACKSTOPS.load(Ordering::Relaxed);
    let cpus = verdict.cpus;
    // Each online CPU is either held by the caller or runs a spinner.
    let spun = cpus.saturating_sub(verdict.held);
    let pass = verdict.reason.is_empty()
        && cpus >= 1
        && verdict.held <= 1
        && verdict.spawned == spun as usize
        && started == spun
        && spinning == spun
        && verdict.progressed == spun
        && verdict.retired_by == BootReclaimWatch::ByDaemon
        && verdict.latency_ms <= BOUND_MS
        && verdict.enqueued == 2
        && verdict.completed == 2
        && verdict.cleaned
        && backstops == 0;
    let retired_by = match verdict.retired_by {
        BootReclaimWatch::ByDaemon => "daemon",
        BootReclaimWatch::ByOtherDrain => "other",
        BootReclaimWatch::Pending => "none",
    };
    if !pass {
        serial_println!(
            "[RECLAIM_BUSY_CPU_ORACLE_DETAIL:{}:stage={}:pending_before={}:parked_before={}:pending_after={}:parked_after={}:nested_refused={}:context_violations={}:blocked_epoch={}:blocked_cached={}:blocked_live_row={}:parked={}:daemon_admitted={}:spinners_exited={}]",
            ARCH_TAG,
            STAGE.load(Ordering::Acquire),
            detail.queues_before.0,
            detail.queues_before.1,
            detail.queues_after.0,
            detail.queues_after.1,
            detail.nested_refused,
            detail.context_violations,
            detail.blocked_epoch,
            detail.blocked_cached,
            detail.blocked_live_row,
            detail.parked,
            detail.admitted,
            detail.exited,
        );
    }
    serial_println!(
        "[RECLAIM_BUSY_CPU_ORACLE:{}:cpus={}:held_cpus={}:spinners={}:started={}:spinning={}:progressed={}:retired_by={}:latency_ms={}:bound_ms={}:mechanism_ms={}:daemon_passes={}:enqueued={}:completed={}:cleaned={}:backstops={}:{}{}]",
        ARCH_TAG,
        cpus,
        verdict.held,
        verdict.spawned,
        started,
        spinning,
        verdict.progressed,
        retired_by,
        verdict.latency_ms,
        BOUND_MS,
        MECHANISM_MS,
        verdict.daemon_passes,
        verdict.enqueued,
        verdict.completed,
        u8::from(verdict.cleaned),
        backstops,
        if pass { "PASS" } else { "FAIL" },
        verdict.reason,
    );
}

/// The window's reclaim counters, read together.
fn reclaim_counters() -> [u64; 6] {
    use crate::tracing::providers::teardown as trace;
    [
        trace::RECLAIM_DRAIN_NESTED_REFUSED.aggregate(),
        trace::RECLAIM_CONTEXT_VIOLATIONS.aggregate(),
        trace::ROOT_PROOF_BLOCKED_EPOCH.aggregate(),
        trace::ROOT_PROOF_BLOCKED_CACHED.aggregate(),
        trace::ROOT_PROOF_BLOCKED_LIVE_ROW.aggregate(),
        trace::RECLAIM_PARKED.aggregate(),
    ]
}

/// The CPU the caller runs on, if it holds it with preemption disabled: no
/// other thread can be dispatched there until the caller lets it go.
fn caller_held_cpu() -> Option<usize> {
    #[cfg(target_arch = "x86_64")]
    use crate::arch_impl::PerCpuOps;
    #[cfg(target_arch = "aarch64")]
    let (count, cpu) = (
        crate::per_cpu_aarch64::context_count(),
        crate::arch_impl::aarch64::percpu::Aarch64PerCpu::cpu_id(),
    );
    #[cfg(target_arch = "x86_64")]
    let (count, cpu) = (
        crate::per_cpu::context_count(),
        crate::arch_impl::x86_64::percpu::X86PerCpu::cpu_id(),
    );
    (count != 0).then_some(cpu as usize)
}

/// Run the leg once and print `[RECLAIM_BUSY_CPU_ORACLE:...]`. Restores the
/// interrupt flag it found.
pub fn run() {
    HELD_CPU.store(
        caller_held_cpu().map_or(u64::MAX, |cpu| cpu as u64),
        Ordering::Release,
    );
    let interrupts_were_enabled = crate::arch_interrupts_enabled();
    if !interrupts_were_enabled {
        unsafe { arch_enable_interrupts() };
    }
    // As in `timer_wake_oracle`: the boot caller may be the idle task, which a
    // spinner would keep off its CPU; a kernel thread coordinates instead.
    match kthread_run(run_coordinator, "s26_coord") {
        Ok(handle) => {
            if kthread_join(&handle).is_err() {
                serial_println!(
                    "[RECLAIM_BUSY_CPU_ORACLE:{}:FAIL:reason=coordinator_join_failed]",
                    ARCH_TAG
                );
            }
        }
        Err(_) => serial_println!(
            "[RECLAIM_BUSY_CPU_ORACLE:{}:FAIL:reason=coordinator_spawn_failed]",
            ARCH_TAG
        ),
    }
    if !interrupts_were_enabled {
        unsafe { arch_disable_interrupts() };
    }
}

fn run_coordinator() {
    unsafe { arch_enable_interrupts() };
    OPEN.store(false, Ordering::Release);
    RUN.store(true, Ordering::Release);
    STARTED.store(0, Ordering::Release);
    SPINNING.store(0, Ordering::Release);
    EXITED.store(0, Ordering::Release);
    BACKSTOPS.store(0, Ordering::Release);
    STAGE.store(0, Ordering::Release);
    for spins in &SPINS {
        spins.store(0, Ordering::Relaxed);
    }

    let online_mask = scheduler::RetirementSnapshot::capture().online_mask;
    let held_cpu = HELD_CPU.load(Ordering::Acquire);
    let held_mask = if held_cpu < scheduler::MAX_CPUS as u64 {
        online_mask & (1 << held_cpu)
    } else {
        0
    };
    // The CPUs that get a spinner: online, and not held by the caller.
    let spin_mask = online_mask & !held_mask;
    let mut verdict = Verdict {
        cpus: online_mask.count_ones(),
        held: held_mask.count_ones(),
        spawned: 0,
        progressed: 0,
        retired_by: BootReclaimWatch::Pending,
        latency_ms: 0,
        daemon_passes: 0,
        enqueued: 0,
        completed: 0,
        cleaned: false,
        reason: "",
    };
    let mut detail = Detail {
        queues_before: process_task::boot_reclaim_queue_census(),
        ..Detail::default()
    };
    if !process_task::boot_reclaim_daemon_started() {
        verdict.reason = ":reason=no_daemon";
        emit(&verdict, &detail);
        return;
    }

    #[cfg(target_arch = "aarch64")]
    let image = crate::memory::process_memory::valid_executable_fixture();
    #[cfg(target_arch = "x86_64")]
    let image = crate::memory::process_memory::x86_valid_executable_fixture();
    // The row's exit's room, reserved outside PROCESS_MANAGER (E1-13c).
    let reclaim_room = crate::task::process_task::reserve_process_reclaim();
    let leader = {
        let mut manager_guard = crate::process::manager();
        manager_guard.as_mut().and_then(|manager| {
            reclaim_room.map_err(|_| "reclaim room refused")
                .and_then(|room| manager.create_process(alloc::string::String::from("reclaim_busy_leader"), &image, room))
                .ok()
        })
    };
    let Some(leader) = leader else {
        verdict.reason = ":reason=leader_create_failed";
        emit(&verdict, &detail);
        return;
    };
    let member = address_space_of(leader)
        .and_then(|(root, lifetime)| insert_clone_vm_member(root, &lifetime));
    let Some(member) = member else {
        let _ = retire_through_exit_path(leader);
        verdict.reason = ":reason=member_create_failed";
        emit(&verdict, &detail);
        return;
    };
    STAGE.store(1, Ordering::Release);

    // One spinner per CPU the caller does not hold, parked until each has
    // started so the creations are not slowed by spinners already holding
    // CPUs.
    let mut spinners = Vec::new();
    for cpu in 0..scheduler::MAX_CPUS {
        if spin_mask & (1 << cpu) == 0 {
            continue;
        }
        match kthread_run_on_cpu(move || spinner_body(cpu), "s26_spin", cpu) {
            Ok(handle) => spinners.push(handle),
            Err(_) => break,
        }
    }
    verdict.spawned = spinners.len();
    wait_until(
        || STARTED.load(Ordering::Acquire) as usize >= spinners.len(),
        START_BACKSTOP_MS,
    );
    STAGE.store(2, Ordering::Release);
    OPEN.store(true, Ordering::Release);
    // Repeat the unparks until each spinner reports itself spinning: one that
    // parked after a single unpark would otherwise stay parked.
    let deadline = now_ns().saturating_add(START_BACKSTOP_MS * 1_000_000);
    while (SPINNING.load(Ordering::Acquire) as usize) < spinners.len() {
        for handle in &spinners {
            kthread_unpark(handle);
        }
        if now_ns() >= deadline {
            BACKSTOPS.fetch_add(1, Ordering::Relaxed);
            break;
        }
        arch_halt_with_interrupts();
    }
    STAGE.store(3, Ordering::Release);

    // The window: a spinner on each CPU, only the daemon may drain.
    process_task::boot_set_reclaim_daemon_only(true);
    process_task::boot_reclaim_watch(member.as_u64());
    let spins_before: [u64; scheduler::MAX_CPUS] =
        core::array::from_fn(|cpu| SPINS[cpu].load(Ordering::Relaxed));
    let passes_before = process_task::boot_reclaim_daemon_passes();
    let admitted_before = process_task::boot_reclaim_daemon_admitted();
    let counters_before = reclaim_counters();
    let retired_at_start = now_ns();
    let member_retired = retire_through_exit_path(member);
    STAGE.store(4, Ordering::Release);
    if member_retired.is_ok() {
        verdict.enqueued += 1;
        if !reclaim_busy_window::wait_window(
            || process_task::boot_reclaim_watch_state() != BootReclaimWatch::Pending,
            RETIRE_BACKSTOP_MS,
        ) {
            BACKSTOPS.fetch_add(1, Ordering::Relaxed);
        }
    }
    let retired_at = now_ns();
    verdict.retired_by = process_task::boot_reclaim_watch_state();
    if verdict.retired_by != BootReclaimWatch::Pending {
        verdict.completed += 1;
    }
    verdict.latency_ms = retired_at.saturating_sub(retired_at_start) / 1_000_000;
    verdict.daemon_passes = process_task::boot_reclaim_daemon_passes().wrapping_sub(passes_before);
    verdict.progressed = (0..scheduler::MAX_CPUS)
        .filter(|&cpu| spin_mask & (1 << cpu) != 0)
        .filter(|&cpu| SPINS[cpu].load(Ordering::Relaxed) > spins_before[cpu])
        .count() as u32;
    let counters_after = reclaim_counters();
    let delta = |index: usize| counters_after[index].wrapping_sub(counters_before[index]);
    detail.nested_refused = delta(0);
    detail.context_violations = delta(1);
    detail.blocked_epoch = delta(2);
    detail.blocked_cached = delta(3);
    detail.blocked_live_row = delta(4);
    detail.parked = delta(5);
    detail.admitted = process_task::boot_reclaim_daemon_admitted().wrapping_sub(admitted_before);
    detail.queues_after = process_task::boot_reclaim_queue_census();
    process_task::boot_set_reclaim_daemon_only(false);
    process_task::boot_reclaim_watch(0);
    STAGE.store(5, Ordering::Release);

    RUN.store(false, Ordering::Release);
    // Join the spinners only once the exit count matches the spawn count, so
    // a spinner that did not run cannot hold the verdict back.
    let all_exited = wait_until(
        || EXITED.load(Ordering::Acquire) as usize >= spinners.len(),
        START_BACKSTOP_MS,
    );
    detail.exited = EXITED.load(Ordering::Acquire);
    if all_exited {
        for handle in &spinners {
            let _ = kthread_join(handle);
        }
    }
    STAGE.store(6, Ordering::Release);

    // Attempt leader retirement for the boot tests that follow; its receipt
    // holds its root until the member row is gone. Member completion is
    // counted only if observed in the first window, before changing the watch.
    // A late member completion is not awaited here. Queue
    // absence is insufficient: the drain removes a receipt before retiring it.
    process_task::boot_reclaim_watch(leader.as_u64());
    let leader_retired = retire_through_exit_path(leader);
    if leader_retired.is_ok() {
        verdict.enqueued += 1;
        if wait_until(
            || process_task::boot_reclaim_watch_state() != BootReclaimWatch::Pending,
            CLEANUP_BACKSTOP_MS,
        ) {
            verdict.completed += 1;
        }
    }
    process_task::boot_reclaim_watch(0);
    verdict.cleaned = verdict.enqueued == 2 && verdict.completed == 2;
    STAGE.store(7, Ordering::Release);
    if member_retired.is_err() {
        verdict.reason = ":reason=member_retire_failed";
    } else if leader_retired.is_err() {
        verdict.reason = ":reason=leader_retire_failed";
    }
    emit(&verdict, &detail);
}
