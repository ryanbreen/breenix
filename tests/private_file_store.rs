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

use private_store::{copies_at_once, map_absent, AbsentTable};
use std::collections::BTreeMap;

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
        // The spare frame, taken before the map lock, for exactly a store
        // to a private writable mapping.
        "letspare=SpareFrame(super::private_store::copies_at_once(vma.flags.contains(MmapFlags::SHARED),\
         vma.prot.contains(Protection::WRITE),access==Access::Write,).then(super::anon_map::user_frame).flatten(),);",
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
    for name in ["shared", "writable", "store", "spare", "prot"] {
        assert_eq!(resolve.matches(&format!("let{name}=")).count(), 1, "resolve_file_page binds `{name}` again");
        assert!(!resolve.contains(&format!("letmut{name}=")), "resolve_file_page makes `{name}` mutable");
    }
    // The copy `map_absent` asks for is that spare frame.
    let table_at = file_map
        .find("impl super::private_store::AbsentTable for FileFault")
        .expect("FileFault implements AbsentTable");
    let copy = compact_function(&file_map[table_at..], "copy_resident");
    assert!(copy.contains("letcopy=self.spare.0.take()?;"), "copy_resident does not take the spare frame");
}

/// Reclaim only tries a file's map lock, so an allocation under it cannot have
/// that file's own pages back. Those can be the only ones left to take when a
/// program that exec mapped in part faults under pressure: its valid access
/// would get SIGBUS. So the page's tables, the copy's frame, and a Hole's frame
/// are taken while the fault does not hold the lock.
#[test]
fn the_kernel_fault_takes_its_frames_without_the_map_lock() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("kernel/src/memory/file_map.rs");
    let file_map = std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
    let resolve = compact_function(&file_map, "resolve_file_page");
    let at = |need: &str| resolve.find(need).unwrap_or_else(|| panic!("resolve_file_page lacks `{need}`"));
    let lock = at("object.map.state.inner.try_lock()");
    assert_eq!(resolve.matches("inner.try_lock()").count(), 1, "resolve_file_page takes the map lock in two places");
    assert!(at("pt.prepare_user_range(at,at+PAGE_SIZE)") < lock, "the page's tables are made under the map lock");
    assert!(at("super::anon_map::user_frame") < lock, "the copy's frame is taken under the map lock");
    assert!(resolve[lock..].contains("drop(inner);letOk(frame)=CachePage::allocate()else{"), "a Hole's frame is taken under the map lock");
    assert_eq!(resolve.matches("allocate()").count(), 1, "resolve_file_page allocates in another place");
    assert!(resolve.contains("inner.fault_frame(index,&mutblank)"), "the fault does not use the frame it took for a Hole");
}
