"""Force slot contention through the production x86 admission loop."""
from pathlib import Path
import os
import subprocess
import tempfile
import unittest

from ahci_poller_race_test import function
from virtio_blk_mmio_driver_test import item

ROOT = Path(os.environ.get("AHCI_ROOT") or Path(__file__).resolve().parents[1])

HARNESS = r'''
use std::cell::Cell;
use std::sync::{Mutex, MutexGuard, atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering}};
#[allow(unused_imports)]
use per_cpu as io_cpu;
use read_failure::AhciReadError;

#[allow(dead_code)]
#[path = "READ_FAILURE"] pub mod read_failure;
// The production decision `begin_port_io` calls (drivers/ahci/admission.rs).
#[allow(dead_code)]
#[path = "ADMISSION"] mod admission;
use admission::Admission;
use task::park_core::IoContext;
WAIT_MODULE

const AHCI_TIMEOUT_SECS: u64 = 5;
static AHCI_IRQ: AtomicU8 = AtomicU8::new(1);
fn poller_on_this_cpu() -> bool { HAS_POLLER.with(Cell::get) }
COMPLETION_READY
const OWNER_WITHOUT_TID: u64 = u64::MAX;
const PORT_READY: u8 = 0;
static PORT_RECOVERY: [AtomicU8; 1] = [AtomicU8::new(PORT_READY)];
static PORT_LINK_CHANGED: [AtomicBool; 1] = [AtomicBool::new(false)];
static AHCI_ABAR: AtomicU64 = AtomicU64::new(0);
fn ensure_port_ready(_: u64, _: usize) -> Result<(), &'static str> { panic!("unexpected recovery") }
// The driver's guard type for the port section (`sync::SpinLockGuard` there).
type PortIoGuard = MutexGuard<'static, ()>;
static PORT_IO_OWNER: [AtomicU64; 1] = [AtomicU64::new(21)];
static PORT_OWNED_SINCE_NS: [AtomicU64; 1] = [AtomicU64::new(0)];
static PORT_IO_LOCK: [PortLock; 1] = [PortLock(Mutex::new(()))];
static PORT_IO_WAITERS: [task::waitqueue::Queue; 1] = [task::waitqueue::Queue];
static AHCI_CONTROLLER: PortControllerLock = PortControllerLock(Mutex::new(Some(Controller)));
static DISK: Mutex<[u8; 512]> = Mutex::new([0; 512]);
const DMA_BUFFER_BYTES: usize = 512;

struct PortControllerLock(Mutex<Option<Controller>>);
impl PortControllerLock {
    fn lock(&self) -> MutexGuard<'_, Option<Controller>> { self.0.lock().unwrap() }
}
struct Controller;
struct CmdToken([u8; 512]);
impl Controller {
    fn setup_write_sectors(&self, port: usize, _: usize, sector: u64, bytes: &[u8], _: usize, io: IoContext)
        -> Result<CmdToken, &'static str> {
        assert_eq!((port, sector, io), (0, 0, IoContext::Sleepable));
        assert_eq!(PORT_IO_OWNER[port].load(Ordering::Acquire), 26);
        Ok(CmdToken(bytes.try_into().unwrap()))
    }
}
fn wait_cmd_slot0(token: CmdToken) -> Result<(), &'static str> {
    let _port = PORT_IO_LOCK[0].lock(); // setup released the port lock
    *DISK.lock().unwrap() = token.0;
    Ok(())
}
struct Device { port_num: usize, dma_index: usize, stats: () }
// The disk statistics, which admission does not read (block/stats.rs).
enum Kind { Write }
struct Request;
impl Request {
    fn begin(_: (), Kind::Write: Kind) -> Self { Self }
    fn completed(self, bytes: usize) { assert_eq!(bytes, 512); }
}
impl Device {
    fn is_read_only(&self) -> bool { false }
    fn num_blocks(&self) -> u64 { 1 }
    fn block_size(&self) -> usize { 512 }
    WRITE_BLOCKS
}

#[derive(Debug, PartialEq, Eq)]
pub enum BlockError { OutOfMemory, Timeout, AhciRead(AhciReadError), DeviceNotReady, OutOfBounds, IoError, KillClaimed }

struct PortLock(Mutex<()>);
impl PortLock {
    fn lock(&self) -> MutexGuard<'_, ()> { self.0.try_lock().unwrap() }
}
fn io_tid() -> Option<u64> { task::scheduler::current_thread_id() }
thread_local! {
    static BRAKES: Cell<u32> = const { Cell::new(0) };
    static WAITED: Cell<u32> = const { Cell::new(0) };
    static NOW: Cell<u64> = const { Cell::new(0) };
    static RELEASE: Cell<bool> = const { Cell::new(true) };
    static REFUSE_WAITER_ALLOCATION: Cell<bool> = const { Cell::new(false) };
    static HIGH_PRIORITY_WRITER: Cell<bool> = const { Cell::new(false) };
    static SAW_INVERSION: Cell<bool> = const { Cell::new(false) };
    static IRQS: Cell<bool> = const { Cell::new(false) };
    static BASELINE: Cell<u32> = const { Cell::new(0) };
    static TID: Cell<u64> = const { Cell::new(26) };
    static HAS_POLLER: Cell<bool> = const { Cell::new(false) };
    static REFUSE_CONTEXT: Cell<bool> = const { Cell::new(false) };
    static RECEIPTS: Cell<u32> = const { Cell::new(0) };
}
unsafe fn arch_disable_interrupts() { IRQS.with(|v| v.set(false)); }
mod irq_safe_mutex {
    pub struct IrqState(bool);
    impl IrqState {
        pub fn save_and_mask() -> Self { Self(super::IRQS.with(|v| v.replace(false))) }
        pub fn restore(&self) { super::IRQS.with(|v| v.set(self.0)); }
    }
}
pub mod per_cpu {
    pub fn context_count() -> u32 { super::BRAKES.with(|v| v.get()) }
    pub fn preemption_hold() { super::BRAKES.with(|v| v.set(v.get() + 1)); }
    pub fn preemption_release() { super::BRAKES.with(|v| v.set(v.get() - 1)); }
    pub fn in_irq_context() -> bool { false }
}
pub mod time {
    pub fn get_monotonic_time_ns() -> (u64, u64) {
        (super::NOW.with(|v| v.get()), 0)
    }
}
pub mod block {
    pub use crate::read_failure;
    pub enum HardwareDisk { Ahci(usize) }
    pub fn hardware_write_allowed(_: HardwareDisk, _: u64, _: usize) -> bool { true }
    pub mod cache_kernel {
        pub fn park_for_wait_retry() { panic!("unexpected retry"); }
    }
}
pub mod task {
    pub mod usage { pub fn io(_: bool, _: usize) {} }
    pub mod thread {
        BLOCK_WAIT_THREAD
        pub enum ThreadState { BlockedOnIO }
        pub fn current_wait_must_unwind() -> bool { false }
    }
    BLOCK_WAIT_EVENT_QUEUE
    pub mod scheduler {
        pub fn current_thread_id() -> Option<u64> { Some(super::super::TID.with(std::cell::Cell::get)) }
    }
    // The park contract's classification as admission relies on it
    // (task::park_core::classify, checked itself in tools/park-host-tests):
    // a context may park when its depth is its baseline.
    pub mod park_core {
        BLOCK_WAIT_WORD
        #[derive(Clone, Copy, Default)]
        pub struct ContextInputs { pub depth: u32, pub baseline: u32 }
        #[derive(Clone, Copy)]
        pub enum ParkContext { Sleepable, Atomic, EarlyBoot }
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum IoContext { Sleepable, EarlyBoot }
        pub const fn classify(inputs: ContextInputs) -> ParkContext {
            if inputs.depth == inputs.baseline { ParkContext::Sleepable } else { ParkContext::Atomic }
        }
        pub const fn io_rule(context: ParkContext, token_held: bool) -> Result<IoContext, ParkContext> {
            match context {
                ParkContext::Sleepable => Ok(IoContext::Sleepable),
                ParkContext::EarlyBoot if token_held => Ok(IoContext::EarlyBoot),
                refused => Err(refused),
            }
        }
    }
    // The park contract as `begin_port_io` relies on it (task::park, E2.2;
    // its own rules are checked in tools/park-host-tests): a context may park
    // when its depth is its baseline, and a wait returns at the entry depth.
    pub mod park {
        BLOCK_WAIT_ARRIVAL
        pub fn context_inputs() -> super::park_core::ContextInputs {
            super::park_core::ContextInputs { depth: crate::per_cpu::context_count() + u32::from(crate::REFUSE_CONTEXT.with(Cell::get)), baseline: crate::BASELINE.with(|v| v.get()) }
        }
        // The scheduler dispatches: the early-boot token is revoked.
        pub fn early_boot_io_held() -> bool { false }
        pub fn record_io_refusal(_: super::park_core::ParkContext) {
            crate::RECEIPTS.with(|v| v.set(v.get() + 1));
        }
        use crate::{AHCI_TIMEOUT_SECS, BASELINE, NOW, PORT_IO_LOCK, RELEASE, REFUSE_WAITER_ALLOCATION, WAITED};
        use crate::per_cpu::*;

        #[derive(Debug, PartialEq)]
        pub enum ParkError { NotSleepable }
        #[allow(dead_code)]
        pub enum WaitEnd { Condition, Woken, Timeout, Interrupted(i32), Killed, NoMemory }
        pub enum WaitMode { Uninterruptible }
        pub fn require_sleepable() -> Result<(), ParkError> {
            if context_count() == BASELINE.with(|v| v.get()) { Ok(()) } else { Err(ParkError::NotSleepable) }
        }
        pub fn wait(
            _: &super::waitqueue::Queue,
            mut done: impl FnMut() -> bool,
            deadline: Option<u64>,
            _: WaitMode,
        ) -> Result<WaitEnd, ParkError> {
            require_sleepable()?;
            assert_eq!(deadline, Some(AHCI_TIMEOUT_SECS * 1_000_000_000));
            assert!(!done(), "the port is still owned when the wait begins");
            if REFUSE_WAITER_ALLOCATION.with(Cell::get) {
                return Ok(WaitEnd::NoMemory);
            }
            let irqs = crate::irq_safe_mutex::IrqState::save_and_mask();
            let released = release_baseline();
            let end = owner_runs();
            // The sleep temporarily enables IRQs.
            unsafe { crate::arch_disable_interrupts() };
            retake_baseline(released);
            irqs.restore();
            Ok(end)
        }

        use std::cell::Cell;
        pub fn release_baseline() -> u32 { crate::BRAKES.with(|v| v.replace(0)) }
        pub fn retake_baseline(depth: u32) { crate::BRAKES.with(|v| v.set(depth)); }
        pub fn retry_pause() {
            assert_eq!(context_count(), 0, "the owner needs to run");
            crate::IRQS.with(|v| v.set(true));
            if crate::HIGH_PRIORITY_WRITER.with(Cell::get) {
                // Both threads are pinned here. A tick picks the runnable
                // FIFO writer ahead of the SCHED_OTHER owner.
                crate::SAW_INVERSION.with(|v| v.set(true));
                NOW.with(|v| v.set(AHCI_TIMEOUT_SECS));
                WAITED.with(|v| v.set(v.get() + 1));
            } else {
                owner_runs();
            }
        }

        pub(super) fn owner_runs() -> WaitEnd {
            let entry = context_count();
            let port = PORT_IO_LOCK[0].lock();
            let end = if RELEASE.with(|v| v.get()) {
                crate::end_port_io(0, port);
                WaitEnd::Woken
            } else {
                NOW.with(|v| v.set(AHCI_TIMEOUT_SECS));
                WaitEnd::Timeout
            };
            WAITED.with(|v| v.set(v.get() + 1));
            assert_eq!(context_count(), entry);
            end
        }
    }
    pub mod waitqueue {
        BLOCK_WAIT_HOOKS
        pub struct Queue;
        impl Queue { pub fn notify_one(&self) {} }
    }
}

#[test]
fn preemptible_reader_parks_and_preserves_caller_brake() {
    // A kernel thread at depth 0, and a syscall holding its brake as its
    // baseline.
    for count in [0, 1] {
        PORT_IO_OWNER[0].store(21, Ordering::Release);
        BRAKES.with(|v| v.set(count));
        BASELINE.with(|v| v.set(count));
        let (_guard, io) = begin_port_io(0, true).unwrap();
        assert_eq!(io, IoContext::Sleepable);
        assert_eq!(PORT_IO_OWNER[0].load(Ordering::Acquire), 26);
        assert_eq!(per_cpu::context_count(), count);
        assert_eq!(WAITED.with(|v| v.get()), count + 1);
    }
}

#[test]
fn busy_port_past_deadline_restores_caller_brake() {
    RELEASE.with(|v| v.set(false));
    PORT_IO_OWNER[0].store(21, Ordering::Release);
    assert_eq!(begin_port_io(0, true).unwrap_err(), (AhciReadError::AdmissionTimeout, 21));
    assert_eq!(WAITED.with(|v| v.get()), 1);
    assert_eq!(per_cpu::context_count(), 0);
}

/// E2.4 (design §6): a kernel thread holding a level beyond its baseline may
/// not do block I/O. It is refused with a receipt, whatever the port's state,
/// rather than sleeping with the level held or polling.
#[test]
fn a_context_holding_a_level_is_refused_with_a_receipt() {
    for owner in [21, 0] {
        PORT_IO_OWNER[0].store(owner, Ordering::Release);
        BRAKES.with(|v| v.set(1));
        BASELINE.with(|v| v.set(0));
        RECEIPTS.with(|v| v.set(0));
        assert_eq!(begin_port_io(0, true).unwrap_err(), (AhciReadError::NotSleepable, owner));
        assert_eq!(WAITED.with(|v| v.get()), 0);
        assert_eq!(RECEIPTS.with(|v| v.get()), 1);
        assert_eq!(PORT_IO_OWNER[0].load(Ordering::Acquire), owner, "the port was not taken");
        assert_eq!(per_cpu::context_count(), 1);
    }
}

#[test]
fn contended_publication_write_completes_when_heap_refuses_a_waiter() {
    PORT_IO_OWNER[0].store(21, Ordering::Release);
    BRAKES.with(|v| v.set(1));
    BASELINE.with(|v| v.set(1));
    REFUSE_WAITER_ALLOCATION.with(|refuse| refuse.set(true));
    let written = Device { port_num: 0, dma_index: 0, stats: () }.write_blocks(0, 1, &[0xa5; 512]);
    REFUSE_WAITER_ALLOCATION.with(|refuse| refuse.set(false));
    assert_eq!(written, Ok(()));
    assert_eq!(*DISK.lock().unwrap(), [0xa5; 512]);
    assert_eq!(PORT_IO_OWNER[0].load(Ordering::Acquire), 0);
    assert_eq!(WAITED.with(Cell::get), 1);
    assert_eq!(per_cpu::context_count(), 1);
    assert!(!IRQS.with(Cell::get));
}

/// A kill ends a writer's wait for the port, which is no answer from the disk,
/// but not in a commit's section: that writer sleeps until the port is free.
#[test]
fn a_kill_ends_a_writers_wait_outside_a_commits_section() {
    BRAKES.with(|v| v.set(1));
    BASELINE.with(|v| v.set(1));
    task::thread::KILLED.set(true);
    let device = Device { port_num: 0, dma_index: 0, stats: () };
    PORT_IO_OWNER[0].store(21, Ordering::Release);
    assert_eq!(device.write_blocks(0, 1, &[0x11; 512]), Err(BlockError::KillClaimed));
    assert_eq!(WAITED.with(Cell::get), 0);
    let section = task::thread::KillCustody::try_enter();
    assert_eq!(device.write_blocks(0, 1, &[0xc3; 512]), Ok(()));
    assert_eq!(WAITED.with(Cell::get), 1);
    assert_eq!(*DISK.lock().unwrap(), [0xc3; 512]);
    drop(section);
}

#[test]
fn pinned_fifo_writer_sleeps_so_the_port_owner_can_complete() {
    PORT_IO_OWNER[0].store(21, Ordering::Release);
    BRAKES.with(|v| v.set(1));
    BASELINE.with(|v| v.set(1));
    HIGH_PRIORITY_WRITER.with(|v| v.set(true));
    let written = Device { port_num: 0, dma_index: 0, stats: () }.write_blocks(0, 1, &[0x5a; 512]);
    assert_eq!(written, Ok(()), "the pinned slot owner must get CPU time before the deadline");
    assert_eq!(*DISK.lock().unwrap(), [0x5a; 512]);
    assert_eq!(PORT_IO_OWNER[0].load(Ordering::Acquire), 0);
    assert_eq!(WAITED.with(Cell::get), 1);
    assert!(!SAW_INVERSION.with(Cell::get), "the writer stayed runnable");
    assert_eq!(per_cpu::context_count(), 1);
    assert!(!IRQS.with(Cell::get));
}
WAKE_HANDOFF_CASE
KILLED_PLACE_CASE

'''

