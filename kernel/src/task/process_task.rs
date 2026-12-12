//! Process-Task Integration
//!
//! This module bridges the gap between the Process Manager and the Task Scheduler,
//! allowing processes to be scheduled as tasks.

use crate::ipc::fd::FileDescriptor;
use crate::memory::process_memory::AbandonReason;
use crate::process::ProcessId;
use crate::task::scheduler;
use crate::task::thread::{Thread, ThreadPrivilege};
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

const DEFERRED_FAULT_EXIT_SLOTS: usize = 16;
const DEFERRED_FAULT_EXIT_EMPTY: u64 = 0;

struct DeferredFaultExitBuffer {
    slots: [AtomicU64; DEFERRED_FAULT_EXIT_SLOTS],
}

unsafe impl Sync for DeferredFaultExitBuffer {}

impl DeferredFaultExitBuffer {
    const fn new() -> Self {
        Self {
            slots: [const { AtomicU64::new(DEFERRED_FAULT_EXIT_EMPTY) }; DEFERRED_FAULT_EXIT_SLOTS],
        }
    }

    fn push(&self, tid: u64) -> bool {
        for slot in &self.slots {
            if slot
                .compare_exchange(
                    DEFERRED_FAULT_EXIT_EMPTY,
                    tid,
                    Ordering::AcqRel,
                    Ordering::Relaxed,
                )
                .is_ok()
            {
                return true;
            }
        }
        crate::trace_count!(crate::tracing::providers::teardown::DEFERRED_FAULT_RING_DROPPED);
        false
    }

    #[cfg(target_arch = "x86_64")]
    fn is_empty(&self) -> bool {
        self.slots
            .iter()
            .all(|slot| slot.load(Ordering::Acquire) == DEFERRED_FAULT_EXIT_EMPTY)
    }

    /// Take each queued exit and hand it to `each`, without collecting them.
    fn drain(&self, mut each: impl FnMut(u64)) {
        for slot in &self.slots {
            let tid = slot.swap(DEFERRED_FAULT_EXIT_EMPTY, Ordering::AcqRel);
            if tid != DEFERRED_FAULT_EXIT_EMPTY {
                each(tid);
            }
        }
    }
}

static DEFERRED_FAULT_EXIT_BUFFERS: [DeferredFaultExitBuffer; scheduler::MAX_CPUS] =
    [const { DeferredFaultExitBuffer::new() }; scheduler::MAX_CPUS];

/// Deferred fault exits that found their CPU's ring full. Locked only with
/// interrupts masked, and the heap masks interrupts while it is held, so a
/// fault handler can push here whatever it interrupted.
static DEFERRED_FAULT_EXIT_OVERFLOW: spin::Mutex<alloc::vec::Vec<u64>> =
    spin::Mutex::new(alloc::vec::Vec::new());

fn spill_fault_exit(thread_id: u64) -> bool {
    crate::arch_without_interrupts(|| {
        let mut overflow = DEFERRED_FAULT_EXIT_OVERFLOW.lock();
        if overflow.try_reserve(1).is_err() {
            return false;
        }
        overflow.push(thread_id);
        true
    })
}

#[cfg(target_arch = "x86_64")]
fn fault_exits_pending() -> bool {
    !DEFERRED_FAULT_EXIT_BUFFERS.iter().all(|buf| buf.is_empty())
        || crate::arch_without_interrupts(|| !DEFERRED_FAULT_EXIT_OVERFLOW.lock().is_empty())
        || UNQUEUED_FATAL_EXITS.load(Ordering::Acquire)
}

/// Some row carries a fatal exit its signal delivery could not queue
/// (`Process::unqueued_fatal_exit`).
static UNQUEUED_FATAL_EXITS: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);

/// A fatal signal's deferred exit could not be queued and was left on its
/// row (`Process::unqueued_fatal_exit`): have the deferred-exit drain look
/// for it. Takes no lock and allocates nothing.
pub fn note_unqueued_fatal_exit() {
    UNQUEUED_FATAL_EXITS.store(true, Ordering::Release);
    // Published above; any CPU's next return drains it
    // (`return_work::FAULT_EXITS`).
    #[cfg(target_arch = "aarch64")]
    crate::arch_impl::aarch64::return_work::post_all(crate::arch_impl::aarch64::return_work::FAULT_EXITS);
    #[cfg(target_arch = "x86_64")]
    if let Some(daemon) = FAULT_EXIT_DAEMON.get() {
        crate::task::kthread::kthread_unpark(daemon);
    }
}

pub(crate) struct PendingProcessReclaim {
    pid: u64,
    page_table: Option<alloc::boxed::Box<crate::memory::process_memory::ProcessPageTable>>,
    old_page_tables:
        alloc::vec::Vec<alloc::boxed::Box<crate::memory::process_memory::ProcessPageTable>>,
    after_epoch: scheduler::RetirementFence,
    last_pass: u32,
    proof_failures: u8,
    parked: Option<ParkRecord>,
    /// The room on the queue its row held from before it was published
    /// (`exit_reclaim_room`), or that an exec held for its superseded roots.
    /// It stays with the receipt until the receipt is dropped: spent while the
    /// receipt is queued, held again while the drain has it out of the queue
    /// (`taken_from_queue`) or parked (E1-13c).
    room: Option<ReclaimRoom>,
}

#[derive(Clone, Copy)]
struct ParkRecord {
    fence_at_park: scheduler::RetirementFence,
    row_epoch_at_park: u64,
    age_epoch_sum_at_park: u64,
}

#[derive(Clone, Copy, Default)]
struct RootProof {
    blocked_epoch: bool,
    blocked_hw: bool,
    blocked_shadow: bool,
    blocked_cached: bool,
    blocked_live_row: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RootBlocker {
    Epoch,
    Hardware,
    Shadow,
    Cached,
    LiveRow,
}

#[derive(Clone, Copy)]
enum UnparkReason {
    Epoch,
    Row,
    Age,
}

#[inline(always)]
fn roots_match(left: u64, right: u64) -> bool {
    #[cfg(target_arch = "aarch64")]
    {
        crate::arch_impl::aarch64::ttbr0::roots_match(left, right)
    }
    #[cfg(target_arch = "x86_64")]
    {
        left != 0 && right != 0 && (left & !0xfff) == (right & !0xfff)
    }
}

#[cfg(target_arch = "aarch64")]
#[inline(always)]
fn local_hardware_root() -> u64 {
    crate::arch_impl::aarch64::ttbr0::local_ttbr0_root()
}

#[cfg(target_arch = "x86_64")]
#[inline(always)]
fn local_hardware_root() -> u64 {
    x86_64::registers::control::Cr3::read()
        .0
        .start_address()
        .as_u64()
}

#[cfg(target_arch = "aarch64")]
#[inline(always)]
fn shadow_root_is_live(reclaim: &PendingProcessReclaim, online_mask: u64) -> bool {
    reclaim
        .page_table
        .iter()
        .chain(reclaim.old_page_tables.iter())
        .any(|page_table| {
            crate::arch_impl::aarch64::ttbr0::is_ttbr0_root_live_in_mask(
                page_table.level_4_frame().start_address().as_u64(),
                online_mask,
            )
        })
}

/// x86_64: both CR3 shadows of this CPU and of every other online CPU. A
/// peer's `saved_process_cr3` naming the root means that peer is running, or
/// returning to, a thread of this address space; its return stub can reload
/// the root after any remote request, so only the peer itself retires that
/// shadow (on its next dispatch of a kernel thread, idle or another process).
#[cfg(target_arch = "x86_64")]
#[inline(always)]
fn shadow_root_is_live(reclaim: &PendingProcessReclaim, online_mask: u64) -> bool {
    use crate::arch_impl::PerCpuOps;

    if online_mask == 0 {
        return false;
    }
    if reclaim.any_root_matches(crate::per_cpu::get_next_cr3())
        || reclaim.any_root_matches(crate::per_cpu::get_saved_process_cr3())
    {
        return true;
    }
    let me = crate::arch_impl::x86_64::percpu::X86PerCpu::cpu_id() as usize;
    (0..scheduler::MAX_CPUS)
        .filter(|&cpu| cpu != me && online_mask & (1 << cpu) != 0)
        .any(|cpu| {
            let data = crate::per_cpu::cpu_data(cpu);
            let next_cr3 = unsafe { (&raw const (*data).next_cr3).read_volatile() };
            let saved_cr3 = unsafe { (&raw const (*data).saved_process_cr3).read_volatile() };
            reclaim.any_root_matches(next_cr3) || reclaim.any_root_matches(saved_cr3)
        })
}

/// Retire the per-CPU CR3 shadow that would otherwise name a deferred root
/// forever. `saved_process_cr3` is stamped on every userspace entry and is only
/// consumed by a return to userspace that did not context-switch — a return the
/// exiting thread never takes — so nothing else clears it. Left set, the Shadow
/// proof leg blocks this receipt on every pass with no park and no progress.
#[cfg(target_arch = "x86_64")]
fn clear_shadow_root(root: u64) {
    if roots_match(crate::per_cpu::get_saved_process_cr3(), root) {
        crate::per_cpu::set_saved_process_cr3(0);
        crate::trace_count!(crate::tracing::providers::teardown::PT_SHADOW_ROOT_CLEARED);
    }
}

impl PendingProcessReclaim {
    fn any_root_matches(&self, candidate: u64) -> bool {
        self.page_table
            .iter()
            .chain(self.old_page_tables.iter())
            .any(|page_table| {
                roots_match(
                    candidate,
                    page_table.level_4_frame().start_address().as_u64(),
                )
            })
    }

    fn lock_free_root_proof(
        &self,
        snapshot: &scheduler::RetirementSnapshot,
        allow_boot_injection: bool,
    ) -> RootProof {
        if !snapshot.fence_elapsed(&self.after_epoch)
            || boot_forces_blocker(self.pid, RootBlocker::Epoch, allow_boot_injection)
        {
            return RootProof::blocked(RootBlocker::Epoch);
        }
        if self.any_root_matches(local_hardware_root())
            || boot_forces_blocker(self.pid, RootBlocker::Hardware, allow_boot_injection)
        {
            return RootProof::blocked(RootBlocker::Hardware);
        }
        if shadow_root_is_live(self, self.after_epoch.online_mask)
            || boot_forces_blocker(self.pid, RootBlocker::Shadow, allow_boot_injection)
        {
            return RootProof::blocked(RootBlocker::Shadow);
        }
        RootProof::default()
    }

    /// Whether a thread that has not terminated still caches one of this
    /// receipt's roots: ARM64 keeps its last TTBR0 there, and x86_64
    /// dispatches a user thread on the root cached there.
    fn cached_root_is_live(&self) -> bool {
        scheduler::any_cached_root_matches(|cached| self.any_root_matches(cached))
    }

    /// x86_64 switches CR3 lazily: idle keeps running on the tables of
    /// whatever thread ran before it, so another CPU can hold this receipt's
    /// roots in CR3 long after the process died. Ask every other online CPU
    /// to leave them before their frames go back; with one CPU online this
    /// sends nothing. A peer whose saved user-return CR3 names a root keeps
    /// it (see `release_root_on_other_cpus`), so the shadow proof is taken
    /// again once every peer has answered: returns whether it still holds.
    ///
    /// A peer that kept a root in that round can retire its shadow (by
    /// dispatching idle) before the proof is retaken, and still have the root
    /// in CR3: it never left it. So once no shadow names a root, a second
    /// round is sent. Nothing can name a dead root in a shadow again, so that
    /// round moves every peer still on one, and a frame freed after it is not
    /// a CPU's page-table root.
    #[cfg(target_arch = "x86_64")]
    fn release_root_on_peers(&self) -> bool {
        let release = || {
            for page_table in self.page_table.iter().chain(self.old_page_tables.iter()) {
                crate::memory::tlb::release_root_on_other_cpus(
                    page_table.level_4_frame().start_address().as_u64(),
                );
            }
        };
        release();
        if shadow_root_is_live(self, self.after_epoch.online_mask) {
            return false;
        }
        release();
        true
    }

    fn live_row_names_root(&self) -> bool {
        crate::process::manager().as_ref().is_some_and(|manager| {
            manager.any_live_root_matches(|row_root| self.any_root_matches(row_root))
        })
    }

    fn reclaim_bounded(&mut self, frame_budget: u32) -> crate::memory::process_memory::RetireProgress {
        use crate::memory::process_memory::RetireProgress;

        let mut budget = frame_budget;
        #[cfg(target_arch = "aarch64")]
        while budget > 0 {
            let Some(old_page_table) = self.old_page_tables.last_mut() else {
                break;
            };
            if old_page_table.cleanup_for_exec(self.pid, &mut budget) != RetireProgress::Complete {
                return RetireProgress::Budgeted;
            }
            self.old_page_tables.pop();
        }
        #[cfg(target_arch = "x86_64")]
        if !drain_old_page_tables_counted(self.pid, &mut self.old_page_tables, &mut budget) {
            return RetireProgress::Budgeted;
        }
        if !self.old_page_tables.is_empty() {
            return RetireProgress::Budgeted;
        }

        let Some(page_table) = self.page_table.as_mut() else {
            return RetireProgress::Complete;
        };
        if page_table.release_mapped_leaves_bounded(&mut budget) != RetireProgress::Complete {
            return RetireProgress::Budgeted;
        }
        let progress = page_table.retire_bounded(self.pid, &mut budget);
        if progress == RetireProgress::Complete {
            self.page_table = None;
        }
        progress
    }
}

// A hold of these queues runs to its end. `IrqSafeMutex` masks local
// interrupts for the whole hold, so the holder cannot be preempted or
// abandoned mid-hold; that is how the plain `spin::Mutex` queues of 6c5be902
// were left held, and why their non-owning paths try-locked. A holder takes
// neither PROCESS_MANAGER, a scheduler lock nor the other queue. It may
// allocate (`try_reserve`), which takes the heap lock, and the heap does not
// touch these queues. The drain's scan checks each receipt with atomics only,
// so its hold is O(queue length). Publishers therefore wait for a peer's hold:
// a failed try-lock used to abandon the receipt, and its row was settled
// without a reclaim (#1693).
static PENDING_PROCESS_RECLAIMS: crate::irq_safe_mutex::IrqSafeMutex<
    alloc::vec::Vec<PendingProcessReclaim>,
> = crate::irq_safe_mutex::IrqSafeMutex::new(alloc::vec::Vec::new());
static PARKED_PROCESS_RECLAIMS: crate::irq_safe_mutex::IrqSafeMutex<
    alloc::vec::Vec<PendingProcessReclaim>,
> = crate::irq_safe_mutex::IrqSafeMutex::new(alloc::vec::Vec::new());
/// Receipts pushed onto PENDING_PROCESS_RECLAIMS since boot, counting a
/// drain's requeue and an unpark again (`reclaim_queued` in /proc/stat).
/// Raised under the queue's lock, before the drain can take the receipt, so a
/// reader that sees the same count at both ends of an interval knows no
/// receipt entered the queue in it: a space given up in that interval was
/// retired where it was given up (`retire_now_or_queue`), is still being
/// retired there, or was abandoned. An exiting child's is retired before its
/// parent can reap it (`retire_own_space`).
static RECLAIM_QUEUED_TOTAL: AtomicU64 = AtomicU64::new(0);

/// The cumulative count of receipts pushed onto the reclaim queue.
pub(crate) fn reclaim_queued_total() -> u64 {
    RECLAIM_QUEUED_TOTAL.load(Ordering::Acquire)
}

static RECLAIM_PASS_ID: AtomicU32 = AtomicU32::new(0);
static ROW_REMOVAL_EPOCH: AtomicU64 = AtomicU64::new(0);

/// Set while a production drain owns the deferred-reclaim queues.
///
/// A kernel fault that abandons a drain mid-pass IRETs into `idle_loop`, whose
/// first statement drains again. Without this claim that entry would spin
/// forever on a queue mutex whose owner no longer exists. An abandoned drain
/// leaves the flag set on purpose: every later drain then refuses, so the
/// failure mode is a bounded leak instead of a hard hang.
///
/// #653 narrowed what "abandoned" can mean. A *fatal fault* is still allowed to
/// latch this flag forever, and that is still the right answer: the dead owner
/// may hold a receipt it detached from the pending queue, so refusing is safer
/// than letting a successor double-mutate a root. But a *scheduler handoff* used
/// to abandon a pass just as effectively and far more routinely — x86 dispatches
/// to idle by rewriting the interrupt frame to restart `idle_loop`, discarding
/// the mid-drain continuation and the release with it — and one such preemption
/// per boot turned production reclamation off for the rest of that boot. The
/// claim window is now taken with preemption disabled, so that route is closed
/// by construction and the latch is reserved for the fatal case it was written
/// for. The residual is reported: see `RECLAIM_DRAIN_NESTED_REFUSED` and the
/// `[RECLAIM_DRAIN:...]` census.
static RECLAIM_DRAIN_ACTIVE: AtomicBool = AtomicBool::new(false);

/// The claim word and the pass counter, read together for an outside observer.
///
/// #653's repair is an INVARIANT, not a counter: from before the
/// compare-exchange until after the release, the claiming CPU holds a
/// preemption bracket, so `RECLAIM_DRAIN_ACTIVE == true` implies some CPU has a
/// non-zero preempt count. The core-proof harness scores that invariant, and it
/// reads the claim word itself rather than keeping a second notion of "a drain
/// is in flight" — a parallel truth that could disagree with this one would be
/// worse than no check.
///
/// The pass id rides along because an observer on a third CPU has no other way
/// to tell one claim from the next: `RECLAIM_PASS_ID` advances on every ENTRY
/// to this function, refusals included, so a pass id that did not move across a
/// sample proves no CPU entered the drain during it, and therefore that the
/// claim seen at both ends of the sample is the same claim.
#[cfg(feature = "coreproof")]
pub fn reclaim_drain_claim_snapshot() -> (bool, u32) {
    let pass = RECLAIM_PASS_ID.load(Ordering::Acquire);
    let held = RECLAIM_DRAIN_ACTIVE.load(Ordering::Acquire);
    (held, pass)
}

/// Selections a single *production* drain pass may take before it releases the
/// claim and lets the scheduler run.
///
/// #653 delta (2). The claim-to-release interval is now non-preemptible, so its
/// length is a scheduling property and not merely a throughput one. Each
/// selection is already bounded — `reclaim_bounded` retires at most
/// `RETIRE_FRAME_BUDGET` frames per receipt — but the pass itself was not, so a
/// pass could hold the CPU for every receipt that was queued when it started.
/// One keeps the window to one bounded retire step while leaving every
/// caller a bounded preemption window. Reclamation throughput depends on
/// idle dispatch and the queued address-space sizes; this cap is no guarantee
/// that reclamation keeps up with allocation. Boot-owned passes are deliberately uncapped — they feed
/// `BOOT_RECLAIM_PASS_SELECTIONS` and the oracles' drain-to-quiesce loops, whose
/// meaning is "this pass took everything it could".
const PRODUCTION_PASS_SELECTION_CAP: u32 = 1;
/// Bound leaf and table release work in the non-preemptible production step.
/// Boot-owned drains retain RETIRE_FRAME_BUDGET and their verification contract.
const PRODUCTION_RECLAIM_FRAME_BUDGET: u32 = 16;
/// Selections a production pass takes while memory is short. The bounded step
/// above returns about 16 frames per idle pass, slower than a suite of forking
/// processes frees them, and an allocation that finds no frame kills its
/// process: a copy-on-write fault after fork ended PID 1 that way. Below the
/// watermark a pass completes whole receipts again, trading the short step's
/// dispatch latency for memory, as the uncapped drain did.
const PRESSURED_PASS_SELECTION_CAP: u32 = 4;

/// Receipts queued for reclamation beyond which passes complete whole
/// receipts. A queued receipt keeps its process row and its page table's
/// per-page custody records on the kernel heap until it completes (a forked
/// process's leaf records alone take 96 KiB), so a backlog that grows with a
/// forking suite's exits empties the heap while most frames are still free.
const RECEIPT_BACKLOG_PRESSURE: usize = 8;

/// Whether fewer than half of the usable frames are free (unallocated at the
/// frontier or on the free list), or more than `RECEIPT_BACKLOG_PRESSURE`
/// receipts wait. The backlog, not the heap's fill, is the measure: device
/// buffers such as a GPU framebuffer also live on the heap.
fn memory_pressure() -> bool {
    let stats = crate::memory::frame_allocator::memory_stats();
    let total = (stats.total_bytes / 4096) as usize;
    let available = total
        .saturating_sub(stats.managed_frames)
        .saturating_add(stats.free_frames);
    available < total / 2
        || crate::arch_without_interrupts(|| PENDING_PROCESS_RECLAIMS.lock().len())
            > RECEIPT_BACKLOG_PRESSURE
}

/// Injected nested refusals observed by `boot_prove_nested_drain_refusal`.
#[cfg(feature = "boot_tests")]
static BOOT_INJECTED_NESTED_REFUSALS: AtomicU64 = AtomicU64::new(0);

/// Disable preemption for the production drain's claim window.
///
/// #653. The claim below is a bare boolean whose only release is the tail of the
/// function that takes it. A context switch taken from inside the pass does not
/// unwind and does not resume: x86's dispatcher rewrites the interrupt frame to
/// restart `idle_loop` rather than resume the saved continuation, so the pending
/// release is discarded and every later drain refuses for the rest of the boot.
/// Disabling preemption before the claim removes the only routine way to leave
/// the interval without releasing it.
///
/// Interrupts stay ENABLED. Masking them here would put page-table retirement,
/// the process-manager lock, the frame allocator and row destructors inside an
/// IRQ-off window; only the scheduler handoff needs deferring.
#[inline]
fn reclaim_preempt_disable() {
    #[cfg(target_arch = "aarch64")]
    crate::per_cpu_aarch64::preempt_disable();
    #[cfg(not(target_arch = "aarch64"))]
    crate::per_cpu::preempt_disable();
}

/// Re-enable preemption at the end of the production drain's claim window.
///
/// Neither arch's `preempt_enable` schedules of its own accord, so a
/// `need_resched` raised during the pass is honoured at the next interrupt
/// return rather than here.
#[inline]
fn reclaim_preempt_enable() {
    #[cfg(target_arch = "aarch64")]
    crate::per_cpu_aarch64::preempt_enable();
    #[cfg(not(target_arch = "aarch64"))]
    crate::per_cpu::preempt_enable();
}

#[cfg(feature = "boot_tests")]
static BOOT_RECLAIM_TEST_OWNER: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "boot_tests")]
static BOOT_RECLAIM_FORCED_PID: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "boot_tests")]
static BOOT_RECLAIM_FORCED_BLOCKER: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "boot_tests")]
static BOOT_RECLAIM_ADVANCE_AFTER_STEP_TWO: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "boot_tests")]
static BOOT_RECLAIM_PASS_START: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "boot_tests")]
static BOOT_RECLAIM_PASS_SELECTIONS: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "boot_tests")]
static BOOT_RECLAIM_LAST_PARK_EPOCHS: [AtomicU64; scheduler::MAX_CPUS] =
    [const { AtomicU64::new(0) }; scheduler::MAX_CPUS];
#[cfg(feature = "boot_tests")]
static BOOT_RECLAIM_LAST_PARK_MASK: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "boot_tests")]
static BOOT_RECLAIM_LAST_PARK_ROW_EPOCH: AtomicU64 = AtomicU64::new(0);

const PROOF_FAILURES_BEFORE_PARK: u8 = 3;
const PARK_AGE_BACKSTOP_EPOCHS: u64 = 64;

impl RootProof {
    fn blocked(blocker: RootBlocker) -> Self {
        let mut proof = Self::default();
        match blocker {
            RootBlocker::Epoch => proof.blocked_epoch = true,
            RootBlocker::Hardware => proof.blocked_hw = true,
            RootBlocker::Shadow => proof.blocked_shadow = true,
            RootBlocker::Cached => proof.blocked_cached = true,
            RootBlocker::LiveRow => proof.blocked_live_row = true,
        }
        proof
    }

    fn blocker(self) -> Option<RootBlocker> {
        if self.blocked_epoch {
            Some(RootBlocker::Epoch)
        } else if self.blocked_hw {
            Some(RootBlocker::Hardware)
        } else if self.blocked_shadow {
            Some(RootBlocker::Shadow)
        } else if self.blocked_cached {
            Some(RootBlocker::Cached)
        } else if self.blocked_live_row {
            Some(RootBlocker::LiveRow)
        } else {
            None
        }
    }
}

impl ParkRecord {
    fn unpark_reason(
        &self,
        snapshot: &scheduler::RetirementSnapshot,
        row_epoch: u64,
    ) -> Option<UnparkReason> {
        if snapshot.all_advanced_since(&self.fence_at_park) {
            Some(UnparkReason::Epoch)
        } else if row_epoch != self.row_epoch_at_park {
            Some(UnparkReason::Row)
        } else if snapshot
            .epoch_sum(self.fence_at_park.online_mask)
            .wrapping_sub(self.age_epoch_sum_at_park)
            >= PARK_AGE_BACKSTOP_EPOCHS
        {
            Some(UnparkReason::Age)
        } else {
            None
        }
    }
}

pub(crate) fn note_process_row_removed() {
    ROW_REMOVAL_EPOCH.fetch_add(1, Ordering::Relaxed);
}

