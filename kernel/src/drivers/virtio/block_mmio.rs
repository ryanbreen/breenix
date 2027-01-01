//! VirtIO Block Device Driver for ARM64 (MMIO Transport)
//!
//! Several request chains run at once on queue 0 (E4.1). Each chain slot owns
//! a header, a status byte and preallocated DMA pages. The shared
//! `blk_queue` engine builds and drains the split ring. A pooled write can
//! start device I/O while the caller fills more slots. Overlapping ranges
//! wait for each other when either writes, and a flush waits for prior writes.

use super::{blk_config, blk_wait};
use crate::block::topology::{About, Bus, Topology};
use super::blk_queue::{
    self, request_type, split_layout, split_queue_size, BlkQueue, ChainStorage, Desc,
    DmaMemory, Drain, RangeTable, Request, RequestError, RingMemory, SplitLayout, SubmitError,
    MAX_ADMITTED, MAX_CHAINS, MAX_SEGMENTS, NAME_BYTES,
};
use super::mmio::{
    device_id, VirtioMmioDevice, VIRTIO_MMIO_BASE, VIRTIO_MMIO_COUNT, VIRTIO_MMIO_SIZE,
};
use crate::arch_impl::aarch64::cpu::{dsb_sy, Aarch64Cpu};
use crate::arch_impl::aarch64::gic;
use crate::arch_impl::traits::{CpuOps, InterruptController};
use crate::drivers::block_wait::AdmissionWait;
use crate::task::completion::Completion;
use crate::task::thread::KillCustody;
use crate::block::read_failure::{VirtioReadFailure, WAITER_NO_MEMORY};
use crate::task::waitqueue::WaitQueue;
use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{fence, AtomicBool, AtomicU32, Ordering};

/// Capacity for block devices across the QEMU virt MMIO transport slots.
pub const MAX_BLOCK_DEVICES: usize = VIRTIO_MMIO_COUNT;
// Each device registers a completion source (design §6), so the park
// contract's table is sized for this many.
const _: () = assert!(MAX_BLOCK_DEVICES == crate::task::park_core::VIRTIO_BLK_MMIO_COMPLETION_SOURCES);

const VIRTIO_IRQ_BASE: u32 = 48;
/// A request waits for its completion in sleeps of this length, checking
/// between them that the device has not failed.
const BLOCK_MMIO_WAIT_SLICE_NS: u64 = 1_000_000_000;
/// A request outstanding this long is reported, at most once per interval.
const BLOCK_MMIO_SLOW_REPORT_INTERVAL_NS: u64 = 10_000_000_000;
/// A wait that cannot sleep (before the scheduler, or on the boot thread
/// before its timer runs) busy-polls the CPU, so it is bounded: past this the
/// request is abandoned, the queue is stopped so its DMA buffers are not
/// reused, and the boot carries on without the disk.
const BLOCK_MMIO_BOOTSTRAP_WAIT_LIMIT_NS: u64 = 30_000_000_000;
const BLOCK_MMIO_WEDGED_ERROR: &str = "Block MMIO device wedged after an abandoned request";
/// When a slow request was last reported, so reports stay rate-limited.
static LAST_SLOW_REPORT_NS: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
const NO_COMPLETED_DESC: u32 = u32::MAX;
const NO_COMPLETED_STATUS: u32 = u32::MAX;

/// Admission to a device: a caller holds its sector range from before its
/// first chain is built until its last result is taken. Overlapping ranges
/// wait for each other when either writes; a flush waits for earlier writes.
struct BlockMmioRequestGate {
    wedged: AtomicBool,
    ranges: spin::Mutex<RangeTable<MAX_ADMITTED>>,
    /// Callers waiting for a range or for a chain slot.
    waiters: WaitQueue,
    write_ranges: AdmissionWait,
    /// The writes and the flush that wait for a chain slot.
    write_chains: AdmissionWait,
}

struct BlockMmioRequestGuard<'a> {
    gate: &'a BlockMmioRequestGate,
    entry: usize,
    /// Its place among the requests to the disks.
    place: Pin<&'a Place<Request>>,
    release_on_drop: bool,
    custody: KillCustody,
    /// The admitted caller's context: it waits for its commands by
    /// sleeping, or polls them in early boot.
    io: IoContext,
}

use crate::sync::line::Place;
use crate::task::park::IoContext;
use core::pin::{pin, Pin};

/// A request from a context that may neither park nor poll (design §6).
const NOT_SLEEPABLE_ERROR: &str = "Block MMIO request from a context that may not sleep";
/// Early boot is the only thread, so a busy gate there is not waited for.
const EARLY_BOOT_BUSY_ERROR: &str = "Block MMIO request already in progress during early boot";
/// Only a kill refuses a waiter that memory did not.
const PUBLICATION_REFUSED_ERROR: &str = crate::block::read_failure::KILLED_ERROR;

impl BlockMmioRequestGate {
    const fn new() -> Self {
        Self {
            wedged: AtomicBool::new(false),
            ranges: spin::Mutex::new(RangeTable::new()),
            waiters: WaitQueue::new(),
            write_ranges: AdmissionWait::new(),
            write_chains: AdmissionWait::new(),
        }
    }

    /// This gate's place in `REQUEST_GATES`, absent for a gate outside it
    /// (a boot test's).
    fn device_index(&self) -> Option<usize> {
        let base = REQUEST_GATES.as_ptr() as usize;
        let offset = (self as *const Self as usize).checked_sub(base)?;
        let index = offset / core::mem::size_of::<Self>();
        (index < MAX_BLOCK_DEVICES && offset % core::mem::size_of::<Self>() == 0).then_some(index)
    }

    /// One admission attempt.
    fn attempt(&self, place: Pin<&Place<Request>>) -> Option<usize> {
        // A started write's range ends when the device returns its chain,
        // whichever thread sees that first (DEV-312(3)): a waiter does
        // not wait for the writer's own thread.
        if let Some(device_index) = self.device_index() {
            release_returned_writes(device_index);
        }
        self.with_table(|table| table.try_admit(place))
    }

    fn with_table<R>(&self, f: impl FnOnce(&mut RangeTable<MAX_ADMITTED>) -> R) -> R {
        // No interrupt path takes the table; masking keeps a holder from being
        // preempted by a thread that would then spin on it.
        crate::arch_without_interrupts(|| f(&mut self.ranges.lock()))
    }

    /// Admit the request with this place, waiting for those it conflicts with.
    fn admit<'a>(&'a self, place: Pin<&'a Place<Request>>) -> Result<BlockMmioRequestGuard<'a>, &'static str> {
        if self.wedged.load(Ordering::Acquire) {
            return Err(BLOCK_MMIO_WEDGED_ERROR);
        }

        // A pending SIGKILL may end syscall waits, but cannot discard a
        // queued device owner or its DMA receipt. Nest custody before the
        // wait and keep it until request ownership has ended (E24 520(r)).
        let custody = KillCustody::try_enter()
            .ok_or("Block MMIO request gate refused a kill-claimed thread")?;
        let admitted = self.wait_for_admission(&custody, place);
        if admitted.is_err() && place.waits() {
            self.with_table(|table| table.leave_line(&place));
            // The next may have waited for this one alone.
            self.wake();
        }
        admitted.map(|(entry, io)| BlockMmioRequestGuard { gate: self, entry, place, release_on_drop: true, custody, io })
    }

    /// The block I/O caller rule (design §6): a context that may park waits
    /// its turn; early boot, the only thread, tries once; any other context
    /// is refused with a receipt. Returns the entry and the caller's context,
    /// which picks how its commands are waited for.
    fn wait_for_admission(&self, custody: &KillCustody, place: Pin<&Place<Request>>) -> Result<(usize, IoContext), &'static str> {
        use crate::task::park::{self, WaitEnd, WaitMode};
        let io = park::io_context().map_err(|_| NOT_SLEEPABLE_ERROR)?;
        let sleeps = io == IoContext::Sleepable;
        loop {
            if self.wedged.load(Ordering::Acquire) {
                return Err(BLOCK_MMIO_WEDGED_ERROR);
            }
            if let Some(entry) = self.attempt(place) {
                return Ok((entry, io));
            }
            if !sleeps {
                return Err(EARLY_BOOT_BUSY_ERROR);
            }
            let mut admitted = None;
            let ready = || {
                if self.wedged.load(Ordering::Acquire) {
                    return true;
                }
                admitted = self.attempt(place);
                admitted.is_some()
            };
            let ended = if place.asks.kind != request_type::IN {
                if !self.write_ranges.wait(Some(custody), ready) {
                    return Err(PUBLICATION_REFUSED_ERROR);
                }
                Ok(WaitEnd::Woken)
            } else {
                park::wait(&self.waiters, ready, None, WaitMode::Uninterruptible)
            };
            if let Some(entry) = admitted {
                return Ok((entry, io));
            }
            match ended {
                // A read's waiter could not be allocated: a memory refusal
                // before issue, which its caller retries once memory frees.
                Ok(WaitEnd::NoMemory) => return Err(WAITER_NO_MEMORY),
                Ok(WaitEnd::Killed) => return Err(PUBLICATION_REFUSED_ERROR),
                Ok(_) => {}
                Err(_) => return Err(NOT_SLEEPABLE_ERROR),
            }
        }
    }

    fn release(&self, entry: usize) {
        self.with_table(|table| table.release(entry));
        self.wake();
    }

    /// One range can unblock several disjoint requests or a flush.
    fn wake(&self) {
        self.write_ranges.wake_all();
        self.waiters.notify_all();
    }

    /// `release` from an admission check, which a read runs holding
    /// `waiters`' lock (park::wait): that wake does not take the lock again.
    /// When the lock is busy its holder pays the wake as it unlocks.
    fn release_from_check(&self, entry: usize) {
        self.with_table(|table| table.release(entry));
        self.write_ranges.wake_all();
        self.waiters.try_notify_from_irq(u32::MAX);
    }

    /// A chain slot is free, or a request that waited for one gave up.
    fn slot_freed(&self) {
        // Each looks at the line, for it is the one whose turn it is that goes on.
        self.write_chains.wake_all();
        self.waiters.notify_all();
    }

    fn is_busy(&self) -> bool {
        !self.with_table(|table| table.is_empty())
    }
}

impl BlockMmioRequestGuard<'_> {
    /// The device keeps a request it may still complete: its range stays
    /// held and later callers are refused.
    fn wedge(mut self) {
        self.release_on_drop = false;
        self.gate.wedged.store(true, Ordering::Release);
        self.gate.write_ranges.wake_all();
        self.gate.write_chains.wake_all();
        self.gate.waiters.notify_all();
    }
}

impl Drop for BlockMmioRequestGuard<'_> {
    fn drop(&mut self) {
        if self.release_on_drop {
            self.gate.release(self.entry);
        }
    }
}

#[cfg(feature = "boot_tests")]
const BLOCK_WEDGE_ORACLE_IDLE: u32 = 0;
#[cfg(feature = "boot_tests")]
const BLOCK_WEDGE_ORACLE_SLEEP_PERMITTED: u32 = 1;
#[cfg(feature = "boot_tests")]
const BLOCK_WEDGE_ORACLE_REFUSED: u32 = 2;
#[cfg(feature = "boot_tests")]
const BLOCK_WEDGE_ORACLE_BAD_CONTEXT: u32 = 3;
#[cfg(feature = "boot_tests")]
const BLOCK_WEDGE_ORACLE_WRONG_RESULT: u32 = 4;
#[cfg(feature = "boot_tests")]
const BLOCK_WEDGE_ORACLE_BOUND_NS: u64 = 100_000_000;
#[cfg(feature = "boot_tests")]
const BLOCK_WEDGE_ORACLE_SETUP_NS: u64 = 500_000_000;

