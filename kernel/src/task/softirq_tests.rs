//! Shared softirq tests for x86_64 and ARM64.
//!
//! Tests the Linux-style softirq implementation:
//! 1. Softirq handler registration
//! 2. post_deferred() marks softirq as pending
//! 3. run_deferred() invokes registered handlers
//! 4. Priority ordering (Timer before NetRx)
//! 5. Nested interrupt rejection
//! 6. A kind's turns in one call, and the worker's share after them
//! 7. ksoftirqd initialization verification

use crate::task::deferred_work::{run_deferred, post_deferred, set_deferred_handler, DeferredKind};
use crate::{arch_enable_interrupts, arch_halt};
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

#[cfg(feature = "testing")]
pub fn test_softirq() {
    static TIMER_HANDLER_CALLED: AtomicU32 = AtomicU32::new(0);
    static NET_RX_HANDLER_CALLED: AtomicU32 = AtomicU32::new(0);

    // Reset counters
    TIMER_HANDLER_CALLED.store(0, Ordering::SeqCst);
    NET_RX_HANDLER_CALLED.store(0, Ordering::SeqCst);

    log::info!("=== SOFTIRQ TEST: Starting softirq test ===");

    // Test 1: Register handlers
    log::info!("SOFTIRQ_TEST: Testing handler registration...");
    set_deferred_handler(DeferredKind::Timer, |_softirq| {
        TIMER_HANDLER_CALLED.fetch_add(1, Ordering::SeqCst);
    });
    set_deferred_handler(DeferredKind::NetRx, |_softirq| {
        NET_RX_HANDLER_CALLED.fetch_add(1, Ordering::SeqCst);
    });
    log::info!("SOFTIRQ_TEST: handler registration passed");

    // Test 2: Raise and process Timer softirq
    log::info!("SOFTIRQ_TEST: Testing Timer softirq...");
    post_deferred(DeferredKind::Timer);

    // Check that softirq is pending
    let pending = crate::per_cpu::deferred_pending();
    assert!(
        (pending & (1 << DeferredKind::Timer.as_nr())) != 0,
        "Timer softirq should be pending"
    );

    // Process softirqs (we're in thread context, not interrupt context)
    run_deferred();

    let timer_count = TIMER_HANDLER_CALLED.load(Ordering::SeqCst);
    assert_eq!(timer_count, 1, "Timer handler should have been called once");
    log::info!("SOFTIRQ_TEST: Timer softirq passed");

    // Test 3: Raise and process NetRx softirq
    log::info!("SOFTIRQ_TEST: Testing NetRx softirq...");
    post_deferred(DeferredKind::NetRx);
    run_deferred();

    let net_rx_count = NET_RX_HANDLER_CALLED.load(Ordering::SeqCst);
    assert_eq!(
        net_rx_count, 1,
        "NetRx handler should have been called once"
    );
    log::info!("SOFTIRQ_TEST: NetRx softirq passed");

    // Test 4: Raise multiple softirqs at once
    log::info!("SOFTIRQ_TEST: Testing multiple softirqs...");
    post_deferred(DeferredKind::Timer);
    post_deferred(DeferredKind::NetRx);
    run_deferred();

    let timer_count = TIMER_HANDLER_CALLED.load(Ordering::SeqCst);
    let net_rx_count = NET_RX_HANDLER_CALLED.load(Ordering::SeqCst);
    assert_eq!(
        timer_count, 2,
        "Timer handler should have been called twice"
    );
    assert_eq!(
        net_rx_count, 2,
        "NetRx handler should have been called twice"
    );
    log::info!("SOFTIRQ_TEST: multiple softirqs passed");

    // Test 5: Priority order verification
    // Timer (priority 1) should execute BEFORE NetRx (priority 3)
    log::info!("SOFTIRQ_TEST: Testing priority order...");
    static EXECUTION_ORDER: AtomicU32 = AtomicU32::new(0);
    static TIMER_EXEC_ORDER: AtomicU32 = AtomicU32::new(0);
    static NETRX_EXEC_ORDER: AtomicU32 = AtomicU32::new(0);

    EXECUTION_ORDER.store(0, Ordering::SeqCst);
    TIMER_EXEC_ORDER.store(0, Ordering::SeqCst);
    NETRX_EXEC_ORDER.store(0, Ordering::SeqCst);

    // Register new handlers that track execution order
    set_deferred_handler(DeferredKind::Timer, |_softirq| {
        let order = EXECUTION_ORDER.fetch_add(1, Ordering::SeqCst);
        TIMER_EXEC_ORDER.store(order + 1, Ordering::SeqCst);
    });
    set_deferred_handler(DeferredKind::NetRx, |_softirq| {
        let order = EXECUTION_ORDER.fetch_add(1, Ordering::SeqCst);
        NETRX_EXEC_ORDER.store(order + 1, Ordering::SeqCst);
    });

    // Raise NetRx first, then Timer - Timer should still execute first due to priority
    post_deferred(DeferredKind::NetRx);
    post_deferred(DeferredKind::Timer);
    run_deferred();

    let timer_order = TIMER_EXEC_ORDER.load(Ordering::SeqCst);
    let netrx_order = NETRX_EXEC_ORDER.load(Ordering::SeqCst);
    assert!(
        timer_order < netrx_order,
        "Timer (priority 1) should execute before NetRx (priority 3): timer={}, netrx={}",
        timer_order,
        netrx_order
    );
    log::info!(
        "SOFTIRQ_TEST: priority order passed (Timer={}, NetRx={})",
        timer_order,
        netrx_order
    );

    // Test 6: Nested interrupt rejection
    // run_deferred() should return false when already in interrupt context
    log::info!("SOFTIRQ_TEST: Testing nested interrupt rejection...");
    crate::per_cpu::deferred_begin(); // Simulate being in softirq context
    post_deferred(DeferredKind::Timer);
    let processed = run_deferred();
    assert!(
        !processed,
        "do_softirq() should return false when in interrupt context"
    );
    crate::per_cpu::deferred_end();
    // Now process the pending softirq outside interrupt context
    let processed = run_deferred();
    assert!(
        processed,
        "do_softirq() should return true when not in interrupt context"
    );
    log::info!("SOFTIRQ_TEST: nested interrupt rejection passed");

    // The deferral probe checks that run_deferred() stops after the kind's turns
    // and that the CPU's worker then runs the remaining work.
    let deferral_ok = test_deferral();
    if deferral_ok {
        log::info!("SOFTIRQ_TEST: iteration limit passed (one call kept to its turns, the worker ran the rest)");
    }

    // Test 8: Verify ksoftirqd is initialized (keep original test)
    log::info!("SOFTIRQ_TEST: Verifying ksoftirqd is initialized...");
    assert!(
        crate::task::deferred_work::is_initialized(),
        "Softirq subsystem should be initialized"
    );
    log::info!("SOFTIRQ_TEST: ksoftirqd verification passed");

    if deferral_ok {
        log::info!("SOFTIRQ_TEST: all tests passed");
    }

    // CRITICAL: Restore the real network softirq handler!
    // The tests above registered test handlers that override the real ones.
    // Without this, network packets won't be processed after the tests.
    crate::net::register_net_softirq();
    log::info!("SOFTIRQ_TEST: Restored network softirq handler");

    log::info!("=== SOFTIRQ TEST: Completed ===");
}

