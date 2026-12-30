#!/usr/bin/env python3
"""E4.1 review: the ARM64 virtio-blk driver's interleavings, forced.

Compiles the production MMIO driver pieces (request gate, slot completions,
engine lock and drain, transfer, flush, the queue report and the interrupt
handler) with the production blk_queue engine against a fake device over host
memory, then drives three interleavings in a fixed order:

- report: an interrupt arrives while the slow-request report holds the
  engine lock; the completion must still reach its waiter.
- flush_turn: a flush waits for the write in flight before it, and not for a
  later one, which goes on beside it.
- flush_slot: each chain slot is taken and a flush waits for one; the next
  slot is the flush's, not a later read's.
- late_clear: owner P takes its result on slot 0; owner X reserves slot 0
  before P's code has finished; P then finishes. X's chain completion must
  still wake X.
- write_under_refusal: an overlapping range and a full chain ring clear in
  order while write admission cannot
  allocate a waiter; each clearance must wake the sleeping writer.
- killed_commit: a kill of a thread in a commit's section does not end its
  waits for a range and for a chain, and ends those of a write outside one.
- stop_wakes_writers, broken_ring_wakes_writers: a queue stop, from an
  abandoned wait or a broken used ring, wakes a writer waiting for a range
  and one waiting for a chain.
- stop_during_pool_copy: the used-ring interrupt stops the queue after a
  writer reserves its buffer and before it submits the write.
- notify_batches: publishing a batch writes QueueNotify once without reading
  the device identity registers.
- started_write_returns, started_write_drain_left: a read waits behind a
  started write (DEV-312(3)), and the write's chain returns between the
  read's first attempt and the check its wait makes under the read wait
  queue's lock; the check releases the write's range, or drains the chain
  an interrupt left to the engine lock's holder. No wake from inside that
  check may take the queue's lock again (it is not reentrant).
- started_write_reset: a chain is drained between a wait slice and reset
  detection, while another started chain is still on the device.

Write admission runs the production drivers/block_wait.rs over
tests/fixtures/block_wait_host.rs, whose sleep fails unless a wake arrived.

VIRTIO_BLK_ROOT points the harness at another tree (an older head) to show a
check red on that code.
"""
import os
from pathlib import Path
import re
import subprocess
import tempfile
import unittest

ROOT = Path(os.environ.get('VIRTIO_BLK_ROOT') or Path(__file__).resolve().parents[1])


def block(source, start):
    at = source.index('{', start)
    depth = 1
    end = at + 1
    while depth:
        depth += (source[end] == '{') - (source[end] == '}')
        end += 1
    return source[start:end]


def item(source, head, optional=False):
    at = source.find(head)
    if at < 0:
        if optional:
            return ''
        raise AssertionError('production item missing: ' + head)
    # Unit structs end at their semicolon.
    if head.startswith('struct ') and source[at:].split('\n', 1)[0].rstrip().endswith(';'):
        return source[at:].split('\n', 1)[0]
    return block(source, at)


ITEMS = [
    'struct BlockMmioRequestGate', "struct BlockMmioRequestGuard<'a>", 'impl BlockMmioRequestGate',
    "impl BlockMmioRequestGuard<'_>", "impl Drop for BlockMmioRequestGuard<'_>",
    'fn completion_ready(',
    'struct SlotCompletion', 'impl SlotCompletion', 'struct BlockMmioCompletion', 'impl BlockMmioCompletion',
    'mod features', 'struct BlockDeviceState', 'struct VirtqDesc', 'struct MmioRing', 'unsafe impl Send for MmioRing',
    'impl RingMemory for MmioRing',
    'struct DirectMap;', 'impl DmaMemory for DirectMap', 'struct DeviceQueue', 'impl DeviceQueue',
    'fn with_engine<R>(', 'fn drain_device(', 'fn stop_device(', 'struct TransferFailure',
    'fn request_error_reason(', "enum Data<'a>", 'fn transfer(', 'fn wait_in_line(', 'fn wait_for_slot(',
    'pub fn write_sectors(', 'pub fn flush(', 'fn block_mmio_virt_base(',
    'fn report_queue_state(', 'pub fn handle_interrupt(',
]
# Present on some heads only.
OPTIONAL = ['fn owner_tags(', 'fn drain_after_release(', 'fn complete_token(', 'fn wake_all_slots(',
            'fn release_returned_writes(', 'pub fn start_write(', 'pub fn finish_write(']
CONSTANTS = r'^(?:pub )?const (?:STARTED_WRITES|STARTED_WRITE_TOKEN|BLOCK_MMIO_WEDGED_ERROR|BLOCK_MMIO_WAIT_SLICE_NS|BLOCK_MMIO_BOOTSTRAP_WAIT_LIMIT_NS|MAX_ADMITTED|CHAIN_FRAMES|DMA_DATA_SIZE|READ_CHAIN_BYTES|SECTOR_SIZE|NOT_SLEEPABLE_ERROR|EARLY_BOOT_BUSY_ERROR|PUBLICATION_REFUSED_ERROR|COMPLETION_NOT_READY_ERROR):[^;]+;'

