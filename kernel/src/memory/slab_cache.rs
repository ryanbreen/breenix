//! Slab caches (E1 plan, 6.2): object caches over single-page slabs, after
//! J. Bonwick, "The Slab Allocator: An Object-Caching Kernel Memory
//! Allocator", USENIX Summer 1994.
//!
//! Each slab is one 4 KiB page reached through the direct map, so no slab
//! needs contiguous frames. A slab's bookkeeping is off-page, in a descriptor
//! from the descriptor cache, so the whole page holds objects. The descriptor
//! cache is self-hosting: each of its slabs holds its own descriptor in its
//! first object. The page layer records each page's descriptor (`FrameMeta`'s
//! slab word, 4.3), so a free finds its slab from the address in O(1).
//!
//! The module has no kernel dependency. A `Backing` supplies the pages, the
//! per-page slab record and the clock: the kernel's is frames through the
//! direct map (`memory/kmem.rs`), the host tests' a simulated page layer.
//! The per-CPU magazines in front of these caches are `magazine.rs`.

use core::cell::UnsafeCell;
use core::ops::{Deref, DerefMut};
use core::ptr::{self, NonNull};
use core::sync::atomic::{fence, AtomicBool, AtomicU64, AtomicUsize, Ordering};

pub const PAGE: usize = 4096;

/// The size classes in bytes (6.2): 16 to 160 in 16-byte steps, then above
/// 128 the largest multiple of 16 that fits a whole number of objects in a
/// page, and each power of two to 4096.
pub const CLASSES: [usize; 25] = [
    16, 32, 48, 64, 80, 96, 112, 128, 144, 160, 192, 224, 256, 288, 336, 400, 448, 512, 576, 672,
    816, 1024, 1360, 2048, 4096,
];
pub const CLASS_COUNT: usize = CLASSES.len();
const STEP: usize = 16;
const STEPPED: usize = 160;

/// The class that serves a request of `size` bytes aligned to `align`; a
/// request above a page has no class (6.1, row 1). Above 16 bytes of
/// alignment the class is the smallest power of two at least
/// max(size, align): objects sit at multiples of their size from a
/// page-aligned base, so such a class aligns each object to its size.
#[inline]
pub fn class_of(size: usize, align: usize) -> Option<usize> {
    if size > PAGE || align > PAGE {
        return None;
    }
    if align <= STEP {
        if size <= STEPPED {
            return Some(size.max(1).div_ceil(STEP) - 1);
        }
        return Some(CLASSES.partition_point(|&class| class < size));
    }
    let need = size.max(align).next_power_of_two();
    Some(CLASSES.partition_point(|&class| class < need))
}

/// A spin lock that counts its acquisitions and how many of them had to
/// wait. The counts are what the magazine layer's size growth reads (6.3)
/// and what the host model counts. The caller masks interrupts for the
/// hold: each allocator lock is taken with this CPU's interrupts masked.
pub struct SpinLock<T> {
    held: AtomicBool,
    acquired: AtomicU64,
    contended: AtomicU64,
    /// Acquisitions through `lock`, which waits if the lock is held.
    waiting: AtomicU64,
    value: UnsafeCell<T>,
}

// SAFETY: `held` gives one holder at a time access to `value`. The values
// are allocator bookkeeping whose raw pointers address allocator-owned
// memory, which any CPU may touch while holding the lock.
unsafe impl<T> Sync for SpinLock<T> {}
unsafe impl<T> Send for SpinLock<T> {}

pub struct Guard<'a, T> {
    lock: &'a SpinLock<T>,
}

impl<T> SpinLock<T> {
    pub const fn new(value: T) -> Self {
        Self {
            held: AtomicBool::new(false),
            acquired: AtomicU64::new(0),
            contended: AtomicU64::new(0),
            waiting: AtomicU64::new(0),
            value: UnsafeCell::new(value),
        }
    }

    /// The protected value's address, for code that reaches it without the
    /// lock under a protocol of its own (ARM64's slab windows, which read
    /// only the owner's own magazines).
    pub fn data_ptr(&self) -> *mut T {
        self.value.get()
    }

