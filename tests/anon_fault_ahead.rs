//! Anonymous fault-ahead (K5 PR 1, docs/plans/phase3-gap-plan-20261201.md
//! section 17), driven through the zero-fill sequence the kernel runs
//! (`kernel/src/memory/fault_ahead.rs`, called by `anon_map::handle_fault`)
//! with a page table and frame pool that count each step.
#[path = "../kernel/src/memory/fault_ahead.rs"]
mod fault_ahead;

use fault_ahead::{
    fill, goes_ahead, headroom, Fill, FaultAhead, PageInstall, Region, ZeroFill, ZoneLevel, MAP_ANONYMOUS,
    MAP_GROWSDOWN, MAP_PRIVATE, MAP_SHARED, MAP_STACK, PAGE, PROT_WRITE,
};
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;

const PROT_READ: u32 = 0x1;
const PROT_EXEC: u32 = 0x4;
const BASE: u64 = 0x40_0000_0000;

/// What each step of a fault did, counted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Work {
    locks: u32,
    walks: u32,
    installs: u32,
    zeroed_frames: u32,
    headroom_reads: u32,
    ahead_frames: u32,
    zeroes: u32,
    publishes: u32,
    frees: u32,
    flushes: u32,
    flushed_pages: u32,
}

#[derive(Clone, Copy, Debug)]
struct FrameState {
    live: bool,
    zeroed: bool,
    published: bool,
}

/// A page table and frame pool. Frames come out dirty unless the zero-fill
/// zeroes them, and `install` refuses a frame whose zeroes are not ordered.
#[derive(Default)]
struct Fake {
    table: RefCell<BTreeMap<u64, usize>>,
    frames: RefCell<Vec<FrameState>>,
    /// Frames the pool can still hand out.
    pool: Cell<u64>,
    /// Frames `ahead_headroom` reports above the low watermark.
    above_low: Cell<u64>,
    /// Ahead allocations that succeed before `ahead_frame` misses.
    ahead_limit: Cell<Option<u32>>,
    /// An install at this page fails (no table frame).
    fail_install: Cell<Option<u64>>,
    /// The space has no table.
    no_table: Cell<bool>,
    /// Another fault maps this page just before the install section runs.
    race: Cell<Option<u64>>,
    /// Another fault (or its run ahead) maps this page after this fault was
    /// taken and before its first lock section.
    mapped_before_lookup: Cell<Option<u64>>,
    /// An install at this page needs a frame from the pool for its page
    /// table, and fails while the pool is empty.
    table_frame_at: Cell<Option<u64>>,
    /// Frames the pool gave to page tables.
    table_frames: Cell<u64>,
    /// The zones ahead frames come from, in the allocator's order; empty for
    /// one zone with no watermark.
    zones: RefCell<Vec<ZoneLevel>>,
    /// The zone each ahead frame came from.
    frame_zone: RefCell<BTreeMap<usize, usize>>,
    work: RefCell<Work>,
    /// Pages mapped by each fault.
    runs: RefCell<Vec<usize>>,
}

impl Fake {
    fn new(pool: u64) -> Self {
        let fake = Self::default();
        fake.pool.set(pool);
        fake.above_low.set(u64::MAX);
        fake
    }

    fn take(&self, zeroed: bool) -> Option<usize> {
        if self.pool.get() == 0 {
            return None;
        }
        self.pool.set(self.pool.get() - 1);
        let mut frames = self.frames.borrow_mut();
        frames.push(FrameState { live: true, zeroed, published: zeroed });
        Some(frames.len() - 1)
    }

    fn work(&self) -> Work {
        *self.work.borrow()
    }

    fn reset_work(&self) {
        *self.work.borrow_mut() = Work::default();
    }