#[cfg(feature = "boot_tests")]
static BLOCK_WEDGE_ORACLE_GATE: BlockMmioRequestGate = BlockMmioRequestGate::new();
#[cfg(feature = "boot_tests")]
const BLOCK_WEDGE_ORACLE_WRITE: Request = Request { start: 0, end: 1, kind: request_type::OUT };
#[cfg(feature = "boot_tests")]
static BLOCK_WEDGE_ORACLE_PARKED_STATE: AtomicU32 = AtomicU32::new(BLOCK_WEDGE_ORACLE_IDLE);
#[cfg(feature = "boot_tests")]
static BLOCK_WEDGE_ORACLE_REFUSE_STATE: AtomicU32 = AtomicU32::new(BLOCK_WEDGE_ORACLE_IDLE);
#[cfg(feature = "boot_tests")]
static BLOCK_WEDGE_ORACLE_REFUSE_START_NS: core::sync::atomic::AtomicU64 =
    core::sync::atomic::AtomicU64::new(0);
#[cfg(feature = "boot_tests")]
static BLOCK_WEDGE_ORACLE_REFUSE_ELAPSED_NS: core::sync::atomic::AtomicU64 =
    core::sync::atomic::AtomicU64::new(0);

#[cfg(feature = "boot_tests")]
struct BlockWedgeOracleSleepContext;

#[cfg(feature = "boot_tests")]
impl BlockWedgeOracleSleepContext {
    /// The requester's kernel thread is a context that may park (design §6):
    /// the gate waits for it to take its turn.
    fn enter() -> Option<Self> {
        (crate::task::park::context() == crate::task::park::ParkContext::Sleepable).then_some(Self)
    }
}

#[cfg(feature = "boot_tests")]
fn block_wedge_oracle_now_ns() -> u64 {
    let (seconds, nanos) = crate::time::get_monotonic_time_ns();
    seconds.saturating_mul(1_000_000_000).saturating_add(nanos)
}

#[cfg(feature = "boot_tests")]
fn block_wedge_oracle_wait_until(deadline_ns: u64, mut condition: impl FnMut() -> bool) -> bool {
    while block_wedge_oracle_now_ns() < deadline_ns {
        if condition() {
            return true;
        }
        crate::arch_halt_with_interrupts();
    }
    condition()
}

/// Exercise the production MMIO block request gate without touching a real device.
#[cfg(feature = "boot_tests")]
pub(crate) fn block_wedge_oracle_test() -> crate::test_framework::registry::TestResult {
    use crate::task::kthread::{kthread_has_exited_for_test, kthread_join, kthread_run};
    use crate::test_framework::registry::TestResult;

    BLOCK_WEDGE_ORACLE_PARKED_STATE.store(BLOCK_WEDGE_ORACLE_IDLE, Ordering::Release);
    BLOCK_WEDGE_ORACLE_REFUSE_STATE.store(BLOCK_WEDGE_ORACLE_IDLE, Ordering::Release);
    BLOCK_WEDGE_ORACLE_REFUSE_START_NS.store(0, Ordering::Release);
    BLOCK_WEDGE_ORACLE_REFUSE_ELAPSED_NS.store(0, Ordering::Release);

    let place = pin!(Place::new(BLOCK_WEDGE_ORACLE_WRITE));
    let request_guard = match BLOCK_WEDGE_ORACLE_GATE.admit(place.as_ref()) {
        Ok(guard) => guard,
        Err(_) => return TestResult::Fail("block wedge oracle could not take the initial lock"),
    };

    let parked_handle = match kthread_run(
        || {
            let Some(_sleep_context) = BlockWedgeOracleSleepContext::enter() else {
                BLOCK_WEDGE_ORACLE_PARKED_STATE
                    .store(BLOCK_WEDGE_ORACLE_BAD_CONTEXT, Ordering::Release);
                return;
            };
            BLOCK_WEDGE_ORACLE_PARKED_STATE
                .store(BLOCK_WEDGE_ORACLE_SLEEP_PERMITTED, Ordering::Release);
            let place = pin!(Place::new(BLOCK_WEDGE_ORACLE_WRITE));
            let refusal = BLOCK_WEDGE_ORACLE_GATE.admit(place.as_ref()).err();
            match refusal {
                Some(BLOCK_MMIO_WEDGED_ERROR) => BLOCK_WEDGE_ORACLE_PARKED_STATE
                    .store(BLOCK_WEDGE_ORACLE_REFUSED, Ordering::Release),
                _ => BLOCK_WEDGE_ORACLE_PARKED_STATE
                    .store(BLOCK_WEDGE_ORACLE_WRONG_RESULT, Ordering::Release),
            }
        },
        "block_wedge_parked",
    ) {
        Ok(handle) => handle,
        Err(_) => return TestResult::Fail("block wedge oracle could not spawn parked requester"),
    };

    let setup_deadline = block_wedge_oracle_now_ns().saturating_add(BLOCK_WEDGE_ORACLE_SETUP_NS);
    // Both requesters ask for a write range, and since #3368 a write waits for
    // its range on `write_ranges`, not on `waiters`.
    let waiter_parked = block_wedge_oracle_wait_until(setup_deadline, || {
        BLOCK_WEDGE_ORACLE_GATE.write_ranges.has_waiters()
            || BLOCK_WEDGE_ORACLE_PARKED_STATE.load(Ordering::Acquire)
                >= BLOCK_WEDGE_ORACLE_BAD_CONTEXT
    });
    if BLOCK_WEDGE_ORACLE_PARKED_STATE.load(Ordering::Acquire)
        == BLOCK_WEDGE_ORACLE_BAD_CONTEXT
    {
        return TestResult::Fail("block wedge oracle parked lock was not sleep-permitted");
    }
    if !waiter_parked || !BLOCK_WEDGE_ORACLE_GATE.write_ranges.has_waiters() {
        return TestResult::Fail(
            "block wedge oracle requester never parked on the real wait queue",
        );
    }

    request_guard.wedge();

    let wake_deadline = block_wedge_oracle_now_ns().saturating_add(BLOCK_WEDGE_ORACLE_BOUND_NS);
    if !block_wedge_oracle_wait_until(wake_deadline, || {
        kthread_has_exited_for_test(&parked_handle)
    }) {
        return TestResult::Fail("block wedge oracle did not release an already parked requester");
    }
    if !matches!(kthread_join(&parked_handle), Ok(0))
        || BLOCK_WEDGE_ORACLE_PARKED_STATE.load(Ordering::Acquire) != BLOCK_WEDGE_ORACLE_REFUSED
        || BLOCK_WEDGE_ORACLE_GATE.write_ranges.has_waiters()
        || BLOCK_WEDGE_ORACLE_GATE.waiters.has_waiters()
    {
        return TestResult::Fail("block wedge oracle left a parked requester behind");
    }

    let refuse_handle = match kthread_run(
        || {
            let Some(_sleep_context) = BlockWedgeOracleSleepContext::enter() else {
                BLOCK_WEDGE_ORACLE_REFUSE_STATE
                    .store(BLOCK_WEDGE_ORACLE_BAD_CONTEXT, Ordering::Release);
                return;
            };
            let started_at = block_wedge_oracle_now_ns();
            BLOCK_WEDGE_ORACLE_REFUSE_START_NS.store(started_at, Ordering::Release);
            BLOCK_WEDGE_ORACLE_REFUSE_STATE
                .store(BLOCK_WEDGE_ORACLE_SLEEP_PERMITTED, Ordering::Release);
            let place = pin!(Place::new(BLOCK_WEDGE_ORACLE_WRITE));
            let result = BLOCK_WEDGE_ORACLE_GATE.admit(place.as_ref());
            let elapsed_ns = block_wedge_oracle_now_ns().saturating_sub(started_at);
            BLOCK_WEDGE_ORACLE_REFUSE_ELAPSED_NS.store(elapsed_ns, Ordering::Release);
            match result {
                Err(BLOCK_MMIO_WEDGED_ERROR) => BLOCK_WEDGE_ORACLE_REFUSE_STATE
                    .store(BLOCK_WEDGE_ORACLE_REFUSED, Ordering::Release),
                Err(_) | Ok(_) => BLOCK_WEDGE_ORACLE_REFUSE_STATE
                    .store(BLOCK_WEDGE_ORACLE_WRONG_RESULT, Ordering::Release),
            }
        },
        "block_wedge_refuse",
    ) {
        Ok(handle) => handle,
        Err(_) => return TestResult::Fail("block wedge oracle could not spawn second requester"),
    };

    let start_deadline = block_wedge_oracle_now_ns().saturating_add(BLOCK_WEDGE_ORACLE_SETUP_NS);
    if !block_wedge_oracle_wait_until(start_deadline, || {
        BLOCK_WEDGE_ORACLE_REFUSE_STATE.load(Ordering::Acquire) != BLOCK_WEDGE_ORACLE_IDLE
    }) {
        return TestResult::Fail("block wedge oracle second requester never ran");
    }
    let state = BLOCK_WEDGE_ORACLE_REFUSE_STATE.load(Ordering::Acquire);
    if state == BLOCK_WEDGE_ORACLE_BAD_CONTEXT {
        return TestResult::Fail("block wedge oracle second lock was not sleep-permitted");
    }

    let refuse_deadline = BLOCK_WEDGE_ORACLE_REFUSE_START_NS
        .load(Ordering::Acquire)
        .saturating_add(BLOCK_WEDGE_ORACLE_BOUND_NS);
    if !block_wedge_oracle_wait_until(refuse_deadline, || {
        BLOCK_WEDGE_ORACLE_REFUSE_STATE.load(Ordering::Acquire)
            != BLOCK_WEDGE_ORACLE_SLEEP_PERMITTED
    }) {
        return TestResult::Fail("block wedge oracle second requester parked behind the dead gate");
    }
    let exit_deadline = block_wedge_oracle_now_ns().saturating_add(BLOCK_WEDGE_ORACLE_BOUND_NS);
    if !block_wedge_oracle_wait_until(exit_deadline, || {
        kthread_has_exited_for_test(&refuse_handle)
    }) {
        return TestResult::Fail("block wedge oracle second requester did not exit in time");
    }
    if !matches!(kthread_join(&refuse_handle), Ok(0))
        || BLOCK_WEDGE_ORACLE_REFUSE_STATE.load(Ordering::Acquire) != BLOCK_WEDGE_ORACLE_REFUSED
    {
        return TestResult::Fail("block wedge oracle second lock returned the wrong result");
    }

    let refuse_ns = BLOCK_WEDGE_ORACLE_REFUSE_ELAPSED_NS.load(Ordering::Acquire);
    if refuse_ns >= BLOCK_WEDGE_ORACLE_BOUND_NS {
        return TestResult::Fail("block wedge oracle refusal exceeded 100 ms");
    }
    let refuse_ms = refuse_ns / 1_000_000;
    crate::serial_println!(
        "[BLOCK_WEDGE_ORACLE:locked=1:wedged=1:refused=1:parked=0:refuse_ms={}]",
        refuse_ms
    );
    TestResult::Pass
}


/// One chain slot's completion. Its token is the slot's engine tag: reset
/// and tagged under the queue lock when the slot is reserved, so the token a
/// drain completes is the current owner's (the host check
/// a_slot_reports_the_tag_of_the_owner_whose_chain_completed).
struct SlotCompletion {
    completion: Completion,
}

impl SlotCompletion {
    const fn new() -> Self {
        Self { completion: Completion::new() }
    }

