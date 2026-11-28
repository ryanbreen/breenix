//! The readahead window (E3 plan, sections 8.1 and 8.2).
//!
//! Each open file description, and each file VMA, carries a [`Readahead`].
//! A miss at index i is sequential if i follows the last window or lies in it;
//! then the window doubles, up to `max`. Otherwise it
//! resets to the request, rounded up to 4 pages. The first read at offset 0
//! starts at twice the request, since files read from their start are usually
//! read through (McKusick et al. 2014, ch. 9; McVoy and Kleiman 1991).
//!
//! The window on each path is clipped to `max` by [`clip`], and a demanded
//! request larger than `max` is filled in successive windows of at most `max`.
//!
//! Units are pages. The module has no kernel dependency.

/// The readahead cap in pages: 2 MiB of 4 KiB pages. A tuning constant, not a
/// RAM ceiling.
pub const CAP_PAGES: u32 = 512;

/// The rounding of a reset window.
const RESET_ROUND: u32 = 4;

/// No asynchronous trigger in the window.
pub const NO_TRIGGER: u64 = u64::MAX;

/// The largest window: the device's maximum transfer times its queue depth,
/// at most [`CAP_PAGES`], halved while a zone's pressure flag is set, and at
/// least one page.
pub fn max_window(max_transfer_pages: u32, queue_depth: u32, pressure: bool) -> u32 {
    let mut max = max_transfer_pages
        .saturating_mul(queue_depth.max(1))
        .min(CAP_PAGES);
    if pressure {
        max /= 2;
    }
    max.max(1)
}

/// The one cap that windows pass through.
pub fn clip(pages: u64, max: u32) -> u32 {
    pages.min(u64::from(max.max(1))) as u32
}

/// An access-pattern hint (`POSIX_FADV_*`, `MADV_*`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hint {
    Normal,
    /// Start at `max`.
    Sequential,
    /// No growth: the window is the request.
    Random,
}

/// A window to claim and fill: pages `[start, start + size)`. `trigger` is
/// the first page past the demanded ones, which gets `READAHEAD`, or
/// [`NO_TRIGGER`] when the whole window is demanded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Window {
    pub start: u64,
    pub size: u32,
    pub trigger: u64,
}

impl Window {
    pub fn end(&self) -> u64 {
        self.start.saturating_add(u64::from(self.size))
    }
}

/// The readahead state of one description or VMA.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Readahead {
    prev: u64,
    start: u64,
    size: u32,
    async_at: u64,
    hint: Hint,
    fresh: bool,
}

impl Readahead {
    pub const fn new() -> Readahead {
        Readahead {
            prev: 0,
            start: 0,
            size: 0,
            async_at: NO_TRIGGER,
            hint: Hint::Normal,
            fresh: true,
        }
    }

    pub fn set_hint(&mut self, hint: Hint) {
        self.hint = hint;
    }

    /// The page whose hit queues the next window.
    pub const fn async_at(&self) -> u64 {
        self.async_at
    }

    fn sequential(&self, index: u64) -> bool {
        !self.fresh
            && (index == self.prev.wrapping_add(1)
                || (index >= self.start && index < self.start.saturating_add(u64::from(self.size))))
    }

    /// The window for a miss at `index` demanding `request` pages.
    pub fn on_miss(&mut self, index: u64, request: u64, max: u32) -> Window {
        let request = request.max(1);
        let raw = match self.hint {
            Hint::Random => request,
            Hint::Sequential => u64::from(max),
            Hint::Normal if self.fresh && index == 0 => request.saturating_mul(2),
            Hint::Normal if self.sequential(index) => {
                (u64::from(self.size).saturating_mul(2)).max(request)
            }
            Hint::Normal => request.div_ceil(u64::from(RESET_ROUND)) * u64::from(RESET_ROUND),
        };
        let size = clip(raw, max);
        let demanded = clip(request, size);
        let trigger = if demanded < size {
            index.saturating_add(u64::from(demanded))
        } else {
            NO_TRIGGER
        };
        self.fresh = false;
        self.start = index;
        self.size = size;
        // The last page of the window, not of the demand: hits inside the
        // window are not reported here, so a reader that consumes the window
        // and misses at its end is sequential.
        self.prev = index.saturating_add(u64::from(size) - 1);
        self.async_at = trigger;
        Window {
            start: index,
            size,
            trigger,
        }
    }

    /// A hit on the `READAHEAD` page: the next window, which follows the
    /// current one and doubles, up to `max`. Its first page is its trigger.
    /// No window when `index` is not the trigger.
    pub fn on_async_hit(&mut self, index: u64, max: u32) -> Option<Window> {
        if index != self.async_at || self.async_at == NO_TRIGGER {
            return None;
        }
        let start = self.start.saturating_add(u64::from(self.size));
        let grown = match self.hint {
            Hint::Random => u64::from(self.size),
            _ => u64::from(self.size).saturating_mul(2),
        };
        let size = clip(grown, max);
        self.prev = start.saturating_add(u64::from(size) - 1);
        self.start = start;
        self.size = size;
        self.async_at = start;
        Some(Window {
            start,
            size,
            trigger: start,
        })
    }
}

