//! Positive pathname bindings and inode attributes, before backend traversal.
//!
//! Name slots keep directory handles so a hit can pin the same incarnation
//! as lookup_open. File slots are weak so orphan and data-page lifetimes
//! follow real handles. Hard links share the inode's attribute slot. A few
//! files that readers closed last keep their handle (`keep_closed`), so that
//! the next open of one finds it through its name's slot.
//! Credential checks use those attributes at each component.
//!
//! The lock order is backend mount exclusion -> cache slot. Hits only copy
//! attributes or clone/upgrade a handle. A miss releases the slot before
//! entering the backend, then validates its revision before publishing.

use super::{FileSystem, NodeAttrs, NodeKind, VNode};
use crate::{fs::errno::Errno, sync::{SpinLock, SpinLockGuard}, syscall::errno::ENOENT};
use alloc::{
    sync::{Arc, Weak},
    vec::Vec,
};
use core::mem::MaybeUninit;
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, AtomicUsize, Ordering};

const NAME_WAYS: usize = 12;
const NAME_INDEX: usize = 128;
const VACANT_WAY: u8 = NAME_WAYS as u8;
const WAY_MASK: u8 = 0x0f;
const VACANT_BUCKET: u8 = VACANT_WAY | (VACANT_WAY << 4);
const _: () = assert!(NAME_WAYS < WAY_MASK as usize);
const ATTR_WAYS: usize = 16;
const MAX_SETS: usize = 4096;
const MAX_NAME: usize = 255;
const DETACHED: u64 = 1 << 63;
static TOPOLOGY: AtomicU64 = AtomicU64::new(0);
static RESIDENT: AtomicUsize = AtomicUsize::new(0);
static RELEASING: AtomicBool = AtomicBool::new(false);
static ALLOCATING: AtomicUsize = AtomicUsize::new(0);
// Keep shards on separate cache lines on hosts with 128-byte lines too.
#[repr(align(128))]
struct CpuCounters([AtomicU64; 4]);

#[derive(Clone, Copy)]
enum Counter {
    Hit,
    Miss,
    Invalidation,
    ViewInvalidation,
}

#[cfg(not(test))]
const COUNTER_CPUS: usize = crate::task::scheduler::MAX_CPUS;
#[cfg(test)]
const COUNTER_CPUS: usize = 1;

static COUNTERS: [CpuCounters; COUNTER_CPUS] =
    [const { CpuCounters([const { AtomicU64::new(0) }; 4]) }; COUNTER_CPUS];

/// Invalidations by site, for profile kernels and the simulator: a name's
/// retirement, an inode's attributes retired, a writer's snapshot replaced,
/// and a touch. Their sum is the `Invalidation` counter.
#[cfg(any(test, feature = "profile"))]
static SITES: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

#[cfg(any(test, feature = "profile"))]
#[derive(Clone, Copy)]
enum Site {
    Name,
    Attrs,
    Replace,
    Touch,
}

#[inline(always)]
#[cfg(any(test, feature = "profile"))]
fn site(site: Site) {
    SITES[site as usize].fetch_add(1, Ordering::Relaxed);
}

/// The invalidation count by site: name, attrs, replace, touch.
#[cfg(any(test, feature = "profile"))]
pub fn invalidation_sites() -> [u64; 4] {
    [0, 1, 2, 3].map(|index| SITES[index].load(Ordering::Relaxed))
}

#[cfg(not(test))]
#[path = "path_cache_page.rs"]
mod page;
// Their pages are kept off the heap that a test counts, as the kernel's frames are.
#[cfg(test)]
mod page {
    pub(super) struct Page<T>(alloc::boxed::Box<T, std::alloc::System>);
    impl<T> Page<T> {
        pub(super) fn try_new(value: T) -> Result<Self, core::alloc::AllocError> {
            alloc::boxed::Box::try_new_in(value, std::alloc::System).map(Self)
        }
    }
    impl<T> core::ops::Deref for Page<T> {
        type Target = T;
        fn deref(&self) -> &T { &self.0 }
    }
    impl<T> core::ops::DerefMut for Page<T> {
        fn deref_mut(&mut self) -> &mut T { &mut self.0 }
    }
}
use page::Page;

struct Allocating;

impl Allocating {
    fn begin() -> Option<Self> {
        ALLOCATING.fetch_add(1, Ordering::SeqCst);
        let guard = Self;
        (!RELEASING.load(Ordering::SeqCst)).then_some(guard)
    }
}

