"""Observe the ARM GPU IRQ timer and its cold attribution output."""
from pathlib import Path
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]


class Attribution(unittest.TestCase):
    def test_scopes_keep_their_site_and_report_only_the_observed_maximum(self):
        harness = r'''
extern crate alloc;
use std::cell::{Cell, RefCell};
use core::sync::atomic::Ordering;

thread_local! {
    static CPU: Cell<usize> = const { Cell::new(0) };
    static NOW: Cell<u64> = const { Cell::new(0) };
    static SERIAL: RefCell<String> = const { RefCell::new(String::new()) };
}

macro_rules! serial_println {
    ($($arg:tt)*) => { crate::SERIAL.with(|sink| {
        use core::fmt::Write;
        writeln!(sink.borrow_mut(), $($arg)*).unwrap();
    }) };
}
pub(crate) use serial_println;

pub mod task { pub mod scheduler {
    pub const MAX_CPUS: usize = 2;
    pub fn current_cpu() -> usize { crate::CPU.get() }
} }
pub mod per_cpu {
    pub struct Thread { pub signals: alloc::sync::Arc<crate::signal::ThreadSignals> }
    pub fn is_initialized() -> bool { false }
    pub fn in_irq_context() -> bool { true }
    pub fn current_thread() -> Option<Thread> { None }
}
pub mod signal {
    pub struct ThreadSignals { pub gpu_path: core::sync::atomic::AtomicU32 }
}
pub fn arch_without_interrupts<T>(f: impl FnOnce() -> T) -> T { f() }
pub fn arch_read_timestamp() -> u64 { NOW.get() }
pub fn arch_ticks_to_nanos(ticks: u64) -> u64 { ticks * 1_000 }
pub mod arch_impl {
    pub trait PerCpuOps { fn cpu_id() -> u64; }
    pub mod current { pub mod percpu {
        pub struct Aarch64PerCpu;
        impl super::super::PerCpuOps for Aarch64PerCpu {
            fn cpu_id() -> u64 { crate::CPU.get() as u64 }
        }
    } }
}

pub mod tracing {
    pub mod core { pub const MAX_CPUS: usize = crate::task::scheduler::MAX_CPUS; }
    #[path = "@ROOT@/kernel/src/tracing/counter.rs"]
    pub mod counter;
}
#[path = "@ROOT@/kernel/src/tracing/providers/gpu.rs"]
pub mod gpu;

fn report(maximum: u64) -> String {
    gpu::report_irq_masked_sites(maximum);
    SERIAL.take()
}

fn main() {
    NOW.set(100);
    let first = line!() + 1;
    let start = gpu::interrupt_begin();
    NOW.set(start + 1370);
    gpu::interrupt_end(start);

    CPU.set(1);
    NOW.set(200);
    let second = line!() + 1;
    let start = gpu::interrupt_begin();
    NOW.set(start + 2371);
    gpu::interrupt_end(start);
    let maximum = || gpu::GPU_IRQ_MASKED_MAX_US.per_cpu[0].value.load(Ordering::Relaxed);
    assert_eq!(maximum(), 2371);
    assert!(report(0).is_empty(), "a reset maximum cannot report an old sample");
    assert!(report(500).is_empty(), "the diagnostic does not change the bound");
    let sample = report(maximum());
    assert!(sample.contains("cpu=1 start=200 us=2371"), "{sample}");
    assert!(sample.contains(&format!("at={}:{}", file!(), second)), "{sample}");
    assert!(!sample.contains("us=1370"), "the smaller reading was not the maximum");
    assert!(report(maximum()).is_empty(), "cold reads do not repeat a sample");

    gpu::reset_irq_masked();
    CPU.set(0);
    NOW.set(300);
    let third = line!() + 1;
    let start = gpu::interrupt_begin();
    NOW.set(start + 857);
    gpu::interrupt_end(start);
    assert_eq!(maximum(), 857);
    let sample = report(maximum());
    assert!(sample.contains("cpu=0 start=300 us=857"), "{sample}");
    assert!(sample.contains(&format!("at={}:{}", file!(), third)), "{sample}");
    assert!(!sample.contains(&format!("at={}:{}", file!(), first)), "{sample}");
}
'''.replace('@ROOT@', str(ROOT))
        host = subprocess.check_output(["rustc", "-vV"], text=True).split("host: ")[1].splitlines()[0]
        target = "aarch64-" + host.split("-", 1)[1]
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory)
            source = path / "scope.rs"
            binary = path / "scope"
            source.write_text(harness)
            subprocess.run(["rustc", "--edition=2021", "--target", target, "-Dwarnings",
                            str(source), "-o", str(binary)], check=True)
            subprocess.run([str(binary)], check=True)


if __name__ == "__main__":
    unittest.main()
