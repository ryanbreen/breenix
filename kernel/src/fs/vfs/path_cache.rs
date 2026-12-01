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
use alloc::sync::{Arc, Weak};
use core::sync::atomic::{AtomicU64, Ordering};

const WAYS: usize = 4;
const NAME_SETS: usize = 128;
const INODE_SETS: usize = 256;
const MAX_NAME: usize = 255;
const DETACHED: u64 = 1 << 63;
static NEXT_INSTANCE: AtomicU64 = AtomicU64::new(1);
static TOPOLOGY: AtomicU64 = AtomicU64::new(0);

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
    child: Handle,
}

impl Binding {
    fn names(&self, parent: InodeKey, name: &[u8]) -> bool {
        self.parent == parent && &self.name[..usize::from(self.len)] == name
    }
}

struct NameSlot {
    revision: u64,
    next: usize,
    bindings: [Option<Binding>; WAYS],
}

static NAME_SLOTS: [SpinLock<NameSlot>; NAME_SETS] = [const {
    SpinLock::new(NameSlot {
        revision: 0,
        next: 0,
        bindings: [const { None }; WAYS],
    })
}; NAME_SETS];

struct Attributes {
    key: InodeKey,
    view: View,
    revision: u64,
    value: NodeAttrs,
}

struct AttrSlot {
    // Stream timestamps may be recorded while the process manager or a FIFO
    // lock is held. Invalidation from those contexts is an atomic increment.
    revision: AtomicU64,
    attrs: SpinLock<[Option<Attributes>; WAYS]>,
}

static ATTR_SLOTS: [AttrSlot; INODE_SETS] = [const {
    AttrSlot {
        revision: AtomicU64::new(0),
        attrs: SpinLock::new([const { None }; WAYS]),
    }
}; INODE_SETS];

impl InodeKey {
    fn hash(self) -> u64 {
        let hash = self.ino ^ self.mount.rotate_left(32);
        let hash = (hash ^ (hash >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
        hash ^ (hash >> 27)
    }

    fn attrs(self) -> &'static AttrSlot {
        &ATTR_SLOTS[self.hash() as usize % INODE_SETS]
    }

    fn name(self, name: &[u8]) -> &'static SpinLock<NameSlot> {
        let mut hash = self.hash();
        for &byte in name {
            hash = (hash ^ u64::from(byte)).wrapping_mul(0x100000001b3);
        }
        &NAME_SLOTS[((hash ^ (hash >> 32)) as usize) % NAME_SETS]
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
    }

    pub(crate) fn invalidate_attrs(&self, ino: u64) {
        self.key(ino)
            .attrs()
            .revision
            .fetch_add(1, Ordering::Release);
    }

    /// Called under backend exclusion before an entry can cease to name its
    /// old child. For rmdir, release the cache's own pin before counting the
    /// application's directory references.
    pub(crate) fn invalidate_name(&self, dir: u64, name: &[u8]) {
        let key = self.key(dir);
        let mut slot = key.name(name).lock();
        slot.revision = slot.revision.wrapping_add(1);
        for binding in &mut slot.bindings {
            if binding.as_ref().is_some_and(|entry| entry.names(key, name)) {
                *binding = None;
            }
        }
    }

    /// After registry removal, stop old walks from repopulating this cache
    /// and release its handles while the removed backend is still alive.
    pub fn detach(&self, id: usize) {
        if self.mount != id {
            return;
        }
        self.revision.fetch_or(DETACHED, Ordering::Release);
        for slot in &NAME_SLOTS {
            let mut slot = slot.lock();
            for binding in &mut slot.bindings {
                if binding
                    .as_ref()
                    .is_some_and(|entry| entry.parent.mount == self.instance)
                {
                    *binding = None;
                }
            }
        }
    }

    pub(crate) fn getattr(
        &self,
        ino: u64,
        read: impl FnOnce() -> Result<NodeAttrs, Errno>,
    ) -> Result<NodeAttrs, Errno> {
        let key = self.key(ino);
        let slot = key.attrs();
        let revision = slot.revision.load(Ordering::Acquire);
        let Some(view) = self.view() else {
            return read();
        };
        if let Some(attrs) = slot
            .attrs
            .lock()
            .iter()
            .flatten()
            .find(|attrs| attrs.key == key && attrs.view == view && attrs.revision == revision)
        {
            return Ok(attrs.value);
        }

        let value = read()?;
        // The last real reference to an orphan can close without a namespace
        // edit. Its attributes remain an answer only while it is pinned.
        if value.nlink == 0 {
            return Ok(value);
        }
        let mut entries = slot.attrs.lock();
        if self.view() == Some(view) && slot.revision.load(Ordering::Acquire) == revision {
            // Fills go to the front. Hits leave the set untouched.
            let end = entries
                .iter()
                .position(|entry| {
                    entry
                        .as_ref()
                        .is_none_or(|attrs| attrs.key == key || attrs.revision != revision)
                })
                .unwrap_or(WAYS - 1);
            entries[..=end].rotate_right(1);
            entries[0] = Some(Attributes {
                key,
                view,
                revision,
                value,
            });
        }
        Ok(value)
    }
}

/// Retire cached observations when the registry publishes a namespace change.
pub fn topology_changed() {
    TOPOLOGY.fetch_add(1, Ordering::Release);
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

/// Resolve a positive component and retain the selected child for the walk.
pub fn lookup_open(
    parent: &VNode,
    name: &[u8],
) -> Result<Option<(Arc<VNode>, NodeAttrs)>, Errno> {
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
        let slot = slot.lock();
        let node = slot
            .bindings
            .iter()
            .flatten()
            .find(|entry| {
                entry.view == view
                    && entry.incarnation == parent.incarnation
                    && entry.names(key, name)
            })
            .and_then(|entry| entry.child.open());
        (slot.revision, node)
    };
    if let Some(node) = node {
        let attrs = fs.getattr(node.ino)?;
        return Ok(Some((node, attrs)));
    }

    let Some((node, attrs)) = uncached(parent, name)? else {
        return Ok(None);
    };
    let mut slot = slot.lock();
    if slot.revision == revision && cache.view() == Some(view) {
        // Prefer empty and invalid entries, then weak handles. A stream of
        // file names leaves live directory bindings in its set resident.
        let directory = attrs.kind == NodeKind::Directory;
        let reusable = slot.bindings.iter().position(|binding| {
            binding.as_ref().is_none_or(|entry| {
                entry.names(key, name)
                    || entry.view.topology != view.topology
                    || entry.parent.mount == key.mount && entry.view != view
            })
        });
        let victim = reusable.or_else(|| {
            (0..WAYS)
                .map(|step| (slot.next + step) % WAYS)
                .find(|&index| {
                    directory
                        || slot.bindings[index]
                            .as_ref()
                            .is_some_and(|entry| matches!(entry.child, Handle::File(_)))
                })
        });
        if let Some(index) = victim {
            let child = if directory {
                Handle::Directory(node.clone())
            } else {
                Handle::File(Arc::downgrade(&node))
            };
            let mut bytes = [0; MAX_NAME];
            bytes[..name.len()].copy_from_slice(name);
            slot.bindings[index] = Some(Binding {
                parent: key,
                incarnation: parent.incarnation,
                len: name.len() as u8,
                name: bytes,
                view,
                child,
            });
            slot.next = (index + 1) % WAYS;
        }
    }
    Ok(Some((node, attrs)))
}
