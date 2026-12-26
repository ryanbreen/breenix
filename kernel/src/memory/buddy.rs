//! The binary buddy allocator of one zone (E1 plan 5.1, 5.5 and 5.6), with
//! no kernel dependencies, so `tools/kmem-host-tests` compiles this file as
//! is. The design is the binary buddy system of Knowlton 1965 and Knuth,
//! TAOCP vol. 1 §2.5: a free block of order n is 2^n frames aligned to 2^n,
//! its buddy is the block at `pfn ^ 2^n`, and a free merges with a free
//! buddy of its order until the buddy is not free.
//!
//! The free lists are doubly linked through the frames' metadata
//! (`FrameMeta`'s two list words), not through the free pages, so a frame
//! need not be mapped to be freed. A list per order and mobility class, and
//! a bitmap of the non-empty orders per class, make an allocation one
//! `trailing_zeros`. The caller holds the zone's lock for each operation.
//!
//! Mobility grouping (5.5; the fragmentation problem is surveyed by Wilson,
//! Johnstone, Neely and Boles 1995): each 2 MiB pageblock is tagged with one
//! class, a free block goes on the list of its pageblock's class, and an
//! allocation takes from its own class first, then a whole free pageblock of
//! another class (re-tagged to its own), and only then the largest free
//! block of another class, taken whole onto its own lists. A block of half a
//! pageblock re-tags that pageblock when more than half of its frames are
//! then its class's; a smaller block leaves the pageblock's tag as it is
//! (DEV-282).
use super::frame_meta::{FrameMeta, FrameMetaMap, BUDDY_HEAD, PCP_CACHED, ST_ALLOCATED};

/// The largest order: a 1 GiB block (5.1).
pub const MAX_ORDER: u8 = 18;
pub const ORDERS: usize = MAX_ORDER as usize + 1;
/// A pageblock is 2 MiB, 2^9 frames.
pub const PAGEBLOCK_ORDER: u8 = 9;
pub const PAGEBLOCK_FRAMES: u64 = 1 << PAGEBLOCK_ORDER;
const NONE: u64 = u64::MAX;

/// A mobility class (5.5).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Mobility {
    /// Slabs, page tables, kernel stacks, DMA.
    Unmovable = 0,
    /// Clean cache memory a shrinker can drop.
    Reclaimable = 1,
    /// User anonymous pages, and page-cache pages once E3 can migrate them.
    Movable = 2,
}

pub const CLASSES: usize = 3;

impl Mobility {
    pub const ALL: [Mobility; CLASSES] = [Mobility::Unmovable, Mobility::Reclaimable, Mobility::Movable];

    pub fn from_u8(class: u8) -> Mobility {
        match class {
            0 => Mobility::Unmovable,
            1 => Mobility::Reclaimable,
            _ => Mobility::Movable,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Mobility::Unmovable => "unmovable",
            Mobility::Reclaimable => "reclaimable",
            Mobility::Movable => "movable",
        }
    }
}

/// The free blocks of one zone.
pub struct Buddy {
    zone: u8,
    /// The first head of each class's list of each order; the `u64::MAX`
    /// sentinel marks an empty list.
    heads: [[u64; ORDERS]; CLASSES],
    /// Bit n set when the class has a free block of order n.
    nonempty: [u32; CLASSES],
    /// Free blocks per class and order.
    blocks: [[u64; ORDERS]; CLASSES],
    /// Free frames in the lists.
    free: u64,
    /// Frames seeded into the zone.
    present: u64,
    /// Frame metadata entries an allocation from another class's pageblock
    /// has read or written beyond its list operations (re-tagging and
    /// counting a pageblock's frames), since boot: the fallback's work,
    /// which the census shows (DEV-282).
    steal_reads: u64,
}

impl Buddy {
    pub const fn new(zone: u8) -> Self {
        Self {
            zone,
            heads: [[NONE; ORDERS]; CLASSES],
            nonempty: [0; CLASSES],
            blocks: [[0; ORDERS]; CLASSES],
            free: 0,
            present: 0,
            steal_reads: 0,
        }
    }