/// Boot-test-only reader for the row-removal epoch, so an oracle can prove a removal went
/// through `ProcessManager::remove_process` rather than a raw map removal.
#[cfg(feature = "boot_tests")]
pub(crate) fn boot_row_removal_epoch() -> u64 {
    ROW_REMOVAL_EPOCH.load(Ordering::Relaxed)
}

/// Consume x86 exec-superseded roots at exit with a per-frame retirement budget,
/// counting the walk when it runs under the process-manager lock. This is the
/// x86 producer for TEARDOWN_MASKED_FRAMES_WALKED: a deferred exit that walks
/// nothing keeps the counter flat, which is exactly what the leaf-timing oracle
/// asserts.
#[cfg(target_arch = "x86_64")]
fn drain_old_page_tables_counted(
    pid: u64,
    old_page_tables: &mut alloc::vec::Vec<
        alloc::boxed::Box<crate::memory::process_memory::ProcessPageTable>,
    >,
    budget: &mut u32,
) -> bool {
    if old_page_tables.is_empty() {
        return true;
    }
    if crate::process::process_manager_held_on_current_cpu() {
        crate::tracing::providers::teardown::record_masked_frames_walked(pid);
    }
    while *budget > 0 {
        let Some(old_page_table) = old_page_tables.last_mut() else {
            return true;
        };
        if old_page_table.cleanup_for_exec(pid, budget)
            != crate::memory::process_memory::RetireProgress::Complete
        {
            return false;
        }
        old_page_tables.pop();
    }
    old_page_tables.is_empty()
}

/// Release the leaves of an address space no CPU runs on, under PM. The tables
/// stay with the row for a receipt (`defer_remaining_tables`).
#[cfg(all(target_arch = "aarch64", feature = "boot_tests"))]
fn release_process_leaves(process: &mut crate::process::Process) {
    if crate::process::process_manager_held_on_current_cpu() {
        crate::tracing::providers::teardown::record_masked_frames_walked(process.id.as_u64());
    }
    process.cleanup_cow_frames();
}

/// Defer current and superseded address spaces through a retirement receipt.
/// The bounded drain releases leaves still held, then their tables, once its
/// root proofs permit reclamation. Already-released leaves are not released
/// again. Returns no receipt when a previous exit took the row's tables.
pub(crate) fn defer_remaining_tables(
    process: &mut crate::process::Process,
) -> Option<PendingProcessReclaim> {
    let holds_table = process
        .address_space
        .as_ref()
        .is_some_and(|space| space.rows() == 1 && space.tables().table.is_some());
    if !holds_table && process.pending_old_page_tables.is_empty() {
        // The row leaves its space; it has no table left to retire here.
        let _ = take_row_table(process);
        return None;
    }
    Some(defer_process_resources(process))
}

/// The row leaves its address space (E2.8). When no other row runs on it,
/// its table comes with it for retirement, the VMAs and their file bindings
/// moved into the table (`AddressSpace::retire_tables`), as the row's own
/// fields were before.
fn take_row_table(
    process: &mut crate::process::Process,
) -> Option<alloc::boxed::Box<crate::memory::process_memory::ProcessPageTable>> {
    let space = process.address_space.take()?;
    if let Some(thread) = process.main_thread.as_mut() {
        thread.address_space = None;
    }
    if !space.leave_row() {
        return None;
    }
    let table = space.retire_tables();
    table
}

/// The roots an exec superseded, for the reclaim pipeline. The row keeps
/// running on its new root, so the receipt only retires the old ones; it is
/// counted on the row like an exit's, so the row is not removed (and its PID
/// not reused) before the receipt settles. Returns no receipt when no root is
/// pending. The caller queues the receipt once PM is released.
pub(crate) fn defer_superseded_roots(
    process: &mut crate::process::Process,
) -> Option<PendingProcessReclaim> {
    if process.pending_old_page_tables.is_empty() {
        return None;
    }
    process.note_receipt_created();
    crate::tracing::providers::teardown::record_defer(process.id.as_u64());
    Some(PendingProcessReclaim {
        pid: process.id.as_u64(),
        page_table: None,
        old_page_tables: core::mem::take(&mut process.pending_old_page_tables),
        after_epoch: scheduler::retirement_grace_target(),
        last_pass: 0,
        proof_failures: 0,
        parked: None,
        room: None,
    })
}

#[cfg(feature = "boot_tests")]
pub(crate) fn release_process_resources(process: &mut crate::process::Process) {
    #[cfg(target_arch = "aarch64")]
    release_process_leaves(process);
    // The superseded roots are cleared below, so their bounded leaf release
    // must finish here: a partial walk would keep the rest of their frames
    // referenced, and shared with the parent, for the life of the system.
    #[cfg(target_arch = "aarch64")]
    {
        let mut budget = u32::MAX;
        let _ = process.drain_old_page_tables_bounded(&mut budget);
    }
    #[cfg(target_arch = "x86_64")]
    {
        let mut budget = u32::MAX;
        let pid = process.id.as_u64();
        let _ =
            drain_old_page_tables_counted(pid, &mut process.pending_old_page_tables, &mut budget);
    }
    let page_table = take_row_table(process);
    #[cfg(target_arch = "aarch64")]
    if let Some(page_table) = page_table {
        page_table.abandon(AbandonReason::NoProofPipeline);
    }
    #[cfg(target_arch = "x86_64")]
    debug_assert!(page_table.is_none());
    process.pending_old_page_tables.clear();
}

pub(crate) fn defer_process_resources(
    process: &mut crate::process::Process,
) -> PendingProcessReclaim {
    // Carry superseded exec roots into the same proof-gated receipt as the
    // current root. The owning drain consumes them after PM is out of scope.
    crate::tracing::providers::teardown::record_defer(process.id.as_u64());
    // P6a condition C4: bind the receipt about to be created to this row, so the
    // retire arm latches on the row's *own* obligations. A second receipt naming
    // the same row leaves the count at one after the first `record_reclaim`, and
    // the join refuses to remove a row with an obligation still outstanding.
    process.note_receipt_created();
    // The mappings go with the space; their file bindings do not outlive the
    // row's address space in a zombie, which keeps no reference to it.
    let page_table = take_row_table(process);
    #[cfg(target_arch = "x86_64")]
    if let Some(page_table) = page_table.as_ref() {
        clear_shadow_root(page_table.level_4_frame().start_address().as_u64());
    }
    PendingProcessReclaim {
        pid: process.id.as_u64(),
        page_table,
        old_page_tables: core::mem::take(&mut process.pending_old_page_tables),
        after_epoch: scheduler::retirement_grace_target(),
        last_pass: 0,
        proof_failures: 0,
        parked: None,
        // The room the row has held since its creation (E1-13c).
        room: process.exit_reclaim_room.take(),
    }
}

/// Frames an exit or exec retires on its own CPU before it leaves the rest to
/// the reclaim queue. The work runs with the syscall's preemption disabled,
/// as a pressured drain pass does; this bounds that window to about a
/// thousand leaf and table frames (plus the leaf audit's own descriptor
/// bound), well above a fork-exec child's 130 or so leaves.
const EXIT_RETIRE_FRAME_BUDGET: u32 = 1024;

/// Why an exit-time retirement went to the queue instead. Each cause is one
/// leg of `exit_root_proof` (x86_64: `own_root_proof`), or a check
/// `retire_now_or_queue` makes before it. The values are the `/proc/stat`
/// field positions after `retired`, the same on both architectures.
#[derive(Clone, Copy)]
enum ExitDefer {
    /// A root is not registered, so the CPUs that bound it are not recorded.
    #[cfg(target_arch = "aarch64")]
    Unregistered = 0,
    /// ARM64: another CPU bound one of the roots: for an exit, at all; for an
    /// exec, and it did not reach the receipt's
    /// epoch fence, which shows it has finished the exception return that
    /// left the root, within `EXIT_FENCE_WAIT_NS`; or a CPU the fence did not
    /// cover bound one while the other legs were checked.
    /// x86_64: another row ran on a root's space, so another CPU may be
    /// dispatching a thread onto it; only the queue's epoch fence shows it
    /// has finished.
    OtherCpu = 1,
    /// This CPU's TTBR0 (x86_64: CR3) still holds a root.
    Register = 2,
    /// An online CPU's shadow word still names a root.
    Shadow = 3,
    /// A thread that has not terminated caches a root.
    Thread = 4,
    /// A live row names a root.
    Row = 5,
    /// Not a context the drain itself would run in: PROCESS_MANAGER held, a
    /// scheduler scope, or a boot test that owns reclamation.
    Context = 6,
}

/// Where an exit-time retirement was attempted (`retire_now_or_queue`).
#[derive(Clone, Copy)]
pub(crate) enum RetireOrigin {
    /// The exiting thread's own space, before its row turns Terminated.
    Exit = 0,
    /// The roots an exec's commit superseded.
    Exec = 1,
}

/// Exit- and exec-time retirements by outcome, for `/proc/stat`'s
/// `exit_retire` and `exec_retire` lines, whose fields are in this order:
/// retired, then queued because of a root not registered, another CPU's
/// bind, this CPU's register, a shadow word, a thread's cached root, a live
/// row, the context, and the frame budget; last, of those retired, the ones
/// that first waited for the retirement fence on another CPU that bound a
/// root (`await_fence_on`). Plain counters rather than trace counters, so an
/// account that cannot read `/proc/trace` sees why a receipt was queued.
/// claim-lint:ok: 10 of 10 fields are written by `note_retire_outcome` in `retire_now_or_queue` below.
static RETIRE_OUTCOMES: [[AtomicU64; 10]; 2] =
    [const { [const { AtomicU64::new(0) }; 10] }; 2];

/// How long an exec waits for the retirement fence on the other CPUs
/// that bound its roots (`await_fence_on`) before it leaves them to the
/// queue. A CPU needs at most two kicked entries; under HVF a reschedule SGI
/// costs its sender about 2.3 us, plus the target's exit from WFI. The wait
/// runs with the syscall's preemption disabled, as the frame budget's work
/// does, and the bound keeps a CPU stalled with interrupts masked from
/// holding this one.
#[cfg(target_arch = "aarch64")]
const EXIT_FENCE_WAIT_NS: u64 = 200_000;

/// Whether `fence` (a receipt's `after_epoch`: two scheduler entries on each
/// online CPU after the receipt was made) is reached on each CPU of `cpus`,
/// waiting up to `EXIT_FENCE_WAIT_NS` for it. Each CPU short of it is sent a
/// reschedule SGI (`kick_scheduling_epoch`), and again each time its epoch
/// moves while it is still short, so an idle CPU in WFI passes its two
/// entries without waiting for its next timer interrupt. A CPU with no target
/// in the fence never passes.
/// claim-lint:ok: tools/asid-host-tests/tests/retire_fence.rs `a_bound_cpu_with_no_target_is_never_passed` and `only_the_bound_cpus_are_waited_for_and_each_until_its_target` (3 of 3 tests pass).
#[cfg(target_arch = "aarch64")]
fn await_fence_on(fence: &scheduler::RetirementFence, cpus: u64, origin: RetireOrigin) -> bool {
    let start = crate::arch_read_timestamp();
    let mut kicked_at = [None; scheduler::MAX_CPUS];
    let first = scheduler::RetirementSnapshot::capture().epochs;
    let (passed, outcome) = loop {
        let snapshot = scheduler::RetirementSnapshot::capture();
        let short = snapshot.short_of_on(fence, cpus);
        if short == 0 {
            break (true, None);
        }
        if short & !fence.online_mask != 0 {
            break (false, Some(FENCE_NO_TARGET));
        }
        for (cpu, kicked) in kicked_at.iter_mut().enumerate() {
            if short & (1 << cpu) != 0 && *kicked != Some(snapshot.epochs[cpu]) {
                *kicked = Some(snapshot.epochs[cpu]);
                scheduler::kick_scheduling_epoch(cpu);
            }
        }
        if crate::arch_ticks_to_nanos(crate::arch_read_timestamp().wrapping_sub(start)) >= EXIT_FENCE_WAIT_NS {
            for cpu in (0..scheduler::MAX_CPUS).filter(|cpu| short & (1 << cpu) != 0) {
                let state = usize::from(!scheduler::is_cpu_idle(cpu)) * 2
                    + usize::from(snapshot.epochs[cpu] != first[cpu]);
                FENCE_TIMEOUT_SHORT[state].fetch_add(1, Ordering::Relaxed);
            }
            break (false, Some(FENCE_TIMED_OUT));
        }
        core::hint::spin_loop();
    };
    let waited = crate::arch_ticks_to_nanos(crate::arch_read_timestamp().wrapping_sub(start));
    FENCE_WAITS[origin as usize][FENCE_WAIT_NS].fetch_add(waited, Ordering::Relaxed);
    if let Some(outcome) = outcome {
        FENCE_WAITS[origin as usize][outcome].fetch_add(1, Ordering::Relaxed);
    }
    passed
}

/// Per origin, the fence waits of `await_fence_on`: the nanoseconds spent
/// waiting, the waits that reached `EXIT_FENCE_WAIT_NS`, and those refused at
/// once for a CPU with no target in the fence. `/proc/stat`'s `exit_retire`
/// and `exec_retire` lines give them after `RETIRE_OUTCOMES`. `await_fence_on`
/// is ARM64-only, so on x86_64 they stay at their initial 0 and the lines
/// keep one field layout on both architectures.
static FENCE_WAITS: [[AtomicU64; 3]; 2] = [const { [const { AtomicU64::new(0) }; 3] }; 2];
/// The CPUs still short of the fence when a wait reached its bound, by what
/// they were then: idle with its epoch where the wait found it, idle with
/// it moved, busy with it unmoved, busy with it moved (`/proc/stat`'s
/// `retire_fence_short`).
#[cfg(target_arch = "aarch64")]
static FENCE_TIMEOUT_SHORT: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
#[cfg(target_arch = "aarch64")]
const FENCE_WAIT_NS: usize = 0;
#[cfg(target_arch = "aarch64")]
const FENCE_TIMED_OUT: usize = 1;
#[cfg(target_arch = "aarch64")]
const FENCE_NO_TARGET: usize = 2;

/// Exits whose own space Phase 0 left to Phase 1's receipt, which is queued:
/// the row had already terminated, or another row shares its space.
/// `/proc/stat`'s `exit_retire` line ends with these two.
static EXIT_LEFT_TERMINATED: AtomicU64 = AtomicU64::new(0);
static EXIT_LEFT_SHARED_SPACE: AtomicU64 = AtomicU64::new(0);

/// Receipts queued by `enqueue_process_reclaim` or
/// `enqueue_reserved_process_reclaim`: each receipt's first push. The rest of
/// `reclaim_queued` is the drain's requeues and unparks of the same receipts.
static RECLAIM_FIRST_QUEUED: AtomicU64 = AtomicU64::new(0);

fn note_retire_outcome(origin: RetireOrigin, outcome: usize) {
    RETIRE_OUTCOMES[origin as usize][outcome].fetch_add(1, Ordering::Relaxed);
}

/// The `/proc/stat` lines of exit-time retirement: `exit_retire`,
/// `exec_retire` (the fields `RETIRE_OUTCOMES` lists, then `FENCE_WAITS`; `exit_retire`
/// adds the two `EXIT_LEFT_*` counts) and `reclaim_first_queued`.
pub(crate) fn write_retire_outcomes(out: &mut impl core::fmt::Write) -> core::fmt::Result {
    for (name, origin) in [("exit_retire", RetireOrigin::Exit), ("exec_retire", RetireOrigin::Exec)] {
        out.write_str(name)?;
        for count in RETIRE_OUTCOMES[origin as usize].iter().chain(&FENCE_WAITS[origin as usize]) {
            write!(out, " {}", count.load(Ordering::Relaxed))?;
        }
        if matches!(origin, RetireOrigin::Exit) {
            write!(
                out,
                " {} {}",
                EXIT_LEFT_TERMINATED.load(Ordering::Relaxed),
                EXIT_LEFT_SHARED_SPACE.load(Ordering::Relaxed)
            )?;
        }
        out.write_str("\n")?;
    }
    #[cfg(target_arch = "aarch64")]
    {
        out.write_str("retire_fence_short")?;
        for count in &FENCE_TIMEOUT_SHORT {
            write!(out, " {}", count.load(Ordering::Relaxed))?;
        }
        out.write_str("\n")?;
    }
    writeln!(out, "reclaim_first_queued {}", RECLAIM_FIRST_QUEUED.load(Ordering::Relaxed))
}

#[cfg(target_arch = "aarch64")]
impl PendingProcessReclaim {
    /// Whether every root of this receipt can be retired now, on this CPU,
    /// by `thread_id`, the thread whose exit or exec superseded them; with
    /// `Ok(true)` when that took a wait for other CPUs. The drain's proof
    /// (`lock_free_root_proof` and its scheduler and row legs) with its epoch
    /// fence narrowed: the fence is required only on the other CPUs the ASID
    /// registry shows bound a root, and waited for here by an exec (an exit
    /// bound elsewhere is queued, as the comment in the body says).
    /// claim-lint:ok: the registry leg's record is checked on every step of tools/asid-host-tests/src/lib.rs (`Model::check_bound_cpus`, 6 tests).
    ///
    /// A CPU outside a root's bound mask (`root_bound_cpus`) has never held
    /// it in TTBR0, so it cannot be in the exception return that leaves it,
    /// which is what the fence waits out, or walk it at all. A CPU in the mask
    /// other than this one gave the root up when `thread_id` left it, before
    /// this receipt was made; the receipt's fence (`after_epoch`) on that CPU
    /// is the drain's proof that it has finished that exception return
    /// (`await_fence_on`). This CPU's register and each online CPU's shadow
    /// words have left each root (exit and exec install the kernel root
    /// before this). No thread that has not terminated caches a root once
    /// `thread_id` forgets its own (`forget_retiring_root`), and no live row
    /// names one, so no dispatch can install it or bind it again. The masks
    /// are read again after those legs, so a CPU that bound a root while they
    /// ran, which the fence did not cover, sends the receipt to the queue.
    /// claim-lint:ok: 6 of 6 legs are one check each in the body below; tests/teardown_structure.rs `exit_retirement_fences_the_other_cpus_that_bound_a_root` pins the fence and the second mask read, and tools/asid-host-tests/src/lib.rs `Model::check_bound_cpus` checks the mask record.
    fn exit_root_proof(&self, thread_id: u64, origin: RetireOrigin) -> Result<bool, ExitDefer> {
        let cpu = crate::arch_impl::aarch64::percpu::Aarch64PerCpu::cpu_id() as usize;
        let others = self.cpus_bound_besides(cpu)?;
        // Only an exec waits for other CPUs: its superseded root was bound
        // elsewhere when the thread migrated before its exec, and those CPUs
        // pass the fence in microseconds. An exit's space bound elsewhere is
        // a thread group's, and the CPU that ran an exited sibling showed no
        // scheduler entry in the whole wait (10 of 10 rustc-version profile
        // samples at the fence-wait diagnostics' head), so it goes to the queue.
        // claim-lint:ok: the 10 of 10 count is `retire_fence_short` idle_still=10 with fence_timeouts=10 in that profile run, cited in the PR body.
        if others != 0
            && (matches!(origin, RetireOrigin::Exit)
                || !await_fence_on(&self.after_epoch, others, origin))
        {
            return Err(ExitDefer::OtherCpu);
        }
        let online = scheduler::RetirementSnapshot::capture().online_mask;
        if self.any_root_matches(local_hardware_root()) {
            return Err(ExitDefer::Register);
        }
        if shadow_root_is_live(self, online) {
            return Err(ExitDefer::Shadow);
        }
        if scheduler::forget_retiring_root(thread_id, |cached| self.any_root_matches(cached)) {
            return Err(ExitDefer::Thread);
        }
        if self.live_row_names_root() {
            return Err(ExitDefer::Row);
        }
        if self.cpus_bound_besides(cpu)? & !others != 0 {
            return Err(ExitDefer::OtherCpu);
        }
        Ok(others != 0)
    }

    /// The CPUs other than `cpu` that have bound any of these roots, one bit
    /// per CPU; `Unregistered` for a root whose binds are not recorded.
    fn cpus_bound_besides(&self, cpu: usize) -> Result<u64, ExitDefer> {
        let mut others = 0;
        for page_table in self.page_table.iter().chain(self.old_page_tables.iter()) {
            let root = page_table.level_4_frame().start_address().as_u64();
            others |= crate::arch_impl::aarch64::ttbr0::root_bound_cpus(root)
                .ok_or(ExitDefer::Unregistered)?
                & !(1u64 << cpu);
        }
        Ok(others)
    }

    /// Drop every TLB entry any CPU holds for these roots' ASIDs, and wait
    /// for it (`tlbi aside1is` and `dsb ish`): a walk of the old tables still
    /// in flight anywhere completes before a table frame is freed. A root
    /// with no ASID in the current generation is invalidated across ASIDs.
    /// claim-lint:ok: kernel/src/memory/arch_stub.rs `tlb::flush_asid` and `tlb::flush_all` issue the broadcast forms with `dsb ish`.
    fn invalidate_retiring_asids(&self) {
        for page_table in self.page_table.iter().chain(self.old_page_tables.iter()) {
            let root = page_table.level_4_frame().start_address().as_u64();
            match crate::arch_impl::aarch64::ttbr0::user_asid(root) {
                Some(asid) => crate::memory::arch_stub::tlb::flush_asid(asid),
                None => crate::memory::arch_stub::tlb::flush_all(),
            }
        }
    }
}

#[cfg(target_arch = "x86_64")]
impl PendingProcessReclaim {
    /// Whether this receipt's roots can be retired now, on this
    /// CPU, by `thread_id`, the thread whose exit or exec gave them up: the
    /// drain's check with its epoch fence replaced by what x86 without PCIDs
    /// gives directly.
    ///
    /// The fence waits out a CPU that may still be loading a root: a
    /// dispatch that read a thread's cached root, or a return stub holding
    /// `next_cr3` or `saved_process_cr3` in a register. Only a thread that
    /// ran on the root's space can be dispatched onto it, and a space no
    /// other row ever joined (`space_was_shared`) ran `thread_id` alone.
    /// `thread_id` is running here, in its own system call, so each earlier
    /// dispatch and return of it, on any CPU, has finished. What another CPU
    /// can still have of a root is the root itself in CR3, kept lazily by a
    /// kernel thread or idle that followed `thread_id` there, or not yet
    /// replaced by its next dispatch. The legs:
    ///
    /// - this CPU's CR3 has left each root (exit loads the master kernel
    ///   PML4, exec its new root, before this);
    /// - no online CPU's `next_cr3` or `saved_process_cr3` names one;
    /// - no thread that has not terminated caches one, after `thread_id`
    ///   gives its own up (`forget_retiring_root`), and no live row names
    ///   one, so no dispatch can load one again;
    /// - each other CPU not known to be on the master kernel PML4 is asked
    ///   to leave each root (`release_root_on_other_cpus`, which returns once
    ///   each has answered). No shadow names a root, so each CPU on one
    ///   leaves it, and nothing loads it again.
    /// claim-lint:ok: tests/teardown_structure.rs `x86_own_retirement_leaves_the_root_and_refuses_a_shared_space` pins each leg and its order.
    ///
    /// Without PCIDs a CR3 load drops every non-global translation and every
    /// paging-structure cache entry (Intel SDM Vol. 3A, 4.10.4.1, "Operations
    /// that Invalidate TLBs and Paging-Structure Caches"), and user mappings
    /// are never global, so once no CPU has a root in CR3 none holds a
    /// translation through it, and no invalidation is needed before the
    /// frames go back.
    /// claim-lint:ok: Intel SDM Vol. 3A 4.10.4.1; kernel/src has no CR4.PCIDE write, and its global mappings are the kernel's (kernel/src/memory/kva_map.rs).
    fn own_root_proof(&self, thread_id: u64) -> Result<bool, ExitDefer> {
        if self
            .page_table
            .iter()
            .chain(self.old_page_tables.iter())
            .any(|page_table| page_table.space_was_shared())
        {
            return Err(ExitDefer::OtherCpu);
        }
        if self.any_root_matches(local_hardware_root()) {
            return Err(ExitDefer::Register);
        }
        let online = scheduler::RetirementSnapshot::capture().online_mask;
        if shadow_root_is_live(self, online) {
            return Err(ExitDefer::Shadow);
        }
        if scheduler::forget_retiring_root(thread_id, |cached| self.any_root_matches(cached)) {
            return Err(ExitDefer::Thread);
        }
        if self.live_row_names_root() {
            return Err(ExitDefer::Row);
        }
        for page_table in self.page_table.iter().chain(self.old_page_tables.iter()) {
            crate::memory::tlb::release_root_on_other_cpus(
                page_table.level_4_frame().start_address().as_u64(),
            );
        }
        if shadow_root_is_live(self, online) {
            return Err(ExitDefer::Shadow);
        }
        Ok(false)
    }
}