    #[inline]
    pub fn try_lock(&self) -> Option<Guard<'_, T>> {
        if self.held.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed).is_err() {
            return None;
        }
        // The holder alone writes the count.
        self.acquired.store(self.acquired.load(Ordering::Relaxed) + 1, Ordering::Relaxed);
        Some(Guard { lock: self })
    }

    #[inline]
    pub fn lock(&self) -> Guard<'_, T> {
        let guard = self.wait_for();
        // The holder alone writes the count.
        self.waiting.store(self.waiting.load(Ordering::Relaxed) + 1, Ordering::Relaxed);
        guard
    }

    fn wait_for(&self) -> Guard<'_, T> {
        if let Some(guard) = self.try_lock() {
            return guard;
        }
        self.contended.fetch_add(1, Ordering::Relaxed);
        loop {
            while self.held.load(Ordering::Relaxed) {
                core::hint::spin_loop();
            }
            if let Some(guard) = self.try_lock() {
                return guard;
            }
        }
    }

    /// `lock` when `wait`, else one `try_lock`.
    #[inline]
    pub fn lock_if(&self, wait: bool) -> Option<Guard<'_, T>> {
        if wait {
            Some(self.lock())
        } else {
            self.try_lock()
        }
    }

    pub fn acquisitions(&self) -> u64 {
        self.acquired.load(Ordering::Relaxed)
    }

    /// Acquisitions that found the lock held and waited for it.
    pub fn contentions(&self) -> u64 {
        self.contended.load(Ordering::Relaxed)
    }

    /// Acquisitions through `lock`: each would have waited had another CPU
    /// held the lock. A context that may not wait (6.6) makes 0.
    pub fn waiting_acquisitions(&self) -> u64 {
        self.waiting.load(Ordering::Relaxed)
    }
}

impl<T> Deref for Guard<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        // SAFETY: the guard is the lock's one holder.
        unsafe { &*self.lock.value.get() }
    }
}

impl<T> DerefMut for Guard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: the guard is the lock's one holder.
        unsafe { &mut *self.lock.value.get() }
    }
}

impl<T> Drop for Guard<'_, T> {
    fn drop(&mut self) {
        self.lock.held.store(false, Ordering::Release);
    }
}

/// What the page layer underneath the caches provides.
pub trait Backing {
    /// One page, mapped writable at a page-aligned kernel address. With
    /// `wait` false the page layer's lock is taken with one `try_lock`, and a
    /// held lock is `Short::Busy`; no page is `Short::NoPage`.
    fn take_page(&self, wait: bool) -> Result<NonNull<u8>, Short>;
    /// Return a page `take_page` gave, after its slab record is cleared.
    fn give_page(&self, page: NonNull<u8>);
    /// `give_page` for a page that was set aside (`set_aside`): to where only such
    /// requests get it while memory is short.
    fn give_page_set_aside(&self, page: NonNull<u8>) {
        self.give_page(page);
    }
    /// Record `slab` as the descriptor of `page`; null clears the record.
    fn set_slab(&self, page: NonNull<u8>, slab: *mut Slab);
    /// The descriptor recorded for `page`, or null.
    fn slab(&self, page: NonNull<u8>) -> *mut Slab;
    /// Milliseconds on a monotonic clock, for the depot's working set.
    fn now_ms(&self) -> u64;
    /// Whether `take_page` can now give a page of those that are set aside for the
    /// caller (`Ctx::Paging`). It then serves such requests alone until it goes
    /// back: it is on a list of its own, and no magazine gets an object of it.
    fn set_aside(&self) -> bool {
        false
    }
}

/// Why a cache could not hand out an object.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Short {
    /// A lock was held and the attempt did not wait for it.
    Busy,
    /// No free object, and the page layer gave no page.
    NoPage,
}

const PARTIAL: u32 = 0;
const FULL: u32 = 1;
const EMPTY: u32 = 2;
/// Slabs with free objects over pages set aside (`Backing::set_aside`).
const ASIDE: u32 = 3;

