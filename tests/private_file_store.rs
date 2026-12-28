//! Stores into a private writable file mapping (phase 3 gap plan section 19,
//! DEV-209(2)), driven through the absent-page sequence the kernel runs
//! (`kernel/src/memory/private_store.rs`, called by
//! `file_map::resolve_file_page`) with a page table that counts each fault,
//! install, copy and break-before-make, and models the CPU: an access to an
//! absent page faults into that sequence, and a store through a read-only
//! copy-on-write entry faults into the copy-on-write break
//! (`resolve_cow_write`), which copies and replaces a valid entry.
#[path = "../kernel/src/memory/private_store.rs"]
mod private_store;
/// The order in which that fault takes its frames, run below over a memory of
/// a few frames.
#[path = "../kernel/src/memory/fault_frames.rs"]
mod fault_frames;

use fault_frames::{gather, CachePageState, FaultFrames};
use private_store::{copies_at_once, map_absent, AbsentTable};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

const PAGE: u64 = 4096;
const BASE: u64 = 0x40_0000_0000;
/// Fault-around's window (`AROUND_PAGES`), aligned by address.
const AROUND: u64 = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Entry {
    frame: usize,
    writable: bool,
    cow: bool,
}

#[derive(Clone, Debug)]
struct Frame {
    /// The file page this cache frame holds, empty for a private frame.
    cache_index: Option<u64>,
    live: bool,
    /// Each frame holds one byte per page offset we look at: offset 0.
    byte: u8,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Work {
    faults: u32,
    /// Valid entries replaced (break-before-make, each with an invalidation).
    breaks: u32,
    copies: u32,
    resident_installs: u32,
    around_installs: u32,
    given_back: u32,
}

/// One private or shared file mapping of `pages` pages at `BASE`, each page
/// resident in the cache (`Space::new` makes one cache frame per page).
struct Space {
    shared: bool,
    writable: bool,
    pages: u64,
    frames: Vec<Frame>,
    table: BTreeMap<u64, Entry>,
    work: Work,
    /// `copy_resident` finds no frame.
    no_copy_frame: bool,
    /// The table refuses an install at this page.
    refuse: Option<u64>,
}

impl Space {
    fn new(pages: u64, shared: bool, writable: bool) -> Self {
        let frames = (0..pages)
            .map(|index| Frame { cache_index: Some(index), live: true, byte: 0x40 + index as u8 })
            .collect();
        Self { shared, writable, pages, frames, table: BTreeMap::new(), work: Work::default(),
               no_copy_frame: false, refuse: None }
    }

    fn cache_frame(&self, page: u64) -> usize {
        ((page - BASE) / PAGE) as usize
    }

    fn private_frame(&mut self, byte: u8) -> usize {
        self.frames.push(Frame { cache_index: None, live: true, byte });
        self.frames.len() - 1
    }

    /// The access at `address` faults: the absent-page sequence, or the
    /// copy-on-write break for a store through a read-only entry.
    fn fault(&mut self, address: u64, store: bool) -> bool {
        self.work.faults += 1;
        let page = address & !(PAGE - 1);
        if let Some(entry) = self.table.get(&page).copied() {
            assert!(store && entry.cow && !entry.writable, "a fault on {page:#x} that the entry allows");
            let byte = self.frames[entry.frame].byte;
            let copy = self.private_frame(byte);
            self.work.copies += 1;
            self.work.breaks += 1;
            self.table.insert(page, Entry { frame: copy, writable: true, cow: false });
            return true;
        }
        let copy_now = copies_at_once(self.shared, self.writable, store);
        map_absent(&mut Fault { space: self, page }, copy_now)
    }

    fn load(&mut self, address: u64) -> u8 {
        for _ in 0..4 {
            if let Some(entry) = self.table.get(&(address & !(PAGE - 1))) {
                return self.frames[entry.frame].byte;
            }
            assert!(self.fault(address, false), "load at {address:#x} failed");
        }
        panic!("load at {address:#x} never completed");
    }

