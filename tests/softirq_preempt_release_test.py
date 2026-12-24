#!/usr/bin/env python3
"""Execute the kernel's IRQ-exit/preemption wrappers with a host per-CPU HAL.

Only GS storage and interrupt masking are substituted. The extracted functions
are the implementation under test, not a second copy of its dispatch policy.
"""
from pathlib import Path
import platform
import re
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]


def function(source, name):
    match = re.search(rf'^(?:pub )?fn {name}\(', source, re.M)
    if match is None:
        return ""
    opening = source.index('{', match.start())
    depth = 1
    end = opening + 1
    while depth:
        depth += (source[end] == '{') - (source[end] == '}')
        end += 1
    return source[match.start():end]


class SoftirqPreemptRelease(unittest.TestCase):
    def test_real_irq_exit_and_release(self):
        source = (ROOT / 'kernel/src/per_cpu.rs').read_text()
        functions = '\n'.join(function(source, name) for name in (
            'device_irq_begin', 'device_irq_end', 'preemption_hold', 'preemption_release',
            'run_posted_work',
        ))
        harness = r'''
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
#[allow(dead_code)]
#[path = "__LAYOUT__"]
mod context_count_layout;
use context_count_layout::*;
static PER_CPU_INITIALIZED: AtomicBool = AtomicBool::new(true);
static PREEMPT_UNDERFLOW_COUNT: AtomicU64 = AtomicU64::new(0);
static COUNT: AtomicU32 = AtomicU32::new(0);
static PENDING: AtomicU32 = AtomicU32::new(0);
static LOCK_HELD: AtomicBool = AtomicBool::new(false);
static MASKED: AtomicBool = AtomicBool::new(false);
static CALLS: AtomicU32 = AtomicU32::new(0);
mod task {
    pub mod deferred_work {
        pub fn run_deferred() { crate::run_deferred() }
    }
    pub mod preempt_fault {
        pub fn underflow(count: u32) {
            panic!("unexpected preempt underflow: count={count:#x}");
        }
    }
}
mod hal_percpu {
    use super::*;
    pub struct X86PerCpu;
    impl X86PerCpu {
        pub fn context_count() -> u32 { COUNT.load(Ordering::Relaxed) }
        pub fn preemption_hold() { Self::raise(PREEMPTION_ONE); }
        pub fn preemption_release() { Self::lower(PREEMPTION_ONE); }
        pub fn raise(amount: u32) { COUNT.fetch_add(amount, Ordering::Relaxed); }
        pub fn lower(amount: u32) { COUNT.fetch_sub(amount, Ordering::Relaxed); }
    }
}
fn deferred_pending() -> u32 { PENDING.load(Ordering::Relaxed) }
fn arch_without_interrupts(f: impl FnOnce()) {
    let old = MASKED.swap(true, Ordering::Relaxed);
    f();
    MASKED.store(old, Ordering::Relaxed);
}
fn run_deferred() {
    assert_eq!(COUNT.load(Ordering::Relaxed), 0, "unsafe callback context");
    assert!(!LOCK_HELD.load(Ordering::Relaxed), "callback deadlocked on interrupted lock");
    assert!(MASKED.load(Ordering::Relaxed), "local dispatch must exclude IRQ reentry");
    COUNT.fetch_add(DEFERRED_RUNNING, Ordering::Relaxed);
    PENDING.store(0, Ordering::Relaxed);
    CALLS.fetch_add(1, Ordering::Relaxed);
    // Handler lock release must not recursively dispatch the same softirq.
    preemption_hold();
    preemption_release();
    COUNT.fetch_sub(DEFERRED_RUNNING, Ordering::Relaxed);
}
__FUNCTIONS__
fn reset(count: u32) {
    COUNT.store(count, Ordering::Relaxed);
    PENDING.store(1 << 5, Ordering::Relaxed); // xHCI IrqPoll
    CALLS.store(0, Ordering::Relaxed);
    LOCK_HELD.store(false, Ordering::Relaxed);
    MASKED.store(false, Ordering::Relaxed);
}
#[test]
fn interrupted_lock_defers_until_outermost_release_without_another_irq() {
    reset(0);
    preemption_hold();
    LOCK_HELD.store(true, Ordering::Relaxed);
    preemption_hold();
    arch_without_interrupts(|| {
        device_irq_begin();
        device_irq_end();
    });
    assert_eq!(CALLS.load(Ordering::Relaxed), 0);
    assert_ne!(deferred_pending(), 0);
    preemption_release();
    assert_eq!(CALLS.load(Ordering::Relaxed), 0, "nested release ran callback");
    LOCK_HELD.store(false, Ordering::Relaxed);
    preemption_release();
    assert_eq!(CALLS.load(Ordering::Relaxed), 1, "IrqPoll stranded until another device_irq_end");
    assert_eq!(deferred_pending(), 0);
    assert_eq!(COUNT.load(Ordering::Relaxed), 0);
}
#[test]
fn release_and_irq_exit_preserve_interrupt_context_exclusion() {
    for context in [DEFERRED_RUNNING, DEFERRED_HOLD_ONE, INTERRUPT_ONE, NMI] {
        assert_ne!(context & (DEFERRED_HOLD_MASK | INTERRUPT_CONTEXT), 0);
        reset(context);
        preemption_hold();
        preemption_release();
        MASKED.store(true, Ordering::Relaxed);
        device_irq_begin();
        device_irq_end();
        assert_eq!(CALLS.load(Ordering::Relaxed), 0, "nested context {context:#x}");
        assert_ne!(deferred_pending(), 0);
    }
    reset(0);
    MASKED.store(true, Ordering::Relaxed);
    device_irq_begin();
    device_irq_end();
    assert_eq!(CALLS.load(Ordering::Relaxed), 1, "ordinary device_irq_end dispatch regressed");
}
'''.replace('__FUNCTIONS__', functions).replace(
            '__LAYOUT__', str(ROOT / 'kernel/src/arch_impl/context_count.rs'))
        target = 'x86_64-apple-darwin' if platform.system() == 'Darwin' else 'x86_64-unknown-linux-gnu'
        with tempfile.TemporaryDirectory(prefix='softirq-release-') as directory:
            path = Path(directory)
            (path / 'check.rs').write_text(harness)
            command = ['rustc', '--edition=2021', '--test', '--target', target,
                       '-Dwarnings', str(path / 'check.rs'), '-o', str(path / 'check')]
            if platform.system() == 'Darwin':
                command = ['taskpolicy', '-b', *command]
            subprocess.run(command, check=True)
            subprocess.run([str(path / 'check'), '--test-threads=1'], check=True)


if __name__ == '__main__':
    unittest.main()
