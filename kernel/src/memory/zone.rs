//! Zones and watermarks (E1 plan 5.2 and 5.3), with no kernel
//! dependencies; `tools/kmem-host-tests` compiles this file as is.
//!
//! Zones are defined by device addressing: `DMA32` holds the frames whose
//! device-visible address is below 4 GiB, `NORMAL` the rest. A `NORMAL`
//! request falls back to `DMA32`, which keeps a fallback reserve against
//! those requests only; a `DMA32` request takes only `DMA32` frames. When
//! RAM ends below 4 GiB only `DMA32` exists, and `NORMAL` requests are served
//! from it with no reserve.
use super::buddy::{Buddy, Mobility};
use super::frame_meta::FrameMetaMap;
use super::kmem_core::{AllocError, Ctx};

pub const DMA32: usize = 0;
pub const NORMAL: usize = 1;
pub const ZONES: usize = 2;
/// The first device-visible address outside `DMA32`.
pub const DMA32_LIMIT: u64 = 1 << 32;

pub fn name(zone: usize) -> &'static str {
    match zone {
        DMA32 => "dma32",
        _ => "normal",
    }
}

/// Which zones a request may use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Want {
    /// Only `DMA32`: a device that addresses 32 bits.
    Dma32,
    /// `NORMAL`, then `DMA32` above its fallback reserve.
    Any,
}

/// A zone's watermarks (5.3), in frames.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Watermarks {
    pub min: u64,
    pub low: u64,
    pub high: u64,
}

impl Watermarks {
    /// `min` = min(max(128, frames / 1024), frames / 16). The frames / 16 term
    /// keeps a small zone usable. `low` and `high` lie one and two steps above
    /// `min`; a step is max(min / 4, frames / 512), 8 MiB of a 4 GiB zone. The
    /// page daemon is called at `low`, and the writer of a large file takes the
    /// frames down to `min` while the daemon starts.
    pub fn for_frames(frames: u64) -> Self {
        Self::with_aside(frames, 0)
    }

    fn with_aside(frames: u64, aside: u64) -> Self {
        let least = (frames / 1024).max(128).min(frames / 16);
        let min = least + aside;
        let step = (least / 4).max(frames / 512);
        Self { min, low: min + step, high: min + 2 * step }
    }
}

/// `DMA32`'s reserve against `NORMAL` fallback requests (5.2):
/// min(`NORMAL` frames / 256, `DMA32` frames / 4).
pub fn fallback_reserve(normal: u64, dma32: u64) -> u64 {
    (normal / 256).min(dma32 / 4)
}

/// One zone: its free blocks and the limits on taking them.
pub struct Zone {
    pub buddy: Buddy,
    marks: Watermarks,
    /// Frames held back from `NORMAL` fallback requests; 0 outside `DMA32`.
    reserve: u64,
    /// The part of `min` that only `Paging` requests may take (`set_aside`).
    aside: u64,
    /// Set when free frames cross below `low`, cleared at `high` (5.3), both
    /// counted without the fallback reserve: a request that falls back is
    /// refused at `min` plus the reserve, and the page daemon, which waits on
    /// this, has to run before that.
    pressure: bool,
}

impl Zone {
    pub const fn new(id: usize) -> Self {
        Self { buddy: Buddy::new(id as u8), marks: Watermarks { min: 0, low: 0, high: 0 }, reserve: 0, aside: 0, pressure: false }
    }

    /// Fix the watermarks from the frames seeded, once seeding is done.
    pub fn seal(&mut self, reserve: u64) {
        self.marks = Watermarks::for_frames(self.buddy.present_frames());
        self.reserve = reserve;
        self.note_level();
    }

    /// Raise the watermarks so that `frames` more frames stay free for
    /// `Paging` requests, in place of what was set aside before: a sixteenth of
    /// the zone at most. Returns how many it is.
    pub fn set_aside(&mut self, frames: u64) -> u64 {
        let present = self.buddy.present_frames();
        self.aside = frames.min(present / 16);
        self.marks = Watermarks::with_aside(present, self.aside);
        self.note_level();
        self.aside
    }

    pub fn marks(&self) -> Watermarks {
        self.marks
    }

    /// The part of `min` that only `Paging` requests may take.
    pub fn aside(&self) -> u64 {
        self.aside
    }

    pub fn reserve_frames(&self) -> u64 {
        self.reserve
    }

    pub fn pressure(&self) -> bool {
        self.pressure
    }

    pub fn free_frames(&self) -> u64 {
        self.buddy.free_frames()
    }

    /// The free frames a request in `ctx` must leave: `min`, or for an
    /// `Atomic` request half of what `min` is without `set_aside`, which it
    /// leaves whole (the emergency reserve), or none for a
    /// `Paging` one, whose work frees memory. Plus the fallback
    /// reserve when the request falls back from `NORMAL`.
    pub fn floor(&self, ctx: Ctx, fallback: bool) -> u64 {
        let base = match ctx {
            Ctx::Normal | Ctx::NoReclaim => self.marks.min,
            Ctx::Atomic => self.aside + (self.marks.min - self.aside) / 2,
            Ctx::Paging => 0,
        };
        base + if fallback { self.reserve } else { 0 }
    }

    /// Whether `frames` may be taken without going below the floor.
    pub fn admits(&self, frames: u64, ctx: Ctx, fallback: bool) -> bool {
        self.buddy.free_frames() >= frames + self.floor(ctx, fallback)
    }

    fn note_level(&mut self) {
        let free = self.buddy.free_frames().saturating_sub(self.reserve);
        if free < self.marks.low {
            self.pressure = true;
        } else if free >= self.marks.high {
            self.pressure = false;
        }
    }

