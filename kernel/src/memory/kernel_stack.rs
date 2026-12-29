//! Kernel stacks from the buddy (E1 plan 6.5, PR E1-10).
//!
//! Each stack is order-0 frames from the buddy's per-CPU page caches, mapped
//! contiguously into the kernel's stack window (`kva`, E1-5), with the
//! unmapped guard page the window keeps below each allocation. Only the VA is
//! contiguous; a stack needs no physically contiguous run (DEV-274(2)). The window is sized from RAM at boot, so the number of
//! threads is limited by memory, not by a fixed VA range or physical pool.
//! A freed stack is cleared and kept for a next one, four for each CPU
//! (`KEPT`). Past those it is unmapped at once; its frames and VA come back
//! after the flush that covers it (6.5's flush before free): at once on ARM64,
//! and on x86 when the window's pending list is flushed.
//!
//! The algorithm is `kstack_core.rs`, which the host tests include; this file
//! supplies the window, the frames and the counters.

#[cfg(not(target_arch = "x86_64"))]
use crate::memory::arch_stub::VirtAddr;
use crate::memory::kmem::{self, Ctx};
use crate::memory::kstack_core::{self, Geometry, Space, StackError};
use crate::memory::kva::{self, WindowId};
use crate::memory::kva_extent::Allocation;
#[cfg(all(feature = "boot_tests", target_arch = "x86_64"))]
use core::sync::atomic::AtomicBool;
use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
#[cfg(feature = "boot_tests")]
use core::sync::atomic::AtomicU8;
#[cfg(target_arch = "x86_64")]
use x86_64::VirtAddr;

static KSTACK_SLOTS_ALLOCATED: AtomicU64 = AtomicU64::new(0);
static KSTACK_SLOTS_FREED: AtomicU64 = AtomicU64::new(0);
static KSTACK_FRAMES_MAPPED: AtomicU64 = AtomicU64::new(0);
static KSTACK_FRAMES_RELEASED: AtomicU64 = AtomicU64::new(0);
static KSTACK_LIVE_SLOT_CHECKS: AtomicU64 = AtomicU64::new(0);
static KSTACK_LIVE_SLOT_REFUSALS: AtomicU64 = AtomicU64::new(0);
static KSTACK_LIVE_SLOT_REFUSALS_INJECTED: AtomicU64 = AtomicU64::new(0);
static KSTACK_DROP_REFUSED_LIVE: AtomicU64 = AtomicU64::new(0);
static KSTACK_PTE_OVERWRITE_REFUSALS: AtomicU64 = AtomicU64::new(0);
static KSTACK_PUBLICATIONS: AtomicU64 = AtomicU64::new(0);
static KSTACK_PUBLICATIONS_POOLED: AtomicU64 = AtomicU64::new(0);
static KSTACK_PUBLICATIONS_SCHEDULER_OWNED: AtomicU64 = AtomicU64::new(0);
static KSTACK_PUBLICATIONS_ROW_RESIDUAL: AtomicU64 = AtomicU64::new(0);
static KSTACK_PUBLICATIONS_UNOWNED: AtomicU64 = AtomicU64::new(0);

// ---------------------------------------------------------------------------
// Slot-identity measurement cohort (#646)
//
// The kernel-stack ownership oracle used to measure its own workload with the
// process-wide `KSTACK_SLOTS_ALLOCATED` / `KSTACK_SLOTS_FREED` deltas taken
// across its stress loop. Those counters move for every kernel stack in the
// system, so a thread reaped on another CPU inside the oracle's window landed
// in the oracle's "free" delta with no matching allocation in the same window:
// the equality the oracle asserted was a property of the whole system being
// quiescent, which nothing enforces (`slot_free_delta` one high, `slot_balance`
// -1, ~25% of `-smp 4` boots).
//
// The cohort below attributes slot motion to an *identity* rather than to a
// window. The oracle enrols the exact slot indices it allocates; `KernelStack::
// drop` matches each return against that enrolment before the slot's VA is
// released. Every free is therefore classified as either a cohort return or a
// foreign return, and the two partition the global free delta exactly, whatever
// the rest of the system is doing on the other CPUs.
// claim-lint:ok: tests/teardown_structure.rs validate_kstack_ownership_is_identity_scoped
// checks that each counted return site classifies first.
//
// A slot returned twice with no intervening allocation is still sitting in
// `COHORT_STATE_RETURNED` and is counted as a double return — the real
// unpaired-free reading the old global delta could never distinguish from
// ordinary concurrency. The allocator clears the state when it hands an index
// back out, which is what stops an *ordinary* return of a reallocated slot from
// being misreported as that double return.
//
// The tables are indexed by slot (`kstack_core`). Slots have no fixed limit,
// so the tables cover the first `COHORT_TABLE_SLOTS`: a measurement bound,
// not a thread limit. The window reuses the lowest free slot of one stride
// first, so slot numbers stay below the most stacks live at once so far. A
// slot past the tables is not enrolled, and its return counts as foreign.
#[cfg(feature = "boot_tests")]
const COHORT_TABLE_SLOTS: usize = 8192;
#[cfg(all(feature = "boot_tests", target_arch = "x86_64"))]
const BITMAP_SIZE: usize = COHORT_TABLE_SLOTS / 64;

/// Slot index is not a member of the measurement cohort.
#[cfg(feature = "boot_tests")]
const COHORT_STATE_ABSENT: u8 = 0;
/// Slot index was enrolled by the oracle and has not been returned yet.
#[cfg(feature = "boot_tests")]
const COHORT_STATE_ENROLLED: u8 = 1;
/// Slot index was enrolled and has been returned exactly once; it stays in this
/// state until the allocator hands the index out again.
#[cfg(feature = "boot_tests")]
const COHORT_STATE_RETURNED: u8 = 2;

#[cfg(feature = "boot_tests")]
static KSTACK_COHORT_STATE: [AtomicU8; COHORT_TABLE_SLOTS] =
    [const { AtomicU8::new(COHORT_STATE_ABSENT) }; COHORT_TABLE_SLOTS];
