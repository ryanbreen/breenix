//! Deferred work: what an interrupt handler puts off until its interrupt is
//! over.
//!
//! A handler posts a kind of work on its CPU, which sets one bit of a per-CPU
//! word. The same CPU runs it, by calling that kind's one handler:
//!
//! * at the end of the interrupt, when the interrupted code allows it,
//! * at the release of the hold that did not allow it (`per_cpu`), or
//! * in the CPU's worker thread, once a kind has had its `TURNS` and is posted
//!   again.
//!
//! The word belongs to one CPU, so posting takes no lock and allocates
//! nothing, and a kind never runs twice at once on one CPU. It can run on two
//! CPUs at once, so a handler locks what it shares.

use super::kthread::{kthread_park_if, kthread_run_on_cpu, kthread_unpark, KthreadHandle};
use super::scheduler::{self, MAX_CPUS};
use crate::arch_impl::context_count::BARS_DEFERRED;
use crate::per_cpu;
use core::sync::atomic::{AtomicBool, AtomicPtr, Ordering};

/// The kinds of work that can be posted, in the order in which they run. The
/// value is the kind's bit in the per-CPU word.
///
/// Timers come first: their work is a moment's (it generates signals and wakes
/// sleepers) and its delay is what a program measures. Received packets can
/// take a whole pass's time, and more arrive meanwhile. USB waiters are
/// woken after them, since a person typing does not notice the difference. The
/// tests' probe is last, so that it delays nothing real.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum DeferredKind {
    Timer = 0,
    NetRx = 1,
    UsbWake = 2,
    Probe = 3,
}

impl DeferredKind {
    /// Each kind, at the index of its bit.
    const ALL: [Self; 4] = [Self::Timer, Self::NetRx, Self::UsbWake, Self::Probe];

    pub fn as_nr(&self) -> u32 {
        *self as u32
    }
}

pub type DeferredHandler = fn(DeferredKind);

/// The bits of the per-CPU word that stand for a kind.
const EVERY_KIND: u32 = (1 << DeferredKind::ALL.len()) - 1;

/// The bit of the per-CPU word that says that `NetRx` is posted for nothing but
/// packets that this host sent to itself (`withdrawable`). It stands for no
/// kind, and any other post of `NetRx` clears it.
const RX_OWN: u32 = 8;

/// How often one call runs the same kind. A kind that is posted once more after
/// that comes in as fast as it is handled, so it goes on in the worker thread,
/// which shares the CPU with the threads that the call keeps waiting.
///
/// The number is a full receive queue's worth, for the kind that has the most to
/// do. A run of `NetRx` takes at most 64 frames (`net`), and the PCI network
/// device's queue holds 256 (`net_pci`), so a burst that fits the queue needs no
/// thread switch. A run of another kind does all that is posted, and a second
/// one what came meanwhile.
///
/// Each kind has its own turns: a flood of packets that has used its up does not
/// send the timers to the worker with it.
pub(crate) const TURNS: u8 = 4;

#[cfg(any(feature = "testing", feature = "boot_tests"))]
pub(crate) static WORKER_PROBE_DISPATCHES: crate::tracing::counter::TraceCounter =
    crate::tracing::counter::TraceCounter::new(
        "WORKER_PROBE_DISPATCHES",
        "Probe callbacks run by a worker thread",
    );

/// Each kind's handler, null until it is set.
static HANDLERS: [AtomicPtr<()>; DeferredKind::ALL.len()] =
    [const { AtomicPtr::new(core::ptr::null_mut()) }; DeferredKind::ALL.len()];

/// Each CPU's worker thread, set once when it is started.
static WORKERS: [spin::Once<KthreadHandle>; MAX_CPUS] = [const { spin::Once::new() }; MAX_CPUS];

static INITIALIZED: AtomicBool = AtomicBool::new(false);

/// The CPU this runs on. The caller keeps itself there while it uses the answer.
pub(crate) fn current_cpu() -> usize {
    #[cfg(target_arch = "x86_64")]
    return per_cpu::cpu_id();
    #[cfg(target_arch = "aarch64")]
    return crate::arch_impl::aarch64::percpu::Aarch64PerCpu::cpu_id() as usize;
}

/// Set the function that runs `kind`. A later one replaces it.
pub fn set_deferred_handler(kind: DeferredKind, handler: DeferredHandler) {
    HANDLERS[kind as usize].store(handler as *mut (), Ordering::Release);
}

fn handler(kind: DeferredKind) -> Option<DeferredHandler> {
    let handler = HANDLERS[kind as usize].load(Ordering::Acquire);
    if handler.is_null() {
        return None;
    }
    // SAFETY: only `set_deferred_handler` stores here, and it stores a
    // `DeferredHandler`.
    Some(unsafe { core::mem::transmute::<*mut (), DeferredHandler>(handler) })
}

