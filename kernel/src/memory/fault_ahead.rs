//! The zero-fill of a private anonymous page fault, and anonymous fault-ahead
//! (K5 PR 1, docs/plans/phase3-gap-plan-20261201.md section 17): a fault that
//! lands on the page right after the pages its VMA's previous fault mapped
//! maps the pages after it too, zeroed, in a window that doubles on each such
//! hit up to `MAX_RUN` pages. One on the page right before them does the same
//! with the pages before it. Core only, so `tests/anon_fault_ahead.rs` drives the
//! same sequence the kernel runs (`anon_map::handle_fault`) through a
//! counting page table and frame pool.
use core::ops::Range;
use core::sync::atomic::{AtomicU64, Ordering};

/// The page size this sequence maps in.
pub const PAGE: u64 = 4096;

/// The largest run one fault maps, the faulting page included: 64 KiB, the
/// span of the ARM64 contiguous hint at a 4 KiB granule (section 17).
pub const MAX_RUN: usize = 16;

/// log2 of `MAX_RUN`.
const MAX_LOG: u64 = 4;

/// The parts of a `FaultAhead` word below its page address: the last window's
/// log2, whether its run went down, that there was a fault, and the pages it
/// mapped, less one.
const LOG_MASK: u64 = 7;
const DOWN: u64 = 1 << 3;
const FAULTED: u64 = 1 << 4;
const PAGES_SHIFT: u32 = 5;

/// mmap's flag and protection bits, as the Linux ABI numbers them, that
/// decide whether a VMA goes ahead (`goes_ahead`).
pub const MAP_SHARED: u32 = 0x01;
pub const MAP_PRIVATE: u32 = 0x02;
pub const MAP_ANONYMOUS: u32 = 0x20;
pub const MAP_GROWSDOWN: u32 = 0x100;
pub const MAP_STACK: u32 = 0x2_0000;
pub const PROT_WRITE: u32 = 0x2;
pub const PROT_EXEC: u32 = 0x4;

/// Whether faults in a VMA with mmap `flags` and `prot`, or a shared-memory
/// object (`shm`), may map pages ahead: private anonymous writable memory
/// only. Not a stack, which grows down, so pages above its fault would not
/// be used. Not executable memory: a page mapped ahead of a data fault would
/// be published executable without the instruction-cache maintenance its
/// recycled frame needs on ARM64 (Arm ARM, instruction cache coherency),
/// which only the faulting page gets (`ZeroFill::zeroed_frame`). A VMA
/// whose mmap is still installing its pages plans no run: `fill` returns
/// before it would (`Region::reserved`).
pub fn goes_ahead(flags: u32, prot: u32, shm: bool) -> bool {
    flags & (MAP_PRIVATE | MAP_ANONYMOUS | MAP_SHARED) == MAP_PRIVATE | MAP_ANONYMOUS
        && flags & (MAP_STACK | MAP_GROWSDOWN) == 0
        && prot & (PROT_WRITE | PROT_EXEC) == PROT_WRITE
        && !shm
}

/// A VMA's fault-ahead word: the lowest page of its last fault's run, with
/// that run's length, direction, and window in the low bits; 0 before its first fault. Read
/// and written with relaxed loads and stores only: two faults that race on it
/// can make the next fault a miss. Correctness does not rest on it, because
/// each page is still installed only if absent, under the page-table lock.
#[derive(Debug, Default)]
pub struct FaultAhead(AtomicU64);

/// The run a fault maps: `pages` from the faulting page up, or `down`, the
/// faulting page included, and the window it was planned under.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Plan {
    pub pages: usize,
    pub down: bool,
    log: u64,
}

impl Plan {
    /// One page, the window a miss starts from.
    pub const ONE: Self = Self { pages: 1, down: false, log: 0 };

    /// The page `index` pages on from `page` in the run's direction.
    fn page(&self, page: u64, index: usize) -> u64 {
        let offset = index as u64 * PAGE;
        if self.down { page - offset } else { page + offset }
    }

