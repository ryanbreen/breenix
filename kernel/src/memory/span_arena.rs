//! Span arenas (E1 plan, 6.4): requests above a page and up to 512 KiB, each
//! served by `heap_index` inside a 2 MiB span of the span window. No kernel
//! dependencies, so `tools/kmem-host-tests` compiles this file as is;
//! `memory/large.rs` is the kernel side, with the locks, the window and the
//! frames.
//!
//! A span's first bytes are its record: the `heap_index` heap over the rest
//! of the span, the arena that owns it, and the token its mapping returns.
//! Spans are 2 MiB aligned, so a block's span is its address rounded down
//! to 2 MiB, and a free finds the owning arena in O(1) from the address.
//!
//! An arena keeps its spans in bins by the size of each span's largest free
//! extent: bin `b` holds spans whose largest extent is in `[2^b, 2^(b+1))`.
//! An allocation takes the first span of the lowest bin each of whose spans
//! fits it, else tries each span of the bins below that whose largest extent
//! can hold the block unpadded, else asks for a new span.
//! A span whose last block is freed is given back, except one empty span
//! the arena keeps.
//!
//! A span stays mapped while any block in it lives, so blocks that outlive
//! the transients they were allocated among keep each span those transients
//! filled (#3705: a GPU recovery's rebuild left 3 more spans in the arena
//! that built it). `purge` gives the free pages inside spans back: it makes
//! the whole pages of each free extent a held block (`heap_index::hold`),
//! which no allocation reaches, and hands each such run to its caller to
//! unmap. A request no free extent fits maps pages of a held run again
//! (`recommit`) before the arena asks for a new span. A span whose blocks
//! are held runs alone is empty, and goes as an empty span does.
//! claim-lint:ok: tools/kmem-host-tests/tests/span_vmap.rs a_cross_arena_rebuild_strands_no_span_after_a_reading_release.
//!
//! A span marks each page `recommit` maps until a purge holds it again, and
//! `purge` gives back each such page that is whole and free, whatever slack
//! it keeps: a run mapped for a block that has since been freed then goes
//! back at the next purge, and the arena maps what it mapped before the run
//! (sweep 1 at 3b3cd6554: ui-testing's arena kept 342 such pages under a
//! span of slack, which a reading counts).
//! claim-lint:ok: tools/kmem-host-tests/tests/span_vmap.rs a_reading_release_gives_back_the_pages_a_recommit_mapped_once_they_are_free.

use core::alloc::Layout;
use core::ptr::{null_mut, NonNull};

use super::heap_index::{Block, Heap, HEADER, MIN_BLOCK, RESIZE_SLACK};

/// The bytes of a page: what `purge` gives back and `recommit` maps.
pub const PAGE_BYTES: usize = 4096;

/// The bytes of one span: the span window's granule.
pub const SPAN_BYTES: usize = 2 << 20;
/// The largest request a span arena serves (6.1 row 2).
pub const MAX_SPAN_REQUEST: usize = 512 << 10;
/// The largest alignment a span arena serves (6.1 row 2).
pub const MAX_SPAN_ALIGN: usize = 4096;
/// The record's bytes at the start of each span, before its heap.
const RECORD_BYTES: usize = 1024;
/// A span's pages, and the words of its map of recommitted pages.
const SPAN_PAGES: usize = SPAN_BYTES / PAGE_BYTES;
const MARK_WORDS: usize = SPAN_PAGES / 64;
/// One bin per power of two up to the span's size.
const BINS: usize = 22;
const NO_BIN: usize = BINS;

/// A span's record, at its first byte.
#[repr(C)]
struct Span<T> {
    heap: Heap,
    token: T,
    arena: usize,
    bin: usize,
    prev: *mut Span<T>,
    next: *mut Span<T>,
    /// The bytes of this span's held blocks, headers included, and the
    /// pages they keep unmapped.
    held: usize,
    held_pages: usize,
    /// The arena's list of spans with a held block.
    held_prev: *mut Span<T>,
    held_next: *mut Span<T>,
    /// The pages `recommit` mapped that no purge has held since, a bit per
    /// page of the span from its base, and how many there are.
    marks: [u64; MARK_WORDS],
    marked: usize,
}

impl<T> Span<T> {
    /// Mark pages `[first, end)` of the span, counted from its base.
    fn mark(&mut self, first: usize, end: usize) {
        for page in first..end {
            self.marks[page / 64] |= 1 << (page % 64);
        }
        self.marked += end - first;
    }