    /// Wait for the device to complete the published request.
    ///
    /// The device owns the descriptors and DMA buffers until it completes the
    /// request, and a slow device is not a failed one, so there is no
    /// timeout: the wait ends when the device completes the request. It
    /// sleeps in slices only to notice a device that has failed, the one case
    /// where the request is abandoned. Early boot polls instead, and is
    /// abandoned past the bootstrap limit rather than spinning the boot CPU
    /// forever.
    fn wait_for_completion(
        &self,
        token: u32,
        state: &BlockDeviceState,
        request: u32,
        io: IoContext,
    ) -> Result<(), &'static str> {
        blk_wait::wait_for_request(
            io == IoContext::Sleepable,
            BLOCK_MMIO_BOOTSTRAP_WAIT_LIMIT_NS,
            monotonic_now_ns,
            || self.completion.wait_timeout_uninterruptible(token, BLOCK_MMIO_WAIT_SLICE_NS),
            || device_has_failed(state),
            |waited_ns| report_slow_request(request, waited_ns),
        ).map_err(|error| match error {
            blk_wait::WaitError::Refused => NOT_SLEEPABLE_ERROR,
            blk_wait::WaitError::DeviceFailed => "Block MMIO device failed with a request outstanding",
            blk_wait::WaitError::BootstrapDeadline => "Block MMIO request not completed during early boot",
        })
    }
}

struct BlockMmioCompletion {
    slots: [SlotCompletion; MAX_CHAINS],
    next_token: AtomicU32,
}

impl BlockMmioCompletion {
    const fn new() -> Self {
        Self { slots: [const { SlotCompletion::new() }; MAX_CHAINS], next_token: AtomicU32::new(1) }
    }

    fn next_completion_token(&self) -> u32 {
        loop {
            let token = self.next_token.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
            if token != 0 {
                return token;
            }
        }
    }

}

static REQUEST_GATES: [BlockMmioRequestGate; MAX_BLOCK_DEVICES] =
    [const { BlockMmioRequestGate::new() }; MAX_BLOCK_DEVICES];

static COMPLETIONS: [BlockMmioCompletion; MAX_BLOCK_DEVICES] =
    [const { BlockMmioCompletion::new() }; MAX_BLOCK_DEVICES];

mod features {
    pub const RO: u64 = 1 << 5;
    pub const FLUSH: u64 = 1 << 9;
}

/// Sector size in bytes
pub const SECTOR_SIZE: usize = blk_queue::SECTOR_BYTES;

/// Size of each device's static DMA data buffer: one page. A device uses it,
/// as a single one-frame chain, only when no data frames could be allocated.
const DMA_DATA_SIZE: usize = 4096;

/// The fragmented fallback uses the original 64 KiB chains.
const CHAIN_FRAMES: usize = MAX_SEGMENTS;
const FALLBACK_BYTES: usize = 512 * 1024;
const READ_CHAIN_BYTES: usize = CHAIN_FRAMES * DMA_DATA_SIZE;
/// The largest queue this driver sets up.
const QUEUE_SIZE_LIMIT: u16 = 256;
const QUEUE_LAYOUT: SplitLayout = split_layout(QUEUE_SIZE_LIMIT, 4096);
const QUEUE_BYTES: usize = QUEUE_LAYOUT.bytes.div_ceil(4096) * 4096;

/// VirtIO block request header
#[repr(C)]
#[derive(Clone, Copy)]
struct VirtioBlkReq {
    type_: u32,
    reserved: u32,
    sector: u64,
}

/// Virtqueue descriptor, as the device reads it.
#[repr(C)]
#[derive(Clone, Copy)]
struct VirtqDesc {
    addr: u64,
    len: u32,
    flags: u16,
    next: u16,
}

/// Static queue memory: a split ring of up to QUEUE_SIZE_LIMIT entries in the
/// legacy layout (used ring 4 KiB aligned), page-aligned for the device.
#[repr(C, align(4096))]
struct QueueMemory {
    bytes: [u8; QUEUE_BYTES],
}

/// Static request headers, one per chain slot.
#[repr(C, align(16))]
struct RequestHeader {
    req: [VirtioBlkReq; MAX_CHAINS],
}

/// Static data buffer. Page-aligned and one page long, so it is physically
/// contiguous and a single descriptor covers it.
#[repr(C, align(4096))]
struct DataBuffer {
    data: [u8; DMA_DATA_SIZE],
}

/// Static status bytes, one per chain slot, 16 bytes apart.
#[repr(C, align(16))]
struct StatusBuffer {
    status: [[u8; 16]; MAX_CHAINS],
}

// Per-device DMA storage. Element alignment keeps each queue and data buffer
// page-aligned while giving each transport independent request storage.
static mut QUEUE_MEM: [QueueMemory; MAX_BLOCK_DEVICES] =
    [const { QueueMemory { bytes: [0; QUEUE_BYTES] } }; MAX_BLOCK_DEVICES];
static mut REQ_HEADERS: [RequestHeader; MAX_BLOCK_DEVICES] = [const {
    RequestHeader { req: [VirtioBlkReq { type_: 0, reserved: 0, sector: 0 }; MAX_CHAINS] }
}; MAX_BLOCK_DEVICES];
static mut DATA_BUFS: [DataBuffer; MAX_BLOCK_DEVICES] =
    [const { DataBuffer { data: [0; DMA_DATA_SIZE] } }; MAX_BLOCK_DEVICES];
static mut STATUS_BUFS: [StatusBuffer; MAX_BLOCK_DEVICES] =
    [const { StatusBuffer { status: [[0xff; 16]; MAX_CHAINS] } }; MAX_BLOCK_DEVICES];

/// VirtIO block device states (one per device)
static mut BLOCK_DEVICES: [Option<BlockDeviceState>; MAX_BLOCK_DEVICES] =
    [const { None }; MAX_BLOCK_DEVICES];

struct BlockDeviceState {
    device: VirtioMmioDevice,
    /// In sectors, as the device counts.
    capacity: u64,
    /// The bytes of a logical block, which transfers are made of.
    block_bytes: usize,
    topology: Topology,
    device_features: u64,
    slot: usize,
    /// Data bytes one chain carries, in whole blocks.
    chain_bytes: usize,
    /// Bytes in the dedicated pool, 0 when using fragmented fallback storage.
    write_window_bytes: usize,
}

/// One device's split ring as the engine writes and reads it.
struct MmioRing {
    base: *mut u8,
    avail: usize,
    used: usize,
}

// The ring is reached only through its device's queue lock.
unsafe impl Send for MmioRing {}

impl RingMemory for MmioRing {
    fn write_desc(&mut self, index: u16, desc: Desc) {
        let desc = VirtqDesc { addr: desc.addr, len: desc.len, flags: desc.flags, next: desc.next };
        unsafe { write_volatile((self.base as *mut VirtqDesc).add(index as usize), desc) }
    }

    fn write_avail_entry(&mut self, pos: u16, head: u16) {
        unsafe { write_volatile(self.base.add(self.avail + 4 + 2 * pos as usize) as *mut u16, head) }
    }

    fn barrier_before_avail_idx(&mut self) {
        fence(Ordering::SeqCst);
        dsb_sy();
    }

    fn write_avail_idx(&mut self, idx: u16) {
        unsafe { write_volatile(self.base.add(self.avail + 2) as *mut u16, idx) }
    }

    fn barrier_before_notify(&mut self) {
        // DSB: the index store is visible to the device before the MMIO notify.
        fence(Ordering::SeqCst);
        dsb_sy();
    }

    fn read_used_idx(&mut self) -> u16 {
        let idx = unsafe { read_volatile(self.base.add(self.used + 2) as *const u16) };
        dsb_sy();
        fence(Ordering::SeqCst);
        idx
    }

    fn read_used_elem(&mut self, pos: u16) -> (u32, u32) {
        let elem = unsafe { self.base.add(self.used + 4 + 8 * pos as usize) };
        unsafe { (read_volatile(elem as *const u32), read_volatile(elem.add(4) as *const u32)) }
    }
}

/// The chains' buffers through the direct map.
struct DirectMap;

impl DmaMemory for DirectMap {
    fn write_bytes(&mut self, addr: u64, bytes: &[u8]) {
        let virt = addr + crate::memory::physical_memory_offset().as_u64();
        unsafe { core::ptr::copy_nonoverlapping(bytes.as_ptr(), virt as *mut u8, bytes.len()) }
    }

    fn read_bytes(&mut self, addr: u64, out: &mut [u8]) {
        let virt = addr + crate::memory::physical_memory_offset().as_u64();
        unsafe { core::ptr::copy_nonoverlapping(virt as *const u8, out.as_mut_ptr(), out.len()) }
    }
}

/// One device's queue engine. The interrupt handler drains it with
/// `try_lock`; when a holder on another CPU has it, the handler leaves
/// `drain_pending` set and the holder drains on release.
struct DeviceQueue {
    engine: spin::Mutex<Option<BlkQueue<MmioRing>>>,
    drain_pending: AtomicBool,
}

impl DeviceQueue {
    const fn new() -> Self {
        Self { engine: spin::Mutex::new(None), drain_pending: AtomicBool::new(false) }
    }
}

static QUEUES: [DeviceQueue; MAX_BLOCK_DEVICES] = [const { DeviceQueue::new() }; MAX_BLOCK_DEVICES];

/// Run `f` on the device's engine from thread context, then drain whatever
/// an interrupt handler could not.
fn with_engine<R>(device_index: usize, f: impl FnOnce(&mut BlkQueue<MmioRing>) -> R) -> Option<R> {
    let queue = &QUEUES[device_index];
    let result = crate::arch_without_interrupts(|| queue.engine.lock().as_mut().map(f));
    drain_after_release(device_index);
    result
}

/// Each thread-side holder of the engine lock (with_engine and the queue
/// report) calls this after releasing it: an interrupt handler that found the lock held left its drain here.
fn drain_after_release(device_index: usize) {
    fence(Ordering::SeqCst);
    if QUEUES[device_index].drain_pending.load(Ordering::SeqCst) {
        drain_device(device_index);
    }
}

/// Take the chains the device has returned and wake their waiters. Callable
/// from the interrupt handler and from threads; it only tries the lock.
fn drain_device(device_index: usize) {
    let queue = &QUEUES[device_index];
    let completions = &COMPLETIONS[device_index];
    loop {
        queue.drain_pending.store(false, Ordering::SeqCst);
        let mut woken = [(0usize, 0u32); MAX_CHAINS];
        let mut count = 0;
        let mut broken = false;
        let locked = crate::arch_without_interrupts(|| {
            let Some(mut guard) = queue.engine.try_lock() else {
                return false;
            };
            if let Some(engine) = guard.as_mut() {
                let outcome = engine.drain(&mut DirectMap, |slot, tag| {
                    woken[count] = (slot, tag);
                    count += 1;
                });
                if outcome == Drain::Broken {
                    // The chains the device held are lost: wake their owners.
                    broken = true;
                    count = owner_tags(engine, &mut woken);
                }
            }
            true
        });
        if !locked {
            // The holder drains after it releases (with_engine), unless it
            // released between our attempt and this store: retry once then.
            queue.drain_pending.store(true, Ordering::SeqCst);
            fence(Ordering::SeqCst);
            if queue.engine.is_locked() {
                return;
            }
            continue;
        }
        let mut started_write = false;
        for &(slot, tag) in &woken[..count] {
            if tag != 0 {
                completions.slots[slot].completion.complete(tag);
                started_write |= tag & STARTED_WRITE_TOKEN != 0;
            }
        }
        // A thread can run this drain (drain_after_release) inside a read's
        // admission check, which holds `waiters`' lock: wake it with the
        // try-lock variant, which leaves the wake to the holder.
        if started_write && !broken {
            // A started write's range waits for whoever sees its chain back
            // (`release_returned_writes`): wake the requests that may wait on it.
            REQUEST_GATES[device_index].write_ranges.wake_all_from_irq();
            REQUEST_GATES[device_index].waiters.try_notify_from_irq(u32::MAX);
        }
        if broken {
            REQUEST_GATES[device_index].wedged.store(true, Ordering::Release);
            REQUEST_GATES[device_index].write_ranges.wake_all_from_irq();
            REQUEST_GATES[device_index].write_chains.wake_all_from_irq();
            REQUEST_GATES[device_index].waiters.try_notify_from_irq(u32::MAX);
        }
        fence(Ordering::SeqCst);
        if !queue.drain_pending.load(Ordering::SeqCst) {
            return;
        }
    }
}

