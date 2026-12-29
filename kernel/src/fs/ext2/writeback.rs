//! Task-context suffix and orphan finalization. Idle waits are event driven;
//! only a spent guard budget or an I/O failure needs a timed retry.

use crate::task::thread::ThreadState;
use crate::task::waitqueue::{PrepareOutcome, WaitQueue};
use core::sync::atomic::{AtomicBool, Ordering};

static PENDING: AtomicBool = AtomicBool::new(false);
static ORPHANS: AtomicBool = AtomicBool::new(false);
/// A bounded metadata commit window groups namespace removals. Unlink and
/// close need not flush; quarantined allocations remain unavailable until
/// the finalizer's shared pointer-detachment barrier succeeds.
const ORPHAN_COMMIT_NS: u64 = 50_000_000;
static WORK: WaitQueue = WaitQueue::new();

/// Publish before waking. Handle drops can run under the process manager, so
/// deliver the wake through the deferred I/O path rather than locking the
/// scheduler inline. No filesystem guard or disk I/O belongs in this path.
pub(super) fn request() {
    PENDING.store(true, Ordering::Release);
    WORK.notify_all_deferred();
}

pub(super) fn request_orphan() {
    ORPHANS.store(true, Ordering::Release);
    request();
}

pub fn init() -> Result<(), &'static str> {
    static START: spin::Once<Result<(), &'static str>> = spin::Once::new();
    *START.call_once(|| crate::task::kthread::kthread_run(service, "ext2-writeback")
        .map(|_| ())
        .map_err(|_| "Failed to start ext2 finalization service"))
}

fn wait(waiters: &WaitQueue, deadline: Option<u64>, condition: impl FnOnce() -> bool) {
    match waiters.begin_wait_if(ThreadState::BlockedOnIO, deadline, condition) {
        PrepareOutcome::Mismatch => return,
        PrepareOutcome::PublishFailed => panic!("Ext2 wait could not publish its scheduler thread"),
        PrepareOutcome::OutOfMemory => { crate::task::scheduler::yield_current(); return; }
        PrepareOutcome::Queued => {}
    }
    #[cfg(target_arch = "x86_64")]
    crate::task::scheduler::yield_current();
    crate::task::waitqueue::schedule_current_wait();
    waiters.leave();
}

/// The service releases its filesystem guard before giving a writer a turn.
pub(crate) fn pause(nanoseconds: u64) {
    let waiters = WaitQueue::new();
    let (seconds, nanos) = crate::time::get_monotonic_time_ns();
    let deadline = (seconds as u64)
        .saturating_mul(1_000_000_000)
        .saturating_add(nanos as u64)
        .saturating_add(nanoseconds);
    wait(&waiters, Some(deadline), || true);
}

fn service() {
    loop {
        // Device waits release this syscall-style brake while blocked and
        // restore it on return. Restore the kthread's preemption state each
        // pass. The brake is a `park::Braked` guard (E2.2, design §3.2), so
        // the park contract treats the pass as a syscall-shaped context.
        let braked = crate::task::park::Braked::new();

        let mut more = false;
        let mut retry = false;
        if PENDING.swap(false, Ordering::AcqRel) {
            for slot in super::mount_slots() {
                let Ok(mut guard) = super::fs_write_raw(slot) else { retry = true; continue; };
                if let Some(fs) = guard.as_mut() {
                    match fs.finalize_metadata() {
                        super::Finalize::Idle => {}
                        super::Finalize::More => more = true,
                        super::Finalize::Retry => retry = true,
                    }
                }
            }
            for slot in super::mount_slots() {
                match super::service_mapped_writeback(slot) {
                    Ok(pending) => more |= pending,
                    Err(_) => retry = true,
                }
            }
            if ORPHANS.swap(false, Ordering::AcqRel) {
                // No mount, inode, map or process lock is held while waiting.
                pause(ORPHAN_COMMIT_NS);
                // Requests during the window are included in the snapshot
                // below. A later request keeps both its flag and wake.
                ORPHANS.store(false, Ordering::Release);
            }
            for slot in super::mount_slots() {
                let Ok(mut guard) = super::fs_write_raw(slot) else { retry = true; continue; };
                if let Some(fs) = guard.as_mut() {
                    match fs.finalize_pending_orphans() {
                        super::Finalize::Idle => {}
                        super::Finalize::More => more = true,
                        super::Finalize::Retry => retry = true,
                    }
                }
            }
        }
        super::volume::release_retired();
        if more || retry {
            PENDING.store(true, Ordering::Release);
            pause(if retry { 100_000_000 } else { 1_000_000 });
        } else {
            // The condition and publication are serialized with request's
            // wake under WORK's lock, closing both sides of the sleep race.
            wait(&WORK, None, || !PENDING.load(Ordering::Acquire));
        }

        drop(braked);
    }
}