    /// Clear the marks of pages `[first, end)`; returns how many it cleared.
    fn unmark(&mut self, first: usize, end: usize) -> usize {
        let mut cleared = 0;
        for page in first..end {
            let bit = 1 << (page % 64);
            if self.marks[page / 64] & bit != 0 {
                self.marks[page / 64] &= !bit;
                cleared += 1;
            }
        }
        self.marked -= cleared;
        cleared
    }

    /// The first run of marked pages in `[first, end)`, as its first page and
    /// the page after its last.
    fn marked_run(&self, first: usize, end: usize) -> Option<(usize, usize)> {
        let is_marked = |page: usize| self.marks[page / 64] & (1 << (page % 64)) != 0;
        let start = (first..end).find(|&page| is_marked(page))?;
        let stop = (start..end).find(|&page| !is_marked(page)).unwrap_or(end);
        Some((start, stop))
    }

    /// Whether each page of `[first, end)` is marked.
    fn all_marked(&self, first: usize, end: usize) -> bool {
        (first..end).all(|page| self.marks[page / 64] & (1 << (page % 64)) != 0)
    }
}

/// The page, counted from the span's base, at byte `offset` of its heap.
fn page_at(offset: u32) -> usize {
    (RECORD_BYTES + offset as usize) / PAGE_BYTES
}

/// The heap offset of the first byte of the span's page `page`.
fn offset_of(page: usize) -> u32 {
    (page * PAGE_BYTES - RECORD_BYTES) as u32
}

/// Why an arena could not serve a request from its spans.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Miss {
    /// No span has room: map a new one and pass it to `adopt`.
    NeedSpan,
    /// The layout is outside 6.1 row 2 and no span can hold it.
    TooLarge,
}

/// A span to give back to the window: its base and its mapping's token, and
/// the pages of it `purge` already gave back, which its unmap does not find
/// mapped.
pub struct Unmapped<T> {
    pub base: NonNull<u8>,
    pub token: T,
    pub unmapped_pages: usize,
}

/// One CPU's spans (or the shared arena's), serialized by the caller's lock.
pub struct Arena<T: Copy> {
    id: usize,
    bins: [*mut Span<T>; BINS],
    nonempty: u32,
    spans: usize,
    /// The one empty span the arena keeps, if any.
    retained: *mut Span<T>,
    /// The bytes the spans' blocks hold, `heap_index`'s headers included;
    /// held blocks are not counted here but in `held`.
    used: usize,
    /// The bytes of the spans' held blocks, and the pages they keep unmapped.
    held: usize,
    held_pages: usize,
    /// The spans with a held block.
    held_spans: *mut Span<T>,
    /// The spans' marked pages: mapped by `recommit` and not held since.
    marked: usize,
    /// The slack at the last reading release (`note_reading`), which
    /// `reading_keep` holds the next one to.
    reading: Option<usize>,
    /// The `heap_index` class heads the allocations visited since the last
    /// `take_walk`, for the heap's suite-case counts.
    walk: u32,
}

// SAFETY: the spans are reached only through the arena that owns them, which
// the kernel serializes under its lock; a cross-CPU free takes that lock.
unsafe impl<T: Copy + Send> Send for Arena<T> {}

/// The span holding `ptr`.
fn span_of<T>(ptr: NonNull<u8>) -> *mut Span<T> {
    (ptr.as_ptr() as usize & !(SPAN_BYTES - 1)) as *mut Span<T>
}

/// The bin of a span whose largest free extent is `largest` bytes.
fn bin_of(largest: u32) -> usize {
    if largest == 0 {
        NO_BIN
    } else {
        (31 - largest.leading_zeros()) as usize
    }
}

/// The run of whole pages the free extent at `offset`, `size` bytes, of the
/// heap at `region` can give back, as the held block's start and end
/// offsets, if it has a whole page to give. The held block's
/// data is the run's pages exactly: its header is the 8 bytes before the
/// first page. The pages kept mapped hold the free extent's own header and
/// links, when a remainder of at least `MIN_BLOCK` stays free before the
/// run, and the header and links of the remainder after it.
fn run_in(region: *mut u8, offset: u32, size: u32) -> Option<(u32, u32)> {
    let start = run_start(region, offset);
    let end = run_end(region, offset + size)?;
    (end >= start + HEADER + PAGE_BYTES as u32).then_some((start, end))
}

/// `run_in`'s start for a free extent from `offset`: the offset of the
/// header 8 bytes before its first whole page that leaves 0 or at least
/// `MIN_BLOCK` bytes before the header.
fn run_start(region: *mut u8, offset: u32) -> u32 {
    let (header, least) = (HEADER as usize, MIN_BLOCK as usize);
    let base = region as usize;
    let low = base + offset as usize;
    let mut first = (low + header).next_multiple_of(PAGE_BYTES);
    let before = first - header - low;
    if before != 0 && before < least {
        first += PAGE_BYTES;
    }
    (first - header - base) as u32
}

