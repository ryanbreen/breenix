// Force the checked waitqueue's outcomes while exercising the real wait callers.
extern crate self as spin;
extern crate self as log;

macro_rules! model_warn {
    ($($arg:tt)*) => { let _ = format_args!($($arg)*); };
}
pub(crate) use model_warn as warn;

use std::cell::{Cell, RefCell};
use std::sync::OnceLock;

pub struct Once<T>(OnceLock<T>);
impl<T> Once<T> {
    pub const fn new() -> Self {
        Self(OnceLock::new())
    }
    pub fn get(&self) -> Option<&T> {
        self.0.get()
    }
    pub fn call_once(&self, init: impl FnOnce() -> T) -> &T {
        self.0.get_or_init(init)
    }
}

thread_local! {
    static BRAKE: Cell<u32> = const { Cell::new(0) };
    static IRQ_ENABLED: Cell<bool> = const { Cell::new(true) };
    static CPU: Cell<u64> = const { Cell::new(0) };
    static TID: Cell<u64> = const { Cell::new(7) };
    static MIGRATE_TO: Cell<Option<u64>> = const { Cell::new(None) };
    static KILL_DURING_PREPARE: Cell<bool> = const { Cell::new(false) };
    static KILL_PENDING: Cell<bool> = const { Cell::new(false) };
    /// The kill-custody sections the thread is in: one, its syscall's.
    static SECTIONS: Cell<u32> = const { Cell::new(1) };
    /// The lock's holder lets it go while the thread sleeps.
    static RELEASE_IN_SLEEP: Cell<bool> = const { Cell::new(false) };
    static HALTS: Cell<u32> = const { Cell::new(0) };
    static PREPARES: Cell<u32> = const { Cell::new(0) };
    static HOLDER: RefCell<Option<fs::mount_lock::MountGuard<'static, u32>>> =
        const { RefCell::new(None) };
}

pub mod per_cpu {
    pub fn context_count() -> u32 {
        super::BRAKE.with(|count| count.get())
    }
    pub fn preemption_hold() {
        super::BRAKE.with(|count| count.set(count.get() + 1));
    }
    pub fn preemption_release() {
        super::BRAKE.with(|count| count.set(count.get() - 1));
    }
    pub fn in_irq_context() -> bool {
        false
    }
}
pub use per_cpu as per_cpu_aarch64;

pub mod arch_impl {
    pub mod aarch64 {
        pub mod cpu {
            pub fn interrupts_enabled() -> bool {
                true
            }
        }
        pub mod timer_interrupt {
            pub fn is_initialized() -> bool {
                true
            }
        }
    }
}

pub fn arch_without_interrupts<T>(f: impl FnOnce() -> T) -> T {
    let enabled = IRQ_ENABLED.replace(false);
    let result = f();
    IRQ_ENABLED.set(enabled);
    run_pending_migration();
    result
}

fn run_pending_migration() {
    if IRQ_ENABLED.get() && per_cpu::context_count() == 0 {
        if let Some(cpu) = MIGRATE_TO.take() {
            CPU.set(cpu);
        }
    }
}
pub fn arch_halt_with_interrupts() {
    assert_eq!(per_cpu::context_count(), 0, "the owner may need this CPU");
    HALTS.with(|count| count.set(count.get() + 1));
    HOLDER.with(|holder| drop(holder.borrow_mut().take()));
}

pub mod time {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NOW: AtomicU64 = AtomicU64::new(1);
    pub fn get_monotonic_time_ns() -> (u64, u64) {
        (0, NOW.fetch_add(100, Ordering::Relaxed))
    }
}
pub mod memory {
    pub mod zone {
        #[derive(Clone, Copy)]
        pub struct Want;
    }
    pub mod kmem {
        pub struct ReclaimCtx;
        pub struct Shrinker;
        impl Shrinker {
            pub const fn new(
                _: &str,
                _: u32,
                _: fn() -> usize,
                _: fn(usize, ReclaimCtx) -> usize,
            ) -> Self {
                Self
            }
        }
        pub fn register_shrinker(_: &Shrinker) {}
    }
    pub mod frame_allocator {
        pub struct Stats {
            pub total_bytes: u64,
        }
        pub fn memory_stats() -> Stats {
            Stats { total_bytes: 0 }
        }
        pub fn usable_by(_: super::zone::Want, _: u64) -> bool {
            unreachable!("the wait fixture owns no frames")
        }
    }
}
pub mod process {
    use std::sync::atomic::{AtomicU64, Ordering};