/// The owner tags of the slots that have owners, for waking them after a stop.
fn owner_tags(engine: &BlkQueue<MmioRing>, out: &mut [(usize, u32); MAX_CHAINS]) -> usize {
    let mut count = 0;
    for slot in 0..engine.chains() {
        let tag = engine.tag(slot);
        if tag != 0 {
            out[count] = (slot, tag);
            count += 1;
        }
    }
    count
}

/// Stop the device's queue after an abandoned wait: no chain it holds is
/// completed or reused, each waiter is woken, and later callers are refused.
fn stop_device(device_index: usize, guard: BlockMmioRequestGuard<'_>) {
    let mut owners = [(0usize, 0u32); MAX_CHAINS];
    let count = with_engine(device_index, |engine| {
        engine.stop();
        owner_tags(engine, &mut owners)
    })
    .unwrap_or(0);
    for &(slot, tag) in &owners[..count] {
        COMPLETIONS[device_index].slots[slot].completion.complete(tag);
    }
    guard.wedge();
}

/// Give every slot its own contiguous run before exposing the queue.
fn pooled_storage(
    device_index: usize,
    chains: usize,
    mut bytes: usize,
    out: &mut [ChainStorage; MAX_CHAINS],
) -> Option<usize> {
    use crate::memory::dma::{self, DmaBuffer, Limit};
    let header = dma::bus_of(unsafe { &raw const REQ_HEADERS[device_index] } as u64);
    let status = dma::bus_of(unsafe { &raw const STATUS_BUFS[device_index] } as u64);
    loop {
        let mut buffers: [Option<DmaBuffer>; MAX_CHAINS] = [const { None }; MAX_CHAINS];
        let mut allocated = 0;
        for slot in &mut buffers[..chains] {
            let Some(buffer) = dma::alloc(bytes, Limit::Any) else { break };
            *slot = Some(buffer);
            allocated += 1;
        }
        if allocated == chains {
            for (index, buffer) in buffers.into_iter().flatten().enumerate() {
                let addr = buffer.phys();
                buffer.leak();
                let offset = 16 * index as u64;
                out[index] = ChainStorage::contiguous(header + offset, status + offset, addr, bytes);
            }
            return Some(bytes);
        }
        buffers.into_iter().flatten().for_each(DmaBuffer::free);
        if bytes <= DMA_DATA_SIZE {
            return None;
        }
        // A fragmented machine can still make a smaller pool. Retry only
        // allocations for storage that has never been exposed to the device.
        bytes = (bytes / 2 / DMA_DATA_SIZE * DMA_DATA_SIZE).max(DMA_DATA_SIZE);
    }
}

/// Chain storage for a device: its static headers and status bytes, and
/// `frames` data frames per chain allocated one by one. A device that gets no
/// frames runs one chain over its static page.
fn chain_storage(device_index: usize, chains: usize, frames: usize, out: &mut [ChainStorage; MAX_CHAINS]) -> usize {
    use crate::memory::dma::{self, DmaBuffer, Limit};
    let (header_base, status_base, page) = unsafe {
        (
            (&raw const REQ_HEADERS[device_index]) as u64,
            (&raw const STATUS_BUFS[device_index]) as u64,
            (&raw const DATA_BUFS[device_index]) as u64,
        )
    };
    let mut made = 0;
    'chains: for (index, chain) in out.iter_mut().enumerate().take(chains) {
        let mut storage = ChainStorage::EMPTY;
        storage.header = crate::memory::dma::bus_of(header_base + 16 * index as u64);
        storage.status = crate::memory::dma::bus_of(status_base + 16 * index as u64);
        let mut taken: [Option<DmaBuffer>; CHAIN_FRAMES] = [const { None }; CHAIN_FRAMES];
        for count in 0..frames {
            // Descriptor addresses are 64 bits (virtio 1.0, 2.4.5), so a
            // data page may be anywhere. The queue addresses chain memory
            // by physical address, as it does the static header and status.
            match dma::alloc(4096, Limit::Any) {
                Some(allocated) => {
                    storage.frames[count] = allocated.phys();
                    taken[count] = Some(allocated);
                }
                None => {
                    // Chains carry equal bytes: a short one is
                    // given back rather than shrinking the others.
                    taken.into_iter().flatten().for_each(DmaBuffer::free);
                    break 'chains;
                }
            }
        }
        taken.into_iter().flatten().for_each(|page| { page.leak(); });
        storage.frame_count = frames;
        *chain = storage;
        made += 1;
    }
    if made == 0 {
        crate::serial_println!(
            "[virtio-blk] Device {} has no data frames; requests stay one page",
            device_index
        );
        let mut storage = ChainStorage::EMPTY;
        storage.header = crate::memory::dma::bus_of(header_base);
        storage.status = crate::memory::dma::bus_of(status_base);
        storage.frames[0] = crate::memory::dma::bus_of(page);
        storage.frame_count = 1;
        out[0] = storage;
        made = 1;
    }
    made
}

/// Number of initialized block devices
static DEVICE_COUNT: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

/// Return true when at least one VirtIO MMIO block device initialized.
pub fn is_initialized() -> bool {
    DEVICE_COUNT.load(core::sync::atomic::Ordering::Acquire) > 0
}

/// Initialize all VirtIO block devices
pub fn init() -> Result<(), &'static str> {
    crate::serial_println!("[virtio-blk] Searching for block devices...");

    let mut found = 0usize;
    // Each disk gets the same share for its writes, whatever its slot.
    let ram = crate::memory::frame_allocator::memory_stats().total_bytes as usize;
    let disks = (0..VIRTIO_MMIO_COUNT)
        .filter_map(|i| VirtioMmioDevice::probe(VIRTIO_MMIO_BASE + (i as u64) * VIRTIO_MMIO_SIZE))
        .filter(|device| device.device_id() == device_id::BLOCK)
        .count()
        .min(MAX_BLOCK_DEVICES);
    let budget = (ram / 256).min(ram / 128 / disks.max(1));

    // Find block devices in MMIO space
    for i in 0..VIRTIO_MMIO_COUNT {
        if found >= MAX_BLOCK_DEVICES {
            break;
        }
        let base = VIRTIO_MMIO_BASE + (i as u64) * VIRTIO_MMIO_SIZE;
        if let Some(device) = VirtioMmioDevice::probe(base) {
            if device.device_id() == device_id::BLOCK {
                crate::serial_println!("[virtio-blk] Found block device {} at {:#x}", found, base);
                init_device(device, found, i, budget)?;
                found += 1;
                DEVICE_COUNT.store(found, core::sync::atomic::Ordering::Release);
                crate::drivers::device_class::storage_initialized("virtio-blk", found);
            }
        }
    }

    DEVICE_COUNT.store(found, core::sync::atomic::Ordering::Release);

    if found == 0 {
        Err("No VirtIO block device found")
    } else {
        crate::serial_println!("[virtio-blk] Initialized {} block device(s)", found);
        Ok(())
    }
}

fn init_device(
    mut device: VirtioMmioDevice,
    device_index: usize,
    slot: usize,
    pool_budget: usize,
) -> Result<(), &'static str> {
    let version = device.version();
    crate::serial_println!("[virtio-blk] Device {} version: {}", device_index, version);

    // For v1 (legacy), we must set guest page size BEFORE init
    if version == 1 {
        device.set_guest_page_size(4096);
    }

    // Let cached devices batch writes between filesystem durability barriers.
    // Without FLUSH negotiation, even each 512-byte bitmap write is durable.
    let mut requested = features::RO | features::FLUSH | blk_config::SIZE_MAX | blk_config::SEG_MAX
        | blk_config::BLK_SIZE | blk_config::TOPOLOGY;
    if version != 1 {
        requested |= blk_config::VERSION_1;
    }
    device.init(requested)?;

    let device_features = device.device_features() & requested;
    if device_features & features::RO != 0 {
        crate::serial_println!("[virtio-blk] Device {} is read-only", device_index);
    }

    let config = blk_config::read_config(
        device_features,
        || (version != 1).then(|| device.config_generation()),
        |offset| device.read_config_u8(offset),
        |offset| device.read_config_u16(offset),
        |offset| device.read_config_u32(offset),
    )?;
    let capacity = config.capacity;
    let block_bytes = blk_config::block_bytes(config.block_hint)?;
    let topology = Topology::in_blocks(
        config.block_hint, config.physical_exp, config.alignment_offset, config.min_io_blocks, config.opt_io_blocks,
    );
    let limits = config.limits;
    crate::serial_println!("[virtio-blk] Device {} config: {:?}", device_index, config);

    // Set up the request queue (queue 0)
    device.select_queue(0);
    let queue_num_max = device.get_queue_num_max();
    crate::serial_println!(
        "[virtio-blk] Device {} queue max size: {}",
        device_index,
        queue_num_max
    );

    if queue_num_max == 0 {
        return Err("Device reports queue size 0");
    }

    let queue_size = split_queue_size(queue_num_max, QUEUE_SIZE_LIMIT);
    device.set_queue_num(u32::from(queue_size));
    let layout = split_layout(queue_size, 4096);

    let queue_mem = unsafe { &raw mut QUEUE_MEM[device_index] } as *mut u8;
    let queue_phys = crate::memory::dma::bus_of(queue_mem as u64);
    unsafe { core::ptr::write_bytes(queue_mem, 0, QUEUE_BYTES) };

    if version == 1 {
        // VirtIO MMIO v1 (legacy) queue setup
        crate::serial_println!(
            "[virtio-blk] Device {} using v1 (legacy) queue setup at PFN {:#x}",
            device_index,
            queue_phys / 4096
        );

        device.set_queue_align(4096);
        device.set_queue_pfn(crate::memory::dma::queue_page_number(queue_phys)?);
    } else {
        // VirtIO MMIO v2 (modern) queue setup
        let desc_addr = queue_phys;
        let avail_addr = queue_phys + layout.avail as u64;
        let used_addr = queue_phys + layout.used as u64;

        crate::serial_println!(
            "[virtio-blk] Device {} using v2 queue setup: desc={:#x} avail={:#x} used={:#x}",
            device_index,
            desc_addr,
            avail_addr,
            used_addr
        );

        device.set_queue_desc(desc_addr);
        device.set_queue_avail(avail_addr);
        device.set_queue_used(used_addr);
        device.set_queue_ready(true);
    }

    let mut storage = [ChainStorage::EMPTY; MAX_CHAINS];
    let pool = (device_features & features::RO == 0)
        .then(|| limits.pool_plan(queue_size, pool_budget))
        .flatten()
        .and_then(|(chains, bytes)| {
            pooled_storage(device_index, chains, bytes, &mut storage).map(|bytes| (chains, bytes))
        });
    let (made, write_window_bytes) = match pool {
        Some((chains, bytes)) => (chains, chains * bytes),
        None => {
            let (chains, frames) = limits
                .chain_plan(queue_size, CHAIN_FRAMES, FALLBACK_BYTES / DMA_DATA_SIZE)
                .ok_or("VirtIO block queue too small for one request")?;
            (chain_storage(device_index, chains, frames, &mut storage), 0)
        }
    };
    let ring = MmioRing { base: queue_mem, avail: layout.avail, used: layout.used };
    let engine = BlkQueue::new(ring, queue_size, limits, &storage[..made])
        .map_err(|_| "VirtIO block chain storage does not fit the queue")?;
    let chain_bytes = blk_config::chain_blocks(engine.chain_bytes(), block_bytes)?;
    crate::arch_without_interrupts(|| *QUEUES[device_index].engine.lock() = Some(engine));

    // Mark device as ready
    device.driver_ok();

    // Store device state
    unsafe {
        let ptr = &raw mut BLOCK_DEVICES;
        (*ptr)[device_index] = Some(BlockDeviceState {
            device,
            capacity,
            block_bytes,
            topology,
            device_features,
            slot,
            chain_bytes,
            write_window_bytes,
        });
    }

    let irq = VIRTIO_IRQ_BASE + slot as u32;
    gic::Gicv2::enable_irq(irq as u8);
    // The device's completion source: its interrupt, routed and unmasked.
    crate::task::park::attach_completion_source(
        crate::task::park::BlockSource::VirtioBlkMmio,
        device_index as u32,
        true,
    );
    crate::serial_println!(
        "[virtio-blk] Block MMIO IRQ {} enabled for device {}: queue {} with {} chains of {} KiB",
        irq,
        device_index,
        queue_size,
        made,
        chain_bytes / 1024
    );

    crate::serial_println!(
        "[virtio-blk] Block device {} initialized successfully",
        device_index
    );
    Ok(())
}