impl Drop for Allocating {
    fn drop(&mut self) {
        ALLOCATING.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Allocate the sets for the boot, before the first mount. The sets are
/// `'static`, since their readers hold no lock, so no unmount can free them:
/// left to the first mount, a mount and unmount between two readings of free
/// memory would leave them counted (on the R240, two vmap blocks of 1,769,472
/// bytes together). `PathCache::new` still calls this, for a mount made before
/// the boot's call; after that call it returns at once.
pub fn init() {
    Table::initialized();
}

impl Sets {
    fn new() -> Self {
        #[cfg(not(test))]
        let bytes = crate::memory::frame_allocator::memory_stats().total_bytes;
        #[cfg(test)]
        let bytes = 2048u64 << 20;
        // Each set can use two reclaimable pages, allocated on demand.
        // Allocate the slot metadata for the selected RAM budget at mount.
        let sets = (bytes >> 20).clamp(1, MAX_SETS as u64) as usize;
        let mut attrs = Vec::new();
        let mut names = Vec::new();
        if attrs.try_reserve_exact(sets).is_ok() && names.try_reserve_exact(sets).is_ok() {
            attrs.resize_with(sets, AttrSet::new);
            names.resize_with(sets, NameSet::new);
            // Invalidation needs a stable atomic slot reference without
            // the page lock, including during reclaim.
            Self { attrs: attrs.leak(), names: names.leak(), next_instance: AtomicU64::new(1) }
        } else {
            Self { attrs: &MIN_ATTR_SLOTS, names: &MIN_NAME_SLOTS, next_instance: AtomicU64::new(1) }
        }
    }
}

impl Counter {
    fn increment(self) {
        #[cfg(not(test))]
        let cpu = crate::task::scheduler::current_cpu();
        #[cfg(test)]
        let cpu = 0;
        COUNTERS[cpu].0[self as usize].fetch_add(1, Ordering::Relaxed);
    }

    fn total(self) -> u64 {
        COUNTERS.iter().fold(0u64, |sum, counters| {
            sum.wrapping_add(counters.0[self as usize].load(Ordering::Relaxed))
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct View {
    mount_revision: u64,
    topology: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct InodeKey {
    table: Table,
    mount: u64,
    ino: u64,
}

enum Handle {
    Directory(Arc<VNode>),
    File(Weak<VNode>),
}

impl Handle {
    fn open(&self) -> Option<Arc<VNode>> {
        match self {
            Self::Directory(node) => Some(node.clone()),
            Self::File(node) => node.upgrade(),
        }
    }
}

struct Binding {
    parent: InodeKey,
    incarnation: u64,
    len: u8,
    bucket: u8,
    name: [u8; MAX_NAME],
    view: View,
    ino: u64,
    child: Handle,
}

impl Binding {
    fn names(&self, parent: InodeKey, name: &[u8]) -> bool {
        self.parent == parent && &self.name[..usize::from(self.len)] == name
    }
}

#[repr(C, align(64))]
struct NameSet {
    state: SpinLock<NameSlot>,
    revision: AtomicU64,
    // Each bucket's ways. It lives beside the lock rather than in the page,
    // so a probe loads it with the lock instead of after the page pointer.
    // Only written under `state`. Each entry packs a bucket's first way
    // (low nibble) and second way (high nibble); the second is vacant
    // whenever the first is. Either way can hold a file or a directory, in
    // either order: a colliding file's fill keeps a file in the first way
    // and takes a free way as the second (`file_fill_way`), a directory fill
    // can replace a file in either way (`directory_fill_way`), and retiring
    // the first way moves the second up (`Ways::remove`). A bucket holds at
    // most two directories, since a set has two directory pins.
    index: [AtomicU8; NAME_INDEX],
}

impl NameSet {
    const fn new() -> Self {
        Self {
            state: SpinLock::new(NameSlot {
                next_way: 0,
                directory_ways: [VACANT_WAY; 2],
                page: None,
            }),
            revision: AtomicU64::new(0),
            index: [const { AtomicU8::new(VACANT_BUCKET) }; NAME_INDEX],
        }
    }

    // Both namespace retirement and reclaim hold state while advancing the
    // revision. Walks can still validate their observations without the lock.
    fn bump_revision(&self) {
        let revision = self.revision.load(Ordering::Relaxed);
        self.revision.store(revision.wrapping_add(1), Ordering::Release);
    }

    /// Lock the set, requesting the bucket's index line before the lock's.
    fn lock(&self, bucket: usize) -> NameGuard<'_> {
        prefetch(&self.index[bucket]);
        NameGuard { index: &self.index, state: self.state.lock() }
    }
}

/// Request a line ahead of a dependent load. A hint only: it changes no
/// state and cannot fault.
#[inline(always)]
fn prefetch<T>(value: &T) {
    #[cfg(target_arch = "aarch64")]
    // SAFETY: PRFM is a hint with no architectural effect, and it cannot fault.
    unsafe {
        core::arch::asm!("prfm pldl1keep, [{}]", in(reg) core::ptr::from_ref(value),
            options(nostack, readonly, preserves_flags));
    }
    #[cfg(target_arch = "x86_64")]
    // SAFETY: PREFETCHT0 is a hint with no architectural effect, and it cannot fault.
    unsafe {
        core::arch::asm!("prefetcht0 [{}]", in(reg) core::ptr::from_ref(value),
            options(nostack, readonly, preserves_flags));
    }
    #[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
    let _ = value;
}

struct NameGuard<'a> {
    index: &'a [AtomicU8; NAME_INDEX],
    state: SpinLockGuard<'a, NameSlot>,
}

impl NameGuard<'_> {
    fn ways(&mut self) -> Option<Ways<'_>> {
        let slot = &mut *self.state;
        let page = slot.page.as_mut()?;
        Some(Ways {
            index: self.index,
            directory_ways: &mut slot.directory_ways,
            bindings: &mut page.bindings,
        })
    }
}

impl core::ops::Deref for NameGuard<'_> {
    type Target = NameSlot;
    fn deref(&self) -> &NameSlot {
        &self.state
    }
}

impl core::ops::DerefMut for NameGuard<'_> {
    fn deref_mut(&mut self) -> &mut NameSlot {
        &mut self.state
    }
}

struct NameSlot {
    next_way: usize,
    // Most recently used first. A successful hit moves its pin to the front.
    directory_ways: [u8; 2],
    page: Option<Page<NamePage>>,
}

impl NameSlot {
    fn holds_directories(&self) -> bool {
        self.directory_ways != [VACANT_WAY; 2]
    }
}

struct NamePage {
    bindings: [Option<Binding>; NAME_WAYS],
}

/// A set's index and pins with its resident page's bindings.
struct Ways<'a> {
    index: &'a [AtomicU8; NAME_INDEX],
    directory_ways: &'a mut [u8; 2],
    bindings: &'a mut [Option<Binding>; NAME_WAYS],
}

impl Ways<'_> {
    fn decode_way(way: u8) -> Option<usize> {
        (way != VACANT_WAY).then_some(usize::from(way))
    }

    fn entry(&self, bucket: usize) -> u8 {
        self.index[bucket].load(Ordering::Relaxed)
    }

    fn set_entry(&self, bucket: usize, value: u8) {
        self.index[bucket].store(value, Ordering::Relaxed);
    }

    fn way(&self, bucket: usize) -> Option<usize> {
        Self::decode_way(self.entry(bucket) & WAY_MASK)
    }

    fn alternate_way(&self, bucket: usize) -> Option<usize> {
        Self::decode_way(self.entry(bucket) >> 4)
    }

    fn find_way(
        &self,
        bucket: usize,
        allow_alias: bool,
        mut matches: impl FnMut(&Binding) -> bool,
    ) -> Option<usize> {
        let way = self.way(bucket)?;
        if self.bindings[way].as_ref().is_some_and(&mut matches) {
            return Some(way);
        }
        // The second way holds a directory or, since a file fill keeps a
        // colliding file there (`file_fill_way`), a file. A caller that
        // cannot name a directory skips only a directory there.
        let alternate = self.alternate_way(bucket)?;
        let binding = self.bindings[alternate].as_ref()?;
        if (allow_alias || matches!(binding.child, Handle::File(_))) && matches(binding) {
            return Some(alternate);
        }
        None
    }

    fn touch_directory(&mut self, way: usize) {
        if self.directory_ways[1] == way as u8 {
            self.directory_ways.swap(0, 1);
        }
    }

    fn remove(&mut self, way: usize) {
        if let Some(binding) = self.bindings[way].take() {
            let bucket = usize::from(binding.bucket);
            let index = self.entry(bucket);
            if index & WAY_MASK == way as u8 {
                self.set_entry(bucket, (index >> 4) | (VACANT_WAY << 4));
            } else {
                self.set_entry(bucket, (index & WAY_MASK) | (VACANT_WAY << 4));
            }
            if matches!(binding.child, Handle::Directory(_)) {
                if self.directory_ways[0] == way as u8 {
                    *self.directory_ways = [self.directory_ways[1], VACANT_WAY];
                } else {
                    self.directory_ways[1] = VACANT_WAY;
                }
            }
        }
    }

    fn insert(&mut self, way: usize, binding: Binding) {
        let bucket = usize::from(binding.bucket);
        let index = self.entry(bucket);
        if index & WAY_MASK == VACANT_WAY {
            self.set_entry(bucket, (index & !WAY_MASK) | way as u8);
        } else {
            debug_assert_eq!(index >> 4, VACANT_WAY);
            self.set_entry(bucket, (index & WAY_MASK) | ((way as u8) << 4));
        }
        if matches!(binding.child, Handle::Directory(_)) {
            debug_assert_eq!(self.directory_ways[1], VACANT_WAY);
            *self.directory_ways = [way as u8, self.directory_ways[0]];
        }
        self.bindings[way] = Some(binding);
    }

    fn file_or_free_way(&self, next_way: usize) -> usize {
        self.bindings.iter().position(Option::is_none).unwrap_or_else(|| {
            (0..NAME_WAYS)
                .map(|offset| (next_way + offset) % NAME_WAYS)
                .find(|&way| !self.directory_ways.contains(&(way as u8)))
                .expect("there are ways outside the directory pins")
        })
    }

    fn directory_fill_way(
        &mut self,
        bucket: usize,
        parent: InodeKey,
        name: &[u8],
        next_way: usize,
    ) -> usize {
        if let Some(way) = self.find_way(bucket, true, |entry| entry.names(parent, name)) {
            if self.directory_ways.contains(&(way as u8)) {
                return way;
            }
        }
        // Reuse a file's bucket when different name types collide. A file can
        // hold the second way behind a directory (`file_fill_way` keeps a
        // colliding file there, and `remove` moves the second way up), and
        // `insert` needs that way vacant.
        let pins = *self.directory_ways;
        let file = [self.way(bucket), self.alternate_way(bucket)]
            .into_iter()
            .flatten()
            .find(|&way| !pins.contains(&(way as u8)));
        if let Some(lru) = Self::decode_way(self.directory_ways[1]) {
            if let Some(file) = file {
                self.remove(lru);
                return file;
            }
            return lru;
        }
        file.unwrap_or_else(|| self.file_or_free_way(next_way))
    }

    fn file_fill_way(
        &mut self,
        bucket: usize,
        parent: InodeKey,
        name: &[u8],
        view: View,
        next_way: usize,
    ) -> Option<usize> {
        let Some(way) = self.way(bucket) else {
            return Some(self.file_or_free_way(next_way));
        };
        if !self.directory_ways.contains(&(way as u8)) {
            // The name's own file binding, current or not, is replaced in place.
            let own = self.find_way(bucket, true, |entry| entry.names(parent, name))
                .filter(|&own| !self.directory_ways.contains(&(own as u8)));
            if let Some(own) = own {
                return Some(own);
            }
            // Another file of this view holds the bucket's first way. Keep it
            // and take a free way as the bucket's second, if both are free:
            // a full set still replaces the first way's file.
            let other_file = self.bindings[way].as_ref().is_some_and(|entry| entry.view == view);
            if other_file && self.alternate_way(bucket).is_none() {
                if let Some(free) = self.bindings.iter().position(Option::is_none) {
                    return Some(free);
                }
            }
            return Some(way);
        }
        if self.find_way(bucket, true, |entry| {
            entry.view.topology == view.topology
                && (entry.parent.mount != parent.mount || entry.view == view)
                && !entry.names(parent, name)
        }).is_some() {
            // A directory of this view holds the bucket: the file takes the
            // bucket's other way, from a file or from the free ones.
            return match self.alternate_way(bucket) {
                Some(way) => (!self.directory_ways.contains(&(way as u8))).then_some(way),
                None => self.bindings.iter().position(Option::is_none),
            };
        }
        if let Some(alternate) = self.alternate_way(bucket) {
            self.remove(alternate);
        }
        Some(way)
    }
}