WAKE_HANDOFF_CASE = r'''
#[test]
fn a_writer_leaving_a_free_port_hands_off_its_wake() {
    use std::sync::mpsc::sync_channel;
    use std::time::Duration;

    for (refuse_context, expected) in [
        (false, AhciReadError::CompletionNotReady),
        (true, AhciReadError::NotSleepable),
    ] {
        AHCI_IRQ.store(0, Ordering::Relaxed);
        PORT_IO_OWNER[0].store(21, Ordering::Release);
        std::thread::scope(|scope| {
            let (parked, notice) = sync_channel(2);
            let spawn_writer = |tid, has_poller| {
                let parked = parked.clone();
                let (resume, scheduled) = sync_channel(1);
                let writer = scope.spawn(move || {
                    TID.with(|value| value.set(tid));
                    HAS_POLLER.with(|value| value.set(has_poller));
                    task::waitqueue::on_sleep(move || {
                        parked.send(tid).unwrap();
                        scheduled.recv_timeout(Duration::from_secs(5)).expect("writer was never scheduled");
                        REFUSE_CONTEXT.with(|value| value.set(tid == 26 && refuse_context));
                    });
                    let (guard, _) = begin_port_io(0, false)?;
                    end_port_io(0, guard);
                    Ok(())
                });
                assert_eq!(notice.recv_timeout(Duration::from_secs(5)).unwrap(), tid);
                (resume, writer)
            };
            let (resume_first, first) = spawn_writer(26, false);
            let (resume_second, second) = spawn_writer(27, true);
            end_port_io(0, PORT_IO_LOCK[0].lock());
            resume_first.send(()).unwrap();
            let first_result = first.join();
            let free_after_first = PORT_IO_OWNER[0].load(Ordering::Acquire) == 0;
            let second_woken = !task::waitqueue::blocked(27);
            // Drain the second waiter even when the original wake was lost,
            // so its stack node is unlinked before checking the regression.
            if !second_woken {
                PORT_WRITE_WAITERS[0].wake_one();
            }
            resume_second.send(()).unwrap();
            let second_result = second.join();

            AHCI_IRQ.store(1, Ordering::Relaxed);
            assert_eq!(first_result.unwrap(), Err((expected, 0)));
            assert!(free_after_first);
            assert!(second_woken, "the first writer left the port free with the second still blocked");
            assert_eq!(second_result.unwrap(), Ok(()));
        });
        assert_eq!(PORT_IO_OWNER[0].load(Ordering::Acquire), 0);
    }
}
'''