/// Retire `reclaim` here, on the CPU of `thread_id`'s exit or exec, when its
/// proof holds now (`exit_root_proof`); otherwise, or past the exit's frame
/// budget, give it back for the reclaim queue, with what was retired kept
/// retired. On completion the receipt is settled as the drain's retire arm
/// settles it (`record_reclaim`, then `retire_row`), so the row's join and the
/// census see one receipt made and one retired.
/// claim-lint:ok: tests/teardown_structure.rs pins this function among the join's retire-arm callers and the proof-gated `reclaim_bounded` sites.
///
/// The caller holds no PROCESS_MANAGER and no scheduler lock, has preemption
/// disabled, and is `thread_id` itself (`sys_exit_aarch64` before its row
/// turns Terminated, `sys_exec_aarch64` after its commit). A boot test that
/// owns reclamation keeps every receipt on the queue.
/// claim-lint:ok: kernel/src/arch_impl/aarch64/syscall_entry.rs holds its 2 call paths; `BOOT_RECLAIM_TEST_OWNER` is checked below.
///
/// x86_64: the callers are `sys_exit` (through `handle_own_exit`) and
/// `sys_execv_with_frame`, inside the system call, whose preemption is
/// disabled; the check is `own_root_proof`, and no TLB invalidation follows it.
pub(crate) fn retire_now_or_queue(
    mut reclaim: PendingProcessReclaim,
    thread_id: u64,
    origin: RetireOrigin,
) -> Option<PendingProcessReclaim> {
    use crate::tracing::providers::teardown;

    #[cfg(feature = "boot_tests")]
    let boot_owned = BOOT_RECLAIM_TEST_OWNER.load(Ordering::Acquire) != 0;
    #[cfg(not(feature = "boot_tests"))]
    let boot_owned = false;
    let proof = if boot_owned
        || crate::process::process_manager_held_on_current_cpu()
        || teardown::scheduler_scope_active()
    {
        Err(ExitDefer::Context)
    } else {
        #[cfg(target_arch = "aarch64")]
        {
            reclaim.exit_root_proof(thread_id, origin)
        }
        #[cfg(target_arch = "x86_64")]
        {
            reclaim.own_root_proof(thread_id)
        }
    };
    let fenced = match proof {
        Ok(fenced) => fenced,
        Err(cause) => {
            #[cfg(target_arch = "aarch64")]
            let shared = matches!(cause, ExitDefer::Unregistered | ExitDefer::OtherCpu);
            #[cfg(target_arch = "x86_64")]
            let shared = matches!(cause, ExitDefer::OtherCpu);
            if shared {
                crate::trace_count!(teardown::EXIT_RETIRE_DEFERRED_SHARED);
            } else {
                crate::trace_count!(teardown::EXIT_RETIRE_DEFERRED_HELD);
            }
            note_retire_outcome(origin, 1 + cause as usize);
            return Some(reclaim);
        }
    };
    #[cfg(target_arch = "aarch64")]
    reclaim.invalidate_retiring_asids();
    if reclaim.reclaim_bounded(EXIT_RETIRE_FRAME_BUDGET)
        != crate::memory::process_memory::RetireProgress::Complete
    {
        crate::trace_count!(teardown::EXIT_RETIRE_DEFERRED_BUDGET);
        note_retire_outcome(origin, 8);
        return Some(reclaim);
    }
    crate::trace_count!(teardown::EXIT_RETIRE_COMPLETE);
    note_retire_outcome(origin, 0);
    if fenced {
        note_retire_outcome(origin, 9);
    }
    teardown::record_reclaim(reclaim.pid);
    let mut evicted = None;
    {
        let mut manager_guard = crate::process::manager();
        if let Some(ref mut manager) = *manager_guard {
            evicted = manager.retire_row(ProcessId::new(reclaim.pid));
        }
    }
    drop(evicted);
    None
}

/// `thread_id`'s own exit, before its row turns Terminated (Phase 1 of
/// `handle_thread_exit`): when its row is the last on its address space, take
/// the space into a receipt under PROCESS_MANAGER, as Phase 1 would, and
/// retire it here (`retire_now_or_queue`), so a parent woken by this exit
/// reaps a child whose frames are already back. What it cannot retire now is
/// queued here, with PROCESS_MANAGER released.
///
/// A row that is already terminated (a signal death that released its
/// leaves), or that shares its space with another row, is left to Phase 1.
/// Otherwise Phase 1 finds no table on the row and makes no receipt. The
/// row's retirement latches there when this one is settled; a queued
/// remainder may be retired before the row terminates, which settles the
/// count without latching (`settle_retirement_receipt`), and Phase 1 latches.
///
/// Returns whether it took the space, so Phase 1 makes no receipt of its own.
fn retire_own_space(thread_id: u64) -> bool {
    let reclaim = {
        let mut manager_guard = crate::process::manager();
        let Some(manager) = manager_guard.as_mut() else {
            return false;
        };
        let Some((_, process)) = manager.find_process_by_thread_mut(thread_id) else {
            return false;
        };
        if process.is_terminated() {
            EXIT_LEFT_TERMINATED.fetch_add(1, Ordering::Relaxed);
            return false;
        }
        let Some(space) = process.address_space.as_ref() else {
            return false;
        };
        if space.tables().table.is_none() {
            return false;
        }
        if space.rows() != 1 {
            EXIT_LEFT_SHARED_SPACE.fetch_add(1, Ordering::Relaxed);
            return false;
        }
        defer_process_resources(process)
    };
    if let Some(left) = retire_now_or_queue(reclaim, thread_id, RetireOrigin::Exit) {
        enqueue_process_reclaim(left);
    }
    true
}

fn abandon_unqueued_reclaim(mut reclaim: PendingProcessReclaim) {
    #[cfg(target_arch = "aarch64")]
    let reason = AbandonReason::NoProofPipeline;
    #[cfg(target_arch = "x86_64")]
    let reason = AbandonReason::NoArchPipeline;

    // A leak is the acceptable OOM residual; freeing before proof could
    // over-free a root or leaf that is still live in hardware.
    if let Some(page_table) = reclaim.page_table.take() {
        page_table.abandon(reason);
    }
    for old_page_table in reclaim.old_page_tables.drain(..) {
        old_page_table.abandon(reason);
    }
}

#[cfg(feature = "boot_tests")]
static BOOT_RECLAIM_FORCE_RESERVE_FAILURE: AtomicU64 = AtomicU64::new(0);

#[cfg(feature = "boot_tests")]
#[inline]
fn boot_forces_reclaim_reserve_failure() -> bool {
    BOOT_RECLAIM_FORCE_RESERVE_FAILURE.load(Ordering::Acquire) != 0
}

/// Entries of PENDING_PROCESS_RECLAIMS owed to rooms (`ReclaimRoom`) that are
/// not on a queued receipt: one for each live row (its `exit_reclaim_room`),
/// each exec holding room for its superseded roots, and each receipt the drain
/// has taken out of the queue or parked (E1-13c). Under the queue's lock its
/// spare capacity is at least this count, so a receipt that holds a room
/// queues without growing the queue. Raised only under the queue's lock.
static RECLAIM_ROOM_RESERVED: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

/// One entry of reclaim-queue room. While `held` it is counted in
/// `RECLAIM_ROOM_RESERVED`; while its receipt is queued it is spent into the
/// entry the receipt occupies. Given back when dropped held.
pub struct ReclaimRoom {
    held: bool,
}

impl ReclaimRoom {
    fn is_held(&self) -> bool {
        self.held
    }

    /// Its receipt is pushed: the entry the receipt takes is this room's.
    /// Under the queue's lock.
    fn spend(&mut self) {
        if core::mem::replace(&mut self.held, false) {
            RECLAIM_ROOM_RESERVED.fetch_sub(1, Ordering::AcqRel);
        }
    }

    /// Its receipt has left the queue (`taken_from_queue`): the entry it gave up
    /// is owed to it again. Under the queue's lock, in the hold that removed
    /// the receipt, so the spare entry and the count rise together.
    fn hold_again(&mut self) {
        if !core::mem::replace(&mut self.held, true) {
            RECLAIM_ROOM_RESERVED.fetch_add(1, Ordering::AcqRel);
        }
    }
}

impl Drop for ReclaimRoom {
    fn drop(&mut self) {
        if self.held {
            RECLAIM_ROOM_RESERVED.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

/// Hold one entry of room on the reclaim queue for a receipt that a step with
/// no error return will produce: a new row's exit (fork, clone, spawn and
/// process creation, E1-13c) or exec's superseded roots (E1-13). Refused when
/// the queue cannot grow, and then it holds no room. Takes the queue's lock, so
/// the caller holds neither PROCESS_MANAGER nor a scheduler lock.
pub fn reserve_process_reclaim() -> Result<ReclaimRoom, super::fallible::NoMemory> {
    crate::arch_without_interrupts(|| {
        let mut pending = PENDING_PROCESS_RECLAIMS.lock();
        let held = RECLAIM_ROOM_RESERVED.load(Ordering::Acquire);
        pending
            .try_reserve(held.saturating_add(1))
            .map_err(|_| super::fallible::NoMemory)?;
        RECLAIM_ROOM_RESERVED.fetch_add(1, Ordering::AcqRel);
        Ok(ReclaimRoom { held: true })
    })
}

/// `enqueue_process_reclaim` into the room `room` holds, which does not
/// allocate. With no room it queues as `enqueue_process_reclaim` does.
pub(crate) fn enqueue_reserved_process_reclaim(
    reclaim: PendingProcessReclaim,
    room: Option<ReclaimRoom>,
) -> bool {
    if crate::process::process_manager_held_on_current_cpu() {
        crate::trace_count!(crate::tracing::providers::teardown::RECLAIM_ENQUEUE_UNDER_PM);
    }
    let queued = push_pending_or_abandon(reclaim, room);
    if queued {
        RECLAIM_FIRST_QUEUED.fetch_add(1, Ordering::Relaxed);
    }
    queued
}

/// The spare entries a queueing must find, with PENDING_PROCESS_RECLAIMS
/// held, for `receipts` receipts of which `rooms` hold a room: the entries
/// the held rooms are owed (`RECLAIM_ROOM_RESERVED`), which include those
/// receipts' own, and one more for each receipt with no room. A receipt with a
/// room therefore queues into spare capacity, and reserving it does not
/// allocate.
fn room_needed(receipts: usize, rooms: usize) -> usize {
    RECLAIM_ROOM_RESERVED
        .load(Ordering::Acquire)
        .saturating_add(receipts.saturating_sub(rooms))
}

/// A receipt the drain has just removed from the queue, with the queue's lock
/// still held. Its room, if it holds one, is held again in that hold, so the
/// entry it left stays owed to it while the drain has it or it is parked, and
/// its requeue cannot need the queue to grow (E1-13c).
fn taken_from_queue(mut reclaim: PendingProcessReclaim) -> PendingProcessReclaim {
    if let Some(room) = reclaim.room.as_mut() {
        room.hold_again();
    }
    reclaim
}

/// Queue `reclaim`, or abandon it when the queue cannot take it. `room` is
/// the receipt's room when the caller carried it apart (exec); a receipt
/// already holding one keeps its own and `room` is given back.
fn push_pending_or_abandon(mut reclaim: PendingProcessReclaim, room: Option<ReclaimRoom>) -> bool {
    if reclaim.room.is_none() {
        reclaim.room = room;
    }
    // Whether this receipt's own entry is among the held ones. Only this
    // caller holds the receipt, so the answer cannot change under the lock.
    let rooms = usize::from(reclaim.room.as_ref().is_some_and(ReclaimRoom::is_held));
    let mut reclaim = Some(reclaim);
    let queued = crate::arch_without_interrupts(|| {
        #[cfg(feature = "force_reclaim_queue_contention")]
        probe_forced_contention(reclaim.as_ref().map(|reclaim| reclaim.pid));
        let mut pending = PENDING_PROCESS_RECLAIMS.lock();
        #[cfg(feature = "boot_tests")]
        let reservation = if boot_forces_reclaim_reserve_failure() {
            pending.try_reserve(usize::MAX)
        } else {
            pending.try_reserve(room_needed(1, rooms))
        };
        #[cfg(not(feature = "boot_tests"))]
        let reservation = pending.try_reserve(room_needed(1, rooms));
        if reservation.is_err() {
            false
        } else {
            let mut reclaim = reclaim.take().expect("reclaim queued once");
            if let Some(room) = reclaim.room.as_mut() {
                room.spend();
            }
            pending.push(reclaim);
            RECLAIM_QUEUED_TOTAL.fetch_add(1, Ordering::Release);
            true
        }
    });
    if !queued {
        let reclaim = reclaim.take().expect("unqueued reclaim retained");
        let pid = reclaim.pid;
        crate::trace_count!(crate::tracing::providers::teardown::RECLAIM_ABANDONED_UNQUEUED);
        abandon_unqueued_reclaim(reclaim);
        settle_abandoned_retirement(pid);
    }
    queued
}

/// P6a condition C2, path (c). An unqueued reclaim ends the row's retirement
/// obligation without ever reaching `record_reclaim`; without this the join
/// would hold that row as a tombstone forever, with `TOMBSTONE_RESIDENT`
/// nonzero at quiesce and no counter naming the cause — an unattributed red.
///
/// Lock order matches the retire arm's: PENDING_PROCESS_RECLAIMS was released by
/// the queueing attempt's `arch_without_interrupts` closure, PM is taken and
/// dropped here, and the evicted row is dropped after the guard (C8). The
/// enqueue contract is PM-free and `RECLAIM_ENQUEUE_UNDER_PM` polices it; if it
/// has already been violated that counter has fired, so this declines rather
/// than re-entering PM and deadlocking.
fn settle_abandoned_retirement(pid: u64) {
    if crate::process::process_manager_held_on_current_cpu() {
        return;
    }
    let mut evicted = None;
    {
        let mut manager_guard = crate::process::manager();
        if let Some(ref mut manager) = *manager_guard {
            evicted = manager.retire_row(crate::process::ProcessId::new(pid));
        }
    }
    drop(evicted);
}

/// Returns whether the receipt was queued rather than abandoned.
pub(crate) fn enqueue_process_reclaim(mut reclaim: PendingProcessReclaim) -> bool {
    if crate::process::process_manager_held_on_current_cpu() {
        crate::trace_count!(crate::tracing::providers::teardown::RECLAIM_ENQUEUE_UNDER_PM);
    }
    #[cfg(all(target_arch = "aarch64", feature = "force_reclaim_queue_contention"))]
    let forced = force_reclaim_queue_contention(&reclaim).then_some(reclaim.pid);
    // Into the room a fatal exec held for this receipt, when it has one.
    let room = reclaim.room.take();
    let queued = push_pending_or_abandon(reclaim, room);
    if queued {
        RECLAIM_FIRST_QUEUED.fetch_add(1, Ordering::Relaxed);
    }
    #[cfg(all(target_arch = "aarch64", feature = "force_reclaim_queue_contention"))]
    if let Some(pid) = forced {
        if FORCED_CONTENTION_PROBE_FAILED.load(Ordering::Acquire) {
            crate::serial_println!(
                "FORCED_RECLAIM_QUEUE_CONTENTION: pid={pid}'s publisher found the pending queue held by a peer (try-lock probe failed)"
            );
        }
    }
    queued
}

/// `force_reclaim_queue_contention`: the pid whose publication is forced, and
/// whether its publisher's probe found the pending queue held.
#[cfg(feature = "force_reclaim_queue_contention")]
static FORCED_CONTENTION_PID: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "force_reclaim_queue_contention")]
static FORCED_CONTENTION_PROBE_FAILED: AtomicBool = AtomicBool::new(false);

/// Called by `push_pending_or_abandon` just before it takes the pending queue.
/// For the forced pid, a failed try-lock here is the point where the publisher
/// used to give up its receipt; the guard of a successful one is dropped at
/// once.
#[cfg(feature = "force_reclaim_queue_contention")]
fn probe_forced_contention(pid: Option<u64>) {
    if pid.is_some_and(|pid| FORCED_CONTENTION_PID.load(Ordering::Acquire) == pid)
        && PENDING_PROCESS_RECLAIMS.try_lock().is_none()
    {
        FORCED_CONTENTION_PROBE_FAILED.store(true, Ordering::Release);
    }
}

/// Hold the real publication queue on a peer until the publisher's probe has
/// found it held. This forces the first `sigkill_teardown_test` victim killed
/// by its own parent whose receipt carries page tables (the forked V2), and
/// the first whose receipt carries no page tables (the CLONE_VM victim). V1 is
/// killed by a helper and is left to `force_exit_report_reap_race`, which
/// needs its parent free to reap. This changes only scheduling of the holder;
/// the victim takes the production enqueue path and the userspace test keeps
/// its ordinary pairing requirement.
#[cfg(all(target_arch = "aarch64", feature = "force_reclaim_queue_contention"))]
fn force_reclaim_queue_contention(reclaim: &PendingProcessReclaim) -> bool {
    static ROOTED_ARMED: AtomicBool = AtomicBool::new(true);
    static ROOTLESS_ARMED: AtomicBool = AtomicBool::new(true);
    static HELD: AtomicBool = AtomicBool::new(false);
    fn counter() -> u64 {
        let value: u64;
        unsafe {
            core::arch::asm!("mrs {}, cntvct_el0", out(reg) value, options(nomem, nostack));
        }
        value
    }
    let publisher = scheduler::current_thread_id();
    let victim = crate::process::with_process_manager(|manager| {
        let killer = publisher
            .and_then(|thread| manager.find_process_by_thread(thread))
            .map(|(pid, _)| pid);
        manager
            .get_process(ProcessId::new(reclaim.pid))
            .is_some_and(|row| {
                row.name.contains("sigkill_teardown_test")
                    && row.parent.is_some()
                    && row.parent == killer
            })
    })
    .unwrap_or(false);
    if !victim {
        return false;
    }
    let rooted = reclaim.page_table.is_some() || !reclaim.old_page_tables.is_empty();
    let armed = if rooted { &ROOTED_ARMED } else { &ROOTLESS_ARMED };
    if !armed.swap(false, Ordering::AcqRel) {
        return false;
    }
    let online = crate::arch_impl::aarch64::smp::cpus_online() as usize;
    assert!(online > 1, "queue contention regression requires a peer CPU");
    let cpu = crate::arch_impl::aarch64::percpu::Aarch64PerCpu::cpu_id() as usize;
    let frequency = crate::arch_impl::aarch64::timer::frequency_hz();
    HELD.store(false, Ordering::Release);
    FORCED_CONTENTION_PROBE_FAILED.store(false, Ordering::Release);
    FORCED_CONTENTION_PID.store(reclaim.pid, Ordering::Release);
    crate::task::kthread::kthread_run_on_cpu(
        move || {
            let _queue = PENDING_PROCESS_RECLAIMS.lock();
            HELD.store(true, Ordering::Release);
            let start = counter();
            while !FORCED_CONTENTION_PROBE_FAILED.load(Ordering::Acquire)
                && counter().wrapping_sub(start) < frequency
            {
                core::hint::spin_loop();
            }
            assert!(
                FORCED_CONTENTION_PROBE_FAILED.load(Ordering::Acquire),
                "publisher's probe did not find the pending queue held"
            );
            // The publisher takes the queue right after its probe, with its
            // interrupts masked; keep holding so that acquisition waits too.
            let start = counter();
            while counter().wrapping_sub(start) < frequency / 1000 {
                core::hint::spin_loop();
            }
        },
        "reclaim-queue-holder",
        (cpu + 1) % online,
    )
    .expect("queue contention holder");
    let start = counter();
    while !HELD.load(Ordering::Acquire) && counter().wrapping_sub(start) < frequency {
        core::hint::spin_loop();
    }
    assert!(HELD.load(Ordering::Acquire), "peer did not hold reclaim queue");
    true
}

/// Close extracted file descriptor entries outside the PM lock.
///
/// This performs the same cleanup as Process::close_all_fds() but operates on
/// a Vec of entries that were extracted from the FD table under PM lock via
/// Process::take_fd_entries(). This avoids holding PM lock during pipe wakeups,
/// PTY refcounting, TCP close, etc.
///
/// CRITICAL: No PM lock is held when this runs.
pub(crate) fn close_extracted_fds(entries: impl IntoIterator<Item = (usize, FileDescriptor)>) {
    for (_fd, fd_entry) in entries {
        close_extracted_fd(fd_entry);
    }
}

/// Close one descriptor that is in no table (extracted, or an SCM_RIGHTS
/// reference that was never installed), as `close_extracted_fds` does. It
/// allocates nothing. No PM lock may be held.
pub(crate) fn close_extracted_fd(fd_entry: FileDescriptor) {
    use crate::ipc::FdKind;

    match fd_entry.kind {
        // IPC hooks ran at extraction while the process identity was held.
        FdKind::Ipc(_) => {}
        FdKind::PipeRead(buffer) => {
            let notifications = buffer.lock().close_read();
            notifications.deliver();
        }
        FdKind::PipeWrite(buffer) => {
            let notifications = buffer.lock().close_write();
            notifications.deliver();
        }
        FdKind::PtyMaster(pair) => crate::tty::pty::close_master_ref(&pair),
        FdKind::PtySlave(pair) => crate::tty::pty::close_slave_ref(&pair),
        FdKind::FifoRead(_, buffer, entry) => {
            crate::ipc::fifo::close_fifo_read(&entry);
            let notifications = buffer.lock().close_read();
            notifications.deliver();
        }
        FdKind::FifoReadWrite(_, buffer, entry) => {
            crate::ipc::fifo::close_fifo_read(&entry);
            crate::ipc::fifo::close_fifo_write(&entry);
            let read = buffer.lock().close_read();
            read.deliver();
            let write = buffer.lock().close_write();
            write.deliver();
        }
        FdKind::FifoWrite(_, buffer, entry) => {
            crate::ipc::fifo::close_fifo_write(&entry);
            let notifications = buffer.lock().close_write();
            notifications.deliver();
        }
        _ => {} // StdIo, RegularFile, Directory, Device, etc. — no action needed
    }
}

/// Integration functions for scheduling processes as tasks
pub struct ProcessScheduler;

impl ProcessScheduler {
    /// Handle process exit from scheduler context.
    ///
    /// Two-phase design to minimize PM lock hold time and prevent deadlocks:
    ///
    /// Phase 1 (under PM lock): Mark process terminated, extract FD entries,
    ///   set SIGCHLD on parent, collect parent thread ID for wakeup.
    ///   No logging, no pipe wakeups, no scheduler calls.
    ///
    /// Phase 2 (no PM lock): Close extracted FDs (pipe wakeups, PTY cleanup),
    ///   wake parent thread via scheduler, log the exit.
    ///
    /// This prevents a system-wide hang on ARM64 SMP where the PM lock (acquired
    /// with interrupts disabled on all CPUs) combined with logging (which acquires
    /// SERIAL and framebuffer locks) creates an unbreakable deadlock.
    pub fn handle_thread_exit(thread_id: u64, exit_code: i32) {
        Self::thread_exit(thread_id, exit_code, false);
    }

    /// `handle_thread_exit` for the calling thread's own exit on ARM64
    /// (`sys_exit_aarch64`), which has already left its TTBR0 and holds
    /// preemption disabled: when its row is the last on its address space,
    /// the space is retired here, before the row turns Terminated and its
    /// parent is woken (`retire_own_space`). Other callers exit a thread that
    /// may not be the one running, and leave its space to the queue.
    ///
    /// x86_64: `sys_exit`, inside the system call (preemption disabled); this
    /// CPU loads the master kernel PML4 before its space is retired, once the
    /// exit's last access to user memory (the futex and SEM_UNDO work) is done.
    pub fn handle_own_exit(thread_id: u64, exit_code: i32) {
        Self::thread_exit(thread_id, exit_code, true);
    }