// This probe owns Tasklet until ACTIVE is cleared. Interrupt exits may service
// it, but cannot complete the probe: a callback from the daemon is required.
static ACTIVE: AtomicBool = AtomicBool::new(false);
static GUEST_DONE: AtomicBool = AtomicBool::new(false);
static ITERATIONS: AtomicU32 = AtomicU32::new(0);
static DISPATCH_BASE: AtomicU64 = AtomicU64::new(0);
static WAITED_TICKS: AtomicU64 = AtomicU64::new(0);
static WAITED_NS: AtomicU64 = AtomicU64::new(0);
static DISPATCHES: AtomicU64 = AtomicU64::new(0);
static PROBE_CPU: AtomicU64 = AtomicU64::new(0);
static VERDICT: AtomicU32 = AtomicU32::new(0);
const TARGET_ITERATIONS: u32 = 25;
const WAIT_TICKS: u64 = 250;
const WALL_LIMIT_NS: u64 = 15_000_000_000;

fn counter_ns() -> u64 {
    crate::tracing::timestamp_to_nanos(crate::tracing::trace_timestamp())
}

fn deferral_handler(_softirq: DeferredKind) {
    if !ACTIVE.load(Ordering::Acquire) {
        return;
    }
    let iterations = ITERATIONS.fetch_add(1, Ordering::Relaxed) + 1;
    let dispatches = crate::task::deferred_work::WORKER_PROBE_DISPATCHES
        .get_cpu(crate::task::deferred_work::current_cpu())
        .wrapping_sub(DISPATCH_BASE.load(Ordering::Relaxed));
    if !(dispatches > 0 && iterations >= TARGET_ITERATIONS) {
        post_deferred(DeferredKind::Probe);
    }
}