KILLED_PLACE_CASE = r'''
/// Three commands of three seconds each. A commit's writer waits behind the
/// first, a plain writer comes after it, and a kill wakes the commit's writer
/// before the first command ends. It keeps its place, so it gets the port at
/// three seconds. At the tail it would get it at six, past its deadline, and
/// the mount would take that for a failed disk.
#[test]
fn a_killed_commit_keeps_its_place_behind_a_slow_command() {
    use std::sync::mpsc::sync_channel;
    use std::time::Duration;
    const LIMIT: Duration = Duration::from_secs(5);

    AHCI_IRQ.store(1, Ordering::Relaxed);
    PORT_IO_OWNER[0].store(21, Ordering::Release);
    std::thread::scope(|scope| {
        let (parked, notice) = sync_channel(4);
        let spawn_writer = |tid, now, commit: bool| {
            let parked = parked.clone();
            let (resume, scheduled) = sync_channel::<u64>(2);
            let writer = scope.spawn(move || {
                TID.set(tid);
                NOW.set(now);
                let section = commit.then(|| task::thread::KillCustody::try_enter().unwrap());
                task::waitqueue::on_sleep(move || {
                    parked.send(tid).unwrap();
                    NOW.set(scheduled.recv_timeout(LIMIT).expect("writer was never scheduled"));
                    if commit {
                        task::thread::KILLED.set(true);
                        task::waitqueue::kill_wakes(tid);
                        task::waitqueue::on_sleep(move || {
                            parked.send(tid).unwrap();
                            NOW.set(scheduled.recv_timeout(LIMIT).expect("writer was never scheduled"));
                        });
                    }
                });
                let result = begin_port_io(0, false).map(|(guard, _)| end_port_io(0, guard));
                drop(section);
                result
            });
            assert_eq!(notice.recv_timeout(LIMIT).unwrap(), tid);
            (resume, writer)
        };
        let commit = spawn_writer(26, 0, true);
        let plain = spawn_writer(27, 2, false);
        commit.0.send(2).unwrap();
        assert_eq!(notice.recv_timeout(LIMIT).unwrap(), 26, "the commit's writer sleeps again");
        end_port_io(0, PORT_IO_LOCK[0].lock());
        let commit_first = !task::waitqueue::blocked(26);
        assert_ne!(commit_first, !task::waitqueue::blocked(27), "one release wakes one writer");
        // Whoever was woken has the port until six seconds.
        let (first, second) = if commit_first { (commit, plain) } else { (plain, commit) };
        first.0.send(3).unwrap();
        let first = first.1.join().unwrap();
        second.0.send(6).unwrap();
        let second = second.1.join().unwrap();
        assert_eq!((commit_first, first, second), (true, Ok(()), Ok(())));
    });
    assert_eq!(PORT_IO_OWNER[0].load(Ordering::Acquire), 0);
}
'''