#[cfg(feature = "boot_tests")]
static KSTACK_COHORT_ENROLLED: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "boot_tests")]
static KSTACK_COHORT_RETURNED: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "boot_tests")]
static KSTACK_COHORT_DOUBLE_RETURN: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "boot_tests")]
static KSTACK_FOREIGN_RETURNED: AtomicU64 = AtomicU64::new(0);
// DEV-248(3): frames by owner. The global frame counters and the global slot
// counters are counted at different points of an allocation (before and after
// its 128 KiB zeroing), so one allocation on another CPU straddling a read
// splits them by one stack. Each slot records the frames its current
// allocation counted, and a cohort enrolment or return carries that slot's
// frames into the cohort's own totals, which no other owner's stack can reach.
#[cfg(feature = "boot_tests")]
static KSTACK_SLOT_FRAMES_MAPPED: [AtomicU64; COHORT_TABLE_SLOTS] =
    [const { AtomicU64::new(0) }; COHORT_TABLE_SLOTS];
#[cfg(feature = "boot_tests")]
static KSTACK_COHORT_FRAMES_MAPPED: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "boot_tests")]
static KSTACK_COHORT_FRAMES_RELEASED: AtomicU64 = AtomicU64::new(0);
#[cfg(all(feature = "boot_tests", target_arch = "x86_64"))]
static KSTACK_QUIESCE_BASELINE_OUTSTANDING: AtomicU64 = AtomicU64::new(u64::MAX);
#[cfg(all(feature = "boot_tests", target_arch = "x86_64"))]
static KSTACK_QUIESCE_WATCH_BITMAP: [AtomicU64; BITMAP_SIZE] =
    [const { AtomicU64::new(0) }; BITMAP_SIZE];
#[cfg(all(feature = "boot_tests", target_arch = "x86_64"))]
static KSTACK_QUIESCE_WATCH_ACTIVE: AtomicBool = AtomicBool::new(false);
/// The slots allocated now, for the quiesce census: set when a stack is
/// handed out and cleared when it is given back.
#[cfg(all(feature = "boot_tests", target_arch = "x86_64"))]
static LIVE_STACK_BITMAP: [AtomicU64; BITMAP_SIZE] = [const { AtomicU64::new(0) }; BITMAP_SIZE];

#[cfg(all(feature = "boot_tests", target_arch = "x86_64"))]
fn live_note(index: usize, live: bool) {
    if let Some(word) = LIVE_STACK_BITMAP.get(index / 64) {
        let bit = 1u64 << (index % 64);
        if live {
            word.fetch_or(bit, Ordering::AcqRel);
        } else {
            word.fetch_and(!bit, Ordering::AcqRel);
        }
    }
}

/// Drop the cohort state for a slot index the allocator has just claimed.
///
/// Called with the index owned by the caller and before the new `KernelStack`
/// escapes, so no return for this index can be in flight. This guards the
/// double-return counter against a false positive: once a cohort slot has been
/// returned and the window hands the slot to some other owner, that owner's
/// eventual return is an ordinary one and must not be read as a second return
/// of the cohort's slot.
#[cfg(feature = "boot_tests")]
#[inline]
fn cohort_note_allocation(index: usize) {
    if let Some(state) = KSTACK_COHORT_STATE.get(index) {
        state.store(COHORT_STATE_ABSENT, Ordering::Release);
    }
    if let Some(frames) = KSTACK_SLOT_FRAMES_MAPPED.get(index) {
        frames.store(0, Ordering::Release);
    }
    #[cfg(target_arch = "x86_64")]
    quiesce_note_allocation(index);
}

/// Record the frames this slot's allocation counted in `KSTACK_FRAMES_MAPPED`,
/// for the cohort to take if the slot is enrolled (DEV-248(3)).
#[cfg(feature = "boot_tests")]
#[inline]
fn cohort_note_frames_mapped(index: usize, frames: u64) {
    if let Some(slot_frames) = KSTACK_SLOT_FRAMES_MAPPED.get(index) {
        slot_frames.store(frames, Ordering::Release);
    }
}

#[cfg(all(feature = "boot_tests", target_arch = "x86_64"))]
#[inline]
fn quiesce_note_allocation(index: usize) {
    if !KSTACK_QUIESCE_WATCH_ACTIVE.load(Ordering::Acquire) {
        return;
    }
    let word_index = index / 64;
    let bit_index = index % 64;
    if let Some(word) = KSTACK_QUIESCE_WATCH_BITMAP.get(word_index) {
        word.fetch_or(1u64 << bit_index, Ordering::AcqRel);
    }
}

#[cfg(all(feature = "boot_tests", target_arch = "x86_64"))]
#[inline]
fn quiesce_note_owned_or_returned(index: usize) {
    let word_index = index / 64;
    let bit_index = index % 64;
    if let Some(word) = KSTACK_QUIESCE_WATCH_BITMAP.get(word_index) {
        word.fetch_and(!(1u64 << bit_index), Ordering::AcqRel);
    }
}

/// Classify a slot return by identity. Runs inside `KernelStack::drop`, before
/// the slot's VA is released, so the index cannot be reallocated underneath
/// the classification.
///
/// True for a cohort return (enrolled, not yet returned), whose released
/// frames the caller adds to the cohort with `cohort_note_frames_released`.
#[cfg(feature = "boot_tests")]
#[inline]
fn cohort_note_return(index: usize) -> bool {
    let Some(state) = KSTACK_COHORT_STATE.get(index) else {
        KSTACK_FOREIGN_RETURNED.fetch_add(1, Ordering::Relaxed);
        #[cfg(target_arch = "x86_64")]
        quiesce_note_owned_or_returned(index);
        return false;
    };
    let cohort = match state.compare_exchange(
        COHORT_STATE_ENROLLED,
        COHORT_STATE_RETURNED,
        Ordering::AcqRel,
        Ordering::Acquire,
    ) {
        Ok(_) => {
            KSTACK_COHORT_RETURNED.fetch_add(1, Ordering::Relaxed);
            true
        }
        Err(COHORT_STATE_RETURNED) => {
            KSTACK_COHORT_DOUBLE_RETURN.fetch_add(1, Ordering::Relaxed);
            false
        }
        Err(_) => {
            KSTACK_FOREIGN_RETURNED.fetch_add(1, Ordering::Relaxed);
            false
        }
    };
    #[cfg(target_arch = "x86_64")]
    quiesce_note_owned_or_returned(index);
    cohort
}