    fn store(&mut self, address: u64, byte: u8) -> bool {
        for _ in 0..4 {
            if let Some(entry) = self.table.get(&(address & !(PAGE - 1))) {
                if entry.writable {
                    let frame = entry.frame;
                    self.frames[frame].byte = byte;
                    return true;
                }
            }
            if !self.fault(address, true) {
                return false;
            }
        }
        panic!("store at {address:#x} never completed");
    }

    /// No private mapping's entry maps a cache frame writable, and each
    /// cache frame still holds its file bytes.
    fn assert_cache_untouched(&self) {
        for (page, entry) in &self.table {
            if self.frames[entry.frame].cache_index.is_some() && !self.shared {
                assert!(!entry.writable, "{page:#x} maps a cache frame writable in a private mapping");
            }
        }
        for frame in &self.frames {
            if let Some(index) = frame.cache_index {
                assert_eq!(frame.byte, 0x40 + index as u8, "cache page {index} changed");
            }
        }
    }

    fn live_private_frames(&self) -> usize {
        let mapped: Vec<usize> = self.table.values().map(|entry| entry.frame).collect();
        self.frames
            .iter()
            .enumerate()
            .filter(|(at, frame)| frame.cache_index.is_none() && frame.live && !mapped.contains(at))
            .count()
    }
}

/// One fault's view of the space, as `resolve_file_page` gives it.
struct Fault<'a> {
    space: &'a mut Space,
    page: u64,
}

impl AbsentTable for Fault<'_> {
    type Frame = usize;

    fn install_resident(&mut self) -> bool {
        if self.space.refuse == Some(self.page) {
            return false;
        }
        let space = &mut *self.space;
        let frame = space.cache_frame(self.page);
        let writable = space.shared && space.writable;
        let cow = !space.shared && space.writable;
        assert!(space.table.insert(self.page, Entry { frame, writable, cow }).is_none());
        space.work.resident_installs += 1;
        true
    }

    fn around(&mut self) {
        let space = &mut *self.space;
        if space.shared && space.writable {
            return;
        }
        let span = AROUND * PAGE;
        let first = (self.page - self.page % span).max(BASE);
        let last = (first + span).min(BASE + space.pages * PAGE);
        let mut at = first;
        while at < last {
            if at != self.page && !space.table.contains_key(&at) {
                let frame = space.cache_frame(at);
                let cow = !space.shared && space.writable;
                space.table.insert(at, Entry { frame, writable: false, cow });
                space.work.around_installs += 1;
            }
            at += PAGE;
        }
    }

    fn copy_resident(&mut self) -> Option<usize> {
        if self.space.no_copy_frame {
            return None;
        }
        let byte = self.space.frames[self.space.cache_frame(self.page)].byte;
        self.space.work.copies += 1;
        Some(self.space.private_frame(byte))
    }

    fn install_copy(&mut self, copy: usize) -> bool {
        if self.space.refuse == Some(self.page) {
            return false;
        }
        assert!(self.space.frames[copy].cache_index.is_none(), "install_copy got a cache frame");
        assert!(self.space.table.insert(self.page, Entry { frame: copy, writable: true, cow: false }).is_none());
        true
    }

    fn give_back(&mut self, copy: usize) {
        self.space.frames[copy].live = false;
        self.space.work.given_back += 1;
    }
}

/// A relocation pass: a store to each page in address order, as ld-breenix
/// writes librustc_driver's 1,351 relocated pages per rustc start.
#[test]
fn forward_stores_copy_each_page_at_its_own_fault() {
    let pages = 64;
    let mut space = Space::new(pages, false, true);
    for page in 0..pages {
        assert!(space.store(BASE + page * PAGE + 8, 0xA0 + page as u8));
    }
    // Main: 4 file faults (one per 16-page window) map the cache read-only
    // with 60 neighbours, then 64 copy-on-write faults each break a valid
    // entry: 68 faults and 64 breaks.
    assert_eq!(
        space.work,
        Work { faults: 64, breaks: 0, copies: 64, resident_installs: 0, around_installs: 0, given_back: 0 }
    );
    for page in 0..pages {
        let entry = space.table[&(BASE + page * PAGE)];
        assert!(entry.writable && !entry.cow);
        assert_eq!(space.frames[entry.frame].byte, 0xA0 + page as u8);
    }
    space.assert_cache_untouched();
    assert_eq!(space.live_private_frames(), 0, "a copy was left unmapped");
}