    fn thread_exit(thread_id: u64, exit_code: i32, own_exit: bool) {
        crate::trace_count!(crate::tracing::providers::teardown::TEARDOWN_ENTRY_EXIT);
        // The priority-inheritance futexes it owns pass to their waiters, and
        // one it is blocked on stops counting it. Before PM: the futex table
        // is never taken under it.
        crate::syscall::futex::pi_thread_exit(thread_id);
        // The last thread of a process applies its SEM_UNDO adjustments
        // before Phase 1 makes the row a zombie its parent can reap.
        crate::ipc::sysv::thread_exit(thread_id);
        // So are its windows destroyed, when it is the group's last running thread.
        crate::window::thread_exit(thread_id);
        // So is the working directory released: rmdir refuses a directory
        // that is anyone's working directory, and a reaped row stays resident
        // until its address space retires (when the exit queued it, at the
        // next drain), so a parent that reaps the child and then removes the
        // directory it ran in would find it busy. Dropped after PM.
        let released = crate::process::manager()
            .as_mut()
            .and_then(|manager| manager.find_process_by_thread_mut(thread_id))
            .map(|(_, process)| process.cwd.release());
        drop(released);
        // Capture the claimer before taking PM. This is a separate scheduler-only
        // acquisition; no scheduler state is consulted while PM is live.
        let report_claimer = scheduler::current_thread_id().unwrap_or(thread_id);
        // Charge an exiting thread's last interval before its row turns
        // Terminated, so a parent that reaps the row reads all of its CPU time.
        if report_claimer == thread_id {
            scheduler::charge_current_cpu();
        }
        // Phase 0 (own exit): the address space, retired before the row is a
        // zombie its parent can reap. x86_64 leaves the space's root first:
        // the futex and SEM_UNDO work, the exit's user-memory accesses, ran
        // above, and the system call's return switches to another thread.
        let own_space_taken = own_exit && report_claimer == thread_id && {
            #[cfg(target_arch = "x86_64")]
            crate::memory::tlb::load_kernel_root(crate::per_cpu::cpu_id());
            retire_own_space(thread_id)
        };
        #[cfg(target_arch = "aarch64")]
        let _ = own_space_taken;
        // Phase 1: Under PM lock — minimal work only
        let mut gpu_owner = None;
        let phase1_result = {
            if let Some(ref mut manager) = *crate::process::manager() {
                let designated_init = manager.designated_init();
                // The rest of the thread group may still run on this row's
                // address space: it moves to one of them before anything here
                // releases it (#1321).
                if let Some((pid, _)) = manager.find_process_by_thread(thread_id) {
                    manager.hand_off_address_space(pid);
                }
                let group_wake = manager.last_group_row_exiting(thread_id);
                // A leader whose other threads still run has not exited as a
                // process: its parent gets SIGCHLD when the last of them ends
                // (`group_exited`), not now. A thread's row is nobody's child:
                // its exit is not reported, and no parent waits for it.
                let thread_row = manager
                    .find_process_by_thread(thread_id)
                    .is_some_and(|(_, row)| row.is_non_leader_thread());
                let sigchld_withheld = thread_row
                    || manager
                        .find_process_by_thread(thread_id)
                        .is_some_and(|(pid, _)| manager.leader_waits_for_group(pid));
                let terminal_exit = manager.find_process_by_thread(thread_id)
                    .map(|(pid, _)| pid)
                    .and_then(|pid| crate::tty::ctty::on_exit_locked(manager, pid));
                if let Some((pid, process)) = manager.find_process_by_thread_mut(thread_id) {
                    let already_terminated = process.is_terminated();
                    // `terminate` left this row's address space for this hook
                    // because the group still ran on it; nothing walked it.
                    let deferred_release = already_terminated
                        && core::mem::take(&mut process.address_space_release_deferred);
                    crate::tracing::providers::teardown::record_exit_request(already_terminated);
                    if !already_terminated {
                        process.exit_notifications.seed();
                    }
                    let parent_pid = process.parent;
                    let process_name = crate::process::LogName::of(&process.name);

                    // Extract FDs without closing them under the PM lock.
                    let fd_entries = process.take_fd_entries();
                    let retirement_receipt: Option<crate::process::RetirementReceipt> =
                        if already_terminated && !deferred_release {
                            // Preserve the single-CoW-decref invariant: external
                            // terminate() already released these leaves, and the
                            // table's released mark keeps the receipt's walk from
                            // releasing them again. Only its tables are left.
                            defer_remaining_tables(process)
                                .map(crate::process::RetirementReceipt::from_reclaim)
                        } else {
                            #[cfg(target_arch = "aarch64")]
                            // Clearing TTBR0 makes a root safe to defer, not cheap
                            // to walk under PM. Publish the zombie before the
                            // bounded reclaimer audits/releases its mapped leaves.
                            let receipt = defer_remaining_tables(process)
                                .map(crate::process::RetirementReceipt::from_reclaim);
                            // x86_64: a space Phase 0 took is retired or
                            // queued there; otherwise the row's receipt is
                            // made here, as before.
                            #[cfg(target_arch = "x86_64")]
                            let receipt = if own_space_taken {
                                defer_remaining_tables(process)
                                    .map(crate::process::RetirementReceipt::from_reclaim)
                            } else {
                                Some(crate::process::RetirementReceipt::from_reclaim(
                                    defer_process_resources(process),
                                ))
                            };
                            receipt
                        };

                    // Keep termination after release/deferral. Once page_table is
                    // None, cleanup_cow_frames() cannot repeat the CoW walk; moving
                    // terminate()/terminate_minimal() earlier breaks that invariant.
                    process.terminate_minimal(exit_code);
                    // P6a condition C2, paths (a) and (b). No receipt means no
                    // `record_reclaim` will ever arrive for this row: it held
                    // no tables, or an earlier exit already handed them off.
                    // Latch here or the join strands a tombstone. The latch is refused while a
                    // receipt from this row's first exit is still outstanding,
                    // so a repeat exit cannot retire a row whose resources are
                    // still in flight.
                    if retirement_receipt.is_none() {
                        process.note_resources_absent();
                    }
                    // terminate_minimal() is a no-op on a repeat teardown pass, so
                    // preserve and report the first-recorded status.
                    let reported_exit_code = process.exit_code.unwrap_or(exit_code);
                    let report_claimed = process.exit_notifications.claim_report(report_claimer);
                    let sigchld_pending = matches!(
                        process.exit_notifications.sigchld,
                        crate::process::process::ExitObligationState::Pending
                    );

                    // Set SIGCHLD on parent and get parent thread ID for wakeup
                    let child_info = manager
                        .get_process(pid)
                        .map(crate::signal::delivery::child_exit_info);
                    let mut signal_wake = None;
                    let parent_tid = if let Some(parent_pid) = parent_pid.filter(|_| !thread_row) {
                        if let (true, Some(info)) = (sigchld_pending && !sigchld_withheld, child_info) {
                            signal_wake = manager.queue_process_signal(parent_pid, crate::signal::constants::SIGCHLD, info);
                        }
                        if let Some(parent_process) = manager.get_process_mut(parent_pid) {
                            parent_process.main_thread.as_ref().map(|t| t.id)
                        } else {
                            None
                        }
                    } else {
                        None
                    };
                    if sigchld_pending {
                        if let Some(process) = manager.get_process_mut(pid) {
                            process.exit_notifications.complete_sigchld();
                        }
                    }

                    // The children go to their reaper (init's stay with it),
                    // and the groups this exit leaves orphaned with a stopped
                    // member are marked, to be sent SIGHUP and SIGCONT outside
                    // PM. Asked once per row: a signal death has already
                    // terminated the row (`already_terminated`), and this is
                    // still its first ask. These steps make no allocation
                    // (E1-13b).
                    let orphaned = manager.settle_exit_children(pid, designated_init != Some(pid));
                    {
                        gpu_owner = crate::gpu::exited_locked(manager, pid);
                    }
                    // A thread's row, or a child whose parent declines
                    // zombies, is reaped now; it is dropped after PM is
                    // released.
                    let auto_reaped = manager.reap_if_unwaited(pid);
                    // The group's last row has ended after its leader: the
                    // process has now exited, so its parent may reap it.
                    let group_exited = group_wake.map(|leader| manager.group_exited(leader));

                    Some((
                        pid,
                        process_name,
                        fd_entries,
                        parent_tid,
                        signal_wake,
                        retirement_receipt,
                        report_claimed,
                        reported_exit_code,
                        orphaned,
                        auto_reaped,
                        group_exited,
                        terminal_exit,
                    ))
                } else {
                    None
                }
            } else {
                None
            }
        }; // PM lock dropped here
        if let Some(owner) = gpu_owner {
            crate::gpu::owner_ended(owner);
        }

        // Phase 2: No PM lock — safe to do pipe wakeups, scheduler calls, logging
        if let Some((
            pid,
            process_name,
            fd_entries,
            parent_tid,
            signal_wake,
            retirement_receipt,
            report_claimed,
            reported_exit_code,
            orphaned,
            auto_reaped,
            group_exited,
            terminal_exit,
        )) = phase1_result
        {
            // Condition C8: a row the auto-reap removed is destroyed outside PM.
            drop(auto_reaped);
            if let Some(exited) = group_exited {
                wake_group_parent(exited);
            }
            if let Some(mut receipt) = retirement_receipt {
                if let Some(reclaim) = receipt.take_contents() {
                    enqueue_process_reclaim(reclaim);
                }
            }

            // Linux closes descriptors before disassociating the terminal.
            close_extracted_fds(fd_entries);
            if let Some(exit) = terminal_exit {
                crate::tty::ctty::finish_exit(exit);
            }


            if orphaned {
                crate::syscall::signal::signal_orphaned_groups();
            }

            if let Some(tid) = signal_wake {
                scheduler::wake_for_signal(tid, true);
            }
            // Wake the parent's thread if it waits in waitpid. An interruptible
            // wait (pause, a futex wait) is woken only by `signal_wake` above,
            // which is set when the SIGCHLD is one the parent will act on: an
            // ignored SIGCHLD is discarded without waking anybody, as on Linux.
            if let Some(parent_tid) = parent_tid {
                scheduler::wake_for_child_exit(parent_tid);
                crate::tracing::providers::process::trace_waitpid_wake(
                    parent_tid as u16,
                    pid.as_u64() as u16,
                );
            }

            if report_claimed {
                let completing_claimer = scheduler::current_thread_id().unwrap_or(report_claimer);
                redeem_exit_report(pid, reported_exit_code, completing_claimer);
            }

            #[cfg(target_arch = "x86_64")]
            crate::task::dispatch_strand_census::note_exit(thread_id);
            log::debug!(
                "Process {} '{}' (thread {}) exited with code {}",
                pid.as_u64(),
                process_name,
                thread_id,
                exit_code
            );
        }
    }

    /// Get the current process ID from the scheduler context
    #[allow(dead_code)]
    pub fn current_pid() -> Option<ProcessId> {
        // Get current thread from scheduler
        let thread_id = scheduler::current_thread_id()?;

        // Find process that owns this thread
        crate::process::manager().as_ref().and_then(|manager| {
            manager
                .find_process_by_thread(thread_id)
                .map(|(pid, _)| pid)
        })
    }
}

/// Redeem a process's exit report, which `claimer` claimed under
/// PROCESS_MANAGER: the effect runs here, with PM released, and the claim is
/// completed under a fresh hold. The one redemption site for both exit paths,
/// `handle_thread_exit` and `process::exit_process_and_retire`.
pub(crate) fn redeem_exit_report(pid: ProcessId, exit_code: i32, claimer: u64) {
    #[cfg(feature = "btrt")]
    crate::test_framework::btrt::on_process_exit(pid.as_u64(), exit_code);
    #[cfg(not(feature = "btrt"))]
    let _ = exit_code;
    crate::tracing::providers::teardown::record_report(pid.as_u64());
    let _ = crate::process::with_process_manager(|manager| {
        if let Some(process) = manager.get_process_mut(pid) {
            process.exit_notifications.complete_report(claimer);
        }
    });
}

/// A thread group's last row has ended (`ProcessManager::group_exited`):
/// wake its leader's parent, and drop a leader row that parent reaped.
/// Called with PROCESS_MANAGER released (condition C8).
fn wake_group_parent(exited: crate::process::manager::GroupExited) {
    drop(exited.reaped);
    if let Some(tid) = exited.signal_wake {
        scheduler::wake_for_signal(tid, true);
    }
    // As for a single-threaded child's exit: waitpid only, never an
    // interruptible wait for a SIGCHLD the parent discards.
    if let Some(tid) = exited.parent_tid {
        scheduler::wake_for_child_exit(tid);
    }
}

fn next_reclaim_pass_id(mut pass: u32) -> u32 {
    while pass == 0 {
        pass = RECLAIM_PASS_ID
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_add(1);
    }
    pass
}

/// Defer a SIGSEGV-style process exit for a user thread that faulted in kernel mode.
///
/// Returns false only when this CPU's ring is full and the heap could not
/// grow the overflow list; the exit is then lost and the caller says so.
pub fn defer_fault_sigsegv_exit(thread_id: u64) -> bool {
    defer_fault_exit(thread_id, -(crate::signal::constants::SIGSEGV as i32))
}

/// A queued fault exit: the thread id, with the exit status's magnitude in the
/// top byte and its sign in the bit below. Thread ids are allocated upward
/// from 1 and never reach those bits, and the entry is never 0, the empty slot.
const FAULT_EXIT_STATUS_SHIFT: u32 = 56;
const FAULT_EXIT_NEGATIVE: u64 = 1 << 55;

/// Defer the exit of the process of user thread `thread_id`, ended by a
/// signal's default action with `exit_code` (-1 to -255: the signal, with
/// 0x80 for a core dump; or the status of the group exit that sent the
/// SIGKILL). The rest of its thread group dies with it. Returns false as
/// `defer_fault_sigsegv_exit`.
pub fn defer_fault_exit(thread_id: u64, exit_code: i32) -> bool {
    let sign = if exit_code < 0 { FAULT_EXIT_NEGATIVE } else { 0 };
    let thread_id =
        thread_id | sign | (exit_code.unsigned_abs() as u8 as u64) << FAULT_EXIT_STATUS_SHIFT;
    #[cfg(target_arch = "aarch64")]
    let cpu = crate::arch_impl::aarch64::percpu::Aarch64PerCpu::cpu_id() as usize;
    #[cfg(target_arch = "x86_64")]
    let cpu = {
        use crate::arch_impl::PerCpuOps;
        crate::arch_impl::x86_64::percpu::X86PerCpu::cpu_id() as usize
    };

    let idx = cpu.min(DEFERRED_FAULT_EXIT_BUFFERS.len().saturating_sub(1));
    let queued = DEFERRED_FAULT_EXIT_BUFFERS[idx].push(thread_id) || spill_fault_exit(thread_id);
    // Published above; any CPU's next return drains it
    // (`return_work::FAULT_EXITS`).
    #[cfg(target_arch = "aarch64")]
    if queued {
        crate::arch_impl::aarch64::return_work::post_all(crate::arch_impl::aarch64::return_work::FAULT_EXITS);
    }
    #[cfg(target_arch = "x86_64")]
    if let Some(daemon) = FAULT_EXIT_DAEMON.get() {
        crate::task::kthread::kthread_unpark(daemon);
        // Publishing a fatal signal's status cannot wait a busy CPU's quantum.
        scheduler::expedite_thread(daemon.tid());
    }
    queued
}

/// Drain deferred kernel-fault exits from a normal scheduling context.
pub fn drain_deferred_fault_sigsegv_exits() {
    // The rings are drained, and the overflow list taken whole, before any
    // exit is handled, as when they were collected, and without allocating:
    // a fault exit cannot be refused (E1-13). The overflow's next spill
    // reserves its room again (`spill_fault_exit`).
    let mut ring_exits = [[0u64; DEFERRED_FAULT_EXIT_SLOTS]; scheduler::MAX_CPUS];
    let mut ring_counts = [0usize; scheduler::MAX_CPUS];
    for (cpu, buf) in DEFERRED_FAULT_EXIT_BUFFERS.iter().enumerate() {
        buf.drain(|entry| {
            ring_exits[cpu][ring_counts[cpu]] = entry;
            ring_counts[cpu] += 1;
        });
    }
    let overflow = crate::arch_without_interrupts(|| core::mem::take(&mut *DEFERRED_FAULT_EXIT_OVERFLOW.lock()));
    let rings = ring_exits
        .iter()
        .zip(ring_counts.iter())
        .flat_map(|(exits, &count)| exits[..count].iter().copied());
    for entry in rings.chain(overflow) {
        let tid = entry & (FAULT_EXIT_NEGATIVE - 1);
        let magnitude = (entry >> FAULT_EXIT_STATUS_SHIFT) as i32;
        let exit_code = if entry & FAULT_EXIT_NEGATIVE != 0 { -magnitude } else { magnitude };
        // A fatal signal ends the whole process, not one thread (POSIX).
        let pid = crate::process::with_process_manager(|manager| {
            manager.find_process_by_thread(tid).map(|(pid, _)| pid)
        })
        .flatten();
        if let Some(pid) = pid {
            crate::signal::delivery::terminate_thread_group_peers(pid, exit_code);
        }
        ProcessScheduler::handle_thread_exit(tid, exit_code);
    }
    // Exits that could not be queued were left on their rows; one row is
    // taken at a time, so finding them allocates nothing.
    if UNQUEUED_FATAL_EXITS.swap(false, Ordering::AcqRel) {
        while let Some((tid, exit_code)) = crate::process::with_process_manager(|manager| {
            manager.take_unqueued_fatal_exit()
        })
        .flatten()
        {
            let pid = crate::process::with_process_manager(|manager| {
                manager.find_process_by_thread(tid).map(|(pid, _)| pid)
            })
            .flatten();
            if let Some(pid) = pid {
                crate::signal::delivery::terminate_thread_group_peers(pid, exit_code);
            }
            ProcessScheduler::handle_thread_exit(tid, exit_code);
        }
    }
}

/// x86_64: the kernel thread that runs deferred fault exits (#511).
///
/// An exit can block and takes locks other CPUs hold, so it runs in a thread
/// of its own, which a dispatch saves and resumes. x86 restarts its idle
/// thread at the top of `idle_loop` on every dispatch, abandoning whatever it
/// was doing, so an exit drained from the idle loop could be cut off half
/// done by the next tick.
#[cfg(target_arch = "x86_64")]
static FAULT_EXIT_DAEMON: spin::Once<crate::task::kthread::KthreadHandle> = spin::Once::new();

/// x86_64: start the fault-exit kernel thread. Called once during boot,
/// before any user process exists.
#[cfg(target_arch = "x86_64")]
pub fn start_fault_exit_daemon() {
    let daemon = FAULT_EXIT_DAEMON.call_once(|| {
        crate::task::kthread::kthread_run(fault_exit_daemon, "kfaultexit")
            .expect("could not spawn the fault-exit kernel thread")
    });
    // A fatal signal kills the rest of its thread group from this thread, so
    // it ranks above every real-time thread: runnable SCHED_FIFO threads on
    // every CPU cannot hold the group's deaths off (#1033).
    crate::task::scheduler::set_sched_policy(
        daemon.tid(),
        crate::task::thread::SchedPolicy::KERNEL_EXIT,
    );
}

#[cfg(target_arch = "x86_64")]
fn fault_exit_daemon() {
    loop {
        drain_deferred_fault_sigsegv_exits();
        crate::task::kthread::kthread_park_if(|| !fault_exits_pending());
    }
}

/// The kernel thread that drains deferred reclamation on a timer (ruling S26).
///
/// The other drains run when a CPU goes idle or a process is created, execs or
/// exits. On a machine whose CPUs stayed busy without such an event, receipts
/// stayed queued for as long as that lasted: #1923's one-vCPU SIGKILL
/// teardown wait did not end, because the only other runnable thread was a
/// spinning CLONE_VM sibling. The timer interrupt only wakes this thread, as it
/// wakes any sleeper; the drain itself runs here, in thread context, where it
/// may take its locks and free frames.
static RECLAIM_DAEMON: spin::Once<crate::task::kthread::KthreadHandle> = spin::Once::new();

/// The daemon's sleep between passes while a receipt waits: a pass that finds
/// a receipt's two-epoch fence still open tries again after this.
pub(crate) const RECLAIM_DAEMON_RETRY_NS: u64 = 10_000_000;
/// The daemon's sleep while both queues are empty, which bounds how long a
/// receipt queued on a busy machine waits for its first pass.
pub(crate) const RECLAIM_DAEMON_IDLE_NS: u64 = 100_000_000;

/// Start the deferred-reclaim kernel thread. Called once during boot, before
/// any user process exists.
pub fn start_reclaim_daemon() {
    let daemon = RECLAIM_DAEMON.call_once(|| {
        crate::task::kthread::kthread_run(reclaim_daemon, "kreclaimd")
            .expect("could not spawn the deferred-reclaim kernel thread")
    });
    // Real-time threads spinning on each CPU must not hold reclamation off
    // either. Each pass is bounded (one selection, a frame budget), and the
    // thread sleeps between passes.
    crate::task::scheduler::set_sched_policy(
        daemon.tid(),
        crate::task::thread::SchedPolicy::KERNEL_EXIT,
    );
}

fn reclaim_daemon() {
    // A kernel thread may start with interrupts masked; this one sleeps on the
    // timer and must be preemptible between passes.
    unsafe { crate::arch_enable_interrupts() };
    loop {
        #[cfg(feature = "boot_tests")]
        BOOT_RECLAIM_DAEMON_PASSES.fetch_add(1, Ordering::Relaxed);
        reclaim_deferred_process_resources();
        reclaim_daemon_sleep(if reclaim_work_queued() {
            RECLAIM_DAEMON_RETRY_NS
        } else {
            RECLAIM_DAEMON_IDLE_NS
        });
    }
}

/// Whether a receipt is queued or parked. Each queue is held on its own, as
/// their lock order requires.
/// Receipts waiting for a reclaim pass, and receipts parked by one
/// (`/proc/breenix/frames`).
pub fn reclaim_queue_lengths() -> (usize, usize) {
    (
        crate::arch_without_interrupts(|| PENDING_PROCESS_RECLAIMS.lock().len()),
        crate::arch_without_interrupts(|| PARKED_PROCESS_RECLAIMS.lock().len()),
    )
}

/// One queued or parked receipt, as the census copies it under its queue's
/// lock: what the rows of `/proc/breenix/frames` are made from.
#[derive(Clone, Copy)]
struct ReceiptSnapshot {
    pid: u64,
    queue: super::receipt_census::Queue,
    failures: u8,
    lock_free: super::receipt_census::LockFree,
    /// Its roots: the range of the census's roots copy.
    roots: (usize, usize),
}

impl PendingProcessReclaim {
    /// The receipt's lock-free legs as the drain's scan takes them, with the
    /// first CPU short of the fence when that is what holds it. Atomics only,
    /// so it is taken under the queue's lock.
    fn census_lock_free(&self, snapshot: &scheduler::RetirementSnapshot) -> super::receipt_census::LockFree {
        use super::receipt_census::LockFree;
        match self.lock_free_root_proof(snapshot, false).blocker() {
            Some(RootBlocker::Epoch) => LockFree::Epoch(snapshot.first_cpu_short_of(&self.after_epoch)),
            Some(RootBlocker::Hardware) => LockFree::Hardware,
            Some(RootBlocker::Shadow) => LockFree::Shadow,
            Some(RootBlocker::Cached | RootBlocker::LiveRow) | None => LockFree::Clear,
        }
    }

    fn census_snapshot(
        &self,
        queue: super::receipt_census::Queue,
        snapshot: &scheduler::RetirementSnapshot,
        roots: &mut crate::fs::procfs::report::Rows<'_, u64>,
    ) -> Option<ReceiptSnapshot> {
        let first = roots.as_slice().len();
        for page_table in self.page_table.iter().chain(self.old_page_tables.iter()) {
            if !roots.push(page_table.level_4_frame().start_address().as_u64()) {
                return None;
            }
        }
        Some(ReceiptSnapshot {
            pid: self.pid,
            queue,
            failures: self.proof_failures,
            lock_free: self.census_lock_free(snapshot),
            roots: (first, roots.as_slice().len()),
        })
    }
}

/// Copy each receipt of `queue` out under its lock, appending to `out` and
/// its roots to `roots`; false when they do not fit.
fn census_queue(
    queue: super::receipt_census::Queue,
    out: &mut crate::fs::procfs::report::Rows<'_, ReceiptSnapshot>,
    roots: &mut crate::fs::procfs::report::Rows<'_, u64>,
) -> bool {
    let lock = match queue {
        super::receipt_census::Queue::Pending => &PENDING_PROCESS_RECLAIMS,
        super::receipt_census::Queue::Parked => &PARKED_PROCESS_RECLAIMS,
    };
    crate::arch_without_interrupts(|| {
        let receipts = lock.lock();
        let snapshot = scheduler::RetirementSnapshot::capture();
        receipts.iter().all(|receipt| receipt.census_snapshot(queue, &snapshot, roots).is_some_and(|row| out.push(row)))
    })
}

/// The most receipts, and their roots, the frames report copies out.
const CENSUS_RECEIPTS: usize = 128;
const CENSUS_ROOTS: usize = 512;

/// Each queued and parked receipt with the first retirement leg that holds
/// it, for `/proc/breenix/frames` (DEV-141(2)(4)). Each queue is copied under
/// its own lock, as their lock order requires; the legs that take the
/// scheduler's and the process manager's locks are asked after both are
/// released, as the drain asks them after its scan. A receipt the drain has
/// taken out of the queue at that moment is in neither copy. The copies are
/// in `scratch`, so the frames report takes no heap block (#3714): more
/// receipts than `CENSUS_RECEIPTS`, or roots than `CENSUS_ROOTS`, do not fit
/// and fail the report with `fmt::Error`, as a row that does not fit its
/// text does.
pub fn reclaim_receipt_census(
    text: &mut dyn core::fmt::Write,
    scratch: &mut crate::fs::procfs::report::Scratch<'_>,
) -> core::fmt::Result {
    use super::receipt_census::{classify, Queue, Row};

    let mut snapshots = scratch.rows(CENSUS_RECEIPTS);
    let mut roots = scratch.rows(CENSUS_ROOTS);
    if !census_queue(Queue::Pending, &mut snapshots, &mut roots) || !census_queue(Queue::Parked, &mut snapshots, &mut roots) {
        return Err(core::fmt::Error);
    }
    let roots = roots.as_slice();
    for receipt in snapshots.as_slice() {
        let held = &roots[receipt.roots.0..receipt.roots.1];
        let names_root = |candidate: u64| held.iter().any(|&root| roots_match(candidate, root));
        let wait = classify(
            receipt.lock_free,
            || scheduler::cached_root_holder(names_root),
            || {
                crate::process::manager()
                    .as_ref()
                    .and_then(|manager| manager.live_row_naming_root(names_root))
            },
        );
        writeln!(text, "{}", Row { pid: receipt.pid, queue: receipt.queue, failures: receipt.failures, wait })?;
    }
    Ok(())
}

fn reclaim_work_queued() -> bool {
    crate::arch_without_interrupts(|| !PENDING_PROCESS_RECLAIMS.lock().is_empty())
        || crate::arch_without_interrupts(|| !PARKED_PROCESS_RECLAIMS.lock().is_empty())
}

/// Block on the scheduler's timer heap for `interval_ns`, releasing the CPU
/// immediately rather than retaining it in HLT until the next timer tick.
fn reclaim_daemon_sleep(interval_ns: u64) {
    use crate::task::thread::ThreadState;

    let Some(tid) = scheduler::current_thread_id() else {
        crate::arch_halt_with_interrupts();
        return;
    };
    let (seconds, nanos) = crate::time::get_monotonic_time_ns();
    let wake_at = seconds
        .saturating_mul(1_000_000_000)
        .saturating_add(nanos)
        .saturating_add(interval_ns);
    scheduler::with_current(|sched| sched.block_current_for_timer(wake_at));
    scheduler::yield_current();
    loop {
        crate::arch_halt_while_blocked();
        if scheduler::thread_state(tid) != Some(ThreadState::BlockedOnTimer) {
            break;
        }
    }
}

/// Whether the running thread is the reclaim daemon, read from this CPU's own
/// current-thread pointer without a lock. Only meaningful where the caller
/// cannot migrate, as inside a drain's non-preemptible pass.
#[cfg(feature = "boot_tests")]
fn current_thread_is_reclaim_daemon() -> bool {
    let Some(daemon) = RECLAIM_DAEMON.get() else {
        return false;
    };
    #[cfg(target_arch = "x86_64")]
    let current = crate::per_cpu::current_thread_id_lock_free();
    #[cfg(target_arch = "aarch64")]
    let current = {
        let thread =
            crate::per_cpu_aarch64::current_thread_ptr() as *const crate::task::thread::Thread;
        // SAFETY: a non-null per-CPU current-thread pointer names the thread
        // this CPU is running, which outlives its own execution here.
        (!thread.is_null()).then(|| unsafe { (*thread).id })
    };
    current == Some(daemon.tid())
}

/// boot_tests: while set, production drains other than the reclaim daemon's
/// refuse their passes, so `reclaim_busy_oracle` sees a machine where only the
/// daemon drains, deterministically rather than by placement luck.
#[cfg(feature = "boot_tests")]
static BOOT_RECLAIM_DAEMON_ONLY: AtomicBool = AtomicBool::new(false);
/// boot_tests: passes the reclaim daemon has started.
#[cfg(feature = "boot_tests")]
static BOOT_RECLAIM_DAEMON_PASSES: AtomicU64 = AtomicU64::new(0);
/// boot_tests: daemon passes that got past the drain's refusals into the
/// selection loop, so a failing oracle can tell a refused daemon from a blocked receipt.
#[cfg(feature = "boot_tests")]
static BOOT_RECLAIM_DAEMON_ADMITTED: AtomicU64 = AtomicU64::new(0);
/// boot_tests: the pid whose retirement `reclaim_busy_oracle` watches.
#[cfg(feature = "boot_tests")]
static BOOT_RECLAIM_WATCH_PID: AtomicU64 = AtomicU64::new(0);
/// boot_tests: how the watched pid was retired.
#[cfg(feature = "boot_tests")]
static BOOT_RECLAIM_WATCH_STATE: core::sync::atomic::AtomicU8 =
    core::sync::atomic::AtomicU8::new(BootReclaimWatch::Pending as u8);

/// How the pid `reclaim_busy_oracle` watches was retired.
#[cfg(feature = "boot_tests")]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub(crate) enum BootReclaimWatch {
    Pending = 0,
    ByDaemon = 1,
    ByOtherDrain = 2,
}