/// A slab's descriptor (6.2): its cache, its page, the free objects threaded
/// through their own first words, the in-use count and its list links.
#[repr(C)]
pub struct Slab {
    cache: *const SlabCache,
    base: *mut u8,
    free: *mut u8,
    inuse: u32,
    capacity: u32,
    prev: *mut Slab,
    next: *mut Slab,
    on: u32,
    /// Its page is one that was set aside (`Backing::set_aside`).
    aside: bool,
}

/// A descriptor's object size in the descriptor cache.
const DESCRIPTOR_BYTES: usize = 64;
const _: () = assert!(core::mem::size_of::<Slab>() <= DESCRIPTOR_BYTES);

struct List {
    head: *mut Slab,
    len: usize,
}

impl List {
    const fn new() -> Self {
        Self { head: ptr::null_mut(), len: 0 }
    }

    unsafe fn link(&mut self, slab: *mut Slab, on: u32) {
        unsafe {
            (*slab).prev = ptr::null_mut();
            (*slab).next = self.head;
            (*slab).on = on;
            if !self.head.is_null() {
                (*self.head).prev = slab;
            }
        }
        self.head = slab;
        self.len += 1;
    }

    unsafe fn remove(&mut self, slab: *mut Slab) {
        unsafe {
            let (prev, next) = ((*slab).prev, (*slab).next);
            if prev.is_null() {
                self.head = next;
            } else {
                (*prev).next = next;
            }
            if !next.is_null() {
                (*next).prev = prev;
            }
        }
        self.len -= 1;
    }
}

pub struct Lists {
    partial: List,
    full: List,
    empty: List,
    aside: List,
}

impl Lists {
    /// The list a slab whose `on` is `on` is linked on.
    fn list(&mut self, on: u32) -> &mut List {
        match on {
            FULL => &mut self.full,
            EMPTY => &mut self.empty,
            ASIDE => &mut self.aside,
            _ => &mut self.partial,
        }
    }
}

/// The counts of one cache, as `/proc/breenix/kmem` and the shrinker read them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CacheStats {
    pub size: usize,
    pub per_slab: usize,
    /// Slabs, and so pages, the cache holds.
    pub slabs: usize,
    /// Objects the slab layer has handed out: in use, or in a magazine.
    pub objects: usize,
    /// Slabs with no object handed out (at most one is kept).
    pub empty: usize,
}

/// One object cache: slabs of `size`-byte objects under one lock.
pub struct SlabCache {
    name: &'static str,
    size: usize,
    per_slab: usize,
    /// Objects of each slab that the slab's own descriptor occupies: 1 for
    /// the self-hosting descriptor cache, 0 otherwise.
    reserved: u32,
    lists: SpinLock<Lists>,
    slabs: AtomicUsize,
    objects: AtomicUsize,
    empty: AtomicUsize,
    /// Slabs over pages set aside.
    asides: AtomicUsize,
}

impl SlabCache {
    /// A cache of `size`-byte objects; `size` is rounded up to 16 and must
    /// fit a page.
    pub const fn new(name: &'static str, size: usize) -> Self {
        let size = size.next_multiple_of(STEP);
        assert!(size <= PAGE);
        Self::with(name, size, 0)
    }

    /// The descriptor cache, whose slabs hold their own descriptors.
    pub const fn descriptors() -> Self {
        Self::with("slab_descriptors", DESCRIPTOR_BYTES, 1)
    }

    const fn with(name: &'static str, size: usize, reserved: u32) -> Self {
        Self {
            name,
            size,
            per_slab: PAGE / size,
            reserved,
            lists: SpinLock::new(Lists { partial: List::new(), full: List::new(), empty: List::new(), aside: List::new() }),
            slabs: AtomicUsize::new(0),
            objects: AtomicUsize::new(0),
            empty: AtomicUsize::new(0),
            asides: AtomicUsize::new(0),
        }
    }

    pub fn stats(&self) -> CacheStats {
        CacheStats {
            size: self.size,
            per_slab: self.per_slab,
            slabs: self.slabs.load(Ordering::Relaxed),
            objects: self.objects.load(Ordering::Relaxed),
            empty: self.empty.load(Ordering::Relaxed),
        }
    }