#[test]
fn only_a_store_to_a_private_writable_mapping_copies_at_once() {
    for shared in [false, true] {
        for writable in [false, true] {
            for store in [false, true] {
                assert_eq!(
                    copies_at_once(shared, writable, store),
                    !shared && writable && store,
                    "shared {shared}, writable {writable}, store {store}"
                );
            }
        }
    }
}

/// Loads keep fault-around: one fault maps the window read-only, and a later
/// store to one of its pages breaks that entry once.
#[test]
fn a_load_maps_read_only_neighbours_and_a_later_store_breaks_one() {
    let mut space = Space::new(32, false, true);
    assert_eq!(space.load(BASE + 3 * PAGE), 0x43);
    assert_eq!(
        space.work,
        Work { faults: 1, breaks: 0, copies: 0, resident_installs: 1, around_installs: 15, given_back: 0 }
    );
    assert!(space.store(BASE + 5 * PAGE, 0x99));
    assert_eq!(space.work.faults, 2);
    assert_eq!(space.work.breaks, 1);
    assert_eq!(space.work.copies, 1);
    assert_eq!(space.load(BASE + 5 * PAGE), 0x99);
    assert_eq!(space.load(BASE + 6 * PAGE), 0x46, "a neighbour lost its file byte");
    space.assert_cache_untouched();
}

/// A shared writable mapping stores into the cache page and takes no copy.
#[test]
fn a_shared_store_maps_the_cache_page() {
    let mut space = Space::new(16, true, true);
    assert!(space.store(BASE + 2 * PAGE, 0x55));
    assert_eq!(space.work.copies, 0);
    assert_eq!(space.work.faults, 1);
    assert_eq!(space.frames[2].byte, 0x55);
}

/// With no frame for the copy, the store maps the cache page read-only as
/// before, and the copy-on-write fault copies.
#[test]
fn without_a_frame_for_the_copy_the_store_takes_the_read_only_path() {
    let mut space = Space::new(16, false, true);
    space.no_copy_frame = true;
    assert!(space.store(BASE + 4 * PAGE, 0x77));
    assert_eq!(
        space.work,
        Work { faults: 2, breaks: 1, copies: 1, resident_installs: 1, around_installs: 15, given_back: 0 }
    );
    space.assert_cache_untouched();
}

/// A refused install fails the fault and leaves no frame behind.
#[test]
fn a_refused_install_fails_the_fault_and_keeps_no_copy() {
    let mut space = Space::new(16, false, true);
    space.refuse = Some(BASE + 7 * PAGE);
    assert!(!space.store(BASE + 7 * PAGE, 0x11));
    assert!(!space.table.contains_key(&(BASE + 7 * PAGE)));
    assert_eq!(space.live_private_frames(), 0, "a copy leaked");
    space.assert_cache_untouched();
}

/// What a file's cache has for the one page that the tests of `gather` fault on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Cached {
    PastEof,
    Absent,
    Hole,
    Resident,
}

/// A few frames, and one file page that can be the only one reclaim may take.
struct Memory {
    free: u32,
    page: Cached,
    /// The pages a fill reads at once, that one among them (`fault_cluster`).
    cluster: u32,
    /// A binding that is not a running image's covers the pages, so reclaim
    /// takes none of them (`MapInner::kept`).
    bound: bool,
    /// References to the page from faults and from page tables.
    held: u32,
    mapped: u32,
    locked: bool,
    hole_claimed: bool,
    fills: u32,
    /// Set when a refusal comes just as a write takes the last frame for the Hole.
    write_at_refusal: bool,
    /// Set when the allocator has the Hole's frame and refuses its tree node,
    /// just as a cut of the file leaves the cache a spare one.
    node_at_refusal: bool,
}