fn block_device_state(device_index: usize) -> Result<&'static BlockDeviceState, &'static str> {
    if device_index >= MAX_BLOCK_DEVICES {
        return Err("Invalid device index");
    }

    unsafe {
        let ptr = &raw const BLOCK_DEVICES;
        (*ptr)[device_index]
            .as_ref()
            .ok_or("Block device not initialized")
    }
}

/// Whether something will complete the admitted caller's commands (design
/// §6). Early boot polls the slot's completion, which the device interrupt
/// sets, so that CPU must take interrupts; a sleeping caller needs the
/// device's interrupt armed. A device that is not ready refuses the request
/// rather than polling.
fn completion_ready(device_index: usize, io: IoContext) -> bool {
    use crate::task::park::{completion_source_ready, BlockSource};
    match io {
        IoContext::EarlyBoot => Aarch64Cpu::interrupts_enabled(),
        IoContext::Sleepable => completion_source_ready(BlockSource::VirtioBlkMmio, device_index as u32),
    }
}

const COMPLETION_NOT_READY_ERROR: &str = "Block MMIO IRQ completion not armed";

/// Snapshot on the failing path. Without admission these are concurrent
/// samples of whatever requests the device holds.
fn read_failure(
    device_index: usize,
    state: Option<&BlockDeviceState>,
    sector: u64,
    bytes: usize,
    reason: &'static str,
    stage: &'static str,
) -> VirtioReadFailure {
    read_failure_at(device_index, state, None, sector, bytes, reason, stage)
}

fn read_failure_at(
    device_index: usize,
    state: Option<&BlockDeviceState>,
    slot: Option<usize>,
    sector: u64,
    bytes: usize,
    reason: &'static str,
    stage: &'static str,
) -> VirtioReadFailure {
    let gate = REQUEST_GATES.get(device_index);
    let entry = COMPLETIONS.get(device_index).zip(slot).map(|(c, s)| &c.slots[s]);
    let (last_used, head) = match state {
        Some(_) => with_engine(device_index, |engine| {
            (u32::from(engine.last_used()), slot.and_then(|s| engine.slot_head(s)))
        })
        .unwrap_or((0, None)),
        None => (0, None),
    };
    VirtioReadFailure {
        reason, stage, device: device_index, sector, bytes,
        thread: crate::task::scheduler::current_thread_id(),
        context_count: crate::per_cpu_aarch64::context_count(),
        kill_custody: crate::per_cpu_aarch64::current_thread().map(|thread|
            thread.kill_custody.load(Ordering::Acquire)),
        in_irq_context: crate::per_cpu_aarch64::in_irq_context(),
        interrupts_enabled: Aarch64Cpu::interrupts_enabled(),
        timer_ready: crate::arch_impl::aarch64::timer_interrupt::is_initialized(),
        gate_locked: gate.is_some_and(|gate| gate.is_busy()),
        gate_wedged: gate.is_some_and(|gate| gate.wedged.load(Ordering::Acquire)),
        pending_token: match (state, slot) {
            (Some(_), Some(slot)) => with_engine(device_index, |engine| engine.tag(slot)).unwrap_or(0),
            _ => 0,
        },
        completed_token: entry.map_or(0, |e| e.completion.completed_token()),
        waiter_thread: entry.map_or(0, |e| e.completion.waiter_tid()),
        completed_desc: head.map_or(NO_COMPLETED_DESC, u32::from),
        completed_status: NO_COMPLETED_STATUS,
        last_used_idx: last_used,
        used_idx: state
            .and_then(|_| with_engine(device_index, |engine| u32::from(engine.device_used_idx())))
            .unwrap_or(0),
        device_status: state.map_or(u32::MAX, |state| unsafe {
            crate::arch_impl::aarch64::mmio::read32((block_mmio_virt_base(state) + 0x70) as *const u32)
        }),
    }
}

/// Why a transfer failed, with the chain slot it concerned.
struct TransferFailure {
    reason: &'static str,
    stage: &'static str,
    slot: Option<usize>,
    sector: u64,
}

fn request_error_reason(error: RequestError) -> (&'static str, &'static str) {
    match error {
        RequestError::Media => ("Block MMIO request failed", "finish-status"),
        RequestError::Unsupported => ("Block MMIO request unsupported by the device", "finish-status"),
        RequestError::InvalidStatus(_) => ("Block MMIO request completed without a valid status", "finish-status"),
        RequestError::UsedLength(_) => ("Block MMIO request completed with the wrong used length", "finish-length"),
        RequestError::Lost => (BLOCK_MMIO_WEDGED_ERROR, "finish-lost"),
        RequestError::Pending | RequestError::NotIssued => ("Block MMIO request woke without completion", "take-completion"),
    }
}

