//! A slab descriptor names its cache from the moment it leaves the descriptor
//! cache's free list (#3715 review).
//!
//! `SlabCache::pack` runs under the descriptor cache's lock and treats a slot
//! that is off the free list as a live descriptor: it reads the slot's
//! `cache` and `try_lock`s that cache, and moves the slot only if the lock is
//! free. A `grow` takes its descriptor under the descriptor cache's lock while
//! holding its own cache's lock until the new slab is linked. If the slot's
//! `cache` still held the free-list link when the descriptor cache's lock was
//! let go, a `pack` on another CPU would lock and move whatever that link
//! points at, and the slot would go back on the free list while the grower
//! writes its slab into it.
//!
//! The page layer is called with the descriptor cache's lock still held, so
//! the slot's `cache` read there must already name the growing cache.
use std::alloc::Layout;
use std::collections::HashMap;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

#[allow(dead_code)]
#[path = "../../../kernel/src/memory/slab_cache.rs"]
mod slab_cache;

use slab_cache::{Backing, Short, Slab, SlabCache, PAGE};

/// Pages from the host allocator. When `watch` holds a descriptor's
/// address, the next `take_page` reads that descriptor's first word, its
/// `cache`, into `seen`.
struct Pages {
    records: Mutex<HashMap<usize, usize>>,
    watch: AtomicUsize,
    seen: AtomicUsize,
}

fn page_layout() -> Layout {
    Layout::from_size_align(PAGE, PAGE).unwrap()
}

impl Backing for Pages {
    fn take_page(&self, _wait: bool) -> Result<NonNull<u8>, Short> {
        let watched = self.watch.swap(0, Ordering::SeqCst);
        if watched != 0 {
            // SAFETY: the watched slot is a descriptor in a live descriptor slab page.
            let cache = unsafe { (watched as *const usize).read_volatile() };
            self.seen.store(cache, Ordering::SeqCst);
        }
        NonNull::new(unsafe { std::alloc::alloc_zeroed(page_layout()) }).ok_or(Short::NoPage)
    }
    fn give_page(&self, page: NonNull<u8>) {
        unsafe { std::alloc::dealloc(page.as_ptr(), page_layout()) };
    }
    fn set_slab(&self, page: NonNull<u8>, slab: *mut Slab) {
        let mut records = self.records.lock().unwrap();
        if slab.is_null() {
            records.remove(&(page.as_ptr() as usize));
        } else {
            records.insert(page.as_ptr() as usize, slab as usize);
        }
    }
    fn slab(&self, page: NonNull<u8>) -> *mut Slab {
        self.records.lock().unwrap().get(&(page.as_ptr() as usize)).copied().unwrap_or(0) as *mut Slab
    }
    fn now_ms(&self) -> u64 {
        0
    }
}

#[test]
fn a_growing_slabs_descriptor_names_its_cache_before_the_descriptor_lock_is_let_go() {
    let pages = Pages { records: Mutex::new(HashMap::new()), watch: AtomicUsize::new(0), seen: AtomicUsize::new(0) };
    let descriptors = SlabCache::descriptors();
    let x = SlabCache::new("x", 16);

    // Take one descriptor and put it back: it heads its slab's free list, so
    // it is the descriptor x's first grow takes.
    let mut one = [std::ptr::null_mut(); 1];
    assert_eq!(descriptors.take(&mut one, true, &pages, &descriptors), Ok(1));
    let next = one[0] as usize;
    descriptors.put(&one, &pages, &descriptors);

    pages.watch.store(next, Ordering::SeqCst);
    assert_eq!(x.take(&mut one, true, &pages, &descriptors), Ok(1));
    let object = one[0] as usize;
    let page = NonNull::new((object & !(PAGE - 1)) as *mut u8).unwrap();
    assert_eq!(pages.slab(page) as usize, next, "x's first slab did not take the watched descriptor");

    let named = pages.seen.load(Ordering::SeqCst);
    assert_eq!(
        named,
        &x as *const SlabCache as usize,
        "while x grew, with the descriptor cache's lock held, its descriptor's cache word was {named:#x}, not x: \
         a pack after that lock is let go would take it for another cache's live descriptor"
    );
}