    /// `read` given the cache's counts with its lock held, so no object or
    /// slab moves while it runs; no result if the lock is busy now.
    pub fn read_locked<R>(&self, read: impl FnOnce(CacheStats) -> R) -> Option<R> {
        let _lists = self.lists.try_lock()?;
        Some(read(self.stats()))
    }

    /// The cache's lock, for the host model's acquisition counts.
    pub fn lock_counts(&self) -> (u64, u64) {
        (self.lists.acquisitions(), self.lists.contentions())
    }

    /// The cache's lock's acquisitions through `lock`, for the host model.
    pub fn waiting_acquisitions(&self) -> u64 {
        self.lists.waiting_acquisitions()
    }

    /// Take up to `out.len()` objects into `out`, growing by a page at a time.
    /// Returns how many it took, at least one. With `wait` false each lock is
    /// taken with one `try_lock`.
    pub fn take<B: Backing>(
        &self,
        out: &mut [*mut u8],
        wait: bool,
        backing: &B,
        descriptors: &SlabCache,
    ) -> Result<usize, Short> {
        let mut lists = self.lists.lock_if(wait).ok_or(Short::Busy)?;
        self.take_locked(&mut lists, out, wait, backing, descriptors)
    }

    /// `take`, with this cache's lock already held as `lists`.
    fn take_locked<B: Backing>(
        &self,
        lists: &mut Lists,
        out: &mut [*mut u8],
        wait: bool,
        backing: &B,
        descriptors: &SlabCache,
    ) -> Result<usize, Short> {
        // A descriptor slab is for all: a new slab needs a page of its own too.
        let aside = self.reserved == 0 && backing.set_aside();
        let mut taken = 0;
        let mut short = Short::NoPage;
        while taken < out.len() {
            let slab = if !lists.partial.head.is_null() {
                lists.partial.head
            } else if !lists.empty.head.is_null() {
                let slab = lists.empty.head;
                // SAFETY: the slab is on the empty list, which the lock guards.
                unsafe {
                    lists.empty.remove(slab);
                    lists.partial.link(slab, PARTIAL);
                }
                self.empty.fetch_sub(1, Ordering::Relaxed);
                slab
            } else if aside && !lists.aside.head.is_null() {
                lists.aside.head
            } else {
                match self.grow(aside, wait, backing, descriptors) {
                    Ok(slab) => {
                        let on = if aside { ASIDE } else { PARTIAL };
                        // SAFETY: a new slab is on no list.
                        unsafe { lists.list(on).link(slab, on) };
                        slab
                    }
                    Err(reason) => {
                        short = reason;
                        break;
                    }
                }
            };
            // SAFETY: the slab is on the partial or the aside list, which the
            // lock guards, and its free objects are owned by the cache.
            unsafe {
                while taken < out.len() && !(*slab).free.is_null() {
                    let object = (*slab).free;
                    (*slab).free = object.cast::<*mut u8>().read();
                    (*slab).inuse += 1;
                    out[taken] = object;
                    taken += 1;
                }
                if (*slab).free.is_null() {
                    lists.list((*slab).on).remove(slab);
                    lists.full.link(slab, FULL);
                }
            }
        }
        if taken == 0 {
            return Err(short);
        }
        self.objects.fetch_add(taken, Ordering::Relaxed);
        Ok(taken)
    }

