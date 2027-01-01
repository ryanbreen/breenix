//! Runs kernel/src/task/deferred_work.rs itself on the host: how much one call
//! does, and what it leaves to the CPU's worker thread. The per-CPU word, the
//! context count, and the kernel threads are stand-ins for one CPU.
//!
//! Run: `scripts/run-structure-tests.sh deferred_work_turns`.

// The module names these two crates, whose items it takes from here.
extern crate self as log;
extern crate self as spin;

#[macro_export]
macro_rules! info {
    ($($arg:tt)*) => { drop(format!($($arg)*)) };
}
#[macro_export]
macro_rules! error {
    ($($arg:tt)*) => { drop(format!($($arg)*)) };
}

use std::sync::atomic::{AtomicU32, Ordering::SeqCst};
use std::sync::Mutex;

static POSTED: AtomicU32 = AtomicU32::new(0);
static COUNT: AtomicU32 = AtomicU32::new(0);
static WAKES: AtomicU32 = AtomicU32::new(0);

pub struct Once<T>(std::sync::OnceLock<T>);
impl<T> Once<T> {
    pub const fn new() -> Self {
        Self(std::sync::OnceLock::new())
    }
    pub fn get(&self) -> Option<&T> {
        self.0.get()
    }
    pub fn call_once(&self, make: impl FnOnce() -> T) -> &T {
        self.0.get_or_init(make)
    }
}

fn arch_without_interrupts<R>(f: impl FnOnce() -> R) -> R {
    f()
}

mod per_cpu {
    use super::{arch_impl::context_count::DEFERRED_RUNNING, COUNT, POSTED, SeqCst};
    #[cfg(target_arch = "x86_64")]
    pub fn cpu_id() -> usize {
        0
    }
    pub fn context_count() -> u32 {
        COUNT.load(SeqCst)
    }
    pub fn deferred_pending() -> u32 {
        POSTED.load(SeqCst)
    }
    pub fn post_deferred(nr: u32) {
        POSTED.fetch_or(1 << nr, SeqCst);
    }
    pub fn clear_deferred(nr: u32) {
        POSTED.fetch_and(!(1 << nr), SeqCst);
    }
    pub fn deferred_begin() {
        assert_eq!(COUNT.fetch_add(DEFERRED_RUNNING, SeqCst) & DEFERRED_RUNNING, 0);
    }
    pub fn deferred_end() {
        COUNT.fetch_sub(DEFERRED_RUNNING, SeqCst);
        super::at_the_end();
    }
}

#[cfg(target_arch = "aarch64")]
mod per_cpu_aarch64 {
    pub use super::per_cpu::context_count;
}

#[path = "."]
mod arch_impl {
    #[allow(dead_code)]
    #[path = "../kernel/src/arch_impl/context_count.rs"]
    pub mod context_count;
    #[cfg(target_arch = "aarch64")]
    pub mod aarch64 {
        pub mod percpu {
            pub struct Aarch64PerCpu;
            impl Aarch64PerCpu {
                pub fn cpu_id() -> u64 {
                    0
                }
            }
        }
        pub mod irq_mask_account {
            pub fn closing() {}
            pub fn opened() {}
        }
        pub mod smp {
            pub fn is_cpu_online(cpu: usize) -> bool {
                cpu == 0
            }
        }
    }
    #[cfg(target_arch = "x86_64")]
    pub mod x86_64 {
        pub mod smp {
            pub fn is_cpu_online(cpu: usize) -> bool {
                cpu == 0
            }
        }
    }
}

#[allow(dead_code)]
#[path = "../kernel/src/irq_count.rs"]
mod irq_count;

#[path = "."]
mod task {
    pub mod scheduler {
        pub const MAX_CPUS: usize = 2;
        pub fn set_resched_wanted() {}
    }
    pub mod fallible {
        pub fn try_format(name: core::fmt::Arguments) -> Result<String, ()> {
            Ok(name.to_string())
        }
    }
    pub mod kthread {
        pub struct KthreadHandle;
        pub fn kthread_run_on_cpu(_run: fn(), name: &str, cpu: usize) -> Result<KthreadHandle, ()> {
            assert_eq!((name, cpu), ("deferred/0", 0));
            // The worker runs and parks at once, and an interrupt leaves work
            // over before the caller has the handle.
            crate::set_deferred_handler(crate::DeferredKind::Probe, crate::note_and_post_again);
            crate::post_deferred(crate::DeferredKind::Probe);
            assert!(crate::run_deferred());
            assert_eq!((crate::POSTED.load(crate::SeqCst), crate::WAKES.load(crate::SeqCst)), (1 << 3, 0));
            Ok(KthreadHandle)
        }
        pub fn kthread_unpark(_worker: &KthreadHandle) {
            crate::WAKES.fetch_add(1, crate::SeqCst);
        }
        pub fn kthread_park_if(_idle: impl Fn() -> bool) {}
    }
    #[allow(dead_code, unexpected_cfgs)]
    #[path = "../kernel/src/task/deferred_work.rs"]
    pub mod deferred_work;
}

use task::deferred_work::{post_deferred, run_deferred, set_deferred_handler, start_deferred_workers, withdraw, withdrawable, DeferredKind, TURNS};

/// The kinds in the order in which they ran.
static RAN: Mutex<Vec<DeferredKind>> = Mutex::new(Vec::new());
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());
/// The wakes that the worker's start gave it.
static WAKES_AT_START: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
/// Kinds an interrupt posts just as the CPU has stopped running deferred work.
static LATE: AtomicU32 = AtomicU32::new(0);