/// `run_in`'s end for a free extent ending at offset `high`: its last whole
/// page's end that leaves 0 or at least `MIN_BLOCK` bytes after it.
fn run_end(region: *mut u8, high: u32) -> Option<u32> {
    let base = region as usize;
    let high = base + high as usize;
    let mut end = high & !(PAGE_BYTES - 1);
    let after = high - end;
    if after != 0 && after < MIN_BLOCK as usize {
        end = end.checked_sub(PAGE_BYTES)?;
    }
    end.checked_sub(base).map(|end| end as u32)
}

/// The held run a purge makes when it joins the free extent `free` to the
/// held blocks directly before and after it, `before` and `after`, at least
/// one of them: its start and end offsets, and the first and the end page
/// (counted from the span's base) of the pages it newly holds, which were
/// mapped: the extent's whole pages and the pages of the held headers and
/// remainders between them; no run when it would newly hold no page.
fn joined_run(region: *mut u8, before: Option<Block>, free: Block, after: Option<Block>) -> Option<(u32, u32, usize, usize)> {
    if before.is_none() && after.is_none() {
        return None;
    }
    let start = before.map_or_else(|| run_start(region, free.offset), |held| held.offset);
    let end = match after {
        Some(held) => held.offset + held.size,
        None => run_end(region, free.offset + free.size)?,
    };
    let first = before.map_or(start + HEADER, |held| held.offset + held.size);
    let last = after.map_or(end, |held| held.offset + HEADER);
    (last >= first + PAGE_BYTES as u32).then(|| (start, end, page_at(first), page_at(last)))
}

/// The pages of a held block of `size` bytes: its data is whole pages.
fn run_pages(size: u32) -> usize {
    (size - HEADER) as usize / PAGE_BYTES
}

/// The pages `recommit` maps from the front of a held run for `layout`: the
/// request's worst case in pages, the fewest a run `held_run` chooses has, so
/// the count does not depend on which run is chosen. Freed, they make a free
/// extent of that many pages' bytes, at least the worst case (the review of
/// f9aa98137: one more page failed a request when exactly its pages were free).
fn front_pages(layout: Layout) -> usize {
    worst_case(layout).div_ceil(PAGE_BYTES)
}

/// The block bytes, header and worst-case alignment padding included: a free
/// extent of at least that size fits `layout` at any address.
fn worst_case(layout: Layout) -> usize {
    unpadded(layout) + layout.align().saturating_sub(8)
}

/// The block bytes with its header and no padding, at least `heap_index`'s
/// 16-byte block: no free extent smaller than that holds `layout`.
fn unpadded(layout: Layout) -> usize {
    (layout.size().next_multiple_of(8) + 8).max(16)
}

/// Whether a span arena serves `layout` (6.1 row 2, after row 1).
pub fn serves(layout: Layout) -> bool {
    layout.size() <= MAX_SPAN_REQUEST && layout.align() <= MAX_SPAN_ALIGN
}

/// The arena that owns the block at `ptr`.
///
/// # Safety
///
/// `ptr` is a live block from a span arena.
pub unsafe fn owner<T>(ptr: NonNull<u8>) -> usize {
    unsafe { (*span_of::<T>(ptr)).arena }
}

impl<T: Copy> Arena<T> {
    pub const fn new(id: usize) -> Self {
        Self {
            id,
            bins: [null_mut(); BINS],
            nonempty: 0,
            spans: 0,
            retained: null_mut(),
            used: 0,
            held: 0,
            held_pages: 0,
            held_spans: null_mut(),
            marked: 0,
            reading: None,
            walk: 0,
        }
    }

    /// The spans this arena holds, the kept empty one included.
    pub fn spans(&self) -> usize {
        self.spans
    }

    /// The bytes this arena's blocks hold, `heap_index`'s block headers and
    /// rounding included. Held runs are not blocks a caller holds and are
    /// not counted.
    pub fn used_bytes(&self) -> usize {
        self.used
    }

    /// `used_bytes` with the held runs' bytes: what the spans' heaps hold,
    /// which `slack_pages` subtracts from the spans' pages.
    pub fn block_bytes(&self) -> usize {
        self.used + self.held
    }

    /// The pages `purge` gave back that no `recommit` has mapped again.
    pub fn held_pages(&self) -> usize {
        self.held_pages
    }

    /// The pages `recommit` mapped that no purge has held again: the next
    /// purge gives back each one that is whole and free then.
    pub fn recommitted_pages(&self) -> usize {
        self.marked
    }