impl NameGuard<'_> {
    fn find(
        &mut self,
        bucket: usize,
        key: InodeKey,
        incarnation: u64,
        name: &[u8],
        view: View,
    ) -> Option<&Binding> {
        #[cfg(all(target_arch = "aarch64", feature = "profile"))]
        crate::profile::tally(crate::profile::TALLY_NAME_PROBE);
        let mut ways = self.ways()?;
        let way = ways.find_way(bucket, true, |entry| {
            #[cfg(test)]
            cost_test::record(cost_test::Event::NameLookupProbe);
            entry.view == view && entry.incarnation == incarnation && entry.names(key, name)
        })?;
        ways.touch_directory(way);
        let Ways { bindings, .. } = ways;
        bindings[way].as_ref()
    }
}

struct Attributes {
    key: InodeKey,
    view: View,
    generation: u64,
    touch: Option<TouchVersion>,
    value: NodeAttrs,
}

impl Attributes {
    fn current(&self, generation: u64) -> bool {
        self.generation == generation
            && self.touch.as_ref().is_none_or(TouchVersion::current)
    }
}

/// The clock belongs to the backend notification, separate from the VNode.
/// Stream events advance it while holding the FIFO or process-manager lock.
pub(crate) trait TouchClock: Send + Sync {
    fn generation(&self) -> u64;
}

pub(crate) struct TouchVersion {
    clock: Arc<dyn TouchClock>,
    generation: u64,
}

impl TouchVersion {
    pub(crate) fn capture(clock: Arc<dyn TouchClock>) -> Self {
        Self {
            generation: clock.generation(),
            clock,
        }
    }

    fn current(&self) -> bool {
        self.clock.generation() == self.generation
    }
}

pub(crate) struct AttrSnapshot {
    pub value: NodeAttrs,
    pub touch: Option<TouchVersion>,
    pub cacheable: bool,
}

type AttrPage = Page<[Option<Attributes>; ATTR_WAYS]>;

struct AttrSet {
    // Writers can retire an observation without locking or faulting in a
    // backing page. A concurrent fill still carries the generation it read.
    generations: [AtomicU64; ATTR_WAYS],
    attrs: SpinLock<Option<AttrPage>>,
}

impl AttrSet {
    const fn new() -> Self {
        Self {
            generations: [const { AtomicU64::new(0) }; ATTR_WAYS],
            attrs: SpinLock::new(None),
        }
    }
}

/// The attribute and name sets, one of each per set index.
struct Sets {
    attrs: &'static [AttrSet],
    names: &'static [NameSet],
    next_instance: AtomicU64,
}

/// The sets that a cache uses, and its slots for closed files: the kernel has one table.
#[cfg(not(test))]
#[derive(Clone, Copy, PartialEq, Eq)]
struct Table;

#[cfg(not(test))]
static SETS: spin::Once<Sets> = spin::Once::new();

#[cfg(not(test))]
impl Table {
    fn initialized() -> Self {
        SETS.call_once(|| {
            crate::memory::kmem::register_shrinker(&SHRINKER);
            Sets::new()
        });
        Self
    }

    fn current() -> Self {
        Self
    }

    #[inline(always)]
    fn sets(self) -> Option<&'static Sets> {
        SETS.get()
    }

    #[inline(always)]
    fn closed(self) -> &'static ClosedSlots {
        &CLOSED
    }
}

/// A host check has a table for each test.
#[cfg(test)]
#[path = "../../../../tools/vfs-host-tests/src/path_cache_table.rs"]
mod table;
#[cfg(test)]
use table::Table;

static MIN_ATTR_SLOTS: [AttrSet; 1] = [AttrSet::new()];
static MIN_NAME_SLOTS: [NameSet; 1] = [NameSet::new()];

impl Table {
    #[inline(always)]
    fn attr_slots(self) -> &'static [AttrSet] {
        self.sets().map_or(&[], |sets| sets.attrs)
    }

    #[inline(always)]
    fn name_slots(self) -> &'static [NameSet] {
        self.sets().map_or(&[], |sets| sets.names)
    }
}

fn cache_index(hash: u64, sets: usize, ways: usize) -> (usize, usize) {
    let index = hash as usize % (sets * ways);
    (index / ways, index % ways)
}