    /// The fallback's metadata reads and writes so far (`steal_reads`).
    pub fn steal_reads(&self) -> u64 {
        self.steal_reads
    }

    pub fn zone(&self) -> u8 {
        self.zone
    }

    /// Free frames on the lists.
    pub fn free_frames(&self) -> u64 {
        self.free
    }

    /// Frames seeded into the zone.
    pub fn present_frames(&self) -> u64 {
        self.present
    }

    /// Free blocks of `class` and `order`.
    pub fn blocks(&self, class: Mobility, order: u8) -> u64 {
        self.blocks[class as usize][order as usize]
    }

    /// The first free head of `class` and `order`, for walking a list.
    pub fn first(&self, class: Mobility, order: u8) -> Option<u64> {
        let head = self.heads[class as usize][order as usize];
        (head != NONE).then_some(head)
    }

    /// The head after `pfn` on its list.
    pub fn next(&self, map: &FrameMetaMap, pfn: u64) -> Option<u64> {
        let next = map.entry(pfn)?.link_next();
        (next != NONE).then_some(next)
    }

    /// Seed the usable frames `[start, end)`, which have metadata and lie
    /// in this zone, cut into the largest naturally aligned blocks that fit
    /// (5.1). Their pageblocks are tagged `class`. A seeded frame stays
    /// `ST_NEVER` until its first claim, so a return of a frame not yet
    /// handed out is still refused as `RefusedNeverAllocated`.
    pub fn seed(&mut self, map: &FrameMetaMap, start: u64, end: u64, class: Mobility) {
        for pfn in start..end {
            if let Some(meta) = map.entry(pfn) {
                meta.set_zone(self.zone);
                meta.set_block_class(class as u8);
                meta.set_flags(0, class as u8);
                meta.set_order(0);
            }
        }
        self.present += end - start;
        let mut pfn = start;
        while pfn < end {
            let order = largest_block(pfn, end);
            self.link(map, pfn, order, block_class(map, pfn));
            pfn += 1 << order;
        }
    }

    fn link(&mut self, map: &FrameMetaMap, pfn: u64, order: u8, class: Mobility) {
        let meta = entry(map, pfn);
        let (c, o) = (class as usize, order as usize);
        let head = self.heads[c][o];
        meta.set_flags(BUDDY_HEAD, class as u8);
        meta.set_order(order);
        meta.set_link_prev(NONE);
        meta.set_link_next(head);
        if head != NONE {
            entry(map, head).set_link_prev(pfn);
        }
        self.heads[c][o] = pfn;
        self.nonempty[c] |= 1 << o;
        self.blocks[c][o] += 1;
        self.free += 1 << order;
    }

    /// Take the free head `pfn` off its list. Its flags and links are
    /// cleared; the caller sets what it becomes.
    fn unlink(&mut self, map: &FrameMetaMap, pfn: u64) {
        let meta = entry(map, pfn);
        let (c, o) = (meta.class() as usize, meta.order() as usize);
        let (prev, next) = (meta.link_prev(), meta.link_next());
        if prev == NONE {
            self.heads[c][o] = next;
        } else {
            entry(map, prev).set_link_next(next);
        }
        if next != NONE {
            entry(map, next).set_link_prev(prev);
        }
        if self.heads[c][o] == NONE {
            self.nonempty[c] &= !(1 << o);
        }
        self.blocks[c][o] -= 1;
        self.free -= 1 << o;
        meta.set_flags(0, c as u8);
        meta.clear_links();
    }

    /// The smallest order at least `order` with a free block of `class`.
    fn smallest(&self, class: Mobility, order: u8) -> Option<u8> {
        let mask = self.nonempty[class as usize] >> order << order;
        (mask != 0).then(|| mask.trailing_zeros() as u8)
    }

    /// The largest order at least `order` with a free block of `class`.
    fn largest(&self, class: Mobility, order: u8) -> Option<u8> {
        let mask = self.nonempty[class as usize] >> order << order;
        (mask != 0).then(|| 31 - mask.leading_zeros() as u8)
    }