    /// A slab over a new page, which `aside` says was set aside. The caller
    /// holds this cache's lock.
    ///
    /// The descriptor comes first, and the descriptor cache's lock stays held
    /// until the page is had, so a page that cannot be had returns the
    /// descriptor under that held lock. With `wait` false the step therefore
    /// waits for no lock: the descriptor cache's lock and the page layer's
    /// are each one `try_lock` (6.6). The descriptor goes back to the slab it
    /// came from, which holds another object, or is the cache's only empty
    /// slab, so returning it gives no page back.
    fn grow<B: Backing>(&self, aside: bool, wait: bool, backing: &B, descriptors: &SlabCache) -> Result<*mut Slab, Short> {
        if self.reserved == 1 {
            let page = backing.take_page(wait)?;
            let slab = page.as_ptr().cast::<Slab>();
            // SAFETY: the page is this cache's alone, and its descriptor is
            // at its start; no slab records it until `format` does.
            unsafe { ptr::addr_of_mut!((*slab).cache).write(self) };
            return Ok(self.format(page, slab, aside, backing));
        }
        let mut held = descriptors.lists.lock_if(wait).ok_or(Short::Busy)?;
        let mut one = [ptr::null_mut(); 1];
        descriptors.take_locked(&mut held, &mut one, wait, backing, descriptors)?;
        // The descriptor names this cache before the descriptor cache's lock
        // is let go. `pack` takes a slot off the free list for a live
        // descriptor and moves it only if the cache it names is unlocked; the
        // caller holds this cache's lock until the new slab is linked.
        // SAFETY: the descriptor is off the free list and this cache's alone.
        unsafe { ptr::addr_of_mut!((*one[0].cast::<Slab>()).cache).write(self) };
        match backing.take_page(wait) {
            Ok(page) => {
                drop(held);
                Ok(self.format(page, one[0].cast(), aside, backing))
            }
            Err(reason) => {
                descriptors.put_locked(&mut held, &one, backing, descriptors);
                Err(reason)
            }
        }
    }

    /// Lay `page`'s objects out on a free list under the descriptor `slab`,
    /// and record the slab for the page. The caller has already written the
    /// descriptor's `cache` (`grow`), and this writes the other fields only:
    /// a descriptor taken from the descriptor cache can be read by `pack`
    /// once that cache's lock is let go, and `pack` reads `cache` to decide
    /// whether it may move the descriptor (#3716).
    fn format<B: Backing>(&self, page: NonNull<u8>, slab: *mut Slab, aside: bool, backing: &B) -> *mut Slab {
        let base = page.as_ptr();
        // SAFETY: the page and the descriptor are this cache's alone; `pack`
        // reads only the descriptor's `cache` word, which is left as it is.
        unsafe {
            let mut free = ptr::null_mut();
            for index in (self.reserved as usize..self.per_slab).rev() {
                let object = base.add(index * self.size);
                object.cast::<*mut u8>().write(free);
                free = object;
            }
            ptr::addr_of_mut!((*slab).base).write(base);
            ptr::addr_of_mut!((*slab).free).write(free);
            ptr::addr_of_mut!((*slab).inuse).write(self.reserved);
            ptr::addr_of_mut!((*slab).capacity).write(self.per_slab as u32);
            ptr::addr_of_mut!((*slab).prev).write(ptr::null_mut());
            ptr::addr_of_mut!((*slab).next).write(ptr::null_mut());
            ptr::addr_of_mut!((*slab).on).write(PARTIAL);
            ptr::addr_of_mut!((*slab).aside).write(aside);
        }
        backing.set_slab(page, slab);
        self.slabs.fetch_add(1, Ordering::Relaxed);
        if aside {
            self.asides.fetch_add(1, Ordering::Relaxed);
        }
        slab
    }

    /// Check that `object` is an object of this cache: its page's slab is
    /// this cache's, and it starts an object of that slab. A mismatch is
    /// memory corruption, not an allocation failure, and panics with both
    /// values. The check takes no lock, so a panic holds 0 allocator locks.
    pub fn check<B: Backing>(&self, object: NonNull<u8>, backing: &B) {
        let address = object.as_ptr() as usize;
        let page = NonNull::new((address & !(PAGE - 1)) as *mut u8);
        let record = || page.map_or(ptr::null_mut(), |page| backing.slab(page));
        // A reading release may move the descriptor (`pack`): it writes the
        // copy, records it for the page, and only then reuses the old slot.
        // A read whose record still names the same descriptor afterwards
        // read the descriptor before its slot was reused.
        let (cache, base, capacity) = loop {
            let slab = record();
            if slab.is_null() {
                panic!("slab: free of {:#x} to cache {} ({} bytes), whose page holds no slab", address, self.name, self.size);
            }
            // SAFETY: a recorded descriptor lies in a descriptor slab's page,
            // reached through the direct map, which stays mapped after the
            // page is given back; a moved one is re-read below.
            let fields = unsafe {
                (
                    ptr::addr_of!((*slab).cache).read_volatile(),
                    ptr::addr_of!((*slab).base).read_volatile(),
                    ptr::addr_of!((*slab).capacity).read_volatile(),
                )
            };
            fence(Ordering::Acquire);
            if record() == slab {
                break fields;
            }
        };
        if !ptr::eq(cache, self) {
            // SAFETY: as above.
            let (name, size) = unsafe { ((*cache).name, (*cache).size) };
            panic!(
                "slab: free of {:#x} to cache {} ({} bytes), but its slab belongs to cache {} ({} bytes)",
                address, self.name, self.size, name, size
            );
        }
        let offset = address - base as usize;
        let index = offset / self.size;
        if offset % self.size != 0 || index < self.reserved as usize || index >= capacity as usize {
            panic!("slab: free of {:#x} to cache {} ({} bytes) is not the start of an object", address, self.name, self.size);
        }
    }

