#!/usr/bin/env python3
"""Force idle-to-fork preemption while the deferred UFS queue is locked."""
from pathlib import Path
import os
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[1]
harness = r'''
#[path = "@ROOT@/kernel/src/task/reclaim_drain.rs"]
#[cfg_attr(target_arch = "x86_64", allow(dead_code))]
mod reclaim_drain;
use reclaim_drain::{reclaim_deferred_process_resources, release_deferred, release_waits};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
static RECLAIM_PASS_ID: AtomicU32 = AtomicU32::new(0);
static RECLAIM_DRAIN_ACTIVE: AtomicBool = AtomicBool::new(false);
static PREEMPT_DEPTH: AtomicU32 = AtomicU32::new(0);
static DEFERRED_LOCK: AtomicBool = AtomicBool::new(false);
static OWED: AtomicU32 = AtomicU32::new(0);
static DELIVERED: AtomicU32 = AtomicU32::new(0);
#[macro_export]
macro_rules! trace_count { ($($token:tt)*) => { () }; }
#[macro_export]
macro_rules! proof_cover { ($($token:tt)*) => { () }; }
static DAEMON_WAKES: AtomicU32 = AtomicU32::new(0);
fn wake_idle_reclaim_daemon() { DAEMON_WAKES.fetch_add(1, Ordering::Relaxed); }
mod process {
    pub fn process_manager_held_on_current_cpu() -> bool { false }
    pub mod namespaces { pub fn kick() {} }
}
mod tracing { pub mod providers { pub mod teardown {
    pub fn scheduler_scope_active() -> bool { false }
} } }
/// A close while the pass is in the socket queue, once it is set.
static CLOSE_MEANWHILE: AtomicBool = AtomicBool::new(false);
mod socket { pub mod object { pub fn drain_release_queue() {
    if crate::CLOSE_MEANWHILE.swap(false, crate::Ordering::Relaxed) { crate::release_deferred(); }
} } }
mod net { pub mod tunnel { pub fn drain_abandoned() {} } }
mod fs {
pub mod flock { pub fn wake_deferred() {
    assert_ne!(crate::PREEMPT_DEPTH.load(crate::Ordering::Relaxed), 0);
} }
pub mod ufs {
    pub fn wake_deferred() {
        use crate::*;
        assert!(!DEFERRED_LOCK.swap(true, Ordering::Relaxed));
        if PREEMPT_DEPTH.load(Ordering::Relaxed) == 0 {
            // A timer can dispatch fork over the idle lock holder. Fork's
            // syscall guard then prevents that holder from resuming.
            reclaim_preempt_disable();
            assert!(!DEFERRED_LOCK.load(Ordering::Relaxed),
                "fork spins on the deferred UFS mutex held by preempted idle");
            reclaim_preempt_enable();
        }
        DELIVERED.fetch_add(OWED.swap(0, Ordering::Relaxed), Ordering::Relaxed);
        DEFERRED_LOCK.store(false, Ordering::Relaxed);
    }
} }
fn next_reclaim_pass_id(pass: u32) -> u32 { pass }
fn reclaim_preempt_disable() { PREEMPT_DEPTH.fetch_add(1, Ordering::Relaxed); }
fn reclaim_preempt_enable() {
    assert!(PREEMPT_DEPTH.fetch_sub(1, Ordering::Relaxed) > 0);
}
fn reclaim_deferred_process_resources_for_pass(pass: u32, boot_test_owned: bool) -> bool {
    assert!(pass > 0);
    assert!(!boot_test_owned);
    false
}
/// A release that a close leaves wakes the daemon and is work for it until a pass,
/// and one left while the pass runs is work for the next.
#[test]
fn a_deferred_release_is_work_until_a_pass() {
    let _alone = PASSES.lock().unwrap();
    assert!(!release_waits());
    release_deferred();
    assert!(release_waits());
    assert_eq!(DAEMON_WAKES.load(Ordering::Relaxed), 1);
    CLOSE_MEANWHILE.store(true, Ordering::Relaxed);
    reclaim_deferred_process_resources();
    assert!(release_waits());
    reclaim_deferred_process_resources();
    assert!(!release_waits());
}
/// A pass is refused while another runs.
static PASSES: std::sync::Mutex<()> = std::sync::Mutex::new(());
#[test]
fn idle_queue_holder_cannot_be_preempted_by_fork() {
    let _alone = PASSES.lock().unwrap();
    OWED.store(1, Ordering::Relaxed);
    assert!(!reclaim_deferred_process_resources());
    assert_eq!(DELIVERED.load(Ordering::Relaxed), 1);
    assert_eq!(PREEMPT_DEPTH.load(Ordering::Relaxed), 0);
    assert!(!RECLAIM_DRAIN_ACTIVE.load(Ordering::Relaxed));
    assert!(!DEFERRED_LOCK.load(Ordering::Relaxed));
}
'''
with tempfile.TemporaryDirectory(prefix="breenix-ufs-reclaim-") as temporary:
    path = Path(temporary)
    test = path / "check.rs"
    test.write_text(harness.replace("@ROOT@", str(ROOT)))
    subprocess.run([os.environ.get("RUSTC", "rustc"), "--edition=2021", "-Dwarnings",
                    "--test", str(test), "-o", str(path / "check")], check=True)
    subprocess.run([str(path / "check")], check=True)