/// The data a transfer moves: a read's destination or a write's source.
enum Data<'a> {
    Read(&'a mut [u8]),
    Write(&'a [u8]),
    Flush,
    /// What the device calls itself.
    Name(&'a mut [u8; NAME_BYTES]),
}

/// One synchronous request of any length: whole chains, a bounded window of
/// them on the device at once. The caller holds
/// admission for the whole range. Each chain issued is waited for, even
/// after another has failed, so no chain outlives the call; the first failure
/// is returned. A wait that has to be abandoned stops the device instead.
fn transfer(
    device_index: usize,
    state: &BlockDeviceState,
    guard: BlockMmioRequestGuard<'_>,
    start_sector: u64,
    mut data: Data<'_>,
) -> Result<(), TransferFailure> {
    let (kind, total) = match &data {
        Data::Read(buffer) => (request_type::IN, buffer.len()),
        Data::Write(buffer) => (request_type::OUT, buffer.len()),
        Data::Flush => (request_type::FLUSH, 0),
        Data::Name(buffer) => (request_type::GET_ID, buffer.len()),
    };
    let completions = &COMPLETIONS[device_index];
    let chunk = if kind == request_type::IN { state.chain_bytes.min(READ_CHAIN_BYTES) } else { state.chain_bytes };
    let pooled = kind == request_type::OUT && state.write_window_bytes != 0;
    // The boot thread's bounded polling keeps one request on the device.
    let window = if guard.io == IoContext::Sleepable { MAX_CHAINS } else { 1 };
    let chunks = if total == 0 { 1 } else { total.div_ceil(chunk) };
    // (slot, token, chunk index), oldest first.
    let mut in_flight = [(0usize, 0u32, 0usize); MAX_CHAINS];
    let (mut head, mut count) = (0usize, 0usize);
    let mut next = 0usize;
    let mut failure: Option<TransferFailure> = None;

    loop {
        // Publish the first pooled chain early. The rest share a notify.
        let mut staged = false;
        while failure.is_none() && next < chunks && count < window {
            let offset = next * chunk;
            let len = (total - offset).min(chunk);
            let sector = start_sector + (offset / SECTOR_SIZE) as u64;
            let write = match &data {
                Data::Write(buffer) => Some(&buffer[offset..offset + len]),
                _ => None,
            };
            let reserved = with_engine(device_index, |engine| {
                if engine.is_stopped() {
                    return Err(Some(SubmitError::Stopped));
                }
                let token = completions.next_completion_token();
                let slot = engine.reserve_in_turn(token, guard.place, count == 0).ok_or(None)?;
                completions.slots[slot].completion.reset();
                if pooled {
                    if let Some(addr) = engine.reserved_write_buffer(slot, len) {
                        return Ok((slot, token, Some(addr)));
                    }
                }
                match engine.submit(&mut DirectMap, slot, kind, sector, write, len) {
                    Ok(_) => Ok((slot, token, None)),
                    Err(error) => {
                        engine.unreserve(slot);
                        Err(Some(error))
                    }
                }
            });
            let submitted = match reserved {
                Some(Ok((slot, token, Some(addr)))) => {
                    // This slot stays reserved throughout the copy, even if
                    // another caller stops the queue. No engine lock or IRQ
                    // mask is needed to access its private storage.
                    DirectMap.write_bytes(addr, write.expect("pooled write bytes"));
                    with_engine(device_index, |engine| {
                        match engine.submit_copied_write(&mut DirectMap, slot, sector, len) {
                            Ok(_) => Ok((slot, token)),
                            Err(error) => {
                                engine.unreserve(slot);
                                Err(Some(error))
                            }
                        }
                    })
                }
                other => other.map(|r| r.map(|(slot, token, _)| (slot, token))),
            };
            match submitted {
                Some(Ok((slot, token))) => {
                    in_flight[(head + count) % MAX_CHAINS] = (slot, token, next);
                    count += 1;
                    next += 1;
                    staged = true;
                    // Start each pooled window while there is still CPU
                    // copying to do, then batch the remaining notifications.
                    if pooled && count == 1 {
                        if with_engine(device_index, |engine| engine.publish()) == Some(true) {
                            state.device.notify_queue(0);
                        }
                        staged = false;
                    }
                }
                Some(Err(None)) if count > 0 => break,
                Some(Err(None)) => {
                    // Each slot belongs to another caller: wait for one.
                    if let Err(reason) = wait_in_line(device_index, &guard, next != 0) {
                        failure = Some(TransferFailure { reason, stage: "slot-wait", slot: None, sector });
                    }
                }
                Some(Err(Some(SubmitError::Stopped))) | None => {
                    failure = Some(TransferFailure { reason: BLOCK_MMIO_WEDGED_ERROR, stage: "gate-wedged", slot: None, sector });
                }
                Some(Err(Some(_))) => {
                    REQUEST_GATES[device_index].slot_freed();
                    failure = Some(TransferFailure { reason: "Block MMIO request does not fit its chain", stage: "submit", slot: None, sector });
                }
            }
        }
        if staged && with_engine(device_index, |engine| engine.publish()) == Some(true) {
            state.device.notify_queue(0);
        }
        if count == 0 {
            break;
        }

        let (slot, token, index) = in_flight[head];
        let sector = start_sector + (index * chunk / SECTOR_SIZE) as u64;
        if let Err(reason) = completions.slots[slot].wait_for_completion(token, state, kind, guard.io) {
            stop_device(device_index, guard);
            return Err(TransferFailure { reason, stage: "wait-completion", slot: Some(slot), sector });
        }
        head = (head + 1) % MAX_CHAINS;
        count -= 1;
        let offset = index * chunk;
        let len = (total - offset).min(chunk);
        let result = with_engine(device_index, |engine| {
            let out = match &mut data {
                Data::Read(buffer) => Some(&mut buffer[offset..offset + len]),
                Data::Name(buffer) => Some(&mut buffer[..]),
                _ => None,
            };
            engine.finish(&mut DirectMap, slot, out)
        });
        match result {
            Some(Ok(())) => {}
            Some(Err(RequestError::Lost)) | None => {
                // Another caller stopped the queue; the chain stays owned.
                failure.get_or_insert(TransferFailure { reason: BLOCK_MMIO_WEDGED_ERROR, stage: "finish-lost", slot: Some(slot), sector });
                continue;
            }
            Some(Err(error)) => {
                let (reason, stage) = request_error_reason(error);
                failure.get_or_insert(TransferFailure { reason, stage, slot: Some(slot), sector });
            }
        }
        REQUEST_GATES[device_index].slot_freed();
    }
    drop(guard);
    match failure {
        Some(failure) => Err(failure),
        None => Ok(()),
    }
}

/// Wait until a chain slot is free for the request with this place, as
/// admission waits for a range. One that gives up leaves its place.
fn wait_in_line(device_index: usize, request: &BlockMmioRequestGuard<'_>, submitted: bool) -> Result<(), &'static str> {
    let waited = wait_for_slot(device_index, request, submitted);
    if waited.is_err() {
        with_engine(device_index, |engine| engine.leave_line(&request.place));
        REQUEST_GATES[device_index].slot_freed();
    }
    waited
}

/// `wait_in_line`'s sleep. Early boot, with one request on the device at a
/// time, never waits.
fn wait_for_slot(device_index: usize, request: &BlockMmioRequestGuard<'_>, submitted: bool) -> Result<(), &'static str> {
    use crate::task::park::{self, WaitEnd, WaitMode};
    let gate = &REQUEST_GATES[device_index];
    let free = || with_engine(device_index, |engine| engine.may_reserve(&request.place) || engine.is_stopped()).unwrap_or(true);
    if free() {
        return Ok(());
    }
    if request.io != IoContext::Sleepable {
        return Err(EARLY_BOOT_BUSY_ERROR);
    }
    if request.place.asks.kind != request_type::IN {
        if !gate.write_chains.wait(Some(&request.custody), free) {
            return Err(PUBLICATION_REFUSED_ERROR);
        }
        return Ok(());
    }
    loop {
        match park::wait(&gate.waiters, free, None, WaitMode::Uninterruptible) {
            // Once a prefix completed, retry the remaining reads if
            // their waiter could not be allocated.
            Ok(WaitEnd::NoMemory) if submitted => park::retry_pause(),
            // `submitted` is false, so this read is still pre-issue: a memory refusal.
            Ok(WaitEnd::NoMemory) => return Err(WAITER_NO_MEMORY),
            Ok(WaitEnd::Killed) => return Err(PUBLICATION_REFUSED_ERROR),
            Ok(_) => return Ok(()),
            Err(_) => return Err(NOT_SLEEPABLE_ERROR),
        }
    }
}

fn admission_stage(reason: &'static str) -> &'static str {
    match reason {
        NOT_SLEEPABLE_ERROR => "gate-not-sleepable",
        EARLY_BOOT_BUSY_ERROR => "gate-early-boot-busy",
        PUBLICATION_REFUSED_ERROR => "gate-publish-refused",
        WAITER_NO_MEMORY => "gate-waiter-no-memory",
        "Block MMIO request gate refused a kill-claimed thread" => "gate-kill-claimed",
        _ => "gate-wedged",
    }
}

/// Read a sector from the block device at given device_index, whatever the
/// size of its blocks.
pub fn read_sector(
    device_index: usize,
    sector: u64,
    buffer: &mut [u8; SECTOR_SIZE],
) -> Result<(), &'static str> {
    let block_bytes = block_device_state(device_index)?.block_bytes;
    blk_config::read_sector(sector, block_bytes, buffer, |start, block| read_sectors(device_index, start, block))
        .map_err(|failure| failure.reason)
}

/// Read consecutive sectors into `buffer`, whole blocks of the disk, in a
/// window of chains.
pub fn read_sectors(
    device_index: usize,
    start_sector: u64,
    buffer: &mut [u8],
) -> Result<(), VirtioReadFailure> {
    let state = block_device_state(device_index).map_err(|reason|
        read_failure(device_index, None, start_sector, buffer.len(), reason, "device-state"))?;
    let end = blk_config::transfer_end(start_sector, buffer.len(), state.block_bytes, state.capacity)
        .map_err(|reason| read_failure(device_index, Some(state), start_sector, buffer.len(), reason, "read-range"))?;
    let bytes = buffer.len();
    #[cfg(all(target_arch = "aarch64", feature = "profile"))]
    let _profile_io = crate::profile::BlockScope::enter(crate::profile::BLOCK_READ, bytes);
    let place = pin!(Place::new(Request { start: start_sector, end, kind: request_type::IN }));
    let guard = REQUEST_GATES[device_index].admit(place.as_ref()).map_err(|reason|
        read_failure(device_index, Some(state), start_sector, bytes, reason, admission_stage(reason)))?;
    if !completion_ready(device_index, guard.io) {
        return Err(read_failure(device_index, Some(state), start_sector, bytes,
            COMPLETION_NOT_READY_ERROR, "irq-unavailable"));
    }
    transfer(device_index, state, guard, start_sector, Data::Read(buffer)).map_err(|failure|
        read_failure_at(device_index, Some(state), failure.slot, failure.sector, bytes, failure.reason, failure.stage))
}

/// Write a sector to the block device at given device_index, whose blocks are
/// sectors.
pub fn write_sector(
    device_index: usize,
    sector: u64,
    buffer: &[u8; SECTOR_SIZE],
) -> Result<(), &'static str> {
    write_sectors(device_index, sector, buffer)
}

pub fn max_single_write_bytes(device_index: usize) -> usize {
    block_device_state(device_index).map_or(0, |state| state.chain_bytes)
}

pub fn max_write_window_bytes(device_index: usize) -> usize {
    block_device_state(device_index).map_or(0, |state| state.write_window_bytes)
}

/// Write consecutive sectors from `buffer`, whole blocks of the disk, in a
/// window of chains. The first failed chain fails the call once
/// each chain issued has returned; a flush waits for them.
pub fn write_sectors(
    device_index: usize,
    start_sector: u64,
    buffer: &[u8],
) -> Result<(), &'static str> {
    let state = block_device_state(device_index)?;
    if state.device_features & features::RO != 0 { return Err("Read-only filesystem"); }
    let end = blk_config::transfer_end(start_sector, buffer.len(), state.block_bytes, state.capacity)?;
    #[cfg(all(target_arch = "aarch64", feature = "profile"))]
    let _profile_io = crate::profile::BlockScope::enter(crate::profile::BLOCK_WRITE, buffer.len());
    let place = pin!(Place::new(Request { start: start_sector, end, kind: request_type::OUT }));
    let guard = REQUEST_GATES[device_index].admit(place.as_ref())?;
    if !completion_ready(device_index, guard.io) {
        return Err(COMPLETION_NOT_READY_ERROR);
    }
    transfer(device_index, state, guard, start_sector, Data::Write(buffer)).map_err(|failure| failure.reason)
}

/// Room for each device's started and not yet finished writes (DEV-312(3)).
/// A device admits at most half of its own chains (`start_write`), so other
/// callers keep slots: a thread that has started writes may need a chain for
/// a synchronous write before it finishes them, and a device can have fewer
/// than `MAX_CHAINS` chains.
const STARTED_WRITES: usize = MAX_CHAINS / 2;
/// Marks a started write's completion token, so the interrupt's drain wakes
/// the requests that may wait for its range.
const STARTED_WRITE_TOKEN: u32 = 1 << 31;

/// A write `start_write` started: its chain slot and admitted range. The
/// range entry is empty before the chain is submitted and once released, by
/// whichever thread first saw the chain back.
#[derive(Clone, Copy)]
struct StartedWrite {
    slot: usize,
    entry: Option<usize>,
}

/// Each device's started writes, locked with interrupts masked. A record's
/// slot and range change only under the device's engine lock as well
/// (`with_engine`), which orders them with the slot's state.
static STARTED: [spin::Mutex<[Option<StartedWrite>; STARTED_WRITES]>; MAX_BLOCK_DEVICES] =
    [const { spin::Mutex::new([None; STARTED_WRITES]) }; MAX_BLOCK_DEVICES];

/// Release the admitted range of each started write whose chain the device
/// has returned. Called by any thread before it tries an admission, so a
/// flush or an overlapping request waits for the device, not for the
/// thread that started the write.
fn release_returned_writes(device_index: usize) {
    let mut released = [0usize; STARTED_WRITES];
    let mut count = 0;
    with_engine(device_index, |engine| {
        for started in STARTED[device_index].lock().iter_mut().flatten() {
            if started.entry.is_some() && engine.is_returned(started.slot) {
                released[count] = started.entry.take().unwrap_or_default();
                count += 1;
            }
        }
    });
    for &entry in &released[..count] {
        REQUEST_GATES[device_index].release_from_check(entry);
    }
}

/// Start writing `buffer`, whole blocks of at most one chain, at
/// `start_sector`, and return once the chain is on the device (virtio 1.2
/// 5.2.6: several requests outstanding, completed in the device's order).
/// The bytes are copied into the chain's DMA storage before the call
/// returns. Returns the write's ticket for `finish_write`, or no ticket when
/// the write was made synchronously instead (a caller that cannot sleep, or
/// no free started-write record).
pub fn start_write(
    device_index: usize,
    start_sector: u64,
    buffer: &[u8],
) -> Result<Option<crate::block::WriteTicket>, &'static str> {
    let state = block_device_state(device_index)?;
    if state.device_features & features::RO != 0 { return Err("Read-only filesystem"); }
    if buffer.len() > state.chain_bytes {
        return Err("Started write must be at most one chain");
    }
    let end = blk_config::transfer_end(start_sector, buffer.len(), state.block_bytes, state.capacity)?;
    // A record first: it bounds the chains this path holds to half of the
    // device's chains.
    let limit = with_engine(device_index, |engine| engine.chains() / 2).unwrap_or(0);
    let record = crate::arch_without_interrupts(|| {
        let mut table = STARTED[device_index].lock();
        if table.iter().flatten().count() >= limit { return None; }
        let free = table.iter().position(Option::is_none)?;
        table[free] = Some(StartedWrite { slot: usize::MAX, entry: None });
        Some(free)
    });
    let Some(record) = record else {
        return write_sectors(device_index, start_sector, buffer).map(|()| None);
    };
    let unrecord = || crate::arch_without_interrupts(|| STARTED[device_index].lock()[record] = None);
    let place = pin!(Place::new(Request { start: start_sector, end, kind: request_type::OUT }));
    let mut guard = match REQUEST_GATES[device_index].admit(place.as_ref()) {
        Ok(guard) => guard,
        Err(reason) => {
            unrecord();
            return Err(reason);
        }
    };
    if guard.io != IoContext::Sleepable || !completion_ready(device_index, guard.io) {
        drop(guard);
        unrecord();
        return write_sectors(device_index, start_sector, buffer).map(|()| None);
    }
    #[cfg(all(target_arch = "aarch64", feature = "profile"))]
    let _profile_io = crate::profile::BlockScope::enter(crate::profile::BLOCK_WRITE, buffer.len());
    let completions = &COMPLETIONS[device_index];
    let pooled = state.write_window_bytes != 0;
    let len = buffer.len();
    let (slot, token, copied) = loop {
        let token = completions.next_completion_token() | STARTED_WRITE_TOKEN;
        let reserved = with_engine(device_index, |engine| {
            if engine.is_stopped() {
                return Err(Some(SubmitError::Stopped));
            }
            let slot = engine.reserve_in_turn(token, guard.place, true).ok_or(None)?;
            completions.slots[slot].completion.reset();
            let addr = if pooled { engine.reserved_write_buffer(slot, len) } else { None };
            Ok((slot, addr))
        });
        match reserved {
            Some(Ok((slot, addr))) => {
                // The slot stays reserved through the copy (as `transfer`).
                if let Some(addr) = addr {
                    DirectMap.write_bytes(addr, buffer);
                }
                break (slot, token, addr.is_some());
            }
            Some(Err(None)) => {
                // Each slot belongs to another caller: wait for one.
                if let Err(reason) = wait_in_line(device_index, &guard, false) {
                    drop(guard);
                    unrecord();
                    return Err(reason);
                }
            }
            Some(Err(Some(_))) | None => {
                drop(guard);
                unrecord();
                return Err(BLOCK_MMIO_WEDGED_ERROR);
            }
        }
    };
    let submitted = with_engine(device_index, |engine| {
        let submitted = if copied {
            engine.submit_copied_write(&mut DirectMap, slot, start_sector, len)
        } else {
            engine.submit(&mut DirectMap, slot, request_type::OUT, start_sector, Some(buffer), len)
        };
        match submitted {
            Ok(_) => {
                // Transfer the range under the engine lock before publishing.
                // The first observer of the returned chain takes the entry.
                STARTED[device_index].lock()[record] = Some(StartedWrite { slot, entry: Some(guard.entry) });
                guard.release_on_drop = false;
                Ok(engine.publish())
            }
            Err(error) => {
                engine.unreserve(slot);
                Err(error)
            }
        }
    });
    match submitted {
        Some(Ok(notify)) => {
            drop(guard);
            if notify {
                state.device.notify_queue(0);
            }
            Ok(Some(crate::block::WriteTicket { slot, token: u64::from(token), record, bytes: buffer.len() }))
        }
        failed => {
            drop(guard);
            unrecord();
            REQUEST_GATES[device_index].slot_freed();
            match failed {
                Some(Err(SubmitError::Stopped)) | None => Err(BLOCK_MMIO_WEDGED_ERROR),
                _ => Err("Block MMIO request does not fit its chain"),
            }
        }
    }
}

/// Wait for a write `start_write` started, give back its chain slot and,
/// unless another thread already did, its range; the write's result. Only a
/// chain the device returned gives them back: one lost to a stop keeps both,
/// with the device wedged.
pub fn finish_write(device_index: usize, ticket: crate::block::WriteTicket) -> Result<(), &'static str> {
    let state = block_device_state(device_index)?;
    let crate::block::WriteTicket { slot, token, record, .. } = ticket;
    let completions = &COMPLETIONS[device_index];
    let gate = &REQUEST_GATES[device_index];
    let waited = completions.slots.get(slot).ok_or("Invalid started write")?
        .wait_for_completion(token as u32, state, request_type::OUT, IoContext::Sleepable);
    if waited.is_err() {
        // As `stop_device`: quarantine chains still on the device and
        // refuse later callers. A chain already drained can still be retired.
        let mut owners = [(0usize, 0u32); MAX_CHAINS];
        let count = with_engine(device_index, |engine| {
            engine.stop();
            owner_tags(engine, &mut owners)
        })
        .unwrap_or(0);
        gate.wedged.store(true, Ordering::Release);
        for &(slot, tag) in &owners[..count] {
            completions.slots[slot].completion.complete(tag);
        }
        gate.write_ranges.wake_all();
        gate.write_chains.wake_all();
        gate.waiters.notify_all();
    }
    let retired = with_engine(device_index, |engine| {
        // A stop can wake the owner of a lost chain. Only a used-ring
        // receipt lets us give back the slot and take its range entry.
        if !engine.is_returned(slot) {
            return None;
        }
        let result = engine.finish(&mut DirectMap, slot, None);
        let entry = STARTED[device_index].lock()[record].take().and_then(|started| started.entry);
        Some((result, entry))
    }).flatten();
    let Some((result, entry)) = retired else {
        waited?;
        return Err(BLOCK_MMIO_WEDGED_ERROR);
    };
    if let Some(entry) = entry {
        gate.release(entry);
    }
    gate.slot_freed();
    waited?;
    result.map_err(|error| request_error_reason(error).0)
}