/// Add the frames a cohort return released to the cohort's own total.
#[cfg(feature = "boot_tests")]
#[inline]
fn cohort_note_frames_released(cohort: bool, frames: u64) {
    if cohort {
        KSTACK_COHORT_FRAMES_RELEASED.fetch_add(frames, Ordering::Relaxed);
    }
}

/// A `fn()` the next stack allocation runs between counting its frames and
/// counting its slot, once (DEV-248(3)). It holds 0 while disarmed.
#[cfg(feature = "boot_tests")]
static COUNTER_WINDOW_PROBE: AtomicUsize = AtomicUsize::new(0);

/// Arm `probe` to run inside the next stack allocation's counter window: after
/// `KSTACK_FRAMES_MAPPED` has counted that stack and before
/// `KSTACK_SLOTS_ALLOCATED` has. Whichever allocation reaches the window first
/// takes it, on any CPU.
#[cfg(feature = "boot_tests")]
pub fn arm_counter_window_probe(probe: fn()) {
    COUNTER_WINDOW_PROBE.store(probe as usize, Ordering::Release);
}

/// Disarm the probe. True when no allocation took it.
#[cfg(feature = "boot_tests")]
pub fn disarm_counter_window_probe() -> bool {
    COUNTER_WINDOW_PROBE.swap(0, Ordering::AcqRel) != 0
}

#[cfg(feature = "boot_tests")]
#[inline]
fn run_counter_window_probe() {
    let raw = COUNTER_WINDOW_PROBE.swap(0, Ordering::AcqRel);
    if raw != 0 {
        // SAFETY: `arm_counter_window_probe` is the one writer of a value
        // other than 0, and it writes a `fn()`.
        let probe = unsafe { core::mem::transmute::<usize, fn()>(raw) };
        probe();
    }
}

/// Identity-scoped slot accounting for the ownership oracle.
#[cfg(feature = "boot_tests")]
#[derive(Clone, Copy, Debug, Default)]
pub struct KernelStackCohortCounters {
    pub enrolled: u64,
    pub returned: u64,
    pub double_returned: u64,
    pub foreign_returned: u64,
    /// Frames the enrolled slots' allocations counted as mapped.
    pub frames_mapped: u64,
    /// Frames the cohort's returns counted as released.
    pub frames_released: u64,
}