impl InodeKey {
    fn hash(self) -> u64 {
        let hash = self.ino ^ self.mount.rotate_left(32);
        let hash = (hash ^ (hash >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
        hash ^ (hash >> 27)
    }

    fn attrs(self) -> (&'static AttrSet, usize) {
        // Consecutive inode numbers occupy consecutive records. Fold in the
        // high namespace bits and start each mount at a different offset.
        let hash = (self.ino ^ (self.ino >> 32))
            .wrapping_add(self.mount.wrapping_mul(0x9e3779b97f4a7c15));
        let slots = self.table.attr_slots();
        let (set, way) = cache_index(hash, slots.len(), ATTR_WAYS);
        (&slots[set], way)
    }

    fn name(self, name: &[u8]) -> (&'static NameSet, usize) {
        let mut hash = self.hash();
        for &byte in name {
            hash = (hash ^ u64::from(byte)).wrapping_mul(0x100000001b3);
        }
        let slots = self.table.name_slots();
        let (set, bucket) = cache_index(hash ^ (hash >> 32), slots.len(), NAME_INDEX);
        (&slots[set], bucket)
    }
}

/// A file that its last reader closed or its last process ran, held for the next open. Its handle goes
/// only under the lock of its slot, by whoever takes it out. So once
/// `PathCache::forget_closed` had that lock, the handle's count is that of the
/// file's true users, wherever the file was. A backend asks that count, after
/// that call, before an edit that takes a name from the file.
struct Closed {
    key: InodeKey,
    node: Arc<VNode>,
}

pub(crate) const CLOSED_FILES: usize = 128;
type ClosedSlots = [SpinLock<Option<Closed>>; CLOSED_FILES];
const NO_CLOSED: ClosedSlots = [const { SpinLock::new(None) }; CLOSED_FILES];
#[cfg(not(test))]
static CLOSED: ClosedSlots = NO_CLOSED;

fn closed_slot(key: InodeKey) -> &'static SpinLock<Option<Closed>> {
    &key.table.closed()[(key.ino.wrapping_add(key.mount.wrapping_mul(0x9e3779b97f4a7c15)) as usize) % CLOSED_FILES]
}

/// A descriptor that could only read `node` is closing, or its last mapping or
/// the process that ran it lets go of it. Hold the file for the next open if nobody else does and the cache knows that a name leads to it.
/// An edit retires the attributes and then takes the file from its slot, both
/// after the check here or both seen by it, since the check holds the slot.
pub(crate) fn keep_closed(node: &Arc<VNode>) {
    if Arc::strong_count(node) != 1 || node.readahead_windows.load(Ordering::Acquire) {
        return;
    }
    let Some(cache) = node.filesystem.pathname_cache(node.ino) else { return };
    let key = cache.key(node.ino);
    let mut slot = closed_slot(key).lock();
    let named = cache.view().and_then(|view| {
        cache.probe_attrs_with(key, view, |attrs| attrs.kind == NodeKind::Regular && attrs.nlink != 0).0
    });
    if named != Some(true) || !cache.keeps.load(Ordering::Acquire) || RELEASING.load(Ordering::Acquire) {
        return;
    }
    *slot = Some(Closed { key, node: node.clone() });
}

/// Let go of `node` if it is held as a closed file.
pub(crate) fn forget_closed(node: &VNode) {
    if let Some(cache) = node.filesystem.pathname_cache(node.ino) {
        cache.forget_closed(node.ino);
    }
}

/// Let go of all files and directories that only the cache holds. Returns the pages
/// that came free. One that goes can take its filesystem's locks and wake a thread, and
/// an allocation can be under any of these locks, the scheduler's too. So `shrink` keeps
/// them, and the page daemon calls this after a look that freed nothing.
pub(crate) fn release_held() -> usize {
    let table = Table::current();
    release_closed(table, |_| true);
    let mut freed = 0;
    for set in table.name_slots() {
        let mut slot = set.state.lock();
        if slot.holds_directories() {
            freed += release_names(set, &mut slot);
        }
    }
    freed
}

/// Let go of the closed files that `matches` names.
fn release_closed(table: Table, matches: impl Fn(&InodeKey) -> bool) {
    for slot in table.closed() {
        slot.lock().take_if(|closed| matches(&closed.key));
    }
}

/// Shared by a backend's cache readers and mutation exclusion. Mount-table
/// aliases of the same backend use the same instance; mount crossings are
/// still resolved by namei against the live table.
pub struct PathCache {
    table: Table,
    mount: usize,
    instance: u64,
    revision: AtomicU64,
    /// Whether closed files are held: until the mount fails.
    keeps: AtomicBool,
}

impl PathCache {
    pub(crate) fn new(mount: usize) -> Self {
        let table = Table::initialized();
        Self {
            table,
            mount,
            instance: table.sets().map_or(0, |sets| sets.next_instance.fetch_add(1, Ordering::Relaxed)),
            revision: AtomicU64::new(0),
            keeps: AtomicBool::new(true),
        }
    }

    /// Let go of `ino` if it is held as a closed file, or wait until whoever
    /// lets go of it has. Its release reaches the backend as the close would have.
    pub(crate) fn forget_closed(&self, ino: u64) {
        let key = self.key(ino);
        closed_slot(key).lock().take_if(|closed| closed.key == key);
    }

    fn key(&self, ino: u64) -> InodeKey {
        InodeKey {
            table: self.table,
            mount: self.instance,
            ino,
        }
    }

    fn view(&self) -> Option<View> {
        let mount_revision = self.revision.load(Ordering::Acquire);
        (mount_revision & DETACHED == 0).then(|| View {
            mount_revision,
            topology: TOPOLOGY.load(Ordering::Acquire),
        })
    }

    /// The mount failed: what its files were is no answer any more, and nobody
    /// but their users may hold them.
    pub(crate) fn invalidate_view(&self) {
        self.revision.fetch_add(1, Ordering::Release);
        self.keeps.store(false, Ordering::Release);
        release_closed(self.table, |key| key.mount == self.instance);
        Counter::ViewInvalidation.increment();
    }

    pub(crate) fn invalidate_attrs(&self, ino: u64) {
        #[cfg(test)]
        work_test::record(work_test::Work::RetireAttrs(ino));
        let (set, way) = self.key(ino).attrs();
        set.generations[way].fetch_add(1, Ordering::Release);
        Counter::Invalidation.increment();
        #[cfg(any(test, feature = "profile"))]
        site(Site::Attrs);
    }

    /// Invalidate a writer's old snapshot and refresh its resident record
    /// when the writer supplies a complete attribute snapshot.
    pub(crate) fn replace_attrs(&self, ino: u64, snapshot: Option<AttrSnapshot>) {
        let Some(snapshot) = snapshot.filter(|snapshot| {
            snapshot.cacheable && snapshot.value.nlink != 0
                && snapshot.touch.as_ref().is_none_or(TouchVersion::current)
        }) else {
            self.invalidate_attrs(ino);
            return;
        };
        #[cfg(test)]
        work_test::record(work_test::Work::RetireAttrs(ino));
        let key = self.key(ino);
        let (set, way) = key.attrs();
        #[cfg(test)]
        cost_test::record(cost_test::Event::AttrRetireLock);
        let mut page = set.attrs.lock();
        // The caller looks afterwards for what a retirement before this one was for.
        let generation = set.generations[way].fetch_add(1, Ordering::AcqRel).wrapping_add(1);
        if let Some(entries) = page.as_mut() {
            #[cfg(test)]
            cost_test::record(cost_test::Event::AttrRetireProbe);
            if let Some(record) = entries[way].as_mut().filter(|record| {
                record.key == key && self.view() == Some(record.view)
            }) {
                record.value = snapshot.value;
                record.touch = snapshot.touch;
                record.generation = generation;
            }
        }
        Counter::Invalidation.increment();
        #[cfg(any(test, feature = "profile"))]
        site(Site::Replace);
    }

    pub(crate) fn touch_invalidated() {
        Counter::Invalidation.increment();
        #[cfg(any(test, feature = "profile"))]
        site(Site::Touch);
    }

    /// A new VNode can produce touches. Move the cached inode's clock with
    /// it and reject fills which observed the previous source under exclusion.
    pub(crate) fn opened(&self, ino: u64, touch: TouchVersion) {
        let key = self.key(ino);
        let (set, way) = key.attrs();
        let mut page = set.attrs.lock();
        let previous = set.generations[way].fetch_add(1, Ordering::Release);
        if let Some(attrs) = page.as_mut().and_then(|entries| entries[way].as_mut())
            .filter(|attrs| attrs.key == key && attrs.current(previous))
        {
            attrs.touch = Some(touch);
            attrs.generation = previous.wrapping_add(1);
        }
    }

    fn probe_attrs(&self, key: InodeKey, view: View) -> (Option<NodeAttrs>, u64) {
        self.probe_attrs_with(key, view, |attrs| *attrs)
    }