    /// The lowest of the first `pages` pages of a run from `page`.
    fn first(&self, page: u64, pages: usize) -> u64 {
        if self.down { self.page(page, pages - 1) } else { page }
    }
}

impl FaultAhead {
    pub const fn new() -> Self {
        Self(AtomicU64::new(0))
    }

    /// The run a fault on `page` (page-aligned) maps in `range`, its VMA or
    /// the part of it that may go ahead: one page on a miss; on a hit, twice
    /// the last window, at most `MAX_RUN` pages, cut at the range's end. A
    /// walk that turns around starts again with two pages.
    pub fn plan(&self, page: u64, range: &Range<u64>) -> Plan {
        let word = self.0.load(Ordering::Relaxed);
        if word == 0 {
            return Plan::ONE;
        }
        let first = word & !(PAGE - 1);
        let mapped = ((word & (PAGE - 1)) >> PAGES_SHIFT) + 1;
        let down = if page == first + mapped * PAGE {
            false
        } else if page + PAGE == first {
            true
        } else {
            return Plan::ONE;
        };
        let last = if down == (word & DOWN != 0) { word & LOG_MASK } else { 0 };
        let log = if last < MAX_LOG { last + 1 } else { MAX_LOG };
        let room = if down { (page - range.start) / PAGE + 1 } else { (range.end - page) / PAGE } as usize;
        let pages = 1usize << log;
        Plan { pages: if pages < room { pages } else { room }, down, log }
    }

    /// Note that a fault on `page` under `plan` mapped `pages` pages from it.
    pub fn record(&self, page: u64, pages: usize, plan: Plan) {
        let down = if plan.down { DOWN } else { 0 };
        let pages_bits = (pages as u64 - 1) << PAGES_SHIFT;
        self.0.store(plan.first(page, pages) | pages_bits | FAULTED | down | plan.log, Ordering::Relaxed);
    }
}

/// One zone's free frames as the allocator last saw them, its low watermark
/// and the reserve it keeps against other zones' fallback requests.
#[derive(Clone, Copy, Debug, Default)]
pub struct ZoneLevel {
    pub free: u64,
    pub low: u64,
    pub reserve: u64,
}

/// The frames fault-ahead may take: in each zone, the free frames above its
/// low watermark and its reserve. Ahead frames are taken only from there
/// (section 17): this sum caps a run, and the allocator holds each zone to
/// its own floor (`page_cache_cpu::allocate_ahead`).
pub fn headroom(zones: impl IntoIterator<Item = ZoneLevel>) -> u64 {
    zones
        .into_iter()
        .map(|zone| zone.free.saturating_sub(zone.low.saturating_add(zone.reserve)))
        .fold(0, u64::saturating_add)
}

/// A process page table as a fault installs into it: whether a page is
/// mapped, and an install that hands the frame back on failure.
pub trait PageInstall {
    type Frame;
    fn mapped(&self, address: u64) -> bool;
    fn install(&mut self, address: u64, frame: Self::Frame) -> Result<(), Self::Frame>;
}

/// What `install_absent` did with the fault's frame.
#[derive(Debug, PartialEq, Eq)]
pub enum Installed<F> {
    /// The frame now backs the page.
    Installed,
    /// Another fault installed the page first; the frame is the caller's to free.
    AlreadyMapped(F),
    /// The install failed (no memory for a table); the frame is the caller's.
    Failed(F),
}

/// Install `frame` at `address` under the page-table lock, unless another
/// fault on the same page did so after this one looked: shared-mode faults
/// prepare their frames outside the lock, so each rechecks the entry here.
pub fn install_absent<P: PageInstall>(table: &mut P, address: u64, frame: P::Frame) -> Installed<P::Frame> {
    if table.mapped(address) {
        return Installed::AlreadyMapped(frame);
    }
    match table.install(address, frame) {
        Ok(()) => Installed::Installed,
        Err(frame) => Installed::Failed(frame),
    }
}

/// What the zero-fill of a private anonymous fault needs from the kernel.
pub trait ZeroFill {
    type Frame: Copy;
    type Table<'t>: PageInstall<Frame = Self::Frame>
    where
        Self: 't;