    /// The arena's slack in pages: its spans' pages less the pages its
    /// heaps' bytes need, `ceil(block_bytes / 4096)` (DEV-144(2)). A held
    /// run's pages are unmapped and its bytes are counted, so this is the
    /// mapped heap pages no block holds, to within a page for the held
    /// runs' 8-byte headers; a suite's memory reading counts the rest page
    /// for page.
    pub fn slack_pages(&self) -> usize {
        self.spans * (SPAN_BYTES / PAGE_BYTES) - self.block_bytes().div_ceil(PAGE_BYTES)
    }

    /// The slack a reading release purges this arena down to (`purge`'s
    /// `keep`), at most `most`: the slack it had at its last reading
    /// release (`note_reading`), so the whole free pages its slack gained
    /// since go back, whether the arena mapped them since or its blocks
    /// were freed inside spans it already held. Pages it mapped since and
    /// no longer needs go back wherever they sit, as `recommit`'s marks give
    /// back a held run's; a span that empties and is given back takes its
    /// held runs with it, so a span mapped in its place maps those pages
    /// whole again (breengel on the R240 at 0d14d4630: arena 3's held pages
    /// 293 to 279 with the same live bytes and no mark left, slack 498 to
    /// 512, 14 pages counted). Blocks freed inside a span that stays give
    /// back their whole pages too: kept mapped under a span of slack, they
    /// moved no free page, while live blocks another arena placed in slack
    /// it already mapped count page for page, so a block moved between
    /// arenas counted as a leak (boot 20261211T225032Z-metal: signals 123
    /// pages counted with 40 more pages free, time 141 with 32 fewer). With
    /// no reading yet, the arena keeps up to `most`.
    pub fn reading_keep(&self, most: usize) -> usize {
        self.reading.map_or(most, |slack| most.min(slack))
    }

    /// Record this arena's slack after a complete reading release, for the
    /// next one's `reading_keep`.
    pub fn note_reading(&mut self) {
        self.reading = Some(self.slack_pages());
    }

    /// The class heads visited since the last call, and start again at 0.
    pub fn take_walk(&mut self) -> u32 {
        core::mem::take(&mut self.walk)
    }

    /// The largest free extent of the spans in the highest nonempty bin,
    /// which holds the arena's largest free extent.
    pub fn largest_free(&self) -> u32 {
        if self.nonempty == 0 {
            return 0;
        }
        let mut span = self.bins[(31 - self.nonempty.leading_zeros()) as usize];
        let mut largest = 0;
        // SAFETY: a binned span is this arena's and mapped.
        while let Some(current) = unsafe { span.as_ref() } {
            largest = largest.max(current.heap.free_shape().1);
            span = current.next;
        }
        largest
    }

    /// Whether the arena keeps an empty span.
    pub fn has_retained(&self) -> bool {
        !self.retained.is_null()
    }

    unsafe fn link(&mut self, span: *mut Span<T>) {
        unsafe {
            let bin = bin_of((*span).heap.free_shape().1);
            (*span).bin = bin;
            (*span).prev = null_mut();
            if bin == NO_BIN {
                (*span).next = null_mut();
                return;
            }
            (*span).next = self.bins[bin];
            if let Some(head) = self.bins[bin].as_mut() {
                head.prev = span;
            }
            self.bins[bin] = span;
            self.nonempty |= 1 << bin;
        }
    }

    unsafe fn unlink(&mut self, span: *mut Span<T>) {
        unsafe {
            let bin = (*span).bin;
            if bin == NO_BIN {
                return;
            }
            match (*span).prev.as_mut() {
                Some(prev) => prev.next = (*span).next,
                None => self.bins[bin] = (*span).next,
            }
            if let Some(next) = (*span).next.as_mut() {
                next.prev = (*span).prev;
            }
            if self.bins[bin].is_null() {
                self.nonempty &= !(1 << bin);
            }
            (*span).bin = NO_BIN;
        }
    }

    /// Move `span` to the bin its largest free extent now names.
    unsafe fn rebin(&mut self, span: *mut Span<T>) {
        unsafe {
            if (*span).bin != bin_of((*span).heap.free_shape().1) {
                self.unlink(span);
                self.link(span);
            }
        }
    }

    unsafe fn take_from(&mut self, span: *mut Span<T>, layout: Layout) -> Option<NonNull<u8>> {
        unsafe {
            let before = (*span).heap.used();
            let (ptr, walk) = (*span).heap.allocate(layout);
            self.walk = self.walk.saturating_add(walk);
            let ptr = ptr?;
            self.used += (*span).heap.used() - before;
            if span == self.retained {
                self.retained = null_mut();
            }
            self.rebin(span);
            Some(ptr)
        }
    }