    /// Whether the page of `object`, which is in use, was set aside
    /// (`Backing::set_aside`). One load while the cache has no such page.
    #[inline]
    pub fn is_set_aside<B: Backing>(&self, object: NonNull<u8>, backing: &B) -> bool {
        self.asides.load(Ordering::Relaxed) != 0 && {
            let page = object.as_ptr() as usize & !(PAGE - 1);
            let record = || NonNull::new(page as *mut u8).map_or(ptr::null_mut(), |page| backing.slab(page));
            loop {
                let slab = record();
                if slab.is_null() {
                    // Not an object: `check` says so.
                    break false;
                }
                // SAFETY: as in `check`, whose second look at the record this has too.
                let aside = unsafe { ptr::addr_of!((*slab).aside).cast::<u8>().read_volatile() };
                fence(Ordering::Acquire);
                if record() == slab {
                    break aside != 0;
                }
            }
        }
    }

    /// Return checked objects to their slabs. An emptied slab is kept if
    /// the cache has no empty slab, and goes back to the page layer if it has
    /// one, or if its page was set aside.
    /// Returns the pages it gave back to the page layer.
    pub fn put<B: Backing>(&self, objects: &[*mut u8], backing: &B, descriptors: &SlabCache) -> usize {
        if objects.is_empty() {
            return 0;
        }
        let mut lists = self.lists.lock();
        self.put_locked(&mut lists, objects, backing, descriptors)
    }

    /// `put`, with this cache's lock already held as `lists`.
    fn put_locked<B: Backing>(&self, lists: &mut Lists, objects: &[*mut u8], backing: &B, descriptors: &SlabCache) -> usize {
        let mut pages = 0;
        for &object in objects {
            let page = object as usize & !(PAGE - 1);
            // SAFETY: the caller checked the object, so its page records a
            // live slab of this cache, which the lock guards.
            unsafe {
                let slab = backing.slab(NonNull::new_unchecked(page as *mut u8));
                object.cast::<*mut u8>().write((*slab).free);
                (*slab).free = object;
                (*slab).inuse -= 1;
                if (*slab).on == FULL {
                    let on = if (*slab).aside { ASIDE } else { PARTIAL };
                    lists.full.remove(slab);
                    lists.list(on).link(slab, on);
                }
                if (*slab).inuse == self.reserved {
                    lists.list((*slab).on).remove(slab);
                    if lists.empty.len == 0 && !(*slab).aside {
                        lists.empty.link(slab, EMPTY);
                        self.empty.fetch_add(1, Ordering::Relaxed);
                    } else {
                        pages += self.release(slab, backing, descriptors);
                    }
                }
            }
        }
        self.objects.fetch_sub(objects.len(), Ordering::Relaxed);
        pages
    }

    /// Give an empty slab's page back, and its descriptor. The caller holds
    /// this cache's lock and has unlinked the slab. Returns the pages given
    /// back: the slab's, and a descriptor slab's that the descriptor emptied.
    unsafe fn release<B: Backing>(&self, slab: *mut Slab, backing: &B, descriptors: &SlabCache) -> usize {
        // SAFETY: the slab is unlinked and empty, so it is the caller's.
        let (page, aside) = unsafe { (NonNull::new_unchecked((*slab).base), (*slab).aside) };
        backing.set_slab(page, ptr::null_mut());
        let mut pages = 1;
        if self.reserved == 0 {
            pages += descriptors.put(&[slab.cast()], backing, descriptors);
        }
        self.slabs.fetch_sub(1, Ordering::Relaxed);
        if aside {
            backing.give_page_set_aside(page);
            self.asides.fetch_sub(1, Ordering::Relaxed);
        } else {
            backing.give_page(page);
        }
        pages
    }

