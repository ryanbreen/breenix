//! A private slab cache for `task/slab_window_oracle.rs` (plan section
//! 24.7(2)): its own size classes, depots and per-CPU magazines, reached
//! through the same take and give code as the kernel's `KernelSmall`, so the
//! oracle can seed exact rounds and interrupt a real hit without touching the
//! kernel's own caches. Boot-tests only. The test SGI
//! (`constants::SGI_TEST_ACTION`) runs one armed action on this cache from
//! hard IRQ context; production kernel allocations do not select it. The
//! production drain interrupt (`kmem::drain_interrupt`) serves this cache's
//! mailbox after the kernel's, so a remote drain of the fixture
//! (`drain_others`) goes through the kernel's request, kick and handler.

use core::ptr::NonNull;
use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, AtomicU64, Ordering};

use super::kmem::{install_root, named_cpu, KernelEnv, KernelPages};
use super::magazine::owner::WaitEnd;
use super::magazine::{CpuCaches, Kmem};
use crate::arch_impl::aarch64::constants::MAX_CPUS;
use crate::arch_impl::aarch64::slab_window::{self, FastRoot};

/// The fixture's class: 64-byte objects.
pub const CLASS: usize = 3;
/// The most rounds `contents` copies.
pub const PEEK: usize = 32;

static FIXTURE: Kmem<KernelPages> = Kmem::new(KernelPages);
static SLOTS: [AtomicPtr<CpuCaches>; MAX_CPUS] = [const { AtomicPtr::new(core::ptr::null_mut()) }; MAX_CPUS];
static CACHES: [CpuCaches; MAX_CPUS] = [const { CpuCaches::new() }; MAX_CPUS];
static INSTALLED: AtomicBool = AtomicBool::new(false);
/// The windows' root over the fixture's slot table.
static ROOT: FastRoot = FastRoot::new();

/// Install the slot table and register a block for each of the `MAX_CPUS` slots, once.
pub fn install() -> bool {
    if INSTALLED.swap(true, Ordering::SeqCst) {
        return true;
    }
    if !FIXTURE.install_slots(&SLOTS) {
        return false;
    }
    install_root(&ROOT, &FIXTURE);
    (0..MAX_CPUS).all(|cpu| FIXTURE.register(cpu, &CACHES[cpu]))
}

/// One object from the class's slabs, outside any magazine.
pub fn shared_take() -> Option<NonNull<u8>> {
    crate::arch_without_interrupts(|| FIXTURE.owner_alloc(CLASS, None, true)).ok()
}

/// Return an object to the class's slabs, outside any magazine.
pub fn shared_put(object: NonNull<u8>) {
    FIXTURE.check(object, CLASS);
    crate::arch_without_interrupts(|| FIXTURE.owner_free(object, CLASS, None));
}

/// The hit and its slow path on this CPU, as `KernelSmall::take` runs them.
pub fn take(wait: bool) -> Option<NonNull<u8>> {
    if let Some(object) = slab_window::pop(CLASS, &ROOT) {
        return Some(object);
    }
    take_slow(wait)
}

/// `take` with `cut` called at the hit's cut point: before its window's
/// commit, with the interrupt state the hit runs under, which is the
/// caller's: the window does not mask interrupts.
pub fn take_with_cut(cut: impl FnOnce()) -> Option<NonNull<u8>> {
    cut();
    take(true)
}

/// The slow path alone, as the hit's caller runs it after a miss.
pub fn take_slow(wait: bool) -> Option<NonNull<u8>> {
    crate::arch_without_interrupts(|| FIXTURE.owner_alloc(CLASS, named_cpu(), wait)).ok()
}

/// Free on this CPU, as `KernelSmall::give` runs it.
pub fn give(object: NonNull<u8>) {
    FIXTURE.check(object, CLASS);
    if !slab_window::push(CLASS, object, &ROOT) {
        give_slow(object);
    }
}

/// The slow path alone, as the push's caller runs it after a miss.
pub fn give_slow(object: NonNull<u8>) {
    crate::arch_without_interrupts(|| FIXTURE.owner_free(object, CLASS, named_cpu()));
}

/// Move this CPU's fixture magazines into the depots.
pub fn drain_local() {
    crate::arch_without_interrupts(|| {
        if let Some(cpu) = named_cpu() {
            FIXTURE.owner_drain_local(cpu, true);
        }
    });
}