    /// `probe_attrs` into the caller's `room`. The attributes are 17 words, and x86-64 takes
    /// about 10 ns to pass that many on, so a lookup of several functions copies them once.
    fn probe_attrs_into<'a>(&self, key: InodeKey, view: View, room: &'a mut MaybeUninit<NodeAttrs>) -> Option<&'a NodeAttrs> {
        self.probe_attrs_with(key, view, |attrs| &*room.write(*attrs)).0
    }

    /// The attributes that a search of a directory goes by, or None for one that is removed
    /// or no directory, and the generation that retires them.
    fn probe_search(&self, key: InodeKey, view: View) -> (Option<super::InodeAttrs>, u64) {
        let live = |attrs: &NodeAttrs| (attrs.kind == NodeKind::Directory && attrs.nlink != 0).then_some(attrs.attrs);
        let (attrs, generation) = self.probe_attrs_with(key, view, live);
        (attrs.flatten(), generation)
    }

    fn probe_attrs_with<R>(&self, key: InodeKey, view: View, read: impl FnOnce(&NodeAttrs) -> R) -> (Option<R>, u64) {
        #[cfg(all(target_arch = "aarch64", feature = "profile"))]
        crate::profile::tally(crate::profile::TALLY_ATTR_PROBE);
        #[cfg(test)]
        work_test::record(work_test::Work::ReadAttrs(key.ino));
        #[cfg(test)]
        cost_test::record(cost_test::Event::AttrLookup);
        let (set, way) = key.attrs();
        #[cfg(test)]
        cost_test::record(cost_test::Event::AttrProbeLock);
        let page = set.attrs.lock();
        let generation = set.generations[way].load(Ordering::Acquire);
        let value = page.as_ref()
            .and_then(|entries| {
                #[cfg(test)]
                cost_test::record(cost_test::Event::AttrSlot);
                entries[way].as_ref()
            })
            .filter(|attrs| attrs.key == key && attrs.view == view && attrs.current(generation))
            .map(|attrs| read(&attrs.value));
        (value, generation)
    }

    /// Called under backend exclusion before an entry can cease to name its
    /// old child. For rmdir, release the cache's own pin before counting the
    /// application's directory references. File unlink skips a directory in
    /// the second index position, not a file.
    pub(crate) fn invalidate_name(&self, dir: u64, name: &[u8], allow_directory_alias: bool) {
        #[cfg(test)]
        work_test::record(work_test::Work::RetireName(dir));
        let key = self.key(dir);
        let (set, bucket) = key.name(name);
        #[cfg(test)]
        cost_test::record(cost_test::Event::NameRetireLock);
        let mut slot = set.lock(bucket);
        set.bump_revision();
        if let Some(mut ways) = slot.ways() {
            let way = ways.find_way(bucket, allow_directory_alias, |entry| {
                #[cfg(test)]
                cost_test::record(cost_test::Event::NameRetireProbe);
                entry.names(key, name)
            });
            if let Some(way) = way {
                ways.remove(way);
            }
        }
        Counter::Invalidation.increment();
        #[cfg(any(test, feature = "profile"))]
        site(Site::Name);
    }

    /// Let go of directory `ino`, the root of a mount that has gone, which
    /// `cached_anchor` holds: rmdir can remove it now.
    pub(crate) fn forget_anchor(&self, ino: u64) {
        self.invalidate_name(ino, b"", true);
    }

    /// After registry removal, stop old walks from repopulating this cache
    /// and release its handles while the removed backend is still alive.
    pub fn detach(&self, id: usize) {
        if self.mount != id {
            return;
        }
        self.revision.fetch_or(DETACHED, Ordering::Release);
        Counter::ViewInvalidation.increment();
        release_closed(self.table, |key| key.mount == self.instance);
        for set in self.table.name_slots() {
            let mut slot = set.lock(0);
            if let Some(mut ways) = slot.ways() {
                for way in 0..NAME_WAYS {
                    if ways.bindings[way].as_ref().is_some_and(|entry| entry.parent.mount == self.instance) {
                        ways.remove(way);
                    }
                }
            }
        }
        for slot in self.table.attr_slots() {
            let mut page = slot.attrs.lock();
            for entry in page.iter_mut().flat_map(|page| page.iter_mut()) {
                if entry
                    .as_ref()
                    .is_some_and(|attrs| attrs.key.mount == self.instance)
                {
                    *entry = None;
                }
            }
        }
    }

    pub(crate) fn getattr(
        &self,
        ino: u64,
        read: impl FnOnce() -> Result<AttrSnapshot, Errno>,
    ) -> Result<NodeAttrs, Errno> {
        let key = self.key(ino);
        let Some(view) = self.view() else {
            return read().map(|attrs| attrs.value);
        };
        let (cached, generation) = self.probe_attrs(key, view);
        if let Some(attrs) = cached {
            return Ok(attrs);
        }

        let snapshot = read()?;
        let value = snapshot.value;
        // The last real reference to an orphan can close without a namespace
        // edit. Its attributes remain an answer only while it is pinned.
        if value.nlink == 0 {
            return Ok(value);
        }
        self.fill_attrs(key, view, generation, snapshot);
        Ok(value)
    }

    pub(crate) fn attrs_for_directory_open(&self, ino: u64) -> Option<NodeAttrs> {
        self.probe_attrs(self.key(ino), self.view()?).0
    }

    /// Take the versions under namespace exclusion. The caller can then
    /// release that exclusion before allocating pages or filling the sets.
    pub(crate) fn capture_created<'a>(
        &'a self,
        dir: u64,
        incarnation: u64,
        name: &[u8],
        ino: u64,
    ) -> Option<Created<'a>> {
        if name.len() > MAX_NAME {
            return None;
        }
        let view = self.view()?;
        let parent = self.key(dir);
        let name_revision = parent.name(name).0.revision.load(Ordering::Acquire);
        let (set, way) = self.key(ino).attrs();
        let attr_generation = set.generations[way].load(Ordering::Acquire);
        Some(Created { cache: self, parent, incarnation, view, name_revision, attr_generation })
    }

    fn fill_attrs(&self, key: InodeKey, view: View, generation: u64, snapshot: AttrSnapshot) {
        #[cfg(test)]
        work_test::record(work_test::Work::FillAttrs(key.ino));
        #[cfg(test)]
        cost_test::record(cost_test::Event::Fill);
        if !snapshot.cacheable {
            return;
        }
        let (set, way) = key.attrs();
        let current_generation = &set.generations[way];
        #[cfg(test)]
        cost_test::record(cost_test::Event::AttrFillLock);
        let mut entries = set.attrs.lock();
        if entries.is_none() {
            drop(entries);
            let Some(_allocating) = Allocating::begin() else {
                return;
            };
            let Ok(page) = Page::try_new([const { None }; ATTR_WAYS]) else {
                return;
            };
            #[cfg(test)]
            cost_test::record(cost_test::Event::AttrFillLock);
            entries = set.attrs.lock();
            if entries.is_none()
                && current_generation.load(Ordering::Acquire) == generation
                && !RELEASING.load(Ordering::Acquire)
            {
                *entries = Some(page);
                RESIDENT.fetch_add(1, Ordering::Relaxed);
            }
        }
        if current_generation.load(Ordering::Acquire) != generation
            || self.view() != Some(view)
            || snapshot
                .touch
                .as_ref()
                .is_some_and(|touch| !touch.current())
        {
            return;
        }
        let Some(entries) = entries.as_mut() else {
            return;
        };
        entries[way] = Some(Attributes {
            key,
            view,
            generation,
            touch: snapshot.touch,
            value: snapshot.value,
        });
    }
}

pub(crate) struct Created<'a> {
    cache: &'a PathCache,
    parent: InodeKey,
    incarnation: u64,
    view: View,
    name_revision: u64,
    attr_generation: u64,
}

impl Created<'_> {
    pub(crate) fn publish(self, name: &[u8], node: &Arc<VNode>, snapshot: AttrSnapshot) {
        fill_name(
            self.cache, self.parent, self.incarnation, name, self.view,
            self.name_revision, node, snapshot.value.kind,
        );
        self.cache.fill_attrs(self.cache.key(node.ino), self.view, self.attr_generation, snapshot);
    }
}

/// Retire cached observations when the registry publishes a namespace change.
pub fn topology_changed() {
    TOPOLOGY.fetch_add(1, Ordering::Release);
    Counter::ViewInvalidation.increment();
}