    const PM_LOCK_OWNER_NONE: u64 = u64::MAX;
    static OWNER_CPU: AtomicU64 = AtomicU64::new(PM_LOCK_OWNER_NONE);
    static PROCESS_MANAGER_OWNER_TID: AtomicU64 = AtomicU64::new(PM_LOCK_OWNER_NONE);

    struct OwnerCpu;
    static PROCESS_MANAGER_OWNER_CPU: OwnerCpu = OwnerCpu;
    impl OwnerCpu {
        fn load(&self, ordering: Ordering) -> u64 {
            let sampled = OWNER_CPU.load(ordering);
            if super::MIGRATE_TO.get().is_some() {
                // The remote holder releases after the load. The requesting
                // thread can then resume on that CPU if the mask permits it.
                PROCESS_MANAGER_OWNER_TID.store(PM_LOCK_OWNER_NONE, Ordering::Relaxed);
                OWNER_CPU.store(PM_LOCK_OWNER_NONE, Ordering::Release);
                super::run_pending_migration();
            }
            sampled
        }
    }

    pub fn hold(cpu: u64, tid: u64) {
        PROCESS_MANAGER_OWNER_TID.store(tid, Ordering::Relaxed);
        OWNER_CPU.store(cpu, Ordering::Release);
    }

    pub fn current_process_manager_cpu() -> u64 {
        super::CPU.get()
    }

    pub fn current_process_manager_tid() -> u64 {
        super::TID.get()
    }

    #[allow(dead_code)] // The assertion reads the entire owner snapshot.
    #[path = "PM_OWNER_PATH"]
    mod owner_query;
    pub use owner_query::process_manager_owner_snapshot;
}
pub mod tracing {
    pub mod output {
        pub fn raw_serial_char(byte: u8) -> bool {
            eprint!("{}", char::from(byte));
            true
        }
    }
}
pub mod serial_aarch64 {
    pub use crate::tracing::output::raw_serial_char as write_failure_byte;
}
pub mod syscall {
    pub mod errno {
        pub const EINTR: i32 = 4;
    }
    pub fn ending_signal_pending() -> bool {
        false
    }
}

pub mod task {
    pub mod scheduler {
        pub fn current_thread_id() -> Option<u64> {
            Some(7)
        }
        pub fn set_resched_wanted() {}
    }
    pub mod thread {
        pub struct KillCustody;
        impl KillCustody {
            pub fn try_enter() -> Option<Self> {
                crate::SECTIONS.set(crate::SECTIONS.get() + 1);
                Some(Self)
            }
        }
        impl Drop for KillCustody {
            fn drop(&mut self) {
                crate::SECTIONS.set(crate::SECTIONS.get() - 1);
            }
        }
        pub fn current_wait_must_unwind() -> bool {
            crate::KILL_PENDING.get() && crate::SECTIONS.get() <= 1
        }
        pub enum ThreadState {
            BlockedOnIO,
        }
    }
    pub mod waitqueue {
        pub struct WaitQueue;
        impl WaitQueue {
            pub const fn new() -> Self {
                Self
            }
            pub fn notify_all(&self) {}
            pub fn notify_thread(&self, _: u64) {}
            pub fn notify_one(&self) -> u32 {
                0
            }
            pub fn notify_all_deferred(&self) {}
            #[allow(dead_code)] // No check here reserves waits.
            pub fn try_reserve_waiters(&self, _: usize) -> bool {
                true
            }
        }
    }
    pub mod park {
        use super::waitqueue::WaitQueue;
        use crate::{KILL_DURING_PREPARE, KILL_PENDING, PREPARES};
        use core::{
            cell::Cell,
            sync::atomic::{AtomicU32, Ordering},
        };
        #[path = "PARK_RELEASE_PATH"]
        mod sleep_release;
        fn depth() -> u32 {
            crate::per_cpu::context_count()
        }
        pub enum WaitMode {
            Killable,
            Interruptible,
            Uninterruptible,
        }
        #[allow(dead_code)] // Ends chosen by the real scheduler in other tests.
        #[derive(Clone, Copy)]
        pub enum WaitEnd {
            Condition,
            Woken,
            Timeout,
            Interrupted(i32),
            NoMemory,
            Killed,
        }
        thread_local! {
            pub static REFUSAL: Cell<WaitEnd> = const { Cell::new(WaitEnd::NoMemory) };
        }
        pub fn wait(
            _: &WaitQueue,
            ready: impl FnOnce() -> bool,
            _: Option<u64>,
            _: WaitMode,
        ) -> Result<WaitEnd, ()> {
            PREPARES.with(|count| assert_eq!(count.replace(count.get() + 1), 0));
            if ready() {
                return Ok(WaitEnd::Condition);
            }
            // The scheduler does not block a killed thread that is in no section.
            if super::thread::current_wait_must_unwind() {
                return Ok(WaitEnd::Killed);
            }
            if KILL_DURING_PREPARE.get() {
                KILL_PENDING.set(true);
            }
            if crate::RELEASE_IN_SLEEP.get() {
                crate::HOLDER.with(|holder| drop(holder.borrow_mut().take()));
            }
            Ok(REFUSAL.get())
        }
        pub fn retry_pause() {
            let released = sleep_release::release_for_sleep();
            crate::arch_halt_with_interrupts();
            sleep_release::retake_after_sleep(released);
        }
        pub fn announce(count: &AtomicU32) {
            count.fetch_add(1, Ordering::SeqCst);
        }
        pub fn withdraw(count: &AtomicU32) {
            count.fetch_sub(1, Ordering::SeqCst);
        }
        pub fn should_wake(count: &AtomicU32) -> bool {
            count.load(Ordering::SeqCst) != 0
        }
    }
}

