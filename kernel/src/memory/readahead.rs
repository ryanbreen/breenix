//! The readahead window (E3 plan, sections 8.1 and 8.2).
//!
//! Each open file description, and each file VMA, carries a [`Readahead`].
//!
//! The window on each path is clipped to `max` by [`clip`], and a demanded
//! request larger than `max` is filled in successive windows of at most `max`.
//!
//! Units are pages. The module has no kernel dependency.

/// The readahead cap in pages: 2 MiB of 4 KiB pages. A tuning constant, not a
/// RAM ceiling.
pub const CAP_PAGES: u32 = 512;

pub const NO_TRIGGER: u64 = todo!();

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
    Sequential,
    Random,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Window {
    pub start: u64,
    pub size: u32,
    pub trigger: u64,
}

impl Window {
    pub fn end(&self) -> u64 {
        todo!()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Readahead {}

impl Readahead {
    pub const fn new() -> Readahead {
        todo!()
    }

    pub fn set_hint(&mut self, hint: Hint) {
        todo!()
    }

    pub const fn trigger_page(&self) -> u64 {
        todo!()
    }

    pub fn on_miss(&mut self, index: u64, request: u64, max: u32) -> Window {
        todo!()
    }

    pub fn on_trigger(&mut self, index: u64, max: u32) -> Option<Window> {
        todo!()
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