    /// A block for `layout` from the arena's spans. A span in a bin at or
    /// above the request's worst case fits it at any address, so the head of
    /// the lowest such bin is taken. Below that, a span whose largest extent
    /// holds the unpadded block may still fit it at its alignment, so each
    /// span of those bins is tried before a new span is asked for. The worst
    /// case exceeds the unpadded block by under 4 KiB, the largest padding.
    pub fn allocate(&mut self, layout: Layout) -> Result<NonNull<u8>, Miss> {
        if !serves(layout) {
            return Err(Miss::TooLarge);
        }
        let worst = worst_case(layout);
        let fits = worst.next_power_of_two().trailing_zeros() as usize;
        let guaranteed = self.nonempty & (u32::MAX << fits.min(31));
        if guaranteed != 0 {
            let span = self.bins[guaranteed.trailing_zeros() as usize];
            // SAFETY: a binned span is this arena's and mapped.
            if let Some(ptr) = unsafe { self.take_from(span, layout) } {
                return Ok(ptr);
            }
        }
        let least = bin_of(unpadded(layout) as u32);
        for bin in least..fits.min(BINS) {
            let mut span = self.bins[bin];
            while !span.is_null() {
                // SAFETY: as above; `take_from` may rebin `span`, so its
                // successor is read first.
                let next = unsafe { (*span).next };
                if let Some(ptr) = unsafe { self.take_from(span, layout) } {
                    return Ok(ptr);
                }
                span = next;
            }
        }
        Err(Miss::NeedSpan)
    }

    /// Take a newly mapped span and serve `layout` from it. A layout no span
    /// can hold gives the span back unused.
    ///
    /// # Safety
    ///
    /// `base` is `SPAN_BYTES` aligned, and its `SPAN_BYTES` are mapped
    /// writable, owned by this arena until `free`, `take_retained` or this
    /// call hands them back with `token`.
    pub unsafe fn adopt(&mut self, base: NonNull<u8>, token: T, layout: Layout) -> Result<NonNull<u8>, Unmapped<T>> {
        if !serves(layout) {
            return Err(Unmapped { base, token, unmapped_pages: 0 });
        }
        const { assert!(core::mem::size_of::<Span<T>>() <= RECORD_BYTES) };
        let span = base.as_ptr() as *mut Span<T>;
        unsafe {
            span.write(Span {
                heap: Heap::empty(),
                token,
                arena: self.id,
                bin: NO_BIN,
                prev: null_mut(),
                next: null_mut(),
                held: 0,
                held_pages: 0,
                held_prev: null_mut(),
                held_next: null_mut(),
                marks: [0; MARK_WORDS],
                marked: 0,
            });
            (*span).heap.init(base.as_ptr().add(RECORD_BYTES), SPAN_BYTES - RECORD_BYTES);
            self.spans += 1;
            let (ptr, walk) = (*span).heap.allocate(layout);
            let ptr = ptr.expect("a new span holds each request a span serves");
            self.walk = self.walk.saturating_add(walk);
            self.used += (*span).heap.used();
            self.link(span);
            Ok(ptr)
        }
    }

    /// Free the block at `ptr`, allocated or last resized for `size` bytes.
    /// Returns the span to unmap when the block was its last and the arena
    /// already keeps an empty span. A `size` the block does not hold (6.1's
    /// check) leaves the arena unchanged and is returned as `Mismatch`, for
    /// the caller to report once it holds no lock.
    ///
    /// # Safety
    ///
    /// `ptr` is a live block of this arena, not freed twice.
    pub unsafe fn free(&mut self, ptr: NonNull<u8>, size: usize) -> Result<Option<Unmapped<T>>, Mismatch> {
        let span = span_of::<T>(ptr);
        unsafe {
            check_size(&(*span).heap, ptr, size)?;
            let before = (*span).heap.used();
            (*span).heap.deallocate(ptr);
            self.used -= before - (*span).heap.used();
            self.rebin(span);
            if (*span).heap.used() != (*span).held {
                return Ok(None);
            }
            if self.retained.is_null() || self.retained == span {
                self.retained = span;
                return Ok(None);
            }
            Ok(Some(self.detach(span)))
        }
    }

    /// Take the empty span `span` out of the arena, its held runs with it.
    unsafe fn detach(&mut self, span: *mut Span<T>) -> Unmapped<T> {
        unsafe {
            self.unlink(span);
            self.unlink_held(span);
            self.spans -= 1;
            self.held -= (*span).held;
            self.held_pages -= (*span).held_pages;
            self.marked -= (*span).marked;
            Unmapped { base: NonNull::new_unchecked(span.cast()), token: (*span).token, unmapped_pages: (*span).held_pages }
        }
    }

