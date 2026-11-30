//! The dirty limit and the charge taken before pages become dirty (E3 plan,
//! sections 11.4 and 11.5).
//!
//! ```text
//! dirtyable  = free frames + clean, unmapped, reclaimable cache frames
//! limit      = dirtyable / 5
//! background = dirtyable / 10
//! ```
//!
//! The ratios are tuning constants, not RAM ceilings. A write charges each
//! part's newly dirtied pages with one compare-and-add that fails if the
//! global count would pass `limit`, so N concurrent writers cannot pass it by
//! N writes. The one charge allowed past `limit` is a part admitted alone
//! while its mount holds no other charge and the global count is within
//! `limit`, which keeps BreenFS's progress rule and lets one part at a time,
//! across the mounts sharing the count, pass `limit`; a part is at most
//! `limit / 2`. Each mount's charge is a count of its
//! own ([`MountCharge`]) that the charge updates, and the lone part claims it
//! while it reads 0, so two writers overlapping on one mount cannot both take it.
//!
//! Units are frames. The module has no kernel dependency.

use core::sync::atomic::{AtomicU64, Ordering};

const LIMIT_DIVISOR: u64 = 5;
const BACKGROUND_DIVISOR: u64 = 10;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    pub limit: u64,
    pub background: u64,
}

impl Limits {
    /// The limits for the frames that could hold dirty data.
    pub const fn from_dirtyable(free_frames: u64, clean_reclaimable: u64) -> Limits {
        let dirtyable = free_frames.saturating_add(clean_reclaimable);
        Limits {
            limit: dirtyable / LIMIT_DIVISOR,
            background: dirtyable / BACKGROUND_DIVISOR,
        }
    }

    /// The largest write part, at least one page so a write progresses.
    pub const fn part_pages(&self) -> u64 {
        let part = self.limit / 2;
        if part == 0 {
            1
        } else {
            part
        }
    }

    /// A mount's share of `background` while `writers` mounts hold dirty data.
    pub const fn mount_background(&self, writers: u64) -> u64 {
        let writers = if writers == 0 { 1 } else { writers };
        self.background / writers
    }
}

/// A mount's account of the cache frames that stores through shared writable
/// mappings dirtied (`MAPPED_DIRTY`, E3 plan 11.5, E3-8b). A page cache tells
/// its mount how many of its frames hold such stores as that number changes;
/// the mount charges a frame without the check when a store fault dirties it,
/// and counts the frames in the charge it settles to, so a cleaned frame's
/// charge goes at the mount's next settle. Callable with any lock held: the
/// implementation only does atomic arithmetic.
pub trait StoreCharge: Send + Sync {
    /// `pages` more frames hold mapped stores.
    fn stored(&self, pages: u64);
    /// `pages` fewer frames hold mapped stores: they were cleaned, truncated
    /// or discarded, or their cache went.
    fn cleaned(&self, pages: u64);
}

/// A charge did not fit: the writer requests its mount's commit and parks on
/// the writeback-progress channel, then retries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Throttle {
    pub charged: u64,
    pub limit: u64,
}

/// What one mount holds of the global dirty count. Its charges and releases
/// go through [`DirtyCount`] with it, which keeps the two counts together.
pub struct MountCharge {
    charged: AtomicU64,
}

impl MountCharge {
    pub const fn new() -> MountCharge {
        MountCharge {
            charged: AtomicU64::new(0),
        }
    }

    pub fn charged(&self) -> u64 {
        self.charged.load(Ordering::Acquire)
    }
}

impl Default for MountCharge {
    fn default() -> Self {
        MountCharge::new()
    }
}

/// The global count of frames dirty data holds: `DIRTY` and `MAPPED_DIRTY`
/// pages, `WRITEBACK` frames a batch still holds, and mapped bounce copies.
pub struct DirtyCount {
    charged: AtomicU64,
}

impl DirtyCount {
    pub const fn new() -> DirtyCount {
        DirtyCount {
            charged: AtomicU64::new(0),
        }
    }

    pub fn charged(&self) -> u64 {
        self.charged.load(Ordering::Acquire)
    }

    /// Charge `pages` of `mount` before they become dirty. A part that would
    /// pass `limit` is admitted only as the lone part of a mount that holds
    /// no charge, while the global count is within `limit`: it claims the
    /// mount's count while it reads 0, so of writers that overlap on one
    /// mount at most one is admitted past `limit`, and it adds to the global
    /// count only from a value within `limit`, so one part at a time across the mounts is.
    pub fn try_charge(&self, mount: &MountCharge, pages: u64, limit: u64) -> Result<(), Throttle> {
        // The mount's count first, so a lone part's claim below sees the
        // mount's charges that are in progress.
        mount.charged.fetch_add(pages, Ordering::AcqRel);
        let mut current = self.charged.load(Ordering::Acquire);
        loop {
            let next = current.saturating_add(pages);
            if next > limit {
                break;
            }
            match self
                .charged
                .compare_exchange_weak(current, next, Ordering::AcqRel, Ordering::Acquire)
            {
                Ok(_) => return Ok(()),
                Err(seen) => current = seen,
            }
        }
        // Over the limit: withdraw from the mount, then claim the lone part's
        // exception, which needs the mount's count to read 0 and the global
        // count to be within `limit`, so one part at a time, across the mounts,
        // passes it (#3384 review).
        mount.charged.fetch_sub(pages, Ordering::AcqRel);
        if mount
            .charged
            .compare_exchange(0, pages, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            current = self.charged.load(Ordering::Acquire);
            while current <= limit {
                match self.charged.compare_exchange_weak(
                    current,
                    current.saturating_add(pages),
                    Ordering::AcqRel,
                    Ordering::Acquire,
                ) {
                    Ok(_) => return Ok(()),
                    Err(seen) => current = seen,
                }
            }
            mount.charged.fetch_sub(pages, Ordering::AcqRel);
        }
        Err(Throttle {
            charged: current,
            limit,
        })
    }