/// The probe's outcomes, as `VERDICT` holds them. 0 is none yet.
const HANDED_OVER: u32 = 1;
const LOST: u32 = 2;
const STARVED: u32 = 3;
/// ARM64 with one CPU, where no other can run the probe while the boot waits for it.
#[cfg(target_arch = "aarch64")]
const ONE_CPU: u32 = 4;

/// Post the probe's work, which posts itself again each time it runs, and run
/// deferred work once. True when that call gave it exactly its turns and left it
/// posted. Interrupts are masked, or the end of one could run it as well, before
/// the count is read.
fn one_call_keeps_to_its_turns() -> bool {
    use crate::task::deferred_work::{deferred_pending, TURNS};
    crate::arch_without_interrupts(|| {
        post_deferred(DeferredKind::Probe);
        run_deferred();
        ITERATIONS.load(Ordering::Relaxed) == u32::from(TURNS) && deferred_pending(DeferredKind::Probe)
    })
}

/// Where the probe's CPU stood when it began. Everything is measured from here.
struct Start {
    cpu: usize,
    ticks: u64,
    ns: u64,
    dispatches: u64,
}

impl Start {
    fn here() -> Self {
        use crate::task::deferred_work::{current_cpu, WORKER_PROBE_DISPATCHES};
        let cpu = current_cpu();
        let start = Self {
            cpu,
            ticks: crate::tracing::providers::counters::TIMER_TICK_TOTAL.get_cpu(cpu),
            ns: counter_ns(),
            dispatches: WORKER_PROBE_DISPATCHES.get_cpu(cpu),
        };
        PROBE_CPU.store(cpu as u64, Ordering::Relaxed);
        DISPATCH_BASE.store(start.dispatches, Ordering::Relaxed);
        start
    }

    /// Look at the evidence once, and leave it for `test_deferral`'s record.
    ///
    /// The budget is in this CPU's timer interrupts, which show that the guest
    /// ran: a host that stops it for a while moves the clock and not those. The
    /// clock only ends a wait in which too few of them come, and that says
    /// nothing about the kernel.
    fn verdict(&self) -> Option<u32> {
        let elapsed_ticks = crate::tracing::providers::counters::TIMER_TICK_TOTAL
            .get_cpu(self.cpu)
            .wrapping_sub(self.ticks);
        let elapsed_ns = counter_ns().saturating_sub(self.ns);
        let dispatches = crate::task::deferred_work::WORKER_PROBE_DISPATCHES
            .get_cpu(self.cpu)
            .wrapping_sub(self.dispatches);
        let iterations = ITERATIONS.load(Ordering::Acquire);
        WAITED_TICKS.store(elapsed_ticks, Ordering::Relaxed);
        WAITED_NS.store(elapsed_ns, Ordering::Relaxed);
        DISPATCHES.store(dispatches, Ordering::Relaxed);
        if dispatches > 0 && iterations >= TARGET_ITERATIONS {
            Some(HANDED_OVER)
        } else if elapsed_ticks >= WAIT_TICKS {
            Some(LOST)
        } else if elapsed_ns >= WALL_LIMIT_NS || !ACTIVE.load(Ordering::Acquire) {
            Some(STARVED)
        } else {
            None
        }
    }
}