    /// Put `span` on the list of spans with a held block, once.
    unsafe fn link_held(&mut self, span: *mut Span<T>) {
        unsafe {
            if !(*span).held_prev.is_null() || self.held_spans == span {
                return;
            }
            (*span).held_prev = null_mut();
            (*span).held_next = self.held_spans;
            if let Some(head) = self.held_spans.as_mut() {
                head.held_prev = span;
            }
            self.held_spans = span;
        }
    }

    /// Take `span` off the list of spans with a held block, if it is on it.
    unsafe fn unlink_held(&mut self, span: *mut Span<T>) {
        unsafe {
            if (*span).held_prev.is_null() && self.held_spans != span {
                return;
            }
            match (*span).held_prev.as_mut() {
                Some(prev) => prev.held_next = (*span).held_next,
                None => self.held_spans = (*span).held_next,
            }
            if let Some(next) = (*span).held_next.as_mut() {
                next.held_prev = (*span).held_prev;
            }
            (*span).held_prev = null_mut();
            (*span).held_next = null_mut();
        }
    }

    /// Hold whole pages of the arena's free extents until its slack is at
    /// most `keep` pages, at most `max_runs` runs, and pass each run to
    /// `each` as the span's token, the run's offset from the span's base and
    /// its length, both whole pages, for the caller to unmap before it lets
    /// go of the arena. A run takes the first pages of its extent's whole
    /// pages, no more than the slack above `keep`. Returns the runs held:
    /// fewer than `max_runs` when the slack is down to `keep` or no free
    /// extent has a whole page left to give.
    ///
    /// An arena whose slack is at most `keep` is left as it is: its mapped
    /// pages still follow its spans, not where its blocks sit in them. The
    /// exception is a page `recommit` mapped: once its slack is down to
    /// `keep`, each whole free page still marked is held too, a run of
    /// marked pages at a time, so a run mapped for a block since freed goes
    /// back and the arena maps no more than it did before the run. A page
    /// held either way loses its mark.
    ///
    /// A run leaves mapped the page holding its free extent's header and
    /// links and the page holding the header after it, so the heap's
    /// writes reach only mapped pages (`heap_index::hold`). Empty spans
    /// with no block are given back whole by `free`, `take_retained` and
    /// `release_retained`, not here; the kept span's pages are purged like
    /// any other's.
    pub fn purge(&mut self, max_runs: usize, keep: usize, mut each: impl FnMut(&T, usize, usize)) -> usize {
        if self.slack_pages() <= keep && self.marked == 0 {
            return 0;
        }
        let mut runs = 0;
        // Each binned span, taken out of its bin while its extents change
        // and binned again after. A span in no bin has no free extent.
        let mut detached: *mut Span<T> = null_mut();
        while self.nonempty != 0 {
            let span = self.bins[self.nonempty.trailing_zeros() as usize];
            // SAFETY: a binned span is this arena's and mapped.
            unsafe {
                self.unlink(span);
                (*span).next = detached;
            }
            detached = span;
        }
        while let Some(span) = unsafe { detached.as_mut() } {
            detached = span.next;
            let span: *mut Span<T> = span;
            // SAFETY: the span is this arena's and mapped; its blocks'
            // headers are in mapped pages.
            unsafe {
                let mut offset = 0;
                let mut previous: Option<Block> = None;
                while runs < max_runs {
                    let excess = self.slack_pages().saturating_sub(keep);
                    if excess == 0 && (*span).marked == 0 {
                        break;
                    }
                    let Some(block) = (*span).heap.block(offset) else { break };
                    offset = block.offset + block.size;
                    let before = previous.replace(block).filter(|held| held.held);
                    if !block.free {
                        continue;
                    }
                    // A free extent beside a held run joins it, so the page
                    // that run's header or this extent's remainder kept
                    // mapped between them goes back too (the review of
                    // 04ec90518: a page a reading for each block size).
                    let after = (*span).heap.block(offset).filter(|held| held.held);
                    let joined = joined_run((*span).heap.region(), before, block, after)
                        .filter(|&(_, _, first, last)| last - first <= excess || (*span).all_marked(first, last));
                    if let Some((start, end, first, last)) = joined {
                        (*span)
                            .heap
                            .hold_joined(before.map(|held| held.offset), block.offset, after.map(|held| held.offset), start, end)
                            .expect("a free extent and the held runs beside it can be held as one");
                        let old = before.map_or(0, |held| held.size) + after.map_or(0, |held| held.size);
                        let size = (end - start) as usize;
                        let pages = last - first;
                        self.marked -= (*span).unmark(first, last);
                        (*span).held = (*span).held + size - old as usize;
                        (*span).held_pages += pages;
                        self.held = self.held + size - old as usize;
                        self.held_pages += pages;
                        self.link_held(span);
                        each(&(*span).token, first * PAGE_BYTES, pages * PAGE_BYTES);
                        runs += 1;
                        offset = end;
                        previous = (*span).heap.block(start);
                        continue;
                    }
                    let Some((start, end)) = run_in((*span).heap.region(), block.offset, block.size) else { continue };
                    let (start, end) = if excess != 0 {
                        // No more pages than the excess: the rest of the extent
                        // stays free after the run, a remainder of a page or more.
                        let most = start as usize + HEADER as usize + excess.saturating_mul(PAGE_BYTES);
                        (start, end.min(most.min(u32::MAX as usize) as u32))
                    } else {
                        // The extent's first run of marked whole pages. Any
                        // whole pages of `run_in`'s run leave remainders of 0,
                        // at least `MIN_BLOCK` or at least a page around them.
                        let Some((first, last)) = (*span).marked_run(page_at(start + HEADER), page_at(end)) else { continue };
                        (offset_of(first) - HEADER, offset_of(last))
                    };
                    let region = (*span).heap.region() as usize;
                    let held = (*span).heap.hold(block.offset, start, end).expect("a run inside a free extent can be held");
                    let size = (end - start) as usize;
                    let data = held.as_ptr() as usize;
                    let pages = (region + end as usize - data) / PAGE_BYTES;
                    self.marked -= (*span).unmark(page_at(start + HEADER), page_at(end));
                    (*span).held += size;
                    (*span).held_pages += pages;
                    self.held += size;
                    self.held_pages += pages;
                    self.link_held(span);
                    each(&(*span).token, data - span as usize, pages * PAGE_BYTES);
                    runs += 1;
                    offset = end;
                    previous = (*span).heap.block(start);
                }
                self.link(span);
            }
        }
        runs
    }