    /// Charge a store fault's page without the check (until E3-11 a store
    /// fault does not park; mapped admission and the background freeze catch up).
    pub fn charge_unchecked(&self, mount: &MountCharge, pages: u64) {
        mount.charged.fetch_add(pages, Ordering::AcqRel);
        self.charged.fetch_add(pages, Ordering::AcqRel);
    }

    /// Release `pages` of `mount` whose frames became clean, were truncated,
    /// or were freed by their batch. Returns the global count after the
    /// release.
    pub fn release(&self, mount: &MountCharge, pages: u64) -> u64 {
        let held = mount.charged.fetch_sub(pages, Ordering::AcqRel);
        debug_assert!(held >= pages, "mount dirty count released below zero");
        let previous = self.charged.fetch_sub(pages, Ordering::AcqRel);
        debug_assert!(previous >= pages, "dirty count released below zero");
        previous - pages
    }

    /// Whether the count has passed `background`, so the page daemon asks each
    /// mount with dirty pages to freeze.
    pub fn over_background(&self, limits: &Limits) -> bool {
        self.charged() > limits.background
    }

    /// Move `mount`'s charge to `held`, the frames its dirty data holds now:
    /// a charge taken for pages that did not become dirty, or pages that
    /// became clean, are released, and pages that became dirty without a
    /// charge are charged without the check. Its caller excludes the mount's
    /// other charges and releases. Returns whether any charge was released.
    pub fn settle(&self, mount: &MountCharge, held: u64) -> bool {
        let charged = mount.charged();
        if held < charged {
            self.release(mount, charged - held);
            true
        } else {
            if held > charged {
                self.charge_unchecked(mount, held - charged);
            }
            false
        }
    }
}

/// How many throttled writers keep their arrival order. A writer that parks
/// while this many are queued waits for room in the queue, unordered.
pub const QUEUE_SLOTS: u64 = 64;
const NO_TICKET: u64 = u64::MAX;

/// Throttled writers retry in arrival order (11.5), so a light writer is not
/// starved behind a heavy one: each takes a ticket when its charge fails, and
/// only the ticket being served may charge. A writer that arrives while
/// tickets are queued queues behind them instead of charging. The head leaves
/// the queue when its charge fits, or when it is killed; a killed writer
/// behind the head marks its ticket, and the head's departure skips it.
///
/// Live and marked tickets lie within `QUEUE_SLOTS` of the head, so each has
/// a mark slot of its own.
pub struct ArrivalQueue {
    next: AtomicU64,
    serving: AtomicU64,
    left: [AtomicU64; QUEUE_SLOTS as usize],
}

impl ArrivalQueue {
    pub const fn new() -> ArrivalQueue {
        ArrivalQueue {
            next: AtomicU64::new(0),
            serving: AtomicU64::new(0),
            left: [const { AtomicU64::new(NO_TICKET) }; QUEUE_SLOTS as usize],
        }
    }

    /// Whether no writer is queued, so an arriving writer may charge.
    pub fn idle(&self) -> bool {
        let serving = self.serving.load(Ordering::SeqCst);
        self.next.load(Ordering::SeqCst) == serving
    }

    /// Queue behind the writers already waiting. While the queue is full
    /// there is no ticket: the writer waits for a departure and asks again.
    pub fn enter(&self) -> Option<u64> {
        let mut next = self.next.load(Ordering::SeqCst);
        loop {
            if next.wrapping_sub(self.serving.load(Ordering::SeqCst)) >= QUEUE_SLOTS {
                return None;
            }
            match self.next.compare_exchange_weak(next, next + 1, Ordering::SeqCst, Ordering::SeqCst) {
                Ok(_) => return Some(next),
                Err(seen) => next = seen,
            }
        }
    }

    /// Whether `ticket` is the head, the one writer that may charge.
    pub fn turn(&self, ticket: u64) -> bool {
        self.serving.load(Ordering::SeqCst) == ticket
    }

    /// The head `ticket` leaves: its charge fit. The next live ticket becomes
    /// the head.
    pub fn depart(&self, ticket: u64) {
        if self.serving.compare_exchange(ticket, ticket + 1, Ordering::SeqCst, Ordering::SeqCst).is_ok() {
            self.skip_marked(ticket + 1);
        }
    }

    /// `ticket` leaves before its charge fit (its writer was killed). The
    /// head departs; a ticket behind it is marked, and skipped when it would
    /// become the head.
    pub fn leave(&self, ticket: u64) {
        if self.turn(ticket) {
            self.depart(ticket);
            return;
        }
        let slot = &self.left[(ticket % QUEUE_SLOTS) as usize];
        slot.store(ticket, Ordering::SeqCst);
        // The head can have reached this ticket before the mark landed.
        if self.turn(ticket) && slot.compare_exchange(ticket, NO_TICKET, Ordering::SeqCst, Ordering::SeqCst).is_ok() {
            self.depart(ticket);
        }
    }

    fn skip_marked(&self, mut head: u64) {
        loop {
            let slot = &self.left[(head % QUEUE_SLOTS) as usize];
            if slot.compare_exchange(head, NO_TICKET, Ordering::SeqCst, Ordering::SeqCst).is_err() {
                return;
            }
            if self.serving.compare_exchange(head, head + 1, Ordering::SeqCst, Ordering::SeqCst).is_err() {
                return;
            }
            head += 1;
        }
    }
}

impl Default for ArrivalQueue {
    fn default() -> Self {
        ArrivalQueue::new()
    }
}

impl Default for DirtyCount {
    fn default() -> Self {
        DirtyCount::new()
    }
}