    /// Take the first head of `class` and `order`.
    fn pop(&mut self, map: &FrameMetaMap, class: Mobility, order: u8) -> u64 {
        let pfn = self.heads[class as usize][order as usize];
        self.unlink(map, pfn);
        pfn
    }

    /// Split the taken block `pfn` of order `from` down to `to`, pushing
    /// each upper half on the list of its pageblock's class.
    fn split(&mut self, map: &FrameMetaMap, pfn: u64, from: u8, to: u8) {
        let mut order = from;
        while order > to {
            order -= 1;
            let half = pfn + (1 << order);
            self.link(map, half, order, block_class(map, half));
        }
    }

    /// A free block of 2^order frames for `class`, if one is free. The head is
    /// left with the order and the class asked for, and no list flag; its
    /// frames are still free in their state words until the caller claims
    /// them (`FrameMetaMap::claim` or `claim_block`).
    pub fn alloc(&mut self, map: &FrameMetaMap, order: u8, class: Mobility) -> Option<u64> {
        if order > MAX_ORDER {
            return None;
        }
        let pfn = self.take(map, order, class)?;
        let head = entry(map, pfn);
        head.set_flags(0, class as u8);
        head.set_order(order);
        Some(pfn)
    }

    fn take(&mut self, map: &FrameMetaMap, order: u8, class: Mobility) -> Option<u64> {
        // Its own class first.
        if let Some(k) = self.smallest(class, order) {
            let pfn = self.pop(map, class, k);
            self.split(map, pfn, k, order);
            return Some(pfn);
        }
        // Then a whole free pageblock of another class, re-tagged to its own.
        let whole = order.max(PAGEBLOCK_ORDER);
        for other in others(class) {
            if let Some(k) = self.smallest(other, whole) {
                let pfn = self.pop(map, other, k);
                self.split(map, pfn, k, whole);
                retag(map, pfn, 1 << whole, class);
                self.steal_reads += 1 << whole;
                self.split(map, pfn, whole, order);
                return Some(pfn);
            }
        }
        // Then the largest free block of another class, taken whole: the
        // halves its split leaves go on this class's lists, so the class's
        // next requests are served from them and the fallback runs once per
        // block taken, not once per frame (DEV-282). Only a block of half a
        // pageblock can leave more than half of it to this class, so only
        // such a block counts the pageblock's frames to decide a re-tag.
        // Counting for each frame read the pageblock's 512 entries per frame.
        for other in others(class) {
            if let Some(k) = self.largest(other, order) {
                let pfn = self.pop(map, other, k);
                if k + 1 == PAGEBLOCK_ORDER {
                    self.maybe_retag(map, pfn, 1 << k, class);
                }
                self.split_for(map, pfn, k, order, class);
                return Some(pfn);
            }
        }
        None
    }

    /// Split the taken block `pfn` of order `from` down to `to`, pushing
    /// each upper half on `class`'s list, whatever its pageblock's class: a
    /// half freed after its allocation goes back to its pageblock's class.
    fn split_for(&mut self, map: &FrameMetaMap, pfn: u64, from: u8, to: u8, class: Mobility) {
        let mut order = from;
        while order > to {
            order -= 1;
            self.link(map, pfn + (1 << order), order, class);
        }
    }

    /// Re-tag the pageblock holding the taken block `[pfn, pfn + frames)`,
    /// which `class` now holds, when more than half of the pageblock's frames
    /// would then be `class`'s (the block and the frames allocated to
    /// `class`), moving the pageblock's free heads to that class's lists.
    /// O(pageblock), once per block of half a pageblock taken.
    fn maybe_retag(&mut self, map: &FrameMetaMap, pfn: u64, frames: u64, class: Mobility) {
        let block = pfn & !(PAGEBLOCK_FRAMES - 1);
        let mut own = frames;
        self.steal_reads += PAGEBLOCK_FRAMES - frames;
        for frame in block..block + PAGEBLOCK_FRAMES {
            if (pfn..pfn + frames).contains(&frame) {
                continue;
            }
            if let Some(meta) = map.entry(frame) {
                if meta.state() == ST_ALLOCATED && meta.class() == class as u8 {
                    own += 1;
                }
            }
        }
        if own * 2 <= PAGEBLOCK_FRAMES {
            return;
        }
        retag(map, block, PAGEBLOCK_FRAMES, class);
        self.steal_reads += PAGEBLOCK_FRAMES;
        // The block taken is below a pageblock (a whole free one would have
        // been taken first), so each free head here lies inside it.
        let mut frame = block;
        while frame < block + PAGEBLOCK_FRAMES {
            self.steal_reads += 1;
            match map.entry(frame) {
                Some(meta) if self.is_free_head(meta) => {
                    let order = meta.order();
                    self.unlink(map, frame);
                    self.link(map, frame, order, class);
                    frame += 1 << order;
                }
                _ => frame += 1,
            }
        }
    }