    /// Check that each live frame is mapped once, each mapped page's frame is
    /// zeroed, and the pool got back each frame that was not mapped.
    fn assert_accounted(&self, total: u64) {
        let table = self.table.borrow();
        let frames = self.frames.borrow();
        let live = frames.iter().filter(|frame| frame.live).count();
        assert_eq!(live, table.len(), "a frame was neither mapped nor freed");
        for (&page, &frame) in table.iter() {
            assert!(frames[frame].zeroed && frames[frame].live, "page {page:#x} maps a dirty or freed frame");
        }
        assert_eq!(self.pool.get() + live as u64 + self.table_frames.get(), total, "frames leaked");
    }

    fn mapped_pages(&self) -> Vec<u64> {
        self.table.borrow().keys().copied().collect()
    }
}

struct Table<'t> {
    fake: &'t Fake,
}

impl PageInstall for Table<'_> {
    type Frame = usize;

    fn mapped(&self, address: u64) -> bool {
        self.fake.work.borrow_mut().walks += 1;
        self.fake.table.borrow().contains_key(&(address & !(PAGE - 1)))
    }

    fn install(&mut self, address: u64, frame: usize) -> Result<(), usize> {
        self.fake.work.borrow_mut().installs += 1;
        if self.fake.fail_install.get() == Some(address) {
            return Err(frame);
        }
        if self.fake.table_frame_at.get() == Some(address) {
            if self.fake.pool.get() == 0 {
                return Err(frame);
            }
            self.fake.pool.set(self.fake.pool.get() - 1);
            self.fake.table_frames.set(self.fake.table_frames.get() + 1);
            self.fake.table_frame_at.set(None);
        }
        let state = self.fake.frames.borrow()[frame];
        assert!(state.live && state.zeroed && state.published, "installed frame {frame} is {state:?}");
        let previous = self.fake.table.borrow_mut().insert(address, frame);
        assert!(previous.is_none(), "install over a mapped page {address:#x}");
        Ok(())
    }
}

impl ZeroFill for Fake {
    type Frame = usize;
    type Table<'t> = Table<'t>;

    fn with_table<R>(&self, f: impl FnOnce(&mut Table<'_>) -> R) -> Option<R> {
        self.work.borrow_mut().locks += 1;
        if self.no_table.get() {
            return None;
        }
        let locks = self.work.borrow().locks;
        let raced = if locks == 1 { self.mapped_before_lookup.take() } else { None };
        if let Some(page) = raced {
            let frame = self.take(true).expect("a frame for the other fault");
            self.table.borrow_mut().insert(page, frame);
        }
        if locks == 2 {
            if let Some(page) = self.race.take() {
                let frame = self.take(true).expect("a frame for the racing fault");
                self.table.borrow_mut().insert(page, frame);
            }
        }
        Some(f(&mut Table { fake: self }))
    }

    fn zeroed_frame(&self) -> Option<usize> {
        self.work.borrow_mut().zeroed_frames += 1;
        self.take(true)
    }

    fn ahead_headroom(&self) -> u64 {
        self.work.borrow_mut().headroom_reads += 1;
        self.above_low.get()
    }

    /// Like the kernel's allocator without reclaim: the first zone in order
    /// with a free frame gives it, down to that zone's minimum (0 here),
    /// which lies below its low watermark.
    fn ahead_frame(&self) -> Option<(usize, ZoneLevel)> {
        let taken = {
            let mut work = self.work.borrow_mut();
            work.ahead_frames += 1;
            work.ahead_frames
        };
        if self.ahead_limit.get().is_some_and(|limit| taken > limit) {
            return None;
        }
        let mut zones = self.zones.borrow_mut();
        if zones.is_empty() {
            return self.take(false).map(|frame| (frame, ZoneLevel { free: u64::MAX, low: 0, reserve: 0 }));
        }
        let zone = zones.iter().position(|zone| zone.free > 0)?;
        let frame = self.take(false)?;
        zones[zone].free -= 1;
        self.frame_zone.borrow_mut().insert(frame, zone);
        Some((frame, zones[zone]))
    }

    fn zero(&self, frame: usize) {
        self.work.borrow_mut().zeroes += 1;
        self.frames.borrow_mut()[frame].zeroed = true;
    }

    fn publish(&self) {
        self.work.borrow_mut().publishes += 1;
        for frame in self.frames.borrow_mut().iter_mut().filter(|frame| frame.zeroed) {
            frame.published = true;
        }
    }

    fn free(&self, frame: usize) {
        self.work.borrow_mut().frees += 1;
        let mut frames = self.frames.borrow_mut();
        assert!(frames[frame].live, "frame {frame} freed twice");
        frames[frame].live = false;
        self.pool.set(self.pool.get() + 1);
        if let Some(zone) = self.frame_zone.borrow_mut().remove(&frame) {
            self.zones.borrow_mut()[zone].free += 1;
        }
    }

    fn flush(&self, first: u64, pages: usize) {
        let mut work = self.work.borrow_mut();
        work.flushes += 1;
        work.flushed_pages += pages as u32;
        drop(work);
        let table = self.table.borrow();
        assert!((0..pages as u64).all(|index| table.contains_key(&(first + index * PAGE))), "flushed an unmapped page");
        self.runs.borrow_mut().push(pages);
    }
}

/// A VMA of `pages` pages at BASE whose faults go ahead when `ahead` is set.
struct Vma {
    end: u64,
    word: FaultAhead,
    ahead: bool,
}

impl Vma {
    fn new(pages: u64, ahead: bool) -> Self {
        Self { end: BASE + pages * PAGE, word: FaultAhead::new(), ahead }
    }