/// Have this CPU run `kind` soon. Posting a kind that is already posted adds
/// nothing. Interrupt handlers and threads call it, in any context.
#[inline]
pub fn post_deferred(kind: DeferredKind) {
    per_cpu::post_deferred(kind.as_nr());
    if kind == DeferredKind::NetRx {
        per_cpu::clear_deferred(RX_OWN);
    }
}

/// `post`, which posts `NetRx` for packets that this host sent to itself and for
/// nothing else, so that a sender that then delivers them all can take it back
/// (`withdraw`).
#[inline]
pub(crate) fn withdrawable(post: impl FnOnce()) {
    crate::arch_without_interrupts(|| {
        let own = !deferred_pending(DeferredKind::NetRx) || own_packets_only();
        post();
        if own {
            per_cpu::post_deferred(RX_OWN);
        }
    });
}

fn own_packets_only() -> bool {
    per_cpu::deferred_pending() & (1 << RX_OWN) != 0
}

/// Take back what was posted `withdrawable` on this CPU, now that the packets
/// have been delivered, so that `NetRx` does not run to find nothing. It stays
/// posted when anything else wants it, and when `left` still finds work: an
/// interrupt can bring either until the bit is clear.
///
/// The caller keeps itself on this CPU.
pub(crate) fn withdraw(left: impl FnOnce() -> bool) {
    if !deferred_pending(DeferredKind::NetRx) || !own_packets_only() {
        return;
    }
    per_cpu::clear_deferred(DeferredKind::NetRx.as_nr());
    if !own_packets_only() || left() {
        per_cpu::post_deferred(DeferredKind::NetRx.as_nr());
    } else {
        per_cpu::clear_deferred(RX_OWN);
    }
}

/// Whether `kind` is posted on this CPU and has not started yet.
pub fn deferred_pending(kind: DeferredKind) -> bool {
    posted() & (1 << kind.as_nr()) != 0
}

/// The work posted on this CPU.
#[inline]
fn posted() -> u32 {
    per_cpu::deferred_pending() & EVERY_KIND
}

/// One call's work: the turns that each kind still has in it.
struct Round {
    turns_left: [u8; DeferredKind::ALL.len()],
    /// For the probe's count of what the worker ran.
    #[cfg(any(feature = "testing", feature = "boot_tests"))]
    in_worker: bool,
}

impl Round {
    const fn new(in_worker: bool) -> Self {
        #[cfg(not(any(feature = "testing", feature = "boot_tests")))]
        let _ = in_worker;
        Self {
            turns_left: [TURNS; DeferredKind::ALL.len()],
            #[cfg(any(feature = "testing", feature = "boot_tests"))]
            in_worker,
        }
    }

    /// The first posted kind, in the kinds' order, that has a turn left.
    #[inline]
    fn next(&self) -> Option<DeferredKind> {
        let posted = posted();
        DeferredKind::ALL
            .into_iter()
            .find(|&kind| posted & (1 << kind.as_nr()) != 0 && self.turns_left[kind as usize] != 0)
    }

    /// Run one kind after another until `next` finds none. The caller has marked
    /// this CPU as running deferred work.
    ///
    /// The word is read before each run, so a timer that expires while packets
    /// are handled waits for one run and not for the rest of the round. A kind's
    /// bit is cleared before its handler runs, so what is posted while the
    /// handler runs is not lost: it sets the bit again, for the kind's next turn.
    fn run(&mut self) {
        while let Some(kind) = self.next() {
            self.turns_left[kind as usize] -= 1;
            per_cpu::clear_deferred(kind.as_nr());
            if kind == DeferredKind::NetRx {
                per_cpu::clear_deferred(RX_OWN);
            }
            #[cfg(any(feature = "testing", feature = "boot_tests"))]
            if self.in_worker && kind == DeferredKind::Probe {
                WORKER_PROBE_DISPATCHES.increment();
            }
            if let Some(handler) = handler(kind) {
                RUNS.note(current_cpu(), kind as usize);
                handler(kind);
            }
        }
    }
}

/// How often each CPU ran each kind.
static RUNS: crate::irq_count::IrqCounts<MAX_CPUS, { DeferredKind::ALL.len() }> =
    crate::irq_count::IrqCounts::new();

/// How often `cpu` ran the soft interrupt that proc_softirqs(5) calls `name`.
/// USB waiters are what a tasklet does there. Breenix defers no other work.
pub fn softirqs(cpu: usize, name: &str) -> u64 {
    let kind = match name {
        "TIMER" => DeferredKind::Timer,
        "NET_RX" => DeferredKind::NetRx,
        "TASKLET" => DeferredKind::UsbWake,
        _ => return 0,
    };
    RUNS.get(cpu, kind as usize)
}