    fn is_free_head(&self, meta: &FrameMeta) -> bool {
        meta.flags() & (BUDDY_HEAD | PCP_CACHED) == BUDDY_HEAD && meta.zone() == self.zone
    }

    /// Free the block `[pfn, pfn + 2^order)`, whose frames are free in their
    /// state words, merging it with its buddy while the buddy is a free head
    /// of the same order in this zone and not in a per-CPU cache (5.1).
    /// O(`MAX_ORDER`).
    pub fn free(&mut self, map: &FrameMetaMap, mut pfn: u64, mut order: u8) {
        while order < MAX_ORDER {
            let buddy = pfn ^ (1 << order);
            match map.entry(buddy) {
                Some(meta) if self.is_free_head(meta) && meta.order() == order => {
                    self.unlink(map, buddy);
                    pfn = pfn.min(buddy);
                    order += 1;
                }
                _ => break,
            }
        }
        self.link(map, pfn, order, block_class(map, pfn));
    }

    /// Free `[start, end)` as the largest naturally aligned blocks, each
    /// merged with its buddies.
    pub fn free_range(&mut self, map: &FrameMetaMap, start: u64, end: u64) {
        let mut pfn = start;
        while pfn < end {
            let order = largest_block(pfn, end);
            self.free(map, pfn, order);
            pfn += 1 << order;
        }
    }

    /// `count` physically contiguous free frames for `class`, exactly, not
    /// rounded to a power of two (5.6): the first frame, if a run is free. Each
    /// frame is left with order 0 and the class asked for, and no list flag;
    /// the caller claims each one.
    ///
    /// Step 1 takes a block of order ceil(log2(count)) and frees the frames
    /// past `count` at once. Step 2, when the zone has 0 free blocks of that
    /// order or above, looks for `count` frames made of adjacent free blocks of lower
    /// orders: from each free head below that order it follows the frames
    /// after the block through their metadata while they are free heads of
    /// this zone, until `count` frames are covered. That is bounded by the
    /// free heads times `count`, and it takes the run's blocks in the one
    /// lock hold of the call, or takes 0 of them.
    pub fn take_run(&mut self, map: &FrameMetaMap, count: u64, class: Mobility) -> Option<u64> {
        if count == 0 {
            return None;
        }
        let order = ceil_log2(count);
        if order <= MAX_ORDER {
            if let Some(base) = self.take(map, order, class) {
                self.free_range(map, base + count, base + (1 << order));
                mark_run(map, base, count, class);
                return Some(base);
            }
        }
        let (base, end) = self.find_run(map, count, order.min(MAX_ORDER + 1))?;
        let mut pfn = base;
        while pfn < end {
            let size = 1u64 << entry(map, pfn).order();
            self.unlink(map, pfn);
            pfn += size;
        }
        self.free_range(map, base + count, end);
        mark_run(map, base, count, class);
        Some(base)
    }

    /// The first run of adjacent free blocks below `order` that covers
    /// `count` frames: its first frame and the end of its last block.
    fn find_run(&self, map: &FrameMetaMap, count: u64, order: u8) -> Option<(u64, u64)> {
        for class in Mobility::ALL {
            for start_order in 0..order {
                let mut head = self.first(class, start_order);
                while let Some(start) = head {
                    let mut end = start + (1 << start_order);
                    while end - start < count {
                        match map.entry(end) {
                            Some(meta) if self.is_free_head(meta) => end += 1 << meta.order(),
                            _ => break,
                        }
                    }
                    if end - start >= count {
                        return Some((start, end));
                    }
                    head = self.next(map, start);
                }
            }
        }
        None
    }

