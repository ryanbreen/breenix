//! `swapd`, the kernel thread that writes pages to swap when frames run short.
//!
//! The page daemon asks for frames when clean file pages were not enough
//! (`file_map::page_daemon`), and so does a fault that finds no frame
//! (`KernelFaultEnv::reclaim`), which then waits for a pass to end.

use super::paging::{Batch, BATCH};
use super::{last_process, next_space, AREAS};
use crate::memory::layout::USER_STACK_REGION_END;
use crate::memory::zone::ZONES;
use crate::sync::Progress;
use crate::syscall::errno::ENOMEM;
use crate::task::park::{self, WaitMode};
use crate::task::waitqueue::WaitQueueHead;
use core::sync::atomic::{AtomicUsize, Ordering};

/// The frames asked for since the last pass began.
static WANTED: AtomicUsize = AtomicUsize::new(0);
/// The zones they may come from, a bit for each. Those of one pass's requests
/// are taken together.
static WANTED_IN: AtomicUsize = AtomicUsize::new(0);
/// Frames of either zone: a user page can be in each.
pub(crate) const ANY_ZONE: usize = (1 << ZONES) - 1;
static WAKE: WaitQueueHead = WaitQueueHead::new();
/// Moves at the end of each pass. Set once `swapd` runs.
static PASSES: spin::Once<Progress> = spin::Once::new();

/// How long pages the device had no memory for wait before they are tried again.
const RETRY_NS: u64 = 200_000_000;

/// The pages a pass looks at before it takes recently used ones too. Memory can
/// be full of them, and a fault may be waiting for the pass.
const SPARED: usize = 16 * 1024;

/// The pages, and processes, a pass looks at before it ends with what it found.
/// Memory can also be full of pages that may not go. The next pass goes on from
/// where this one was.
const MOST_LOOKS: usize = 1 << 20;

/// Start `swapd`, at the first swapon(2). The caller is the only one
/// (`Changing`). A failed start is tried again by the next swapon.
pub(super) fn start() -> Result<(), u64> {
    if PASSES.is_completed() {
        return Ok(());
    }
    crate::task::kthread::kthread_run(swapd, "swapd").map_err(|_| ENOMEM as u64)?;
    PASSES.call_once(Progress::new);
    Ok(())
}

/// Ask for `frames` frames of `zones`, and return the progress to wait on for
/// the pass that looks for them. Without a free slot there is no pass to wait
/// for.
pub(crate) fn ask(frames: usize, zones: usize) -> Option<(&'static Progress, u64)> {
    if !super::on() || AREAS.lock().room() == 0 {
        return None;
    }
    let passes = PASSES.get()?;
    // Read before the request: the pass that sees the request ends later.
    let seen = passes.seq();
    // The zones first, as the pass reads them last.
    WANTED_IN.fetch_or(zones, Ordering::SeqCst);
    WANTED.fetch_max(frames.max(1), Ordering::SeqCst);
    WAKE.wake_up();
    Some((passes, seen))
}

fn swapd() {
    let mut hand = Hand { pid: 0, address: 0, last: 0, round: 1 };
    let mut batch = Batch::new();
    loop {
        let asked = || WANTED.load(Ordering::SeqCst) != 0;
        let retry = batch.waiting().then(|| super::now() + RETRY_NS);
        let _ = park::wait(&WAKE, asked, retry, WaitMode::Uninterruptible);
        let want = WANTED.swap(0, Ordering::SeqCst);
        if want == 0 {
            batch.write();
            continue;
        }
        // An earlier pass can have taken this request's zones with its own.
        batch.zones = match WANTED_IN.swap(0, Ordering::SeqCst) {
            0 => ANY_ZONE,
            zones => zones,
        };
        hand.pass(want.max(BATCH), &mut batch);
        if let Some(passes) = PASSES.get() {
            passes.advance();
        }
    }
}

/// Where the last pass stopped. The next goes on from there, so each page of
/// each process has its turn before any has a second.
struct Hand {
    pid: u64,
    address: u64,
    /// The last process of this round. One made since has its turn in the next,
    /// so a round ends however fast processes are made.
    last: u64,
    round: u64,
}

impl Hand {
    /// Write pages out until `want` frames are free, there is no slot, it has
    /// looked at `MOST_LOOKS`, or it has been round the processes twice: the
    /// first look may only clear the record of a page's use.
    fn pass(&mut self, want: usize, batch: &mut Batch) {
        let mut freed = batch.write();
        let mut turns = 0;
        batch.looked = 0;
        while turns < 3 && !batch.waiting() && batch.looked < MOST_LOOKS {
            let Some((pid, space)) = next_space(self.pid, self.last) else {
                turns += 1;
                *self = Self { pid: 0, address: 0, last: last_process(), round: self.round + 1 };
                continue;
            };
            batch.looked += 1;
            if pid != self.pid || self.address == 0 {
                (self.pid, self.address) = (pid, 0);
                // Another thread's row may have had its turn for the process.
                if core::mem::replace(&mut space.tables().swap_round, self.round) == self.round {
                    self.pid += 1;
                    continue;
                }
            }
            while self.address < USER_STACK_REGION_END {
                // Kept for when no memory is left to record a page with.
                batch.spare.fill();
                // A process that is changing its mappings is left for later.
                let Some(mapping) = space.try_write() else { break };
                let mut tables = space.tables();
                let spare_used = batch.looked < SPARED;
                self.address = batch.fill(&mapping, &mut tables, self.address..USER_STACK_REGION_END, spare_used);
                drop(tables);
                drop(mapping);
                freed += batch.write();
                if freed >= want || batch.refused || batch.waiting() || batch.looked >= MOST_LOOKS {
                    return;
                }
            }
            (self.pid, self.address) = (pid + 1, 0);
        }
    }
}