/// boot_tests: let only the reclaim daemon's passes run (`true`), or the
/// other drains again (`false`).
#[cfg(feature = "boot_tests")]
pub(crate) fn boot_set_reclaim_daemon_only(only: bool) {
    BOOT_RECLAIM_DAEMON_ONLY.store(only, Ordering::Release);
}

/// boot_tests: whether the reclaim daemon was started.
#[cfg(feature = "boot_tests")]
pub(crate) fn boot_reclaim_daemon_started() -> bool {
    RECLAIM_DAEMON.get().is_some()
}

/// boot_tests: passes the reclaim daemon has started.
#[cfg(feature = "boot_tests")]
pub(crate) fn boot_reclaim_daemon_passes() -> u64 {
    BOOT_RECLAIM_DAEMON_PASSES.load(Ordering::Relaxed)
}

/// boot_tests: daemon passes admitted into the selection loop.
#[cfg(feature = "boot_tests")]
pub(crate) fn boot_reclaim_daemon_admitted() -> u64 {
    BOOT_RECLAIM_DAEMON_ADMITTED.load(Ordering::Relaxed)
}

/// Count a daemon pass that reached the selection loop. Runs inside the
/// drain's non-preemptible pass.
fn boot_note_daemon_admitted() {
    #[cfg(feature = "boot_tests")]
    if current_thread_is_reclaim_daemon() {
        BOOT_RECLAIM_DAEMON_ADMITTED.fetch_add(1, Ordering::Relaxed);
    }
}

/// boot_tests: watch `pid`'s retirement (0 stops watching).
#[cfg(feature = "boot_tests")]
pub(crate) fn boot_reclaim_watch(pid: u64) {
    BOOT_RECLAIM_WATCH_STATE.store(BootReclaimWatch::Pending as u8, Ordering::Release);
    BOOT_RECLAIM_WATCH_PID.store(pid, Ordering::Release);
}

/// boot_tests: how the watched pid was retired, if it was.
#[cfg(feature = "boot_tests")]
pub(crate) fn boot_reclaim_watch_state() -> BootReclaimWatch {
    match BOOT_RECLAIM_WATCH_STATE.load(Ordering::Acquire) {
        1 => BootReclaimWatch::ByDaemon,
        2 => BootReclaimWatch::ByOtherDrain,
        _ => BootReclaimWatch::Pending,
    }
}

/// A production pass refused while `BOOT_RECLAIM_DAEMON_ONLY` is set and the
/// running thread is not the daemon. False outside boot_tests.
fn boot_daemon_only_refuses(boot_test_owned: bool) -> bool {
    #[cfg(feature = "boot_tests")]
    {
        !boot_test_owned
            && BOOT_RECLAIM_DAEMON_ONLY.load(Ordering::Acquire)
            && !current_thread_is_reclaim_daemon()
    }
    #[cfg(not(feature = "boot_tests"))]
    {
        let _ = boot_test_owned;
        false
    }
}

/// Record who retired the watched pid. Runs in the drain's retire arm.
fn boot_note_watched_reclaim(pid: u64) {
    #[cfg(feature = "boot_tests")]
    if pid != 0 && BOOT_RECLAIM_WATCH_PID.load(Ordering::Acquire) == pid {
        let state = if current_thread_is_reclaim_daemon() {
            BootReclaimWatch::ByDaemon
        } else {
            BootReclaimWatch::ByOtherDrain
        };
        BOOT_RECLAIM_WATCH_STATE.store(state as u8, Ordering::Release);
    }
    #[cfg(not(feature = "boot_tests"))]
    let _ = pid;
}

fn record_root_blocker(blocker: RootBlocker) {
    #[cfg(target_arch = "aarch64")]
    {
        use crate::process::stage;
        stage::work_count(match blocker {
            RootBlocker::Epoch => stage::RECLAIM_EPOCH,
            RootBlocker::Hardware => stage::RECLAIM_HARDWARE,
            RootBlocker::Shadow => stage::RECLAIM_SHADOW,
            RootBlocker::Cached => stage::RECLAIM_CACHED,
            RootBlocker::LiveRow => stage::RECLAIM_LIVE_ROW,
        });
    }
    match blocker {
        RootBlocker::Epoch => {
            crate::trace_count!(crate::tracing::providers::teardown::ROOT_PROOF_BLOCKED_EPOCH);
        }
        RootBlocker::Hardware => {
            crate::trace_count!(crate::tracing::providers::teardown::ROOT_PROOF_BLOCKED_HW);
        }
        RootBlocker::Shadow => {
            crate::trace_count!(crate::tracing::providers::teardown::ROOT_PROOF_BLOCKED_SHADOW);
        }
        RootBlocker::Cached => {
            crate::trace_count!(crate::tracing::providers::teardown::ROOT_PROOF_BLOCKED_CACHED);
        }
        RootBlocker::LiveRow => {
            crate::trace_count!(crate::tracing::providers::teardown::ROOT_PROOF_BLOCKED_LIVE_ROW);
        }
    }
}

fn record_unpark(reason: UnparkReason) {
    match reason {
        UnparkReason::Epoch => {
            crate::trace_count!(crate::tracing::providers::teardown::RECLAIM_UNPARKED_EPOCH);
        }
        UnparkReason::Row => {
            crate::trace_count!(crate::tracing::providers::teardown::RECLAIM_UNPARKED_ROW);
        }
        UnparkReason::Age => {
            crate::trace_count!(crate::tracing::providers::teardown::RECLAIM_UNPARKED_AGE);
        }
    }
    crate::trace_count_add!(
        crate::tracing::providers::teardown::RECLAIM_PARK_RESIDENT,
        u64::MAX
    );
}

fn park_reclaim(mut reclaim: PendingProcessReclaim) {
    let snapshot_at_park = scheduler::RetirementSnapshot::capture();
    let fence_at_park = snapshot_at_park.as_fence();
    let row_epoch_at_park = ROW_REMOVAL_EPOCH.load(Ordering::Relaxed);
    #[cfg(feature = "boot_tests")]
    if BOOT_RECLAIM_TEST_OWNER.load(Ordering::Acquire) != 0 {
        for (slot, epoch) in BOOT_RECLAIM_LAST_PARK_EPOCHS
            .iter()
            .zip(snapshot_at_park.epochs)
        {
            slot.store(epoch, Ordering::Relaxed);
        }
        BOOT_RECLAIM_LAST_PARK_MASK.store(snapshot_at_park.online_mask, Ordering::Relaxed);
        BOOT_RECLAIM_LAST_PARK_ROW_EPOCH.store(row_epoch_at_park, Ordering::Relaxed);
    }
    let park_record = ParkRecord {
        fence_at_park,
        row_epoch_at_park,
        age_epoch_sum_at_park: snapshot_at_park.epoch_sum(fence_at_park.online_mask),
    };
    let immediate_unpark = park_record
        .unpark_reason(&snapshot_at_park, row_epoch_at_park)
        .is_some();
    reclaim.parked = Some(park_record);
    let mut reclaim = Some(reclaim);
    let parked = crate::arch_without_interrupts(|| {
        let mut parked = PARKED_PROCESS_RECLAIMS.lock();
        if parked.try_reserve(1).is_err() {
            false
        } else {
            parked.push(reclaim.take().expect("reclaim parked once"));
            true
        }
    });
    if !parked {
        let mut reclaim = reclaim.take().expect("unparked reclaim retained");
        reclaim.parked = None;
        push_pending_or_abandon(reclaim, None);
        return;
    }
    if immediate_unpark {
        crate::trace_count!(crate::tracing::providers::teardown::RECLAIM_PARK_IMMEDIATE_UNPARK);
    }
    crate::trace_count!(crate::tracing::providers::teardown::RECLAIM_PARKED);
    crate::trace_count!(crate::tracing::providers::teardown::RECLAIM_PARK_RESIDENT);
}

/// Move each parked receipt whose park has ended back to the pending queue.
///
/// One receipt at a time: it leaves the parked queue in one hold, and is
/// queued after that hold ends, so no hold takes the other queue and the sweep
/// stages no receipt in a vector of its own. A receipt holding a room queues
/// into the entry that room is owed (E1-13c), so an exhausted heap cannot keep
/// an ended park parked; one with no room is queued, or abandoned and counted
/// with its row settled, by `push_pending_or_abandon` (#3385 review).
fn unpark_sweep_with_snapshot(snapshot: scheduler::RetirementSnapshot, row_epoch: u64) {
    // Where the scan resumes. A removal moves the last receipt into `index`,
    // so it is examined next; a peer's removal in between can only defer a
    // receipt to the next sweep.
    let mut index = 0;
    loop {
        let next = crate::arch_without_interrupts(|| {
            let mut parked = PARKED_PROCESS_RECLAIMS.lock();
            while index < parked.len() {
                let reason = parked[index]
                    .parked
                    .as_ref()
                    .and_then(|record| record.unpark_reason(&snapshot, row_epoch));
                if let Some(reason) = reason {
                    let mut reclaim = parked.swap_remove(index);
                    reclaim.parked = None;
                    reclaim.proof_failures = 0;
                    record_unpark(reason);
                    return Some(reclaim);
                }
                index += 1;
            }
            None
        });
        let Some(reclaim) = next else {
            break;
        };
        push_pending_or_abandon(reclaim, None);
    }
}

fn unpark_sweep() {
    let snapshot = scheduler::RetirementSnapshot::capture();
    let row_epoch = ROW_REMOVAL_EPOCH.load(Ordering::Relaxed);
    unpark_sweep_with_snapshot(snapshot, row_epoch);
}

fn boot_forces_blocker(pid: u64, blocker: RootBlocker, allow_boot_injection: bool) -> bool {
    #[cfg(feature = "boot_tests")]
    {
        allow_boot_injection
            && BOOT_RECLAIM_FORCED_PID.load(Ordering::Acquire) == pid
            && BOOT_RECLAIM_FORCED_BLOCKER.load(Ordering::Acquire) == blocker as u64 + 1
    }
    #[cfg(not(feature = "boot_tests"))]
    {
        let _ = (pid, blocker, allow_boot_injection);
        false
    }
}

fn boot_after_step_two(fence: &scheduler::RetirementFence) {
    #[cfg(feature = "boot_tests")]
    if BOOT_RECLAIM_ADVANCE_AFTER_STEP_TWO.swap(0, Ordering::AcqRel) != 0 {
        for cpu_id in 0..scheduler::MAX_CPUS {
            if fence.online_mask & (1 << cpu_id) != 0 {
                scheduler::force_scheduling_epoch(cpu_id);
            }
        }
    }
    #[cfg(not(feature = "boot_tests"))]
    let _ = fence;
}

fn boot_begin_reclaim_pass(boot_test_owned: bool) {
    #[cfg(feature = "boot_tests")]
    if boot_test_owned {
        let queue_len = crate::arch_without_interrupts(|| PENDING_PROCESS_RECLAIMS.lock().len());
        BOOT_RECLAIM_PASS_START.store(queue_len as u64, Ordering::Relaxed);
        BOOT_RECLAIM_PASS_SELECTIONS.store(0, Ordering::Relaxed);
    }
    #[cfg(not(feature = "boot_tests"))]
    let _ = boot_test_owned;
}

fn boot_note_reclaim_selection(boot_test_owned: bool) {
    #[cfg(feature = "boot_tests")]
    if boot_test_owned {
        BOOT_RECLAIM_PASS_SELECTIONS.fetch_add(1, Ordering::Relaxed);
    }
    #[cfg(not(feature = "boot_tests"))]
    let _ = boot_test_owned;
}

fn boot_finish_reclaim_pass(boot_test_owned: bool) {
    #[cfg(feature = "boot_tests")]
    if boot_test_owned {
        debug_assert!(
            BOOT_RECLAIM_PASS_SELECTIONS.load(Ordering::Relaxed)
                <= BOOT_RECLAIM_PASS_START.load(Ordering::Relaxed)
        );
    }
    #[cfg(not(feature = "boot_tests"))]
    let _ = boot_test_owned;
}

#[path = "reclaim_drain.rs"]
mod reclaim_drain;
pub use reclaim_drain::reclaim_deferred_process_resources;
#[cfg(target_arch = "x86_64")]
pub use reclaim_drain::reclaim_while_idle;

/// One pass. Returns whether a selection retired a receipt or released its
/// step's frames, so that another pass may find more to do
/// (`reclaim_while_idle`).
fn reclaim_deferred_process_resources_for_pass(my_pass: u32, boot_test_owned: bool) -> bool {
    #[cfg(not(feature = "boot_tests"))]
    let _ = boot_test_owned;
    #[cfg(feature = "boot_tests")]
    if !boot_test_owned && BOOT_RECLAIM_TEST_OWNER.load(Ordering::Acquire) != 0 {
        return false;
    }
    if boot_daemon_only_refuses(boot_test_owned) {
        return false;
    }
    let mut progressed = false;
    boot_note_daemon_admitted();
    unpark_sweep();
    boot_begin_reclaim_pass(boot_test_owned);

    // #653 delta (2): production passes run inside a non-preemptible bracket, so
    // the number of receipts one invocation may take is bounded. Boot-owned
    // passes are uncapped and keep their drain-to-quiesce meaning.
    let mut production_selections: u32 = 0;
    let pressured = !boot_test_owned && memory_pressure();

    loop {
        #[cfg(feature = "boot_tests")]
        if !boot_test_owned && BOOT_RECLAIM_TEST_OWNER.load(Ordering::Acquire) != 0 {
            break;
        }
        let reclaim = crate::arch_without_interrupts(|| {
            let mut pending = PENDING_PROCESS_RECLAIMS.lock();
            let _proof_scope = crate::tracing::providers::teardown::ReclaimProofScope::enter();
            let snapshot = scheduler::RetirementSnapshot::capture();
            let ready = pending.iter_mut().position(|reclaim| {
                if reclaim.last_pass == my_pass {
                    crate::trace_count!(crate::tracing::providers::teardown::RECLAIM_PASS_SKIPPED);
                    return false;
                }
                let proof = reclaim.lock_free_root_proof(&snapshot, false);
                if let Some(blocker) = proof.blocker() {
                    record_root_blocker(blocker);
                    return false;
                }
                reclaim.last_pass = my_pass;
                true
            });
            ready.map(|index| taken_from_queue(pending.swap_remove(index)))
        });

        match reclaim {
            Some(mut reclaim) => {
                boot_note_reclaim_selection(boot_test_owned);
                let snapshot = scheduler::RetirementSnapshot::capture();
                let mut proof = reclaim.lock_free_root_proof(&snapshot, true);
                boot_after_step_two(&reclaim.after_epoch);
                #[cfg(target_arch = "x86_64")]
                if proof.blocker().is_none() && !reclaim.release_root_on_peers() {
                    proof = RootProof::blocked(RootBlocker::Shadow);
                }
                if proof.blocker().is_none()
                    && (reclaim.cached_root_is_live()
                        || boot_forces_blocker(reclaim.pid, RootBlocker::Cached, true))
                {
                    proof = RootProof::blocked(RootBlocker::Cached);
                }
                if proof.blocker().is_none()
                    && (reclaim.live_row_names_root()
                        || boot_forces_blocker(reclaim.pid, RootBlocker::LiveRow, true))
                {
                    proof = RootProof::blocked(RootBlocker::LiveRow);
                }

                if let Some(blocker) = proof.blocker() {
                    record_root_blocker(blocker);
                    if matches!(blocker, RootBlocker::Cached | RootBlocker::LiveRow) {
                        reclaim.proof_failures = reclaim.proof_failures.saturating_add(1);
                    }
                    if reclaim.proof_failures == PROOF_FAILURES_BEFORE_PARK {
                        park_reclaim(reclaim);
                    } else {
                        push_pending_or_abandon(reclaim, None);
                    }
                } else if reclaim.reclaim_bounded(if boot_test_owned {
                    crate::memory::process_memory::RETIRE_FRAME_BUDGET
                } else if pressured {
                    u32::MAX
                } else {
                    PRODUCTION_RECLAIM_FRAME_BUDGET
                })
                    == crate::memory::process_memory::RetireProgress::Complete
                {
                    progressed = true;
                    crate::tracing::providers::teardown::record_reclaim(reclaim.pid);
                    boot_note_watched_reclaim(reclaim.pid);
                    // P6a retire arm: settle this row's receipt and, if the reap
                    // already landed, complete the join here.
                    //
                    // Lock order — the one hazard this phase introduces, and the
                    // #609 lesson it obeys. PENDING_PROCESS_RECLAIMS was
                    // released with the `arch_without_interrupts` closure above,
                    // so PM is taken and dropped inside this scope and is never
                    // held across the loop's next PENDING acquisition.
                    // `live_row_names_root` already takes PM one step earlier in
                    // this same iteration, so this adds no lock-order *edge*.
                    // Condition C8: the PM window itself does no destructor work
                    // — the removed row is handed back and dropped below, after
                    // the guard, outside the DAIF-masked window.
                    let mut evicted = None;
                    {
                        let mut manager_guard = crate::process::manager();
                        if let Some(ref mut manager) = *manager_guard {
                            evicted =
                                manager.retire_row(crate::process::ProcessId::new(reclaim.pid));
                        }
                    }
                    drop(evicted);
                } else {
                    progressed = true;
                    crate::trace_count!(
                        crate::tracing::providers::teardown::PT_RETIRE_BUDGET_REQUEUED
                    );
                    push_pending_or_abandon(reclaim, None);
                }

                if !boot_test_owned {
                    production_selections = production_selections.saturating_add(1);
                    // Idle cannot be preempted inside this ownership bracket.
                    // Once a wake requests dispatch, finish this bounded receipt
                    // and leave the rest queued instead of consuming the whole
                    // batch before the recipient can run. Always completing one
                    // selection preserves reclamation progress under load.
                    // Short of memory, frames come first.
                    let cap = if pressured {
                        PRESSURED_PASS_SELECTION_CAP
                    } else {
                        PRODUCTION_PASS_SELECTION_CAP
                    };
                    if production_selections >= cap
                        || (!pressured && scheduler::is_need_resched())
                    {
                        crate::trace_count!(
                            crate::tracing::providers::teardown::RECLAIM_PASS_SELECTION_CAPPED
                        );
                        break;
                    }
                }
            }
            None => break,
        }
    }
    boot_finish_reclaim_pass(boot_test_owned);
    progressed
}

#[cfg(feature = "boot_tests")]
pub(crate) fn boot_reclaim_deferred_process_resources() {
    let my_pass = next_reclaim_pass_id(
        RECLAIM_PASS_ID
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_add(1),
    );
    let _ = reclaim_deferred_process_resources_for_pass(my_pass, true);
}

/// #653 delta (3): drive the production nested-refusal arm on purpose, so the
/// `[RECLAIM_DRAIN:...]` line the gate pins is not a pin on a path that never
/// executes.
///
/// The refusal is the fail-closed residual the fix deliberately keeps: a fatal
/// fault inside an owned pass still latches the claim, because the abandoned
/// owner may hold a detached receipt. A residual nobody can see is a residual
/// nobody can gate on, so this stages the exact condition — the claim already
/// taken — calls the real production entry point, and reports whether the
/// refusal counter moved.
///
/// Runs from the x86 boot-test gate, in ordinary kernel context with the
/// boot-test owner clear, the process-manager lock unheld and no scheduler scope
/// open; every one of those would be refused earlier in the callee and would
/// make the observation below false rather than silently vacuous.
#[cfg(feature = "boot_tests")]
pub fn boot_prove_nested_drain_refusal() -> bool {
    let before = crate::tracing::providers::teardown::RECLAIM_DRAIN_NESTED_REFUSED.aggregate();
    reclaim_preempt_disable();
    if RECLAIM_DRAIN_ACTIVE
        .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
        .is_err()
    {
        reclaim_preempt_enable();
        return false;
    }
    reclaim_deferred_process_resources();
    RECLAIM_DRAIN_ACTIVE.store(false, Ordering::Release);
    reclaim_preempt_enable();
    let observed = crate::tracing::providers::teardown::RECLAIM_DRAIN_NESTED_REFUSED.aggregate()
        == before.wrapping_add(1);
    if observed {
        BOOT_INJECTED_NESTED_REFUSALS.fetch_add(1, Ordering::Relaxed);
    }
    observed
}

/// Injected nested refusals this boot, for the `[RECLAIM_DRAIN:...]` census.
#[cfg(feature = "boot_tests")]
pub fn boot_injected_nested_refusals() -> u64 {
    BOOT_INJECTED_NESTED_REFUSALS.load(Ordering::Relaxed)
}

#[cfg(feature = "boot_tests")]
const BOOT_RECLAIM_PID_BASE: u64 = u64::MAX - 0x1000;

#[cfg(all(feature = "boot_tests", target_arch = "aarch64"))]
fn current_cpu_id() -> u64 {
    crate::arch_impl::aarch64::percpu::Aarch64PerCpu::cpu_id()
}

#[cfg(all(feature = "boot_tests", target_arch = "x86_64"))]
fn current_cpu_id() -> u64 {
    use crate::arch_impl::current::X86PerCpu;
    use crate::arch_impl::PerCpuOps;

    X86PerCpu::cpu_id()
}

#[cfg(feature = "boot_tests")]
pub(crate) struct BootReclaimTestGuard;

#[cfg(feature = "boot_tests")]
impl BootReclaimTestGuard {
    pub(crate) fn enter() -> Result<Self, &'static str> {
        let owner = current_cpu_id().wrapping_add(1);
        BOOT_RECLAIM_TEST_OWNER
            .compare_exchange(0, owner, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| "another reclaim injection is active")?;
        if boot_reclaim_queue_census() != (0, 0) {
            BOOT_RECLAIM_TEST_OWNER.store(0, Ordering::Release);
            return Err("reclaim queues were not quiescent before P1 gate");
        }
        BOOT_RECLAIM_FORCED_PID.store(0, Ordering::Relaxed);
        BOOT_RECLAIM_FORCED_BLOCKER.store(0, Ordering::Relaxed);
        BOOT_RECLAIM_ADVANCE_AFTER_STEP_TWO.store(0, Ordering::Relaxed);
        Ok(Self)
    }
}