/// Persist prior writes before reporting a filesystem durability barrier.
/// Devices without FLUSH remain in writethrough mode. The flush waits for the
/// writes that came before it; reads and later writes go on beside it.
pub fn flush(device_index: usize) -> Result<(), &'static str> {
    let state = block_device_state(device_index)?;
    if state.device_features & features::RO != 0 || state.device_features & features::FLUSH == 0 {
        return Ok(());
    }
    #[cfg(all(target_arch = "aarch64", feature = "profile"))]
    let _profile_io = crate::profile::BlockScope::enter(crate::profile::BLOCK_FLUSH, 0);
    let place = pin!(Place::new(Request::FLUSH));
    let guard = REQUEST_GATES[device_index].admit(place.as_ref())?;
    if !completion_ready(device_index, guard.io) {
        return Err(COMPLETION_NOT_READY_ERROR);
    }
    transfer(device_index, state, guard, 0, Data::Flush).map_err(|failure| failure.reason)
}

/// What the disk says of itself. It is asked for its serial number once. It does not say
/// whether it turns.
pub fn about(device_index: usize) -> Option<About> {
    static ABOUT: [spin::Once<About>; MAX_BLOCK_DEVICES] = [const { spin::Once::new() }; MAX_BLOCK_DEVICES];
    let state = block_device_state(device_index).ok()?;
    let about = ABOUT[device_index].get().copied();
    about.or_else(|| {
        let place = pin!(Place::new(Request::NAME));
        let mut name = [0; NAME_BYTES];
        let asked = REQUEST_GATES[device_index].admit(place.as_ref()).ok().filter(|guard| completion_ready(device_index, guard.io));
        let answered = asked.map(|guard| transfer(device_index, state, guard, 0, Data::Name(&mut name)).is_ok());
        let about = About::new(Bus::Virtio, None, b"", b"", if answered == Some(true) { &name } else { b"" });
        // A device without a name refuses, for good.
        Some(if answered.is_some() { *ABOUT[device_index].call_once(|| about) } else { about })
    })
}

/// Return the GIC SPI assigned to a VirtIO MMIO block device.
pub fn get_irq(device_index: usize) -> Option<u32> {
    if device_index >= MAX_BLOCK_DEVICES {
        return None;
    }

    unsafe {
        let ptr = &raw const BLOCK_DEVICES;
        (*ptr)[device_index]
            .as_ref()
            .map(|state| VIRTIO_IRQ_BASE + state.slot as u32)
    }
}

#[inline]
fn block_mmio_virt_base(state: &BlockDeviceState) -> u64 {
    state.device.base()
}

/// The device can no longer complete the requests it was given: it asks for
/// a reset, it has been reset (DRIVER_OK is gone), or it no longer answers
/// (a register that has gone away reads as all ones).
fn device_has_failed(state: &BlockDeviceState) -> bool {
    use super::mmio::status::{DEVICE_NEEDS_RESET, DRIVER_OK};
    // Offset 0x70 is the MMIO transport's Status register.
    let status = unsafe { crate::arch_impl::aarch64::mmio::read32((block_mmio_virt_base(state) + 0x70) as *const u32) };
    status == u32::MAX || status & DRIVER_OK == 0 || status & DEVICE_NEEDS_RESET != 0
}

fn monotonic_now_ns() -> u64 {
    let (seconds, nanos) = crate::time::get_monotonic_time_ns();
    seconds.saturating_mul(1_000_000_000).saturating_add(nanos)
}

/// Report a request the device has not completed yet. One line at most per
/// interval across all devices; it changes nothing about the request.
fn report_slow_request(request: u32, waited_ns: u64) {
    if waited_ns < BLOCK_MMIO_SLOW_REPORT_INTERVAL_NS {
        return;
    }
    let now = monotonic_now_ns();
    let last = LAST_SLOW_REPORT_NS.load(Ordering::Relaxed);
    if last != 0 && now.saturating_sub(last) < BLOCK_MMIO_SLOW_REPORT_INTERVAL_NS {
        return;
    }
    if LAST_SLOW_REPORT_NS
        .compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed)
        .is_ok()
    {
        log::warn!(
            "VirtIO block: request type {} still waiting for the device after {} ms",
            request,
            waited_ns / 1_000_000
        );
        for device_index in 0..device_count() {
            report_queue_state(device_index);
        }
    }
}

/// Failure-only report of one device's queue: whether the device returned
/// chains the driver has not drained, and each slot's state and tokens.
fn report_queue_state(device_index: usize) {
    let Ok(state) = block_device_state(device_index) else {
        return;
    };
    let queue = &QUEUES[device_index];
    let sample = crate::arch_without_interrupts(|| {
        queue.engine.try_lock().map(|mut guard| {
            guard.as_mut().map(|engine| {
                let mut slots = [b' '; MAX_CHAINS];
                let mut tags = [0u32; MAX_CHAINS];
                for (slot, state) in slots.iter_mut().enumerate().take(engine.chains()) {
                    *state = engine.slot_state(slot) as u8;
                    tags[slot] = engine.tag(slot);
                }
                (engine.device_used_idx(), engine.last_used(), engine.published_idx(),
                    engine.outstanding(), engine.free_descriptors(), engine.is_stopped(), slots, tags)
            })
        })
    });
    // As sampled; the drain below then takes what an interrupt left while
    // the sample held the lock.
    let pending = queue.drain_pending.load(Ordering::Acquire);
    drain_after_release(device_index);
    let base = block_mmio_virt_base(state);
    let (interrupt_status, device_status) = unsafe {
        (
            crate::arch_impl::aarch64::mmio::read32((base + 0x60) as *const u32),
            crate::arch_impl::aarch64::mmio::read32((base + 0x70) as *const u32),
        )
    };
    match sample {
        Some(Some((used, last_used, published, outstanding, free, stopped, slots, tags))) => {
            log::warn!(
            "VirtIO block {}: used={} last_used={} published={} outstanding={} free_desc={} stopped={} drain_pending={} isr={:#x} status={:#x} slots={}",
            device_index, used, last_used, published, outstanding, free, stopped, pending,
            interrupt_status, device_status, core::str::from_utf8(&slots).expect("ASCII block slot states")
            );
            for (slot, entry) in COMPLETIONS[device_index].slots.iter().enumerate() {
                if tags[slot] != 0 {
                    log::warn!(
                        "VirtIO block {} slot {}: tag={} done={} waiter={}",
                        device_index, slot, tags[slot], entry.completion.completed_token(), entry.completion.waiter_tid()
                    );
                }
            }
        }
        _ => log::warn!(
            "VirtIO block {}: queue lock busy; drain_pending={} isr={:#x} status={:#x}",
            device_index, pending, interrupt_status, device_status
        ),
    }
}

/// Handle a VirtIO MMIO block interrupt.
///
/// Hard IRQ path: no logging, allocation or unbounded work, and the queue
/// lock is only tried, not waited for.
pub fn handle_interrupt(device_index: usize) {
    let Ok(state) = block_device_state(device_index) else {
        return;
    };

    let base = block_mmio_virt_base(state);
    let interrupt_status = unsafe { crate::arch_impl::aarch64::mmio::read32((base + 0x60) as *const u32) };
    if interrupt_status == 0 {
        return;
    }

    unsafe {
        crate::arch_impl::aarch64::mmio::write32((base + 0x64) as *mut u32, interrupt_status);
    }
    dsb_sy();

    drain_device(device_index);
}

