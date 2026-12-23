//! `swapd`, the kernel thread that writes pages to swap when frames run short.
//!
//! The page daemon asks for frames when clean file pages were not enough
//! (`file_map::page_daemon`), and so does a fault that finds no frame
//! (`KernelFaultEnv::reclaim`), which then waits for a pass to end.

use super::paging::{Batch, BATCH};
use super::{next_space, shadow, AREAS};
use crate::memory::layout::USER_STACK_REGION_END;
use crate::sync::Progress;
use crate::syscall::errno::ENOMEM;
use crate::task::park::{self, WaitMode};
use crate::task::waitqueue::WaitQueueHead;
use core::sync::atomic::{AtomicUsize, Ordering};

/// The frames asked for since the last pass began.
static WANTED: AtomicUsize = AtomicUsize::new(0);
static WAKE: WaitQueueHead = WaitQueueHead::new();
/// Moves at the end of each pass. Set once `swapd` runs.
static PASSES: spin::Once<Progress> = spin::Once::new();

/// How long pages the device had no memory for wait before they are tried again.
const RETRY_NS: u64 = 200_000_000;

/// The pages a pass looks at before it takes recently used ones too. Memory can
/// be full of them, and a fault may be waiting for the pass.
const SPARED: usize = 16 * 1024;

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

/// Ask for `frames` frames, and return the progress to wait on for the pass
/// that looks for them. Without a free slot there is no pass to wait
/// for.
pub(crate) fn ask(frames: usize) -> Option<(&'static Progress, u64)> {
    if !super::on() || AREAS.lock().room() == 0 {
        return None;
    }
    let passes = PASSES.get()?;
    // Read before the request: the pass that sees the request ends later.
    let seen = passes.seq();
    WANTED.fetch_max(frames.max(1), Ordering::SeqCst);
    WAKE.wake_up();
    Some((passes, seen))
}

fn swapd() {
    let mut hand = Hand { pid: 0, address: 0 };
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
}

impl Hand {
    /// Write pages out until `want` frames are free, there is no slot, or it
    /// has been round the processes twice: the first look may only clear the
    /// record of a page's use.
    fn pass(&mut self, want: usize, batch: &mut Batch) {
        let mut freed = batch.write();
        let mut turns = 0;
        batch.looked = 0;
        while turns < 3 && !batch.waiting() {
            let Some((pid, space)) = next_space(self.pid) else {
                turns += 1;
                *self = Self { pid: 0, address: 0 };
                continue;
            };
            if pid != self.pid {
                *self = Self { pid, address: 0 };
            }
            while self.address < USER_STACK_REGION_END {
                // Kept for when no memory is left to record a page with.
                batch.spare = batch.spare.take().or_else(shadow::chunk);
                // A process that is changing its mappings is left for later.
                let Some(mapping) = space.try_write() else { break };
                let mut tables = space.tables();
                let spare_used = batch.looked < SPARED;
                self.address = batch.fill(&mapping, &mut tables, self.address..USER_STACK_REGION_END, spare_used);
                drop(tables);
                drop(mapping);
                freed += batch.write();
                if freed >= want || batch.refused || batch.waiting() {
                    return;
                }
            }
            *self = Self { pid: pid + 1, address: 0 };
        }
    }
}