/// Run a round, with interrupts as the caller has them. False when no kind ran.
///
/// The word is read again after this CPU has stopped running deferred work: an
/// interrupt that came before that posted its work and left it to this loop,
/// and one that comes after it runs its own.
fn run_round(in_worker: bool) -> bool {
    let mut round = Round::new(in_worker);
    let mut ran = false;
    while round.next().is_some() {
        per_cpu::deferred_begin();
        round.run();
        per_cpu::deferred_end();
        ran = true;
    }
    ran
}

/// Whether deferred work may start in this CPU's present context.
#[inline]
fn may_run() -> bool {
    per_cpu::context_count() & BARS_DEFERRED == 0
}

/// Run what is posted on this CPU. False when nothing was, or when this CPU
/// already serves an interrupt or holds deferred work off. The handlers run
/// with interrupts as the caller has them.
pub fn run_deferred() -> bool {
    if posted() == 0 || !may_run() {
        return false;
    }
    let ran = run_round(false);
    if posted() != 0 {
        wake_worker();
    }
    ran
}

/// `run_deferred` for the end of an interrupt, with interrupts open while the
/// handlers run and masked again when it returns. An interrupt was taken, so
/// the interrupted code had them open, and the controller has completed it.
#[cfg(target_arch = "aarch64")]
pub(crate) fn run_deferred_after_interrupt() {
    use crate::arch_impl::aarch64::irq_mask_account;
    if posted() == 0 || !may_run() {
        return;
    }
    // Marked here and not by `run_round`, whose marks would leave moments
    // with interrupts open and the count at the interrupted thread's: an
    // interrupt could then switch it out in the middle of this one's exit.
    let mut round = Round::new(false);
    while round.next().is_some() {
        per_cpu::deferred_begin();
        irq_mask_account::closing();
        // SAFETY: opens IRQ and FIQ, which the interrupted code had open.
        unsafe { core::arch::asm!("msr daifclr, #3", options(nostack, preserves_flags)) };
        round.run();
        // SAFETY: masks them again for the rest of the interrupt's exit.
        unsafe { core::arch::asm!("msr daifset, #3", options(nostack, preserves_flags)) };
        irq_mask_account::opened();
        per_cpu::deferred_end();
    }
    if posted() != 0 {
        wake_worker();
    }
}

/// Wake this CPU's worker for what is still posted. Before `WORKERS` has it,
/// `start_deferred_workers` does that once it is there.
#[cold]
fn wake_worker() {
    if let Some(worker) = WORKERS[current_cpu()].get() {
        kthread_unpark(worker);
    }
}

/// A CPU's worker thread. It parks while nothing is posted: `kthread_park_if`
/// publishes that it is about to sleep before it asks, so a post that comes in
/// between is either seen here or wakes it.
fn worker() {
    loop {
        kthread_park_if(|| posted() == 0);
        run_round(true);
        if posted() != 0 {
            // More came than one round takes: a thread that waits for this CPU
            // gets it at the next interrupt.
            scheduler::set_resched_wanted();
        }
    }
}

/// Set deferred work up, once kernel threads can be created.
pub fn init_deferred_work() {
    start_deferred_workers();
    INITIALIZED.store(true, Ordering::Release);
    log::info!("SOFTIRQ_INIT: Softirq subsystem initialized");
}

/// Start the worker of each online CPU that has none. The boot CPU calls it,
/// so two calls never overlap.
///
/// On ARM64 the boot CPU cannot switch threads until `kernel_main` gives up its
/// hold. A worker queued there before that would count as a thread that waits
/// for a CPU all through boot, so it is started by the call after the release.
pub fn start_deferred_workers() {
    for (cpu, slot) in WORKERS.iter().enumerate() {
        if slot.get().is_some() || !is_online(cpu) {
            continue;
        }
        #[cfg(target_arch = "aarch64")]
        if cpu == 0 && crate::per_cpu_aarch64::context_count() != 0 {
            continue;
        }
        let Ok(name) = super::fallible::try_format(format_args!("deferred/{cpu}")) else {
            log::error!("deferred work: no memory for CPU {cpu}'s worker");
            continue;
        };
        match kthread_run_on_cpu(worker, &name, cpu) {
            Ok(handle) => {
                // It may have run and parked before now, and an interrupt that
                // then left work over found no worker to wake. Awake, it looks
                // at what is posted before it parks again.
                kthread_unpark(slot.call_once(|| handle));
            }
            // Its work still runs at the end of interrupts, a round at a time.
            Err(error) => log::error!("deferred work: no worker for CPU {cpu}: {error:?}"),
        }
    }
}

fn is_online(cpu: usize) -> bool {
    #[cfg(target_arch = "x86_64")]
    return crate::arch_impl::x86_64::smp::is_cpu_online(cpu);
    #[cfg(target_arch = "aarch64")]
    return crate::arch_impl::aarch64::smp::is_cpu_online(cpu);
}

pub fn is_initialized() -> bool {
    INITIALIZED.load(Ordering::Acquire)
}
