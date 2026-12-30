//! The reclaim queue's room and queueing (E1-13c), moved from
//! process_task.rs, which re-exports them.
use super::*;

/// Entries of PENDING_PROCESS_RECLAIMS owed to rooms (`ReclaimRoom`) that are
/// not on a queued receipt: one for each live row (its `exit_reclaim_room`),
/// each exec holding room for its superseded roots, and each receipt the drain
/// has taken out of the queue or parked (E1-13c). Under the queue's lock its
/// spare capacity is at least this count, so a receipt that holds a room
/// queues without growing the queue. Raised only under the queue's lock.
pub(super) static RECLAIM_ROOM_RESERVED: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

/// One entry of reclaim-queue room. While `held` it is counted in
/// `RECLAIM_ROOM_RESERVED`; while its receipt is queued it is spent into the
/// entry the receipt occupies. Given back when dropped held.
pub struct ReclaimRoom {
    held: bool,
}

impl ReclaimRoom {
    fn is_held(&self) -> bool {
        self.held
    }

    /// Its receipt is pushed: the entry the receipt takes is this room's.
    /// Under the queue's lock.
    fn spend(&mut self) {
        if core::mem::replace(&mut self.held, false) {
            RECLAIM_ROOM_RESERVED.fetch_sub(1, Ordering::AcqRel);
        }
    }

    /// Its receipt has left the queue (`taken_from_queue`): the entry it gave up
    /// is owed to it again. Under the queue's lock, in the hold that removed
    /// the receipt, so the spare entry and the count rise together.
    fn hold_again(&mut self) {
        if !core::mem::replace(&mut self.held, true) {
            RECLAIM_ROOM_RESERVED.fetch_add(1, Ordering::AcqRel);
        }
    }
}

