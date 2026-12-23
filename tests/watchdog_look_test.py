"""The ARM64 watchdog's looks: the lockup check and the CPU 0 alarm, made by
whichever CPU has its tick, with idle CPUs asleep for as long as they like.

Runs the kernel's `look`, `check_cpu0`, and `check_soft_lockup` against its own
record of which CPUs stopped their tick (`task::idle_tick`).
"""
from pathlib import Path
import subprocess
import tempfile

root = Path(__file__).resolve().parents[1]
timer = (root / 'kernel/src/arch_impl/aarch64/timer_interrupt.rs').read_text()


def between(source, start, end):
    at = source.index(start)
    return source[at:source.index(end, at)]


fixture = r'''
use std::sync::atomic::{AtomicU64, Ordering};
#[allow(dead_code)]
#[path = "@ROOT@/kernel/src/task/idle_tick.rs"]
mod idle_tick;

static TICKS: idle_tick::IdleTicks<2> = idle_tick::IdleTicks::new();
static NOW: AtomicU64 = AtomicU64::new(0);
static SWITCHES: AtomicU64 = AtomicU64::new(0);
static REPORTS: AtomicU64 = AtomicU64::new(0);

mod gpu { pub mod panic { pub fn terminal() -> bool { false } } }
mod task { pub mod scheduler {
    pub fn context_switch_count() -> u64 { crate::SWITCHES.load(crate::Ordering::Relaxed) }
} }
mod scheduler { pub mod tickless {
    pub fn live_tick(cpu: usize) -> u64 { crate::TICKS.live_tick(cpu, crate::NOW.load(crate::Ordering::Relaxed)) }
} }
mod tracing { pub mod providers {
    pub mod irq { pub fn trace_heartbeat_marker(_: u32) {} }
    pub mod counters {
        pub struct Total;
        impl Total { pub fn aggregate(&self) -> u64 { 0 } }
        pub static SYSCALL_TOTAL: Total = Total;
    }
} }
const TARGET_TIMER_HZ: u64 = 1000;
const NO_TICK_YET: u64 = u64::MAX;
static CPU_LAST_TICK: [AtomicU64; 2] = [const { AtomicU64::new(NO_TICK_YET) }; 2];
@STATICS@
@LOOK@
fn report_cpu0_regression(live: u64, _quiet: u64) -> ! { panic!("CPU 0 live in {live}") }
fn dump_lockup_state(_: u64) { REPORTS.fetch_add(1, Ordering::Relaxed); }

/// `cpu` takes its timer interrupt at `tick`.
fn tick(cpu: usize, tick: u64) {
    NOW.store(tick, Ordering::Relaxed);
    CPU_LAST_TICK[cpu].store(tick, Ordering::Relaxed);
    look(tick);
}
fn alarmed(run: impl FnOnce() + std::panic::UnwindSafe) -> bool {
    let alarmed = std::panic::catch_unwind(run).is_err();
    // The panic ended a look, and the kernel with it.
    WATCHDOG_LOOKING.store(false, Ordering::Relaxed);
    alarmed
}
/// CPU 1 works for `ticks` ticks.
fn work(ticks: u64) {
    for _ in 0..ticks {
        SWITCHES.fetch_add(1, Ordering::Relaxed);
        tick(1, NOW.load(Ordering::Relaxed) + 1);
    }
}

fn main() {
    std::panic::set_hook(Box::new(|_| {}));
    const WINDOW: u64 = CPU0_WINDOW_LOOKS;

    // Two CPUs in one tick make one look.
    tick(0, 1);
    tick(1, 1);
    assert_eq!(WATCHDOG_LOOKS.load(Ordering::Relaxed), 1);
    TICKS.resume(0, 1);

    // CPU 0 asleep with no deadline is healthy for as long as it sleeps.
    TICKS.stop(0, u64::MAX);
    assert!(!alarmed(|| work(3 * WINDOW)), "an idle CPU 0 raised the alarm");

    // Every CPU sleeps for an hour: the next look finds an hour gone, not a stall.
    tick(1, NOW.load(Ordering::Relaxed) + 3_600_000);
    assert_eq!(REPORTS.load(Ordering::Relaxed), 0);

    // An interrupt sent to CPU 0 does not wake it.
    TICKS.kicked(0, NOW.load(Ordering::Relaxed));
    assert!(alarmed(|| work(2 * WINDOW)), "a CPU 0 deaf to its interrupts raised no alarm");

    // Its deadline passes and its timer interrupt never comes.
    TICKS.stop(0, NOW.load(Ordering::Relaxed) + 100);
    assert!(alarmed(|| work(2 * WINDOW)), "a CPU 0 past its deadline raised no alarm");

    // Awake, but it takes no timer interrupt: what the alarm was written for.
    TICKS.resume(0, NOW.load(Ordering::Relaxed));
    assert!(alarmed(|| work(2 * WINDOW)), "a CPU 0 without its tick raised no alarm");

    // Nothing makes progress, and CPU 1 alone has its tick to see it.
    TICKS.stop(0, u64::MAX);
    work(1);
    assert_eq!(REPORTS.load(Ordering::Relaxed), 0);
    for _ in 0..LOCKUP_THRESHOLD_TICKS * 2 {
        tick(1, NOW.load(Ordering::Relaxed) + 1);
    }
    assert_eq!(REPORTS.load(Ordering::Relaxed), 1, "one report for a stall");
}
'''
for name, text in {
    'STATICS': between(timer, '/// Threshold in looks', '/// Boot-test coordinator heartbeat for bounded')
    + between(timer, '/// The look at which a watchdog', '/// Record that CPU 0 is actively'),
    'LOOK': between(timer, '/// This CPU\'s look for a lockup', '\n// The timer is not yet acknowledged'),
    'ROOT': str(root),
}.items():
    fixture = fixture.replace(f'@{name}@', text)

with tempfile.TemporaryDirectory(prefix='watchdog-look-') as tmp:
    source = Path(tmp) / 'check.rs'
    source.write_text(fixture)
    binary = source.with_suffix('')
    command = ['rustc', '--edition=2021', '--check-cfg=cfg(feature, values("boot_tests"))', '-O']
    subprocess.run([*command, str(source), '-o', str(binary)], check=True)
    subprocess.run([str(binary)], check=True)