impl Default for Readahead {
    fn default() -> Self {
        Readahead::new()
    }
}

/// The share of free memory the readahead worker's windows may hold: an
/// eighth of the free frames and of the free kernel heap (8.2). A tuning
/// ratio, not a RAM ceiling.
pub const SHARE: u64 = 8;

/// The streams the budget is shared between: one call queues at most a
/// quarter of it (8.1, "one stream's share"). A tuning ratio.
pub const STREAMS: u64 = 4;

/// What a queued or running window holds: the frames its fill takes, and the
/// heap bytes of its job record, its claim and the cache entries its merge
/// reserves.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Cost {
    pub frames: u64,
    pub bytes: u64,
}

impl Cost {
    fn plus(self, other: Cost) -> Cost {
        Cost {
            frames: self.frames.saturating_add(other.frames),
            bytes: self.bytes.saturating_add(other.bytes),
        }
    }

    fn within(self, limit: Cost) -> bool {
        self.frames <= limit.frames && self.bytes <= limit.bytes
    }
}

/// The budget for `free_frames` free frames and `free_bytes` free heap
/// bytes, less `fixed` bytes that a running window holds once whatever is
/// queued (its bounce buffer, 6.4).
pub fn limit(free_frames: u64, free_bytes: u64, fixed: u64) -> Cost {
    Cost {
        frames: free_frames / SHARE,
        bytes: (free_bytes / SHARE).saturating_sub(fixed),
    }
}

/// One call's share of `limit`.
pub fn stream_share(limit: Cost) -> Cost {
    Cost {
        frames: limit.frames / STREAMS,
        bytes: limit.bytes / STREAMS,
    }
}

/// What the queued and running windows hold, charged before a window is
/// queued and released when it ends, and what the filled windows left
/// resident hold, kept until the worker retires them.
#[derive(Debug, Default)]
pub struct Budget {
    charged: Cost,
    resident: Cost,
}

impl Budget {
    pub const fn new() -> Budget {
        Budget {
            charged: Cost { frames: 0, bytes: 0 },
            resident: Cost { frames: 0, bytes: 0 },
        }
    }

    /// What the queued and running windows hold.
    pub fn charged(&self) -> Cost {
        self.charged
    }

    /// What the filled windows not yet retired left resident.
    pub fn resident(&self) -> Cost {
        self.resident
    }

    /// A window charged `cost` ended and left `kept` of it resident.
    pub fn keep(&mut self, cost: Cost, kept: Cost) {
        self.release(cost);
        self.resident = self.resident.plus(kept);
    }

    /// A filled window that left `kept` resident is retired.
    pub fn retire(&mut self, kept: Cost) {
        self.resident = Cost {
            frames: self.resident.frames.saturating_sub(kept.frames),
            bytes: self.resident.bytes.saturating_sub(kept.bytes),
        };
    }

    /// Charge `cost` if the total stays within `limit`; otherwise leave the
    /// charge as it was.
    pub fn try_charge(&mut self, cost: Cost, limit: Cost) -> bool {
        let total = self.charged.plus(cost);
        if !total.within(limit) {
            return false;
        }
        self.charged = total;
        true
    }

    pub fn release(&mut self, cost: Cost) {
        self.charged = Cost {
            frames: self.charged.frames.saturating_sub(cost.frames),
            bytes: self.charged.bytes.saturating_sub(cost.bytes),
        };
    }

    /// Memory is short: the charges and the resident windows together exceed
    /// `limit`, which free memory sets.
    pub fn over(&self, limit: Cost) -> bool {
        !self.charged.plus(self.resident).within(limit)
    }
}

/// A call's running total against its share (`stream_share`).
pub fn fits_share(used: Cost, cost: Cost, share: Cost) -> bool {
    used.plus(cost).within(share)
}

/// `used` plus `cost`.
pub fn add(used: Cost, cost: Cost) -> Cost {
    used.plus(cost)
}

/// The successive windows of at most `max` pages that cover `count` pages
/// from `first`: the `WILLNEED` hints and `MAP_POPULATE`.
pub fn windows(first: u64, count: u64, max: u32) -> impl Iterator<Item = Window> {
    let mut next = first;
    let end = first.saturating_add(count);
    core::iter::from_fn(move || {
        if next >= end {
            return None;
        }
        let size = clip(end - next, max);
        let window = Window {
            start: next,
            size,
            trigger: NO_TRIGGER,
        };
        next += u64::from(size);
        Some(window)
    })
}
