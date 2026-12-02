//! Positive pathname bindings and inode attributes, before backend traversal.
//!
//! Name slots keep directory handles so a hit can pin the same incarnation
//! as lookup_open. File slots are weak so orphan and data-page lifetimes
//! follow real handles. Hard links share the inode's attribute slot.
//! Credential checks use those attributes at each component.
//!
//! The lock order is backend mount exclusion -> cache slot. Hits only copy
//! attributes or clone/upgrade a handle. A miss releases the slot before
//! entering the backend, then validates its revision before publishing.

use super::{NodeAttrs, NodeKind, VNode};
use crate::{fs::errno::Errno, sync::SpinLock, syscall::errno::ENOENT};
use alloc::{
    sync::{Arc, Weak},
    vec::Vec,
};
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

const NAME_WAYS: usize = 12;
const ATTR_WAYS: usize = 16;
const MAX_SETS: usize = 4096;
const MAX_NAME: usize = 255;
const DETACHED: u64 = 1 << 63;
static NEXT_INSTANCE: AtomicU64 = AtomicU64::new(1);
static TOPOLOGY: AtomicU64 = AtomicU64::new(0);
static SETS: AtomicUsize = AtomicUsize::new(if cfg!(test) { 2048 } else { 0 });
static RESIDENT: AtomicUsize = AtomicUsize::new(0);
static RELEASING: AtomicBool = AtomicBool::new(false);
static HITS: AtomicU64 = AtomicU64::new(0);
static MISSES: AtomicU64 = AtomicU64::new(0);
static INVALIDATIONS: AtomicU64 = AtomicU64::new(0);
static VIEW_INVALIDATIONS: AtomicU64 = AtomicU64::new(0);

#[cfg(not(test))]
#[path = "path_cache_page.rs"]
mod page;
#[cfg(test)]
use alloc::boxed::Box as Page;
#[cfg(not(test))]
use page::Page;

fn new_page<T>(entries: T) -> Option<Page<T>> {
    if RELEASING.load(Ordering::Acquire) {
        return None;
    }
    Page::try_new(entries).ok()
}