    fn region(&self) -> Region<'_> {
        Region { end: self.end, reserved: false, ahead: self.ahead.then_some(&self.word) }
    }
}

/// Touch each page of `pages` (indices into `vma`) in order, faulting where it
/// is absent: the number of faults.
fn touch(fake: &Fake, vma: &Vma, pages: impl IntoIterator<Item = u64>) -> u64 {
    let mut faults = 0;
    for index in pages {
        let address = BASE + index * PAGE + 0x123;
        assert!(address < vma.end);
        if fake.table.borrow().contains_key(&(address & !(PAGE - 1))) {
            continue;
        }
        faults += 1;
        assert_eq!(fill(fake, &vma.region(), address, true, true), Fill::Resolved);
        assert!(fake.table.borrow().contains_key(&(address & !(PAGE - 1))));
    }
    faults
}

/// The faults the window rule takes for a forward touch of `pages` pages:
/// runs of 1, 2, 4, 8, then 16, each cut at the VMA's end.
fn forward_faults(pages: u64) -> u64 {
    let (mut at, mut window, mut faults) = (0, 1, 0);
    while at < pages {
        at += window.min(pages - at);
        faults += 1;
        window = (window * 2).min(16);
    }
    faults
}

#[test]
fn a_forward_touch_takes_fewer_faults_than_pages_and_reads_zero() {
    for pages in [3u64, 15, 16, 17, 256, 1000] {
        let fake = Fake::new(1 << 20);
        let vma = Vma::new(pages, true);
        let faults = touch(&fake, &vma, 0..pages);
        assert_eq!(faults, forward_faults(pages), "{pages} pages");
        assert!(faults < pages, "{pages} pages took {faults} faults");
        assert_eq!(fake.mapped_pages(), (0..pages).map(|index| BASE + index * PAGE).collect::<Vec<_>>());
        assert!(fake.runs.borrow().iter().all(|&run| run <= 16));
        fake.assert_accounted(1 << 20);
    }
}

#[test]
fn the_anonymous_touch_row_takes_4100_faults_for_65536_pages() {
    let fake = Fake::new(1 << 17);
    let vma = Vma::new(65_536, true);
    assert_eq!(touch(&fake, &vma, 0..65_536), 4_100);
    assert_eq!(fake.runs.borrow()[..5], [1, 2, 4, 8, 16]);
    fake.assert_accounted(1 << 17);
}

