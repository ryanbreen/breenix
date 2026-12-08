//! Retained namespace nodes and filesystem ancestry.
#[cfg(not(test))]
use super::NodeAttrs;
use super::{FileSystem, VNode};
use crate::fs::errno::Errno;
#[cfg(not(test))]
use crate::fs::namei::Resolved;
use crate::syscall::errno::ENOENT;
use alloc::{sync::Arc, vec::Vec};
use spin::Mutex;

/// Name one directory by its parent's current entry, using byte names.
/// Retain both incarnations across the separate parent and readdir operations.
///
/// A dirfd- or cwd-relative pathname walk names each ancestor of its start
/// this way (`namespace_walk::ancestry`). A scan of the parent decodes its
/// entries until the child's, so its cost grows with the parent's size.
/// The name a scan found is kept as a hint, and a later call uses it once a
/// lookup of that name in the parent still finds this directory: a directory
/// has one name, so that lookup confirms the hint. A hint a rename or removal
/// made stale fails the lookup, and the scan runs as before.
pub fn parent_name(node: &VNode) -> Result<(Arc<VNode>, Vec<u8>), Errno> {
    let fs = &node.filesystem;
    let parent = fs.open(fs.parent(node.ino)?)?;
    let name = match hinted_name(node, parent.ino) {
        Some(name) => name,
        None => {
            let name = scan_for_name(fs.as_ref(), parent.ino, node.ino)?;
            keep_hint(node, parent.ino, &name);
            name
        }
    };
    if fs.parent(node.ino)? != parent.ino {
        return Err(Errno(ENOENT));
    }
    Ok((parent, name))
}

/// `ino`'s name in directory `parent`, from a scan of `parent`'s entries.
fn scan_for_name(fs: &dyn FileSystem, parent: u64, ino: u64) -> Result<Vec<u8>, Errno> {
    let mut name = None;
    // A readdir call may end early, as getdents64 replies do (BreenFS ends
    // one at a batch boundary after a concurrent edit): resume from its
    // cookie until a call returns no entries.
    let mut cookie = 0;
    loop {
        #[cfg(test)]
        scan_test::record();
        let mut seen = false;
        let next = fs.readdir(parent, cookie, &mut |entry, _| {
            seen = true;
            if entry.ino != ino || entry.name == b"." || entry.name == b".." {
                return Ok(true);
            }
            name = Some(entry.name);
            Ok(false)
        })?;
        if name.is_some() || !seen || next == cookie {
            break;
        }
        cookie = next;
    }
    name.ok_or(Errno(ENOENT))
}

/// Directories whose names the hints keep, in a direct-mapped table.
const HINT_SLOTS: usize = 64;

/// A directory's name in its parent, as the last scan of the parent found it.
struct Hint {
    mount: usize,
    ino: u64,
    parent: u64,
    name: Vec<u8>,
}

type Hints = [Mutex<Option<Hint>>; HINT_SLOTS];

#[cfg(not(test))]
static HINTS: Hints = [const { Mutex::new(None) }; HINT_SLOTS];

#[cfg(not(test))]
fn with_hints<R>(use_hints: impl FnOnce(&Hints) -> R) -> R {
    use_hints(&HINTS)
}

// Host tests run in parallel threads over fixtures whose inode numbers
// coincide: each thread keeps its own table, so one test cannot evict
// another's hint between the calls it counts.
#[cfg(test)]
std::thread_local! {
    static HINTS: Hints = const { [const { Mutex::new(None) }; HINT_SLOTS] };
}

#[cfg(test)]
fn with_hints<R>(use_hints: impl FnOnce(&Hints) -> R) -> R {
    HINTS.with(|hints| use_hints(hints))
}

/// The longest name a hint keeps: a directory entry's limit.
const HINT_NAME_MAX: usize = 255;

fn hint_slot(mount: usize, ino: u64) -> usize {
    let key = ino ^ (mount as u64).rotate_left(32);
    (key.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 32) as usize % HINT_SLOTS
}

/// The hinted name of `node` in `parent`, once a lookup confirms it. A slot
/// another CPU holds counts as no hint, so a caller takes `try_lock` and
/// does not wait on this table.
fn hinted_name(node: &VNode, parent: u64) -> Option<Vec<u8>> {
    // Copied out under the slot's lock; allocated and looked up after it.
    let mut bytes = [0u8; HINT_NAME_MAX];
    let len = with_hints(|hints| {
        let slot = hints[hint_slot(node.mount, node.ino)].try_lock()?;
        let hint = slot.as_ref().filter(|hint| {
            hint.mount == node.mount && hint.ino == node.ino && hint.parent == parent
        })?;
        bytes[..hint.name.len()].copy_from_slice(&hint.name);
        Some(hint.name.len())
    })?;
    let name = &bytes[..len];
    if node.filesystem.lookup(parent, name).ok() != Some(node.ino) {
        return None;
    }
    let mut owned = Vec::new();
    owned.try_reserve_exact(len).ok()?;
    owned.extend_from_slice(name);
    Some(owned)
}

/// Keep `name` as `node`'s hint in `parent`. After a refused copy, a longer
/// name or a held slot, the slot keeps its previous hint and the next call
/// for `node` scans again.
fn keep_hint(node: &VNode, parent: u64, name: &[u8]) {
    let mut kept = Vec::new();
    if name.len() > HINT_NAME_MAX || kept.try_reserve_exact(name.len()).is_err() {
        return;
    }
    kept.extend_from_slice(name);
    let hint = Hint { mount: node.mount, ino: node.ino, parent, name: kept };
    let old = with_hints(|hints| {
        let mut slot = hints[hint_slot(node.mount, node.ino)].try_lock()?;
        slot.replace(hint)
    });
    // The replaced hint's name is freed here, outside the slot's lock.
    drop(old);
}

#[cfg(test)]
pub mod scan_test {
    use core::cell::Cell;

    std::thread_local! {
        static SCANS: Cell<usize> = const { Cell::new(0) };
    }

    /// The readdir calls `parent_name` made to scan for a name during `run`,
    /// on this thread.
    pub fn count(run: impl FnOnce()) -> usize {
        let before = SCANS.with(Cell::get);
        run();
        SCANS.with(Cell::get) - before
    }

    pub(super) fn record() {
        SCANS.with(|scans| scans.set(scans.get() + 1));
    }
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
