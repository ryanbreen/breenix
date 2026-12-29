//! Mount crossings and directory ancestry for pathname resolution.
use super::*;
use crate::fs::errno::Errno;
use core::sync::atomic::{AtomicU64, Ordering::SeqCst};

/// The inode number of a directory that is no more. No filesystem has it.
pub(super) const GONE: u64 = u64::MAX;

/// The root of the namespace a walk is in, from the walk's copy of the mount
/// table, or the live table for the live view and for another namespace.
pub(super) fn namespace_root(here: &mounts::Here<'_>) -> Node {
    let (mount, root) = here.root();
    Node::Fs(Mount(mount), root)
}
pub(super) fn top(stack: &[Frame<'_>], here: &mounts::Here<'_>) -> Node {
    stack.last().map_or_else(|| namespace_root(here), |frame| frame.node)
}

/// The frame where `stack` enters a virtual filesystem, the mount entered, and
/// the pathname that filesystem's entries are looked up by.
fn entry(stack: &[Frame<'_>]) -> Option<(usize, usize, &'static str)> {
    stack.iter().enumerate().find_map(|(at, frame)| match frame.node {
        Node::Virtual(Some((mount, name))) if !name.is_empty() => Some((at, mount, name)),
        _ => None,
    })
}

/// The mount through which `stack` is in a virtual filesystem.
pub(super) fn virtual_mount(stack: &[Frame<'_>]) -> Option<usize> {
    entry(stack).map(|(_, mount, _)| mount)
}

/// The pathname of `stack`: below a virtual filesystem's mount, the one its
/// entries are looked up by, wherever it is mounted.
pub(super) fn virtual_text(stack: &[Frame<'_>]) -> Result<Vec<u8>, u64> {
    let Some((at, _, name)) = entry(stack) else { return join(stack) };
    let mut path = path_bytes::copy_bytes(name.as_bytes())?;
    if at + 1 < stack.len() {
        let rest = join(&stack[at + 1..])?;
        path.try_reserve(rest.len()).map_err(|_| 12u64)?;
        path.extend_from_slice(&rest);
    }
    if path.len() >= PATH_MAX {
        return Err(ENAMETOOLONG as u64);
    }
    Ok(path)
}

pub(super) fn is_mount_point(target: Target, path: &[u8]) -> bool {
    match target {
        Target::Inode { mount, ino, .. } => mounts::is_mount_root(mount.0, ino),
        // A virtual filesystem mounted inside another one.
        Target::Virtual => mounts::path_is_mount(path),
        Target::Absent { .. } => false,
        Target::User { node, .. } => node == ufs_abi::payload::ROOT,
    }
}

/// Walk `..` entries from directory `ino` up to its filesystem's root,
/// naming each pinned directory by its parent's current entry. A concurrent
/// rename that removes that entry returns ENOENT. A removed directory is
/// still below the one it was removed from, which it keeps when that one goes
/// as well, or below `GONE` where memory was too short to keep it. The mounts
/// lead on to the root of the mount namespace, returned with the frames.
pub(super) fn ancestry<'a>(mount: Mount, mut node: Arc<VNode>) -> Result<(Vec<Frame<'a>>, usize), u64> {
    let mut frames = Vec::<Frame<'a>>::new();
    let root = mount.root_inode();
    let mut length = 0usize;
    while node.ino != root {
        #[cfg(all(target_arch = "aarch64", feature = "profile"))]
        let mut lap = crate::profile::Lap::start();
        let (parent, name) = match crate::fs::vfs::names::removed_from(&node) {
            Ok(Some(place)) => place,
            Ok(None) => crate::fs::vfs::names::parent_name(&node)?,
            Err(Errno(ENOENT)) => {
                frames.try_reserve(2).map_err(|_| 12u64)?;
                frames.push(Frame { name: Cow::Borrowed(b"."), node: Node::Fs(mount, node.ino), pin: Some(node) });
                frames.push(Frame { name: Cow::Borrowed(b".."), node: Node::Fs(mount, GONE), pin: None });
                node = crate::fs::vfs::mount::filesystem(mount.0)?.open(root)?;
                break;
            }
            Err(errno) => return Err(errno.into()),
        };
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
    #[cfg(all(target_arch = "aarch64", feature = "profile"))]
    let mut lap = crate::profile::Lap::start();
    let ((native, parent), name) = match mounts::attachment(mount.0).ok_or(ENOENT as u64)? {
        mounts::Attachment::Root(space) => {
            frames.reverse();
            return Ok((frames, space));
        }
        mounts::Attachment::On(parent, name) => (parent, name),
    };
    let covered = mounts::filesystem(native)?.open(parent)?;
    #[cfg(all(target_arch = "aarch64", feature = "profile"))]
    lap.lap(crate::profile::WORK_ANC_ATTACH);
    let (mut prefix, space) = ancestry(Mount(native), covered)?;
    // pivot_root(2) can stack the old root on the new one, where it has no
    // name of its own.
    if !name.is_empty() {
        prefix.try_reserve(1).map_err(|_| 12u64)?;
        prefix.push(Frame {
            name: Cow::Owned(name),
            node: Node::Fs(mount, root),
            pin: Some(node),
        });
    }
    prefix.try_reserve(frames.len()).map_err(|_| 12u64)?;
    prefix.extend(frames.into_iter().rev());
    Ok((prefix, space))
}

/// Renames that are under way, and how many have moved a directory.
static RENAMING: AtomicU64 = AtomicU64::new(0);
static MOVED: AtomicU64 = AtomicU64::new(0);

/// `rename`, which edits names, and `moves`, whether a directory may have got another
/// place by it.
pub(crate) fn renaming<T>(rename: impl FnOnce() -> T, moves: impl FnOnce() -> bool) -> T {
    RENAMING.fetch_add(1, SeqCst);
    let done = rename();
    if moves() {
        MOVED.fetch_add(1, SeqCst);
    }
    RENAMING.fetch_sub(1, SeqCst);
    done
}

/// What stays the same while no directory gets another place: None when one may just now.
/// The order of the two reads matters: a rename that ends between them has been counted.
type Places = Option<(u64, u64)>;

pub(super) fn places() -> Places {
    (RENAMING.load(SeqCst) == 0).then(|| (MOVED.load(SeqCst), path_cache::topology()))
}

/// The end of a walk that may not leave the last directory of `root` (openat2(2)'s
/// RESOLVE_BENEATH and RESOLVE_IN_ROOT), in the last directory of `stack`. While `since`
/// still holds, each directory is where the walk found it. After a rename it is looked at
/// again, from the end up. One that is outside by now is EXDEV, as on Linux, or EAGAIN when
/// the walk took a `..` (`stepped_up`), and so is one that renames leave no time to look at.
/// Without a `..` Linux never says EAGAIN, so that walk is given up much later: a path 300
/// directories deep, beside renames without a pause, takes about 40 looks.
pub(super) fn stay_below(root: &[Frame<'_>], stack: &[Frame<'_>], stepped_up: bool, since: Places) -> Result<(), u64> {
    use crate::syscall::errno::EAGAIN;
    let Some(root) = root.last().map(|frame| frame.node) else { return Ok(()) };
    let last = stack.iter().rev().map(|frame| frame.node).find(|node| matches!(node, Node::Fs(..) | Node::User(..)));
    let (Some(last), Node::Fs(..) | Node::User(..)) = (last, root) else { return Ok(()) };
    let mut since = since;
    let mut below = Ok(true);
    for _ in 0..if stepped_up { 64 } else { 1024 } {
        if since.is_some() && places() == since {
            return match below {
                Ok(true) => Ok(()),
                Ok(false) if !stepped_up => Err(EXDEV as u64),
                // A directory that is no more is not found by the next walk.
                Ok(false) | Err(Errno(ENOENT)) => Err(EAGAIN as u64),
                Err(errno) => Err(errno.into()),
            };
        }
        since = places();
        below = is_below(root, last);
    }
    Err(EAGAIN as u64)
}

/// Whether the directory `node` is `root` or is below it.
fn is_below(root: Node, mut node: Node) -> Result<bool, Errno> {
    // Parents that form a loop, as damage can leave them, have no top.
    for _ in 0..PATH_MAX {
        if node == root {
            return Ok(true);
        }
        let above = match node {
            Node::User(mount, ufs_abi::payload::ROOT) => mounts::covered_parent(mount as usize),
            Node::User(mount, directory) => {
                let (parent, _) = crate::fs::ufs::path::parent(mount, directory).map_err(|errno| Errno(errno as i32))?;
                node = Node::User(mount, parent);
                continue;
            }
            Node::Fs(mount, ino) if ino == mount.root_inode() => match mounts::attachment(mount.0) {
                Some(mounts::Attachment::On(parent, _)) => Some(parent),
                _ => None,
            },
            Node::Fs(mount, ino) => {
                let held = mounts::filesystem(mount.0)?.open(ino)?;
                let parent = match crate::fs::vfs::names::removed_from(&held)? {
                    Some((parent, _)) => parent.ino,
                    None => held.filesystem.parent(ino)?,
                };
                // The top of a filesystem, for a directory that is outside its bind mount.
                (parent != ino).then_some((mount.0, parent))
            }
            Node::Virtual(_) | Node::Object(_) => None,
        };
        let Some((mount, ino)) = above else { return Ok(false) };
        node = Node::Fs(Mount(mount), ino);
    }
    Ok(false)
}