#[cfg(not(test))]
fn initialize() {
    if SETS.load(Ordering::Acquire) == 0 {
        // Each set can use two pages. The maximum is 1/128 of usable RAM,
        // capped at 32 MiB, and pages are allocated only as sets are used.
        let bytes = crate::memory::frame_allocator::memory_stats().total_bytes;
        let sets = (bytes >> 20).clamp(1, MAX_SETS as u64) as usize;
        if SETS
            .compare_exchange(0, sets, Ordering::Release, Ordering::Relaxed)
            .is_ok()
        {
            crate::memory::kmem::register_shrinker(&SHRINKER);
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct View {
    mount_revision: u64,
    topology: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct InodeKey {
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
    name: [u8; MAX_NAME],
    view: View,
    ino: u64,
    used: u64,
    child: Handle,
}

impl Binding {
    fn names(&self, parent: InodeKey, name: &[u8]) -> bool {
        self.parent == parent && &self.name[..usize::from(self.len)] == name
    }
}

struct NameSlot {
    revision: u64,
    clock: u64,
    bindings: Option<Page<[Option<Binding>; NAME_WAYS]>>,
}

impl NameSlot {
    fn find(
        &mut self,
        key: InodeKey,
        incarnation: u64,
        name: &[u8],
        view: View,
    ) -> Option<&Binding> {
        let entry = self.bindings.as_mut()?.iter_mut().flatten().find(|entry| {
            entry.view == view && entry.incarnation == incarnation && entry.names(key, name)
        })?;
        self.clock = self.clock.wrapping_add(1);
        entry.used = self.clock;
        Some(entry)
    }
}

static NAME_SLOTS: [SpinLock<NameSlot>; MAX_SETS] = [const {
    SpinLock::new(NameSlot {
        revision: 0,
        clock: 0,
        bindings: None,
    })
}; MAX_SETS];

struct Attributes {
    key: InodeKey,
    view: View,
    observed_generation: u64,
    change_generation: u64,
    used: u64,
    touch: Option<TouchVersion>,
    value: NodeAttrs,
}

impl Attributes {
    fn current(&self) -> bool {
        self.observed_generation == self.change_generation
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

struct AttrState {
    generation: u64,
    clock: u64,
    attrs: Option<Page<[Option<Attributes>; ATTR_WAYS]>>,
}

static ATTR_SLOTS: [SpinLock<AttrState>; MAX_SETS] = [const {
    SpinLock::new(AttrState {
        generation: 0,
        clock: 0,
        attrs: None,
    })
}; MAX_SETS];

impl InodeKey {
    fn hash(self) -> u64 {
        let hash = self.ino ^ self.mount.rotate_left(32);
        let hash = (hash ^ (hash >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
        hash ^ (hash >> 27)
    }

    fn attrs(self) -> &'static SpinLock<AttrState> {
        &ATTR_SLOTS[self.hash() as usize % SETS.load(Ordering::Acquire)]
    }

    fn name(self, name: &[u8]) -> &'static SpinLock<NameSlot> {
        let mut hash = self.hash();
        for &byte in name {
            hash = (hash ^ u64::from(byte)).wrapping_mul(0x100000001b3);
        }
        &NAME_SLOTS[((hash ^ (hash >> 32)) as usize) % SETS.load(Ordering::Acquire)]
    }
}

/// Shared by a backend's cache readers and mutation exclusion. Mount-table
/// aliases of the same backend use the same instance; mount crossings are
/// still resolved by namei against the live table.
pub struct PathCache {
    mount: usize,
    instance: u64,
    revision: AtomicU64,
    publishing: AtomicBool,
    publication_attrs: SpinLock<Vec<u64>>,
}

impl PathCache {
    pub(crate) fn new(mount: usize) -> Self {
        #[cfg(not(test))]
        initialize();
        Self {
            mount,
            instance: NEXT_INSTANCE.fetch_add(1, Ordering::Relaxed),
            revision: AtomicU64::new(0),
            publishing: AtomicBool::new(false),
            publication_attrs: SpinLock::new(Vec::new()),
        }
    }

    fn key(&self, ino: u64) -> InodeKey {
        InodeKey {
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

    pub(crate) fn invalidate_view(&self) {
        self.revision.fetch_add(1, Ordering::Release);
        VIEW_INVALIDATIONS.fetch_add(1, Ordering::Relaxed);
    }

    /// The backend publishes the sorted list under its view exclusion,
    /// before a new view can change one of these attributes. Hits on other
    /// identities continue while the backend finishes installing its view.
    pub(crate) fn begin_publication(&self, mut changed: Vec<u64>) -> Vec<u64> {
        let mut pending = self.publication_attrs.lock();
        core::mem::swap(&mut *pending, &mut changed);
        self.publishing
            .store(!pending.is_empty(), Ordering::Release);
        changed
    }

    pub(crate) fn publication_affects(&self, ino: u64) -> bool {
        self.publishing.load(Ordering::Acquire)
            && self.publication_attrs.lock().binary_search(&ino).is_ok()
    }

    /// Called after all affected entries have been invalidated in the
    /// same view exclusion.
    pub(crate) fn finish_publication(&self) {
        if self.publishing.swap(false, Ordering::Release) {
            let retired = core::mem::take(&mut *self.publication_attrs.lock());
            drop(retired);
        }
    }

    pub(crate) fn invalidate_attrs(&self, ino: u64) {
        let key = self.key(ino);
        let mut state = key.attrs().lock();
        state.generation = state.generation.wrapping_add(1);
        let generation = state.generation;
        if let Some(record) = state
            .attrs
            .iter_mut()
            .flat_map(|page| page.iter_mut())
            .flatten()
            .find(|record| record.key == key)
        {
            record.change_generation = generation;
        }
        INVALIDATIONS.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn touch_invalidated() {
        INVALIDATIONS.fetch_add(1, Ordering::Relaxed);
    }

    /// A new VNode can produce touches. Move the cached inode's clock with
    /// it and reject fills which observed the previous source under exclusion.
    pub(crate) fn opened(&self, ino: u64, touch: TouchVersion) {
        let key = self.key(ino);
        let mut slot = key.attrs().lock();
        slot.generation = slot.generation.wrapping_add(1);
        if let Some(attrs) = slot
            .attrs
            .iter_mut()
            .flat_map(|page| page.iter_mut())
            .flatten()
            .find(|attrs| attrs.key == key && attrs.current())
        {
            attrs.touch = Some(touch);
        }
    }

    fn cached_attrs(&self, key: InodeKey, view: View) -> Option<NodeAttrs> {
        if self.publication_affects(key.ino) {
            return None;
        }
        let mut state = key.attrs().lock();
        state.clock = state.clock.wrapping_add(1);
        let clock = state.clock;
        let attrs = state
            .attrs
            .as_mut()?
            .iter_mut()
            .flatten()
            .find(|attrs| attrs.key == key && attrs.view == view && attrs.current())?;
        attrs.used = clock;
        Some(attrs.value)
    }

    /// Called under backend exclusion before an entry can cease to name its
    /// old child. For rmdir, release the cache's own pin before counting the
    /// application's directory references.
    pub(crate) fn invalidate_name(&self, dir: u64, name: &[u8]) {
        let key = self.key(dir);
        let mut slot = key.name(name).lock();
        slot.revision = slot.revision.wrapping_add(1);
        for binding in slot.bindings.iter_mut().flat_map(|page| page.iter_mut()) {
            if binding.as_ref().is_some_and(|entry| entry.names(key, name)) {
                *binding = None;
            }
        }
        INVALIDATIONS.fetch_add(1, Ordering::Relaxed);
    }

    /// After registry removal, stop old walks from repopulating this cache
    /// and release its handles while the removed backend is still alive.
    pub fn detach(&self, id: usize) {
        if self.mount != id {
            return;
        }
        self.revision.fetch_or(DETACHED, Ordering::Release);
        VIEW_INVALIDATIONS.fetch_add(1, Ordering::Relaxed);
        let sets = SETS.load(Ordering::Acquire);
        for slot in &NAME_SLOTS[..sets] {
            let mut slot = slot.lock();
            for binding in slot.bindings.iter_mut().flat_map(|page| page.iter_mut()) {
                if binding
                    .as_ref()
                    .is_some_and(|entry| entry.parent.mount == self.instance)
                {
                    *binding = None;
                }
            }
        }
        for slot in &ATTR_SLOTS[..sets] {
            let mut slot = slot.lock();
            for entry in slot.attrs.iter_mut().flat_map(|page| page.iter_mut()) {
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
        if let Some(attrs) = self.cached_attrs(key, view) {
            return Ok(attrs);
        }

        let generation = key.attrs().lock().generation;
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

    /// Install a snapshot the mutator can derive without more I/O. The
    /// snapshot must already account for any queued touch.
    pub(crate) fn publish_attrs(&self, ino: u64, snapshot: AttrSnapshot) {
        if snapshot.value.nlink == 0 {
            return;
        }
        let Some(view) = self.view() else {
            return;
        };
        let key = self.key(ino);
        let generation = key.attrs().lock().generation;
        self.fill_attrs(key, view, generation, snapshot);
    }

    /// Record the identity obtained while the backend still excludes name
    /// mutations. The caller holds the new inode for its open description.
    pub(crate) fn publish_open(
        &self,
        dir: u64,
        incarnation: u64,
        name: &[u8],
        node: &Arc<VNode>,
        kind: NodeKind,
    ) {
        if name.len() > MAX_NAME {
            return;
        }
        let Some(view) = self.view() else {
            return;
        };
        let key = self.key(dir);
        let revision = key.name(name).lock().revision;
        fill_name(self, key, incarnation, name, view, revision, node, kind);
    }

    fn fill_attrs(&self, key: InodeKey, view: View, generation: u64, snapshot: AttrSnapshot) {
        if !snapshot.cacheable {
            return;
        }
        let slot = key.attrs();
        let mut state = slot.lock();
        if state.attrs.is_none() {
            drop(state);
            let Some(page) = new_page([const { None }; ATTR_WAYS]) else {
                return;
            };
            state = slot.lock();
            if state.attrs.is_none()
                && state.generation == generation
                && !RELEASING.load(Ordering::Acquire)
            {
                state.attrs = Some(page);
                RESIDENT.fetch_add(1, Ordering::Relaxed);
            }
        }
        if state.generation != generation
            || self.view() != Some(view)
            || self.publication_affects(key.ino)
            || snapshot
                .touch
                .as_ref()
                .is_some_and(|touch| !touch.current())
        {
            return;
        }
        state.clock = state.clock.wrapping_add(1);
        let clock = state.clock;
        let Some(entries) = state.attrs.as_mut() else {
            return;
        };
        let index = entries
            .iter()
            .position(|entry| entry.as_ref().is_some_and(|attrs| attrs.key == key))
            .or_else(|| {
                entries.iter().position(|entry| {
                    entry.as_ref().is_none_or(|attrs| {
                        !attrs.current() || attrs.view.topology != view.topology
                    })
                })
            })
            .unwrap_or_else(|| {
                entries
                    .iter()
                    .enumerate()
                    .min_by_key(|(_, entry)| entry.as_ref().map_or(0, |attrs| attrs.used))
                    .map_or(0, |(index, _)| index)
            });
        entries[index] = Some(Attributes {
            key,
            view,
            observed_generation: generation,
            change_generation: generation,
            used: clock,
            touch: snapshot.touch,
            value: snapshot.value,
        });
    }
}

/// Retire cached observations when the registry publishes a namespace change.
pub fn topology_changed() {
    TOPOLOGY.fetch_add(1, Ordering::Release);
    VIEW_INVALIDATIONS.fetch_add(1, Ordering::Relaxed);
}

#[cfg(not(test))]
static SHRINKER: crate::memory::kmem::Shrinker = crate::memory::kmem::Shrinker::new(
    "vfs-path-cache",
    25,
    || RESIDENT.load(Ordering::Relaxed),
    shrink,
);

fn release_names(slot: &mut NameSlot) -> usize {
    slot.revision = slot.revision.wrapping_add(1);
    let freed = usize::from(slot.bindings.take().is_some());
    RESIDENT.fetch_sub(freed, Ordering::Relaxed);
    freed
}

fn release_attrs(slot: &mut AttrState) -> usize {
    slot.generation = slot.generation.wrapping_add(1);
    let freed = usize::from(slot.attrs.take().is_some());
    RESIDENT.fetch_sub(freed, Ordering::Relaxed);
    freed
}

#[cfg(not(test))]
fn shrink(target: usize, _: crate::memory::kmem::ReclaimCtx) -> usize {
    static CURSOR: AtomicUsize = AtomicUsize::new(0);
    let sets = SETS.load(Ordering::Acquire);
    let steps = target.saturating_add(32).min(2 * sets);
    let start = CURSOR.fetch_add(steps, Ordering::Relaxed);
    let mut freed = 0;
    for offset in 0..steps {
        if freed >= target {
            break;
        }
        let index = start.wrapping_add(offset) % (2 * sets);
        if index < sets {
            if let Some(mut slot) = NAME_SLOTS[index].try_lock() {
                // Held file references are weak and cached directories
                // keep no dirty file pages. Detach takes the same lock
                // before it can drop its filesystem reference.
                freed += release_names(&mut slot);
            }
        } else if let Some(mut slot) = ATTR_SLOTS[index - sets].try_lock() {
            freed += release_attrs(&mut slot);
        }
    }
    freed
}

/// Give back all cache pages before test-control takes a memory reading.
pub fn release() -> bool {
    if RELEASING.swap(true, Ordering::AcqRel) {
        return false;
    }
    let sets = SETS.load(Ordering::Acquire);
    for slot in &NAME_SLOTS[..sets] {
        release_names(&mut slot.lock());
    }
    for slot in &ATTR_SLOTS[..sets] {
        release_attrs(&mut slot.lock());
    }
    RELEASING.store(false, Ordering::Release);
    true
}

pub fn counters() -> (u64, u64, u64, u64) {
    (
        HITS.load(Ordering::Relaxed),
        MISSES.load(Ordering::Relaxed),
        INVALIDATIONS.load(Ordering::Relaxed),
        VIEW_INVALIDATIONS.load(Ordering::Relaxed),
    )
}

fn uncached(parent: &VNode, name: &[u8]) -> Result<Option<(Arc<VNode>, NodeAttrs)>, Errno> {
    let fs = &parent.filesystem;
    match fs.lookup_open(parent, name) {
        Ok(node) => {
            let attrs = fs.getattr(node.ino)?;
            Ok(Some((node, attrs)))
        }
        Err(Errno(ENOENT)) => Ok(None),
        Err(error) => Err(error),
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
    let Some(cache) = parent
        .filesystem
        .pathname_cache(parent.ino)
        .filter(|_| name.len() <= MAX_NAME)
    else {
        return uncached(parent, name).map(|found| found.map(|(node, attrs)| (Some(node), attrs)));
    };
    let Some(view) = cache.view() else {
        return uncached(parent, name).map(|found| found.map(|(node, attrs)| (Some(node), attrs)));
    };
    let key = cache.key(parent.ino);
    let slot = key.name(name);
    let (revision, candidate) = {
        let mut slot = slot.lock();
        let candidate = slot.find(key, parent.incarnation, name, view).map(|entry| entry.ino);
        (slot.revision, candidate)
    };
    if let Some(ino) = candidate {
        #[cfg(test)]
        if let Some(interleave) = terminal_test::take() {
            interleave();
        }
        if let Some(attrs) = cache.cached_attrs(cache.key(ino), view) {
            // Validate the binding again so an old name cannot be paired
            // with attributes from after it stopped naming this inode.
            if !(follow && attrs.kind == NodeKind::Symlink)
                && slot.lock().revision == revision
                && cache.view() == Some(view)
            {
                HITS.fetch_add(1, Ordering::Relaxed);
                return Ok(Some((None, attrs)));
            }
        }
    }
    MISSES.fetch_add(1, Ordering::Relaxed);
    fill_on_miss(parent, name, cache, view, revision)
        .map(|found| found.map(|(node, attrs)| (Some(node), attrs)))
}

/// Resolve a positive component and retain the selected child for the walk.
pub fn lookup_open(parent: &VNode, name: &[u8]) -> Result<Option<(Arc<VNode>, NodeAttrs)>, Errno> {
    let fs = &parent.filesystem;
    let Some(cache) = fs
        .pathname_cache(parent.ino)
        .filter(|_| name.len() <= MAX_NAME)
    else {
        return uncached(parent, name);
    };
    let key = cache.key(parent.ino);
    let slot = key.name(name);
    let Some(view) = cache.view() else {
        return uncached(parent, name);
    };
    let (revision, node) = {
        let mut slot = slot.lock();
        let node = slot
            .find(key, parent.incarnation, name, view)
            .and_then(|entry| entry.child.open());
        (slot.revision, node)
    };
    if let Some(node) = node {
        HITS.fetch_add(1, Ordering::Relaxed);
        let attrs = fs.getattr(node.ino)?;
        return Ok(Some((node, attrs)));
    }
    MISSES.fetch_add(1, Ordering::Relaxed);
    fill_on_miss(parent, name, cache, view, revision)
}

fn fill_on_miss(
    parent: &VNode,
    name: &[u8],
    cache: &PathCache,
    view: View,
    revision: u64,
) -> Result<Option<(Arc<VNode>, NodeAttrs)>, Errno> {
    let Some((node, attrs)) = uncached(parent, name)? else {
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
    let slot = parent.name(name);
    let mut state = slot.lock();
    if state.bindings.is_none() {
        drop(state);
        let Some(page) = new_page([const { None }; NAME_WAYS]) else {
            return;
        };
        state = slot.lock();
        if state.bindings.is_none()
            && state.revision == revision
            && !RELEASING.load(Ordering::Acquire)
        {
            state.bindings = Some(page);
            RESIDENT.fetch_add(1, Ordering::Relaxed);
        }
    }
    if state.revision == revision && cache.view() == Some(view) {
        // Prefer empty and invalid entries, then weak handles. A stream of
        // file names leaves live directory bindings in its set resident.
        let directory = kind == NodeKind::Directory;
        state.clock = state.clock.wrapping_add(1);
        let clock = state.clock;
        let Some(bindings) = state.bindings.as_mut() else {
            return;
        };
        let reusable = bindings
            .iter()
            .position(|binding| {
                binding
                    .as_ref()
                    .is_some_and(|entry| entry.names(parent, name))
            })
            .or_else(|| {
                bindings.iter().position(|binding| {
                    binding.as_ref().is_none_or(|entry| {
                        entry.view.topology != view.topology
                            || entry.parent.mount == parent.mount && entry.view != view
                    })
                })
            });
        let victim = reusable.or_else(|| {
            bindings
                .iter()
                .enumerate()
                .filter_map(|(index, entry)| {
                    let entry = entry.as_ref()?;
                    (directory || matches!(entry.child, Handle::File(_)))
                        .then_some((index, entry.used))
                })
                .min_by_key(|&(_, used)| used)
                .map(|(index, _)| index)
        });
        if let Some(index) = victim {
            let child = if directory {
                Handle::Directory(node.clone())
            } else {
                Handle::File(Arc::downgrade(&node))
            };
            let mut bytes = [0; MAX_NAME];
            bytes[..name.len()].copy_from_slice(name);
            bindings[index] = Some(Binding {
                parent,
                incarnation,
                len: name.len() as u8,
                name: bytes,
                view,
                ino: node.ino,
                used: clock,
                child,
            });
        }
    }
}