#[test]
fn strided_backward_and_random_touches_take_one_fault_per_page() {
    let mut random = Vec::new();
    let mut seed = 0x2545_f491_4f6c_dd1du64;
    let mut even: Vec<u64> = (0..512).map(|index| index * 2).collect();
    while !even.is_empty() {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        random.push(even.swap_remove((seed % even.len() as u64) as usize));
    }
    let patterns: [(&str, Vec<u64>); 4] = [
        ("stride 2", (0..1024).step_by(2).collect()),
        ("stride 3", (0..1024).step_by(3).collect()),
        ("backward", (0..1024).rev().collect()),
        ("random", random),
    ];
    for (name, pattern) in patterns {
        let fake = Fake::new(1 << 20);
        let vma = Vma::new(1024, true);
        let faults = touch(&fake, &vma, pattern.iter().copied());
        assert_eq!(faults, pattern.len() as u64, "{name}");
        let mut expected: Vec<u64> = pattern.iter().map(|index| BASE + index * PAGE).collect();
        expected.sort_unstable();
        assert_eq!(fake.mapped_pages(), expected, "{name} mapped frames it did not touch");
        let work = fake.work();
        assert_eq!((work.ahead_frames, work.headroom_reads), (0, 0), "{name}");
        fake.assert_accounted(1 << 20);
    }
}

#[test]
fn the_window_doubles_on_hits_and_resets_on_a_miss() {
    let word = FaultAhead::new();
    let end = BASE + 1024 * PAGE;
    let mut page = BASE;
    let mut runs = Vec::new();
    for _ in 0..7 {
        let plan = word.plan(page, end);
        word.record(page, plan.pages, plan);
        runs.push(plan.pages);
        page += plan.pages as u64 * PAGE;
    }
    assert_eq!(runs, [1, 2, 4, 8, 16, 16, 16]);
    // A fault anywhere else is a miss: one page, and the window starts over.
    let elsewhere = page + 5 * PAGE;
    let plan = word.plan(elsewhere, end);
    assert_eq!(plan.pages, 1);
    word.record(elsewhere, plan.pages, plan);
    assert_eq!(word.plan(elsewhere + PAGE, end).pages, 2);
    // The page before the last fault is a miss too.
    assert_eq!(word.plan(elsewhere - PAGE, end).pages, 1);
    // A run is cut at the VMA's end.
    let near_end = end - 3 * PAGE;
    word.record(near_end - 8 * PAGE, 8, word.plan(near_end - 8 * PAGE, end));
    let fresh = FaultAhead::new();
    for (start, pages) in [(end - 20 * PAGE, 1), (end - 19 * PAGE, 2), (end - 17 * PAGE, 4), (end - 13 * PAGE, 8), (end - 5 * PAGE, 5)] {
        let plan = fresh.plan(start, end);
        assert_eq!(plan.pages, pages);
        fresh.record(start, plan.pages, plan);
    }
    // A fresh word is a miss even for a fault at address 0.
    assert_eq!(FaultAhead::new().plan(0, 16 * PAGE).pages, 1);
}

#[test]
fn a_run_stops_at_the_vma_end_and_at_a_present_page() {
    let fake = Fake::new(1 << 20);
    let vma = Vma::new(20, true);
    touch(&fake, &vma, 0..20);
    assert!(fake.mapped_pages().iter().all(|&page| page < vma.end));
    fake.assert_accounted(1 << 20);

    let fake = Fake::new(1 << 20);
    let vma = Vma::new(64, true);
    let present = BASE + 10 * PAGE;
    let resident = fake.take(true).unwrap();
    fake.table.borrow_mut().insert(present, resident);
    touch(&fake, &vma, 0..64);
    assert_eq!(fake.table.borrow()[&present], resident, "a run replaced a present page");
    assert_eq!(fake.mapped_pages().len(), 64);
    // The run that reached the present page stopped there and gave back the
    // frames it had taken for the pages beyond it.
    let runs = fake.runs.borrow().clone();
    assert_eq!(runs[..4], [1, 2, 4, 3], "runs {runs:?}");
    assert!(fake.work().frees > 0);
    fake.assert_accounted(1 << 20);
}