    /// Give each empty slab back, the one kept included (the shrinker, 6.2),
    /// if the cache's lock is free now. Returns the pages given back.
    pub fn release_empty<B: Backing>(&self, backing: &B, descriptors: &SlabCache) -> usize {
        self.release_empty_past(0, backing, descriptors)
    }

    /// Give each empty slab back but the last `keep`, if the cache's lock is
    /// free now. Returns the pages given back.
    pub fn release_empty_past<B: Backing>(&self, keep: usize, backing: &B, descriptors: &SlabCache) -> usize {
        let Some(mut lists) = self.lists.try_lock() else {
            return 0;
        };
        let mut pages = 0;
        while lists.empty.len > keep {
            let slab = lists.empty.head;
            // SAFETY: the slab is on the empty list, which the lock guards.
            unsafe {
                lists.empty.remove(slab);
                pages += self.release(slab, backing, descriptors);
            }
            self.empty.fetch_sub(1, Ordering::Relaxed);
        }
        pages
    }

    /// Grow the cache until it holds `count` empty slabs, if its lock is free
    /// now. Each slab's descriptor and page are taken as `grow` takes them
    /// with `wait` false, so no lock is waited for (6.6), and the first one
    /// that cannot be had ends the growth. Returns whether the cache then
    /// holds `count` empty slabs and no slab with an object handed out: an
    /// object handed out at the growth takes a slab the count does not see,
    /// so the cache would hold a slab more than `count` once that object came
    /// back (the review of #3763, Major 1).
    pub fn hold_empty<B: Backing>(&self, count: usize, backing: &B, descriptors: &SlabCache) -> bool {
        let Some(mut lists) = self.lists.try_lock() else {
            return false;
        };
        while lists.empty.len < count {
            let Ok(slab) = self.grow(false, false, backing, descriptors) else { break };
            // SAFETY: a new slab is on no list and has handed out no object
            // (`format` sets its in-use count to `reserved`), so it is empty;
            // the lock guards the list.
            unsafe { lists.empty.link(slab, EMPTY) };
            self.empty.fetch_add(1, Ordering::Relaxed);
        }
        lists.empty.len >= count && lists.partial.len == 0 && lists.full.len == 0 && lists.aside.len == 0
    }

    /// The descriptor cache's slabs holding a descriptor, past
    /// ceil(descriptors / room): what `pack` would give back. 0 for a cache
    /// whose slabs hold no descriptor of their own.
    pub fn packable(&self) -> usize {
        if self.reserved == 0 {
            return 0;
        }
        let stats = self.stats();
        let room = self.per_slab - self.reserved as usize;
        stats.slabs.saturating_sub(stats.empty).saturating_sub(stats.objects.div_ceil(room))
    }