#[cfg(feature = "boot_tests")]
impl Drop for BootReclaimTestGuard {
    fn drop(&mut self) {
        BOOT_RECLAIM_FORCED_PID.store(0, Ordering::Release);
        BOOT_RECLAIM_FORCED_BLOCKER.store(0, Ordering::Release);
        BOOT_RECLAIM_ADVANCE_AFTER_STEP_TWO.store(0, Ordering::Release);
        crate::arch_without_interrupts(|| {
            PENDING_PROCESS_RECLAIMS
                .lock()
                .retain(|reclaim| reclaim.pid < BOOT_RECLAIM_PID_BASE);
            let mut parked = PARKED_PROCESS_RECLAIMS.lock();
            let before = parked.len();
            parked.retain(|reclaim| reclaim.pid < BOOT_RECLAIM_PID_BASE);
            for _ in parked.len()..before {
                crate::trace_count_add!(
                    crate::tracing::providers::teardown::RECLAIM_PARK_RESIDENT,
                    u64::MAX
                );
            }
        });
        BOOT_RECLAIM_TEST_OWNER.store(0, Ordering::Release);
    }
}

#[cfg(feature = "boot_tests")]
fn boot_test_reclaim(pid: u64) -> PendingProcessReclaim {
    PendingProcessReclaim {
        pid,
        page_table: None,
        old_page_tables: alloc::vec::Vec::new(),
        after_epoch: scheduler::RetirementSnapshot::capture().as_fence(),
        last_pass: 0,
        proof_failures: 0,
        parked: None,
        room: None,
    }
}

#[cfg(all(feature = "boot_tests", target_arch = "x86_64"))]
struct BootReclaimReserveFailureGuard;

#[cfg(all(feature = "boot_tests", target_arch = "x86_64"))]
impl BootReclaimReserveFailureGuard {
    fn arm() -> Self {
        BOOT_RECLAIM_FORCE_RESERVE_FAILURE.store(1, Ordering::Release);
        Self
    }
}

#[cfg(all(feature = "boot_tests", target_arch = "x86_64"))]
impl Drop for BootReclaimReserveFailureGuard {
    fn drop(&mut self) {
        BOOT_RECLAIM_FORCE_RESERVE_FAILURE.store(0, Ordering::Release);
    }
}

#[cfg(all(feature = "boot_tests", target_arch = "x86_64"))]
fn boot_page_table_reclaim(pid: u64) -> Result<(PendingProcessReclaim, usize, u64), &'static str> {
    let page_table = alloc::boxed::Box::new(
        crate::memory::process_memory::ProcessPageTable::new()
            .map_err(|_| "proof root allocation failed")?,
    );
    let recorded = page_table.recorded_table_frames_for_gate();
    let root = page_table.level_4_frame().start_address().as_u64();
    let mut reclaim = boot_test_reclaim(pid);
    reclaim.page_table = Some(page_table);
    Ok((reclaim, recorded, root))
}

#[cfg(feature = "boot_tests")]
fn boot_oversized_page_table() -> Result<
    (
        alloc::boxed::Box<crate::memory::process_memory::ProcessPageTable>,
        usize,
    ),
    &'static str,
> {
    #[cfg(not(target_arch = "x86_64"))]
    use crate::memory::arch_stub::{Page, PageTableFlags, Size4KiB, VirtAddr};
    use crate::memory::frame_allocator::{allocate_frame, deallocate_frame};
    use crate::memory::process_memory::RETIRE_FRAME_BUDGET;
    #[cfg(target_arch = "x86_64")]
    use x86_64::{
        structures::paging::{Page, PageTableFlags, Size4KiB},
        VirtAddr,
    };

    let mut page_table = alloc::boxed::Box::new(
        crate::memory::process_memory::ProcessPageTable::new()
            .map_err(|_| "oversized root allocation failed")?,
    );
    let flags =
        PageTableFlags::PRESENT | PageTableFlags::WRITABLE | PageTableFlags::USER_ACCESSIBLE;
    let subtree_count = RETIRE_FRAME_BUDGET as usize / 3 + 1;
    let sentinels = page_table
        .gate_sentinels(subtree_count)
        .ok_or("oversized fixture found too few unshared root slots")?;
    let mut expected_recorded = page_table.recorded_table_frames_for_gate();
    for sentinel in sentinels {
        expected_recorded += sentinel.table_frames;
        let page = Page::<Size4KiB>::containing_address(VirtAddr::new(sentinel.address));
        if !page_table.gate_page_is_unmapped(page) {
            return Err("oversized sentinel address was already mapped");
        }
        let frame = allocate_frame().ok_or("oversized leaf allocation failed")?;
        if page_table.map_page(page, frame, flags).is_err() {
            deallocate_frame(frame);
            return Err("oversized sentinel mapping failed");
        }
        page_table
            .unmap_page(page)
            .map_err(|_| "oversized sentinel unmap failed")?;
    }
    let recorded = page_table.recorded_table_frames_for_gate();
    if recorded != expected_recorded || recorded <= RETIRE_FRAME_BUDGET as usize {
        return Err("oversized hierarchy did not record the derived lease count");
    }
    Ok((page_table, recorded))
}

#[cfg(feature = "boot_tests")]
pub fn retirement_receipt_drop_gate_test() -> crate::test_framework::registry::TestResult {
    use crate::test_framework::registry::TestResult;
    use crate::tracing::providers::teardown::{RECEIPT_DROPPED_UNRETIRED, TEARDOWN_RECLAIM};

    let _guard = match BootReclaimTestGuard::enter() {
        Ok(guard) => guard,
        Err(message) => return TestResult::Fail(message),
    };
    let pid = BOOT_RECLAIM_PID_BASE + 1;
    let queue_before = crate::arch_without_interrupts(|| PENDING_PROCESS_RECLAIMS.lock().len());
    let dropped_before = RECEIPT_DROPPED_UNRETIRED.aggregate();
    let reclaimed_before = TEARDOWN_RECLAIM.aggregate();

    let receipt = crate::process::RetirementReceipt::from_reclaim(boot_test_reclaim(pid));
    core::mem::drop(receipt);

    let queue_after = crate::arch_without_interrupts(|| PENDING_PROCESS_RECLAIMS.lock().len());
    if queue_after != queue_before + 1
        || RECEIPT_DROPPED_UNRETIRED
            .aggregate()
            .saturating_sub(dropped_before)
            != 1
        || TEARDOWN_RECLAIM
            .aggregate()
            .saturating_sub(reclaimed_before)
            != 0
        || !boot_reclaim_locations(pid).0
    {
        return TestResult::Fail("dropped retirement receipt did not re-enqueue without reclaim");
    }

    TestResult::Pass
}

#[cfg(feature = "boot_tests")]
fn boot_push_live(pid: u64) {
    crate::arch_without_interrupts(|| PENDING_PROCESS_RECLAIMS.lock().push(boot_test_reclaim(pid)));
}

#[cfg(feature = "boot_tests")]
fn boot_push_parked(pid: u64, record: ParkRecord) {
    let mut reclaim = boot_test_reclaim(pid);
    reclaim.proof_failures = PROOF_FAILURES_BEFORE_PARK;
    reclaim.parked = Some(record);
    crate::trace_count!(crate::tracing::providers::teardown::RECLAIM_PARKED);
    crate::trace_count!(crate::tracing::providers::teardown::RECLAIM_PARK_RESIDENT);
    crate::arch_without_interrupts(|| PARKED_PROCESS_RECLAIMS.lock().push(reclaim));
}

#[cfg(feature = "boot_tests")]
pub(crate) fn boot_reclaim_locations(pid: u64) -> (bool, bool) {
    let live = crate::arch_without_interrupts(|| {
        PENDING_PROCESS_RECLAIMS
            .lock()
            .iter()
            .any(|reclaim| reclaim.pid == pid)
    });
    let parked = crate::arch_without_interrupts(|| {
        PARKED_PROCESS_RECLAIMS
            .lock()
            .iter()
            .any(|reclaim| reclaim.pid == pid)
    });
    (live, parked)
}

/// Observe the hardware, per-CPU shadow, and scheduler-cache legs consulted by
/// `RootProof` for a detached receipt. The creating-dispatch oracle uses this
/// before it removes the row or publishes the receipt, so its fixture cannot
/// make a still-referenced root available to a later boot test.
#[cfg(all(feature = "boot_tests", target_arch = "aarch64"))]
pub(crate) fn boot_root_reference_blockers(reclaim: &PendingProcessReclaim) -> (bool, bool, bool) {
    let snapshot = scheduler::RetirementSnapshot::capture();
    (
        reclaim.any_root_matches(local_hardware_root()),
        shadow_root_is_live(reclaim, snapshot.online_mask),
        reclaim.cached_root_is_live(),
    )
}

/// Put a detached boot-test receipt back into its process row when a
/// pre-retirement proof fails. Returning ownership is safer than dropping an
/// undecided page table or publishing a root that is still referenced.
#[cfg(all(feature = "boot_tests", target_arch = "aarch64"))]
pub(crate) fn boot_restore_process_resources(
    process: &mut crate::process::Process,
    mut reclaim: PendingProcessReclaim,
) -> Result<(), &'static str> {
    if reclaim.pid != process.id.as_u64()
        || process.address_space.is_some()
        || !process.pending_old_page_tables.is_empty()
    {
        abandon_unqueued_reclaim(reclaim);
        // The receipt this fixture held is gone either way, so settle the row's
        // obligation on both arms of the restore (P6a condition C4's accounting:
        // a receipt handed back to its row is a receipt that no longer exists).
        let _ = process.settle_retirement_receipt();
        return Err("creating-dispatch detached-root restoration was not exclusive");
    }
    let pid = process.id.as_u64();
    let mapping = crate::memory::address_space::Mapping::new(process.limits.clone(), pid);
    process.address_space = Some(
        crate::memory::address_space::Building::new(mapping, reclaim.page_table.take(), pid).finish()?,
    );
    process.pending_old_page_tables = core::mem::take(&mut reclaim.old_page_tables);
    let _ = process.settle_retirement_receipt();
    Ok(())
}

#[cfg(feature = "boot_tests")]
/// Return the live and parked deferred-reclaim queue lengths for boot-test quiescence proofs.
pub(crate) fn boot_reclaim_queue_census() -> (usize, usize) {
    let live = crate::arch_without_interrupts(|| PENDING_PROCESS_RECLAIMS.lock().len());
    let parked = crate::arch_without_interrupts(|| PARKED_PROCESS_RECLAIMS.lock().len());
    (live, parked)
}

/// Per-blocker census of the pending deferred-reclaim queue.
///
/// Returns `(epoch, hardware, shadow, selectable)`.
///
/// A receipt still queued once the drain has nothing left to do is either held
/// by a term of the root proof — the retirement fence has not elapsed, the root
/// is the one currently installed in hardware, or a per-CPU shadow slot still
/// names it — or it is one the drain could have taken and did not. Those are
/// different faults with the same queue depth, and #653 is what happens when
/// nobody can tell them apart: a strand and a physically unretirable root both
/// read as "pending is not zero".
///
/// This reports the same lock-free predicate the selection loop uses to CHOOSE a
/// receipt, under the same queue lock inside the same `ReclaimProofScope`, so
/// `selectable` is exactly "the drain would have taken this on its next pass".
/// It never touches the process manager, so it adds no lock-order edge, and the
/// two blockers evaluated outside the lock (`Cached`, `LiveRow`) cannot appear
/// here — a receipt held by either of those fails its proof three times and
/// lands in the parked queue, which the settled census reports separately.
#[cfg(feature = "boot_tests")]
pub fn boot_pending_blocker_census() -> (u32, u32, u32, u32) {
    crate::arch_without_interrupts(|| {
        let pending = PENDING_PROCESS_RECLAIMS.lock();
        let _proof_scope = crate::tracing::providers::teardown::ReclaimProofScope::enter();
        let snapshot = scheduler::RetirementSnapshot::capture();
        let mut census = (0u32, 0u32, 0u32, 0u32);
        for reclaim in pending.iter() {
            match reclaim.lock_free_root_proof(&snapshot, false).blocker() {
                Some(RootBlocker::Epoch) => census.0 = census.0.saturating_add(1),
                Some(RootBlocker::Hardware) => census.1 = census.1.saturating_add(1),
                Some(RootBlocker::Shadow) => census.2 = census.2.saturating_add(1),
                _ => census.3 = census.3.saturating_add(1),
            }
        }
        census
    })
}

#[cfg(feature = "boot_tests")]
fn boot_force_blocker(pid: u64, blocker: Option<RootBlocker>) {
    BOOT_RECLAIM_FORCED_PID.store(pid, Ordering::Release);
    BOOT_RECLAIM_FORCED_BLOCKER.store(
        blocker.map_or(0, |blocker| blocker as u64 + 1),
        Ordering::Release,
    );
}

#[cfg(feature = "boot_tests")]
fn boot_last_park_snapshot() -> (scheduler::RetirementSnapshot, u64) {
    let mut epochs = [0; scheduler::MAX_CPUS];
    for (epoch, slot) in epochs.iter_mut().zip(&BOOT_RECLAIM_LAST_PARK_EPOCHS) {
        *epoch = slot.load(Ordering::Relaxed);
    }
    (
        scheduler::RetirementSnapshot {
            epochs,
            online_mask: BOOT_RECLAIM_LAST_PARK_MASK.load(Ordering::Relaxed),
        },
        BOOT_RECLAIM_LAST_PARK_ROW_EPOCH.load(Ordering::Relaxed),
    )
}

#[cfg(feature = "boot_tests")]
fn boot_synthetic_park(mask: u64, first_epoch: u64) -> (ParkRecord, scheduler::RetirementSnapshot) {
    let mut epochs = [0; scheduler::MAX_CPUS];
    for (cpu_id, epoch) in epochs.iter_mut().enumerate() {
        if mask & (1 << cpu_id) != 0 {
            *epoch = first_epoch;
        }
    }
    let snapshot = scheduler::RetirementSnapshot {
        epochs,
        online_mask: mask,
    };
    let fence_at_park = snapshot.as_fence();
    (
        ParkRecord {
            fence_at_park,
            row_epoch_at_park: ROW_REMOVAL_EPOCH.load(Ordering::Relaxed),
            age_epoch_sum_at_park: snapshot.epoch_sum(mask),
        },
        snapshot,
    )
}

#[cfg(feature = "boot_tests")]
pub fn retirement_fence_gate_test() -> crate::test_framework::registry::TestResult {
    use crate::test_framework::registry::TestResult;

    let empty_before = crate::tracing::providers::teardown::RETIRE_EMPTY_ONLINE_MASK.aggregate();
    let empty = scheduler::RetirementFence {
        epochs: [0; scheduler::MAX_CPUS],
        online_mask: 0,
    };
    let zero = scheduler::RetirementSnapshot {
        epochs: [0; scheduler::MAX_CPUS],
        online_mask: 0,
    };
    if zero.fence_elapsed(&empty)
        || crate::tracing::providers::teardown::RETIRE_EMPTY_ONLINE_MASK.aggregate() <= empty_before
    {
        return TestResult::Fail("empty retirement mask elapsed or was not counted");
    }

    let mut target_epochs = [0; scheduler::MAX_CPUS];
    target_epochs[0] = u64::MAX;
    let wrapped_target = scheduler::RetirementFence {
        epochs: target_epochs,
        online_mask: 1,
    };
    let mut now_epochs = target_epochs;
    now_epochs[0] = 1;
    let wrapped_now = scheduler::RetirementSnapshot {
        epochs: now_epochs,
        online_mask: 1,
    };
    if !wrapped_now.fence_elapsed(&wrapped_target) {
        return TestResult::Fail("wrap-safe retirement comparison rejected elapsed fence");
    }
    target_epochs[0] = 1;
    now_epochs[0] = u64::MAX;
    if (scheduler::RetirementSnapshot {
        epochs: now_epochs,
        online_mask: 1,
    })
    .fence_elapsed(&scheduler::RetirementFence {
        epochs: target_epochs,
        online_mask: 1,
    }) {
        return TestResult::Fail("wrap-safe retirement comparison accepted future fence");
    }
    TestResult::Pass
}

#[cfg(feature = "boot_tests")]
fn root_blocker_counters() -> [u64; 5] {
    use crate::tracing::providers::teardown as trace;

    [
        trace::ROOT_PROOF_BLOCKED_EPOCH.aggregate(),
        trace::ROOT_PROOF_BLOCKED_HW.aggregate(),
        trace::ROOT_PROOF_BLOCKED_SHADOW.aggregate(),
        trace::ROOT_PROOF_BLOCKED_CACHED.aggregate(),
        trace::ROOT_PROOF_BLOCKED_LIVE_ROW.aggregate(),
    ]
}

#[cfg(all(feature = "boot_tests", target_arch = "x86_64"))]
fn x86_forced_root_proof_case(pid: u64, blocker: RootBlocker) -> Result<(), &'static str> {
    use crate::tracing::providers::teardown as trace;

    let blocker_index = match blocker {
        RootBlocker::Epoch => 0,
        RootBlocker::Hardware => 1,
        RootBlocker::LiveRow => 4,
        RootBlocker::Shadow | RootBlocker::Cached => {
            return Err("unsupported forced x86 proof blocker")
        }
    };
    let (reclaim, recorded, _) = boot_page_table_reclaim(pid)?;
    let blocker_before = root_blocker_counters();
    let returned_before = trace::PT_TABLE_FRAMES_RETURNED.aggregate();
    let retired_before = trace::PT_ROOTS_RETIRED.aggregate();
    let lost_before = trace::PT_RETIRE_FRAMES_LOST.aggregate();
    let reclaimed_before = trace::TEARDOWN_RECLAIM.aggregate();

    boot_force_blocker(pid, Some(blocker));
    crate::arch_without_interrupts(|| PENDING_PROCESS_RECLAIMS.lock().push(reclaim));
    boot_reclaim_deferred_process_resources();
    boot_force_blocker(pid, None);

    let mut blocked_expected = blocker_before;
    blocked_expected[blocker_index] += 1;
    if root_blocker_counters() != blocked_expected
        || trace::PT_TABLE_FRAMES_RETURNED.aggregate() != returned_before
        || trace::PT_ROOTS_RETIRED.aggregate() != retired_before
        || trace::PT_RETIRE_FRAMES_LOST.aggregate() != lost_before
        || trace::TEARDOWN_RECLAIM.aggregate() != reclaimed_before
        || boot_reclaim_locations(pid) != (true, false)
    {
        return Err("forced x86 proof blocker freed or lost its receipt");
    }

    boot_reclaim_deferred_process_resources();
    if root_blocker_counters() != blocked_expected
        || trace::PT_TABLE_FRAMES_RETURNED.aggregate() != returned_before + recorded as u64 + 1
        || trace::PT_ROOTS_RETIRED.aggregate() != retired_before + 1
        || trace::PT_RETIRE_FRAMES_LOST.aggregate() != lost_before
        || trace::TEARDOWN_RECLAIM.aggregate() != reclaimed_before + 1
        || boot_reclaim_locations(pid) != (false, false)
    {
        return Err("cleared x86 proof blocker did not retire cleanly");
    }
    Ok(())
}

#[cfg(all(feature = "boot_tests", target_arch = "x86_64"))]
fn x86_shadow_proof_case(pid: u64) -> Result<(), &'static str> {
    use crate::tracing::providers::teardown as trace;

    let (reclaim, recorded, root) = boot_page_table_reclaim(pid)?;
    let blocker_before = root_blocker_counters();
    let returned_before = trace::PT_TABLE_FRAMES_RETURNED.aggregate();
    let retired_before = trace::PT_ROOTS_RETIRED.aggregate();
    let lost_before = trace::PT_RETIRE_FRAMES_LOST.aggregate();
    let reclaimed_before = trace::TEARDOWN_RECLAIM.aggregate();
    crate::arch_without_interrupts(|| PENDING_PROCESS_RECLAIMS.lock().push(reclaim));

    let previous_next = crate::per_cpu::get_next_cr3();
    crate::per_cpu::set_next_cr3(root);
    boot_reclaim_deferred_process_resources();
    crate::per_cpu::set_next_cr3(previous_next);
    let mut next_expected = blocker_before;
    next_expected[2] += 1;
    if root_blocker_counters() != next_expected
        || trace::PT_TABLE_FRAMES_RETURNED.aggregate() != returned_before
        || trace::PT_ROOTS_RETIRED.aggregate() != retired_before
        || trace::PT_RETIRE_FRAMES_LOST.aggregate() != lost_before
        || trace::TEARDOWN_RECLAIM.aggregate() != reclaimed_before
        || boot_reclaim_locations(pid) != (true, false)
    {
        return Err("next_cr3 shadow blocker freed or lost its receipt");
    }

    let previous_saved = crate::per_cpu::get_saved_process_cr3();
    unsafe {
        crate::arch_impl::x86_64::percpu::X86PerCpu::set_saved_process_cr3(root);
    }
    boot_reclaim_deferred_process_resources();
    unsafe {
        crate::arch_impl::x86_64::percpu::X86PerCpu::set_saved_process_cr3(previous_saved);
    }
    let mut saved_expected = blocker_before;
    saved_expected[2] += 2;
    if root_blocker_counters() != saved_expected
        || trace::PT_TABLE_FRAMES_RETURNED.aggregate() != returned_before
        || trace::PT_ROOTS_RETIRED.aggregate() != retired_before
        || trace::PT_RETIRE_FRAMES_LOST.aggregate() != lost_before
        || trace::TEARDOWN_RECLAIM.aggregate() != reclaimed_before
        || boot_reclaim_locations(pid) != (true, false)
    {
        return Err("saved_process_cr3 shadow blocker freed or lost its receipt");
    }

    boot_reclaim_deferred_process_resources();
    if root_blocker_counters() != saved_expected
        || trace::PT_TABLE_FRAMES_RETURNED.aggregate() != returned_before + recorded as u64 + 1
        || trace::PT_ROOTS_RETIRED.aggregate() != retired_before + 1
        || trace::PT_RETIRE_FRAMES_LOST.aggregate() != lost_before
        || trace::TEARDOWN_RECLAIM.aggregate() != reclaimed_before + 1
        || boot_reclaim_locations(pid) != (false, false)
    {
        return Err("cleared x86 shadow blockers did not retire cleanly");
    }
    Ok(())
}

