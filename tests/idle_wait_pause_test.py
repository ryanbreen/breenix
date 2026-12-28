"""An idle CPU's wait ends by its deadline, however far away, when the host stops
the CPU for a while at any point between the deadline's read and the timer's arm,
and with no deadline its timer is off.

Runs the kernel's `tickless::stop`, `arm_idle_wait`, and `fine_interval` against
a counter that jumps at one of its reads, each read in turn.
"""
from pathlib import Path
import subprocess
import tempfile

root = Path(__file__).resolve().parents[1]
timer = (root / 'kernel/src/arch_impl/aarch64/timer_interrupt.rs').read_text()
tickless = (root / 'kernel/src/task/scheduler/tickless.rs').read_text()


def between(source, start, end):
    at = source.index(start)
    return source[at:source.index(end, at)]


fixture = r'''
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
#[allow(dead_code)]
#[path = "@ROOT@/kernel/src/task/idle_tick.rs"]
mod idle_tick;

/// The counter, 1 GHz, so that a count is a nanosecond, and what the host does.
static NOW: AtomicU64 = AtomicU64::new(0);
static READS: AtomicUsize = AtomicUsize::new(0);
static PAUSE_AT: AtomicUsize = AtomicUsize::new(0);
static COMPARE: AtomicU64 = AtomicU64::new(0);
const PAUSE: u64 = 30_000_000;

fn read_counter() -> u64 {
    if READS.fetch_add(1, Ordering::Relaxed) == PAUSE_AT.load(Ordering::Relaxed) {
        NOW.fetch_add(PAUSE, Ordering::Relaxed);
    }
    NOW.fetch_add(10, Ordering::Relaxed)
}
fn arch_without_interrupts<T>(f: impl FnOnce() -> T) -> T { f() }
mod signal { pub fn monotonic_nanos() -> u64 { crate::read_counter() } }
mod platform_config { pub fn is_vmware() -> bool { false } }
mod per_cpu_aarch64 { pub fn deferred_pending() -> u32 { 0 } }
mod time {
    #[allow(dead_code)]
    #[path = "@ROOT@/kernel/src/time/deadlines.rs"]
    pub mod deadlines;
    pub mod wakeup { pub fn record_wake(_: u64, _: u64) {} }
}
mod arch {
    pub mod constants { pub const MAX_CPUS: usize = 1; }
    pub mod irq_mask_account { pub fn armed_at(_: u64) {} pub fn disarmed() {} }
    pub mod timer {
        pub fn frequency_hz() -> u64 { 1_000_000_000 }
        pub fn rdtsc_serialized() -> u64 { crate::read_counter() }
        pub fn milliseconds_since_base() -> Option<u64> { Some(crate::read_counter() / 1_000_000) }
    }
    pub mod percpu {
        pub struct Aarch64PerCpu;
        impl Aarch64PerCpu { pub fn cpu_id() -> u64 { 0 } }
    }
    pub mod timer_interrupt {
        use crate::*;
        pub static TICKS_PER_INTERRUPT: AtomicU64 = AtomicU64::new(1_000_000);
        fn set_virtual_compare(compare: u64) { COMPARE.store(compare, Ordering::Relaxed); }
        fn turn_virtual_timer_off() { COMPARE.store(u64::MAX, Ordering::Relaxed); }
        pub fn fine_deadline(ns: u64) {
            let fine = unsafe { &mut *FINE_DEADLINES[0].0.get() };
            fine.expire(u64::MAX - 1);
            assert!(ns == u64::MAX || fine.insert(ns));
        }
        @STATICS@
        @TIMER@
    }
}
use arch::{timer, timer_interrupt};
use idle_tick::{wait_ns, IdleTicks};
const MAX_CPUS: usize = 1;
static TICKS: IdleTicks<MAX_CPUS> = IdleTicks::new();
static SIGNAL_TIMERS_NEXT: AtomicU64 = AtomicU64::new(u64::MAX);
static HEAP: AtomicU64 = AtomicU64::new(u64::MAX);
mod rq { pub fn next_deadline(_: usize) -> u64 { crate::HEAP.load(crate::Ordering::Relaxed) } }
mod context_switch { pub fn deferred_requeue_waiting(_: usize) -> bool { false } }
fn work_waiting() -> bool { false }
@STOP@

fn main() {
    const START: u64 = 5_000_000_000;
    const NEVER: u64 = u64::MAX;
    const YEAR: u64 = 31_536_000_000_000_000;
    let cases = [
        (20_000_000, NEVER), (NEVER, 20_000_000), (300_000_000, 100_000_000),
        (YEAR, NEVER), (YEAR, 2 * YEAR), (NEVER, YEAR),
    ];
    for (heap, fine) in cases {
        let at = |ns: u64| if ns == NEVER { NEVER } else { START + ns };
        let deadline = at(heap).min(at(fine));
        // Read 0 is where the wait starts.
        for pause_at in 1.. {
            HEAP.store(at(heap), Ordering::Relaxed);
            timer_interrupt::fine_deadline(at(fine));
            NOW.store(START, Ordering::Relaxed);
            READS.store(0, Ordering::Relaxed);
            PAUSE_AT.store(pause_at, Ordering::Relaxed);
            assert!(stop(0));
            let compare = COMPARE.load(Ordering::Relaxed);
            assert!(
                compare <= deadline,
                "stopped at read {pause_at}: {} ns after the deadline", compare - deadline,
            );
            if READS.load(Ordering::Relaxed) <= pause_at {
                // Not stopped at all: early by no more than a host is late.
                assert!(deadline - compare < 1_100_000, "{} ns early", deadline - compare);
                break;
            }
        }
        // Live until the tick after it is due, and no longer.
        let due = deadline / 1_000_000;
        let live = TICKS.live_tick(0, u64::MAX);
        assert!((due..due + 3).contains(&live), "live to {live}, due {due}");
    }
    HEAP.store(NEVER, Ordering::Relaxed);
    timer_interrupt::fine_deadline(NEVER);
    assert!(stop(0));
    assert_eq!(COMPARE.load(Ordering::Relaxed), NEVER, "the timer is on for nothing");
    assert_eq!(TICKS.live_tick(0, u64::MAX >> 1), u64::MAX >> 1);
}
'''
for name, text in {
    'STATICS': between(timer, 'struct FineDeadlines', '/// Check if the timer'),
    'TIMER': between(timer, 'fn fine_interval(', '\n/// Whether `cpu` has a fine')
    + between(timer, 'pub fn arm_idle_wait(', '\n/// Have this CPU'),
    'STOP': between(tickless, 'const SHORTEST_WAIT_NS', '\n\n')
    + between(tickless, 'pub(crate) fn stop(', '\n/// The wait on'),
    'ROOT': str(root),
}.items():
    fixture = fixture.replace(f'@{name}@', text)

with tempfile.TemporaryDirectory(prefix='idle-wait-') as tmp:
    source = Path(tmp) / 'check.rs'
    source.write_text(fixture)
    binary = source.with_suffix('')
    subprocess.run(['rustc', '--edition=2021', str(source), '-o', str(binary)], check=True)
    subprocess.run([str(binary)], check=True)
