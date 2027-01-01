#![allow(dead_code, unused_imports)] // Unused production attachment and diagnostic APIs.
extern crate alloc;
use std::sync::atomic::{fence, AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::Mutex as StdMutex;
extern crate self as log;
extern crate self as spin;
extern crate self as x86_64;

#[macro_export]
macro_rules! warn {
    ($($value:tt)*) => {{ let _ = format_args!($($value)*); }};
}

#[macro_export]
macro_rules! info {
    ($($value:tt)*) => {{ let _ = format_args!($($value)*); }};
}

pub struct Mutex<T>(StdMutex<T>);
impl<T> Mutex<T> {
    pub const fn new(value: T) -> Self {
        Self(StdMutex::new(value))
    }
    pub fn lock(&self) -> std::sync::MutexGuard<'_, T> {
        self.0.lock().unwrap()
    }
}
pub struct Once<T>(std::sync::OnceLock<T>);
impl<T> Once<T> {
    pub const fn new() -> Self {
        Self(std::sync::OnceLock::new())
    }
    pub fn get(&self) -> Option<&T> {
        self.0.get()
    }
    pub fn call_once(&self, value: impl FnOnce() -> T) -> &T {
        self.0.get_or_init(value)
    }
}
mod memory {
    pub struct Offset;
    impl Offset {
        pub fn as_u64(&self) -> u64 {
            0
        }
    }
    pub fn physical_memory_offset() -> Offset {
        Offset
    }
}

static CAN_SLEEP: AtomicBool = AtomicBool::new(true);
static ABORT: AtomicBool = AtomicBool::new(false);
static CLOCK: AtomicU64 = AtomicU64::new(1);
static SHARED_PUBLISH: AtomicBool = AtomicBool::new(false);
static REFUSE_WAITER_ALLOCATION: AtomicBool = AtomicBool::new(false);

pub mod instructions {
    pub mod interrupts {
        pub fn without_interrupts<R>(f: impl FnOnce() -> R) -> R {
            f()
        }
    }
}
mod tracing {}
mod arch_impl {
    pub mod x86_64 {
        pub mod apic {
            pub fn active() -> bool {
                false
            }
            pub fn vector_pending_state(_: u8) -> (bool, bool) {
                unreachable!()
            }
        }
        pub mod ioapic {
            pub fn route_state(_: u8) -> Option<(u32, u32)> {
                unreachable!()
            }
        }
    }
}
#[path = "block_wait_host.rs"]
mod block_wait_host;
#[path = "../../kernel/src/drivers/block_wait.rs"]
pub(crate) mod block_wait;