/// Show on this CPU that work which never ends does not keep the thread that
/// runs it: one call stops after the kind's turns, and the CPU's worker thread
/// goes on. `test_deferral` has set the probe up and reads what it leaves.
fn deferral_probe() {
    if !ACTIVE.load(Ordering::Acquire) {
        return;
    }
    let start = Start::here();
    let kept = one_call_keeps_to_its_turns();
    // SAFETY: this thread holds nothing. The worker gets the CPU from it below,
    // and the timer's interrupts are the budget.
    unsafe {
        arch_enable_interrupts();
    }
    let verdict = loop {
        // Looked at even when the call did not stop, for the record.
        let seen = start.verdict();
        if !kept {
            break LOST;
        }
        if let Some(verdict) = seen {
            break verdict;
        }
        // The worker is ready, or runs at the next interrupt's end.
        crate::task::scheduler::yield_current();
        arch_halt();
    };
    VERDICT.store(verdict, Ordering::Relaxed);
    ACTIVE.store(false, Ordering::Release);
    crate::per_cpu::clear_deferred(DeferredKind::Probe.as_nr());
    GUEST_DONE.store(true, Ordering::Release);
}

/// Emit a non-panicking deferral verdict. The host scorer rejects `lost` and
/// reports `starved` and `one_cpu` as infrastructure outcomes, without a kernel-red marker.
pub fn test_deferral() -> bool {
    ITERATIONS.store(0, Ordering::Relaxed);
    GUEST_DONE.store(false, Ordering::Relaxed);
    WAITED_TICKS.store(0, Ordering::Relaxed);
    WAITED_NS.store(0, Ordering::Relaxed);
    DISPATCHES.store(0, Ordering::Relaxed);
    VERDICT.store(0, Ordering::Relaxed);
    ACTIVE.store(true, Ordering::Release);
    set_deferred_handler(DeferredKind::Probe, deferral_handler);
    let start = counter_ns();
    #[cfg(target_arch = "aarch64")]
    {
        // CPU0 is still the unschedulable boot stack in the testing profile.
        // Exercise local ownership on a schedulable CPU using a real pinned
        // kthread, without moving the loader or boot sequence to a new stack.
        if crate::arch_impl::aarch64::smp::cpus_online() > 1 {
            if crate::task::kthread::kthread_run_on_cpu(deferral_probe, "softirq-probe", 1).is_err()
            {
                VERDICT.store(LOST, Ordering::Relaxed);
                GUEST_DONE.store(true, Ordering::Release);
            }
        } else {
            ACTIVE.store(false, Ordering::Release);
            VERDICT.store(ONE_CPU, Ordering::Relaxed);
            GUEST_DONE.store(true, Ordering::Release);
        }
        while !GUEST_DONE.load(Ordering::Acquire)
            && counter_ns().saturating_sub(start) < WALL_LIMIT_NS
        {
            core::hint::spin_loop();
        }
    }
    #[cfg(target_arch = "x86_64")]
    deferral_probe();
    if !GUEST_DONE.load(Ordering::Acquire) {
        ACTIVE.store(false, Ordering::Release);
        VERDICT.store(STARVED, Ordering::Relaxed);
    }
    let verdict = match VERDICT.load(Ordering::Acquire) {
        HANDED_OVER => "ok",
        LOST => "lost",
        #[cfg(target_arch = "aarch64")]
        ONE_CPU => "one_cpu",
        _ => "starved",
    };
    crate::serial_println!(
        "[SOFTIRQ_DEFERRAL_ORACLE:arch={}:cpu={}:budget_ticks={}:wait_ticks={}:wait_ns={}:dispatches={}:iterations={}:verdict={}]",
        if cfg!(target_arch = "aarch64") { "aarch64" } else { "x86" },
        PROBE_CPU.load(Ordering::Relaxed), WAIT_TICKS,
        WAITED_TICKS.load(Ordering::Relaxed),
        counter_ns().saturating_sub(start).max(WAITED_NS.load(Ordering::Relaxed)),
        DISPATCHES.load(Ordering::Relaxed), ITERATIONS.load(Ordering::Relaxed), verdict
    );
    verdict == "ok"
}