HARNESS = r'''
#![allow(dead_code, unused_imports, unused_variables, unused_mut, unused_unsafe, static_mut_refs)]
extern crate alloc;
use std::cell::{Cell, UnsafeCell};
use std::sync::atomic::{fence, AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex as StdMutex, OnceLock};
use std::time::Duration;
use core::ptr::{read_volatile, write_volatile};
#[path = "@BLK_QUEUE@"] mod blk_queue;
#[path = "@MMIO@"] mod mmio;
use mmio::VirtioMmioDevice;
@BLK_WAIT@
#[path = "@ADMISSION_HOST@"] mod block_wait_host;
#[path = "@ADMISSION_SOURCE@"] mod block_wait;
use block_wait::AdmissionWait;
use task::thread::KillCustody;
mod sync {
    pub(crate) use crate::{line, spin::Mutex as IrqSpinLock};
}
#[path = "@LINE@"] mod line;
use blk_queue::*;
use line::Place;
use std::pin::{pin, Pin};

const MAX_BLOCK_DEVICES: usize = 1;
const SAFETY: Duration = Duration::from_secs(10);

mod log {
    macro_rules! warn_report { ($($t:tt)*) => {{ let _ = format!($($t)*); }} }
    pub(crate) use warn_report as warn;
}

mod spin {
    use std::cell::UnsafeCell;
    use std::sync::atomic::{AtomicBool, Ordering};
    pub struct Mutex<T> { locked: AtomicBool, value: UnsafeCell<T> }
    unsafe impl<T: Send> Sync for Mutex<T> {}
    pub struct MutexGuard<'a, T> { lock: &'a Mutex<T> }
    impl<T> Mutex<T> {
        pub const fn new(value: T) -> Self { Self { locked: AtomicBool::new(false), value: UnsafeCell::new(value) } }
        pub fn lock(&self) -> MutexGuard<'_, T> {
            while self.locked.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed).is_err() {
                std::thread::yield_now();
            }
            MutexGuard { lock: self }
        }
        pub fn try_lock(&self) -> Option<MutexGuard<'_, T>> {
            self.locked.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed).ok().map(|_| MutexGuard { lock: self })
        }
        pub fn is_locked(&self) -> bool { self.locked.load(Ordering::SeqCst) }
    }
    impl<T> core::ops::Deref for MutexGuard<'_, T> { type Target = T; fn deref(&self) -> &T { unsafe { &*self.lock.value.get() } } }
    impl<T> core::ops::DerefMut for MutexGuard<'_, T> { fn deref_mut(&mut self) -> &mut T { unsafe { &mut *self.lock.value.get() } } }
    impl<T> Drop for MutexGuard<'_, T> { fn drop(&mut self) { self.lock.locked.store(false, Ordering::Release); } }
}

mod memory {
    pub struct Offset;
    impl Offset { pub fn as_u64(&self) -> u64 { 0 } }
    pub fn physical_memory_offset() -> Offset { Offset }
}

// Since E2.4 one context decides both admission and the command wait
// (design §6): a context that may park, or early boot, which tries once.
static CAN_SLEEP: AtomicBool = AtomicBool::new(true);
static AUTO_DEVICE: AtomicBool = AtomicBool::new(false);
static ABORT: AtomicBool = AtomicBool::new(false);
static BEFORE_DEVICE_FAILURE_CHECK: StdMutex<Option<fn()>> = StdMutex::new(None);
static IRQ_IN_BARRIER: AtomicBool = AtomicBool::new(false);
static REFUSE_WAITER_ALLOCATION: AtomicBool = AtomicBool::new(false);
static WAITING: AtomicUsize = AtomicUsize::new(0);
static CLOCK: AtomicU64 = AtomicU64::new(1);

use task::park::IoContext;
struct Aarch64Cpu;
impl Aarch64Cpu { fn interrupts_enabled() -> bool { true } }
mod arch_impl { pub mod aarch64 {
    pub mod timer_interrupt { pub fn is_initialized() -> bool { true } }
    pub mod mmio {
        use super::super::super::{device_take, IDENTITY_READS, MMIO_BASE, NOTIFIED_INDICES, Ordering};

        pub unsafe fn read8(_: *const u8) -> u8 { unreachable!() }
        pub unsafe fn read16(_: *const u16) -> u16 { unreachable!() }
        pub unsafe fn read32(address: *const u32) -> u32 {
            let value = match address as usize - MMIO_BASE {
                0x00 => 0x74726976,
                0x04 => 2,
                0x08 => 2,
                0x60 | 0x70 => return 1,
                offset => panic!("unexpected MMIO read at {offset:#x}"),
            };
            IDENTITY_READS.fetch_add(1, Ordering::Relaxed);
            value
        }
        pub unsafe fn write32(address: *mut u32, value: u32) {
            match address as usize - MMIO_BASE {
                0x50 => {
                    assert_eq!(value, 0, "block request queue");
                    NOTIFIED_INDICES.lock().unwrap().push(device_take());
                }
                0x64 => {}
                offset => panic!("unexpected MMIO write at {offset:#x}"),
            }
        }
    }
} }
mod task {
    pub mod event_queue { pub use crate::block_wait_host::Hooks; }
    pub mod park_core { pub use crate::block_wait_host::ParkHooks; }
    pub mod waitqueue { pub use crate::block_wait_host::KernelHooks; }
    pub mod thread {
        pub use crate::block_wait_host::KillCustody;
        #[derive(PartialEq, Eq, Clone, Copy)] pub enum ThreadState { BlockedOnIO }
    }
    pub mod scheduler { pub fn current_thread_id() -> Option<u64> { Some(73) } }
    // The park contract as the gate relies on it (task::park, E2.2-E2.4;
    // its own rules are checked in tools/park-host-tests): the condition is
    // checked after the waiter is registered, so a release after the check
    // wakes it.
    pub mod park {
        pub use crate::block_wait_host::Arrival;
        pub fn release_baseline() {}
        pub fn retake_baseline(_: ()) {}
        #[derive(Clone, Copy, Debug, PartialEq, Eq)] pub enum IoContext { Sleepable, EarlyBoot }
        #[derive(Clone, Copy, Debug, PartialEq, Eq)] pub enum ParkContext { Sleepable, EarlyBoot }
        #[derive(Debug)] pub struct ParkError;
        pub enum WaitEnd { Condition, Woken, Timeout, Interrupted(i32), Killed, NoMemory }
        pub enum WaitMode { Uninterruptible }
        pub enum BlockSource { VirtioBlkMmio }
        pub fn io_context() -> Result<IoContext, ParkError> {
            Ok(if crate::CAN_SLEEP.load(crate::Ordering::SeqCst) { IoContext::Sleepable } else { IoContext::EarlyBoot })
        }
        pub fn completion_source_ready(_: BlockSource, _: u32) -> bool { true }
        pub fn retry_pause() { crate::park(); }
        pub fn wait(
            _: &crate::WaitQueue,
            mut done: impl FnMut() -> bool,
            _: Option<u64>,
            _: WaitMode,
        ) -> Result<WaitEnd, ParkError> {
            let hook = crate::BEFORE_WAIT_CHECK.lock().unwrap().take();
            if let Some(hook) = hook {
                hook();
            }
            let generation = *crate::WAIT_GEN.lock().unwrap();
            crate::SEEN.with(|seen| seen.set(generation));
            // The kernel checks the condition holding the queue's lock
            // (event_queue::prepare_checked); its unlock pays a wake an
            // interrupt-context waker left owed.
            crate::IN_WAIT_CHECK.with(|held| held.set(true));
            let ready = done();
            crate::IN_WAIT_CHECK.with(|held| held.set(false));
            if crate::WAKE_OWED.with(|owed| owed.replace(false)) {
                crate::WaitQueue.notify_all();
            }
            if ready {
                return Ok(WaitEnd::Condition);
            }
            if crate::REFUSE_WAITER_ALLOCATION.load(crate::Ordering::SeqCst) {
                return Ok(WaitEnd::NoMemory);
            }
            crate::park();
            Ok(WaitEnd::Woken)
        }
    }
}

fn dsb_sy() {
    // An interrupt from another CPU, delivered at the first barrier after
    // the test arms it: the device returns its chains and the handler runs.
    if IRQ_IN_BARRIER.swap(false, Ordering::SeqCst) {
        device_complete_all();
        handle_interrupt(0);
    }
}

thread_local! { static ROLE: Cell<u8> = Cell::new(0); static SEEN: Cell<u64> = Cell::new(0); }
const ROLE_P: u8 = 1;
static P_PAUSED: AtomicBool = AtomicBool::new(false);
static P_RESUME: AtomicBool = AtomicBool::new(false);
static P_HOOK_DONE: AtomicBool = AtomicBool::new(false);
static STOP_ON_RESERVATION: AtomicBool = AtomicBool::new(false);

fn arch_without_interrupts<R>(f: impl FnOnce() -> R) -> R {
    let result = f();
    after_masked_section();
    result
}

/// late_clear: owner P stops just after the engine call that takes its
/// result (slot 0 free again, P's completion delivered), before the rest of
/// P's code runs.
fn after_masked_section() {
    if STOP_ON_RESERVATION.load(Ordering::SeqCst)
        && QUEUES[0].engine.lock().as_ref().unwrap().slot_state(0) == 'R'
    {
        STOP_ON_RESERVATION.store(false, Ordering::SeqCst);
        stop_queue();
    }
    if ROLE.with(|r| r.get()) != ROLE_P || P_HOOK_DONE.load(Ordering::SeqCst) {
        return;
    }
    let free = QUEUES[0].engine.lock().as_ref().map_or(false, |engine| engine.slot_state(0) == 'F');
    if free && COMPLETIONS[0].slots[0].completion.completed_token() != 0 {
        P_HOOK_DONE.store(true, Ordering::SeqCst);
        P_PAUSED.store(true, Ordering::SeqCst);
        until("P resumed", || P_RESUME.load(Ordering::SeqCst));
    }
}

fn until(what: &str, mut condition: impl FnMut() -> bool) {
    let start = std::time::Instant::now();
    while !condition() {
        assert!(start.elapsed() < SAFETY, "harness timed out waiting for: {what}");
        std::thread::yield_now();
    }
}

fn pause_write_admission() -> bool {
    task::park::retry_pause();
    true
}

static WAIT_GEN: StdMutex<u64> = StdMutex::new(0);
static WAIT_CV: Condvar = Condvar::new();
static PARK_HOOK: StdMutex<Option<fn()>> = StdMutex::new(None);

thread_local! {
    static IN_WAIT_CHECK: Cell<bool> = Cell::new(false);
    static WAKE_OWED: Cell<bool> = Cell::new(false);
}
static BEFORE_WAIT_CHECK: StdMutex<Option<fn()>> = StdMutex::new(None);

pub struct WaitQueue;
impl WaitQueue {
    pub const fn new() -> Self { Self }
    pub fn notify_all(&self) {
        assert!(!IN_WAIT_CHECK.with(|held| held.get()),
            "a wake took the read wait queue's lock inside the check that holds it");
        *WAIT_GEN.lock().unwrap() += 1;
        WAIT_CV.notify_all();
    }
    pub fn notify_one(&self) { self.notify_all() }
    /// Never spins on the queue's lock: a busy lock leaves the wake owed.
    pub fn try_notify_from_irq(&self, _max: u32) -> u32 {
        if IN_WAIT_CHECK.with(|held| held.get()) {
            WAKE_OWED.with(|owed| owed.set(true));
            return 0;
        }
        self.notify_all();
        1
    }
}

mod block {
    #[path = "@READ_FAILURE@"] pub mod read_failure;
    #[path = "@TOPOLOGY@"] pub mod topology;
    pub struct WriteTicket { pub slot: usize, pub token: u64, pub record: usize, pub bytes: usize }
}
use block::topology::Topology;

/// A parked caller: a scenario's hook stands in for the rest of the system,
/// or the thread sleeps until a wake after its registration.
fn run_park_hook() {
    let hook = PARK_HOOK.lock().unwrap().expect("unexpected admission sleep");
    hook();
}

fn park() {
    if PARK_HOOK.lock().unwrap().is_some() {
        run_park_hook();
        return;
    }
    let seen = SEEN.with(|seen| seen.get());
    let mut generation = WAIT_GEN.lock().unwrap();
    while *generation == seen {
        let (next, timeout) = WAIT_CV.wait_timeout(generation, SAFETY).unwrap();
        generation = next;
        assert!(!timeout.timed_out(), "a parked caller was never woken");
    }
}

pub struct Completion { token: StdMutex<u32>, cv: Condvar }
impl Completion {
    pub const fn new() -> Self { Self { token: StdMutex::new(0), cv: Condvar::new() } }
    pub fn reset(&self) { *self.token.lock().unwrap() = 0; }
    pub fn complete(&self, token: u32) {
        *self.token.lock().unwrap() = token;
        self.cv.notify_all();
    }
    pub fn completed_token(&self) -> u32 { *self.token.lock().unwrap() }
    pub fn waiter_tid(&self) -> u64 { 0 }
    pub fn wait_timeout_uninterruptible(&self, token: u32, _: u64) -> Result<bool, i32> {
        if AUTO_DEVICE.load(Ordering::SeqCst) {
            if self.completed_token() != token {
                device_complete_all();
                handle_interrupt(0);
            }
            return Ok(self.completed_token() == token);
        }
        WAITING.fetch_add(1, Ordering::SeqCst);
        let mut held = self.token.lock().unwrap();
        while *held != token && !ABORT.load(Ordering::SeqCst) {
            held = self.cv.wait_timeout(held, Duration::from_millis(20)).unwrap().0;
        }
        let done = *held == token;
        drop(held);
        WAITING.fetch_sub(1, Ordering::SeqCst);
        Ok(done)
    }
}

fn device_has_failed(_: &BlockDeviceState) -> bool {
    let hook = BEFORE_DEVICE_FAILURE_CHECK.lock().unwrap().take();
    if let Some(hook) = hook {
        hook();
    }
    ABORT.load(Ordering::SeqCst)
}
fn monotonic_now_ns() -> u64 { CLOCK.fetch_add(1, Ordering::SeqCst) }
fn report_slow_request(_: u32, _: u64) {}
fn device_count() -> usize { 1 }
fn irq_completion_available() -> bool { true }
const MMIO_BASE: usize = 0x1000;
static STATE: OnceLock<BlockDeviceState> = OnceLock::new();
fn block_device_state(_: usize) -> Result<&'static BlockDeviceState, &'static str> { STATE.get().ok_or("no device") }

static IDENTITY_READS: AtomicUsize = AtomicUsize::new(0);
static NOTIFIED_INDICES: StdMutex<Vec<u16>> = StdMutex::new(Vec::new());

/// The device: it reads the ring the engine wrote, through host memory.
struct Device { base: usize, size: u16, avail: usize, used: usize, seen: u16, taken: Vec<u16>, used_idx: u16, disk: Vec<u8>, log: Vec<(u32, u64)> }
static DEVICE: StdMutex<Option<Device>> = StdMutex::new(None);

fn rd<T: Copy>(addr: usize) -> T { unsafe { read_volatile(addr as *const T) } }
fn wr<T: Copy>(addr: usize, value: T) { unsafe { write_volatile(addr as *mut T, value) } }

fn device_take() -> u16 {
    let mut guard = DEVICE.lock().unwrap();
    let dev = guard.as_mut().unwrap();
    let idx: u16 = rd(dev.base + dev.avail + 2);
    while dev.seen != idx {
        let head: u16 = rd(dev.base + dev.avail + 4 + 2 * (dev.seen % dev.size) as usize);
        dev.taken.push(head);
        dev.seen = dev.seen.wrapping_add(1);
    }
    idx
}

fn device_complete(head: u16) {
    let mut guard = DEVICE.lock().unwrap();
    let dev = guard.as_mut().unwrap();
    let at = dev.taken.iter().position(|h| *h == head).expect("the device holds the chain");
    dev.taken.remove(at);
    let desc = |i: u16| { let a = dev.base + 16 * i as usize; (rd::<u64>(a) as usize, rd::<u32>(a + 8) as usize, rd::<u16>(a + 12), rd::<u16>(a + 14)) };
    let mut chain = Vec::new();
    let mut index = head;
    loop {
        let d = desc(index);
        chain.push(d);
        if d.2 & 1 == 0 { break; }
        index = d.3;
    }
    let kind: u32 = rd(chain[0].0);
    let sector: u64 = rd(chain[0].0 + 8);
    let mut offset = sector as usize * 512;
    let mut written = 1u32;
    for &(addr, len, _, _) in &chain[1..chain.len() - 1] {
        let bytes = unsafe { std::slice::from_raw_parts_mut(addr as *mut u8, len) };
        if kind == request_type::IN { bytes.copy_from_slice(&dev.disk[offset..offset + len]); written += len as u32; }
        else { dev.disk[offset..offset + len].copy_from_slice(bytes); }
        offset += len;
    }
    wr::<u8>(chain[chain.len() - 1].0, status::OK);
    dev.log.push((kind, sector));
    let pos = dev.base + dev.used + 4 + 8 * (dev.used_idx % dev.size) as usize;
    wr::<u32>(pos, u32::from(head));
    wr::<u32>(pos + 4, written);
    fence(Ordering::SeqCst);
    dev.used_idx = dev.used_idx.wrapping_add(1);
    wr::<u16>(dev.base + dev.used + 2, dev.used_idx);
}

fn device_complete_all() {
    device_take();
    let heads = DEVICE.lock().unwrap().as_ref().unwrap().taken.clone();
    for head in heads { device_complete(head); }
}

fn taken() -> usize { DEVICE.lock().unwrap().as_ref().unwrap().taken.len() }
fn device_log() -> Vec<(u32, u64)> { DEVICE.lock().unwrap().as_ref().unwrap().log.clone() }

fn leak(bytes: usize) -> u64 {
    let layout = std::alloc::Layout::from_size_align(bytes, 4096).unwrap();
    unsafe { std::alloc::alloc_zeroed(layout) as u64 }
}

/// One device: a 16-entry ring and two one-frame chains.
fn setup(device_features: u64) {
    setup_queue(device_features, false, 2);
}

fn setup_queue(device_features: u64, pooled: bool, chains: usize) {
    const SIZE: u16 = 16;
    let layout = split_layout(SIZE, 4096);
    let base = leak(layout.bytes);
    let mut storage = Vec::new();
    for _ in 0..chains {
        let mut chain = ChainStorage::EMPTY;
        chain.header = leak(16);
        chain.status = leak(16);
        chain.frames[0] = leak(4096);
        chain.frame_count = 1;
        storage.push(@CHAIN_STORAGE@);
    }
    let limits = Limits { seg_max: 0, size_max: 0, exact_used_len: true };
    let ring = MmioRing { base: base as *mut u8, avail: layout.avail, used: layout.used };
    let engine = BlkQueue::new(ring, SIZE, limits, &storage).expect("engine");
    let chain_bytes = engine.chain_bytes();
    *QUEUES[0].engine.lock() = Some(engine);
    let device = VirtioMmioDevice::probe(MMIO_BASE as u64).expect("block device");
    let _ = STATE.set(BlockDeviceState { device, capacity: 4096, block_bytes: 512, device_features, slot: 0, chain_bytes, topology: Topology::plain(512), @WRITE_WINDOW@ });
    *DEVICE.lock().unwrap() = Some(Device { base: base as usize, size: SIZE, avail: layout.avail, used: layout.used, seen: 0, taken: Vec::new(), used_idx: 0, disk: vec![0; 4096 * 512], log: Vec::new() });
}

fn notify_batches() {
    setup(features::FLUSH);
    IDENTITY_READS.store(0, Ordering::Relaxed);
    AUTO_DEVICE.store(true, Ordering::SeqCst);
    let chunk = block_device_state(0).unwrap().chain_bytes;

    assert_eq!(write_sectors(0, 0, &vec![0xa5; 3 * chunk]), Ok(()));
    assert_eq!(device_log().len(), 3, "all three chains completed");
    assert_eq!(*NOTIFIED_INDICES.lock().unwrap(), [2, 3],
        "one QueueNotify write for each published index");
    assert_eq!(IDENTITY_READS.load(Ordering::Relaxed), 0,
        "the publish path read device identity registers");
}

fn report() {
    setup(features::FLUSH);
    let token = 0x51;
    let slot = with_engine(0, |engine| {
        let slot = engine.@RESERVE@.unwrap();
        COMPLETIONS[0].slots[slot].completion.reset();
        engine.submit(&mut DirectMap, slot, request_type::IN, 0, None, 512).unwrap();
        engine.publish();
        slot
    }).unwrap();
    device_take();
    // The report samples the queue; the device's interrupt lands on another
    // CPU while the report holds the engine lock.
    IRQ_IN_BARRIER.store(true, Ordering::SeqCst);
    report_queue_state(0);
    assert!(!IRQ_IN_BARRIER.load(Ordering::SeqCst), "the interrupt did not arrive during the report");
    assert_eq!(COMPLETIONS[0].slots[slot].completion.completed_token(), token,
        "the report released the engine and left the completed chain's waiter stranded");
}

/// The harness's own requests, which do not wait.
impl BlockMmioRequestGate {
    fn try_admit(&self, start: u64, end: u64, kind: u32) -> Option<usize> {
        let place = pin!(Place::new(Request { start, end, kind }));
        self.with_table(|table| {
            let entry = table.try_admit(place.as_ref());
            table.leave_line(&place);
            entry
        })
    }
}

static HELD: AtomicUsize = AtomicUsize::new(usize::MAX);
static LATER: AtomicUsize = AtomicUsize::new(usize::MAX);
static PARKS: AtomicU32 = AtomicU32::new(0);

/// While the flush is parked: a new write on other sectors gets in, then the
/// write the flush waits for completes.
fn flush_park() {
    let gate = &REQUEST_GATES[0];
    match PARKS.fetch_add(1, Ordering::SeqCst) {
        0 => {
            LATER.store(gate.try_admit(100, 108, request_type::OUT).expect("a write beside a waiting flush"), Ordering::SeqCst);
            gate.release(HELD.load(Ordering::SeqCst));
        }
        _ => panic!("the flush waited for a write that came after it"),
    }
}

fn flush_turn() {
    setup(features::FLUSH);
    AUTO_DEVICE.store(true, Ordering::SeqCst);
    let gate = &REQUEST_GATES[0];
    // A write on sectors 0..8 is in flight when the flush arrives.
    HELD.store(gate.try_admit(0, 8, request_type::OUT).expect("the write"), Ordering::SeqCst);
    *PARK_HOOK.lock().unwrap() = Some(flush_park);
    assert_eq!(flush(0), Ok(()));
    *PARK_HOOK.lock().unwrap() = None;
    assert_eq!(PARKS.load(Ordering::SeqCst), 1);
    assert_eq!(device_log(), [(request_type::FLUSH, 0)]);
    gate.release(LATER.load(Ordering::SeqCst));
    assert!(!gate.is_busy(), "the flush left a claim behind it");
    // A flush that cannot wait is refused.
    let held = gate.try_admit(0, 8, request_type::OUT).unwrap();
    CAN_SLEEP.store(false, Ordering::SeqCst);
    assert!(flush(0).is_err());
    CAN_SLEEP.store(true, Ordering::SeqCst);
    let entry = gate.try_admit(200, 208, request_type::OUT).expect("a write after a refused flush");
    gate.release(entry);
    gate.release(held);
}

/// While the flush waits for a chain slot, a read that came after it asks for
/// the one that gets free, before the flush runs again.
fn flush_slot_park() {
    assert_eq!(PARKS.fetch_add(1, Ordering::SeqCst), 0, "the flush did not get the free slot");
    let gate = &REQUEST_GATES[0];
    let entry = gate.try_admit(200, 208, request_type::IN).expect("the later read");
    let place = pin!(Place::new(Request { start: 200, end: 208, kind: request_type::IN }));
    LATER.store(entry, Ordering::SeqCst);
    with_engine(0, |engine| {
        engine.unreserve(1);
        assert_eq!(engine.reserve_in_turn(0x99, place.as_ref(), false), None, "a later read took the flush's slot");
    }).unwrap();
    gate.slot_freed();
}

fn flush_slot() {
    setup(features::FLUSH);
    AUTO_DEVICE.store(true, Ordering::SeqCst);
    with_engine(0, |engine| {
        assert_eq!((engine.reserve(0x51), engine.reserve(0x52), engine.free_slots()), (Some(0), Some(1), 0));
    }).unwrap();
    *PARK_HOOK.lock().unwrap() = Some(flush_slot_park);
    assert_eq!(flush(0), Ok(()));
    *PARK_HOOK.lock().unwrap() = None;
    assert_eq!(device_log(), [(request_type::FLUSH, 0)]);
    REQUEST_GATES[0].release(LATER.load(Ordering::SeqCst));
    assert!(!REQUEST_GATES[0].is_busy(), "the flush left a claim behind it");
}

/// The writer's two admission sleeps. block_wait_host fails a sleep that
/// returns without a wake, so each step must reach the writer through one
/// production wake: the held range is released, and a chain retires.
fn write_park() {
    match PARKS.fetch_add(1, Ordering::SeqCst) {
        0 => REQUEST_GATES[0].release(HELD.load(Ordering::SeqCst)),
        // Slot 1's stand-in owner lets go outside the driver: that slot is
        // the sleeping writer's, and no later one takes it. Slot 0's lets go
        // too: a writer on other sectors (thread 3) takes the second slot
        // and retires its chain through the driver.
        1 => {
            with_engine(0, |engine| {
                assert_eq!(engine.free_slots(), 0);
                engine.unreserve(1);
                let later = pin!(Place::new(Request { start: 200, end: 201, kind: request_type::OUT }));
                assert_eq!(engine.reserve_in_turn(0x99, later.as_ref(), false), None, "a later write took the slot");
                engine.unreserve(0);
            }).unwrap();
            block_wait_host::as_thread(3, || assert_eq!(write_sectors(0, 200, &[0x5a; 512]), Ok(())));
        }
        _ => panic!("the write parked a third time"),
    }
}

/// A commit's write (thread 2, in a section) is killed while it sleeps for its
/// range, and again finds the kill at its wait for a chain. It keeps its place
/// in both queues, sleeps there, and reaches the disk. Then the same thread
/// writes outside the section: the kill ends that wait.
fn release_killed_commit() {
    match PARKS.fetch_add(1, Ordering::SeqCst) {
        0 => REQUEST_GATES[0].release(HELD.load(Ordering::SeqCst)),
        1 => {
            with_engine(0, |engine| engine.unreserve(1)).unwrap();
            REQUEST_GATES[0].write_chains.wake_one();
        }
        _ => panic!("the killed write did not sleep for its turn"),
    }
}

fn killed_commit() {
    setup(features::FLUSH);
    AUTO_DEVICE.store(true, Ordering::SeqCst);
    HELD.store(REQUEST_GATES[0].try_admit(0, 8, request_type::OUT).unwrap(), Ordering::SeqCst);
    with_engine(0, |engine| {
        assert_eq!(engine.reserve(0x51), Some(0));
        assert_eq!(engine.reserve(0x52), Some(1));
    }).unwrap();
    *PARK_HOOK.lock().unwrap() = Some(release_killed_commit);
    block_wait_host::as_thread(2, || {
        let section = KillCustody::try_enter();
        let written = block_wait_host::during_sleep(block_wait_host::cancel_current, || write_sectors(0, 0, &[0xa5; 512]));
        assert_eq!(written, Ok(()));
        assert_eq!(PARKS.load(Ordering::SeqCst), 2);
        assert_eq!(device_log(), [(request_type::OUT, 0)]);
        drop(section);
        let held = REQUEST_GATES[0].try_admit(0, 8, request_type::OUT).unwrap();
        assert_eq!(write_sectors(0, 0, &[0x5a; 512]), Err(block::read_failure::KILLED_ERROR));
        assert_eq!(flush(0), Err(block::read_failure::KILLED_ERROR));
        REQUEST_GATES[0].release(held);
    });
    assert_eq!(PARKS.load(Ordering::SeqCst), 2);
}

/// The stop the case drives: the abandoned-wait stop, or a used ring whose
/// index runs past the chains published.
static STOP_BY_INTERRUPT: AtomicBool = AtomicBool::new(false);

fn stop_queue() {
    if STOP_BY_INTERRUPT.load(Ordering::SeqCst) {
        {
            let mut guard = DEVICE.lock().unwrap();
            let dev = guard.as_mut().unwrap();
            dev.used_idx = dev.used_idx.wrapping_add(1);
            wr::<u16>(dev.base + dev.used + 2, dev.used_idx);
        }
        handle_interrupt(0);
    } else {
        stop_device(0, BlockMmioRequestGuard {
            gate: &REQUEST_GATES[0],
            entry: HELD.load(Ordering::SeqCst),
            place: pin!(Place::new(Request::FLUSH)).as_ref(),
            release_on_drop: true,
            custody: KillCustody::try_enter().unwrap(),
            io: IoContext::Sleepable,
        });
    }
}

/// While writer 1 waits for a chain, writer 2 waits for the held range, then
/// the queue stops. Each must be woken to return the device error; writer 2
/// has no range of its own to release, so only the stop can wake writer 1.
fn wait_for_range_then_stop() {
    assert_eq!(PARKS.fetch_add(1, Ordering::SeqCst), 0, "writer 1 slept twice");
    block_wait_host::as_thread(2, || {
        let second = block_wait_host::during_sleep(stop_queue, || write_sectors(0, 0, &[0x22; 512]));
        assert_eq!(second, Err(BLOCK_MMIO_WEDGED_ERROR));
    });
}

fn stop_wakes_writers(by_interrupt: bool) {
    setup(features::FLUSH);
    AUTO_DEVICE.store(true, Ordering::SeqCst);
    STOP_BY_INTERRUPT.store(by_interrupt, Ordering::SeqCst);
    HELD.store(REQUEST_GATES[0].try_admit(0, 8, request_type::OUT).unwrap(), Ordering::SeqCst);
    with_engine(0, |engine| {
        assert_eq!(engine.reserve(0x51), Some(0));
        assert_eq!(engine.reserve(0x52), Some(1));
    }).unwrap();
    *PARK_HOOK.lock().unwrap() = Some(wait_for_range_then_stop);
    assert_eq!(write_sectors(0, 100, &[0x11; 512]), Err(BLOCK_MMIO_WEDGED_ERROR));
    assert_eq!(PARKS.load(Ordering::SeqCst), 1);
    assert!(device_log().is_empty());
}

fn stop_during_pool_copy() {
    setup_queue(features::FLUSH, true, 2);
    AUTO_DEVICE.store(true, Ordering::SeqCst);
    STOP_BY_INTERRUPT.store(true, Ordering::SeqCst);
    STOP_ON_RESERVATION.store(true, Ordering::SeqCst);
    assert_eq!(write_sectors(0, 100, &[0xa5; 512]), Err(BLOCK_MMIO_WEDGED_ERROR),
        "a stop between reserve and submit must reject the write");
    assert!(!STOP_ON_RESERVATION.load(Ordering::SeqCst), "the reserved slot was observed");
    assert!(NOTIFIED_INDICES.lock().unwrap().is_empty());
    assert_eq!(device_take(), 0, "avail.idx advanced after the stop");
    assert!(device_log().is_empty());
    let held = QUEUES[0].engine.lock();
    let engine = held.as_ref().unwrap();
    assert!(engine.is_stopped());
    assert_eq!(engine.free_slots(), 0);
    assert_eq!(engine.free_descriptors(), engine.size());
}

fn write_under_refusal() {
    setup(features::FLUSH);
    AUTO_DEVICE.store(true, Ordering::SeqCst);
    HELD.store(REQUEST_GATES[0].try_admit(0, 8, request_type::OUT).unwrap(), Ordering::SeqCst);
    with_engine(0, |engine| {
        assert_eq!(engine.reserve(0x51), Some(0));
        assert_eq!(engine.reserve(0x52), Some(1));
        assert_eq!(engine.free_slots(), 0);
    }).unwrap();
    *PARK_HOOK.lock().unwrap() = Some(write_park);
    REFUSE_WAITER_ALLOCATION.store(true, Ordering::SeqCst);
    assert_eq!(write_sectors(0, 0, &[0xa5; 512]), Ok(()));
    assert_eq!(PARKS.load(Ordering::SeqCst), 2);
    assert_eq!(device_log(), [(request_type::OUT, 200), (request_type::OUT, 0)]);
    assert_eq!(DEVICE.lock().unwrap().as_ref().unwrap().disk[..512], [0xa5; 512]);
    assert!(!REQUEST_GATES[0].is_busy());
}

fn late_clear() {
    setup(features::FLUSH);
    // Owner P writes sector 0 on slot 0.
    let p = std::thread::spawn(|| {
        ROLE.with(|r| r.set(ROLE_P));
        write_sectors(0, 0, &[0x11; 512])
    });
    until("P's chain on the device", || { device_take(); taken() == 1 });
    until("P waiting", || WAITING.load(Ordering::SeqCst) == 1);
    let p_head = DEVICE.lock().unwrap().as_ref().unwrap().taken[0];
    device_complete(p_head);
    handle_interrupt(0);
    // P has taken its result and slot 0 is free; P's code has not finished.
    until("P past its finish", || P_PAUSED.load(Ordering::SeqCst));
    // Owner X writes sector 64 and gets slot 0.
    let x = std::thread::spawn(|| write_sectors(0, 64, &[0x22; 512]));
    until("X's chain on the device", || { device_take(); taken() == 1 });
    until("X waiting", || WAITING.load(Ordering::SeqCst) == 1);
    assert_eq!(QUEUES[0].engine.lock().as_ref().unwrap().slot_state(0), 'I', "X reuses slot 0");
    P_RESUME.store(true, Ordering::SeqCst);
    assert_eq!(p.join().unwrap(), Ok(()));
    // The device returns X's chain and the handler drains it.
    let x_head = DEVICE.lock().unwrap().as_ref().unwrap().taken[0];
    device_complete(x_head);
    handle_interrupt(0);
    let delivered = COMPLETIONS[0].slots[0].completion.completed_token() != 0;
    if !delivered {
        ABORT.store(true, Ordering::SeqCst);
        let _ = x.join();
        panic!("X's chain was drained but X's completion was never delivered");
    }
    assert_eq!(x.join().unwrap(), Ok(()));
    assert_eq!(device_log(), [(request_type::OUT, 0), (request_type::OUT, 64)]);
}

/// The started write's chain returns and its interrupt drains it, after the
/// read's first admission attempt and before the check its wait makes.
fn started_write_returns() {
    device_complete_all();
    handle_interrupt(0);
    AUTO_DEVICE.store(true, Ordering::SeqCst);
}

/// As started_write_returns, but the interrupt finds the engine lock held
/// and leaves its drain to the holder: the read's check drains the chain.
fn started_write_drain_left() {
    device_complete_all();
    {
        let _held = QUEUES[0].engine.lock();
        handle_interrupt(0);
    }
    assert!(QUEUES[0].drain_pending.load(Ordering::SeqCst), "the interrupt drained the chain itself");
    AUTO_DEVICE.store(true, Ordering::SeqCst);
}

fn read_behind_started_write(returned: fn()) {
    setup(features::FLUSH);
    let ticket = start_write(0, 0, &[0x33; 512]).expect("start_write").expect("a started write");
    device_take();
    *BEFORE_WAIT_CHECK.lock().unwrap() = Some(returned);
    let place = pin!(Place::new(Request { start: 0, end: 1, kind: request_type::IN }));
    let guard = REQUEST_GATES[0].admit(place.as_ref()).expect("the read is admitted once the write returns");
    assert!(BEFORE_WAIT_CHECK.lock().unwrap().is_none(), "the read never waited for the started write");
    let mut bytes = [0u8; 512];
    let read = transfer(0, block_device_state(0).unwrap(), guard, 0, Data::Read(&mut bytes));
    assert!(read.is_ok(), "the read failed");
    assert_eq!(bytes, [0x33; 512], "the read did not see the started write");
    assert_eq!(finish_write(0, ticket), Ok(()));
    assert!(!REQUEST_GATES[0].is_busy(), "a range stayed held");
}

fn started_write_reset() {
    // Four chains: a device starts writes on at most half of its chains.
    setup_queue(features::FLUSH, false, 4);
    let returned = start_write(0, 0, &[0x33; 512]).unwrap().unwrap();
    let lost = start_write(0, 1, &[0x44; 512]).unwrap().unwrap();
    let heads = DEVICE.lock().unwrap().as_ref().unwrap().taken.clone();
    let returned_slot = returned.slot;
    let returned_record = returned.record;
    let lost_slot = lost.slot;
    let lost_record = lost.record;

    // The wait slice misses the completion. The interrupt drains the first
    // chain just before the status check sees that the device needs reset.
    ABORT.store(true, Ordering::SeqCst);
    *BEFORE_DEVICE_FAILURE_CHECK.lock().unwrap() = Some(|| {
        let head = DEVICE.lock().unwrap().as_ref().unwrap().taken[0];
        device_complete(head);
        handle_interrupt(0);
    });
    assert_eq!(finish_write(0, returned), Err("Block MMIO device failed with a request outstanding"));
    assert!(STARTED[0].lock()[returned_record].is_none(), "returned write kept its record");
    let gate = &REQUEST_GATES[0];
    // Inspect the ranges directly, independent of the wedged admission gate.
    let recycled = gate.try_admit(0, 1, request_type::OUT).expect("returned write kept its range");
    assert!(gate.try_admit(1, 2, request_type::OUT).is_none(), "lost write released its range");
    let place = pin!(Place::new(Request { start: 0, end: 1, kind: request_type::OUT }));
    assert_eq!(gate.admit(place.as_ref()).err(), Some(BLOCK_MMIO_WEDGED_ERROR));

    // A late used entry still names the lost chain. It must have no effect
    // on the quarantined range, DMA descriptors, or the recycled range.
    let descriptors = with_engine(0, |engine| engine.free_descriptors()).unwrap();
    device_complete(heads[1]);
    handle_interrupt(0);
    assert_eq!(finish_write(0, lost), Err(BLOCK_MMIO_WEDGED_ERROR));
    with_engine(0, |engine| {
        assert_eq!(engine.slot_state(returned_slot), 'F');
        assert_eq!(engine.slot_state(lost_slot), 'L');
        assert_eq!(engine.free_descriptors(), descriptors);
    }).unwrap();
    assert!(STARTED[0].lock()[lost_record].as_ref().unwrap().entry.is_some());
    assert!(gate.try_admit(0, 1, request_type::OUT).is_none(), "recycled range was released twice");
    gate.release(recycled);
}

/// Started writes hold their chains until `finish_write`. The thread that
/// started them may then need a chain for a synchronous write before it
/// finishes them (a BreenFS publication's node submit after its data
/// stream), so they never take more than half of this device's chains.
fn started_writes_leave_chains() {
    setup(features::FLUSH);
    let chains = with_engine(0, |engine| engine.chains()).unwrap();
    assert_eq!(chains, 2, "the harness device has two chains");
    let first = start_write(0, 0, &[0x11; 512]).unwrap().expect("a started write");
    AUTO_DEVICE.store(true, Ordering::SeqCst);
    let second = start_write(0, 8, &[0x22; 512]).unwrap();
    assert!(second.is_none(), "started writes held every chain of the device");
    assert_eq!(with_engine(0, |engine| engine.free_slots()).unwrap(), 1,
        "the synchronous write kept its chain");
    assert_eq!(write_sectors(0, 16, &[0x33; 512]), Ok(()));
    assert_eq!(finish_write(0, first), Ok(()));
    assert!(!REQUEST_GATES[0].is_busy(), "a range stayed held");
}

fn main() {
    match std::env::args().nth(1).as_deref() {
        Some("started_writes_leave_chains") => started_writes_leave_chains(),
        Some("started_write_reset") => started_write_reset(),
        Some("started_write_returns") => read_behind_started_write(started_write_returns),
        Some("started_write_drain_left") => read_behind_started_write(started_write_drain_left),
        Some("report") => report(),
        Some("flush_turn") => flush_turn(),
        Some("flush_slot") => flush_slot(),
        Some("late_clear") => late_clear(),
        Some("write_under_refusal") => write_under_refusal(),
        Some("killed_commit") => killed_commit(),
        Some("stop_wakes_writers") => stop_wakes_writers(false),
        Some("broken_ring_wakes_writers") => stop_wakes_writers(true),
        Some("stop_during_pool_copy") => stop_during_pool_copy(),
        Some("notify_batches") => notify_batches(),
        other => panic!("unknown scenario {other:?}"),
    }
}
'''


