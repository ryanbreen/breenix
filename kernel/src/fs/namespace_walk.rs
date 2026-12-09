//! Mount crossings and directory ancestry for pathname resolution.
use super::*;

/// The namespace root as `Mount::root()` and its `root_inode` name it, from
/// the walk's copy of the mount table, or the live table for the live view.
pub(super) fn namespace_root(view: &mounts::NamespaceView) -> Node {
    let (mount, root) = view.root();
    Node::Fs(Mount(mount), root)
}
pub(super) fn top(stack: &[Frame<'_>], view: &mounts::NamespaceView) -> Node {
    stack.last().map_or_else(|| namespace_root(view), |frame| frame.node)
}

pub(super) fn is_mount_point(target: Target, path: &[u8]) -> bool {
    match target {
        Target::Inode { mount, ino, .. } => mounts::is_mount_root(mount.0, ino),
        Target::Virtual => mounts::path_is_mount(path),
        Target::Absent { .. } => false,
        Target::User { node, .. } => node == ufs_abi::payload::ROOT,
    }
}

/// Walk `..` entries from directory `ino` up to its filesystem's root,
/// naming each pinned directory by its parent's current entry. A concurrent
/// rename that removes that entry returns ENOENT.
pub(super) fn ancestry<'a>(mount: Mount, mut node: Arc<VNode>) -> Result<Vec<Frame<'a>>, u64> {
    let mut frames = Vec::<Frame<'a>>::new();
    let root = mount.root_inode();
    let mut length = 0usize;
    while node.ino != root {
        #[cfg(all(target_arch = "aarch64", feature = "profile"))]
        let mut lap = crate::profile::Lap::start();
        let cover = mounts::bind_cover((mount.0, node.ino));
        #[cfg(all(target_arch = "aarch64", feature = "profile"))]
        lap.lap(crate::profile::WORK_ANC_COVER);
        if let Some(id) = cover {
            let bound = Mount(id);
            let mut prefix = ancestry(bound, node)?;
            prefix.try_reserve(frames.len()).map_err(|_| 12u64)?;
            for mut frame in frames.into_iter().rev() {
                if let Node::Fs(ref mut native, _) = frame.node {
                    *native = bound;
                }
                prefix.push(frame);
            }
            return Ok(prefix);
        }
        let (parent, name) = crate::fs::vfs::names::parent_name(&node)?;
        #[cfg(all(target_arch = "aarch64", feature = "profile"))]
        lap.skip();
        length = length.saturating_add(name.len() + 1);
        if length >= PATH_MAX {
            return Err(ENAMETOOLONG as u64);
        }
        frames.try_reserve(1).map_err(|_| 12u64)?;
        frames.push(Frame {
            name: Cow::Owned(name),
            node: Node::Fs(mount, node.ino),
            pin: Some(node),
        });
        node = parent;
        #[cfg(all(target_arch = "aarch64", feature = "profile"))]
        lap.lap(crate::profile::WORK_ANC_FRAME);
    }
    if mount != Mount::root() {
        #[cfg(all(target_arch = "aarch64", feature = "profile"))]
        let mut lap = crate::profile::Lap::start();
        let ((native, parent), name) = mounts::attachment(mount.0).ok_or(ENOENT as u64)?;
        let covered = mounts::filesystem(native)?.open(parent)?;
        #[cfg(all(target_arch = "aarch64", feature = "profile"))]
        lap.lap(crate::profile::WORK_ANC_ATTACH);
        let mut prefix = ancestry(Mount(native), covered)?;
        prefix.try_reserve(1).map_err(|_| 12u64)?;
        prefix.push(Frame {
            name: Cow::Owned(name),
            node: Node::Fs(mount, root),
            pin: Some(node),
        });
        prefix.try_reserve(frames.len()).map_err(|_| 12u64)?;
        prefix.extend(frames.into_iter().rev());
        return Ok(prefix);
    }
    frames.reverse();
    Ok(frames)
}