#[test]
fn ahead_frames_come_only_from_above_the_low_watermark() {
    // With no headroom, each fault maps its own page alone.
    let fake = Fake::new(1 << 20);
    fake.above_low.set(0);
    let vma = Vma::new(64, true);
    assert_eq!(touch(&fake, &vma, 0..64), 64);
    assert_eq!(fake.work().ahead_frames, 0);
    fake.assert_accounted(1 << 20);

    // Three frames of headroom: no run is longer than four pages.
    let fake = Fake::new(1 << 20);
    fake.above_low.set(3);
    let vma = Vma::new(64, true);
    touch(&fake, &vma, 0..64);
    assert!(fake.runs.borrow().iter().all(|&run| run <= 4), "{:?}", fake.runs.borrow());
    fake.assert_accounted(1 << 20);

    // An ahead allocation misses: the run stops there and the fault resolves.
    let fake = Fake::new(1 << 20);
    let vma = Vma::new(64, true);
    touch(&fake, &vma, 0..2);
    fake.ahead_limit.set(Some(fake.work().ahead_frames + 1));
    let fault = BASE + 3 * PAGE;
    assert_eq!(fill(&fake, &vma.region(), fault, true, true), Fill::Resolved);
    assert_eq!(*fake.runs.borrow().last().unwrap(), 2, "the faulting page and the one frame that was had");
    fake.assert_accounted(1 << 20);

    // The pool runs dry after the faulting page's frame: it still resolves.
    let fake = Fake::new(1 << 20);
    let vma = Vma::new(64, true);
    touch(&fake, &vma, 0..3);
    let used = fake.frames.borrow().len() as u64;
    fake.pool.set(1);
    assert_eq!(fill(&fake, &vma.region(), BASE + 3 * PAGE, true, true), Fill::Resolved);
    assert_eq!(*fake.runs.borrow().last().unwrap(), 1);
    fake.assert_accounted(used + 1);
}

#[test]
fn no_ahead_frame_is_kept_from_a_zone_below_its_low_watermark() {
    // The first zone in the allocator's order is below its low watermark
    // (but above its minimum); the second has plenty. The sum over zones
    // leaves headroom, yet each frame the first zone gives goes back and
    // the run stops: the run keeps a frame only while its zone stays at
    // or above low plus reserve (`keeps`).
    let fake = Fake::new(1 << 20);
    fake.zones.replace(vec![ZoneLevel { free: 200, low: 250, reserve: 0 }, ZoneLevel { free: 100_000, low: 250, reserve: 0 }]);
    let vma = Vma::new(64, true);
    touch(&fake, &vma, 0..64);
    assert!(fake.runs.borrow().iter().all(|&run| run == 1), "runs {:?}", fake.runs.borrow());
    assert_eq!(fake.zones.borrow()[0].free, 200, "a frame below the first zone's low watermark was kept");
    fake.assert_accounted(1 << 20);

    // A zone that the take leaves at its low watermark plus its fallback
    // reserve gives its frame; one more would go under.
    let fake = Fake::new(1 << 20);
    let vma = Vma::new(64, true);
    // Runs of 1 and 2 pages; the fault on page 3 plans 4, so 3 ahead frames.
    touch(&fake, &vma, 0..3);
    fake.zones.replace(vec![ZoneLevel { free: 253, low: 250, reserve: 1 }]);
    assert_eq!(fill(&fake, &vma.region(), BASE + 3 * PAGE, true, true), Fill::Resolved);
    assert_eq!(*fake.runs.borrow().last().unwrap(), 3, "two ahead frames down to low + reserve");
    assert_eq!(fake.zones.borrow()[0].free, 251);
    fake.assert_accounted(1 << 20);
}