pub fn topology() -> u64 {
    TOPOLOGY.load(Ordering::Acquire)
}

#[cfg(not(test))]
static SHRINKER: crate::memory::kmem::Shrinker = crate::memory::kmem::Shrinker::new(
    "vfs-path-cache",
    25,
    || RESIDENT.load(Ordering::Relaxed),
    |target, _| shrink(target),
);

/// Release all that is not in use (/proc/sys/vm/drop_caches).
#[cfg(not(test))]
pub fn forget() {
    release_held();
    shrink(usize::MAX);
}

fn release_names(set: &NameSet, slot: &mut NameSlot) -> usize {
    set.bump_revision();
    let freed = usize::from(slot.page.take().is_some());
    if freed != 0 {
        // The index and pins describe the released bindings.
        for entry in &set.index {
            entry.store(VACANT_BUCKET, Ordering::Relaxed);
        }
        slot.directory_ways = [VACANT_WAY; 2];
    }
    RESIDENT.fetch_sub(freed, Ordering::Relaxed);
    freed
}

fn release_attrs(set: &AttrSet, page: &mut Option<AttrPage>) -> usize {
    for generation in &set.generations {
        generation.fetch_add(1, Ordering::Release);
    }
    let freed = usize::from(page.take().is_some());
    RESIDENT.fetch_sub(freed, Ordering::Relaxed);
    freed
}

pub(crate) fn shrink(target: usize) -> usize {
    static CURSOR: AtomicUsize = AtomicUsize::new(0);
    let table = Table::current();
    let attr_slots = table.attr_slots();
    let sets = attr_slots.len();
    let steps = target.saturating_add(32).min(2 * sets);
    let start = CURSOR.fetch_add(steps, Ordering::Relaxed);
    let mut freed = 0;
    for offset in 0..steps {
        if freed >= target {
            break;
        }
        let index = start.wrapping_add(offset) % (2 * sets);
        if index < sets {
            let set = &table.name_slots()[index];
            if let Some(mut slot) = set.state.try_lock().filter(|slot| !slot.holds_directories()) {
                // Its references to files are weak. Detach takes the same lock
                // before it can drop its filesystem reference.
                freed += release_names(set, &mut slot);
            }
        } else {
            let set = &attr_slots[index - sets];
            if let Some(mut page) = set.attrs.try_lock() {
                freed += release_attrs(set, &mut page);
            }
        }
    }
    freed
}

/// Release cache pages and their directory pins for a suite memory reading.
pub fn release(drain_pins: impl FnOnce() -> bool) -> bool {
    if RELEASING.swap(true, Ordering::SeqCst) {
        return false;
    }
    if ALLOCATING.load(Ordering::SeqCst) != 0 {
        RELEASING.store(false, Ordering::Release);
        return false;
    }
    let table = Table::current();
    release_closed(table, |_| true);
    for set in table.name_slots() {
        release_names(set, &mut set.state.lock());
    }
    for set in table.attr_slots() {
        release_attrs(set, &mut set.attrs.lock());
    }
    let complete = drain_pins();
    RELEASING.store(false, Ordering::Release);
    complete
}

/// How many closed files are kept for the next open.
pub fn closed_files() -> usize {
    Table::current().closed().iter().filter(|slot| slot.lock().is_some()).count()
}

/// How many names are kept, and how many of them belong to a directory that is kept
/// with its name. The rest goes as soon as its memory is asked for. A set that is being
/// changed counts as it was found.
pub fn names() -> (usize, usize) {
    let (mut all, mut held) = (0, 0);
    for set in Table::current().name_slots() {
        let ways = |bucket: &AtomicU8| {
            let bucket = bucket.load(Ordering::Relaxed);
            [bucket & WAY_MASK, bucket >> 4].into_iter().filter(|&way| way != VACANT_WAY).count()
        };
        let here = set.index.iter().map(ways).sum();
        let pins = set.state.lock().directory_ways;
        all += here;
        held += pins.into_iter().filter(|&way| way != VACANT_WAY).count().min(here);
    }
    (all, held)
}

pub fn counters() -> (u64, u64, u64, u64) {
    (
        Counter::Hit.total(),
        Counter::Miss.total(),
        Counter::Invalidation.total(),
        Counter::ViewInvalidation.total(),
    )
}

#[derive(Clone, Copy)]
pub(crate) enum OpenCache {
    Fill,
    // An edit will retire its parent's attributes. Keep directory pins and
    // use any current attributes, but don't install a snapshot on a miss.
    FillNames,
    ExistingOnly,
    // An O_CREAT open's final name (docs/plans/breenfs-v2/rig-check-3.md):
    // a hit is used as by `Fill`, and a miss in a cached directory is
    // reported absent without asking the filesystem. The caller's create
    // decides under the filesystem's own exclusion, and an EEXIST there
    // sends the open back through a full lookup.
    Probe,
}

impl OpenCache {
    pub(crate) fn attrs(self, fs: &dyn FileSystem, ino: u64) -> Result<NodeAttrs, Errno> {
        match self {
            Self::Fill | Self::Probe => fs.getattr(ino),
            Self::FillNames | Self::ExistingOnly => fs.getattr_for_directory_open(ino),
        }
    }
}

fn uncached(parent: &VNode, name: &[u8], policy: OpenCache) -> Result<Option<(Arc<VNode>, NodeAttrs)>, Errno> {
    let fs = &parent.filesystem;
    #[cfg(test)]
    cost_test::record(cost_test::Event::BackendLookup);
    match fs.lookup_open(parent, name) {
        Ok(node) => {
            let attrs = policy.attrs(fs.as_ref(), node.ino)?;
            Ok(Some((node, attrs)))
        }
        Err(Errno(ENOENT)) => Ok(None),
        Err(error) => Err(error),
    }
}

// A mount anchor has no incoming name in this filesystem. The empty key is
// reserved for these pins, and carries the same topology and reclaim rules.
// It is a directory of the filesystem, whichever mount shows it: the caller
// knows through which one it came, and that one's flags and covers apply.
pub fn cached_anchor(fs: &dyn FileSystem, ino: u64) -> Option<Arc<VNode>> {
    let cache = fs.pathname_cache(ino)?;
    let key = cache.key(ino);
    let view = cache.view()?;
    let (set, bucket) = key.name(b"");
    set.lock(bucket).find(bucket, key, 0, b"", view)?.child.open()
}

pub(crate) fn open_anchor(fs: &dyn FileSystem, ino: u64, policy: OpenCache) -> Result<(Arc<VNode>, NodeAttrs), Errno> {
    let with_attrs = |node: Arc<VNode>| {
        let attrs = policy.attrs(node.filesystem.as_ref(), node.ino)?;
        Ok((node, attrs))
    };
    let Some(cache) = fs.pathname_cache(ino) else {
        return with_attrs(fs.open(ino)?);
    };
    let key = cache.key(ino);
    let Some(view) = cache.view() else {
        return with_attrs(fs.open(ino)?);
    };
    let (set, bucket) = key.name(b"");
    let (node, revision) = {
        let mut slot = set.lock(bucket);
        let node = slot.find(bucket, key, 0, b"", view).and_then(|entry| entry.child.open());
        (node, set.revision.load(Ordering::Relaxed))
    };
    if let Some(node) = node {
        return with_attrs(node);
    }
    let (node, attrs) = with_attrs(fs.open(ino)?)?;
    if !matches!(policy, OpenCache::ExistingOnly) && attrs.kind == NodeKind::Directory {
        fill_name(cache, key, 0, b"", view, revision, &node, NodeKind::Directory);
    }
    Ok((node, attrs))
}

pub fn cached_attrs(node: &VNode) -> Option<NodeAttrs> {
    let cache = node.filesystem.pathname_cache(node.ino)?;
    cache.probe_attrs(cache.key(node.ino), cache.view()?).0
}