/// Get the number of initialized block devices
pub fn device_count() -> usize {
    DEVICE_COUNT.load(core::sync::atomic::Ordering::Acquire)
}

/// Get the capacity in sectors for a given device
pub fn capacity(device_index: usize) -> Option<u64> {
    if device_index >= MAX_BLOCK_DEVICES {
        return None;
    }
    unsafe {
        let ptr = &raw const BLOCK_DEVICES;
        (*ptr)[device_index].as_ref().map(|s| s.capacity)
    }
}

/// The bytes of a logical block of a given device.
pub fn block_bytes(device_index: usize) -> Option<usize> {
    block_device_state(device_index).ok().map(|state| state.block_bytes)
}

/// What a given device says of its physical blocks.
pub fn topology(device_index: usize) -> Option<Topology> {
    block_device_state(device_index).ok().map(|state| state.topology)
}

/// Check if the block device is read-only
///
/// Returns true if the device has the VIRTIO_BLK_F_RO feature bit set,
/// meaning write operations will fail. Returns None if device not initialized.
pub fn is_readonly(device_index: usize) -> Option<bool> {
    if device_index >= MAX_BLOCK_DEVICES {
        return None;
    }
    unsafe {
        let ptr = &raw const BLOCK_DEVICES;
        (*ptr)[device_index]
            .as_ref()
            .map(|s| s.device_features & features::RO != 0)
    }
}

/// Test the block device by reading sector 0
pub fn test_read() -> Result<(), &'static str> {
    crate::serial_println!("[virtio-blk] Testing read of sector 0...");

    let mut buffer = [0u8; SECTOR_SIZE];
    read_sector(0, 0, &mut buffer)?;

    // Print first 32 bytes
    crate::serial_print!("[virtio-blk] Sector 0 data: ");
    for i in 0..32 {
        crate::serial_print!("{:02x} ", buffer[i]);
    }
    crate::serial_println!("...");

    crate::serial_println!("[virtio-blk] Read test passed!");
    Ok(())
}

/// Stress test the block device by reading sector 0 multiple times in rapid succession.
/// This exercises the DSB barrier and descriptor/notification path repeatedly.
pub fn test_multi_read() -> Result<(), &'static str> {
    const READ_COUNT: usize = 10;
    crate::serial_println!(
        "[virtio-blk] Starting multi-read stress test ({} reads)...",
        READ_COUNT
    );

    let mut buffer = [0u8; SECTOR_SIZE];

    for i in 0..READ_COUNT {
        read_sector(0, 0, &mut buffer)?;
        crate::serial_println!("[virtio-blk] Read {} of {} complete", i + 1, READ_COUNT);
    }

    crate::serial_println!("[virtio-blk] Multi-read stress test passed!");
    Ok(())
}

/// Test sequential sector reads to verify queue index wrap-around behavior.
///
/// The virtqueue has 16 entries, so reading 32+ sectors causes the available
/// ring index to wrap around twice. This tests that wrap-around handling is
/// correct (originally crashed at sector 32 due to wrap-around issues).
///
/// The disk capacity is 16384 sectors (8 MB), so sectors 0-31 are valid.
pub fn test_sequential_read() -> Result<(), &'static str> {
    const NUM_SECTORS: u64 = 32; // 2x wrap-around for 16-entry queue

    crate::serial_println!(
        "[virtio-blk] Testing sequential read of sectors 0-{}...",
        NUM_SECTORS - 1
    );

    let mut buffer = [0u8; SECTOR_SIZE];

    for sector in 0..NUM_SECTORS {
        read_sector(0, sector, &mut buffer)?;

        // Log progress every 8 sectors
        if sector % 8 == 7 {
            crate::serial_println!(
                "[virtio-blk] Read sectors 0-{} OK (avail_idx wrap count: {})",
                sector,
                (sector + 1) / 16
            );
        }
    }

    crate::serial_println!(
        "[virtio-blk] Sequential read test passed! ({} sectors, {} queue wraps)",
        NUM_SECTORS,
        NUM_SECTORS / 16
    );
    Ok(())
}

/// Test that reading an invalid (out-of-range) sector returns an error
///
/// The disk capacity is typically 16384 sectors (8MB), so reading beyond that is invalid.
/// This test verifies that the driver returns an appropriate error rather than panicking.
pub fn test_invalid_sector() -> Result<(), &'static str> {
    crate::serial_println!("[virtio-blk] Testing invalid sector read...");

    // First verify device is initialized and get capacity
    let cap = capacity(0).ok_or("Block device not initialized for invalid sector test")?;
    crate::serial_println!("[virtio-blk] Device capacity: {} sectors", cap);

    // Try to read a sector that's definitely beyond capacity
    let invalid_sector = cap + 1000; // Well beyond the end
    let mut buffer = [0u8; SECTOR_SIZE];

    match read_sector(0, invalid_sector, &mut buffer) {
        Ok(_) => {
            crate::serial_println!(
                "[virtio-blk] ERROR: Read of invalid sector {} succeeded unexpectedly!",
                invalid_sector
            );
            Err("Invalid sector read should have failed but succeeded")
        }
        Err(e) => {
            crate::serial_println!("[virtio-blk] Invalid sector correctly rejected: {}", e);
            // Only the range check may answer: any other error means the
            // request reached (or failed to reach) the device.
            if e == "Sector out of range" {
                crate::serial_println!("[virtio-blk] Invalid sector test passed!");
                Ok(())
            } else {
                crate::serial_println!("[virtio-blk] Got unexpected error: {}", e);
                Err("Invalid sector read failed with an error other than 'Sector out of range'")
            }
        }
    }
}

/// Test behavior when attempting to read from a slot with no device
///
/// The boot has already initialized the devices it found, so the test reads
/// from the first slot that holds no device and requires the exact
/// "Block device not initialized" refusal. If every slot holds a device it
/// reads from the first index past the table and requires "Invalid device
/// index" instead, the same lookup's other refusal.
pub fn test_uninitialized_read() -> Result<(), &'static str> {
    crate::serial_println!("[virtio-blk] Testing uninitialized device handling...");

    let (device_index, expected) = match (0..MAX_BLOCK_DEVICES).find(|&i| capacity(i).is_none())
    {
        Some(free) => (free, "Block device not initialized"),
        None => (MAX_BLOCK_DEVICES, "Invalid device index"),
    };
    crate::serial_println!(
        "[virtio-blk] Reading from device slot {} (no device there)...",
        device_index
    );

    let mut buffer = [0u8; SECTOR_SIZE];
    match read_sector(device_index, 0, &mut buffer) {
        Ok(_) => {
            crate::serial_println!("[virtio-blk] ERROR: Read succeeded on uninitialized device!");
            Err("Read should fail on uninitialized device")
        }
        Err(e) if e == expected => {
            crate::serial_println!("[virtio-blk] Correctly rejected with: {}", e);
            crate::serial_println!("[virtio-blk] Uninitialized test passed!");
            Ok(())
        }
        Err(e) => {
            crate::serial_println!("[virtio-blk] Unexpected error: {}", e);
            Err("Read from a slot with no device failed with the wrong error")
        }
    }
}

/// Test write-read-verify cycle to exercise the write_sector() path
///
/// This test:
/// 1. Checks if device is read-only (skip if so)
/// 2. Saves original sector data
/// 3. Writes a known pattern to a high sector number (sector 1000)
/// 4. Reads the sector back
/// 5. Verifies data matches byte-for-byte
/// 6. Restores original data (if possible)
///
/// Uses a high sector number (1000) to avoid damaging filesystem metadata
/// which is typically in the first few sectors.
pub fn test_write_read_verify() -> Result<(), &'static str> {
    const TEST_SECTOR: u64 = 1000; // High sector to avoid filesystem damage

    crate::serial_println!("[virtio-blk] Testing write-read-verify cycle...");

    // Check if device is initialized
    let cap = capacity(0).ok_or("Block device not initialized")?;
    crate::serial_println!("[virtio-blk] Device capacity: {} sectors", cap);

    // Verify test sector is within capacity
    if TEST_SECTOR >= cap {
        crate::serial_println!(
            "[virtio-blk] Test sector {} beyond capacity {}, skipping",
            TEST_SECTOR,
            cap
        );
        return Ok(()); // Skip gracefully
    }

    // Check if device is read-only
    if let Some(true) = is_readonly(0) {
        crate::serial_println!("[virtio-blk] Device is read-only, skipping write test");
        return Ok(()); // Skip gracefully
    }

    // Save original sector data
    let mut original = [0u8; SECTOR_SIZE];
    crate::serial_println!(
        "[virtio-blk] Reading original data from sector {}...",
        TEST_SECTOR
    );
    read_sector(0, TEST_SECTOR, &mut original)?;
    crate::serial_println!(
        "[virtio-blk] Original first 16 bytes: {:02x?}",
        &original[..16]
    );

    // Create test pattern: alternating 0xAA and sequence bytes
    let mut test_pattern = [0u8; SECTOR_SIZE];
    for i in 0..SECTOR_SIZE {
        test_pattern[i] = if i % 2 == 0 { 0xAA } else { (i & 0xFF) as u8 };
    }
    crate::serial_println!(
        "[virtio-blk] Test pattern first 16 bytes: {:02x?}",
        &test_pattern[..16]
    );

    // Write test pattern
    crate::serial_println!(
        "[virtio-blk] Writing test pattern to sector {}...",
        TEST_SECTOR
    );
    match write_sector(0, TEST_SECTOR, &test_pattern) {
        Ok(()) => {
            crate::serial_println!("[virtio-blk] Write succeeded");
        }
        Err(e) => {
            // The device advertised itself writable, so a failed write is a
            // failed test, not a skip.
            crate::serial_println!("[virtio-blk] Write failed: {}", e);
            return Err("Write to a writable device failed");
        }
    }

    // Read back
    let mut readback = [0u8; SECTOR_SIZE];
    crate::serial_println!("[virtio-blk] Reading back sector {}...", TEST_SECTOR);
    read_sector(0, TEST_SECTOR, &mut readback)?;
    crate::serial_println!(
        "[virtio-blk] Readback first 16 bytes: {:02x?}",
        &readback[..16]
    );

    // Verify data matches
    let mut mismatches = 0;
    for i in 0..SECTOR_SIZE {
        if readback[i] != test_pattern[i] {
            if mismatches < 10 {
                crate::serial_println!(
                    "[virtio-blk] Mismatch at byte {}: expected {:02x}, got {:02x}",
                    i,
                    test_pattern[i],
                    readback[i]
                );
            }
            mismatches += 1;
        }
    }

    // Restore the original data; a test that leaves its pattern behind fails.
    crate::serial_println!(
        "[virtio-blk] Restoring original data to sector {}...",
        TEST_SECTOR
    );
    if let Err(e) = write_sector(0, TEST_SECTOR, &original) {
        crate::serial_println!("[virtio-blk] Failed to restore original data: {}", e);
        return Err("Write-read-verify could not restore the test sector");
    }
    let mut restored = [0u8; SECTOR_SIZE];
    read_sector(0, TEST_SECTOR, &mut restored)?;
    if restored != original {
        crate::serial_println!("[virtio-blk] Restored sector does not match the original");
        return Err("Write-read-verify left the test sector modified");
    }

    // Report result
    if mismatches == 0 {
        crate::serial_println!(
            "[virtio-blk] Write-read-verify test passed! All {} bytes match.",
            SECTOR_SIZE
        );
        Ok(())
    } else {
        crate::serial_println!(
            "[virtio-blk] Write-read-verify test FAILED! {} mismatches out of {} bytes",
            mismatches,
            SECTOR_SIZE
        );
        Err("Write-read-verify data mismatch")
    }
}