pub mod block {
    pub mod cache {
        use std::sync::atomic::AtomicUsize;

        pub(crate) static HELD: [AtomicUsize; 2] = [const { AtomicUsize::new(0) }; 2];

        #[derive(Default)]
        pub struct Release;
        pub enum PressureWait {
            Progress,
            TimedOut,
            Unavailable,
        }
        pub trait Wait {
            fn wait_for_pressure(&self, observed: u64) -> PressureWait;
            fn generation(&self) -> u64;
            fn wait(&self, observed: u64);
            fn wake_all(&self);
        }
        pub struct BufferCache<W>(pub W);
        impl<W> BufferCache<W> {
            pub fn reclaimable_frames(&self) -> usize {
                unreachable!()
            }
            pub fn shrink(&self, _: usize) -> usize {
                unreachable!()
            }
            pub fn with_static_resident(wait: W, _: usize, _: &'static AtomicUsize) -> Self {
                Self(wait)
            }
            pub fn reclaim_for_allocation(&self, _: usize, _: impl FnMut(u64) -> bool) -> usize {
                unreachable!("the wait fixture owns no frames")
            }
            pub fn release_clean(&self) -> Release {
                unreachable!("the wait fixture owns no frames")
            }
        }
        pub fn bound_for_memory(_: usize) -> usize {
            0
        }
    }
    #[path = "CACHE_PATH"]
    pub mod cache_kernel;
}
pub mod sync {
    #[allow(dead_code)] // The lock uses a part of it.
    #[path = "LINE_PATH"]
    mod line;
    struct SpinLock<T>(std::sync::Mutex<T>);
    impl<T> SpinLock<T> {
        const fn new(value: T) -> Self {
            Self(std::sync::Mutex::new(value))
        }
        fn lock(&self) -> std::sync::MutexGuard<'_, T> {
            self.0.lock().unwrap()
        }
    }
    mod lock_core {
        #[derive(Clone, Copy)]
        pub struct Class;
        impl Class {
            pub const fn here() -> Self {
                Self
            }
        }
        pub type NotSend = core::marker::PhantomData<*const ()>;
    }
    fn sleep_in_hardirq(_: &lock_core::Class, _: &'static core::panic::Location<'static>) -> bool {
        false
    }
    fn note_sleep_acquired(_: &lock_core::Class, _: &'static core::panic::Location<'static>) {}
    fn note_sleep_released(_: &lock_core::Class) {}
    #[allow(dead_code)] // Only the exclusive lock is used by the mount.
    #[path = "SLEEP_LOCK_PATH"]
    mod sleep_lock;
    pub use sleep_lock::{SleepGuard, SleepLock};
}
pub mod fs {
    pub mod errno {
        #[derive(Debug)]
        pub struct Errno(pub i32);
    }
    #[path = "SIGNAL_PATH"]
    pub mod commit_signal;
    #[path = "MOUNT_PATH"]
    pub mod mount_lock;

    pub fn protect_mount_edit(guard: &mut mount_lock::MountGuard<'_, u32>) {
        guard.protect_edit().unwrap();
    }
}