    /// Take the free frame `pfn` out of the free block that holds it, freeing
    /// the rest of the block again; false when no free block of this zone
    /// holds it. The frame is left with no list flag and its state word
    /// unchanged. The kernel's boot tests take a known frame with it.
    pub fn take_frame(&mut self, map: &FrameMetaMap, pfn: u64) -> bool {
        for order in 0..=MAX_ORDER {
            let head = pfn & !((1u64 << order) - 1);
            let Some(meta) = map.entry(head) else { continue };
            if self.is_free_head(meta) && meta.order() == order {
                let class = Mobility::from_u8(meta.class());
                self.unlink(map, head);
                self.free_range(map, head, pfn);
                self.free_range(map, pfn + 1, head + (1 << order));
                mark_run(map, pfn, 1, class);
                return true;
            }
        }
        false
    }

    /// Whether a free block of this zone holds `pfn`.
    pub fn holds(&self, map: &FrameMetaMap, pfn: u64) -> bool {
        (0..=MAX_ORDER).any(|order| {
            let head = pfn & !((1u64 << order) - 1);
            map.entry(head).is_some_and(|meta| self.is_free_head(meta) && meta.order() == order)
        })
    }

    /// Visit each free head: its pfn, order and class.
    pub fn for_each_free(&self, map: &FrameMetaMap, mut visit: impl FnMut(u64, u8, Mobility)) {
        for class in Mobility::ALL {
            for order in 0..ORDERS as u8 {
                let mut cursor = self.first(class, order);
                while let Some(pfn) = cursor {
                    visit(pfn, order, class);
                    cursor = self.next(map, pfn);
                }
            }
        }
    }
}

fn entry(map: &FrameMetaMap, pfn: u64) -> &FrameMeta {
    map.entry(pfn).expect("buddy: a listed frame has metadata")
}

fn block_class(map: &FrameMetaMap, pfn: u64) -> Mobility {
    Mobility::from_u8(entry(map, pfn).block_class())
}

/// Tag each frame of `[pfn, pfn + frames)` with `class` as its pageblock's.
fn retag(map: &FrameMetaMap, pfn: u64, frames: u64, class: Mobility) {
    for frame in pfn..pfn + frames {
        if let Some(meta) = map.entry(frame) {
            meta.set_block_class(class as u8);
        }
    }
}

fn mark_run(map: &FrameMetaMap, base: u64, count: u64, class: Mobility) {
    for frame in base..base + count {
        let meta = entry(map, frame);
        meta.set_flags(0, class as u8);
        meta.set_order(0);
        meta.clear_links();
    }
}

/// The other two classes, in the order a fallback tries them: the most
/// movable first, so unmovable memory displaces the most movable.
fn others(class: Mobility) -> [Mobility; 2] {
    match class {
        Mobility::Unmovable => [Mobility::Movable, Mobility::Reclaimable],
        Mobility::Reclaimable => [Mobility::Movable, Mobility::Unmovable],
        Mobility::Movable => [Mobility::Reclaimable, Mobility::Unmovable],
    }
}

/// The largest order whose block starts at `pfn`, is aligned to its size
/// and ends at or before `end`.
fn largest_block(pfn: u64, end: u64) -> u8 {
    let aligned = if pfn == 0 { MAX_ORDER as u32 } else { pfn.trailing_zeros().min(MAX_ORDER as u32) };
    let fits = 63 - (end - pfn).leading_zeros();
    aligned.min(fits) as u8
}

/// The smallest order whose block holds `count` frames.
pub fn ceil_log2(count: u64) -> u8 {
    (64 - (count - 1).leading_zeros()) as u8
}

#[cfg(kani)]
#[path = "../../../tools/frame-proofs/src/buddy.rs"]
mod proofs;