    /// Pack the descriptor cache's descriptors into as few slabs as hold them,
    /// for a reading release (DEV-351). A slab's descriptor is taken when the
    /// slab is made, from whichever descriptor slab has room, so the
    /// descriptors of slabs that stay are spread over the descriptor slabs
    /// of slabs made and given back beside them, and a page holding one stays.
    /// Its count then follows the order slabs came and went in, not how many
    /// there are. So the slab with the fewest descriptors moves each into
    /// the fullest other slab with room, while the other slabs' free slots
    /// are at least its count, and the emptied slab goes back. That ends with
    /// ceil(descriptors / room) slabs, whatever the order was.
    ///
    /// A descriptor moves under its cache's lock, taken with `try_lock`
    /// under this cache's, the reverse of `grow`'s order, so a busy one stays
    /// and `packable` reports what is left. `check` reads a descriptor with
    /// no lock; the copy is recorded for its page before the old slot is
    /// reused, which `check` reads again for. Returns the pages given back.
    pub fn pack<B: Backing>(&self, backing: &B) -> usize {
        if self.reserved == 0 {
            return 0;
        }
        debug_assert!(self.per_slab <= u64::BITS as usize);
        let Some(mut lists) = self.lists.try_lock() else {
            return 0;
        };
        let mut pages = 0;
        loop {
            // The slab with the fewest descriptors, and the room in the others.
            let (mut source, mut fewest, mut room) = (ptr::null_mut::<Slab>(), u32::MAX, 0usize);
            let mut slab = lists.partial.head;
            // SAFETY: the partial list and its slabs are this cache's, under its lock.
            unsafe {
                while !slab.is_null() {
                    room += ((*slab).capacity - (*slab).inuse) as usize;
                    if (*slab).inuse < fewest {
                        (source, fewest) = (slab, (*slab).inuse);
                    }
                    slab = (*slab).next;
                }
            }
            if source.is_null() {
                break;
            }
            // SAFETY: as above.
            let (base, free_slots) = unsafe { ((*source).base, ((*source).capacity - (*source).inuse) as usize) };
            let live = (fewest - self.reserved) as usize;
            if room - free_slots < live {
                break;
            }
            let mut free = 0u64;
            // SAFETY: the source's free objects are threaded through their first words.
            unsafe {
                let mut object = (*source).free;
                while !object.is_null() {
                    free |= 1 << ((object as usize - base as usize) / self.size);
                    object = object.cast::<*mut u8>().read();
                }
            }
            for index in self.reserved as usize..self.per_slab {
                if free & (1 << index) != 0 {
                    continue;
                }
                // SAFETY: the object is a live descriptor in the source slab.
                let old = unsafe { base.add(index * self.size) }.cast::<Slab>();
                // SAFETY: the source is on the partial list, the others have room.
                if !unsafe { self.move_descriptor(&mut lists, source, old, backing) } {
                    return pages;
                }
                pages += self.put_locked(&mut lists, &[old.cast()], backing, self);
            }
        }
        pages
    }

    /// Move the live descriptor `old`, in this descriptor cache's slab
    /// `source`, into the fullest other partial slab, with this cache's lock
    /// held as `lists`. False if the described slab's cache lock is busy,
    /// and then `old` stays where it is. The caller puts `old` back.
    ///
    /// # Safety
    /// `old` is a live descriptor in `source`, and another partial slab of
    /// this cache has room.
    unsafe fn move_descriptor<B: Backing>(&self, lists: &mut Lists, source: *mut Slab, old: *mut Slab, backing: &B) -> bool {
        // SAFETY: a live descriptor names its slab's cache, a static.
        let owner = unsafe { &*(*old).cache };
        let Some(mut owned) = owner.lists.try_lock() else {
            return false;
        };
        // SAFETY: the partial list and its slabs are this cache's, under its
        // lock; the caller saw room outside the source.
        unsafe {
            let (mut target, mut most) = (ptr::null_mut::<Slab>(), 0);
            let mut slab = lists.partial.head;
            while !slab.is_null() {
                if slab != source && (*slab).inuse < (*slab).capacity && (*slab).inuse >= most {
                    (target, most) = (slab, (*slab).inuse);
                }
                slab = (*slab).next;
            }
            let new = (*target).free;
            (*target).free = new.cast::<*mut u8>().read();
            (*target).inuse += 1;
            if (*target).free.is_null() {
                lists.partial.remove(target);
                lists.full.link(target, FULL);
            }
            self.objects.fetch_add(1, Ordering::Relaxed);
            let new = new.cast::<Slab>();
            new.write(old.read());
            // The described slab's list links, under its cache's lock.
            let list = owned.list((*new).on);
            if (*new).prev.is_null() {
                list.head = new;
            } else {
                (*(*new).prev).next = new;
            }
            if !(*new).next.is_null() {
                (*(*new).next).prev = new;
            }
            backing.set_slab(NonNull::new_unchecked((*new).base), new);
        }
        // The record names the copy before the old slot can be written.
        fence(Ordering::Release);
        true
    }
}