fn main() {
    use block::cache::Wait;
    use fs::{commit_signal::CommitSignal, mount_lock::MountLock};
    use task::park::{WaitEnd, REFUSAL};

    static MOUNT: OnceLock<MountLock<u32>> = OnceLock::new();
    let scenario = std::env::args().nth(1).unwrap();
    let inherited_brake = scenario == "worker" || scenario == "publish-refused";
    if inherited_brake {
        per_cpu::preemption_hold();
    }
    match scenario.as_str() {
        "pm-held" => {
            process::hold(CPU.get(), TID.get());
            // Exit before unwinding across the assertion's architecture entry.
            std::panic::set_hook(Box::new(|info| {
                eprintln!("{info}");
                std::process::exit(17);
            }));
            block::cache_kernel::assert_io_context();
            return;
        }
        "pm-migrate" => {
            process::hold(3, 19);
            MIGRATE_TO.set(Some(3));
            block::cache_kernel::assert_io_context();
            assert_eq!(CPU.get(), 3, "the attempted migration must run");
            assert!(IRQ_ENABLED.get(), "the IRQ mask must be restored");
            assert!(process::process_manager_owner_snapshot().is_none());
            return;
        }
        "worker" => {
            let signal = CommitSignal::new();
            let _ = signal.worker.wait(signal.worker.epoch(), Some(10));
        }
        "foreground" => {
            let signal = CommitSignal::new();
            let _ = signal.wait(signal.epoch(), None);
        }
        "mount" => {
            let mount = MOUNT.get_or_init(|| MountLock::new(4));
            HOLDER.with(|holder| holder.replace(Some(mount.lock())));
            let mut guard = mount.lock();
            fs::protect_mount_edit(&mut guard);
            assert_eq!(*guard, 4);
        }
        "cache" => {
            let cache = &block::cache_kernel::system_cache().0;
            cache.wait(cache.generation());
        }
        // A wait that no kill ends sleeps with one pending. Refused a sleep, it
        // would only pause and ask again: the CPU never gets free.
        "killed-cache" => {
            KILL_PENDING.set(true);
            REFUSAL.set(WaitEnd::Woken);
            let cache = &block::cache_kernel::system_cache().0;
            cache.wait(cache.generation());
        }
        "killed-mount" => {
            let mount = MOUNT.get_or_init(|| MountLock::new(4));
            HOLDER.with(|holder| holder.replace(Some(mount.lock())));
            KILL_PENDING.set(true);
            REFUSAL.set(WaitEnd::Woken);
            RELEASE_IN_SLEEP.set(true);
            assert_eq!(*mount.lock(), 4);
        }
        "publish-refused" => {
            REFUSAL.set(WaitEnd::Killed);
            let signal = CommitSignal::new();
            let outcome = signal.wait(signal.epoch(), None);
            assert_eq!(format!("{outcome:?}"), "Err(Errno(4))");
        }
        "killed-during-wake" => {
            KILL_DURING_PREPARE.set(true);
            REFUSAL.set(WaitEnd::Woken);
            let signal = CommitSignal::new();
            assert_eq!(
                format!("{:?}", signal.wait(signal.epoch(), None)),
                "Err(Errno(4))"
            );
        }
        "killed-allocation-refused" => {
            KILL_DURING_PREPARE.set(true);
            let signal = CommitSignal::new();
            assert_eq!(
                format!("{:?}", signal.wait(signal.epoch(), None)),
                "Err(Errno(4))"
            );
        }
        "killed-mount-contender" => {
            let mount = MOUNT.get_or_init(|| MountLock::new(4));
            HOLDER.with(|holder| holder.replace(Some(mount.lock())));
            KILL_DURING_PREPARE.set(true);
            REFUSAL.set(WaitEnd::Killed);
            assert!(mount.lock_interruptible().is_err());
            assert!(
                HOLDER.with(|holder| holder.borrow().is_some()),
                "lock owner had to finish"
            );
        }
        "epoch-moved" => {
            let signal = CommitSignal::new();
            let observed = signal.epoch();
            signal.wake_waiters();
            let _ = signal.wait(observed, None);
        }
        _ => panic!("unknown scenario"),
    }
    assert_eq!(PREPARES.get(), 1);
    assert_eq!(per_cpu::context_count(), u32::from(inherited_brake));
    let should_halt = matches!(
        scenario.as_str(),
        "worker" | "foreground" | "mount" | "cache"
    );
    assert_eq!(HALTS.get(), u32::from(should_halt));
}
