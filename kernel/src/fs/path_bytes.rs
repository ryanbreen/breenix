//! Byte operations for pathname resolution. Directory identity and custody
//! arrive with the caller's frames; these operations never look up a node.
use crate::syscall::errno::{EINVAL, ENAMETOOLONG, ENOENT};
use alloc::{borrow::Cow, string::String, vec::Vec};

/// Longest pathname a syscall accepts, counting its terminating NUL (Linux).
pub const PATH_MAX: usize = 4096;
/// Longest name one pathname component may have.
pub const NAME_MAX: usize = 255;

pub(super) struct Frame<'a, Node, Pin> {
    pub(super) name: Cow<'a, [u8]>,
    pub(super) node: Node,
    pub(super) pin: Pin,
}

/// Whether `stack` is the directory `root` names.
pub(super) fn is_root<Node: PartialEq, Pin>(
    stack: &[Frame<'_, Node, Pin>],
    root: &[Frame<'_, Node, Pin>],
) -> bool {
    stack.len() == root.len()
        && stack
            .iter()
            .zip(root)
            .all(|(a, b)| a.node == b.node && a.name == b.name)
}
pub(super) fn copy_bytes(bytes: &[u8]) -> Result<Vec<u8>, u64> {
    let mut copy = Vec::new();
    copy.try_reserve_exact(bytes.len()).map_err(|_| 12u64)?;
    copy.extend_from_slice(bytes);
    Ok(copy)
}
pub(super) fn join<Node, Pin>(stack: &[Frame<'_, Node, Pin>]) -> Result<Vec<u8>, u64> {
    let length = stack
        .iter()
        .fold(0usize, |size, frame| {
            size.saturating_add(frame.name.len() + 1)
        })
        .max(1);
    if length >= PATH_MAX {
        return Err(ENAMETOOLONG as u64);
    }
    let mut path = Vec::new();
    path.try_reserve_exact(length).map_err(|_| 12u64)?;
    if stack.is_empty() {
        path.push(b'/');
    }
    for frame in stack {
        path.push(b'/');
        path.extend_from_slice(&frame.name);
    }
    Ok(path)
}
/// The original pathname lives through resolution and can back its frames.
pub(super) fn push_components<'a>(pending: &mut Vec<Cow<'a, [u8]>>, path: &'a [u8]) -> Result<(), u64> {
    extend_components(pending, path, |name| Ok(Cow::Borrowed(name)))
}

/// A readlink buffer is temporary. Its components must outlive it.
pub(super) fn push_link_components(pending: &mut Vec<Cow<'_, [u8]>>, target: &[u8]) -> Result<(), u64> {
    extend_components(pending, target, |name| copy_bytes(name).map(Cow::Owned))
}

fn extend_components<'path, Name>(
    pending: &mut Vec<Name>,
    path: &'path [u8],
    component: impl Fn(&'path [u8]) -> Result<Name, u64>,
) -> Result<(), u64> {
    let start = pending.len();
    for name in path.split(|b| *b == b'/').filter(|name| !name.is_empty()) {
        if name.len() > NAME_MAX {
            return Err(ENAMETOOLONG as u64);
        }
        pending.try_reserve(1).map_err(|_| 12u64)?;
        pending.push(component(name)?);
    }
    pending[start..].reverse();
    Ok(())
}

pub(super) fn relative_path<Node: PartialEq, Pin>(
    stack: &[Frame<'_, Node, Pin>],
    root: &[Frame<'_, Node, Pin>],
) -> Result<Vec<u8>, u64> {
    let path = if stack.len() >= root.len() && is_root(&stack[..root.len()], root) {
        join(&stack[root.len()..])?
    } else {
        return Err(ENOENT as u64);
    };
    if path.len() >= PATH_MAX {
        return Err(ENAMETOOLONG as u64);
    }
    Ok(path)
}

/// A physical pathname as the text interface holds it. A link, a symlink or
/// procfs's `exe`, can lead a UTF-8 pathname to one that is not. A caller
/// acting on the inode the walk found uses the pathname only to show it and
/// to match devfs and procfs names, so its bytes that are not UTF-8 read as
/// U+FFFD; a caller acting on the final entry by name (`by_name`) needs that
/// name exactly, and the text interface cannot give it: EINVAL, as for a
/// pathname that is not UTF-8.
pub(super) fn text_path(bytes: Vec<u8>, by_name: bool) -> Result<String, u64> {
    let bytes = match String::from_utf8(bytes) {
        Ok(path) => return Ok(path),
        Err(error) => error.into_bytes(),
    };
    let name = bytes.rsplit(|byte| *byte == b'/').next().unwrap_or(&[]);
    if by_name && core::str::from_utf8(name).is_err() {
        return Err(EINVAL as u64);
    }
    let mut path = String::new();
    for chunk in bytes.utf8_chunks() {
        let replaced = if chunk.invalid().is_empty() {
            0
        } else {
            char::REPLACEMENT_CHARACTER.len_utf8()
        };
        path.try_reserve(chunk.valid().len() + replaced)
            .map_err(|_| 12u64)?;
        path.push_str(chunk.valid());
        if replaced != 0 {
            path.push(char::REPLACEMENT_CHARACTER);
        }
    }
    Ok(path)
}