mod drivers {
    pub mod ahci {
        pub mod admission_wait {
            pub fn pause_write_admission() -> bool {
                crate::run_park_hook();
                true
            }
        }
    }
    pub(crate) use crate::block_wait;
    pub mod pci {
        pub struct Device;
    }
}
mod time {
    pub fn get_monotonic_time_ns() -> (u64, u64) {
        (0, crate::CLOCK.fetch_add(1, crate::Ordering::SeqCst))
    }
}
#[path = "../../kernel/src/sync/line.rs"]
mod line;
mod sync {
    pub(crate) use super::line;
    pub struct IrqSpinLock<T>(super::Mutex<T>);
    impl<T> IrqSpinLock<T> {
        pub const fn new(value: T) -> Self {
            Self(super::Mutex::new(value))
        }
        pub fn lock(&self) -> std::sync::MutexGuard<'_, T> {
            super::virtio::block::host_cases::before_masked_section();
            self.raw_lock()
        }
        pub fn try_lock(&self) -> Option<std::sync::MutexGuard<'_, T>> {
            self.0.0.try_lock().ok()
        }
        pub fn raw_lock(&self) -> std::sync::MutexGuard<'_, T> {
            self.0.lock()
        }
    }
}
mod task {
    pub mod event_queue {
        pub use crate::block_wait_host::Hooks;
    }
    pub mod park_core {
        pub use crate::block_wait_host::ParkHooks;
    }
    pub mod thread {
        pub use crate::block_wait_host::KillCustody;
    }
    pub mod waitqueue {
        pub use crate::{block_wait_host::KernelHooks, WaitQueue};
    }
    pub mod completion {
        pub use crate::Completion;
    }
    pub mod park {
        pub use crate::block_wait_host::Arrival;
        pub fn release_baseline() {}
        pub fn retake_baseline(_: ()) {}
        use crate::{Ordering, WaitQueue, CAN_SLEEP, REFUSE_WAITER_ALLOCATION};
        #[derive(PartialEq, Eq, Clone, Copy)]
        pub enum IoContext {
            Sleepable,
            EarlyBoot,
        }
        pub enum BlockSource {
            VirtioBlkPci,
        }
        pub enum WaitMode {
            Uninterruptible,
        }
        pub enum WaitEnd {
            Condition,
            Woken,
            NoMemory,
            Killed,
        }
        pub fn io_context() -> Result<IoContext, ()> {
            CAN_SLEEP
                .load(Ordering::SeqCst)
                .then_some(IoContext::Sleepable)
                .ok_or(())
        }
        pub fn completion_source_ready(_: BlockSource, _: u32) -> bool {
            true
        }
        pub fn wait(
            _: &WaitQueue,
            mut admit: impl FnMut() -> bool,
            _: Option<u64>,
            _: WaitMode,
        ) -> Result<WaitEnd, ()> {
            if admit() {
                return Ok(WaitEnd::Condition);
            }
            if REFUSE_WAITER_ALLOCATION.load(Ordering::SeqCst) {
                return Ok(WaitEnd::NoMemory);
            }
            crate::run_park_hook();
            Ok(WaitEnd::Woken)
        }
        pub fn retry_pause() { crate::run_park_hook(); }
    }
}
#[path = "../../kernel/src/block/read_failure.rs"]
pub mod read_failure;

#[path = "../../kernel/src/block/topology.rs"]
pub mod topology;

mod block {
    pub use crate::{read_failure, topology};
    pub enum HardwareDisk {
        Virtio(usize),
    }
    pub fn hardware_disk_read_only(_: HardwareDisk) -> bool {
        false
    }
    pub fn hardware_write_allowed(_: HardwareDisk, _: u64, _: usize) -> bool {
        true
    }
}

static PARK_HOOK: StdMutex<Option<fn()>> = StdMutex::new(None);
fn run_park_hook() {
    let hook = PARK_HOOK.lock().unwrap().expect("unexpected park");
    hook();
}
pub struct WaitQueue;
impl WaitQueue {
    pub const fn new() -> Self {
        Self
    }
    pub fn notify_all(&self) {}
}

/// Completions are delivered by running the device and its interrupt
/// handler when a waiter finds its token missing.
pub struct Completion {
    token: StdMutex<u32>,
}
impl Completion {
    pub const fn new() -> Self {
        Self {
            token: StdMutex::new(0),
        }
    }
    pub fn reset(&self) {
        *self.token.lock().unwrap() = 0;
    }
    pub fn complete(&self, token: u32) {
        *self.token.lock().unwrap() = token;
    }
    pub fn completed_token(&self) -> u32 {
        *self.token.lock().unwrap()
    }
    pub fn wait_timeout_uninterruptible(&self, token: u32, _: u64) -> Result<bool, i32> {
        if self.completed_token() != token {
            virtio::block::host_cases::complete_device_request();
        }
        Ok(self.completed_token() == token)
    }
}

#[path = "../../kernel/src/drivers/virtio/blk_queue.rs"]
mod blk_queue;
#[path = "../../kernel/src/drivers/virtio/blk_config.rs"]
mod blk_config;
#[path = "../../kernel/src/drivers/virtio/blk_wait.rs"]
mod blk_wait;
#[path = "../../kernel/src/drivers/virtio/scsi_command.rs"]
mod scsi_command;
#[path = "../../kernel/src/drivers/virtio/queue_layout.rs"]
mod queue_layout;
#[path = "virtio_blk_pci_host_modules.rs"]
mod virtio;