impl Drop for ReclaimRoom {
    fn drop(&mut self) {
        if self.held {
            RECLAIM_ROOM_RESERVED.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

/// Hold one entry of room on the reclaim queue for a receipt that a step with
/// no error return will produce: a new row's exit (fork, clone, spawn and
/// process creation, E1-13c) or exec's superseded roots (E1-13). Refused when
/// the queue cannot grow, and then it holds no room. Takes the queue's lock, so
/// the caller holds neither PROCESS_MANAGER nor a scheduler lock.
pub fn reserve_process_reclaim() -> Result<ReclaimRoom, crate::task::fallible::NoMemory> {
    crate::arch_without_interrupts(|| {
        let mut pending = PENDING_PROCESS_RECLAIMS.lock();
        let held = RECLAIM_ROOM_RESERVED.load(Ordering::Acquire);
        pending
            .try_reserve(held.saturating_add(1))
            .map_err(|_| crate::task::fallible::NoMemory)?;
        RECLAIM_ROOM_RESERVED.fetch_add(1, Ordering::AcqRel);
        Ok(ReclaimRoom { held: true })
    })
}

/// Give back the queue's room past its receipts and the entries owed to rooms.
pub(crate) fn release_reclaim_spare() -> bool {
    crate::arch_without_interrupts(|| {
        let mut pending = PENDING_PROCESS_RECLAIMS.lock();
        let owed = pending.len() + RECLAIM_ROOM_RESERVED.load(Ordering::Acquire);
        crate::task::fallible::keep_room(&mut pending, owed)
    })
}

/// `enqueue_process_reclaim` into the room `room` holds, which does not
/// allocate. With no room it queues as `enqueue_process_reclaim` does.
pub(crate) fn enqueue_reserved_process_reclaim(
    reclaim: PendingProcessReclaim,
    room: Option<ReclaimRoom>,
) -> bool {
    if crate::process::process_manager_held_on_current_cpu() {
        crate::trace_count!(crate::tracing::providers::teardown::RECLAIM_ENQUEUE_UNDER_PM);
    }
    let queued = push_pending_or_abandon(reclaim, room);
    if queued {
        RECLAIM_FIRST_QUEUED.fetch_add(1, Ordering::Relaxed);
    }
    queued
}

/// The spare entries a queueing must find, with PENDING_PROCESS_RECLAIMS
/// held, for `receipts` receipts of which `rooms` hold a room: the entries
/// the held rooms are owed (`RECLAIM_ROOM_RESERVED`), which include those
/// receipts' own, and one more for each receipt with no room. A receipt with a
/// room therefore queues into spare capacity, and reserving it does not
/// allocate.
fn room_needed(receipts: usize, rooms: usize) -> usize {
    RECLAIM_ROOM_RESERVED
        .load(Ordering::Acquire)
        .saturating_add(receipts.saturating_sub(rooms))
}

/// A receipt the drain has just removed from the queue, with the queue's lock
/// still held. Its room, if it holds one, is held again in that hold, so the
/// entry it left stays owed to it while the drain has it or it is parked, and
/// its requeue cannot need the queue to grow (E1-13c).
pub(super) fn taken_from_queue(mut reclaim: PendingProcessReclaim) -> PendingProcessReclaim {
    if let Some(room) = reclaim.room.as_mut() {
        room.hold_again();
    }
    reclaim
}

/// Queue `reclaim`, or abandon it when the queue cannot take it. `room` is
/// the receipt's room when the caller carried it apart (exec); a receipt
/// already holding one keeps its own and `room` is given back.
pub(super) fn push_pending_or_abandon(mut reclaim: PendingProcessReclaim, room: Option<ReclaimRoom>) -> bool {
    if reclaim.room.is_none() {
        reclaim.room = room;
    }
    // Whether this receipt's own entry is among the held ones. Only this
    // caller holds the receipt, so the answer cannot change under the lock.
    let rooms = usize::from(reclaim.room.as_ref().is_some_and(ReclaimRoom::is_held));
    let mut reclaim = Some(reclaim);
    let queued = crate::arch_without_interrupts(|| {
        #[cfg(feature = "force_reclaim_queue_contention")]
        probe_forced_contention(reclaim.as_ref().map(|reclaim| reclaim.pid));
        let mut pending = PENDING_PROCESS_RECLAIMS.lock();
        #[cfg(feature = "boot_tests")]
        let reservation = if boot_forces_reclaim_reserve_failure() {
            pending.try_reserve(usize::MAX)
        } else {
            pending.try_reserve(room_needed(1, rooms))
        };
        #[cfg(not(feature = "boot_tests"))]
        let reservation = pending.try_reserve(room_needed(1, rooms));
        if reservation.is_err() {
            false
        } else {
            let mut reclaim = reclaim.take().expect("reclaim queued once");
            if let Some(room) = reclaim.room.as_mut() {
                room.spend();
            }
            pending.push(reclaim);
            RECLAIM_QUEUED_TOTAL.fetch_add(1, Ordering::Release);
            true
        }
    });
    if queued {
        wake_idle_reclaim_daemon();
    }
    if !queued {
        let reclaim = reclaim.take().expect("unqueued reclaim retained");
        let pid = reclaim.pid;
        crate::trace_count!(crate::tracing::providers::teardown::RECLAIM_ABANDONED_UNQUEUED);
        abandon_unqueued_reclaim(reclaim);
        settle_abandoned_retirement(pid);
    }
    queued
}

/// Returns whether the receipt was queued rather than abandoned.
pub(crate) fn enqueue_process_reclaim(mut reclaim: PendingProcessReclaim) -> bool {
    if crate::process::process_manager_held_on_current_cpu() {
        crate::trace_count!(crate::tracing::providers::teardown::RECLAIM_ENQUEUE_UNDER_PM);
    }
    #[cfg(all(target_arch = "aarch64", feature = "force_reclaim_queue_contention"))]
    let forced = force_reclaim_queue_contention(&reclaim).then_some(reclaim.pid);
    // Into the room a fatal exec held for this receipt, when it has one.
    let room = reclaim.room.take();
    let queued = push_pending_or_abandon(reclaim, room);
    if queued {
        RECLAIM_FIRST_QUEUED.fetch_add(1, Ordering::Relaxed);
    }
    #[cfg(all(target_arch = "aarch64", feature = "force_reclaim_queue_contention"))]
    if let Some(pid) = forced {
        if FORCED_CONTENTION_PROBE_FAILED.load(Ordering::Acquire) {
            crate::serial_println!(
                "FORCED_RECLAIM_QUEUE_CONTENTION: pid={pid}'s publisher found the pending queue held by a peer (try-lock probe failed)"
            );
        }
    }
    queued
}

/// Move each parked receipt whose park has ended back to the pending queue.
///
/// One receipt at a time: it leaves the parked queue in one hold, and is
/// queued after that hold ends, so no hold takes the other queue and the sweep
/// stages no receipt in a vector of its own. A receipt holding a room queues
/// into the entry that room is owed (E1-13c), so an exhausted heap cannot keep
/// an ended park parked; one with no room is queued, or abandoned and counted
/// with its row settled, by `push_pending_or_abandon` (#3385 review).
pub(super) fn unpark_sweep_with_snapshot(snapshot: scheduler::RetirementSnapshot, row_epoch: u64) {
    // Where the scan resumes. A removal moves the last receipt into `index`,
    // so it is examined next; a peer's removal in between can only defer a
    // receipt to the next sweep.
    let mut index = 0;
    loop {
        let next = crate::arch_without_interrupts(|| {
            let mut parked = PARKED_PROCESS_RECLAIMS.lock();
            while index < parked.len() {
                let reason = parked[index]
                    .parked
                    .as_ref()
                    .and_then(|record| record.unpark_reason(&snapshot, row_epoch));
                if let Some(reason) = reason {
                    let mut reclaim = parked.swap_remove(index);
                    reclaim.parked = None;
                    reclaim.proof_failures = 0;
                    record_unpark(reason);
                    return Some(reclaim);
                }
                index += 1;
            }
            None
        });
        let Some(reclaim) = next else {
            break;
        };
        push_pending_or_abandon(reclaim, None);
    }
}
