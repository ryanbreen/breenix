//! `swapd`, the kernel thread that writes pages to swap when frames run short.
//!
//! The page daemon asks for frames when clean file pages were not enough
//! (`file_map::page_daemon`), and so does a fault that finds no frame
//! (`KernelFaultEnv::reclaim`), which then waits for a pass to end.

use super::paging::{Batch, BATCH};
use super::{last_process, next_space, AREAS};
use crate::memory::layout::USER_STACK_REGION_END;
use crate::memory::oom;
use crate::memory::zone::ZONES;
use crate::sync::Progress;
use crate::syscall::errno::ENOMEM;
use crate::task::first_use::FirstUse;
use crate::task::kthread::service;
use crate::task::park::{self, WaitMode};
use crate::task::waitqueue::WaitQueue;
use core::sync::atomic::{AtomicUsize, Ordering};

/// The frames asked for since the last pass began.
static WANTED: AtomicUsize = AtomicUsize::new(0);
/// The zones they may come from, a bit for each. Those of one pass's requests
/// are taken together.
static WANTED_IN: AtomicUsize = AtomicUsize::new(0);
/// Frames of either zone: a user page can be in each.
pub(crate) const ANY_ZONE: usize = (1 << ZONES) - 1;
static WAKE: WaitQueue = WaitQueue::new();
/// Moves at the end of each pass. Set once `swapd` runs.
static PASSES: FirstUse<Progress> = FirstUse::new();

/// The longest that a page the device had no memory for waits before it is tried
/// again. Memory that comes free ends the wait before.
pub(super) const RETRY_NS: u64 = 200_000_000;

/// The pages a pass looks at before it takes recently used ones too. Memory can
/// be full of them, and a fault may be waiting for the pass.
const SPARED: usize = 16 * 1024;

/// The pages, and processes, a pass looks at before it ends with what it found.
/// Memory can also be full of pages that may not go. The next pass goes on from
/// where this one was.
const MOST_LOOKS: usize = 1 << 20;

/// Start `swapd`, at the first swapon(2).
pub(super) fn start() -> Result<(), u64> {
    PASSES.start(|| service(swapd, "swapd").map(|_| Progress::new())).map(|_| ()).map_err(|_| ENOMEM as u64)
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
    WAKE.notify_all();
    Some((passes, seen))
}

/// The last area was given up: `swapd` needs its spare tables no longer.
pub(super) fn rest() {
    WAKE.notify_all();
}

fn swapd() {
    let _paging = park::Paging::new();
    let mut hand = Hand { pid: 0, address: 0, last: 0, round: 1 };
    // Pages that a device had no memory for are in `late`, and in `batch` too
    // once a second device is short.
    let (mut batch, mut late) = (Batch::new(), Batch::new());
    loop {
        let asked = || WANTED.load(Ordering::SeqCst) != 0 || !super::on() && !batch.spare.is_empty();
        let retry = late.waiting().then(|| super::now() + RETRY_NS);
        let _ = park::wait(&WAKE, asked, retry, WaitMode::Uninterruptible);
        // Read before the pass, so what comes free during it counts.
        let memory = oom::freed();
        let want = WANTED.swap(0, Ordering::SeqCst);
        let mut freed = late.write() + batch.write();
        set_short(&mut batch, &mut late);
        if want == 0 {
            if !super::on() {
                batch.spare = Default::default();
            }
            continue;
        }
        // An earlier pass can have taken this request's zones with its own.
        batch.zones = match WANTED_IN.swap(0, Ordering::SeqCst) {
            0 => ANY_ZONE,
            zones => zones,
        };
        freed = hand.pass(want.max(BATCH), freed, &mut batch, &mut late);
        if freed == 0 && late.waiting() {
            // Whoever waits for this pass gives up after a few. Each is to last
            // until the device can have found memory.
            if let Some(memory) = memory {
                oom::wait_for_freed(memory, super::now() + RETRY_NS);
            }
        }
        if let Some(passes) = PASSES.get() {
            passes.advance();
        }
    }
}

/// Keep new pages from the areas that pages are waiting for, and make room for
/// them in `batch` if `late` is empty.
fn set_short(batch: &mut Batch, late: &mut Batch) {
    if batch.waiting() && !late.waiting() {
        batch.set_aside(late);
    }
    AREAS.lock().set_short(batch.short() | late.short());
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
    /// first look may only clear the record of a page's use. Returns the frames
    /// that are free, of which there were `freed`.
    fn pass(&mut self, want: usize, mut freed: usize, batch: &mut Batch, late: &mut Batch) -> usize {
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
                if batch.waiting() {
                    set_short(batch, late);
                }
                if freed >= want || batch.refused || batch.waiting() || batch.looked >= MOST_LOOKS {
                    return freed;
                }
            }
            (self.pid, self.address) = (pid + 1, 0);
        }
        freed
    }
}