type Shared = Rc<RefCell<Memory>>;

fn memory(free: u32, page: Cached) -> Shared {
    Rc::new(RefCell::new(Memory {
        free, page, cluster: 1, bound: false, held: 0, mapped: 0, locked: false, hole_claimed: false, fills: 0,
        write_at_refusal: false, node_at_refusal: false,
    }))
}

impl Memory {
    /// A frame from the free ones, or from the cache page if reclaim may have it.
    fn allocate(&mut self) -> bool {
        assert!(!self.locked, "a frame was asked for under the cache's lock");
        if self.free > 0 {
            self.free -= 1;
            return true;
        }
        let taken = self.page == Cached::Resident && !self.bound && self.held == 0 && self.mapped == 0;
        if taken {
            self.page = Cached::Absent;
        }
        taken
    }

    /// `fill_for_fault`: frames for the whole cluster before a page is read,
    /// or, when they are refused, for the faulting page alone.
    fn fill(&mut self) -> bool {
        if self.free >= self.cluster {
            self.free -= self.cluster;
        } else if !self.allocate() {
            return false;
        }
        self.page = Cached::Resident;
        self.fills += 1;
        true
    }
}

struct CacheLock(Shared);

impl Drop for CacheLock {
    fn drop(&mut self) {
        self.0.borrow_mut().locked = false;
    }
}

#[derive(Debug, PartialEq, Eq)]
enum End {
    Again,
    Fill,
    Bus,
    OutOfMemory,
}

/// How a fault ended: with its page mapped, or as `gather` said.
#[derive(Debug, PartialEq, Eq)]
enum Faulted {
    Mapped { copy: bool },
    Ended(End),
}

/// One process's fault. `tables` outlives it, as page tables do.
struct Taking<'a> {
    memory: Shared,
    tables: &'a mut bool,
    held: bool,
    claimed: bool,
    blank: bool,
    copy: bool,
    /// Runs once this fault has taken a Hole's frame, before it has the lock again.
    with_blank: Option<&'a mut dyn FnMut()>,
}

impl Drop for Taking<'_> {
    fn drop(&mut self) {
        let mut memory = self.memory.borrow_mut();
        memory.free += u32::from(self.blank) + u32::from(self.copy);
        memory.held -= u32::from(self.held);
        if self.claimed {
            memory.hole_claimed = false;
        }
    }
}

impl FaultFrames for Taking<'_> {
    type Cache = CacheLock;
    type End = End;

    fn lock_cache(&mut self) -> Option<CacheLock> {
        assert!(!std::mem::replace(&mut self.memory.borrow_mut().locked, true));
        Some(CacheLock(self.memory.clone()))
    }

    fn look(&mut self, _: &mut CacheLock) -> CachePageState<End> {
        match self.memory.borrow().page {
            Cached::PastEof => CachePageState::End(End::Bus),
            Cached::Absent => CachePageState::Absent,
            Cached::Hole => CachePageState::Hole,
            Cached::Resident => CachePageState::Resident,
        }
    }

    fn has_tables(&mut self) -> bool {
        *self.tables
    }

    fn has_blank(&self) -> bool {
        self.blank
    }

    fn leave_fill(&mut self, _: &CacheLock) -> End {
        End::Fill
    }

    fn hold(&mut self, _: &CacheLock) {
        if !std::mem::replace(&mut self.held, true) {
            self.memory.borrow_mut().held += 1;
        }
    }

    fn claim_hole(&mut self, _: &CacheLock) -> bool {
        if !self.claimed {
            self.claimed = !std::mem::replace(&mut self.memory.borrow_mut().hole_claimed, true);
        }
        self.claimed
    }

    fn take_tables(&mut self) -> bool {
        *self.tables = self.memory.borrow_mut().allocate();
        *self.tables
    }

    fn take_blank(&mut self) -> bool {
        self.blank = self.memory.borrow_mut().allocate();
        if !self.blank && self.memory.borrow().write_at_refusal {
            self.memory.borrow_mut().page = Cached::Resident;
        }
        if let Some(other) = self.with_blank.take().filter(|_| self.blank) {
            other();
        }
        self.blank && !std::mem::take(&mut self.memory.borrow_mut().node_at_refusal)
    }

    fn take_copy(&mut self) {
        self.copy = self.memory.borrow_mut().allocate();
    }

    fn again(&self) -> End {
        End::Again
    }

    fn out_of_memory(&self) -> End {
        End::OutOfMemory
    }
}

