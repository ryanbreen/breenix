//! The readahead window (E3 plan, sections 8.1 and 8.2).
//!
//! Each open file description, and each file VMA, carries a [`Readahead`].
//!
//! A read that misses asks for a window ([`Readahead::on_miss`]): the pages it
//! needs and some after them. While the misses follow each other, the window
//! doubles, up to the largest request the device takes, so a stream soon reads
//! in large requests (McVoy and Kleiman 1991, on clustering), and a read
//! somewhere else costs only a small one. The first page of a window that the
//! read did not ask for is its trigger. When the stream gets there, the next
//! window is requested ([`Readahead::on_trigger`]) while the reader still has
//! the rest of this one, so it need not wait for the disk.
//!
//! The window on each path is clipped to `max` by [`clip`], and a demanded
//! request larger than `max` is filled in successive windows of at most `max`.
//!
//! Units are pages. The module has no kernel dependency.

use core::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};

/// The readahead cap in pages: 2 MiB of 4 KiB pages. A tuning constant, not a
/// RAM ceiling.
pub const CAP_PAGES: u32 = 512;

/// The trigger of a window whose use asks for no other. It is no page of a
/// file: a byte offset has 64 bits, and a page number fewer.
pub const NO_TRIGGER: u64 = u64::MAX;

/// The least window of a read that does not follow the one before it: 16 KiB
/// of 4 KiB pages, which costs a disk little more than one page does. A tuning
/// constant.
const SMALL_WINDOW: u32 = 4;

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

/// The disks for which somebody chose how far their files are read ahead (BLKRASET):
/// each disk's identity plus 1, and the pages. Few ever are, and the places stay taken.
static CHOSEN: [(AtomicUsize, AtomicU32); 64] = [const { (AtomicUsize::new(0), AtomicU32::new(0)) }; 64];
static ANY_CHOSEN: AtomicBool = AtomicBool::new(false);

/// Read the files of `disk` ahead by `pages` at most. False if there is no place left.
pub fn choose(disk: usize, pages: u32) -> bool {
    let key = disk.wrapping_add(1);
    for (place, chosen) in &CHOSEN {
        let taken = place.compare_exchange(0, key, Ordering::AcqRel, Ordering::Acquire);
        if taken.is_ok() || taken == Err(key) {
            chosen.store(pages, Ordering::Release);
            ANY_CHOSEN.store(true, Ordering::Release);
            return true;
        }
    }
    false
}

/// What was chosen for `disk`.
pub fn chosen(disk: usize) -> Option<u32> {
    let mut places = CHOSEN.iter().take_while(|(place, _)| place.load(Ordering::Acquire) != 0);
    places.find(|(place, _)| place.load(Ordering::Relaxed) == disk.wrapping_add(1))
        .map(|(_, chosen)| chosen.load(Ordering::Acquire))
}

/// The largest window of a read that misses `request` pages of a file on `disk`, of the
/// `max` that the system allows: what was asked for still comes in one piece.
pub fn within(disk: impl FnOnce() -> Option<usize>, request: u64, max: u32) -> u32 {
    if !ANY_CHOSEN.load(Ordering::Relaxed) {
        return max;
    }
    let Some(chosen) = disk().and_then(chosen) else { return max };
    max.min(chosen.max(clip(request.max(1), max)))
}

/// The one cap that windows pass through.
pub fn clip(pages: u64, max: u32) -> u32 {
    pages.min(u64::from(max.max(1))) as u32
}

/// How the application says it will read (POSIX `posix_fadvise`, madvise(2)).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hint {
    /// No advice (`NORMAL`): the window follows what the reads do.
    Normal,
    /// From lower offsets to higher (`SEQUENTIAL`): each window is the largest.
    Sequential,
    /// In random order (`RANDOM`): read what is asked for and nothing else.
    Random,
}

/// Pages to read from the disk together.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Window {
    pub start: u64,
    pub size: u32,
    /// The page whose first use asks for the next window, or [`NO_TRIGGER`].
    pub trigger: u64,
}

impl Window {
    /// The page after the window's last.
    pub fn end(&self) -> u64 {
        self.start.saturating_add(u64::from(self.size))
    }
}

/// One reader's position: the last window it was given, and its hint.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Readahead {
    last: Window,
    hint: Hint,
}

impl Readahead {
    /// A reader at the start of its file. Its last window is empty and ends
    /// at page 0, so a first read there counts as the next of a stream.
    pub const fn new() -> Readahead {
        Readahead {
            last: Window { start: 0, size: 0, trigger: NO_TRIGGER },
            hint: Hint::Normal,
        }
    }

    /// Take the application's advice for the windows from now on.
    pub fn set_hint(&mut self, hint: Hint) {
        self.hint = hint;
    }

    /// The page whose first use asks for the next window, or [`NO_TRIGGER`].
    pub const fn trigger_page(&self) -> u64 {
        self.last.trigger
    }

    /// The window for a read that needs `request` pages from `index` and found
    /// page `index` absent. It starts at `index`. If it is shorter than
    /// `request`, which only `max` causes, the read misses again at its end.
    pub fn on_miss(&mut self, index: u64, request: u64, max: u32) -> Window {
        let needed = clip(request.max(1), max);
        // In the last window: its pages have not come yet, or are gone again.
        // At its end: the reader has used them all.
        let follows = self.last.start <= index && index <= self.last.end();
        let size = match self.hint {
            Hint::Random => needed,
            Hint::Sequential => clip(u64::MAX, max),
            Hint::Normal if follows => clip(2 * u64::from(self.last.size.max(needed)), max),
            Hint::Normal => clip(u64::from(SMALL_WINDOW.max(needed)), max),
        };
        self.last = Window {
            start: index,
            size,
            trigger: if size > needed { index.saturating_add(u64::from(needed)) } else { NO_TRIGGER },
        };
        self.last
    }

    /// The window to read ahead when the reader gets to page `index`: the one
    /// after the last window, if `index` is its trigger. Its own trigger is
    /// its first page, so the reader stays a whole window behind the disk.
    pub fn on_trigger(&mut self, index: u64, max: u32) -> Option<Window> {
        if index != self.last.trigger || index == NO_TRIGGER || self.hint == Hint::Random {
            return None;
        }
        let start = self.last.end();
        let size = match self.hint {
            Hint::Sequential => clip(u64::MAX, max),
            _ => clip(2 * u64::from(self.last.size), max),
        };
        self.last = Window { start, size, trigger: start };
        Some(self.last)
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