    /// A block of 2^order frames within the floor.
    pub fn alloc(&mut self, map: &FrameMetaMap, order: u8, class: Mobility, ctx: Ctx, fallback: bool) -> Option<u64> {
        if !self.admits(1 << order, ctx, fallback) {
            return None;
        }
        let pfn = self.buddy.alloc(map, order, class)?;
        self.note_level();
        Some(pfn)
    }

    /// `count` exactly contiguous frames within the floor (5.6).
    pub fn take_run(&mut self, map: &FrameMetaMap, count: u64, class: Mobility, ctx: Ctx, fallback: bool) -> Option<u64> {
        if !self.admits(count, ctx, fallback) {
            return None;
        }
        let pfn = self.buddy.take_run(map, count, class)?;
        self.note_level();
        Some(pfn)
    }

    /// Free a block whose frames are free in their state words.
    pub fn free(&mut self, map: &FrameMetaMap, pfn: u64, order: u8) {
        self.buddy.free(map, pfn, order);
        self.note_level();
    }

    /// Free `[start, end)` whose frames are free in their state words.
    pub fn free_range(&mut self, map: &FrameMetaMap, start: u64, end: u64) {
        self.buddy.free_range(map, start, end);
        self.note_level();
    }
}

/// The zones as the allocator reaches them: each behind its own lock,
/// taken with interrupts masked.
pub trait ZoneLocks {
    /// Whether zone `id` was seeded with any frame.
    fn exists(&self, id: usize) -> bool;
    /// Run `f` on zone `id` under its lock. With `wait` false the lock is
    /// taken with one `try_lock`, and a busy lock gives an empty result.
    fn with<R>(&self, id: usize, wait: bool, f: impl FnOnce(&mut Zone) -> R) -> Option<R>;
}

/// The zones a request tries, in order, each with whether it is a
/// fallback. A `DMA32` request does not fall forward.
pub fn order(zones: &impl ZoneLocks, want: Want) -> ([(usize, bool); 2], usize) {
    match want {
        Want::Any if zones.exists(NORMAL) => ([(NORMAL, false), (DMA32, true)], 2),
        _ => ([(DMA32, false), (DMA32, false)], 1),
    }
}

/// Set `frames` frames aside for `Paging` requests, in the zone that the
/// kernel's memory comes from first as far as that one can (`Zone::set_aside`).
pub fn set_aside(zones: &impl ZoneLocks, frames: u64) {
    let normal = zones.with(NORMAL, true, |z| z.set_aside(frames)).unwrap_or(0);
    zones.with(DMA32, true, |z| z.set_aside(frames - normal));
}

/// A zone's free frames, its `min`, the part of that which is set aside, and
/// its reserve against requests that fall back to it.
#[derive(Clone, Copy, Debug)]
pub struct Level {
    pub free: u64,
    pub min: u64,
    pub aside: u64,
    pub reserve: u64,
}

/// Whether `frames` frames for `want` are free for `Paging` requests alone: no
/// zone has them for others (`Zone::floor`), and one has them without what is not
/// set aside. Without a `NORMAL` zone `DMA32` has no reserve.
pub fn only_aside_is_left(zones: &[Level; ZONES], want: Want, frames: u64) -> bool {
    let (zones, falls_back) = match want {
        Want::Dma32 => (&zones[DMA32..=DMA32], false),
        Want::Any => (&zones[..], true),
    };
    let kept = |zone: &Level| if falls_back { zone.reserve } else { 0 };
    zones.iter().all(|zone| zone.free < zone.min + kept(zone) + frames)
        && zones.iter().any(|zone| zone.free >= zone.min - zone.aside + kept(zone) + frames)
}

/// The error for a request of `order` that found no frame, naming the last
/// zone it tried.
pub fn no_frames(zones: &impl ZoneLocks, want: Want, order: u8) -> AllocError {
    let (tried, count) = self::order(zones, want);
    AllocError::NoFrames { zone: tried[count - 1].0 as u8, order }
}

/// A block of 2^order frames straight from the zones, under each zone's
/// lock in turn: the shared path, for orders above 0 and for a CPU with no
/// page cache (5.4a). An `Atomic` request takes each lock with `try_lock`.
pub fn alloc_block(map: &FrameMetaMap, zones: &impl ZoneLocks, want: Want, order: u8, class: Mobility, ctx: Ctx) -> Result<(u64, usize), AllocError> {
    let (tried, count) = self::order(zones, want);
    let mut busy = false;
    for &(zone, fallback) in &tried[..count] {
        if !zones.exists(zone) {
            continue;
        }
        match zones.with(zone, ctx.may_wait(), |z| z.alloc(map, order, class, ctx, fallback)) {
            Some(Some(pfn)) => return Ok((pfn, zone)),
            Some(None) => {}
            None => busy = true,
        }
    }
    // A busy lock an `Atomic` request may not wait for is a refused step.
    Err(if busy { AllocError::Refused } else { no_frames(zones, want, order) })
}

/// `count` exactly contiguous frames from the zones `want` allows (5.6).
pub fn alloc_run(map: &FrameMetaMap, zones: &impl ZoneLocks, want: Want, count: u64, ctx: Ctx) -> Result<(u64, usize), AllocError> {
    let (tried, n) = self::order(zones, want);
    for &(zone, fallback) in &tried[..n] {
        if !zones.exists(zone) {
            continue;
        }
        let run = zones.with(zone, ctx.may_wait(), |z| z.take_run(map, count, Mobility::Unmovable, ctx, fallback));
        if let Some(Some(pfn)) = run {
            return Ok((pfn, zone));
        }
    }
    Err(no_frames(zones, want, super::buddy::ceil_log2(count.max(1))))
}
