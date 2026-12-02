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

use super::{FileSystem, NodeAttrs, NodeKind, VNode};
use crate::{fs::errno::Errno, sync::SpinLock, syscall::errno::ENOENT};
use alloc::sync::{Arc, Weak};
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
static ALLOCATING: AtomicUsize = AtomicUsize::new(0);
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

struct NameSet {
    revision: AtomicU64,
    state: SpinLock<NameSlot>,
}

struct NameSlot {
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

static NAME_SLOTS: [NameSet; MAX_SETS] = [const {
    NameSet {
        revision: AtomicU64::new(0),
        state: SpinLock::new(NameSlot {
            clock: 0,
            bindings: None,
        }),
    }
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

    fn name(self, name: &[u8]) -> &'static NameSet {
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
}

impl PathCache {
    pub(crate) fn new(mount: usize) -> Self {
        #[cfg(not(test))]
        initialize();
        Self {
            mount,
            instance: NEXT_INSTANCE.fetch_add(1, Ordering::Relaxed),
            revision: AtomicU64::new(0),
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

    pub(crate) fn invalidate_attrs(&self, ino: u64) {
        self.replace_attrs(ino, None);
    }

    /// Invalidate a writer's old snapshot and refresh it in the same pass
    /// over the set when the writer supplies a complete attribute snapshot.
    pub(crate) fn replace_attrs(&self, ino: u64, snapshot: Option<AttrSnapshot>) {
        #[cfg(test)]
        work_test::record(work_test::Work::RetireAttrs(ino));
        let key = self.key(ino);
        #[cfg(test)]
        cost_test::record(cost_test::Event::AttrRetireLock);
        let mut state = key.attrs().lock();
        state.generation = state.generation.wrapping_add(1);
        let generation = state.generation;
        if let Some(record) = state
            .attrs
            .iter_mut()
            .flat_map(|page| page.iter_mut())
            .inspect(|_| {
                #[cfg(test)]
                cost_test::record(cost_test::Event::AttrRetireProbe);
            })
            .flatten()
            .find(|record| record.key == key)
        {
            if let Some(snapshot) = snapshot.filter(|snapshot| {
                snapshot.cacheable && snapshot.value.nlink != 0
                    && snapshot.touch.as_ref().is_none_or(TouchVersion::current)
                    && self.view() == Some(record.view)
            }) {
                record.value = snapshot.value;
                record.touch = snapshot.touch;
                record.observed_generation = generation;
            }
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

    fn probe_attrs(&self, key: InodeKey, view: View) -> (Option<NodeAttrs>, u64) {
        #[cfg(test)]
        work_test::record(work_test::Work::ReadAttrs(key.ino));
        let mut state = key.attrs().lock();
        state.clock = state.clock.wrapping_add(1);
        let clock = state.clock;
        let value = state.attrs.as_mut().and_then(|entries| {
            let attrs = entries.iter_mut().inspect(|_| {
                #[cfg(test)]
                cost_test::record(cost_test::Event::AttrSearchProbe);
            }).flatten()
                .find(|attrs| attrs.key == key && attrs.view == view && attrs.current())?;
            attrs.used = clock;
            Some(attrs.value)
        });
        (value, state.generation)
    }

    /// Called under backend exclusion before an entry can cease to name its
    /// old child. For rmdir, release the cache's own pin before counting the
    /// application's directory references.
    pub(crate) fn invalidate_name(&self, dir: u64, name: &[u8]) {
        #[cfg(test)]
        work_test::record(work_test::Work::RetireName(dir));
        let key = self.key(dir);
        let set = key.name(name);
        #[cfg(test)]
        cost_test::record(cost_test::Event::NameRetireLock);
        let mut slot = set.state.lock();
        set.revision.fetch_add(1, Ordering::Release);
        for binding in slot.bindings.iter_mut().flat_map(|page| page.iter_mut()) {
            #[cfg(test)]
            cost_test::record(cost_test::Event::NameRetireProbe);
            if binding.as_ref().is_some_and(|entry| entry.names(key, name)) {
                // Fills replace an existing binding before choosing another way.
                *binding = None;
                break;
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
            let mut slot = slot.state.lock();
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
        let name_revision = parent.name(name).revision.load(Ordering::Acquire);
        let attr_generation = self.key(ino).attrs().lock().generation;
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
        let slot = key.attrs();
        let mut state = slot.lock();
        if state.attrs.is_none() {
            drop(state);
            let Some(_allocating) = Allocating::begin() else {
                return;
            };
            let Ok(page) = Page::try_new([const { None }; ATTR_WAYS]) else {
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
    VIEW_INVALIDATIONS.fetch_add(1, Ordering::Relaxed);
}

pub fn topology() -> u64 {
    TOPOLOGY.load(Ordering::Acquire)
}

#[cfg(not(test))]
static SHRINKER: crate::memory::kmem::Shrinker = crate::memory::kmem::Shrinker::new(
    "vfs-path-cache",
    25,
    || RESIDENT.load(Ordering::Relaxed),
    shrink,
);

fn release_names(set: &NameSet, slot: &mut NameSlot) -> usize {
    set.revision.fetch_add(1, Ordering::Release);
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
            let set = &NAME_SLOTS[index];
            if let Some(mut slot) = set.state.try_lock() {
                // Held file references are weak and cached directories
                // keep no dirty file pages. Detach takes the same lock
                // before it can drop its filesystem reference.
                freed += release_names(set, &mut slot);
            }
        } else if let Some(mut slot) = ATTR_SLOTS[index - sets].try_lock() {
            freed += release_attrs(&mut slot);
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
    let sets = SETS.load(Ordering::Acquire);
    for set in &NAME_SLOTS[..sets] {
        release_names(set, &mut set.state.lock());
    }
    for slot in &ATTR_SLOTS[..sets] {
        release_attrs(&mut slot.lock());
    }
    let complete = drain_pins();
    RELEASING.store(false, Ordering::Release);
    complete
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

// A mount anchor has no incoming name in this filesystem. The empty key is
// reserved for these pins, and carries the same topology and reclaim rules.
pub fn cached_anchor(fs: &dyn FileSystem, mount: usize, ino: u64) -> Option<Arc<VNode>> {
    let cache = fs.pathname_cache(ino).filter(|cache| cache.mount == mount)?;
    let key = cache.key(ino);
    let view = cache.view()?;
    key.name(b"").state.lock().find(key, 0, b"", view)?.child.open()
}

pub fn open_anchor(fs: &dyn FileSystem, mount: usize, ino: u64) -> Result<(Arc<VNode>, NodeAttrs), Errno> {
    let with_attrs = |node: Arc<VNode>| {
        let attrs = node.filesystem.getattr(node.ino)?;
        Ok((node, attrs))
    };
    let Some(cache) = fs.pathname_cache(ino).filter(|cache| cache.mount == mount) else {
        return with_attrs(fs.open(ino)?);
    };
    let key = cache.key(ino);
    let Some(view) = cache.view() else {
        return with_attrs(fs.open(ino)?);
    };
    let set = key.name(b"");
    let (node, revision) = {
        let mut slot = set.state.lock();
        let node = slot.find(key, 0, b"", view).and_then(|entry| entry.child.open());
        (node, set.revision.load(Ordering::Relaxed))
    };
    if let Some(node) = node {
        return with_attrs(node);
    }
    let (node, attrs) = with_attrs(fs.open(ino)?)?;
    if attrs.kind == NodeKind::Directory {
        fill_name(cache, key, 0, b"", view, revision, &node, NodeKind::Directory);
    }
    Ok((node, attrs))
}

pub fn cached_attrs(node: &VNode) -> Option<NodeAttrs> {
    let cache = node.filesystem.pathname_cache(node.ino)?;
    cache.probe_attrs(cache.key(node.ino), cache.view()?).0
}

/// Cache-only step for a metadata walk. Intermediate directories keep a pin
/// for the next step. The terminal entry is just an attribute snapshot.
pub fn cached_step(
    parent: &VNode,
    name: &[u8],
    terminal: bool,
) -> Option<(Option<Arc<VNode>>, NodeAttrs)> {
    let cache = parent.filesystem.pathname_cache(parent.ino)?;
    let key = cache.key(parent.ino);
    let view = cache.view()?;
    let slot = key.name(name);
    let (revision, ino, child) = {
        let mut state = slot.state.lock();
        let revision = slot.revision.load(Ordering::Relaxed);
        let entry = state.find(key, parent.incarnation, name, view)?;
        let child = if terminal { None } else { Some(entry.child.open()?) };
        (revision, entry.ino, child)
    };
    let attrs = cache.probe_attrs(cache.key(ino), view).0?;
    if slot.revision.load(Ordering::Acquire) == revision && cache.view() == Some(view) {
        HITS.fetch_add(1, Ordering::Relaxed);
        return Some((child, attrs));
    }
    None
}

#[cfg(test)]
pub mod cost_test {
    use core::cell::RefCell;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Event {
        AttrRetireLock,
        NameRetireLock,
        AttrRetireProbe,
        NameRetireProbe,
        AttrSearchProbe,
        Fill,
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
        PublicationIndex,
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
        return uncached(parent, name).map(|found| found.map(|(node, attrs)| (Some(node), attrs)));
    };
    let Some(view) = cache.view() else {
        return uncached(parent, name).map(|found| found.map(|(node, attrs)| (Some(node), attrs)));
    };
    let key = cache.key(parent.ino);
    let slot = key.name(name);
    let (revision, candidate) = {
        let mut state = slot.state.lock();
        let candidate = state.find(key, parent.incarnation, name, view).map(|entry| entry.ino);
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
        let mut state = slot.state.lock();
        let node = state
            .find(key, parent.incarnation, name, view)
            .and_then(|entry| entry.child.open());
        (slot.revision.load(Ordering::Relaxed), node)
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
    #[cfg(test)]
    work_test::record(work_test::Work::FillName(node.ino));
    #[cfg(test)]
    cost_test::record(cost_test::Event::Fill);
    let slot = parent.name(name);
    let mut state = slot.state.lock();
    if state.bindings.is_none() {
        drop(state);
        let Some(_allocating) = Allocating::begin() else {
            return;
        };
        let Ok(page) = Page::try_new([const { None }; NAME_WAYS]) else {
            return;
        };
        state = slot.state.lock();
        if state.bindings.is_none()
            && slot.revision.load(Ordering::Relaxed) == revision
            && !RELEASING.load(Ordering::Acquire)
        {
            state.bindings = Some(page);
            RESIDENT.fetch_add(1, Ordering::Relaxed);
        }
    }
    if slot.revision.load(Ordering::Relaxed) == revision && cache.view() == Some(view) {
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
                directory.then(|| bindings.iter().position(|binding| {
                    binding.as_ref().is_some_and(|entry| matches!(entry.child, Handle::Directory(_)))
                })).flatten()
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