BLOCK_WAIT = {
    'MODULE': r'''
#[allow(dead_code)] // Only AHCI's single-slot wake is driven by this fixture.
#[path = "BLOCK_WAIT_SOURCE"] mod block_wait;
use block_wait::AdmissionWait;
static PORT_WRITE_WAITERS: [AdmissionWait; 1] = [AdmissionWait::new()];
mod sync {
    pub struct IrqSpinLock<T>(std::sync::Mutex<T>);
    impl<T> IrqSpinLock<T> {
        pub const fn new(value: T) -> Self { Self(std::sync::Mutex::new(value)) }
        pub fn lock(&self) -> std::sync::MutexGuard<'_, T> { self.0.try_lock().unwrap() }
        pub fn try_lock(&self) -> Option<std::sync::MutexGuard<'_, T>> { self.0.try_lock().ok() }
    }
}
''',
    'THREAD': r'''
        // The writer is in its syscall's section, and in as many more as it opens.
        thread_local! {
            static SECTIONS: std::cell::Cell<u64> = const { std::cell::Cell::new(1) };
            pub static KILLED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
        }
        pub struct KillCustody(u64);
        impl KillCustody {
            pub fn try_enter() -> Option<Self> { Some(Self(SECTIONS.replace(SECTIONS.get() + 1))) }
            pub fn kill_ends_wait(&self) -> bool { KILLED.get() && self.0 <= 1 }
        }
        impl Drop for KillCustody { fn drop(&mut self) { SECTIONS.set(SECTIONS.get() - 1) } }
''',
    'ARRIVAL': r'''
        #[derive(Clone, Copy)]
        pub enum Arrival { Killed }
''',
    'WORD': r'''
        use std::sync::atomic::{AtomicBool, Ordering};
        pub struct WaitWord(AtomicBool);
        impl WaitWord {
            pub const fn new() -> Self { Self(AtomicBool::new(false)) }
            pub fn begin(&self) -> u64 { self.0.store(false, Ordering::Relaxed); 1 }
            pub fn arrive(&self, _: u64, _: super::park::Arrival) { self.wake(); }
            pub fn commit(&self, _: u64) -> Result<(), ()> {
                if self.0.load(Ordering::Relaxed) { Err(()) } else { Ok(()) }
            }
            pub fn finish(&self, _: u64) {}
            pub fn wake(&self) { self.0.store(true, Ordering::Relaxed); }
        }
        pub trait ParkHooks {
            fn word(&self) -> Option<&'static WaitWord>;
            fn set_irqs(&self, enabled: bool);
            fn sleep(&self);
        }
''',
    'EVENT_QUEUE': r'''
    pub mod event_queue {
        pub trait Hooks {
            fn current_tid(&self) -> Option<u64>;
            fn mask_irqs(&self) -> crate::irq_safe_mutex::IrqState;
            fn restore_irqs(&self, saved: crate::irq_safe_mutex::IrqState);
            fn publish_blocked(&self, tid: u64, deadline: Option<u64>, site: usize) -> bool;
            fn end_wait(&self, tid: u64);
            fn wake_task(&self, tid: u64);
            fn wake_from_interrupt(&self, tid: u64);
        }
    }
''',
    'HOOKS': r'''
        use super::{event_queue::Hooks, park_core::{ParkHooks, WaitWord}};
        use std::sync::atomic::{AtomicBool, Ordering};
        static WORDS: [WaitWord; 2] = [const { WaitWord::new() }; 2];
        static BLOCKED: [AtomicBool; 2] = [const { AtomicBool::new(false) }; 2];
        thread_local! {
            static ON_SLEEP: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = Default::default();
        }
        pub fn on_sleep(hook: impl FnOnce() + 'static) {
            ON_SLEEP.with(|slot| *slot.borrow_mut() = Some(Box::new(hook)));
        }
        /// A kill makes a sleeping thread runnable and leaves it on its queue.
        pub fn kill_wakes(tid: u64) { assert!(BLOCKED[(tid - 26) as usize].swap(false, Ordering::Release)); }
        pub fn blocked(tid: u64) -> bool { BLOCKED[(tid - 26) as usize].load(Ordering::Acquire) }
        pub struct KernelHooks;
        impl Hooks for KernelHooks {
            fn current_tid(&self) -> Option<u64> { super::scheduler::current_thread_id() }
            fn mask_irqs(&self) -> crate::irq_safe_mutex::IrqState {
                crate::irq_safe_mutex::IrqState::save_and_mask()
            }
            fn restore_irqs(&self, saved: crate::irq_safe_mutex::IrqState) { saved.restore(); }
            fn publish_blocked(&self, tid: u64, deadline: Option<u64>, _: usize) -> bool {
                assert_eq!(deadline, None, "admission must stay off the scheduler timer heap");
                assert!(!BLOCKED[(tid - 26) as usize].swap(true, Ordering::Release));
                true
            }
            fn end_wait(&self, tid: u64) { BLOCKED[(tid - 26) as usize].store(false, Ordering::Release); }
            fn wake_task(&self, tid: u64) {
                let index = (tid - 26) as usize;
                WORDS[index].wake();
                assert!(BLOCKED[index].swap(false, Ordering::Release));
            }
            fn wake_from_interrupt(&self, tid: u64) { self.wake_task(tid); }
        }
        impl ParkHooks for KernelHooks {
            fn word(&self) -> Option<&'static WaitWord> { Some(&WORDS[(self.current_tid()? - 26) as usize]) }
            fn set_irqs(&self, enabled: bool) { crate::IRQS.with(|v| v.set(enabled)); }
            fn sleep(&self) {
                assert_eq!(crate::per_cpu::context_count(), 0);
                let tid = self.current_tid().unwrap();
                assert!(blocked(tid), "the writer must leave the run queue");
                self.set_irqs(true);
                if let Some(hook) = ON_SLEEP.with(|slot| slot.borrow_mut().take()) {
                    hook();
                } else {
                    super::park::owner_runs();
                }
                assert!(!blocked(tid), "the blocked writer must receive a wake before resuming");
            }
        }
''',
}