#[test]
fn ahead_frames_never_cost_the_faulting_page_its_table() {
    // The faulting page needs a page-table frame. The ahead frames took the
    // last free ones before the install section, so the first install
    // fails. Main, with no ahead frames, would have mapped the page; so
    // must this fault, by giving the ahead frames back and installing once
    // more.
    let fake = Fake::new(1 << 20);
    let vma = Vma::new(64, true);
    touch(&fake, &vma, 0..1);
    // One live frame (page 0) and two free: the faulting page's frame and
    // its table's, as main needs. The hit plans two pages, so one ahead
    // frame takes the table's.
    fake.pool.set(2);
    let total = 3;
    fake.table_frame_at.set(Some(BASE + PAGE));
    assert_eq!(fill(&fake, &vma.region(), BASE + PAGE, true, true), Fill::Resolved);
    assert!(fake.table.borrow().contains_key(&(BASE + PAGE)), "the faulting page was not mapped");
    assert_eq!(fake.table_frames.get(), 1);
    fake.assert_accounted(total);
}

#[test]
fn the_faulting_pages_failures_are_unchanged() {
    // Each case runs on a hit, so ahead frames are in play.
    let hit = |setup: &dyn Fn(&Fake)| {
        let fake = Fake::new(1 << 20);
        let vma = Vma::new(64, true);
        touch(&fake, &vma, 0..1);
        let before = fake.mapped_pages();
        fake.reset_work();
        setup(&fake);
        let total = fake.frames.borrow().iter().filter(|frame| frame.live).count() as u64 + fake.pool.get();
        let outcome = fill(&fake, &vma.region(), BASE + PAGE, true, true);
        (fake, vma, outcome, before, total)
    };

    // No frame for the faulting page: out of memory, and no ahead frame is tried.
    let (fake, _, outcome, before, total) = hit(&|fake| fake.pool.set(0));
    assert_eq!(outcome, Fill::OutOfMemory);
    assert_eq!(fake.mapped_pages(), before);
    assert_eq!((fake.work().headroom_reads, fake.work().ahead_frames), (0, 0));
    fake.assert_accounted(total);

    // No table frame for the faulting page: out of memory, each frame back in the pool.
    let (fake, _, outcome, before, total) = hit(&|fake| fake.fail_install.set(Some(BASE + PAGE)));
    assert_eq!(outcome, Fill::OutOfMemory);
    assert_eq!(fake.mapped_pages(), before);
    fake.assert_accounted(total);

    // Another fault mapped the page first: the access runs again, frames back.
    let (fake, _, outcome, before, total) = hit(&|fake| fake.race.set(Some(BASE + PAGE)));
    assert_eq!(outcome, Fill::Resolved);
    assert_eq!(fake.mapped_pages().len(), before.len() + 1);
    fake.assert_accounted(total);

    // No table at the install: not this fault's, frames back.
    let fake = Fake::new(1 << 20);
    let vma = Vma::new(64, true);
    touch(&fake, &vma, 0..1);
    fake.no_table.set(true);
    assert_eq!(fill(&fake, &vma.region(), BASE + PAGE, true, true), Fill::NotFile);
    fake.no_table.set(false);
    fake.assert_accounted(1 << 20);

    // A table frame runs out for an ahead page: the run stops before it.
    let (fake, _, outcome, _, total) = hit(&|fake| fake.fail_install.set(Some(BASE + 2 * PAGE)));
    assert_eq!(outcome, Fill::Resolved);
    assert!(!fake.table.borrow().contains_key(&(BASE + 2 * PAGE)));
    fake.assert_accounted(total);

    // A forbidden access, a present page, a reserved VMA.
    let fake = Fake::new(16);
    let vma = Vma::new(64, true);
    assert_eq!(fill(&fake, &vma.region(), BASE, false, true), Fill::Denied);
    touch(&fake, &vma, 0..1);
    assert_eq!(fill(&fake, &vma.region(), BASE, true, false), Fill::NotFile);
    let reserved = Region { end: vma.end, reserved: true, ahead: Some(&vma.word) };
    assert_eq!(fill(&fake, &reserved, BASE + 5 * PAGE, true, true), Fill::Resolved);
    assert!(!fake.table.borrow().contains_key(&(BASE + 5 * PAGE)), "a reserved page waits for its mmap");
}