#[cfg(feature = "boot_tests")]
pub fn reclaim_progress_gate_test() -> crate::test_framework::registry::TestResult {
    // Declared before PM guards: removed FD tables are destroyed after PM unlock.
    let mut retired_rows = alloc::vec::Vec::new();
    #[cfg(not(target_arch = "x86_64"))]
    use crate::memory::arch_stub::VirtAddr;
    use crate::test_framework::registry::TestResult;
    use crate::tracing::providers::teardown as trace;
    #[cfg(target_arch = "x86_64")]
    use x86_64::VirtAddr;

    macro_rules! fail_gate_value {
        ($stage:literal, $quantity:literal, $observed:expr, $expected:expr, $reason:literal) => {{
            let observed = $observed;
            let expected = $expected;
            crate::serial_println!(
                "[RECLAIM_PROGRESS_GATE_DIAG:{}:{}:observed={}:expected={}:difference={}]",
                $stage,
                $quantity,
                observed,
                expected,
                (observed as u128).abs_diff(expected as u128)
            );
            return TestResult::Fail($reason);
        }};
    }

    macro_rules! fail_gate_debug {
        ($stage:literal, $quantity:literal, $observed:expr, $expected:expr, $reason:literal) => {{
            crate::serial_println!(
                "[RECLAIM_PROGRESS_GATE_DIAG:{}:{}:observed={:?}:expected={:?}]",
                $stage,
                $quantity,
                $observed,
                $expected
            );
            return TestResult::Fail($reason);
        }};
    }

    macro_rules! fail_oversized_value {
        ($stage:literal, $quantity:literal, $observed:expr, $expected:expr, $reason:literal,
         $blockers_before:expr, $blockers_after:expr, $locations:expr) => {{
            let observed = $observed;
            let expected = $expected;
            let blockers_before = $blockers_before;
            let blockers_after = $blockers_after;
            crate::serial_println!(
                "[RECLAIM_PROGRESS_GATE_DIAG:{}:{}:observed={}:expected={}:difference={}:root_proof_blocked_epoch_delta={}:root_proof_blocked_hw_delta={}:root_proof_blocked_shadow_delta={}:root_proof_blocked_cached_delta={}:root_proof_blocked_live_row_delta={}:oversized_locations={:?}]",
                $stage,
                $quantity,
                observed,
                expected,
                (observed as u128).abs_diff(expected as u128),
                blockers_after[0].saturating_sub(blockers_before[0]),
                blockers_after[1].saturating_sub(blockers_before[1]),
                blockers_after[2].saturating_sub(blockers_before[2]),
                blockers_after[3].saturating_sub(blockers_before[3]),
                blockers_after[4].saturating_sub(blockers_before[4]),
                $locations
            );
            return TestResult::Fail($reason);
        }};
    }

    macro_rules! fail_oversized_debug {
        ($stage:literal, $quantity:literal, $observed:expr, $expected:expr, $reason:literal,
         $blockers_before:expr, $blockers_after:expr, $locations:expr) => {{
            let blockers_before = $blockers_before;
            let blockers_after = $blockers_after;
            crate::serial_println!(
                "[RECLAIM_PROGRESS_GATE_DIAG:{}:{}:observed={:?}:expected={:?}:root_proof_blocked_epoch_delta={}:root_proof_blocked_hw_delta={}:root_proof_blocked_shadow_delta={}:root_proof_blocked_cached_delta={}:root_proof_blocked_live_row_delta={}:oversized_locations={:?}]",
                $stage,
                $quantity,
                $observed,
                $expected,
                blockers_after[0].saturating_sub(blockers_before[0]),
                blockers_after[1].saturating_sub(blockers_before[1]),
                blockers_after[2].saturating_sub(blockers_before[2]),
                blockers_after[3].saturating_sub(blockers_before[3]),
                blockers_after[4].saturating_sub(blockers_before[4]),
                $locations
            );
            return TestResult::Fail($reason);
        }};
    }

    let _guard = match BootReclaimTestGuard::enter() {
        Ok(guard) => guard,
        Err(message) => return TestResult::Fail(message),
    };
    let proof_lock_before = trace::PROOF_UNDER_QUEUE_LOCK.aggregate();
    let resident_before = trace::RECLAIM_PARK_RESIDENT.aggregate();
    let parked_before = trace::RECLAIM_PARKED.aggregate();
    let skipped_before = trace::RECLAIM_PASS_SKIPPED.aggregate();
    let immediate_before = trace::RECLAIM_PARK_IMMEDIATE_UNPARK.aggregate();
    let reclaim_before = trace::TEARDOWN_RECLAIM.aggregate();

    #[cfg(target_arch = "x86_64")]
    {
        let retire_lost_before = trace::PT_RETIRE_FRAMES_LOST.aggregate();
        let no_arch_before = trace::PT_ROOT_ABANDONED_NO_ARCH.aggregate();
        let undecided_before = trace::PT_ROOT_DROPPED_UNDECIDED.aggregate();
        let mut healthy = match crate::memory::process_memory::ProcessPageTable::new() {
            Ok(page_table) => page_table,
            Err(_) => {
                return TestResult::Fail("E: healthy page-table construction failed")
            }
        };
        let healthy_recorded = healthy.recorded_table_frames_for_gate();
        let healthy_returned_before = trace::PT_TABLE_FRAMES_RETURNED.aggregate();
        let healthy_retired_before = trace::PT_ROOTS_RETIRED.aggregate();
        let mut healthy_budget = crate::memory::process_memory::RETIRE_FRAME_BUDGET;
        let healthy_progress =
            healthy.retire_bounded(BOOT_RECLAIM_PID_BASE + 91, &mut healthy_budget);
        if healthy_progress != crate::memory::process_memory::RetireProgress::Complete {
            fail_gate_debug!(
                "E12",
                "healthy_retire_progress",
                healthy_progress,
                crate::memory::process_memory::RetireProgress::Complete,
                "E12: healthy x86 retirement progress was not complete"
            );
        }
        let healthy_returned_after = trace::PT_TABLE_FRAMES_RETURNED.aggregate();
        if healthy_returned_after != healthy_returned_before + healthy_recorded as u64 + 1 {
            fail_gate_value!(
                "E13",
                "healthy_pt_table_frames_returned",
                healthy_returned_after,
                healthy_returned_before + healthy_recorded as u64 + 1,
                "E13: healthy x86 retirement returned-frame total was not exact"
            );
        }
        let healthy_retired_after = trace::PT_ROOTS_RETIRED.aggregate();
        if healthy_retired_after != healthy_retired_before + 1 {
            fail_gate_value!(
                "E14",
                "healthy_pt_roots_retired",
                healthy_retired_after,
                healthy_retired_before + 1,
                "E14: healthy x86 retirement root total was not exact"
            );
        }
        let healthy_lost_after = trace::PT_RETIRE_FRAMES_LOST.aggregate();
        if healthy_lost_after != retire_lost_before {
            fail_gate_value!(
                "E15",
                "healthy_pt_retire_frames_lost",
                healthy_lost_after,
                retire_lost_before,
                "E15: healthy x86 retirement lost a frame"
            );
        }
        let healthy_no_arch_after = trace::PT_ROOT_ABANDONED_NO_ARCH.aggregate();
        if healthy_no_arch_after != no_arch_before {
            fail_gate_value!(
                "E16",
                "healthy_pt_root_abandoned_no_arch",
                healthy_no_arch_after,
                no_arch_before,
                "E16: healthy x86 retirement changed no-arch abandonments"
            );
        }
        let healthy_undecided_after = trace::PT_ROOT_DROPPED_UNDECIDED.aggregate();
        if healthy_undecided_after != undecided_before {
            fail_gate_value!(
                "E17",
                "healthy_pt_root_dropped_undecided",
                healthy_undecided_after,
                undecided_before,
                "E17: healthy x86 retirement changed undecided drops"
            );
        }
    }

    let blocked_pid = BOOT_RECLAIM_PID_BASE;
    let ready_pid = BOOT_RECLAIM_PID_BASE + 1;
    boot_force_blocker(blocked_pid, Some(RootBlocker::LiveRow));
    boot_push_live(blocked_pid);
    boot_push_live(ready_pid);
    boot_reclaim_deferred_process_resources();
    let selections = BOOT_RECLAIM_PASS_SELECTIONS.load(Ordering::Relaxed);
    let pass_start = BOOT_RECLAIM_PASS_START.load(Ordering::Relaxed);
    if selections != 2 {
        fail_gate_value!(
            "P1A",
            "reclaim_pass_selections",
            selections,
            2,
            "P1A: bounded reclaim pass selection count was not exactly two"
        );
    }
    if selections > pass_start {
        fail_gate_value!(
            "P1B",
            "reclaim_pass_selections_maximum",
            selections,
            pass_start,
            "P1B: bounded reclaim pass selected more candidates than its start census"
        );
    }
    if pass_start != 2 {
        fail_gate_value!(
            "P1C",
            "reclaim_pass_start",
            pass_start,
            2,
            "P1C: bounded reclaim pass start census was not exactly two"
        );
    }
    let blocked_locations = boot_reclaim_locations(blocked_pid);
    if blocked_locations != (true, false) {
        fail_gate_debug!(
            "P1D",
            "blocked_receipt_locations",
            blocked_locations,
            (true, false),
            "P1D: live-row-refused receipt did not remain live-only"
        );
    }
    let ready_locations = boot_reclaim_locations(ready_pid);
    if ready_locations != (false, false) {
        fail_gate_debug!(
            "P1E",
            "ready_receipt_locations",
            ready_locations,
            (false, false),
            "P1E: ready receipt was not fully reclaimed"
        );
    }
    let reclaim_delta = trace::TEARDOWN_RECLAIM
        .aggregate()
        .saturating_sub(reclaim_before);
    if reclaim_delta != 1 {
        fail_gate_value!(
            "P1F",
            "teardown_reclaim_delta",
            reclaim_delta,
            1,
            "P1F: ready receipt changed the reclaim count by a non-unit amount"
        );
    }
    let skipped_after = trace::RECLAIM_PASS_SKIPPED.aggregate();
    if skipped_after <= skipped_before {
        fail_gate_value!(
            "P1G",
            "reclaim_pass_skipped_minimum",
            skipped_after,
            skipped_before.wrapping_add(1),
            "P1G: live-row refusal did not record a skipped candidate"
        );
    }
    boot_reclaim_deferred_process_resources();
    BOOT_RECLAIM_ADVANCE_AFTER_STEP_TWO.store(1, Ordering::Release);
    boot_reclaim_deferred_process_resources();
    let parked_delta = trace::RECLAIM_PARKED
        .aggregate()
        .saturating_sub(parked_before);
    if parked_delta != 1 {
        fail_gate_value!(
            "P1H",
            "reclaim_parked_delta",
            parked_delta,
            1,
            "P1H: persistent live-row refusal did not increment the parked count once"
        );
    }
    let parked_locations = boot_reclaim_locations(blocked_pid);
    if parked_locations != (false, true) {
        fail_gate_debug!(
            "P1I",
            "parked_receipt_locations",
            parked_locations,
            (false, true),
            "P1I: persistent live-row refusal did not become parked-only"
        );
    }
    let resident_after_park = trace::RECLAIM_PARK_RESIDENT.aggregate();
    if resident_after_park != resident_before.wrapping_add(1) {
        fail_gate_value!(
            "P1J",
            "reclaim_park_resident",
            resident_after_park,
            resident_before.wrapping_add(1),
            "P1J: persistent live-row refusal did not add exactly one resident park"
        );
    }

    let unpark_before = trace::RECLAIM_UNPARKED_EPOCH
        .aggregate()
        .wrapping_add(trace::RECLAIM_UNPARKED_ROW.aggregate())
        .wrapping_add(trace::RECLAIM_UNPARKED_AGE.aggregate());
    let (park_snapshot, park_row_epoch) = boot_last_park_snapshot();
    unpark_sweep_with_snapshot(park_snapshot, park_row_epoch);
    let unpark_after = trace::RECLAIM_UNPARKED_EPOCH
        .aggregate()
        .wrapping_add(trace::RECLAIM_UNPARKED_ROW.aggregate())
        .wrapping_add(trace::RECLAIM_UNPARKED_AGE.aggregate());
    if boot_reclaim_locations(blocked_pid) != (false, true) {
        return TestResult::Fail("fresh park entry moved without an unpark trigger");
    }
    if unpark_after != unpark_before {
        return TestResult::Fail("fresh park snapshot selected an unpark arm");
    }
    if trace::RECLAIM_PARK_IMMEDIATE_UNPARK.aggregate() != immediate_before {
        return TestResult::Fail("fresh park was immediately eligible when recorded");
    }
    boot_force_blocker(blocked_pid, None);
    let row_marker = {
        let mut manager = crate::process::manager();
        let Some(manager) = manager.as_mut() else {
            return TestResult::Fail("process manager unavailable for row-arm gate");
        };
        let pid = manager.allocate_pid();
        let process = crate::process::Process::new(
            pid,
            alloc::string::String::from("p1_row_epoch_gate"),
            VirtAddr::new(0x400000),
        );
        manager.insert_process(pid, process);
        retired_rows.push(manager.remove_process(pid));
        ROW_REMOVAL_EPOCH.load(Ordering::Relaxed)
    };
    // #813: PM scope ended; release removed rows before further observations.
    retired_rows.clear();
    let row_before = trace::RECLAIM_UNPARKED_ROW.aggregate();
    unpark_sweep_with_snapshot(park_snapshot, row_marker);
    let row_unpark_delta = trace::RECLAIM_UNPARKED_ROW
        .aggregate()
        .saturating_sub(row_before);
    if row_unpark_delta != 1 {
        fail_gate_value!(
            "P1K",
            "reclaim_unparked_row_delta",
            row_unpark_delta,
            1,
            "P1K: row-removal unpark counter did not move by exactly one"
        );
    }
    let row_unpark_locations = boot_reclaim_locations(blocked_pid);
    if row_unpark_locations != (true, false) {
        fail_gate_debug!(
            "P1L",
            "row_unpark_receipt_locations",
            row_unpark_locations,
            (true, false),
            "P1L: row-removal unpark did not return the receipt to live-only"
        );
    }
    boot_reclaim_deferred_process_resources();

    #[cfg(target_arch = "aarch64")]
    {
        let cached_pid = BOOT_RECLAIM_PID_BASE + 2;
        boot_force_blocker(cached_pid, Some(RootBlocker::Cached));
        boot_push_live(cached_pid);
        for _ in 0..PROOF_FAILURES_BEFORE_PARK {
            boot_reclaim_deferred_process_resources();
        }
        if boot_reclaim_locations(cached_pid) != (false, true) {
            fail_gate_debug!(
                "P1M",
                "cached_receipt_locations",
                boot_reclaim_locations(cached_pid),
                (false, true),
                "P1M: cached-root refusal did not become parked-only"
            );
        }
        let cached_resident_after = trace::RECLAIM_PARK_RESIDENT.aggregate();
        if cached_resident_after != resident_before.wrapping_add(1) {
            fail_gate_value!(
                "P1N",
                "cached_reclaim_park_resident",
                cached_resident_after,
                resident_before.wrapping_add(1),
                "P1N: cached-root refusal did not leave exactly one resident park"
            );
        }
        boot_force_blocker(cached_pid, None);
        let (cached_snapshot, cached_row_epoch) = boot_last_park_snapshot();
        let mut epoch_advanced = cached_snapshot;
        for (cpu_id, epoch) in epoch_advanced.epochs.iter_mut().enumerate() {
            if epoch_advanced.online_mask & (1 << cpu_id) != 0 {
                *epoch = epoch.wrapping_add(1);
            }
        }
        let epoch_before = trace::RECLAIM_UNPARKED_EPOCH.aggregate();
        unpark_sweep_with_snapshot(epoch_advanced, cached_row_epoch);
        let cached_epoch_delta = trace::RECLAIM_UNPARKED_EPOCH
            .aggregate()
            .saturating_sub(epoch_before);
        if cached_epoch_delta != 1 {
            fail_gate_value!(
                "P1O",
                "cached_reclaim_unparked_epoch_delta",
                cached_epoch_delta,
                1,
                "P1O: cached-root epoch unpark counter did not move by exactly one"
            );
        }
        if boot_reclaim_locations(cached_pid) != (true, false) {
            fail_gate_debug!(
                "P1P",
                "cached_epoch_unpark_locations",
                boot_reclaim_locations(cached_pid),
                (true, false),
                "P1P: cached-root epoch unpark did not return the receipt to live-only"
            );
        }
        boot_reclaim_deferred_process_resources();
    }

    if scheduler::MAX_CPUS >= 2 {
        let age_pid = BOOT_RECLAIM_PID_BASE + 3;
        let age_advance_cpu = scheduler::MAX_CPUS.saturating_sub(2);
        let age_last_cpu = scheduler::MAX_CPUS.saturating_sub(1);
        let age_mask = (1 << age_advance_cpu) | (1 << age_last_cpu);
        let (age_record, age_snapshot) = boot_synthetic_park(age_mask, 200);
        boot_push_parked(age_pid, age_record);
        if trace::RECLAIM_PARK_RESIDENT.aggregate() != resident_before.wrapping_add(1) {
            return TestResult::Fail("age-arm receipt was not observably resident");
        }
        let mut age_63 = age_snapshot;
        age_63.epochs[age_advance_cpu] = age_63.epochs[age_advance_cpu].wrapping_add(63);
        unpark_sweep_with_snapshot(age_63, age_record.row_epoch_at_park);
        if boot_reclaim_locations(age_pid) != (false, true) {
            return TestResult::Fail("age unpark arm fired before 64 scheduling epochs");
        }
        boot_force_blocker(age_pid, Some(RootBlocker::LiveRow));
        let mut age_64 = age_63;
        age_64.epochs[age_advance_cpu] = age_64.epochs[age_advance_cpu].wrapping_add(1);
        let age_before = trace::RECLAIM_UNPARKED_AGE.aggregate();
        unpark_sweep_with_snapshot(age_64, age_record.row_epoch_at_park);
        boot_reclaim_deferred_process_resources();
        let age_unpark_delta = trace::RECLAIM_UNPARKED_AGE
            .aggregate()
            .saturating_sub(age_before);
        if age_unpark_delta != 1 {
            fail_gate_value!(
                "P1Q",
                "reclaim_unparked_age_delta",
                age_unpark_delta,
                1,
                "P1Q: age unpark counter did not move by exactly one at epoch sum 64"
            );
        }
        if boot_reclaim_locations(age_pid) != (true, false) {
            fail_gate_debug!(
                "P1R",
                "age_unpark_receipt_locations",
                boot_reclaim_locations(age_pid),
                (true, false),
                "P1R: age unpark did not return the receipt to live-only at epoch sum 64"
            );
        }
        boot_force_blocker(age_pid, None);
        boot_reclaim_deferred_process_resources();
    } else if scheduler::MAX_CPUS == 1 {
        let epoch_pid = BOOT_RECLAIM_PID_BASE + 3;
        let epoch_cpu = 0;
        let (epoch_record, epoch_snapshot) = boot_synthetic_park(1 << epoch_cpu, 200);
        boot_push_parked(epoch_pid, epoch_record);
        if trace::RECLAIM_PARK_RESIDENT.aggregate() != resident_before.wrapping_add(1) {
            return TestResult::Fail("single-CPU epoch-arm receipt was not observably resident");
        }
        boot_force_blocker(epoch_pid, Some(RootBlocker::LiveRow));
        let epoch_before = trace::RECLAIM_UNPARKED_EPOCH.aggregate();
        let age_before = trace::RECLAIM_UNPARKED_AGE.aggregate();
        let mut epoch_advanced = epoch_snapshot;
        epoch_advanced.epochs[epoch_cpu] = epoch_advanced.epochs[epoch_cpu].wrapping_add(1);
        unpark_sweep_with_snapshot(epoch_advanced, epoch_record.row_epoch_at_park);
        boot_reclaim_deferred_process_resources();
        let single_epoch_delta = trace::RECLAIM_UNPARKED_EPOCH
            .aggregate()
            .saturating_sub(epoch_before);
        if single_epoch_delta != 1 {
            fail_gate_value!(
                "P1S",
                "single_cpu_reclaim_unparked_epoch_delta",
                single_epoch_delta,
                1,
                "P1S: single-CPU epoch unpark counter did not move by exactly one"
            );
        }
        if trace::RECLAIM_UNPARKED_AGE.aggregate() != age_before {
            fail_gate_value!(
                "P1T",
                "single_cpu_reclaim_unparked_age",
                trace::RECLAIM_UNPARKED_AGE.aggregate(),
                age_before,
                "P1T: single-CPU epoch advance also moved the age counter"
            );
        }
        if boot_reclaim_locations(epoch_pid) != (true, false) {
            fail_gate_debug!(
                "P1U",
                "single_cpu_epoch_unpark_locations",
                boot_reclaim_locations(epoch_pid),
                (true, false),
                "P1U: single-CPU epoch unpark did not return the receipt to live-only"
            );
        }
        boot_force_blocker(epoch_pid, None);
        boot_reclaim_deferred_process_resources();
    } else {
        return TestResult::Fail("reclaim progress gate requires at least one CPU");
    }

    #[cfg(target_arch = "aarch64")]
    {
        let blocker_cases = [
            (RootBlocker::Hardware, &trace::ROOT_PROOF_BLOCKED_HW),
            (RootBlocker::Shadow, &trace::ROOT_PROOF_BLOCKED_SHADOW),
            (RootBlocker::Cached, &trace::ROOT_PROOF_BLOCKED_CACHED),
            (RootBlocker::LiveRow, &trace::ROOT_PROOF_BLOCKED_LIVE_ROW),
        ];
        for (offset, (blocker, counter)) in blocker_cases.into_iter().enumerate() {
            let pid = BOOT_RECLAIM_PID_BASE + 10 + offset as u64;
            let before = counter.aggregate();
            boot_force_blocker(pid, Some(blocker));
            boot_push_live(pid);
            boot_reclaim_deferred_process_resources();
            let blocker_delta = counter.aggregate().saturating_sub(before);
            if blocker_delta != 1 {
                fail_gate_value!(
                    "P1V",
                    "forced_root_proof_counter_delta",
                    blocker_delta,
                    1,
                    "P1V: forced RootProof refusal counter did not move by exactly one"
                );
            }
            let blocker_locations = boot_reclaim_locations(pid);
            if blocker_locations != (true, false) {
                fail_gate_debug!(
                    "P1W",
                    "forced_root_proof_receipt_locations",
                    blocker_locations,
                    (true, false),
                    "P1W: forced RootProof refusal lost its detached receipt"
                );
            }
            boot_force_blocker(pid, None);
            boot_reclaim_deferred_process_resources();
            if boot_reclaim_locations(pid) != (false, false) {
                return TestResult::Fail("reinserted RootProof receipt did not eventually retire");
            }
        }
    }

    #[cfg(target_arch = "x86_64")]
    {
        if x86_forced_root_proof_case(BOOT_RECLAIM_PID_BASE + 10, RootBlocker::Hardware).is_err() {
            return TestResult::Fail("P1: x86 hardware proof injection failed");
        }
        if x86_shadow_proof_case(BOOT_RECLAIM_PID_BASE + 11).is_err() {
            return TestResult::Fail("P2: x86 CR3 shadow injections failed");
        }
        if x86_forced_root_proof_case(BOOT_RECLAIM_PID_BASE + 12, RootBlocker::LiveRow).is_err() {
            return TestResult::Fail("P3: x86 live-row proof injection failed");
        }
        if x86_forced_root_proof_case(BOOT_RECLAIM_PID_BASE + 13, RootBlocker::Epoch).is_err() {
            return TestResult::Fail("P4: x86 epoch proof injection failed");
        }
    }

    let full_before = trace::TEARDOWN_RECLAIM.aggregate();
    for offset in 0..8 {
        boot_push_live(BOOT_RECLAIM_PID_BASE + 32 + offset);
    }
    boot_reclaim_deferred_process_resources();
    let full_pass_start = BOOT_RECLAIM_PASS_START.load(Ordering::Relaxed);
    if full_pass_start != 8 {
        fail_gate_value!(
            "P1X",
            "full_reclaim_pass_start",
            full_pass_start,
            8,
            "P1X: full reclaim pass start census was not exactly eight"
        );
    }
    let full_pass_selections = BOOT_RECLAIM_PASS_SELECTIONS.load(Ordering::Relaxed);
    if full_pass_selections != 8 {
        fail_gate_value!(
            "P1Y",
            "full_reclaim_pass_selections",
            full_pass_selections,
            8,
            "P1Y: full reclaim pass did not select exactly eight receipts"
        );
    }
    let full_reclaim_delta = trace::TEARDOWN_RECLAIM
        .aggregate()
        .saturating_sub(full_before);
    if full_reclaim_delta != 8 {
        fail_gate_value!(
            "P1Z",
            "full_reclaim_teardown_delta",
            full_reclaim_delta,
            8,
            "P1Z: full reclaim pass did not reclaim exactly eight receipts"
        );
    }

    // O2/F: the fixture derives a hierarchy larger than the production budget.
    // The first pass spends exactly the budget; the second completes.
    let oversized_pid = BOOT_RECLAIM_PID_BASE + 100;
    let mut oversized = boot_test_reclaim(oversized_pid);
    let oversized_recorded;
    let clock_mapped_before = crate::time::user_clock::mapped_for_gate();
    match boot_oversized_page_table() {
        Ok((page_table, recorded)) => {
            oversized.page_table = Some(page_table);
            oversized_recorded = recorded;
        }
        Err(message) => return TestResult::Fail(message),
    }
    // The fixture's only leaf is the clock page's (#3642; its sentinels are
    // unmapped). The first pass spends one unit of the budget releasing it,
    // which returns no frame, and the rest on table frames.
    let oversized_leaves = crate::time::user_clock::mapped_for_gate() - clock_mapped_before;
    if oversized_leaves != crate::time::user_clock::leaves_per_table() {
        return TestResult::Fail("F: oversized fixture did not map the clock page once");
    }
    let leaves_released_before = trace::LEAF_MAPPINGS_RELEASED.aggregate();
    let budget_before = trace::PT_RETIRE_BUDGET_REQUEUED.aggregate();
    let returned_before = trace::PT_TABLE_FRAMES_RETURNED.aggregate();
    let roots_before = trace::PT_ROOTS_RETIRED.aggregate();
    let lost_before = trace::PT_RETIRE_FRAMES_LOST.aggregate();
    let no_arch_before = trace::PT_ROOT_ABANDONED_NO_ARCH.aggregate();
    let undecided_before = trace::PT_ROOT_DROPPED_UNDECIDED.aggregate();
    let first_blockers_before = root_blocker_counters();
    #[cfg(target_arch = "x86_64")]
    let oversized_refusals_before = [
        trace::FRAME_RETURN_REFUSED_DOUBLE.aggregate(),
        trace::FRAME_RETURN_REFUSED_STALE.aggregate(),
        trace::FRAME_RETURN_REFUSED_NEVER_ALLOCATED.aggregate(),
        trace::FRAME_RETURN_REFUSED_UNTRACKED.aggregate(),
        trace::FRAME_RETURN_REFUSED_LIVE_LEAF.aggregate(),
    ];
    let reclaimed_before = trace::TEARDOWN_RECLAIM.aggregate();
    crate::arch_without_interrupts(|| PENDING_PROCESS_RECLAIMS.lock().push(oversized));
    boot_reclaim_deferred_process_resources();
    let first_blockers_after = root_blocker_counters();
    let first_locations = boot_reclaim_locations(oversized_pid);
    let first_budget_delta = trace::PT_RETIRE_BUDGET_REQUEUED
        .aggregate()
        .saturating_sub(budget_before);
    if first_budget_delta != 1 {
        fail_oversized_value!(
            "F1",
            "pt_retire_budget_requeued_delta",
            first_budget_delta,
            1,
            "F1: oversized first pass budget-requeue delta was not exactly one",
            first_blockers_before,
            first_blockers_after,
            first_locations
        );
    }
    let first_returned_delta = trace::PT_TABLE_FRAMES_RETURNED
        .aggregate()
        .saturating_sub(returned_before);
    let first_leaves_released = trace::LEAF_MAPPINGS_RELEASED
        .aggregate()
        .saturating_sub(leaves_released_before);
    if first_leaves_released != oversized_leaves
        || first_returned_delta
            != crate::memory::process_memory::RETIRE_FRAME_BUDGET as u64 - oversized_leaves
    {
        fail_oversized_value!(
            "F2",
            "pt_table_frames_returned_delta",
            first_returned_delta,
            crate::memory::process_memory::RETIRE_FRAME_BUDGET as u64 - oversized_leaves,
            "F2: oversized first pass returned-frame delta did not equal the budget less its leaves",
            first_blockers_before,
            first_blockers_after,
            first_locations
        );
    }
    let first_roots_after = trace::PT_ROOTS_RETIRED.aggregate();
    if first_roots_after != roots_before {
        fail_oversized_value!(
            "F3",
            "pt_roots_retired",
            first_roots_after,
            roots_before,
            "F3: oversized first pass moved the retired-root total",
            first_blockers_before,
            first_blockers_after,
            first_locations
        );
    }
    let first_lost_after = trace::PT_RETIRE_FRAMES_LOST.aggregate();
    if first_lost_after != lost_before {
        fail_oversized_value!(
            "F4",
            "pt_retire_frames_lost",
            first_lost_after,
            lost_before,
            "F4: oversized first pass moved the lost-frame total",
            first_blockers_before,
            first_blockers_after,
            first_locations
        );
    }
    let first_no_arch_after = trace::PT_ROOT_ABANDONED_NO_ARCH.aggregate();
    if first_no_arch_after != no_arch_before {
        fail_oversized_value!(
            "F5",
            "pt_root_abandoned_no_arch",
            first_no_arch_after,
            no_arch_before,
            "F5: oversized first pass moved the no-arch abandonment total",
            first_blockers_before,
            first_blockers_after,
            first_locations
        );
    }
    let first_undecided_after = trace::PT_ROOT_DROPPED_UNDECIDED.aggregate();
    if first_undecided_after != undecided_before {
        fail_oversized_value!(
            "F6",
            "pt_root_dropped_undecided",
            first_undecided_after,
            undecided_before,
            "F6: oversized first pass moved the undecided-drop total",
            first_blockers_before,
            first_blockers_after,
            first_locations
        );
    }
    let first_reclaimed_after = trace::TEARDOWN_RECLAIM.aggregate();
    if first_reclaimed_after != reclaimed_before {
        fail_oversized_value!(
            "F7",
            "teardown_reclaim",
            first_reclaimed_after,
            reclaimed_before,
            "F7: oversized first pass moved the completed-reclaim total",
            first_blockers_before,
            first_blockers_after,
            first_locations
        );
    }
    if first_locations != (true, false) {
        fail_oversized_debug!(
            "F8",
            "oversized_receipt_locations",
            first_locations,
            (true, false),
            "F8: oversized first pass did not requeue the receipt live-only",
            first_blockers_before,
            first_blockers_after,
            first_locations
        );
    }
    let final_blockers_before = first_blockers_after;
    boot_reclaim_deferred_process_resources();
    let final_blockers_after = root_blocker_counters();
    let final_locations = boot_reclaim_locations(oversized_pid);
    let final_budget_after = trace::PT_RETIRE_BUDGET_REQUEUED.aggregate();
    if final_budget_after != budget_before + 1 {
        fail_oversized_value!(
            "F9",
            "pt_retire_budget_requeued",
            final_budget_after,
            budget_before + 1,
            "F9: oversized completion changed the budget-requeue total",
            final_blockers_before,
            final_blockers_after,
            final_locations
        );
    }
    let final_returned_delta = trace::PT_TABLE_FRAMES_RETURNED
        .aggregate()
        .saturating_sub(returned_before);
    if final_returned_delta != oversized_recorded as u64 + 1 {
        fail_oversized_value!(
            "F10",
            "pt_table_frames_returned_delta",
            final_returned_delta,
            oversized_recorded as u64 + 1,
            "F10: oversized completion returned-frame delta was not exact",
            final_blockers_before,
            final_blockers_after,
            final_locations
        );
    }
    let final_roots_after = trace::PT_ROOTS_RETIRED.aggregate();
    if final_roots_after != roots_before + 1 {
        fail_oversized_value!(
            "F11",
            "pt_roots_retired",
            final_roots_after,
            roots_before + 1,
            "F11: oversized completion retired-root total was not exact",
            final_blockers_before,
            final_blockers_after,
            final_locations
        );
    }
    let final_lost_after = trace::PT_RETIRE_FRAMES_LOST.aggregate();
    if final_lost_after != lost_before {
        fail_oversized_value!(
            "F12",
            "pt_retire_frames_lost",
            final_lost_after,
            lost_before,
            "F12: oversized completion moved the lost-frame total",
            final_blockers_before,
            final_blockers_after,
            final_locations
        );
    }
    let final_no_arch_after = trace::PT_ROOT_ABANDONED_NO_ARCH.aggregate();
    if final_no_arch_after != no_arch_before {
        fail_oversized_value!(
            "F13",
            "pt_root_abandoned_no_arch",
            final_no_arch_after,
            no_arch_before,
            "F13: oversized completion moved the no-arch abandonment total",
            final_blockers_before,
            final_blockers_after,
            final_locations
        );
    }
    let final_undecided_after = trace::PT_ROOT_DROPPED_UNDECIDED.aggregate();
    if final_undecided_after != undecided_before {
        fail_oversized_value!(
            "F14",
            "pt_root_dropped_undecided",
            final_undecided_after,
            undecided_before,
            "F14: oversized completion moved the undecided-drop total",
            final_blockers_before,
            final_blockers_after,
            final_locations
        );
    }
    let final_reclaimed_after = trace::TEARDOWN_RECLAIM.aggregate();
    if final_reclaimed_after != reclaimed_before + 1 {
        fail_oversized_value!(
            "F15",
            "teardown_reclaim",
            final_reclaimed_after,
            reclaimed_before + 1,
            "F15: oversized completion reclaim total was not exact",
            final_blockers_before,
            final_blockers_after,
            final_locations
        );
    }
    if final_locations != (false, false) {
        fail_oversized_debug!(
            "F16",
            "oversized_receipt_locations",
            final_locations,
            (false, false),
            "F16: oversized completion left the receipt queued",
            final_blockers_before,
            final_blockers_after,
            final_locations
        );
    }
    #[cfg(target_arch = "x86_64")]
    if [
        trace::FRAME_RETURN_REFUSED_DOUBLE.aggregate(),
        trace::FRAME_RETURN_REFUSED_STALE.aggregate(),
        trace::FRAME_RETURN_REFUSED_NEVER_ALLOCATED.aggregate(),
        trace::FRAME_RETURN_REFUSED_UNTRACKED.aggregate(),
        trace::FRAME_RETURN_REFUSED_LIVE_LEAF.aggregate(),
    ] != oversized_refusals_before
    {
        return TestResult::Fail("F: oversized retirement triggered a frame refusal");
    }

    // O2/I: dropping an intentionally interrupted retirement counts the root
    // still in custody and never retries an already-popped lease.
    let (mut interrupted, interrupted_recorded) = match boot_oversized_page_table() {
        Ok(fixture) => fixture,
        Err(message) => return TestResult::Fail(message),
    };
    let mid_before = trace::PT_ROOT_DROPPED_MID_RETIRE.aggregate();
    let double_before = trace::FRAME_RETURN_REFUSED_DOUBLE.aggregate();
    let interrupted_returned_before = trace::PT_TABLE_FRAMES_RETURNED.aggregate();
    let interrupted_roots_before = trace::PT_ROOTS_RETIRED.aggregate();
    let interrupted_lost_before = trace::PT_RETIRE_FRAMES_LOST.aggregate();
    let interrupted_no_arch_before = trace::PT_ROOT_ABANDONED_NO_ARCH.aggregate();
    let interrupted_undecided_before = trace::PT_ROOT_DROPPED_UNDECIDED.aggregate();
    let mut budget = crate::memory::process_memory::RETIRE_FRAME_BUDGET;
    let interrupted_progress = interrupted.retire_bounded(BOOT_RECLAIM_PID_BASE + 101, &mut budget);
    if interrupted_progress != crate::memory::process_memory::RetireProgress::Budgeted {
        fail_gate_debug!(
            "I1",
            "interrupted_retire_progress",
            interrupted_progress,
            crate::memory::process_memory::RetireProgress::Budgeted,
            "I1: interrupted oversized retirement did not stop budgeted"
        );
    }
    if interrupted_recorded <= crate::memory::process_memory::RETIRE_FRAME_BUDGET as usize {
        fail_gate_value!(
            "I2",
            "interrupted_recorded_frames_minimum",
            interrupted_recorded,
            crate::memory::process_memory::RETIRE_FRAME_BUDGET as usize + 1,
            "I2: interrupted oversized fixture did not exceed the retirement budget"
        );
    }
    drop(interrupted);
    let interrupted_mid_after = trace::PT_ROOT_DROPPED_MID_RETIRE.aggregate();
    if interrupted_mid_after != mid_before + 1 {
        fail_gate_value!(
            "I3",
            "pt_root_dropped_mid_retire",
            interrupted_mid_after,
            mid_before + 1,
            "I3: interrupted retirement did not record exactly one mid-retire drop"
        );
    }
    let interrupted_double_after = trace::FRAME_RETURN_REFUSED_DOUBLE.aggregate();
    if interrupted_double_after != double_before {
        fail_gate_value!(
            "I4",
            "frame_return_refused_double",
            interrupted_double_after,
            double_before,
            "I4: interrupted retirement moved the double-return refusal total"
        );
    }
    let interrupted_returned_after = trace::PT_TABLE_FRAMES_RETURNED.aggregate();
    if interrupted_returned_after
        != interrupted_returned_before + crate::memory::process_memory::RETIRE_FRAME_BUDGET as u64
    {
        fail_gate_value!(
            "I5",
            "pt_table_frames_returned",
            interrupted_returned_after,
            interrupted_returned_before + crate::memory::process_memory::RETIRE_FRAME_BUDGET as u64,
            "I5: interrupted retirement returned-frame total did not stop at the budget"
        );
    }
    let interrupted_roots_after = trace::PT_ROOTS_RETIRED.aggregate();
    if interrupted_roots_after != interrupted_roots_before {
        fail_gate_value!(
            "I6",
            "pt_roots_retired",
            interrupted_roots_after,
            interrupted_roots_before,
            "I6: interrupted retirement moved the retired-root total"
        );
    }
    let interrupted_lost_after = trace::PT_RETIRE_FRAMES_LOST.aggregate();
    if interrupted_lost_after != interrupted_lost_before {
        fail_gate_value!(
            "I7",
            "pt_retire_frames_lost",
            interrupted_lost_after,
            interrupted_lost_before,
            "I7: interrupted retirement moved the lost-frame total"
        );
    }
    let interrupted_no_arch_after = trace::PT_ROOT_ABANDONED_NO_ARCH.aggregate();
    if interrupted_no_arch_after != interrupted_no_arch_before {
        fail_gate_value!(
            "I8",
            "pt_root_abandoned_no_arch",
            interrupted_no_arch_after,
            interrupted_no_arch_before,
            "I8: interrupted retirement moved the no-arch abandonment total"
        );
    }
    let interrupted_undecided_after = trace::PT_ROOT_DROPPED_UNDECIDED.aggregate();
    if interrupted_undecided_after != interrupted_undecided_before {
        fail_gate_value!(
            "I9",
            "pt_root_dropped_undecided",
            interrupted_undecided_after,
            interrupted_undecided_before,
            "I9: interrupted retirement moved the undecided-drop total"
        );
    }

    // O2/J: completion is terminal; a second call has no accounting effect.
    let mut completed = match crate::memory::process_memory::ProcessPageTable::new() {
        Ok(page_table) => page_table,
        Err(_) => return TestResult::Fail("J: page-table construction failed"),
    };
    let mut budget = crate::memory::process_memory::RETIRE_FRAME_BUDGET;
    if completed.retire_bounded(BOOT_RECLAIM_PID_BASE + 102, &mut budget)
        != crate::memory::process_memory::RetireProgress::Complete
    {
        return TestResult::Fail("J: initial root retirement did not complete");
    }
    let terminal_before = trace::snapshot();
    let terminal_progress = completed.retire_bounded(BOOT_RECLAIM_PID_BASE + 102, &mut budget);
    if terminal_progress != crate::memory::process_memory::RetireProgress::Complete {
        fail_gate_debug!(
            "J2",
            "terminal_retire_progress",
            terminal_progress,
            crate::memory::process_memory::RetireProgress::Complete,
            "J2: completed retirement did not remain terminal"
        );
    }
    let terminal_after = trace::snapshot();
    if terminal_after != terminal_before {
        fail_gate_debug!(
            "J3",
            "terminal_counter_snapshot",
            terminal_after,
            terminal_before,
            "J3: completed retirement changed a teardown counter on its second call"
        );
    }

    #[cfg(target_arch = "x86_64")]
    {
        use x86_64::structures::paging::{Page, PageTableFlags, Size4KiB};

        let refused_pid = BOOT_RECLAIM_PID_BASE + 103;
        let (mut refused, _, _) = match boot_page_table_reclaim(refused_pid) {
            Ok(fixture) => fixture,
            Err(message) => return TestResult::Fail(message),
        };
        let refused_page = Page::<Size4KiB>::containing_address(VirtAddr::new(0x0123_4000));
        let refused_frame = match crate::memory::frame_allocator::allocate_frame() {
            Some(frame) => frame,
            None => return TestResult::Fail("Q: refused leaf allocation failed"),
        };
        let refused_flags =
            PageTableFlags::PRESENT | PageTableFlags::WRITABLE | PageTableFlags::USER_ACCESSIBLE;
        let Some(refused_page_table) = refused.page_table.as_mut() else {
            return TestResult::Fail("Q: refused page table disappeared before mapping");
        };
        if refused_page_table
            .map_page(refused_page, refused_frame, refused_flags)
            .is_err()
        {
            crate::memory::frame_allocator::deallocate_frame(refused_frame);
            return TestResult::Fail("Q: refused sentinel mapping failed");
        }
        let refused_used_before = crate::memory::frame_allocator::memory_stats()
            .managed_frames
            .saturating_sub(crate::memory::frame_allocator::free_list_len_for_gate());
        let no_arch_before = trace::PT_ROOT_ABANDONED_NO_ARCH.aggregate();
        let returned_before = trace::PT_TABLE_FRAMES_RETURNED.aggregate();
        let retired_before = trace::PT_ROOTS_RETIRED.aggregate();
        let lost_before = trace::PT_RETIRE_FRAMES_LOST.aggregate();
        let undecided_before = trace::PT_ROOT_DROPPED_UNDECIDED.aggregate();
        {
            let reserve_failure = BootReclaimReserveFailureGuard::arm();
            enqueue_process_reclaim(refused);
            drop(reserve_failure);
        }
        let refused_no_arch_after = trace::PT_ROOT_ABANDONED_NO_ARCH.aggregate();
        if refused_no_arch_after != no_arch_before + 1 {
            fail_gate_value!(
                "Q1",
                "pt_root_abandoned_no_arch",
                refused_no_arch_after,
                no_arch_before + 1,
                "Q1: x86 reservation failure did not add one no-arch abandonment"
            );
        }
        let refused_returned_after = trace::PT_TABLE_FRAMES_RETURNED.aggregate();
        if refused_returned_after != returned_before {
            fail_gate_value!(
                "Q2",
                "pt_table_frames_returned",
                refused_returned_after,
                returned_before,
                "Q2: x86 reservation failure moved the returned-frame total"
            );
        }
        let refused_retired_after = trace::PT_ROOTS_RETIRED.aggregate();
        if refused_retired_after != retired_before {
            fail_gate_value!(
                "Q3",
                "pt_roots_retired",
                refused_retired_after,
                retired_before,
                "Q3: x86 reservation failure moved the retired-root total"
            );
        }
        let refused_lost_after = trace::PT_RETIRE_FRAMES_LOST.aggregate();
        if refused_lost_after != lost_before {
            fail_gate_value!(
                "Q4",
                "pt_retire_frames_lost",
                refused_lost_after,
                lost_before,
                "Q4: x86 reservation failure moved the lost-frame total"
            );
        }
        let refused_undecided_after = trace::PT_ROOT_DROPPED_UNDECIDED.aggregate();
        if refused_undecided_after != undecided_before {
            fail_gate_value!(
                "Q5",
                "pt_root_dropped_undecided",
                refused_undecided_after,
                undecided_before,
                "Q5: x86 reservation failure moved the undecided-drop total"
            );
        }
        let refused_used_after = crate::memory::frame_allocator::memory_stats()
            .managed_frames
            .saturating_sub(crate::memory::frame_allocator::free_list_len_for_gate());
        if refused_used_after != refused_used_before {
            fail_gate_value!(
                "Q6",
                "frame_allocator_used_frames",
                refused_used_after,
                refused_used_before,
                "Q6: x86 reservation failure changed used-frame accounting"
            );
        }
        let refused_locations = boot_reclaim_locations(refused_pid);
        if refused_locations != (false, false) {
            fail_gate_debug!(
                "Q7",
                "refused_receipt_locations",
                refused_locations,
                (false, false),
                "Q7: x86 reservation failure left a receipt queued"
            );
        }

        let healthy_pid = BOOT_RECLAIM_PID_BASE + 104;
        let (healthy, healthy_recorded, _) = match boot_page_table_reclaim(healthy_pid) {
            Ok(fixture) => fixture,
            Err(message) => return TestResult::Fail(message),
        };
        enqueue_process_reclaim(healthy);
        boot_reclaim_deferred_process_resources();
        let recovery_no_arch_after = trace::PT_ROOT_ABANDONED_NO_ARCH.aggregate();
        if recovery_no_arch_after != no_arch_before + 1 {
            fail_gate_value!(
                "Q8",
                "healthy_pt_root_abandoned_no_arch",
                recovery_no_arch_after,
                no_arch_before + 1,
                "Q8: healthy x86 enqueue changed the prior no-arch abandonment total"
            );
        }
        let recovery_returned_after = trace::PT_TABLE_FRAMES_RETURNED.aggregate();
        if recovery_returned_after != returned_before + healthy_recorded as u64 + 1 {
            fail_gate_value!(
                "Q9",
                "healthy_pt_table_frames_returned",
                recovery_returned_after,
                returned_before + healthy_recorded as u64 + 1,
                "Q9: healthy x86 enqueue returned-frame total was not exact"
            );
        }
        let recovery_retired_after = trace::PT_ROOTS_RETIRED.aggregate();
        if recovery_retired_after != retired_before + 1 {
            fail_gate_value!(
                "Q10",
                "healthy_pt_roots_retired",
                recovery_retired_after,
                retired_before + 1,
                "Q10: healthy x86 enqueue retired-root total was not exact"
            );
        }
        let recovery_lost_after = trace::PT_RETIRE_FRAMES_LOST.aggregate();
        if recovery_lost_after != lost_before {
            fail_gate_value!(
                "Q11",
                "healthy_pt_retire_frames_lost",
                recovery_lost_after,
                lost_before,
                "Q11: healthy x86 enqueue moved the lost-frame total"
            );
        }
        let recovery_undecided_after = trace::PT_ROOT_DROPPED_UNDECIDED.aggregate();
        if recovery_undecided_after != undecided_before {
            fail_gate_value!(
                "Q12",
                "healthy_pt_root_dropped_undecided",
                recovery_undecided_after,
                undecided_before,
                "Q12: healthy x86 enqueue moved the undecided-drop total"
            );
        }
        let healthy_locations = boot_reclaim_locations(healthy_pid);
        if healthy_locations != (false, false) {
            fail_gate_debug!(
                "Q13",
                "healthy_receipt_locations",
                healthy_locations,
                (false, false),
                "Q13: healthy x86 enqueue left a receipt queued"
            );
        }
    }

    let final_resident = trace::RECLAIM_PARK_RESIDENT.aggregate();
    if final_resident != resident_before {
        fail_gate_value!(
            "P1AA",
            "reclaim_park_resident",
            final_resident,
            resident_before,
            "P1AA: reclaim progress gate left a resident parked receipt"
        );
    }
    let final_proof_lock = trace::PROOF_UNDER_QUEUE_LOCK.aggregate();
    if final_proof_lock != proof_lock_before {
        fail_gate_value!(
            "P1AB",
            "proof_under_queue_lock",
            final_proof_lock,
            proof_lock_before,
            "P1AB: reclaim progress gate changed nested proof-lock violations"
        );
    }
    // Exercise the production frame budget on the same sparse hierarchy. This
    // catches an audit that makes progress but starves table returns for hundreds
    // of passes. Keep the original boot-owned F2/F9 checks above unchanged.
    let (page_table, recorded) = match boot_oversized_page_table() {
        Ok(fixture) => fixture,
        Err(message) => return TestResult::Fail(message),
    };
    let mut production = boot_test_reclaim(BOOT_RECLAIM_PID_BASE + 105);
    production.page_table = Some(page_table);
    let returned_before = trace::PT_TABLE_FRAMES_RETURNED.aggregate();
    let mut passes = 0;
    let mut worst_ns = 0;
    while production.page_table.is_some() && passes < 32 {
        let started = reclaim_probe_time_ns();
        reclaim_preempt_disable();
        let snapshot = scheduler::RetirementSnapshot::capture();
        let proof = production.lock_free_root_proof(&snapshot, true);
        #[cfg(target_arch = "x86_64")]
        let peers_clear = production.release_root_on_peers();
        #[cfg(target_arch = "aarch64")]
        let peers_clear = true;
        let clear = proof.blocker().is_none() && peers_clear
            && !production.cached_root_is_live() && !production.live_row_names_root();
        let progress = if clear {
            Some(production.reclaim_bounded(PRODUCTION_RECLAIM_FRAME_BUDGET))
        } else {
            None
        };
        reclaim_preempt_enable();
        worst_ns = worst_ns.max(reclaim_probe_time_ns().saturating_sub(started));
        if progress.is_none() {
            return TestResult::Fail("production reclaim probe encountered a live root");
        }
        passes += 1;
    }
    let returned = trace::PT_TABLE_FRAMES_RETURNED.aggregate() - returned_before;
    crate::serial_println!(
        "[RECLAIM_PRODUCTION_PROBE:passes={}:returned={}:expected={}:frame_budget={}:worst_step_ns={}]",
        passes, returned, recorded + 1, PRODUCTION_RECLAIM_FRAME_BUDGET, worst_ns
    );
    if production.page_table.is_some() || returned != recorded as u64 + 1 {
        return TestResult::Fail("production reclaim probe failed to return its sparse hierarchy within 32 passes");
    }
    TestResult::Pass
}

