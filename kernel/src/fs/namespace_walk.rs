//! Mount crossings and directory ancestry for pathname resolution.
use super::*;
use crate::fs::errno::Errno;
use crate::process::ProcessId;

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

/// The name that `stack`'s directory has `name` by. Below a `/proc` that shows a created PID
/// namespace, a process and a thread are named by their numbers there, and procfs
/// itself knows them by the kernel's: this is where one becomes the other.
pub(super) fn own_name<'a>(stack: &[Frame<'_>], name: Cow<'a, [u8]>) -> Result<Cow<'a, [u8]>, u64> {
    let Some((_, mount, _)) = entry(stack).filter(|_| numbered(stack, &name)) else { return Ok(name) };
    let pids = crate::fs::procfs::pids_of(Some(mount))?;
    let number = core::str::from_utf8(&name).ok().and_then(crate::fs::procfs::number);
    match number {
        Some(number) if !pids.is_first() => Ok(Cow::Owned(crate::fs::procfs::digits(pids.process(number))?)),
        _ => Ok(name),
    }
}

/// Whether `name` in `stack`'s directory can be a process's or a thread's.
fn numbered(stack: &[Frame<'_>], name: &[u8]) -> bool {
    let digits = |name: &[u8]| !name.is_empty() && name.iter().all(u8::is_ascii_digit);
    digits(name) && entry(stack).is_some_and(|(at, _, own)| {
        own == "/proc" && match &stack[at + 1..] {
            [] => true,
            [process, task] => digits(&process.name) && *task.name == *b"task",
            _ => false,
        }
    })
}

/// The other way, for a pathname that a program reads: `stack`'s processes and threads by
/// the numbers that the `/proc` they are in shows.
pub(super) fn show_names(stack: &mut [Frame<'_>]) -> Result<(), u64> {
    let Some((at, mount, _)) = entry(stack) else { return Ok(()) };
    let pids = crate::fs::procfs::pids_of(Some(mount))?;
    if pids.is_first() {
        return Ok(());
    }
    for below in at + 1..stack.len() {
        let (above, own) = stack.split_at_mut(below);
        if numbered(above, &own[0].name) {
            let process = core::str::from_utf8(&own[0].name).ok().and_then(crate::fs::procfs::number);
            let shown = process.map_or(0, |process| pids.number(ProcessId::new(process)));
            own[0].name = Cow::Owned(crate::fs::procfs::digits(ProcessId::new(shown))?);
        }
    }
    Ok(())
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