    /// Run `f` under the page-table lock; no result when the space has no table.
    fn with_table<R>(&self, f: impl FnOnce(&mut Self::Table<'_>) -> R) -> Option<R>;
    /// A zeroed frame for the faulting page, its stores ordered before the
    /// page-table write that maps it, and, for an executable page, visible
    /// to instruction fetch: the allocation, slow path included, that a
    /// fault made on main.
    fn zeroed_frame(&self) -> Option<Self::Frame>;
    /// The frames above the low watermark (`headroom`): a cap on the run.
    fn ahead_headroom(&self) -> u64;
    /// Frames for the pages ahead of the fault, stored in `frames` from the
    /// front: no reclaim, not zeroed, and not one that takes its zone below its
    /// low watermark plus its fallback reserve. Returns how many.
    fn ahead_frames(&self, frames: &mut [Option<Self::Frame>]) -> usize;
    /// Clear an ahead frame's bytes; `publish` orders the stores.
    fn zero(&self, frame: Self::Frame);
    /// Order the clearing stores before the page-table writes that follow.
    fn publish(&self);
    /// Give back a frame that was not installed.
    fn free(&self, frame: Self::Frame);
    /// Flush the translations of `pages` pages from `first`, newly mapped.
    fn flush(&self, first: u64, pages: usize);
}

/// The VMA a fault lies in, as the zero-fill sees it.
pub struct Region<'a> {
    /// The addresses around the fault that a run may map: the VMA's, less
    /// what is in swap.
    pub range: Range<u64>,
    /// An mmap is still installing its pages (`Vma::reservation`).
    pub reserved: bool,
    /// The VMA's word, when it goes ahead (`goes_ahead`).
    pub ahead: Option<&'a FaultAhead>,
}

/// The outcome of a zero-fill.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fill {
    /// The page is there: the access runs again.
    Resolved,
    /// The mmap that made the VMA has yet to install the page.
    Reserved,
    /// The page is present, or the space has no table: not this fault's.
    NotFile,
    /// The VMA's protection forbids the access.
    Denied,
    /// No frame, or no table frame, for the faulting page.
    OutOfMemory,
}

/// Resolve a first touch at `address` in `region`, an access its protection
/// allows when `permitted`, by a fault taken on an absent entry when
/// `absent` (x86's P bit clear, an ARM64 translation fault). The faulting
/// page's checks, frame and install are main's; a fault on a hit
/// (`FaultAhead::plan`) also maps the pages next to it while they are absent,
/// frames are available above the low watermark and the VMA lasts.
pub fn fill<S: ZeroFill>(space: &S, region: &Region<'_>, address: u64, permitted: bool, absent: bool) -> Fill {
    let page = address & !(PAGE - 1);
    let checked = space.with_table(|table| {
        if region.reserved && !table.mapped(page) {
            return Some(Fill::Reserved);
        }
        if !permitted {
            return Some(Fill::Denied);
        }
        if table.mapped(page) {
            // Taken on an absent entry: another fault, or another fault's
            // run ahead, mapped it since. Invalid entries are not cached, so
            // the access runs again on the new entry, and a permission fault
            // it still takes comes back as one. Taken on a present entry:
            // copy-on-write's, or a stale entry.
            return Some(if absent { Fill::Resolved } else { Fill::NotFile });
        }
        None
    });
    match checked {
        None => return Fill::NotFile,
        Some(Some(outcome)) => return outcome,
        Some(None) => {}
    }
    let plan = match region.ahead {
        Some(ahead) => ahead.plan(page, &region.range),
        None => Plan::ONE,
    };
    let Some(frame) = space.zeroed_frame() else {
        return Fill::OutOfMemory;
    };
    if plan.pages == 1 {
        fill_one(space, region, page, frame)
    } else {
        fill_run(space, region, page, frame, plan)
    }
}