#[test]
fn a_fault_on_a_page_mapped_after_it_was_taken_runs_again() {
    // Thread A's fault on page 0 runs ahead over page 1 after thread B's
    // access to page 1 faulted on its absent entry and before B's first lock
    // section. B's access must run again (and find the page), not fall
    // through to a signal or a kernel copy's EFAULT.
    let fake = Fake::new(1 << 20);
    let vma = Vma::new(64, true);
    fake.mapped_before_lookup.set(Some(BASE + PAGE));
    fake.reset_work();
    assert_eq!(fill(&fake, &vma.region(), BASE + PAGE + 8, true, true), Fill::Resolved);
    assert_eq!((fake.work().zeroed_frames, fake.work().installs), (0, 0), "the other fault's page was kept");
    fake.assert_accounted(1 << 20);

    // The same race in a VMA whose mmap is still installing it, and in one
    // that does not go ahead (two threads on one page).
    let reserved = Region { end: vma.end, reserved: true, ahead: Some(&vma.word) };
    fake.mapped_before_lookup.set(Some(BASE + 2 * PAGE));
    assert_eq!(fill(&fake, &reserved, BASE + 2 * PAGE, true, true), Fill::Resolved);
    let plain = Vma::new(64, false);
    fake.mapped_before_lookup.set(Some(BASE + 3 * PAGE));
    assert_eq!(fill(&fake, &plain.region(), BASE + 3 * PAGE, true, true), Fill::Resolved);

    // A fault taken on a present entry (a copy-on-write write, a stale
    // translation) is not the zero-fill's: it goes on to those handlers.
    assert_eq!(fill(&fake, &vma.region(), BASE + PAGE, true, false), Fill::NotFile);
    fake.assert_accounted(1 << 20);
}

#[test]
fn only_private_anonymous_writable_non_executable_non_stack_vmas_go_ahead() {
    let private = MAP_PRIVATE | MAP_ANONYMOUS;
    let rw = PROT_READ | PROT_WRITE;
    assert!(goes_ahead(private, rw, false));
    for (name, flags, prot, shm) in [
        // A page mapped ahead of a data fault would be published executable
        // with no instruction-cache maintenance for its recycled frame.
        ("executable (PROT_EXEC)", private, rw | PROT_EXEC, false),
        ("shared anonymous", MAP_SHARED | MAP_ANONYMOUS, rw, false),
        ("private file", MAP_PRIVATE, rw, false),
        ("read-only", private, PROT_READ, false),
        ("guard (PROT_NONE)", private, 0, false),
        ("MAP_STACK", private | MAP_STACK, rw, false),
        ("MAP_GROWSDOWN", private | MAP_GROWSDOWN, rw, false),
        ("shared-memory object", private, rw, true),
    ] {
        assert!(!goes_ahead(flags, prot, shm), "{name}");
    }

    // A VMA whose mmap is still installing its pages plans no run, even with
    // a word that would hit: its absent page waits, its present page is not
    // this fault's.
    let fake = Fake::new(1 << 20);
    let vma = Vma::new(64, true);
    touch(&fake, &vma, 0..1);
    let reserved = Region { end: vma.end, reserved: true, ahead: Some(&vma.word) };
    fake.reset_work();
    assert_eq!(fill(&fake, &reserved, BASE + PAGE, true, true), Fill::Resolved);
    assert_eq!(fill(&fake, &reserved, BASE, true, false), Fill::NotFile);
    assert_eq!(fake.mapped_pages(), [BASE]);
    assert_eq!((fake.work().zeroed_frames, fake.work().headroom_reads), (0, 0));

    // A VMA that does not go ahead keeps one page per fault on a forward touch.
    let fake = Fake::new(1 << 20);
    let vma = Vma::new(64, false);
    assert_eq!(touch(&fake, &vma, 0..64), 64);
    assert_eq!(fake.work().ahead_frames, 0);
    fake.assert_accounted(1 << 20);
}