fn at_the_end() {
    POSTED.fetch_or(LATE.swap(0, SeqCst), SeqCst);
}

fn note(kind: DeferredKind) {
    RAN.lock().unwrap().push(kind);
}

fn note_and_post_again(kind: DeferredKind) {
    note(kind);
    post_deferred(kind);
}

fn ran(kind: DeferredKind) -> usize {
    RAN.lock().unwrap().iter().filter(|&&each| each == kind).count()
}

fn start() -> std::sync::MutexGuard<'static, ()> {
    let alone = ONE_AT_A_TIME.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    start_deferred_workers();
    WAKES_AT_START.get_or_init(|| WAKES.load(SeqCst));
    POSTED.store(0, SeqCst);
    COUNT.store(0, SeqCst);
    WAKES.store(0, SeqCst);
    LATE.store(0, SeqCst);
    RAN.lock().unwrap().clear();
    for kind in [DeferredKind::Timer, DeferredKind::NetRx, DeferredKind::UsbWake, DeferredKind::Probe] {
        set_deferred_handler(kind, note);
    }
    alone
}

#[test]
fn work_left_over_while_the_worker_starts_wakes_it() {
    let _alone = start();
    assert_eq!(WAKES_AT_START.get(), Some(&1));
}

#[test]
fn work_that_ends_runs_in_order_and_wakes_nobody() {
    let _alone = start();
    post_deferred(DeferredKind::NetRx);
    post_deferred(DeferredKind::Timer);
    assert!(run_deferred());
    assert_eq!(*RAN.lock().unwrap(), [DeferredKind::Timer, DeferredKind::NetRx]);
    assert_eq!((POSTED.load(SeqCst), COUNT.load(SeqCst), WAKES.load(SeqCst)), (0, 0, 0));
    assert!(!run_deferred());
}

#[test]
fn work_that_never_ends_stops_after_its_turns_and_goes_to_the_worker() {
    let _alone = start();
    set_deferred_handler(DeferredKind::Probe, note_and_post_again);
    post_deferred(DeferredKind::Probe);
    assert!(run_deferred());
    assert_eq!(ran(DeferredKind::Probe), usize::from(TURNS));
    assert_eq!(POSTED.load(SeqCst), 1 << DeferredKind::Probe.as_nr());
    assert_eq!((COUNT.load(SeqCst), WAKES.load(SeqCst)), (0, 1));
}

#[test]
fn a_flood_of_packets_takes_no_turn_from_a_timer() {
    let _alone = start();
    // A timer expires during each run for packets.
    set_deferred_handler(DeferredKind::NetRx, |kind| {
        note_and_post_again(kind);
        post_deferred(DeferredKind::Timer);
    });
    post_deferred(DeferredKind::NetRx);
    assert!(run_deferred());
    // Each waited for the one run that it came in, the last too.
    let expected: Vec<_> = (0..TURNS).flat_map(|_| [DeferredKind::NetRx, DeferredKind::Timer]).collect();
    assert_eq!(*RAN.lock().unwrap(), expected);
    assert_eq!(POSTED.load(SeqCst), 1 << DeferredKind::NetRx.as_nr());
    assert_eq!(WAKES.load(SeqCst), 1);
}

#[test]
fn a_post_just_after_the_last_run_is_not_left() {
    let _alone = start();
    LATE.store(1 << DeferredKind::UsbWake.as_nr(), SeqCst);
    post_deferred(DeferredKind::Timer);
    assert!(run_deferred());
    assert_eq!(*RAN.lock().unwrap(), [DeferredKind::Timer, DeferredKind::UsbWake]);
    assert_eq!(POSTED.load(SeqCst), 0);
}

/// A sender takes back the run for the packets that it delivered itself, and no other.
#[test]
fn a_run_is_taken_back_only_when_nothing_else_wants_it() {
    let _alone = start();
    let (own, device) = (|| withdrawable(|| post_deferred(DeferredKind::NetRx)), || post_deferred(DeferredKind::NetRx));
    let runs = |left: fn() -> bool| {
        withdraw(left);
        RAN.lock().unwrap().clear();
        run_deferred();
        ran(DeferredKind::NetRx)
    };
    own();
    assert_eq!(runs(|| false), 0);
    own();
    assert_eq!(runs(|| true), 1, "packets are left");
    device();
    own();
    assert_eq!(runs(|| false), 1, "the card's packets came first");
    own();
    device();
    assert_eq!(runs(|| false), 1, "the card's packets came after");
    own();
    let interrupted = || {
        post_deferred(DeferredKind::NetRx);
        false
    };
    assert_eq!(runs(interrupted), 1, "the card's packets came while the run was taken back");
    own();
    assert_eq!(runs(|| false), 0, "a run leaves no mark behind");
    assert_eq!(POSTED.load(SeqCst), 0);
}

#[test]
fn nothing_runs_where_deferred_work_is_barred() {
    use arch_impl::context_count::{DEFERRED_HOLD_ONE, DEFERRED_RUNNING, INTERRUPT_ONE, NMI};
    let _alone = start();
    post_deferred(DeferredKind::Timer);
    for barred in [DEFERRED_HOLD_ONE, DEFERRED_RUNNING, INTERRUPT_ONE, NMI] {
        COUNT.store(barred, SeqCst);
        assert!(!run_deferred());
        assert_eq!(ran(DeferredKind::Timer), 0);
    }
    assert_ne!(POSTED.load(SeqCst), 0);
}