#[cfg(feature = "boot_tests")]
pub fn kernel_stack_cohort_counters() -> KernelStackCohortCounters {
    KernelStackCohortCounters {
        enrolled: KSTACK_COHORT_ENROLLED.load(Ordering::Relaxed),
        returned: KSTACK_COHORT_RETURNED.load(Ordering::Relaxed),
        double_returned: KSTACK_COHORT_DOUBLE_RETURN.load(Ordering::Relaxed),
        foreign_returned: KSTACK_FOREIGN_RETURNED.load(Ordering::Relaxed),
        frames_mapped: KSTACK_COHORT_FRAMES_MAPPED.load(Ordering::Relaxed),
        frames_released: KSTACK_COHORT_FRAMES_RELEASED.load(Ordering::Relaxed),
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum KernelStackOwnership {
    /// Exactly one owner and it is the scheduler's publication copy.
    SchedulerOwned,
    /// The row still holds an allocation after publication — two owners.
    RowResidual,
    /// The thread names a kernel stack from the stack window but no copy owns
    /// it — the #579 leak shape.
    Unowned,
    /// The thread's kernel stack does not come from the stack window (kernel
    /// threads, boot threads, inherited tops) — no owner to check.
    NotPooled,
}

pub fn classify_kernel_stack_ownership(
    kernel_stack_top: Option<u64>,
    published_owns: bool,
    row_still_owns: bool,
) -> KernelStackOwnership {
    if row_still_owns {
        KernelStackOwnership::RowResidual
    } else if kernel_stack_top.is_some_and(is_kernel_stack_va) {
        if published_owns {
            KernelStackOwnership::SchedulerOwned
        } else {
            KernelStackOwnership::Unowned
        }
    } else {
        KernelStackOwnership::NotPooled
    }
}

pub(crate) fn note_publication(ownership: KernelStackOwnership) {
    KSTACK_PUBLICATIONS.fetch_add(1, Ordering::Relaxed);
    match ownership {
        KernelStackOwnership::SchedulerOwned => {
            KSTACK_PUBLICATIONS_POOLED.fetch_add(1, Ordering::Relaxed);
            KSTACK_PUBLICATIONS_SCHEDULER_OWNED.fetch_add(1, Ordering::Relaxed);
        }
        // Publication currently uses `Option::take`, so a residual row owner is
        // structurally impossible. Keep the legitimately-zero counter as a tripwire
        // against any future publication path that copies rather than moves.
        KernelStackOwnership::RowResidual => {
            KSTACK_PUBLICATIONS_ROW_RESIDUAL.fetch_add(1, Ordering::Relaxed);
        }
        KernelStackOwnership::Unowned => {
            KSTACK_PUBLICATIONS_POOLED.fetch_add(1, Ordering::Relaxed);
            KSTACK_PUBLICATIONS_UNOWNED.fetch_add(1, Ordering::Relaxed);
        }
        KernelStackOwnership::NotPooled => {}
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct KernelStackPoolCounters {
    pub slots_allocated: u64,
    pub slots_freed: u64,
    pub frames_mapped: u64,
    pub frames_released: u64,
    pub live_slot_checks: u64,
    pub live_slot_refusals: u64,
    pub live_slot_refusals_injected: u64,
    pub drop_refused_live: u64,
    pub pte_overwrite_refusals: u64,
    pub publications: u64,
    pub publications_pooled: u64,
    pub publications_scheduler_owned: u64,
    pub publications_row_residual: u64,
    pub publications_unowned: u64,
}

/// The bytes the kernel stacks hold now: stacks given less stacks returned,
/// and the returned ones that are kept (`KEPT`), each `KERNEL_STACK_SIZE`. A
/// stack whose drop was refused as live is still held, and counts.
/// `/proc/meminfo`'s `KernelStack` line.
pub fn kernel_stack_bytes() -> u64 {
    let counters = kernel_stack_pool_counters();
    (counters.slots_allocated.saturating_sub(counters.slots_freed) + KEPT.count() as u64) * KERNEL_STACK_SIZE
}

/// Distinct refusal reasons reported so far, each by its string's address;
/// 0 marks an empty entry. `allocate_kernel_stack` has seven reasons.
const REFUSAL_REASONS: usize = 8;
static REFUSAL_REPORTED: [AtomicUsize; REFUSAL_REASONS] = [const { AtomicUsize::new(0) }; REFUSAL_REASONS];

/// True the first time `reason` is asked about, false after, so a caller
/// logs each distinct refusal reason once. Lock-free. Two copies of one
/// literal at different addresses count as two reasons, which only logs it
/// twice.
pub(crate) fn first_refusal_for(reason: &'static str) -> bool {
    let key = reason.as_ptr() as usize;
    for entry in REFUSAL_REPORTED.iter() {
        match entry.compare_exchange(0, key, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => return true,
            Err(seen) if seen == key => return false,
            Err(_) => {}
        }
    }
    false
}

pub fn kernel_stack_pool_counters() -> KernelStackPoolCounters {
    KernelStackPoolCounters {
        slots_allocated: KSTACK_SLOTS_ALLOCATED.load(Ordering::Relaxed),
        slots_freed: KSTACK_SLOTS_FREED.load(Ordering::Relaxed),
        frames_mapped: KSTACK_FRAMES_MAPPED.load(Ordering::Relaxed),
        frames_released: KSTACK_FRAMES_RELEASED.load(Ordering::Relaxed),
        live_slot_checks: KSTACK_LIVE_SLOT_CHECKS.load(Ordering::Relaxed),
        live_slot_refusals: KSTACK_LIVE_SLOT_REFUSALS.load(Ordering::Relaxed),
        live_slot_refusals_injected: KSTACK_LIVE_SLOT_REFUSALS_INJECTED
            .load(Ordering::Relaxed),
        drop_refused_live: KSTACK_DROP_REFUSED_LIVE.load(Ordering::Relaxed),
        pte_overwrite_refusals: KSTACK_PTE_OVERWRITE_REFUSALS.load(Ordering::Relaxed),
        publications: KSTACK_PUBLICATIONS.load(Ordering::Relaxed),
        publications_pooled: KSTACK_PUBLICATIONS_POOLED.load(Ordering::Relaxed),
        publications_scheduler_owned: KSTACK_PUBLICATIONS_SCHEDULER_OWNED.load(Ordering::Relaxed),
        publications_row_residual: KSTACK_PUBLICATIONS_ROW_RESIDUAL.load(Ordering::Relaxed),
        publications_unowned: KSTACK_PUBLICATIONS_UNOWNED.load(Ordering::Relaxed),
    }
}

/// Outstanding pool slots at the first call to this function.
///
/// First-caller-wins via `compare_exchange`, so every later caller reuses the
/// same baseline. `test_framework::executor::run_all_tests()` calls this once,
/// early, after the permanent boot-test oracle threads are started and before
/// the registered test workload creates kernel-stack churn; at that point the
/// only outstanding slots are the boot-time permanent ones, whatever that count
/// is. This is measurement only: it arms nothing, so the census number and the
/// watched window are set independently and neither can silently move the other.
#[cfg(all(feature = "boot_tests", target_arch = "x86_64"))]
pub fn kernel_stack_quiesce_baseline_outstanding() -> u64 {
    let current = kernel_stack_pool_counters();
    let outstanding = current
        .slots_allocated
        .saturating_sub(current.slots_freed);
    match KSTACK_QUIESCE_BASELINE_OUTSTANDING.compare_exchange(
        u64::MAX,
        outstanding,
        Ordering::AcqRel,
        Ordering::Acquire,
    ) {
        Ok(_) => outstanding,
        Err(existing) => existing,
    }
}

/// Open the watched window for the x86 quiesce leak census.
///
/// The watch is opened by the x86 kernel-stack ownership gate immediately before
/// its stress window and closed immediately after, so a watched slot is exactly a
/// slot allocated inside that window — the window #661 F2 names. Threads created
/// before the window (the permanent boot-test oracles) and after it (the
/// userspace phase) legitimately outlive quiescence and are deliberately not
/// watched, so the `leaked=0` pin cannot be reddened by a live thread that was
/// never in scope.
/// The reverse direction is not free of false reds: a foreign kernel stack
/// allocated inside this window by a thread that legitimately outlives
/// quiescence (a worker or daemon started during the stress window) is
/// indistinguishable from a real leak and will redden the `leaked=0` pin. The
/// window is narrow, so this class is rare, but it is real and not covered.
#[cfg(all(feature = "boot_tests", target_arch = "x86_64"))]
pub fn kernel_stack_quiesce_start_watch() {
    for word in KSTACK_QUIESCE_WATCH_BITMAP.iter() {
        word.store(0, Ordering::Release);
    }
    KSTACK_QUIESCE_WATCH_ACTIVE.store(true, Ordering::Release);
}

/// Stop watching new foreign allocations for the x86 quiesce leak census.
#[cfg(all(feature = "boot_tests", target_arch = "x86_64"))]
pub fn kernel_stack_quiesce_stop_watch() {
    KSTACK_QUIESCE_WATCH_ACTIVE.store(false, Ordering::Release);
}

/// Count watched foreign slots still live at quiescence.
#[cfg(all(feature = "boot_tests", target_arch = "x86_64"))]
pub fn kernel_stack_quiesce_leaked_slots() -> u64 {
    LIVE_STACK_BITMAP
        .iter()
        .zip(KSTACK_QUIESCE_WATCH_BITMAP.iter())
        .map(|(current, watched)| {
            (current.load(Ordering::Acquire) & watched.load(Ordering::Acquire)).count_ones() as u64
        })
        .sum()
}

/// Its one caller is x86's `kernel_page_table::map_kernel_page`, which refuses
/// to overwrite a present entry in the stack window. Kernel stacks themselves
/// are mapped by the window's mapper (`kva`), on both architectures.
#[cfg(target_arch = "x86_64")]
pub(crate) fn note_kernel_stack_pte_overwrite_refused() {
    KSTACK_PTE_OVERWRITE_REFUSALS.fetch_add(1, Ordering::Relaxed);
}

/// Size of each x86 kernel stack (512 KiB) in diagnostic builds.
/// Raised to 512KB for the deep call stacks of the interactive kernel's
/// split-screen echo (300KB+ from the keyboard interrupt through font
/// rendering), which the screen console has since replaced: the console's
/// writers put text into its grid, and its render thread draws it.
#[cfg(all(target_arch = "x86_64", any(feature = "interactive", feature = "testing", feature = "boot_tests")))]
const KERNEL_STACK_SIZE: u64 = 512 * 1024;

// Production keeps the smaller stack: allocating 128 pages under the clone
// transaction charges that work to the parent and delays scheduler callers on
// the other CPUs. Keep a 128 KiB guarded stack here; the larger stacks remain
// available to diagnostic builds.
#[cfg(all(target_arch = "x86_64", not(any(feature = "interactive", feature = "testing", feature = "boot_tests"))))]
const KERNEL_STACK_SIZE: u64 = 128 * 1024;

/// Size of each ARM64 kernel stack (128 KiB, as x86 production's).
///
/// 64 KiB fitted the fixed 32 MiB pool this replaced, whose guard pages were
/// mapped direct-map memory, so an overrun of a stack's bottom went unseen.
/// With the window's unmapped guards, the bbench rig's production boot
/// faulted in `init_main`'s guard page at 64 KiB plus about 4 KiB: the
/// process paths hold frames of 5 to 30 KiB each (`sys_fork_aarch64`,
/// `handle_thread_exit`, process-row B-tree node moves).
#[cfg(target_arch = "aarch64")]
const KERNEL_STACK_SIZE: u64 = 128 * 1024;

/// The kernel stacks' shape: the stack's pages, a guard page below them.
const GEOMETRY: Geometry = Geometry::new(KERNEL_STACK_SIZE);

/// Frames each kernel stack maps, and returns when it is freed.
pub const KERNEL_STACK_PAGES: u64 = GEOMETRY.pages() as u64;

/// The stack window's first and end addresses, recorded by `init` so the
/// range checks below are two loads; both 0 before `init`, an empty range.
static STACK_WINDOW_BASE: AtomicU64 = AtomicU64::new(0);
static STACK_WINDOW_END: AtomicU64 = AtomicU64::new(0);

/// First address of the kernel-stack window, or 0 before `init`.
#[inline(always)]
pub(crate) fn stack_window_base() -> u64 {
    STACK_WINDOW_BASE.load(Ordering::Relaxed)
}

/// End of the kernel-stack window, or 0 before `init`.
#[inline(always)]
pub(crate) fn stack_window_end() -> u64 {
    STACK_WINDOW_END.load(Ordering::Relaxed)
}

/// True if `addr` lies in the kernel-stack window.
pub(crate) fn is_kernel_stack_va(addr: u64) -> bool {
    addr >= stack_window_base() && addr < stack_window_end()
}

/// True if `addr` lies in the kernel-stack window or is its end, the top of
/// its last stride. Lock-free; the ARM64 dispatch diagnostics call it.
#[cfg(target_arch = "aarch64")]
#[inline(always)]
pub(crate) fn addr_in_kernel_stack_window(addr: u64) -> bool {
    let base = stack_window_base();
    base != 0 && addr >= base && addr <= stack_window_end()
}

/// The slot of the stride of the stack window holding `addr`, if it is in
/// the window (`kstack_core`).
#[cfg(target_arch = "aarch64")]
#[inline(always)]
pub(crate) fn kernel_stack_slot_of(addr: u64) -> Option<usize> {
    is_kernel_stack_va(addr).then(|| GEOMETRY.slot_of(stack_window_base(), addr))
}

/// The top of the stack in `slot`, the value the per-CPU custody words hold
/// for a thread running on it.
#[cfg(target_arch = "aarch64")]
pub(crate) fn kernel_stack_slot_top(slot: usize) -> u64 {
    GEOMETRY.slot_top(stack_window_base(), slot)
}

/// The stack window as `kstack_core` reaches it.
struct WindowStacks;

impl Space for WindowStacks {
    type Error = &'static str;

    fn base(&self) -> u64 {
        stack_window_base()
    }

    fn reserve_va(&mut self, len: u64) -> Result<Allocation, &'static str> {
        kva::reserve(WindowId::Stack, len, kstack_core::PAGE, Ctx::Normal)
            .map_err(|_| "No VA in the kernel-stack window")
    }

    /// `pages >> order` blocks of 2^`order` frames from the buddy (single
    /// frames, `kstack_core::BACKING_ORDER`), each split so the window can
    /// give each frame back on its own after the flush, then mapped end to
    /// end. A block that cannot be had, or a mapping short of table pages,
    /// gives the frames taken so far back unmapped.
    fn back(&mut self, allocation: &Allocation, pages: usize, order: u8) -> Result<(), &'static str> {
        use crate::memory::frame_allocator::{self, ReturnOutcome};
        let block_frames = 1usize << order;
        let blocks = pages >> order;
        // One base per block, on this stack: no heap call on the clone path.
        let mut bases = [0u64; KERNEL_STACK_PAGES as usize];
        if blocks > bases.len() || blocks << order != pages {
            return Err("kernel-stack backing does not fit its geometry");
        }
        for taken in 0..blocks {
            let block = match frame_allocator::alloc_pages(order, crate::memory::zone::Want::Any, Ctx::Normal) {
                Ok(block) => block,
                Err(_) => {
                    give_back_frames(&bases[..taken], block_frames);
                    return Err("Out of memory for kernel stack");
                }
            };
            let base = block.pfn() * kstack_core::PAGE;
            if frame_allocator::split_block(block, |_| {}) != ReturnOutcome::Returned {
                give_back_frames(&bases[..taken], block_frames);
                return Err("kernel-stack block could not be split");
            }
            bases[taken] = base;
        }
        let bytes = pages as u64 * kstack_core::PAGE;
        let block_bytes = block_frames as u64 * kstack_core::PAGE;
        kva::map(allocation, bytes, |offset| bases[(offset / block_bytes) as usize] + offset % block_bytes, Ctx::Normal)
            .map_err(|_| {
                give_back_frames(&bases[..blocks], block_frames);
                "No page tables for a kernel stack"
            })
    }

    fn release(&mut self, allocation: Allocation) {
        kva::release(WindowId::Stack, allocation, Ctx::Normal);
    }

    fn clear(&mut self, allocation: &Allocation) {
        // SAFETY: the window maps `allocation`'s range writable, and the
        // caller alone holds that VA.
        unsafe {
            core::ptr::write_bytes(allocation.start as *mut u8, 0, allocation.len as usize);
        }
    }
}

/// The stacks kept for the next threads, from which `allocate_kernel_stack`
/// takes first. A short allocation gives them back (`KEPT_SHRINKER`), and so
/// does a suite's memory reading (`release_kept`).
static KEPT: kstack_core::Kept<{ kstack_core::KEPT_PER_CPU * crate::task::scheduler::MAX_CPUS }> =
    kstack_core::Kept::new();

/// Runs after the slab shrinker and before `kva-pending`, whose flush gives
/// the frames of what this one unmaps back on x86.
static KEPT_SHRINKER: kmem::Shrinker = kmem::Shrinker::new("kernel-stacks", 15, kept_frames, shed_kept);

/// The frames the kept stacks hold.
fn kept_frames() -> usize {
    KEPT.count() * GEOMETRY.pages()
}

/// Unmap kept stacks until `target` frames are on their way back, or the
/// window's lock is busy.
fn shed_kept(target: usize, _ctx: kmem::ReclaimCtx) -> usize {
    let mut frames = 0;
    let mut busy = false;
    let most = target.div_ceil(GEOMETRY.pages());
    KEPT.shed(GEOMETRY, stack_window_base(), most, |stack| {
        match (!busy).then(|| kva::try_release(WindowId::Stack, stack.allocation)) {
            Some(Ok(now)) => {
                frames += now;
                true
            }
            _ => {
                busy = true;
                false
            }
        }
    });
    frames
}

/// Give each kept stack's frames back now, for a suite's memory reading: a
/// suite leaves as many as its threads happened to need, by design. Returns
/// whether none is left.
pub fn release_kept() -> bool {
    KEPT.shed(GEOMETRY, stack_window_base(), usize::MAX, |stack| {
        kstack_core::release(&mut WindowStacks, stack);
        true
    });
    kva::flush(WindowId::Stack);
    KEPT.count() == 0
}

/// Whether stacks go into `KEPT` and out of it now. Not while a boot oracle's
/// frame tally is armed: it follows each frame from its claim to its return,
/// and a kept stack is given out with no claim and comes back with no return.
fn keeping() -> bool {
    #[cfg(feature = "boot_tests")]
    return !crate::memory::frame_tally::armed();
    #[cfg(not(feature = "boot_tests"))]
    return true;
}

/// This CPU, and how many are online, for `KEPT`.
fn kept_for() -> (usize, usize) {
    (kmem::cpu_number(), crate::task::scheduler::online_cpus())
}

/// Return the frames of `bases`' blocks, `block_frames` each, which a stack
/// took and did not map.
fn give_back_frames(bases: &[u64], block_frames: usize) {
    for &base in bases {
        for frame in 0..block_frames as u64 {
            crate::memory::frame_allocator::deallocate_frame(crate::memory::PhysFrame::containing_address(
                crate::memory::PhysAddr::new(base + frame * kstack_core::PAGE),
            ));
        }
    }
}

/// Keep a stack for a next thread, or unmap its pages: the window then gives
/// its frames and VA back after the flush that covers them.
fn free_stack_slot(allocation: Allocation) {
    let stack = GEOMETRY.stack_at(stack_window_base(), allocation.start);
    let (cpu, cpus) = kept_for();
    if !(keeping() && KEPT.put(&mut WindowStacks, &stack, cpu, cpus)) {
        kstack_core::release(&mut WindowStacks, stack);
    }
    KSTACK_FRAMES_RELEASED.fetch_add(KERNEL_STACK_PAGES, Ordering::Relaxed);
}

/// x86: true when an online x86 CPU still names this slot as its kernel
/// stack, or the executing CPU is running on it.
///
/// Every online CPU's per-CPU/TSS RSP0 mirror is consulted; the executing
/// stack pointer can only be read on this CPU. A peer still running on a
/// retired stack is what the two-epoch retirement grace rules out before a
/// slot reaches this check.
#[cfg(target_arch = "x86_64")]
pub(crate) fn is_kernel_stack_slot_live(stack_top: u64) -> bool {
    let named_by_online_cpu = crate::per_cpu::is_initialized()
        && (0..crate::task::scheduler::MAX_CPUS)
            .filter(|&cpu| crate::arch_impl::x86_64::smp::is_cpu_online(cpu))
            .any(|cpu| {
                let data = crate::per_cpu::cpu_data(cpu);
                unsafe { (&raw const (*data).kernel_stack_top).read_volatile() == stack_top }
            });
    named_by_online_cpu
        || {
            let rsp: u64;
            unsafe {
                core::arch::asm!(
                    "mov {}, rsp",
                    out(reg) rsp,
                    options(nomem, nostack, preserves_flags)
                );
            }
            kernel_stack_contains(stack_top, rsp)
        }
}

/// Whether `rsp` lies on the kernel stack whose top is `stack_top`.
#[cfg(target_arch = "x86_64")]
pub(crate) fn kernel_stack_contains(stack_top: u64, rsp: u64) -> bool {
    rsp > stack_top.saturating_sub(KERNEL_STACK_SIZE) && rsp <= stack_top
}

/// ARM64: true when an online CPU still names or has a resume SP inside this
/// stack.
///
/// A userspace return normally stores the stack top in `user_rsp_scratch`,
/// while a suspended EL1 continuation may store an interior SP. Treat both
/// forms as live so neither reclamation nor allocation can race the final
/// architectural handoff off the old stack.
#[cfg(target_arch = "aarch64")]
pub(crate) fn is_kernel_stack_slot_live(stack_top: u64) -> bool {
    let stack_bottom = stack_top.saturating_sub(KERNEL_STACK_SIZE);
    (0..crate::arch_impl::aarch64::constants::MAX_CPUS).any(|cpu_id| {
        if !crate::arch_impl::aarch64::smp::is_cpu_online(cpu_id) {
            return false;
        }
        let Some((live_top, live_resume_sp)) =
            crate::per_cpu_aarch64::live_stack_snapshot(cpu_id)
        else {
            return false;
        };
        live_top == stack_top
            || (live_resume_sp >= stack_bottom && live_resume_sp <= stack_top)
    })
}

/// True when the 8-byte word at `addr` lies inside the kernel stack whose top
/// is `stack_top`, so a diagnostic may read it without touching the guard
/// page or the next slot's.
#[cfg(target_arch = "aarch64")]
pub(crate) fn stack_holds_word(stack_top: u64, addr: u64) -> bool {
    GEOMETRY.holds_word(stack_top, addr)
}

/// True when `sp` names a byte inside the kernel stack whose top is `stack_top`.
#[cfg(target_arch = "aarch64")]
pub(crate) fn sp_within_kernel_stack(sp: u64, stack_top: u64) -> bool {
    let stack_bottom = stack_top.saturating_sub(KERNEL_STACK_SIZE);
    sp > stack_bottom && sp <= stack_top
}

/// A kernel stack allocation
#[derive(Debug)]
pub struct KernelStack {
    /// The stack window's allocation: the guard page and the stack
    allocation: Allocation,
    /// Bottom of the stack (lowest address, above guard page)
    bottom: VirtAddr,
    /// Top of the stack (highest address)
    top: VirtAddr,
    /// Process whose death should return this slot, when process-owned.
    owner_pid: Option<u64>,
}

impl KernelStack {
    /// Get the top of the stack (for RSP initialization)
    pub fn top(&self) -> VirtAddr {
        self.top
    }

    /// Get the bottom of the stack
    pub fn bottom(&self) -> VirtAddr {
        self.bottom
    }

    pub fn set_owner_pid(&mut self, owner_pid: Option<u64>) {
        self.owner_pid = owner_pid;
    }

    /// The stack's slot in the window (`kstack_core`), the identity the
    /// measurement cohort and the quiesce census key on.
    #[cfg(feature = "boot_tests")]
    fn slot(&self) -> usize {
        GEOMETRY.slot_of(stack_window_base(), self.allocation.extent.start)
    }

    /// Enrol this allocation's slot identity in the measurement cohort (#646).
    ///
    /// Enrolment travels with the slot index, not with this `KernelStack`
    /// value, so publication moving the allocation to the scheduler-owned copy
    /// keeps the enrolment intact; the return is matched wherever the final
    /// owner is dropped.
    #[cfg(feature = "boot_tests")]
    pub fn enroll_in_measurement_cohort(&self) {
        if let Some(state) = KSTACK_COHORT_STATE.get(self.slot()) {
            state.store(COHORT_STATE_ENROLLED, Ordering::Release);
            // Taken once: enrolling a slot again without a new allocation adds
            // no frames, so the oracle's frames-per-stack check sees it.
            let frames = KSTACK_SLOT_FRAMES_MAPPED
                .get(self.slot())
                .map_or(0, |slot_frames| slot_frames.swap(0, Ordering::AcqRel));
            KSTACK_COHORT_FRAMES_MAPPED.fetch_add(frames, Ordering::Relaxed);
            KSTACK_COHORT_ENROLLED.fetch_add(1, Ordering::Relaxed);
            #[cfg(target_arch = "x86_64")]
            quiesce_note_owned_or_returned(self.slot());
        }
    }

    /// Get the guard page address
    #[cfg(target_arch = "x86_64")]
    #[allow(dead_code)]
    pub fn guard_page(&self) -> VirtAddr {
        VirtAddr::new(self.allocation.extent.start)
    }

    /// Give the stack back, as its drop does once no CPU can be on it: it is
    /// kept for a next thread, or its pages are unmapped (`free_stack_slot`).
    fn return_slot(&self) {
        #[cfg(feature = "boot_tests")]
        let cohort = cohort_note_return(self.slot());
        #[cfg(all(feature = "boot_tests", target_arch = "x86_64"))]
        live_note(self.slot(), false);
        free_stack_slot(self.allocation);
        // The frames `free_stack_slot` just counted in `KSTACK_FRAMES_RELEASED`.
        #[cfg(feature = "boot_tests")]
        cohort_note_frames_released(cohort, KERNEL_STACK_PAGES);
        KSTACK_SLOTS_FREED.fetch_add(1, Ordering::Relaxed);
        if let Some(pid) = self.owner_pid {
            // This recorder runs inside Drop: it must remain allocation-free
            // and lock-light so slot return cannot introduce a teardown hazard.
            crate::tracing::providers::teardown::record_kernel_stack_slot_return(pid);
        }
    }
}

impl Drop for KernelStack {
    fn drop(&mut self) {
        if is_kernel_stack_slot_live(self.top.as_u64()) {
            KSTACK_DROP_REFUSED_LIVE.fetch_add(1, Ordering::Relaxed);
            return;
        }
        self.return_slot();
    }
}

/// x86_64: free `stacks` together. Each goes through its own drop, which
/// refuses a stack a CPU may still be on before anything of it is unmapped.
/// The window keeps each unmapped stack's frames and VA on its pending list
/// until one flush covers the batch, when the list passes 16 MiB (E1 plan
/// 6.5), so a freed stack costs no flush of its own. That flush, an NMI round
/// to each other CPU, was most of what freeing a stack cost: the reclaim of
/// terminated threads, which paid it for each thread, freed about 150 a
/// second on the x86 gate, and a process creating threads faster ran out of
/// thread slots (#1712).
#[cfg(target_arch = "x86_64")]
pub fn release_batch(stacks: alloc::vec::Vec<KernelStack>) {
    for stack in stacks {
        drop(stack);
    }
}

/// A kernel stack: a kept one, or order-0 frames mapped into the stack window,
/// with an unmapped guard page below it (E1 plan 6.5).
pub fn allocate_kernel_stack() -> Result<KernelStack, &'static str> {
    let (cpu, cpus) = kept_for();
    let kept = if keeping() { KEPT.take(GEOMETRY, stack_window_base(), cpu, cpus) } else { None };
    #[cfg(target_arch = "aarch64")]
    let fresh = kept.is_none();
    let stack = match kept {
        Some(stack) => stack,
        None => kstack_core::allocate(&mut WindowStacks, GEOMETRY).map_err(|error| match error {
            StackError::Space(reason) => reason,
            StackError::OffGrid => "kernel-stack window gave a stack off its slot grid",
        })?,
    };
    // The index is now owned by this caller, so no return for it can be in
    // flight: clear the cohort state here so a later ordinary return of this
    // reallocated slot is not misread as a second return of the slot's
    // previous occupant (#646).
    #[cfg(feature = "boot_tests")]
    cohort_note_allocation(stack.slot);

    KSTACK_LIVE_SLOT_CHECKS.fetch_add(1, Ordering::Relaxed);
    if is_kernel_stack_slot_live(stack.top) {
        KSTACK_LIVE_SLOT_REFUSALS.fetch_add(1, Ordering::Relaxed);
        kstack_core::release(&mut WindowStacks, stack);
        return Err("kernel-stack allocator selected a live slot");
    }
    KSTACK_FRAMES_MAPPED.fetch_add(KERNEL_STACK_PAGES, Ordering::Relaxed);
    #[cfg(feature = "boot_tests")]
    cohort_note_frames_mapped(stack.slot, KERNEL_STACK_PAGES);
    // Boot tests only: the ownership oracle reads its counters here, after this
    // stack's frames are counted and before its slot is (DEV-248(3)).
    #[cfg(feature = "boot_tests")]
    run_counter_window_probe();

    // ROOT FIX (launcher-spawn EC=0x0/EC=0xe crash,
    // planning/aarch64-launcher-spawn-crash/ROOT_CAUSE.md): scrub the
    // ENTIRE stack on each allocation. Its frames come from the buddy and
    // can still hold a stale exception or scheduler frame from their previous
    // owner (e.g. an idle/schedule_from_kernel frame near the top of a
    // stack). If a later ret-based kernel resume
    // (aarch64_resume_kernel_thread / schedule_from_kernel) is ever
    // dispatched onto this stack before that region has been overwritten by
    // the new owner's own execution, it can read that stale data instead of
    // state rebuilt from the fresh Thread.context, landing on idle's leftover
    // register file (elr = &WAKE_SITE_SCHEDULE, i.e. __bss_start) and either
    // UDF-faulting at 0x0 (EC=0x0) or ERETing with an illegal SPSR (EC=0xe).
    // Zeroing here removes the stale data unconditionally, for each
    // consumer, whatever the dispatch path. A kept stack was zeroed as it was
    // given back, before any CPU could take it, and nothing wrote to it since
    // (`Kept`).
    #[cfg(target_arch = "aarch64")]
    if fresh {
        WindowStacks.clear(&stack.allocation);
    }

    #[cfg(all(feature = "boot_tests", target_arch = "x86_64"))]
    live_note(stack.slot, true);
    KSTACK_SLOTS_ALLOCATED.fetch_add(1, Ordering::Relaxed);
    Ok(KernelStack {
        allocation: stack.allocation,
        bottom: VirtAddr::new(stack.bottom),
        top: VirtAddr::new(stack.top),
        owner_pid: None,
    })
}

/// Initialize the kernel stack allocator: record the stack window, which
/// `kva::init` opened, for the range checks.
pub fn init() {
    let window = kva::placement(WindowId::Stack)
        .expect("boot: the kernel VA windows open before the kernel stacks");
    STACK_WINDOW_BASE.store(window.base, Ordering::Relaxed);
    STACK_WINDOW_END.store(window.base + window.bytes, Ordering::Relaxed);
    kmem::register_shrinker(&KEPT_SHRINKER);
    log::info!(
        "Kernel stack allocator initialized: window {:#x} - {:#x}, {} KiB stacks + {} KiB guard",
        window.base,
        window.base + window.bytes,
        KERNEL_STACK_SIZE / 1024,
        kstack_core::GUARD_BYTES / 1024
    );
}

/// Run the production live-slot predicate against a caller-supplied stack top and
/// account a refusal exactly as the allocator would, tagging it as injected so the
/// oracle can separate deliberate injections from production refusals.
#[cfg(feature = "boot_tests")]
pub fn probe_live_slot_guard_injection(stack_top: u64) -> bool {
    KSTACK_LIVE_SLOT_CHECKS.fetch_add(1, Ordering::Relaxed);
    let is_live = is_kernel_stack_slot_live(stack_top);
    if is_live {
        KSTACK_LIVE_SLOT_REFUSALS.fetch_add(1, Ordering::Relaxed);
        KSTACK_LIVE_SLOT_REFUSALS_INJECTED.fetch_add(1, Ordering::Relaxed);
    }
    is_live
}

/// The stack top the current CPU is architecturally living on, if any — the
/// negative arm's known-live input.
#[cfg(all(feature = "boot_tests", target_arch = "x86_64"))]
pub fn current_live_stack_top_for_test() -> Option<u64> {
    if !crate::per_cpu::is_initialized() {
        return None;
    }
    let stack_top = crate::per_cpu::kernel_stack_top();
    (stack_top != 0).then_some(stack_top)
}

/// The stack top the current CPU is architecturally living on, if any — the
/// negative arm's known-live input.
#[cfg(all(feature = "boot_tests", target_arch = "aarch64"))]
pub fn current_live_stack_top_for_test() -> Option<u64> {
    let cpu_id = crate::arch_impl::aarch64::percpu::Aarch64PerCpu::cpu_id() as usize;
    crate::per_cpu_aarch64::live_stack_snapshot(cpu_id).map(|snapshot| snapshot.0)
}