/// Ask the other owners holding the class to drain it, from this CPU, as
/// `KernelSmall::drain_others` asks for the kernel's caches: the request,
/// the `SGI_SLAB_DRAIN` kick and the bounded wait. Returns whether each asked
/// owner acknowledged before the deadline.
pub fn drain_others() -> bool {
    FIXTURE.drain_others(Some(CLASS), &mut KernelEnv) == WaitEnd::Complete
}

/// The latest drain request generation published to CPU `cpu`'s owner.
pub fn requested(cpu: usize) -> u64 {
    FIXTURE.requested(cpu)
}

static ACKS: AtomicU32 = AtomicU32::new(0);
static ACKED_ON: AtomicU64 = AtomicU64::new(u64::MAX);
static ACKED_IN_HARDIRQ: AtomicBool = AtomicBool::new(false);
static ACKED_AT_ENTRY: AtomicU64 = AtomicU64::new(0);

/// CPU `cpu`'s IRQ entry count: `handle_irq` counts each entry
/// (`count_irq`, into `IRQ_TOTAL`'s row for the CPU) before it acknowledges
/// or dispatches, so a handler reading its own CPU's count reads its own
/// entry's number.
pub fn irq_entries(cpu: usize) -> u64 {
    crate::tracing::providers::counters::IRQ_TOTAL.get_cpu(cpu)
}

/// The fixture's part of the drain interrupt on CPU `cpu`, after the
/// kernel's: one service step, recorded when it acknowledges a request,
/// with the IRQ entry that acknowledged it.
pub fn drain_interrupt(cpu: usize) {
    // Counted before the step can publish an acknowledgement and released
    // after the record is written: `settle_drain` waits out a step whose
    // acknowledgement is published and whose record is not yet written.
    IN_FLIGHT.fetch_add(1, Ordering::SeqCst);
    let before = FIXTURE.acknowledged(cpu);
    FIXTURE.drain_interrupt(cpu, &mut KernelEnv);
    if FIXTURE.acknowledged(cpu) != before {
        ACKED_ON.store(cpu as u64, Ordering::SeqCst);
        ACKED_IN_HARDIRQ.store(crate::per_cpu_aarch64::in_device_irq(), Ordering::SeqCst);
        ACKED_AT_ENTRY.store(irq_entries(cpu), Ordering::SeqCst);
        ACKS.fetch_add(1, Ordering::SeqCst);
    }
    IN_FLIGHT.fetch_sub(1, Ordering::SeqCst);
}

/// Fixture drain steps between their start and their record.
static IN_FLIGHT: AtomicU32 = AtomicU32::new(0);

/// Wait at most `limit_ns` until CPU `cpu`'s acknowledged generation has
/// reached its latest fixture request generation and no drain step is
/// between its acknowledgement and its record. A requester can see the acknowledgement
/// and return before the handler writes the record, and a requester that
/// timed out returns before a late drain interrupt arrives; either way a
/// record read at once could miss an acknowledgement that the handler then
/// makes. Returns whether it settled.
pub fn settle_drain(cpu: usize, limit_ns: u64) -> bool {
    let now = || crate::arch_ticks_to_nanos(crate::arch_read_timestamp());
    let deadline = now().saturating_add(limit_ns);
    loop {
        // The acknowledgement first: a step that published it had already
        // raised `IN_FLIGHT`, so the count read next includes it until its
        // record is written.
        let served = FIXTURE.acknowledged(cpu) >= FIXTURE.requested(cpu);
        if served && IN_FLIGHT.load(Ordering::SeqCst) == 0 {
            return true;
        }
        if now() >= deadline {
            return false;
        }
        core::hint::spin_loop();
    }
}

/// Clear the drain interrupt's record.
pub fn clear_drain_record() {
    ACKS.store(0, Ordering::SeqCst);
    ACKED_ON.store(u64::MAX, Ordering::SeqCst);
    ACKED_IN_HARDIRQ.store(false, Ordering::SeqCst);
    ACKED_AT_ENTRY.store(0, Ordering::SeqCst);
}

