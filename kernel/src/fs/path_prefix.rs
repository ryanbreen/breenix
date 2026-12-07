//! Reuse the cached directory prefix of ordinary absolute paths. A prefix
//! is a memo of existing cache observations, so each reused directory must
//! still be searchable and each name must still lead to the observed inode.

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
    mount: usize,
    view: View,
    parent: Weak<VNode>,
    steps: [Option<Directory>; PREFIX_DEPTH],
}

impl Prefix {
    fn parent(&self, cred: &Credentials) -> Option<Arc<VNode>> {
        let parent = self.parent.upgrade()?;
        if path_cache::node_view(&parent) != Some(self.view) {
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

/// Return the leaf's directory and name. The caller still checks the leaf
/// parent's current search permission, the leaf binding, and final topology.
pub(super) fn parent<'a>(
    namespace: &mounts::NamespaceView,
    path: &'a [u8],
    cred: &Credentials,
) -> Option<(Arc<VNode>, &'a [u8])> {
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
    let (mount, root) = namespace.snapshot_root()?;
    let slot = slot(prefix);
    {
        let saved = slot.lock();
        if let Some(parent) = saved.as_ref().filter(|entry| {
            entry.mount == mount && &entry.bytes[..entry.len] == prefix
        }).and_then(|entry| entry.parent(cred)) {
            return Some((parent, name));
        }
    }

    let fs = namespace.filesystem(mount).ok()?;
    let mut parent = path_cache::cached_anchor(fs.as_ref(), mount, root)?;
    let view = path_cache::node_view(&parent)?;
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
            if namespace.enter((mount, child.ino)).is_some() {
                return None;
            }
            *step = Some(Directory { search, attrs, name });
            parent = child;
        }
    }
    let mut bytes = [0; PREFIX_BYTES];
    bytes[..prefix.len()].copy_from_slice(prefix);
    let saved = Prefix {
        bytes, len: prefix.len(), mount, view, parent: Arc::downgrade(&parent), steps,
    };
    // A mutation may have retired an earlier observation during the fill.
    let parent = saved.parent(cred)?;
    if namespace.stale() {
        return None;
    }
    *slot.lock() = Some(saved);
    Some((parent, name))
}