class AhciAdmission(unittest.TestCase):
    def test_x86_slot_contention_from_preemptible_thread(self):
        path = ROOT / 'kernel/src/drivers/ahci/mod.rs'
        source = path.read_text()
        start = source.index('/// Acquire exclusive ownership of a port')
        end = source.index('fn end_port_io(', start)
        admission = source[start:end].removesuffix('#[inline]\n')
        # Select the x86 Rust branches while running the fake scheduler on the host.
        admission = admission.replace('#[cfg(target_arch = "x86_64")]', '')
        admission = admission.replace('#[cfg(target_arch = "aarch64")]', '#[cfg(any())]')
        harness = HARNESS.replace('READ_FAILURE', str(ROOT / 'kernel/src/block/read_failure.rs'))
        retry = ROOT / 'kernel/src/drivers/ahci/admission_wait.rs'
        wait_module = (
            f'#[path = "{retry}"] mod admission_wait;\nuse admission_wait::pause_write_admission;'
            if retry.is_file() else ''
        )
        common_wait = ROOT / 'kernel/src/drivers/block_wait.rs'
        if common_wait.is_file():
            wait_module = BLOCK_WAIT['MODULE'].replace('BLOCK_WAIT_SOURCE', str(common_wait))
        harness = harness.replace('WAIT_MODULE', wait_module)
        for name in ('THREAD', 'ARRIVAL', 'WORD', 'EVENT_QUEUE', 'HOOKS'):
            harness = harness.replace(f'BLOCK_WAIT_{name}', BLOCK_WAIT[name] if common_wait.is_file() else '')
        harness = harness.replace('WAKE_HANDOFF_CASE', WAKE_HANDOFF_CASE if common_wait.is_file() else '')
        harness = harness.replace('KILLED_PLACE_CASE', KILLED_PLACE_CASE if common_wait.is_file() else '')
        completion = item(source, 'fn completion_ready_here(', optional=True)
        harness = harness.replace('COMPLETION_READY', completion or
                                  'fn completion_ready_here() -> bool { AHCI_IRQ.load(Ordering::Relaxed) != 0 || poller_on_this_cpu() }')
        harness = harness.replace('ADMISSION', str(ROOT / 'kernel/src/drivers/ahci/admission.rs'))
        harness = harness.replace('WRITE_BLOCKS', function(source, 'write_blocks'))
        admission += '\n' + '\n'.join(function(source, name) for name in ('end_port_io', 'write_admission_error'))
        with tempfile.TemporaryDirectory() as scratch:
            test = Path(scratch) / 'admission.rs'
            binary = test.with_suffix('')
            test.write_text(harness + admission)
            subprocess.run(['rustc', '--edition=2021', '--test', '-Dwarnings', str(test), '-o', str(binary)],
                           check=True)
            result = subprocess.run([str(binary), '--test-threads=1'], capture_output=True, text=True)
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)


if __name__ == '__main__':
    unittest.main()