/// What a search of directory `node` goes by (`probe_search`).
pub fn cached_search_attrs(node: &VNode) -> Option<super::InodeAttrs> {
    let cache = node.filesystem.pathname_cache(node.ino)?;
    cache.probe_search(cache.key(node.ino), cache.view()?).0
}

#[derive(Clone, Copy)]
pub struct Observation {
    version: &'static AtomicU64,
    observed: u64,
}

impl Observation {
    pub fn current(self) -> bool {
        self.version.load(Ordering::Acquire) == self.observed
    }
}

pub fn node_view(node: &VNode) -> Option<View> {
    filesystem_view(node.filesystem.as_ref(), node.ino)
}

/// Whether both are looked up in one cache, and so have one view.
pub fn same_cache(a: &VNode, b: &VNode) -> bool {
    let instance = |node: &VNode| node.filesystem.pathname_cache(node.ino).map(|cache| cache.instance);
    instance(a).is_some_and(|a| Some(a) == instance(b))
}

/// The view of the tree that holds `ino`.
pub fn filesystem_view(fs: &dyn FileSystem, ino: u64) -> Option<View> {
    fs.pathname_cache(ino)?.view()
}

/// What a directory's entries were read under. Every edit of a directory
/// retires its attributes, also one that leaves them equal, and so ends this.
/// An edit of another inode can end it too, but a touch of its times does not.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct DirectoryVersion {
    view: View,
    generation: u64,
}

/// The version of `dir` now, without a lock, or none if its filesystem does
/// not report its edits here.
pub fn directory_version(dir: &VNode) -> Option<DirectoryVersion> {
    let cache = dir.filesystem.pathname_cache(dir.ino)?;
    let view = cache.view()?;
    let (set, way) = cache.key(dir.ino).attrs();
    Some(DirectoryVersion { view, generation: set.generations[way].load(Ordering::Acquire) })
}

/// Remember a directory's search attributes and the generation which
/// retires them. Timestamp touches do not change its mode, owner or links.
pub fn cached_search(node: &VNode, view: View) -> Option<(super::InodeAttrs, Observation)> {
    let cache = node.filesystem.pathname_cache(node.ino)?;
    let key = cache.key(node.ino);
    let (attrs, observed) = cache.probe_search(key, view);
    let attrs = attrs?;
    let (set, way) = key.attrs();
    Some((attrs, Observation { version: &set.generations[way], observed }))
}

/// Observe a cached directory binding. The pin is valid independently of
/// whether this name still leads to it. A prefix also keeps the revision.
pub fn cached_directory(
    parent: &VNode,
    name: &[u8],
    view: View,
) -> Option<(Arc<VNode>, Observation)> {
    let cache = parent.filesystem.pathname_cache(parent.ino)?;
    let key = cache.key(parent.ino);
    let (slot, bucket) = key.name(name);
    let mut state = slot.lock(bucket);
    let entry = state.find(bucket, key, parent.incarnation, name, view)?;
    let Handle::Directory(child) = &entry.child else { return None };
    let observed = slot.revision.load(Ordering::Relaxed);
    Some((child.clone(), Observation { version: &slot.revision, observed }))
}

/// Cache-only step for a metadata walk. Intermediate directories keep a pin
/// for the next step. The terminal entry is just an attribute snapshot, in `room`.
pub fn cached_step<'a>(
    parent: &VNode,
    name: &[u8],
    terminal: bool,
    room: &'a mut MaybeUninit<NodeAttrs>,
) -> Option<(Option<Arc<VNode>>, &'a NodeAttrs)> {
    #[cfg(all(target_arch = "aarch64", feature = "profile"))]
    let mut lap = crate::profile::Lap::start();
    let cache = parent.filesystem.pathname_cache(parent.ino)?;
    let key = cache.key(parent.ino);
    let view = cache.view()?;
    let (slot, bucket) = key.name(name);
    let (revision, ino, child) = {
        let mut state = slot.lock(bucket);
        let revision = slot.revision.load(Ordering::Relaxed);
        let entry = state.find(bucket, key, parent.incarnation, name, view)?;
        let child = if terminal { None } else { Some(entry.child.open()?) };
        (revision, entry.ino, child)
    };
    #[cfg(all(target_arch = "aarch64", feature = "profile"))]
    lap.lap(crate::profile::WORK_STEP_NAME);
    let attrs = cache.probe_attrs_into(cache.key(ino), view, room)?;
    if slot.revision.load(Ordering::Acquire) == revision && cache.view() == Some(view) {
        Counter::Hit.increment();
        #[cfg(all(target_arch = "aarch64", feature = "profile"))]
        lap.lap(crate::profile::WORK_STEP_ATTRS);
        return Some((child, attrs));
    }
    None
}

#[cfg(test)]
pub mod cost_test {
    use core::cell::RefCell;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Event {
        NameLookupProbe,
        AttrProbeLock,
        AttrFillLock,
        AttrRetireLock,
        NameRetireLock,
        AttrRetireProbe,
        NameRetireProbe,
        AttrLookup,
        AttrSlot,
        Fill,
        BackendLookup,
    }

    pub fn name_location(cache: &super::PathCache, parent: u64, name: &[u8]) -> (usize, usize) {
        let (set, bucket) = cache.key(parent).name(name);
        (core::ptr::from_ref(set) as usize, bucket)
    }

    pub fn attr_location(cache: &super::PathCache, ino: u64) -> (usize, usize) {
        let (set, way) = cache.key(ino).attrs();
        (core::ptr::from_ref(set) as usize, way)
    }

    std::thread_local! {
        static EVENTS: RefCell<Option<alloc::vec::Vec<Event>>> = const { RefCell::new(None) };
    }

    pub fn capture(run: impl FnOnce()) -> alloc::vec::Vec<Event> {
        EVENTS.with(|events| assert!(events.replace(Some(alloc::vec::Vec::new())).is_none()));
        run();
        EVENTS.with(|events| events.take().unwrap())
    }

    pub(super) fn record(event: Event) {
        EVENTS.with(|events| {
            if let Some(events) = events.borrow_mut().as_mut() {
                events.push(event);
            }
        });
    }
}

#[cfg(test)]
pub mod work_test {
    use alloc::boxed::Box;
    use core::cell::RefCell;

    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub enum Work {
        ReadAttrs(u64),
        RetireName(u64),
        RetireAttrs(u64),
        ProbeTerminal,
        FillName(u64),
        FillAttrs(u64),
    }

    type Observer = Box<dyn FnMut(Work)>;
    std::thread_local! {
        static OBSERVER: RefCell<Option<Observer>> = const { RefCell::new(None) };
    }

    pub fn observe(observer: Option<Observer>) {
        OBSERVER.with(|slot| *slot.borrow_mut() = observer);
    }

    pub(super) fn record(work: Work) {
        OBSERVER.with(|slot| {
            if let Some(observer) = slot.borrow_mut().as_mut() {
                observer(work);
            }
        });
    }
}

#[cfg(test)]
pub mod terminal_test {
    use alloc::boxed::Box;
    use core::cell::RefCell;

    std::thread_local! {
        static AFTER_BINDING: RefCell<Option<Box<dyn FnOnce()>>> = const { RefCell::new(None) };
    }

    pub fn after_binding(run: impl FnOnce() + 'static) {
        AFTER_BINDING.with(|hook| assert!(hook.replace(Some(Box::new(run))).is_none()));
    }

    pub fn take() -> Option<Box<dyn FnOnce()>> {
        AFTER_BINDING.with(|hook| hook.take())
    }
}

pub fn lookup_attrs(parent: &VNode, name: &[u8]) -> Result<Option<NodeAttrs>, Errno> {
    lookup_terminal(parent, name, false).map(|found| found.map(|(_, attrs)| attrs))
}