    /// The pages `recommit` maps for `layout` (`front_pages`), when a held run
    /// is long enough for a free extent that fits the request at any address.
    /// Without a run that long the caller maps a new span.
    pub fn recommit_pages(&self, layout: Layout) -> Option<usize> {
        if !serves(layout) {
            return None;
        }
        self.held_run(front_pages(layout)).map(|_| front_pages(layout))
    }

    /// The span and held block of the shortest held run with at least
    /// `pages` pages, the first such run among equals.
    fn held_run(&self, pages: usize) -> Option<(*mut Span<T>, Block)> {
        let mut best: Option<(*mut Span<T>, Block)> = None;
        let mut span = self.held_spans;
        // SAFETY: a listed span is this arena's and mapped.
        while let Some(current) = unsafe { span.as_ref() } {
            let mut offset = 0;
            while let Some(block) = current.heap.block(offset) {
                offset = block.offset + block.size;
                let fits = block.held && run_pages(block.size) >= pages;
                if fits && best.is_none_or(|(_, known)| block.size < known.size) {
                    best = Some((span, block));
                }
            }
            span = current.held_next;
        }
        best
    }

    /// Map the pages `recommit_pages` names for `layout` from the front of
    /// the held run it names, and free them: the whole run when they are
    /// the run's length, so the span's free extent around it is whole again as it
    /// was before the purge; otherwise the front, joined to a free extent
    /// before the run, with the rest held under a header in the front's
    /// last page. A long run joined by a purge (`hold_joined`) so costs a
    /// request its own pages, not the run's (the review of 31ea13990: an
    /// 8 KiB request mapped a 500-page run), and the next purge joins the
    /// front's freed pages back to the rest, so no header page stays mapped.
    /// The pages are marked, so a purge gives back the ones the request
    /// leaves free, and the rest once it is freed.
    /// `map` maps the span token's pages at an offset from the span's base
    /// for a length, and returns whether it did; when it did not, the run
    /// stays held. Returns the pages mapped; it declines when they are more
    /// than `budget` pages (a caller's count for another layout), no held
    /// run is long enough any more, or `map` failed.
    pub fn recommit(&mut self, layout: Layout, budget: usize, map: impl FnOnce(&T, usize, usize) -> bool) -> Option<usize> {
        if !serves(layout) {
            return None;
        }
        let pages = front_pages(layout);
        let (span, block) = self.held_run(pages)?;
        if pages > budget {
            return None;
        }
        // SAFETY: the span is this arena's and mapped, and `block` its held
        // block, whose data starts on a page (`run_in`).
        unsafe {
            let data = (*span).heap.region().add((block.offset + HEADER) as usize);
            if !map(&(*span).token, data as usize - span as usize, pages * PAGE_BYTES) {
                return None;
            }
            self.unlink(span);
            let first = (data as usize - span as usize) / PAGE_BYTES;
            (*span).mark(first, first + pages);
            self.marked += pages;
            let freed = if pages == run_pages(block.size) {
                (*span).heap.release_hold(NonNull::new_unchecked(data));
                block.size as usize
            } else {
                let rest = offset_of(first + pages) - HEADER;
                (*span)
                    .heap
                    .release_hold_front(NonNull::new_unchecked(data), rest)
                    .expect("a held run longer than its front keeps a held rest");
                (rest - block.offset) as usize
            };
            (*span).held -= freed;
            (*span).held_pages -= pages;
            self.held -= freed;
            self.held_pages -= pages;
            if (*span).held_pages == 0 {
                self.unlink_held(span);
            }
            self.link(span);
            Some(pages)
        }
    }

