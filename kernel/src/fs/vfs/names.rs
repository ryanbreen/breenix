//! Retained namespace nodes and filesystem ancestry.
#[cfg(not(test))]
use super::NodeAttrs;
use super::{FileSystem, VNode};
use crate::{fs::errno::Errno, sync::SpinLock};
#[cfg(not(test))]
use crate::fs::namei::Resolved;
use crate::syscall::errno::{ENOENT, ENOMEM};
use alloc::{sync::Arc, vec::Vec};

const PARENT_NAME_SLOTS: usize = 64;
const HINT_NAME_BYTES: usize = 255;

#[derive(Clone, Copy, PartialEq, Eq)]
struct ParentNameKey {
    mount: usize,
    ino: u64,
    incarnation: u64,
    parent: u64,
}

#[derive(Clone, Copy)]
struct ParentNameHint {
    key: ParentNameKey,
    len: u8,
    bytes: [u8; HINT_NAME_BYTES],
}

static PARENT_NAMES: [SpinLock<Option<ParentNameHint>>; PARENT_NAME_SLOTS] =
    [const { SpinLock::new(None) }; PARENT_NAME_SLOTS];

/// Name one directory by its parent's current entry, using byte names.
/// Retain both incarnations across the parent and name lookups.
pub fn parent_name(node: &VNode) -> Result<(Arc<VNode>, Vec<u8>), Errno> {
    let fs = &node.filesystem;
    let parent = fs.open(fs.parent(node.ino)?)?;
    // Repeated dirfd-relative walks revisit the same directories. Keep a
    // bounded name hint without holding either inode open. A forward lookup
    // proves the hint still names this held inode, including after a rename
    // and reuse of the old name. Run it after releasing the slot lock.
    let slot = fs.pathname_cache(parent.ino)
        .map(|_| &PARENT_NAMES[node.ino as usize % PARENT_NAME_SLOTS]);
    let key = ParentNameKey {
        mount: node.mount,
        ino: node.ino,
        incarnation: node.incarnation,
        parent: parent.ino,
    };
    let hint = slot.and_then(|slot| slot.lock().filter(|hint| hint.key == key));
    let cached = hint.as_ref()
        .map(|hint| &hint.bytes[..usize::from(hint.len)])
        .filter(|name| fs.lookup(parent.ino, name) == Ok(node.ino));
    let name = match cached {
        Some(name) => copy_name(name)?,
        None => scan_name(fs.as_ref(), parent.ino, node.ino)?,
    };
    if fs.parent(node.ino)? != parent.ino {
        return Err(Errno(ENOENT));
    }
    if let Some(slot) = slot.filter(|_| cached.is_none() && name.len() <= HINT_NAME_BYTES) {
        let mut bytes = [0; HINT_NAME_BYTES];
        bytes[..name.len()].copy_from_slice(&name);
        *slot.lock() = Some(ParentNameHint { key, len: name.len() as u8, bytes });
    }
    Ok((parent, name))
}

fn copy_name(bytes: &[u8]) -> Result<Vec<u8>, Errno> {
    let mut name = Vec::new();
    name.try_reserve_exact(bytes.len()).map_err(|_| Errno(ENOMEM))?;
    name.extend_from_slice(bytes);
    Ok(name)
}

fn scan_name(fs: &dyn FileSystem, parent: u64, ino: u64) -> Result<Vec<u8>, Errno> {
    let mut name = None;
    // A readdir call may end early, as getdents64 replies do (BreenFS ends
    // one at a batch boundary after a concurrent edit): resume from its
    // cookie until a call returns no entries.
    let mut cookie = 0;
    loop {
        let mut seen = false;
        let next = fs.readdir_names(parent, cookie, &mut |entry, _| {
            seen = true;
            if entry.ino != ino || entry.name == b"." || entry.name == b".." {
                return Ok(true);
            }
            name = Some(copy_name(entry.name)?);
            Ok(false)
        })?;
        if name.is_some() || !seen || next == cookie {
            break;
        }
        cookie = next;
    }
    name.ok_or(Errno(ENOENT))
}

#[cfg(not(test))]
pub fn entry_dir(
    resolved: &Resolved<Vec<u8>>,
) -> Result<(Arc<dyn FileSystem>, Arc<VNode>, NodeAttrs), Errno> {
    let parent = resolved.entry_dir().ok_or(Errno(ENOENT))?.clone();
    let fs = parent.filesystem.clone();
    let attrs = fs.getattr(parent.ino)?;
    Ok((fs, parent, attrs))
}

#[cfg(not(test))]
pub fn target(resolved: &Resolved<Vec<u8>>) -> Result<(Arc<dyn FileSystem>, Arc<VNode>), Errno> {
    held(resolved.handle().ok_or(Errno(ENOENT))?)
}

/// Reuse the retained incarnation without reopening by inode number.
pub fn held(node: &Arc<VNode>) -> Result<(Arc<dyn FileSystem>, Arc<VNode>), Errno> {
    Ok((node.filesystem.clone(), node.clone()))
}