/// The drain interrupt's record since the last clear.
#[derive(Clone, Copy)]
pub struct DrainRecord {
    /// Requests it acknowledged.
    pub acks: u32,
    /// The CPU of the last acknowledgement.
    pub on: u64,
    /// Whether the last ran in hard IRQ context.
    pub hardirq: bool,
    /// The last one's IRQ entry on its CPU (`irq_entries`).
    pub entry: u64,
}

/// The drain interrupt's record since the last clear.
pub fn drain_record() -> DrainRecord {
    DrainRecord {
        acks: ACKS.load(Ordering::SeqCst),
        on: ACKED_ON.load(Ordering::SeqCst),
        hardirq: ACKED_IN_HARDIRQ.load(Ordering::SeqCst),
        entry: ACKED_AT_ENTRY.load(Ordering::SeqCst),
    }
}

/// Return the depots' rounds and the empty slabs to the page layer.
pub fn shrink() {
    crate::arch_without_interrupts(|| FIXTURE.shrink(usize::MAX));
}

/// One CPU's fixture state.
#[derive(Clone, Copy)]
pub struct Contents {
    /// Rounds in the loaded magazine; its objects are in the caller's array.
    pub loaded: usize,
    pub previous: usize,
    pub depot: usize,
}

/// CPU `cpu`'s loaded rounds, bottom first, into `out`. The owner must be
/// quiescent.
pub fn contents(cpu: usize, out: &mut [usize; PEEK]) -> Contents {
    let (loaded, previous) = crate::arch_without_interrupts(|| FIXTURE.peek_owner(cpu, CLASS, out));
    Contents { loaded, previous, depot: FIXTURE.depot_rounds(CLASS) }
}

/// The restartable windows and the fixture's root, where the hit has them.
#[derive(Clone, Copy)]
pub struct Windows {
    pub pop: (u64, u64),
    pub push: (u64, u64),
    /// The fixture's window root, for the window's `root` register.
    pub root: u64,
}

/// The hits' windows and the fixture's root.
pub fn windows() -> Option<Windows> {
    Some(Windows { pop: slab_window::pop_window(), push: slab_window::push_window(), root: ROOT.as_u64() })
}

/// The test SGI's one-shot actions.
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum Action {
    Idle = 0,
    /// Take one object on this CPU, from hard IRQ context.
    Pop = 1,
    /// Drain this CPU's fixture magazines.
    Drain = 2,
}

static ARMED: AtomicU32 = AtomicU32::new(Action::Idle as u32);
static RAN: AtomicU32 = AtomicU32::new(0);
static RESULT: AtomicU64 = AtomicU64::new(0);
static RAN_ON: AtomicU64 = AtomicU64::new(u64::MAX);
static IN_HARDIRQ: AtomicBool = AtomicBool::new(false);

/// Arm `action` for the next test SGI and clear the last record.
pub fn arm(action: Action) {
    RAN.store(0, Ordering::SeqCst);
    RESULT.store(0, Ordering::SeqCst);
    RAN_ON.store(u64::MAX, Ordering::SeqCst);
    IN_HARDIRQ.store(false, Ordering::SeqCst);
    ARMED.store(action as u32, Ordering::SeqCst);
}

/// The armed action's record: how many times it ran, its object, its CPU
/// and whether it ran in hard IRQ context.
pub fn record() -> (u32, u64, u64, bool) {
    (
        RAN.load(Ordering::SeqCst),
        RESULT.load(Ordering::SeqCst),
        RAN_ON.load(Ordering::SeqCst),
        IN_HARDIRQ.load(Ordering::SeqCst),
    )
}

/// The test SGI's handler: run the armed action once.
pub fn test_sgi() {
    let action = ARMED.swap(Action::Idle as u32, Ordering::SeqCst);
    let result = match action {
        a if a == Action::Pop as u32 => take(false).map_or(0, |object| object.as_ptr() as u64),
        a if a == Action::Drain as u32 => {
            drain_local();
            0
        }
        _ => return,
    };
    RESULT.store(result, Ordering::SeqCst);
    RAN_ON.store(named_cpu().map_or(u64::MAX, |cpu| cpu as u64), Ordering::SeqCst);
    IN_HARDIRQ.store(crate::per_cpu_aarch64::in_device_irq(), Ordering::SeqCst);
    RAN.fetch_add(1, Ordering::SeqCst);
}