#[cfg(feature = "boot_tests")]
fn reclaim_probe_time_ns() -> u64 {
    #[cfg(target_arch = "aarch64")]
    let time = crate::arch_impl::aarch64::timer::monotonic_time();
    #[cfg(target_arch = "x86_64")]
    let time = crate::time::tsc::monotonic_time();
    let (seconds, nanos) = time.unwrap_or_else(crate::time::timer::get_monotonic_time_ns);
    seconds.saturating_mul(1_000_000_000).saturating_add(nanos)
}

#[cfg(all(feature = "boot_tests", target_arch = "x86_64"))]
pub fn run_x86_retirement_fence_gate() {
    crate::serial_println!("[TEST:process:retirement_fence_gate:START]");
    let result = retirement_fence_gate_test();
    if result.is_pass() {
        crate::serial_println!("[TEST:process:retirement_fence_gate:PASS]");
    } else {
        crate::serial_println!("[TEST:process:retirement_fence_gate:FAIL:{:?}]", result);
    }
    assert!(result.is_pass(), "x86 retirement fence gate failed");
}

#[cfg(all(feature = "boot_tests", target_arch = "x86_64"))]
pub fn run_x86_reclaim_progress_gate() {
    crate::serial_println!("[TEST:process:reclaim_progress_gate:START]");
    let result = reclaim_progress_gate_test();
    if result.is_pass() {
        crate::serial_println!("[TEST:process:reclaim_progress_gate:PASS]");
    } else {
        crate::serial_println!("[TEST:process:reclaim_progress_gate:FAIL:{:?}]", result);
    }
    assert!(result.is_pass(), "x86 reclaim progress gate failed");

    // #653 delta (3). Drive the fail-closed residual once, here, so the
    // `injected` field of the `[RECLAIM_DRAIN:...]` census names a refusal arm
    // that provably executed this boot.
    assert!(
        boot_prove_nested_drain_refusal(),
        "injected nested drain refusal was not counted"
    );
}

#[cfg(feature = "boot_tests")]
pub fn deferred_fault_ring_overflow_injection() -> bool {
    // Exercise the production push/drain implementation without touching any
    // per-CPU ring that live fault handling can concurrently use.
    let buffer = DeferredFaultExitBuffer::new();
    let mut drained = alloc::vec::Vec::new();
    let mut accepted = 0usize;
    for tid in 1..=17 {
        if buffer.push(u64::MAX - tid) {
            accepted += 1;
        }
    }

    drained.clear();
    buffer.drain(|tid| drained.push(tid));
    let quiescent_count = drained.len();
    drained.clear();
    buffer.drain(|tid| drained.push(tid));

    accepted == DEFERRED_FAULT_EXIT_SLOTS
        && quiescent_count == DEFERRED_FAULT_EXIT_SLOTS
        && drained.is_empty()
}

/// Extension trait for Thread to support process operations
#[allow(dead_code)]
pub trait ProcessThread {
    /// Check if this thread belongs to a userspace process
    fn is_process_thread(&self) -> bool;

    /// Get the process ID if this is a process thread
    fn process_id(&self) -> Option<ProcessId>;
}

impl ProcessThread for Thread {
    fn is_process_thread(&self) -> bool {
        self.privilege == ThreadPrivilege::User
    }

    fn process_id(&self) -> Option<ProcessId> {
        if !self.is_process_thread() {
            return None;
        }

        // Find process that owns this thread
        crate::process::manager()
            .as_ref()
            .and_then(|manager| manager.find_process_by_thread(self.id).map(|(pid, _)| pid))
    }
}