/// One fault, as `resolve_file_page` and then `mapping_fault` run it: `gather`,
/// then the mapping under the lock, or the fill with no lock and no frame.
fn fault_once<'a>(memory: &Shared, tables: &'a mut bool, store: bool, with_blank: Option<&'a mut dyn FnMut()>) -> Faulted {
    let mut taking =
        Taking { memory: memory.clone(), tables, held: false, claimed: false, blank: false, copy: false, with_blank };
    let end = match gather(&mut taking, store) {
        Ok(_lock) => {
            let mut memory = memory.borrow_mut();
            if memory.page == Cached::Hole {
                assert!(std::mem::take(&mut taking.blank), "a Hole was mapped without a frame");
                memory.page = Cached::Resident;
            }
            assert_eq!(memory.page, Cached::Resident);
            let copy = std::mem::take(&mut taking.copy);
            memory.mapped += u32::from(!copy);
            return Faulted::Mapped { copy };
        }
        Err(end) => end,
    };
    drop(taking);
    if end == End::Fill {
        if !memory.borrow_mut().fill() {
            return Faulted::Ended(End::OutOfMemory);
        }
    }
    Faulted::Ended(end)
}

/// The access runs again after each fault that lets it, at most 8 times.
fn fault_until_mapped(memory: &Shared, tables: &mut bool, store: bool) -> Faulted {
    for _ in 0..8 {
        match fault_once(memory, tables, store, None) {
            Faulted::Ended(End::Again | End::Fill) => {}
            done => return done,
        }
    }
    panic!("the access faulted 8 times, with {} fills of its page", memory.borrow().fills);
}

/// The page table takes the last free frame, and the store's own cache page is
/// all that reclaim could still take. Taken for the copy, it would be filled
/// and taken again at each try. The store maps it read-only instead.
#[test]
fn a_store_does_not_lose_its_page_to_its_own_copy() {
    for (free, page, fills) in [(1, Cached::Resident, 0), (2, Cached::Absent, 1)] {
        let memory = memory(free, page);
        assert_eq!(fault_until_mapped(&memory, &mut false, true), Faulted::Mapped { copy: false });
        let memory = memory.borrow();
        assert_eq!((memory.fills, memory.free, memory.held, memory.mapped), (fills, 0, 0, 1));
    }
    // The same with the tables there already, and with a frame for the copy.
    let short = memory(0, Cached::Resident);
    assert_eq!(fault_until_mapped(&short, &mut true, true), Faulted::Mapped { copy: false });
    let enough = memory(2, Cached::Resident);
    assert_eq!(fault_until_mapped(&enough, &mut false, true), Faulted::Mapped { copy: true });
    assert_eq!((enough.borrow().free, enough.borrow().held), (0, 0));
}

