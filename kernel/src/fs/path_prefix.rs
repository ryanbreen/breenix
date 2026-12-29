//! Reuse the cached directory prefix of ordinary absolute paths. A prefix
//! is a memo of existing cache observations, so each reused directory must
//! still be searchable and each name must still lead to the observed inode.
//! It starts at the caller's root directory, which is the namespace's root or
//! the directory that chroot(2) made it, and that is part of its key. It may
//! enter mounts on the way, such as `/home`, and binds of a filesystem in
//! itself. A mount's number belongs to one namespace, and a view has the
//! generation of the mount table, so the mounts that a prefix entered are
//! still the ones there while the start and the views are the same.

use super::{mounts, path_cache, VNode, NAME_MAX};
use crate::fs::permissions::{Credentials, InodeAttrs};
use crate::sync::SpinLock;
use alloc::sync::{Arc, Weak};
use path_cache::{Observation, View};

const PREFIX_BYTES: usize = 256;
const PREFIX_DEPTH: usize = 16;
const SLOTS: usize = 32;

static PREFIXES: [SpinLock<Option<Prefix>>; SLOTS] = [const { SpinLock::new(None) }; SLOTS];

#[derive(Clone, Copy)]
struct Directory {
    search: InodeAttrs,
    attrs: Observation,
    name: Observation,
}

struct Prefix {
    bytes: [u8; PREFIX_BYTES],
    len: usize,
    /// The mount namespace, and the mount and the directory in it where the
    /// path starts, with the view of that filesystem.
    space: usize,
    start: (usize, u64),
    start_view: View,
    /// The mount that `parent` is in, and the view of its filesystem.
    mount: usize,
    view: View,
    parent: Weak<VNode>,
    steps: [Option<Directory>; PREFIX_DEPTH],
}

impl Prefix {
    fn parent(&self, namespace: &mounts::NamespaceView, start: Start<'_>, cred: &Credentials) -> Option<Arc<VNode>> {
        let parent = self.parent.upgrade()?;
        let start_view = || match start {
            Some((_, dir)) => path_cache::node_view(dir),
            None => namespace.root_cache_view(),
        };
        if path_cache::node_view(&parent) != Some(self.view)
            || self.mount != self.start.0 && start_view() != Some(self.start_view)
        {
            return None;
        }
        for step in self.steps.iter().map_while(Option::as_ref) {
            if !step.attrs.current() || !step.name.current() || !cred.may(step.search, 1) {
                return None;
            }
        }
        Some(parent)
    }
}

/// A caller's own root directory, which it holds, and the mount it is in. None
/// is the root of the mount namespace.
pub(super) type Start<'a> = Option<(usize, &'a Arc<VNode>)>;

fn slot(prefix: &[u8]) -> &'static SpinLock<Option<Prefix>> {
    // Sibling paths differ at the end of their prefix. Exact bytes are
    // compared on lookup, so collisions only affect residency.
    let start = prefix.len().saturating_sub(8);
    let mut hash = prefix.len();
    for &byte in &prefix[start..] {
        hash = hash.rotate_left(5).wrapping_mul(31) ^ usize::from(byte);
    }
    &PREFIXES[(hash ^ (hash >> 7)) % SLOTS]
}

fn ordinary(name: &[u8]) -> bool {
    !name.is_empty() && name.len() <= NAME_MAX && !matches!(name, b"." | b"..")
}

/// Return the leaf's mount, directory, and name. The caller still checks the
/// leaf parent's current search permission, the leaf binding, and final topology.
pub(super) fn parent<'a>(
    namespace: &mounts::NamespaceView,
    start: Start<'_>,
    path: &'a [u8],
    cred: &Credentials,
) -> Option<(usize, Arc<VNode>, &'a [u8])> {
    let rest = path.strip_prefix(b"/")?;
    let split = rest.iter().rposition(|&byte| byte == b'/');
    let (prefix, name) = match split {
        Some(at) if at != 0 => (&rest[..at], &rest[at + 1..]),
        Some(_) => return None,
        None => (&[][..], rest),
    };
    if prefix.len() > PREFIX_BYTES || !ordinary(name) {
        return None;
    }
    let root = namespace.snapshot_root()?;
    let key = start.map_or(root, |(mount, dir)| (mount, dir.ino));
    let slot = slot(prefix);
    {
        let saved = slot.lock();
        if let Some(found) = saved.as_ref().filter(|entry| {
            (entry.start, entry.space) == (key, namespace.space()) && &entry.bytes[..entry.len] == prefix
        }).and_then(|entry| Some((entry.mount, entry.parent(namespace, start, cred)?, name))) {
            return Some(found);
        }
    }

    let mut mount = key.0;
    let first = match start {
        // The view has the covers of its own namespace alone.
        Some(_) if mounts::space_of(mount) != Some(namespace.space()) => return None,
        Some((_, dir)) => dir.clone(),
        None => path_cache::cached_anchor(namespace.filesystem(mount).ok()?.as_ref(), key.1)?,
    };
    let mut parent = first.clone();
    let start_view = path_cache::node_view(&parent)?;
    let mut view = start_view;
    let mut steps = [None; PREFIX_DEPTH];
    if !prefix.is_empty() {
        for (index, component) in prefix.split(|&byte| byte == b'/').enumerate() {
            let step = steps.get_mut(index)?;
            if !ordinary(component) || namespace.virtual_cover((mount, parent.ino), component).is_some() {
                return None;
            }
            let (search, attrs) = path_cache::cached_search(&parent, view)?;
            if !cred.may(search, 1) {
                return None;
            }
            let (child, name) = path_cache::cached_directory(&parent, component, view)?;
            *step = Some(Directory { search, attrs, name });
            parent = match namespace.enter((mount, child.ino)) {
                None => child,
                Some(mounts::Entered::Fs(id, ino)) => {
                    if namespace.enter((id, ino)).is_some() {
                        return None;
                    }
                    let entered = path_cache::cached_anchor(namespace.filesystem(id).ok()?.as_ref(), ino)?;
                    // The views that are kept are the start's and the parent's.
                    // One filesystem more between them is for the full walk.
                    if !path_cache::same_cache(&parent, &first) && !path_cache::same_cache(&parent, &entered) {
                        return None;
                    }
                    mount = id;
                    view = path_cache::node_view(&entered)?;
                    entered
                }
                Some(_) => return None,
            };
        }
    }
    let mut bytes = [0; PREFIX_BYTES];
    bytes[..prefix.len()].copy_from_slice(prefix);
    let saved = Prefix {
        bytes, len: prefix.len(), space: namespace.space(), start: key, start_view, mount, view, parent: Arc::downgrade(&parent), steps,
    };
    // A mutation may have retired an earlier observation during the fill.
    let parent = saved.parent(namespace, start, cred)?;
    if namespace.stale() {
        return None;
    }
    *slot.lock() = Some(saved);
    Some((mount, parent, name))
}