/// A one-page fill: the faulting page alone.
fn fill_one<S: ZeroFill>(space: &S, region: &Region<'_>, page: u64, frame: S::Frame) -> Fill {
    let mut mapped = false;
    let outcome = space.with_table(|table| match install_absent(table, page, frame) {
        Installed::Installed => {
            space.flush(page, 1);
            mapped = true;
            Fill::Resolved
        }
        // Another fault installed the page: the access runs again.
        Installed::AlreadyMapped(frame) => {
            space.free(frame);
            Fill::Resolved
        }
        Installed::Failed(frame) => {
            space.free(frame);
            Fill::OutOfMemory
        }
    });
    let Some(outcome) = outcome else {
        space.free(frame);
        return Fill::NotFile;
    };
    if mapped {
        if let Some(ahead) = region.ahead {
            ahead.record(page, 1, Plan::ONE);
        }
    }
    outcome
}

/// What a run's install did with the faulting page.
enum Run {
    /// Mapped: the faulting page and the pages next to it, this many in total.
    Mapped(usize),
    /// Another fault installed the page first.
    Raced,
    /// No table frame for the page.
    Failed,
}

/// A fill of up to `plan.pages` pages from `page`: the faulting page, then
/// each page on from it in order until one is present, an install fails, or
/// the frames taken above the watermark run out. If the faulting page's
/// install fails for want of a table frame while ahead frames are held,
/// they go back and the install runs once more, as main's would have.
fn fill_run<S: ZeroFill>(space: &S, region: &Region<'_>, page: u64, frame: S::Frame, plan: Plan) -> Fill {
    let mut frames: [Option<S::Frame>; MAX_RUN - 1] = [None; MAX_RUN - 1];
    let headroom = space.ahead_headroom();
    let wanted = plan.pages - 1;
    let wanted = if (wanted as u64) < headroom { wanted } else { headroom as usize };
    let taken = if wanted > 0 { space.ahead_frames(&mut frames[..wanted]) } else { 0 };
    for &ahead in frames[..taken].iter().flatten() {
        space.zero(ahead);
    }
    if taken > 0 {
        space.publish();
    }
    let free_rest = |frames: &mut [Option<S::Frame>]| {
        for frame in frames.iter_mut().filter_map(Option::take) {
            space.free(frame);
        }
    };
    let run = space.with_table(|table| match install_absent(table, page, frame) {
        Installed::Installed => {
            let mut mapped = 0;
            while let Some(ahead) = frames[mapped..taken].first_mut().and_then(Option::take) {
                match install_absent(table, plan.page(page, mapped + 1), ahead) {
                    Installed::Installed => mapped += 1,
                    Installed::AlreadyMapped(ahead) | Installed::Failed(ahead) => {
                        space.free(ahead);
                        break;
                    }
                }
            }
            free_rest(&mut frames[..taken]);
            space.flush(plan.first(page, 1 + mapped), 1 + mapped);
            Run::Mapped(1 + mapped)
        }
        Installed::AlreadyMapped(frame) => {
            space.free(frame);
            free_rest(&mut frames[..taken]);
            Run::Raced
        }
        Installed::Failed(frame) if taken > 0 => {
            free_rest(&mut frames[..taken]);
            match install_absent(table, page, frame) {
                Installed::Installed => {
                    space.flush(page, 1);
                    Run::Mapped(1)
                }
                Installed::AlreadyMapped(frame) => {
                    space.free(frame);
                    Run::Raced
                }
                Installed::Failed(frame) => {
                    space.free(frame);
                    Run::Failed
                }
            }
        }
        Installed::Failed(frame) => {
            space.free(frame);
            Run::Failed
        }
    });
    match run {
        None => {
            space.free(frame);
            free_rest(&mut frames[..taken]);
            Fill::NotFile
        }
        Some(Run::Mapped(pages)) => {
            if let Some(ahead) = region.ahead {
                ahead.record(page, pages, plan);
            }
            Fill::Resolved
        }
        // Another fault installed the page: the access runs again.
        Some(Run::Raced) => Fill::Resolved,
        Some(Run::Failed) => Fill::OutOfMemory,
    }
}