class VirtioBlkMmioDriver(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        source = (ROOT / 'kernel/src/drivers/virtio/block_mmio.rs').read_text()
        parts = [('#[repr(C)]\n#[derive(Clone, Copy)]\n' if head == 'struct VirtqDesc' else '') + item(source, head) for head in ITEMS]
        parts += [item(source, head, optional=True) for head in OPTIONAL]
        if 'struct StartedWrite' in source:
            parts.append('#[derive(Clone, Copy)]\n' + item(source, 'struct StartedWrite'))
        for name in ('REQUEST_GATES', 'COMPLETIONS', 'QUEUES', 'STARTED'):
            match = re.search(r'^static ' + name + r':.*?;\n', source, re.M | re.S)
            assert match or name == 'STARTED', name
            if match:
                parts.append(match.group(0))
        constants = '\n'.join(re.findall(CONSTANTS, source, re.M))
        read_failure = (ROOT / 'kernel/src/block/read_failure.rs').read_text()
        parts += re.findall(r'^pub const WAITER_NO_MEMORY:[^;]+;', read_failure, re.M)
        engine = (ROOT / 'kernel/src/drivers/virtio/blk_queue.rs').read_text()
        # Heads before the slot tag reserve without one.
        reserve = 'reserve(token)' if 'pub fn reserve(&mut self, tag: u32)' in engine else 'reserve()'
        pooled = 'write_window_bytes: usize' in source
        chain_storage = ('if pooled { ChainStorage::contiguous(chain.header, chain.status, '
                         'chain.frames[0], FRAME_BYTES) } else { chain }') if pooled else 'chain'
        write_window = 'write_window_bytes: if pooled { storage.len() * chain_bytes } else { 0 }' if pooled else ''
        driver = ROOT / 'kernel/src/drivers/virtio'
        wait = driver / 'blk_wait.rs'
        wait_module = f'#[path = "{wait}"] mod blk_wait; #[path = "{driver / "blk_config.rs"}"] mod blk_config;' if 'blk_wait::' in source else ''
        harness = (HARNESS.replace('@BLK_QUEUE@', str(driver / 'blk_queue.rs'))
                   .replace('@MMIO@', str(driver / 'mmio.rs'))
                   .replace('@LINE@', str(ROOT / 'kernel/src/sync/line.rs'))
                   .replace('@READ_FAILURE@', str(ROOT / 'kernel/src/block/read_failure.rs'))
                   .replace('@TOPOLOGY@', str(ROOT / 'kernel/src/block/topology.rs'))
                   .replace('@BLK_WAIT@', wait_module)
                   .replace('@ADMISSION_HOST@', str(Path(__file__).resolve().parent / 'fixtures/block_wait_host.rs'))
                   .replace('@ADMISSION_SOURCE@', str(driver.parent / 'block_wait.rs'))
                   .replace('@CHAIN_STORAGE@', chain_storage)
                   .replace('@WRITE_WINDOW@', write_window)
                   .replace('@RESERVE@', reserve))
        cls.tmp = tempfile.TemporaryDirectory()
        path = Path(cls.tmp.name)
        (path / 'model.rs').write_text(harness + '\n' + constants + '\n' + '\n\n'.join(parts))
        subprocess.run(['rustc', '--edition=2021', '-O', str(path / 'model.rs'), '-o', str(path / 'model')],
                       check=True, timeout=120)
        cls.model = path / 'model'

    @classmethod
    def tearDownClass(cls):
        cls.tmp.cleanup()

    def run_case(self, name):
        result = subprocess.run([str(self.model), name], capture_output=True, text=True, timeout=60)
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_report_keeps_an_interrupt_completion(self):
        self.run_case('report')

    def test_a_flush_waits_for_the_earlier_write_only(self):
        self.run_case('flush_turn')

    def test_the_next_free_chain_slot_is_the_waiting_flushs(self):
        self.run_case('flush_slot')

    def test_a_late_owner_does_not_clear_the_next_owner(self):
        self.run_case('late_clear')

    def test_contended_write_completes_when_heap_refuses_a_waiter(self):
        self.run_case('write_under_refusal')

    def test_a_killed_commit_keeps_its_place_and_a_plain_write_leaves(self):
        self.run_case('killed_commit')

    def test_a_stopped_queue_wakes_range_and_chain_writers(self):
        self.run_case('stop_wakes_writers')

    def test_a_broken_used_ring_wakes_range_and_chain_writers(self):
        self.run_case('broken_ring_wakes_writers')

    def test_pooled_write_rejects_a_stop_between_reserve_and_submit(self):
        self.run_case('stop_during_pool_copy')

    def test_each_published_batch_notifies_once_without_probing(self):
        self.run_case('notify_batches')

    def test_a_read_waits_out_a_returned_started_write(self):
        self.run_case('started_write_returns')

    def test_a_read_drains_a_started_write_left_by_its_interrupt(self):
        self.run_case('started_write_drain_left')

    def test_reset_retires_a_returned_write_but_quarantines_a_lost_write(self):
        self.run_case('started_write_reset')

    def test_started_writes_leave_half_the_chains(self):
        self.run_case('started_writes_leave_chains')


if __name__ == '__main__':
    unittest.main()