/// A terminal hit needs no child handle. Misses and symlinks the walk must
/// follow use the backend lookup, which pins the inode before exclusion ends.
pub fn lookup_terminal(
    parent: &VNode,
    name: &[u8],
    follow: bool,
) -> Result<Option<(Option<Arc<VNode>>, NodeAttrs)>, Errno> {
    #[cfg(test)]
    work_test::record(work_test::Work::ProbeTerminal);
    let Some(cache) = parent
        .filesystem
        .pathname_cache(parent.ino)
        .filter(|_| name.len() <= MAX_NAME)
    else {
        return uncached(parent, name, OpenCache::Fill).map(|found| found.map(|(node, attrs)| (Some(node), attrs)));
    };
    let Some(view) = cache.view() else {
        return uncached(parent, name, OpenCache::Fill).map(|found| found.map(|(node, attrs)| (Some(node), attrs)));
    };
    let key = cache.key(parent.ino);
    let (slot, bucket) = key.name(name);
    let (revision, candidate) = {
        let mut state = slot.lock(bucket);
        let candidate = state.find(bucket, key, parent.incarnation, name, view).map(|entry| entry.ino);
        (slot.revision.load(Ordering::Relaxed), candidate)
    };
    if let Some(ino) = candidate {
        #[cfg(test)]
        if let Some(interleave) = terminal_test::take() {
            interleave();
        }
        if let Some(attrs) = cache.probe_attrs(cache.key(ino), view).0 {
            // Validate the binding again so an old name cannot be paired
            // with attributes from after it stopped naming this inode.
            if !(follow && attrs.kind == NodeKind::Symlink)
                && slot.revision.load(Ordering::Acquire) == revision
                && cache.view() == Some(view)
            {
                Counter::Hit.increment();
                return Ok(Some((None, attrs)));
            }
        }
    }
    Counter::Miss.increment();
    fill_on_miss(parent, name, cache, view, revision, OpenCache::Fill)
        .map(|found| found.map(|(node, attrs)| (Some(node), attrs)))
}

/// Resolve a positive component and retain the selected child for the walk.
pub fn lookup_open(parent: &VNode, name: &[u8]) -> Result<Option<(Arc<VNode>, NodeAttrs)>, Errno> {
    lookup_open_with(parent, name, OpenCache::Fill)
}

pub(crate) fn lookup_open_with(
    parent: &VNode,
    name: &[u8],
    policy: OpenCache,
) -> Result<Option<(Arc<VNode>, NodeAttrs)>, Errno> {
    let fs = &parent.filesystem;
    let Some(cache) = fs
        .pathname_cache(parent.ino)
        .filter(|_| name.len() <= MAX_NAME)
    else {
        return uncached(parent, name, policy);
    };
    let key = cache.key(parent.ino);
    let (slot, bucket) = key.name(name);
    let Some(view) = cache.view() else {
        return uncached(parent, name, policy);
    };
    let (revision, node, named) = {
        let mut state = slot.lock(bucket);
        let entry = state.find(bucket, key, parent.incarnation, name, view);
        let named = entry.is_some();
        let node = entry.and_then(|entry| entry.child.open());
        (slot.revision.load(Ordering::Relaxed), node, named)
    };
    if let Some(node) = node {
        Counter::Hit.increment();
        let attrs = policy.attrs(fs.as_ref(), node.ino)?;
        return Ok(Some((node, attrs)));
    }
    Counter::Miss.increment();
    match policy {
        OpenCache::Fill | OpenCache::FillNames => fill_on_miss(parent, name, cache, view, revision, policy),
        OpenCache::ExistingOnly => uncached(parent, name, policy),
        // A binding whose node was released names an existing file.
        OpenCache::Probe if named => fill_on_miss(parent, name, cache, view, revision, OpenCache::Fill),
        OpenCache::Probe => Ok(None),
    }
}

fn fill_on_miss(
    parent: &VNode,
    name: &[u8],
    cache: &PathCache,
    view: View,
    revision: u64,
    policy: OpenCache,
) -> Result<Option<(Arc<VNode>, NodeAttrs)>, Errno> {
    let Some((node, attrs)) = uncached(parent, name, policy)? else {
        return Ok(None);
    };
    fill_name(
        cache,
        cache.key(parent.ino),
        parent.incarnation,
        name,
        view,
        revision,
        &node,
        attrs.kind,
    );
    Ok(Some((node, attrs)))
}

fn fill_name(
    cache: &PathCache,
    parent: InodeKey,
    incarnation: u64,
    name: &[u8],
    view: View,
    revision: u64,
    node: &Arc<VNode>,
    kind: NodeKind,
) {
    #[cfg(test)]
    work_test::record(work_test::Work::FillName(node.ino));
    #[cfg(test)]
    cost_test::record(cost_test::Event::Fill);
    // A profile kernel counts the fills dropped and the bindings replaced.
    #[cfg(all(target_arch = "aarch64", feature = "profile"))]
    use crate::profile::{work_count as note, WORK_NAME_EVICT_BUCKET, WORK_NAME_EVICT_SET, WORK_NAME_FILL_SKIP};
    let (slot, bucket) = parent.name(name);
    let mut state = slot.lock(bucket);
    if state.page.is_none() {
        drop(state);
        let Some(_allocating) = Allocating::begin() else {
            #[cfg(all(target_arch = "aarch64", feature = "profile"))]
            note(WORK_NAME_FILL_SKIP);
            return;
        };
        let Ok(page) = Page::try_new(NamePage {
            bindings: [const { None }; NAME_WAYS],
        }) else {
            #[cfg(all(target_arch = "aarch64", feature = "profile"))]
            note(WORK_NAME_FILL_SKIP);
            return;
        };
        state = slot.lock(bucket);
        if state.page.is_none()
            && slot.revision.load(Ordering::Relaxed) == revision
            && !RELEASING.load(Ordering::Acquire)
        {
            state.page = Some(page);
            RESIDENT.fetch_add(1, Ordering::Relaxed);
        }
    }
    if slot.revision.load(Ordering::Relaxed) == revision && cache.view() == Some(view) {
        let directory = kind == NodeKind::Directory;
        let next_way = state.next_way;
        let Some(mut ways) = state.ways() else {
            #[cfg(all(target_arch = "aarch64", feature = "profile"))]
            note(WORK_NAME_FILL_SKIP);
            return;
        };
        let way = if directory {
            ways.directory_fill_way(bucket, parent, name, next_way)
        } else {
            let Some(way) = ways.file_fill_way(bucket, parent, name, view, next_way) else {
                #[cfg(all(target_arch = "aarch64", feature = "profile"))]
                note(WORK_NAME_FILL_SKIP);
                return;
            };
            way
        };
        #[cfg(all(target_arch = "aarch64", feature = "profile"))]
        if let Some(old) = ways.bindings[way].as_ref().filter(|old| !old.names(parent, name)) {
            note(if usize::from(old.bucket) == bucket { WORK_NAME_EVICT_BUCKET } else { WORK_NAME_EVICT_SET });
        }
        ways.remove(way);
        let child = if directory {
            Handle::Directory(node.clone())
        } else {
            Handle::File(Arc::downgrade(node))
        };
        let mut bytes = [0; MAX_NAME];
        bytes[..name.len()].copy_from_slice(name);
        ways.insert(way, Binding {
            parent,
            incarnation,
            len: name.len() as u8,
            bucket: bucket as u8,
            name: bytes,
            view,
            ino: node.ino,
            child,
        });
        state.next_way = (way + 1) % NAME_WAYS;
    } else {
        #[cfg(all(target_arch = "aarch64", feature = "profile"))]
        note(WORK_NAME_FILL_SKIP);
    }
}