#[test]
fn headroom_counts_frames_above_each_zones_low_watermark_and_reserve() {
    let zone = |free, low, reserve| ZoneLevel { free, low, reserve };
    assert_eq!(headroom([zone(1000, 250, 0), zone(600, 100, 250)]), 750 + 250);
    assert_eq!(headroom([zone(200, 250, 0), zone(300, 100, 250)]), 0);
    assert_eq!(headroom([zone(251, 250, 0)]), 1);
    assert_eq!(headroom([zone(u64::MAX, 0, 0), zone(u64::MAX, 0, 0)]), u64::MAX);
}

/// The work a single-page fault does on main (`anon_map::handle_fault` at
/// 3d73f40a1): the first section's lock and presence walk, one zeroed frame,
/// the install section's lock, `install_absent`'s walk and one install, and
/// one flush of one page.
const MAIN_SINGLE_PAGE: Work = Work {
    locks: 2,
    walks: 2,
    installs: 1,
    zeroed_frames: 1,
    headroom_reads: 0,
    ahead_frames: 0,
    zeroes: 0,
    publishes: 0,
    frees: 0,
    flushes: 1,
    flushed_pages: 1,
};

#[test]
fn a_single_page_fault_does_mains_work() {
    for ahead in [true, false] {
        let fake = Fake::new(1 << 20);
        let vma = Vma::new(64, ahead);
        for (index, page) in [7u64, 30, 2, 50].into_iter().enumerate() {
            fake.reset_work();
            assert_eq!(fill(&fake, &vma.region(), BASE + page * PAGE, true, true), Fill::Resolved);
            assert_eq!(fake.work(), MAIN_SINGLE_PAGE, "fault {index}, ahead {ahead}");
        }
    }
    report_single_page_instructions();
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn report_single_page_instructions() {
    extern "C" {
        fn proc_pid_rusage(pid: i32, flavor: i32, buffer: *mut u64) -> i32;
        fn getpid() -> i32;
    }
    fn instructions() -> u64 {
        // struct rusage_info_v4: a 16-byte UUID, then 64-bit fields;
        // ri_instructions is word 31.
        let mut info = [0u64; 64];
        assert_eq!(unsafe { proc_pid_rusage(getpid(), 4, info.as_mut_ptr()) }, 0);
        info[31]
    }
    // What a miss adds to main's single-page fault: reading the VMA's word
    // to plan the run, and writing it after the install. Measured against
    // the same loop without the word, best of seven runs of a million.
    const MISSES: u64 = 1_000_000;
    let end = BASE + MISSES * 4 * PAGE;
    let run = |with_word: bool| {
        let word = FaultAhead::new();
        let start = instructions();
        for index in 0..MISSES {
            let page = std::hint::black_box(BASE + index * 2 * PAGE);
            if with_word {
                let plan = word.plan(page, end);
                word.record(page, plan.pages, plan);
                std::hint::black_box(plan.pages);
            } else {
                std::hint::black_box(1usize);
            }
        }
        instructions() - start
    };
    let best = |with_word: bool| (0..7).map(|_| run(with_word)).min().unwrap();
    let added = best(true).saturating_sub(best(false)) as f64 / MISSES as f64;
    println!("a miss adds {added:.1} instructions to a single-page fault (the fault-ahead word's plan and record)");
}

#[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
fn report_single_page_instructions() {
    println!("single-page instruction count: needs an Apple Silicon host's instruction counter; not run");
}