/// A load faults on the first of two absent pages, with no page table for it
/// and frames for the table and one page. Reclaim takes no page of the
/// mapping, so the fill must not have the table's frame for the second page.
#[test]
fn a_fill_leaves_the_frame_for_the_page_table() {
    for (free, left) in [(2, 0), (3, 0), (4, 1)] {
        let memory = memory(free, Cached::Absent);
        (memory.borrow_mut().cluster, memory.borrow_mut().bound) = (2, true);
        assert_eq!(fault_until_mapped(&memory, &mut false, false), Faulted::Mapped { copy: false }, "{free} frames");
        assert_eq!((memory.borrow().fills, memory.borrow().free), (1, left));
    }
    // One frame is too few for the two, and no page is read for nothing.
    let short = memory(1, Cached::Absent);
    assert_eq!(fault_until_mapped(&short, &mut false, false), Faulted::Ended(End::OutOfMemory));
    assert_eq!(short.borrow().fills, 0);
}

/// Two processes fault on one Hole with one frame left. The second faults
/// while the first has the frame and not yet the lock: it tries again, and
/// then maps the page the first one made resident.
#[test]
fn the_last_frame_serves_each_fault_on_one_hole() {
    let memory = memory(1, Cached::Hole);
    let mut second = None;
    let mut other = || second = Some(fault_once(&memory, &mut true, false, None));
    assert_eq!(fault_once(&memory, &mut true, false, Some(&mut other)), Faulted::Mapped { copy: false });
    assert_eq!(second, Some(Faulted::Ended(End::Again)));
    assert_eq!(fault_once(&memory, &mut true, false, None), Faulted::Mapped { copy: false });
    assert_eq!((memory.borrow().free, memory.borrow().mapped), (0, 2));
}

/// A refusal ends a fault only while its page is still a Hole that it cannot fill.
#[test]
fn a_fault_without_a_frame_for_a_hole_looks_at_the_cache_again() {
    let written = memory(0, Cached::Hole);
    written.borrow_mut().write_at_refusal = true;
    assert_eq!(fault_once(&written, &mut true, false, None), Faulted::Mapped { copy: false });
    let cut = memory(1, Cached::Hole);
    cut.borrow_mut().node_at_refusal = true;
    assert_eq!(fault_once(&cut, &mut true, true, None), Faulted::Mapped { copy: false });
    let empty = memory(0, Cached::Hole);
    assert_eq!(fault_once(&empty, &mut true, false, None), Faulted::Ended(End::OutOfMemory));
    assert!(!empty.borrow().hole_claimed, "the Hole stayed claimed");
}

/// An access past EOF is SIGBUS with no frame free, and takes none when there are some.
#[test]
fn an_access_past_eof_takes_no_frame() {
    for free in [0, 4] {
        let memory = memory(free, Cached::PastEof);
        let mut tables = false;
        assert_eq!(fault_once(&memory, &mut tables, true, None), Faulted::Ended(End::Bus));
        assert!(!tables, "the access made page tables");
        assert_eq!(memory.borrow().free, free);
    }
}

/// The text of `fn name` in `text`, up to the next top-level item, with its
/// whitespace removed so a reflow does not move the match.
fn compact_function(text: &str, name: &str) -> String {
    let start = text.find(&format!("fn {name}(")).unwrap_or_else(|| panic!("fn {name} not found"));
    let rest = &text[start..];
    let end = rest[1..].find("\n}\n").map_or(rest.len(), |at| at + 3);
    rest[..end].chars().filter(|c| !c.is_whitespace()).collect()
}

