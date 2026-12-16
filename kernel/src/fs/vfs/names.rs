//! Retained namespace nodes and filesystem ancestry.
#[cfg(not(test))]
use super::NodeAttrs;
use super::{FileSystem, VNode};
use crate::fs::errno::Errno;
#[cfg(not(test))]
use crate::fs::namei::Resolved;
use crate::syscall::errno::ENOENT;
use alloc::{sync::Arc, vec::Vec};

/// Name one directory by its parent's current entry, using byte names.
/// Retain both incarnations across the separate parent and readdir operations.
pub fn parent_name(node: &VNode) -> Result<(Arc<VNode>, Vec<u8>), Errno> {
    let fs = &node.filesystem;
    #[cfg(all(target_arch = "aarch64", feature = "profile"))]
    let mut lap = crate::profile::Lap::start();
    let parent = fs.parent(node.ino)?;
    #[cfg(all(target_arch = "aarch64", feature = "profile"))]
    lap.lap(crate::profile::WORK_ANC_PARENT);
    let parent = fs.open(parent)?;
    #[cfg(all(target_arch = "aarch64", feature = "profile"))]
    lap.lap(crate::profile::WORK_ANC_OPEN);
    let name = child_name(&parent, node.ino)?;
    #[cfg(all(target_arch = "aarch64", feature = "profile"))]
    lap.lap(crate::profile::WORK_ANC_SCAN);
    if fs.parent(node.ino)? != parent.ino {
        return Err(Errno(ENOENT));
    }
    #[cfg(all(target_arch = "aarch64", feature = "profile"))]
    lap.lap(crate::profile::WORK_ANC_RECHECK);
    Ok((parent, name))
}

/// Find the current spelling of a held inode in this directory.
pub fn child_name(parent: &VNode, ino: u64) -> Result<Vec<u8>, Errno> {
    let fs = &parent.filesystem;
    let mut name = None;
    // A readdir call may end early, as getdents64 replies do (BreenFS ends
    // one at a batch boundary after a concurrent edit): resume from its
    // cookie until a call returns no entries.
    let mut cookie = 0;
    loop {
        let mut seen = false;
        let next = fs.readdir(parent.ino, cookie, &mut |entry, _| {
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