    /// Resize the block at `ptr`, allocated or last resized for `old_size`
    /// bytes, to `new_size` without moving it (6.4). Returns false, with the
    /// arena unchanged, when the free block after it cannot hold the growth;
    /// a `Mismatch` as `free` does.
    ///
    /// # Safety
    ///
    /// `ptr` is a live block of this arena.
    pub unsafe fn resize(&mut self, ptr: NonNull<u8>, old_size: usize, new_size: usize) -> Result<bool, Mismatch> {
        let span = span_of::<T>(ptr);
        unsafe {
            check_size(&(*span).heap, ptr, old_size)?;
            let before = (*span).heap.used();
            if !(*span).heap.resize_in_place(ptr, new_size) {
                return Ok(false);
            }
            self.used = self.used - before + (*span).heap.used();
            self.rebin(span);
        }
        Ok(true)
    }

    /// Take back an empty span `take_retained` gave up whose unmap could not
    /// run (its window's lock was busy): kept again if the arena keeps no other
    /// empty span, otherwise binned as an empty span the next request can use.
    ///
    /// # Safety
    ///
    /// `span` came from this arena's `take_retained` and is still mapped.
    pub unsafe fn restore(&mut self, span: Unmapped<T>) {
        let span = span.base.as_ptr() as *mut Span<T>;
        unsafe {
            self.link(span);
            self.held += (*span).held;
            self.held_pages += (*span).held_pages;
            self.marked += (*span).marked;
            if (*span).held_pages != 0 {
                self.link_held(span);
            }
        }
        self.spans += 1;
        if self.retained.is_null() {
            self.retained = span;
        }
    }

    /// Give the kept empty span to `unmap`, for a suite's memory reading
    /// (DEV-141(3)), the arena's only span included: a kept span is capacity
    /// a later block fills without mapping a frame, so a reading that kept
    /// one could not see a leak that fills it (the review of #3426). An
    /// `unmap` that cannot run now (its window's lock busy) returns the
    /// span, which the arena keeps again. Returns whether the release was
    /// complete. Spans holding a block stay.
    pub fn release_retained(&mut self, unmap: impl FnOnce(Unmapped<T>) -> Result<(), Unmapped<T>>) -> bool {
        let Some(span) = self.take_retained() else { return true };
        match unmap(span) {
            Ok(()) => true,
            Err(span) => {
                // SAFETY: the span came from `take_retained` and is still mapped.
                unsafe { self.restore(span) };
                false
            }
        }
    }

    /// Give up the kept empty span (7.2 step 2), to unmap.
    pub fn take_retained(&mut self) -> Option<Unmapped<T>> {
        let span = core::mem::replace(&mut self.retained, null_mut());
        if span.is_null() {
            return None;
        }
        // SAFETY: the kept span is this arena's, mapped and empty.
        Some(unsafe { self.detach(span) })
    }
}

/// A free or resize whose size is not the block's: the block holds `usable`
/// bytes. That is memory corruption, and the caller panics with both values.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mismatch {
    pub usable: usize,
}

/// The free and resize check of 6.1: `size` is the size the block was
/// allocated or last resized for, so its usable size is at least that and
/// less than that plus `RESIZE_SLACK`.
unsafe fn check_size(heap: &Heap, ptr: NonNull<u8>, size: usize) -> Result<(), Mismatch> {
    let usable = unsafe { heap.usable_size(ptr) };
    if usable < size || usable - size >= RESIZE_SLACK {
        return Err(Mismatch { usable });
    }
    Ok(())
}
