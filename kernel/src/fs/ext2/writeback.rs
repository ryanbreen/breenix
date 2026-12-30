//! Task-context suffix and orphan finalization. Idle waits are event driven;
//! only a spent guard budget or an I/O failure needs a timed retry.

use crate::task::first_use::FirstUse;
use crate::task::kthread::{self, KthreadHandle};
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
/// A mount holds writes back, and one has used half of the room for them.
static HELD: AtomicBool = AtomicBool::new(false);
static HALF: AtomicBool = AtomicBool::new(false);
/// How long a write waits at most for others to join it, when no sync asks for
/// it before. A power cut takes back at most this much of what was not synced.
const HOLD_NS: u64 = 5_000_000_000;

/// Publish before waking. Handle drops can run under the process manager, so
/// deliver the wake through the deferred I/O path rather than locking the
/// scheduler inline. No filesystem guard or disk I/O belongs in this path.
pub(super) fn request() {
    PENDING.store(true, Ordering::Release);
    WORK.notify_all_deferred();
}

/// `MountDevice::hold_back`'s wake: one for the first write of each `HOLD_NS`.
pub(super) fn held_back(half: bool) {
    let first = !HELD.swap(true, Ordering::AcqRel);
    if half {
        HALF.store(true, Ordering::Release);
    }
    if first || half {
        WORK.notify_all_deferred();
    }
}

pub(super) fn request_orphan() {
    ORPHANS.store(true, Ordering::Release);
    request();
}

pub fn init() -> Result<(), &'static str> {
    static THREAD: FirstUse<KthreadHandle> = FirstUse::new();
    THREAD.start(|| kthread::service(service, "ext2-writeback"))
        .map(|_| ())
        .map_err(|_| "Failed to start ext2 finalization service")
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

/// The service releases its filesystem guard before giving a writer a turn. No
/// kill ends a pause, and a caller that a kill may end looks for one after it: a
/// wait outside of a section is refused then (`KillCustody`).
pub(crate) fn pause(nanoseconds: u64) {
    let _custody = crate::task::thread::KillCustody::try_enter();
    let waiters = WaitQueue::new();
    wait(&waiters, Some(in_time(nanoseconds)), || true);
}

/// The time `nanoseconds` from now.
fn in_time(nanoseconds: u64) -> u64 {
    let (seconds, nanos) = crate::time::get_monotonic_time_ns();
    (seconds as u64)
        .saturating_mul(1_000_000_000)
        .saturating_add(nanos as u64)
        .saturating_add(nanoseconds)
}

/// Give the disks what the mounts hold back, once it has waited long enough or
/// takes half of the room. Returns when it will have, if there is some.
fn write_held(due: Option<u64>) -> Option<u64> {
    let due = due.or_else(|| HELD.load(Ordering::Acquire).then(|| in_time(HOLD_NS)))?;
    let is_due = in_time(0) >= due;
    if !HALF.swap(false, Ordering::AcqRel) && !is_due {
        return Some(due);
    }
    // Cleared first: a write that comes meanwhile asks again.
    HELD.store(false, Ordering::Release);
    for slot in super::mount_slots() {
        if super::write_held(slot, is_due) {
            HELD.store(true, Ordering::Release);
        }
    }
    HELD.load(Ordering::Acquire).then(|| if is_due { in_time(HOLD_NS) } else { due })
}

fn service() {
    let mut due = None;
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
                    let outcome = fs.finalize_metadata();
                    match super::after_barrier(guard, outcome) {
                        super::Finalize::Idle => {}
                        super::Finalize::More | super::Finalize::Barrier => more = true,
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
                match super::service_orphans(slot) {
                    super::Finalize::Idle => {}
                    super::Finalize::More | super::Finalize::Barrier => more = true,
                    super::Finalize::Retry => retry = true,
                }
            }
        }
        due = write_held(due);
        super::volume::release_retired();
        if more || retry {
            PENDING.store(true, Ordering::Release);
            pause(if retry { 100_000_000 } else { 1_000_000 });
        } else {
            // The condition and publication are serialized with request's
            // wake under WORK's lock, closing both sides of the sleep race.
            wait(&WORK, due, || {
                !PENDING.load(Ordering::Acquire) && !HALF.load(Ordering::Acquire)
                    && (due.is_some() || !HELD.load(Ordering::Acquire))
            });
        }

        drop(braked);
    }
}