/// The tests above drive `map_absent` with the decision this model makes,
/// so they cannot see the kernel's own call. `resolve_file_page` must decide
/// both the copy's spare frame and `map_absent`'s `copy_now` through
/// `copies_at_once`, from the faulting access and the mapping: a call site
/// that forced either one off would map the cache page read-only and break
/// it at the store's second fault, main's sequence, with this file's model
/// still green.
#[test]
fn the_kernel_fault_decides_the_copy_from_the_access_and_the_mapping() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("kernel/src/memory/file_map.rs");
    let file_map = std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
    let resolve = compact_function(&file_map, "resolve_file_page");
    let needs = [
        // The spare frame, which `gather` takes for exactly a store to a
        // private writable mapping.
        "letcopy=super::private_store::copies_at_once(vma.flags.contains(MmapFlags::SHARED),\
         vma.prot.contains(Protection::WRITE),access==Access::Write,);",
        "super::fault_frames::gather(&mutframes,copy)",
        "mutblank,spare,..}=frames;",
        // Under the map lock, the binding's own record and the access.
        "letprot=rec.prot;letshared=rec.shared;",
        "letwritable=prot.contains(Protection::WRITE);letstore=access==Access::Write;",
        "spare,};",
        "ifsuper::private_store::map_absent(&mutfault,super::private_store::copies_at_once(shared,writable,store))",
    ];
    for need in needs {
        assert!(resolve.contains(need), "resolve_file_page lacks `{need}`");
    }
    assert_eq!(resolve.matches("map_absent(").count(), 1, "resolve_file_page calls map_absent more than once");
    for name in ["shared", "writable", "store", "copy", "prot"] {
        assert_eq!(resolve.matches(&format!("let{name}=")).count(), 1, "resolve_file_page binds `{name}` again");
        assert!(!resolve.contains(&format!("letmut{name}=")), "resolve_file_page makes `{name}` mutable");
    }
    // The copy `map_absent` asks for is that spare frame.
    let table_at = file_map
        .find("impl super::private_store::AbsentTable for FileFault")
        .expect("FileFault implements AbsentTable");
    let copy = compact_function(&file_map[table_at..], "copy_resident");
    assert!(copy.contains("letcopy=self.spare.0.take()?;"), "copy_resident does not take the spare frame");
    let take = compact_function(&file_map, "take_copy");
    assert!(take.contains("self.spare=SpareFrame(super::anon_map::user_frame());"), "take_copy takes no spare frame");
}

/// What `FileFrames` must do for the tests above to hold in the kernel: each
/// frame comes from `gather`, which `resolve_file_page` calls once, and the
/// held page is a reference that reclaim's `Isolated::free` counts.
#[test]
fn the_kernel_fault_takes_its_frames_through_gather() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("kernel/src/memory/file_map.rs");
    let file_map = std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
    let resolve = compact_function(&file_map, "resolve_file_page");
    assert_eq!(resolve.matches("super::fault_frames::gather(&mutframes,copy)").count(), 1, "resolve_file_page does not call gather once");
    for other in ["try_lock()", ".lock()", "allocate()", "user_frame", "prepare_user_range"] {
        assert!(!resolve.contains(other), "resolve_file_page has `{other}` beside gather");
    }
    let filled = resolve.find("inner.fill_hole(index,&mutblank);").expect("the fault uses the frame it took for a Hole");
    assert!(filled < resolve.find("inner.fault_frame(index)").expect("the fault finds its cache frame"));
    let frames = &file_map[file_map.find("FaultFrames for FileFrames").expect("FileFrames implements FaultFrames")..];
    // A fill is left where `gather` asks for one, and `look` leaves none.
    assert!(compact_function(frames, "look").split("fnhas_tables(").next().unwrap().contains("ifself.fill.is_some()&&inner.absent(index){returnAbsent;}"));
    assert_eq!(compact_function(frames, "look").matches("FaultFill{").count(), 1, "a fill is left outside leave_fill");
    assert!(compact_function(frames, "hold").contains("self.held=self.resident.and_then(|frame|CachePage::retain(frame).ok());"));
    assert!(compact_function(&file_map, "free").contains("letunreferenced=frame_refs(frame)==2;"), "reclaim no longer counts references");
    // What a fault did not use is free before another can claim the Hole.
    let fields = &file_map[file_map.find("struct FileFrames").expect("struct FileFrames")..];
    let field = |name: &str| fields.find(name).unwrap_or_else(|| panic!("FileFrames lacks `{name}`"));
    assert!(field("    blank: Blank,") < field("    hole: Option<HoleClaim"));
    assert!(field("    spare: SpareFrame,") < field("    hole: Option<HoleClaim"));
}
